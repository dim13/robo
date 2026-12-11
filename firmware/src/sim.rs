//! Host simulation of the CC100 board, for running the firmware on a PC.
//!
//! [`Board`] models the hardware behind [`Hal`]: TPU stepper timers, phase latches, solenoid
//! D/A, 1 ms tick, USB function controller and SCI0 (RS-232), 93C56/66 EEPROM, registration sensor
//! (always white paper), Y home switch and power key. [`run`] boots the firmware, presses the
//! power key, sends a GP-GL job and records the pen-down paths until the plotter has been idle
//! for 5 s.
//!
//! GP-GL goes in over USB bulk OUT, with the firmware's flow control. Over RS-232
//! ([`Options::usb`] = false) the firmware has no flow control, so long jobs overrun the receive
//! buffer while the plotter is busy, as on the real machine.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::sync::mpsc;

use crate::{Cc100, Hal, Irq};

/// CPU clock φ (Hz).
pub const PHI: u64 = 16_000_000;
/// One millisecond in φ cycles.
pub const MS: u64 = PHI / 1000;
/// Gap between two received bytes (115200 baud, 10 bits).
const BYTE_TIME: u64 = PHI * 10 / 115_200;

// TPU
const TSTR: u32 = 0xfffeb0;
const TPU_BASE: [u32; 2] = [0xffff20, 0xffff30]; // X = channel 1, Y = channel 2
const TIER: u32 = 4;
const TSR: u32 = 5;
const TCNT: u32 = 6;
const TGRA: u32 = 8;
// latches
const LATCH_Y: u32 = 0x600000;
const LATCH_X: u32 = 0x600008;
// solenoid D/A
const DADR0: u32 = 0xfffdac;
// SCI0
const SCI_SCR: u32 = 0xffff7a;
const SCI_TDR: u32 = 0xffff7b;
const SCI_SSR: u32 = 0xffff7c;
const SCI_RDR: u32 = 0xffff7d;
const SSR_TDRE: u8 = 0x80;
const SSR_RDRF: u8 = 0x40;
const SSR_TEND: u8 = 0x04;
const SCR_TIE: u8 = 0x80;
const SCR_RIE: u8 = 0x40;
const SCR_TEIE: u8 = 0x04;
// A/D (registration sensor)
const ADDRA: u32 = 0xffff90;
const ADCSR: u32 = 0xffff98;

// TMR0 (1 ms tick)
const TMR0_TCR: u32 = 0xffff68;
// interrupt controller: IER bit 2 enables IRQ2 (panel key)
const INTC_IER: u32 = 0xfffe14;
// panel key, active low
const PORT_KEY: u32 = 0xffffbe;
// Y home switch, bit 3 = at the switch
const PORT_HOME: u32 = 0xffffb6;
/// Y motor position (0.05 mm counts) at which the home switch closes.
const HOME_Y: i64 = -100;
// Microwire EEPROM (the board has a BR93LC56; modelled as a 93C66, a superset):
// SK/CS/DI on 0xFFFF00 bits 5/6/7, DO on 0xFFFFB0 bit 4
const PORT_UWIRE: u32 = 0xffff00;
const PORT_UWIRE_DO: u32 = 0xffffb0;
const UW_SK: u8 = 0x20;
const UW_CS: u8 = 0x40;
const UW_DI: u8 = 0x80;
const UW_DO: u8 = 0x10;

// USB function controller
const USB_TRIG: u32 = 0xc00084;
const USB_EP2_IN_FIFO: u32 = 0xc000a0;
const USB_EP1_OUT_FIFO: u32 = 0xc000a4;
const USB_EP1_OUT_CNT: u32 = 0xc000bd;
const USB_ISR: u32 = 0xc000c0;
const USB_IER: u32 = 0xc000c4;
/// ISR bits that always read set: 17/16 EP2 IN FIFO empty, 1 VBUS present.
const USB_ISR_STATIC: u32 = 0x0003_0002;
const USB_BUS_RESET: u32 = 0x80;
const USB_BULK_OUT: u32 = 0x4_0000;
/// Gap between two bulk OUT packets.
const PACKET_TIME: u64 = PHI / 20_000;

/// Half-step phase cycle written to the latches.
const PHASES: [u8; 8] = [0x01, 0x15, 0x04, 0x16, 0x02, 0x1a, 0x08, 0x19];

#[derive(Default)]
struct Timer {
    /// φ time at which TCNT was last zero.
    start: u64,
    tgra: u16,
}

struct Axis {
    phase: Option<usize>,
    pos: i64,
}

/// 93C66 serial EEPROM, 256 x 16 bit (a superset of the board's 128-word BR93LC56).
struct Eeprom {
    mem: [u16; 256],
    cs: bool,
    sk: bool,
    /// bits shifted in since the start bit (start bit included)
    bits: u32,
    n: u32,
    /// data being shifted out by READ
    out: Option<(u16, u32)>,
    write_enable: bool,
    /// opcode and address of the command being shifted in
    cmd: (u32, u8),
    /// pending WRITE/WRAL, performed when CS drops
    pending: Option<(Option<u8>, u16)>,
    /// DO reads left until ready after a write
    busy: u32,
    dout: bool,
}

impl Eeprom {
    fn new() -> Self {
        Eeprom {
            mem: [0xffff; 256],
            cs: false,
            sk: false,
            bits: 0,
            n: 0,
            out: None,
            write_enable: false,
            cmd: (0, 0),
            pending: None,
            busy: 0,
            dout: true,
        }
    }

    fn pins(&mut self, v: u8) {
        let cs = v & UW_CS != 0;
        let sk = v & UW_SK != 0;
        let di = v & UW_DI != 0;
        if !cs {
            if self.cs {
                if let Some((addr, data)) = self.pending.take() {
                    match addr {
                        Some(a) => self.mem[a as usize] = data,
                        None => self.mem = [data; 256],
                    }
                    self.busy = 20;
                }
            }
            self.cs = false;
            self.bits = 0;
            self.n = 0;
            self.out = None;
            self.sk = sk;
            return;
        }
        self.cs = true;
        if sk && !self.sk {
            self.clock(di);
        }
        self.sk = sk;
    }

    fn clock(&mut self, di: bool) {
        if let Some((w, i)) = self.out {
            self.dout = w >> (15 - i) & 1 != 0;
            self.out = if i < 15 { Some((w, i + 1)) } else { None };
            return;
        }
        if self.n == 0 && !di {
            return; // leading zeros before the start bit
        }
        self.bits = self.bits << 1 | di as u32;
        self.n += 1;
        if self.n < 11 {
            return;
        }
        if self.n == 11 {
            let op = (self.bits >> 8) & 3;
            let addr = (self.bits & 0xff) as u8;
            self.cmd = (op, addr);
            match op {
                2 => {
                    // READ: data follows, D15 first, one bit per clock
                    self.out = Some((self.mem[addr as usize], 0));
                    self.n = u32::MAX / 2; // ignore further input until CS drops
                }
                0 => match addr >> 6 {
                    3 => self.write_enable = true,
                    0 => self.write_enable = false,
                    _ => {}
                },
                _ => {}
            }
            return;
        }
        if self.n != 27 || !self.write_enable {
            return;
        }
        let data = self.bits as u16;
        match self.cmd {
            (1, addr) => self.pending = Some((Some(addr), data)),
            (0, addr) if addr >> 6 == 1 => self.pending = Some((None, data)),
            _ => {}
        }
    }

    fn read_do(&mut self) -> bool {
        if self.out.is_some() || self.n > 27 {
            return self.dout;
        }
        if self.busy > 0 {
            self.busy -= 1;
            return false;
        }
        true
    }
}

/// The simulated board.
pub struct Board {
    eeprom: Eeprom,
    /// host data goes over USB (with flow control) instead of RS-232
    usb: bool,
    usb_isr: u32,
    usb_resets: u32,
    usb_next: u64,
    /// current bulk OUT packet and read position
    packet: Vec<u8>,
    packet_pos: usize,
    now: u64,
    regs: HashMap<u32, u8>,
    tpu: [Timer; 2],
    axes: [Axis; 2], // X, Y
    /// Pending IRQs that came due.
    pending: VecDeque<Irq>,
    /// `poll_irq` alternates between delivering due events and advancing the clock.
    advanced: bool,
    // tick
    next_tick: u64,
    // SCI input
    input: VecDeque<u8>,
    next_rx: u64,
    input_done_at: Option<u64>,
    // power key: (press time, release time)
    key: (u64, u64),
    key_irq_sent: bool,
    // recording
    pen_down: bool,
    paths: Vec<Vec<(i64, i64)>>,
    moves: u64,
    last_activity: u64,
    max_time: u64,
    replies: Vec<u8>,
    echo: bool,
    done: Option<mpsc::Sender<Output>>,
}

impl Board {
    fn new(input: Vec<u8>, usb: bool) -> Self {
        Board {
            eeprom: Eeprom::new(),
            usb,
            usb_isr: 0,
            usb_resets: 0,
            usb_next: u64::MAX,
            packet: Vec::new(),
            packet_pos: 0,
            now: 0,
            regs: Board::reset_regs(),
            tpu: Default::default(),
            axes: [
                Axis {
                    phase: None,
                    pos: 0,
                },
                Axis {
                    phase: None,
                    pos: 0,
                },
            ],
            pending: VecDeque::new(),
            advanced: false,
            next_tick: MS,
            input: input.into(),
            next_rx: u64::MAX,
            input_done_at: None,
            key: (u64::MAX, u64::MAX),
            key_irq_sent: false,
            pen_down: false,
            paths: Vec::new(),
            moves: 0,
            last_activity: 0,
            max_time: 3600 * 1000 * MS,
            replies: Vec::new(),
            echo: false,
            done: None,
        }
    }

    /// Press the panel key `after` from now and hold it for `hold`; host data starts after that.
    fn press_key(&mut self, after: u64, hold: u64) {
        self.key = (self.now + after, self.now + after + hold);
        self.key_irq_sent = false;
        self.next_rx = self.key.1 + 3000 * MS;
        self.usb_next = self.key.1 + 500 * MS;
    }

    /// Register values after a hardware reset.
    fn reset_regs() -> HashMap<u32, u8> {
        HashMap::from([
            (SCI_SSR, SSR_TDRE | SSR_TEND),
            // USB IER: bus reset and resume enabled
            (USB_IER + 3, 0x81),
        ])
    }

    fn usb_ier(&self) -> u32 {
        (0..4).fold(0, |v, i| v << 8 | self.reg(USB_IER + i) as u32)
    }

    /// USB host: bus resets to enumerate, then bulk OUT packets while the endpoint is enabled.
    fn usb_host(&mut self) {
        if !self.usb || self.now < self.usb_next {
            return;
        }
        let ier = self.usb_ier();
        if self.usb_resets < 2 {
            if ier & USB_BUS_RESET != 0 && self.usb_isr & USB_BUS_RESET == 0 {
                self.usb_isr |= USB_BUS_RESET;
                self.usb_resets += 1;
                self.trace(&format!("usb bus reset {} ier={ier:08x}", self.usb_resets));
                self.usb_next = self.now + 100 * MS;
            }
            return;
        }
        if self.usb_isr & USB_BULK_OUT == 0 && ier & USB_BULK_OUT != 0 {
            if self.input.is_empty() {
                if self.input_done_at.is_none() {
                    self.input_done_at = Some(self.now);
                }
                return;
            }
            let n = self.input.len().min(64);
            self.packet = self.input.drain(..n).collect();
            self.packet_pos = 0;
            self.usb_isr |= USB_BULK_OUT;
            self.last_activity = self.now;
        }
    }

    fn tick_enabled(&self) -> bool {
        self.reg(TMR0_TCR) == 0x4a
    }

    fn reg(&self, a: u32) -> u8 {
        *self.regs.get(&a).unwrap_or(&0)
    }

    fn key_down(&self) -> bool {
        self.now >= self.key.0 && self.now < self.key.1
    }

    fn timer_running(&self, ch: usize) -> bool {
        self.reg(TSTR) & (2 << ch) != 0
    }

    /// φ time of the next compare match of channel `ch`.
    fn next_match(&self, ch: usize) -> Option<u64> {
        if !self.timer_running(ch) {
            return None;
        }
        let t = &self.tpu[ch];
        Some(t.start + t.tgra.max(1) as u64)
    }

    /// Bring timers up to `self.now`: latch compare-match flags.
    fn update_timers(&mut self) {
        for (ch, base) in TPU_BASE.into_iter().enumerate() {
            while let Some(m) = self.next_match(ch) {
                if m > self.now {
                    break;
                }
                self.tpu[ch].start = m;
                let a = base + TSR;
                let v = self.reg(a) | 1;
                self.regs.insert(a, v);
            }
        }
    }

    /// Collect interrupts that are due at `self.now`.
    fn collect(&mut self) {
        self.update_timers();
        for (ch, irq) in [(0, Irq::TimerX), (1, Irq::TimerY)] {
            let b = TPU_BASE[ch];
            if self.reg(b + TSR) & 1 != 0
                && self.reg(b + TIER) & 1 != 0
                && !self.pending.contains(&irq)
            {
                self.pending.push_back(irq);
            }
        }
        if self.now >= self.next_tick {
            self.next_tick = self.now - self.now % MS + MS;
            if self.tick_enabled() {
                self.pending.push_back(Irq::Tick);
            }
        }
        if !self.key_irq_sent && self.key_down() && self.reg(INTC_IER) & 4 != 0 {
            self.key_irq_sent = true;
            self.pending.push_back(Irq::Key);
        }
        self.usb_host();
        if (self.usb_isr | USB_ISR_STATIC) & self.usb_ier() != 0
            && !self.pending.contains(&Irq::Usb)
        {
            self.pending.push_back(Irq::Usb);
        }
        let scr = self.reg(SCI_SCR);
        let ssr = self.reg(SCI_SSR);
        if !self.usb && self.now >= self.next_rx && ssr & SSR_RDRF == 0 && scr & SCR_RIE != 0 {
            if let Some(c) = self.input.pop_front() {
                self.regs.insert(SCI_RDR, c);
                self.regs.insert(SCI_SSR, ssr | SSR_RDRF);
                self.next_rx = self.now + BYTE_TIME;
                self.last_activity = self.now;
            } else if self.input_done_at.is_none() {
                self.input_done_at = Some(self.now);
            }
        }
        let ssr = self.reg(SCI_SSR);
        if ssr & SSR_RDRF != 0 && scr & SCR_RIE != 0 && !self.pending.contains(&Irq::SciRxi) {
            self.pending.push_back(Irq::SciRxi);
        }
        if ssr & SSR_TDRE != 0 && scr & SCR_TIE != 0 && !self.pending.contains(&Irq::SciTxi) {
            self.pending.push_back(Irq::SciTxi);
        }
        if ssr & SSR_TEND != 0 && scr & SCR_TEIE != 0 && !self.pending.contains(&Irq::SciTei) {
            self.pending.push_back(Irq::SciTei);
        }
    }

    /// Advance the clock to the next event.
    fn advance(&mut self) {
        let mut t = self.next_tick;
        for ch in 0..2 {
            if let Some(m) = self.next_match(ch) {
                t = t.min(m);
            }
        }
        if self.usb && self.usb_next > self.now {
            t = t.min(self.usb_next);
        }
        if !self.usb && !self.input.is_empty() && self.reg(SCI_SCR) & SCR_RIE != 0 {
            t = t.min(self.next_rx.max(self.now));
        }
        if !self.key_irq_sent && self.reg(INTC_IER) & 4 != 0 {
            t = t.min(self.key.0.max(self.now));
        }
        if self.key_down() {
            t = t.min(self.key.1);
        }
        self.now = t.max(self.now);
        self.check_done();
    }

    fn check_done(&mut self) {
        let quiet = 5000 * MS;
        let done = match self.input_done_at {
            Some(t) => self.now > t + quiet && self.now > self.last_activity + quiet,
            None => false,
        };
        if !done && self.now <= self.max_time {
            return;
        }
        let out = Output {
            paths: std::mem::take(&mut self.paths),
            replies: std::mem::take(&mut self.replies),
            seconds: self.now as f64 / PHI as f64,
            half_steps: self.moves,
            timed_out: !done,
        };
        if let Some(tx) = self.done.take() {
            let _ = tx.send(out);
        }
        // The firmware never returns: park its thread for good.
        loop {
            std::thread::park();
        }
    }

    fn reply(&mut self, c: u8) {
        self.replies.push(c);
        if self.echo {
            let _ = std::io::stderr().write_all(&[c]);
        }
    }

    fn latch(&mut self, axis: usize, v: u16) {
        let Some(i) = PHASES.iter().position(|&p| p as u16 == v & 0x1f) else {
            return;
        };
        let a = &mut self.axes[axis];
        if let Some(prev) = a.phase {
            // shortest way round the phase cycle; a jump of more than one half-step happens
            // when the firmware redefines the motor position (e.g. after homing)
            let d = ((i + 8 - prev) % 8) as i64;
            a.pos += if d > 4 { d - 8 } else { d };
        }
        a.phase = Some(i);
        if a.pos % 200 == 0 {
            self.trace(if axis == 0 { "step x" } else { "step y" });
        }
        self.last_activity = self.now;
        self.moves += 1;
        self.record();
    }

    fn record(&mut self) {
        let p = (self.axes[0].pos, self.axes[1].pos);
        if self.pen_down {
            match self.paths.last_mut() {
                Some(path) if path.last() != Some(&p) => path.push(p),
                _ => {}
            }
        }
    }

    fn trace(&self, what: &str) {
        if std::env::var_os("CC100_TRACE").is_some() {
            eprintln!(
                "[{:10.4}] x={:6} y={:6} {what}",
                self.now as f64 / PHI as f64,
                self.axes[0].pos,
                self.axes[1].pos
            );
        }
    }

    fn set_pen(&mut self, down: bool) {
        if down != self.pen_down {
            self.trace(if down { "pen down" } else { "pen up" });
        }
        if down && !self.pen_down {
            self.paths.push(vec![(self.axes[0].pos, self.axes[1].pos)]);
        }
        self.pen_down = down;
    }
}

impl Hal for Board {
    fn read8(&mut self, addr: u32) -> u8 {
        self.update_timers();
        match addr {
            PORT_KEY => self.reg(addr) & !1 | !self.key_down() as u8, // bit 0 = 0 while pressed
            PORT_HOME => self.reg(addr) & !8 | ((self.axes[1].pos <= HOME_Y) as u8) << 3,
            PORT_UWIRE_DO => {
                self.reg(addr) & !UW_DO | if self.eeprom.read_do() { UW_DO } else { 0 }
            }
            ADDRA => 0xc8, // sensor: white paper (800 << 6)
            0xffff91 => 0x00,
            ADCSR => self.reg(addr) | 0x80, // conversion always done
            USB_ISR..=0xc000c3 => {
                ((self.usb_isr | USB_ISR_STATIC) >> (8 * (3 - (addr - USB_ISR)))) as u8
            }
            USB_EP1_OUT_CNT => (self.packet.len() - self.packet_pos.min(self.packet.len())) as u8,
            USB_EP1_OUT_FIFO => {
                let c = self.packet.get(self.packet_pos).copied().unwrap_or(0);
                self.packet_pos += 1;
                c
            }
            USB_TRIG => 0,
            SCI_SSR => self.reg(addr) | SSR_TDRE | SSR_TEND,
            _ => self.reg(addr),
        }
    }

    fn write8(&mut self, addr: u32, v: u8) {
        self.update_timers();
        match addr {
            TSTR => {
                if v != self.reg(TSTR) {
                    self.trace(&format!("TSTR={v:02x}"));
                }
                for ch in 0..2 {
                    if v & (2 << ch) != 0 && !self.timer_running(ch) {
                        self.tpu[ch].start = self.now;
                    }
                }
            }
            SCI_TDR => self.reply(v),
            // transmission is instantaneous: TDRE and TEND always read back set
            SCI_SSR => {
                self.regs.insert(addr, v | SSR_TDRE | SSR_TEND);
                return;
            }
            DADR0 => self.set_pen(v != 0),
            PORT_UWIRE => self.eeprom.pins(v),
            USB_ISR..=0xc000c3 => {
                // write 0 to clear
                let sh = 8 * (3 - (addr - USB_ISR));
                self.usb_isr &= (v as u32) << sh | !(0xff << sh);
                return;
            }
            USB_TRIG => {
                if v & 0x20 != 0 {
                    // EP1 OUT FIFO re-armed: packet consumed
                    self.usb_isr &= !USB_BULK_OUT;
                    self.packet.clear();
                    self.usb_next = self.now + PACKET_TIME;
                }
                return;
            }
            USB_EP2_IN_FIFO => {
                self.reply(v);
                return;
            }
            _ => {}
        }
        self.regs.insert(addr, v);
    }

    fn write16(&mut self, addr: u32, v: u16) {
        self.update_timers();
        match addr {
            LATCH_X => self.latch(0, v),
            LATCH_Y => self.latch(1, v),
            _ => {
                for (ch, base) in TPU_BASE.into_iter().enumerate() {
                    if addr == base + TGRA {
                        self.tpu[ch].tgra = v;
                    }
                    if addr == base + TCNT {
                        self.tpu[ch].start = self.now - v as u64;
                    }
                }
                self.write8(addr, (v >> 8) as u8);
                self.write8(addr + 1, v as u8);
                return;
            }
        }
        self.regs.insert(addr, (v >> 8) as u8);
        self.regs.insert(addr + 1, v as u8);
    }

    fn poll_irq(&mut self) -> Option<Irq> {
        self.collect();
        if let Some(irq) = self.pending.pop_front() {
            self.advanced = false;
            return Some(irq);
        }
        if self.advanced {
            self.advanced = false;
            return None;
        }
        self.advance();
        self.advanced = true;
        self.collect();
        self.pending.pop_front()
    }
}

/// Drop points that lie on a straight line between their neighbours.
pub fn simplify(path: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut out: Vec<(i64, i64)> = Vec::new();
    for &p in path {
        if out.len() >= 2 {
            let (a, b) = (out[out.len() - 2], out[out.len() - 1]);
            if (b.0 - a.0) * (p.1 - b.1) == (b.1 - a.1) * (p.0 - b.0)
                && (b.0 - a.0) * (p.0 - b.0) + (b.1 - a.1) * (p.1 - b.1) >= 0
            {
                out.pop();
            }
        }
        out.push(p);
    }
    out
}

/// Simulation settings.
#[derive(Clone, Debug)]
pub struct Options {
    /// Send the job over USB (true) or RS-232 (false).
    pub usb: bool,
    /// Hold the power key for 12 s: the firmware homes and plays its ROM demo first.
    pub demo: bool,
    /// Copy replies to stderr as they are sent.
    pub echo: bool,
    /// Give up after this many simulated seconds.
    pub max_seconds: u64,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            usb: true,
            demo: false,
            echo: false,
            max_seconds: 3600,
        }
    }
}

/// What the plotter did.
#[derive(Clone, Debug, Default)]
pub struct Output {
    /// Pen-down paths in motor counts (0.05 mm): x = carriage, y = media feed.
    pub paths: Vec<Vec<(i64, i64)>>,
    /// Bytes sent back to the host.
    pub replies: Vec<u8>,
    /// Simulated time.
    pub seconds: f64,
    /// Half-steps of both motors.
    pub half_steps: u64,
    /// The time limit was reached before the plotter went idle.
    pub timed_out: bool,
}

impl Output {
    /// Pen-down paths with collinear points removed, in millimetres.
    pub fn paths_mm(&self) -> Vec<Vec<(f64, f64)>> {
        self.paths
            .iter()
            .filter(|p| p.len() >= 2)
            .map(|p| {
                simplify(p)
                    .into_iter()
                    .map(|(x, y)| (x as f64 * 0.05, y as f64 * 0.05))
                    .collect()
            })
            .collect()
    }

    /// The pen-down paths as SVG, in millimetres.
    pub fn svg(&self) -> String {
        let paths = self.paths_mm();
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for &(x, y) in paths.iter().flatten() {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        if x0 > x1 {
            (x0, y0, x1, y1) = (0.0, 0.0, 0.0, 0.0);
        }
        let (w, h) = (x1 - x0 + 2.0, y1 - y0 + 2.0);
        let mut s = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.2}mm\" height=\"{h:.2}mm\" viewBox=\"{:.2} {:.2} {w:.2} {h:.2}\">\n",
            x0 - 1.0,
            y0 - 1.0
        );
        s += "<g fill=\"none\" stroke=\"black\" stroke-width=\"0.2\" stroke-linecap=\"round\" stroke-linejoin=\"round\">\n";
        for path in &paths {
            s += "<polyline points=\"";
            for (x, y) in path {
                s += &format!("{x:.2},{y:.2} ");
            }
            s += "\"/>\n";
        }
        s += "</g>\n</svg>\n";
        s
    }
}

/// Boot the firmware on a simulated board, power it on, send `input` and return what the
/// plotter did once it has been idle for 5 s.
pub fn run(input: Vec<u8>, opts: Options) -> Output {
    run_firmware(input, opts, |board| {
        let mut cc = Box::new(Cc100::new(board));
        cc.run()
    })
}

/// [`run`] with another firmware on the board, such as the C translation. The EEPROM is still
/// formatted by this port's routines.
pub fn run_firmware(input: Vec<u8>, opts: Options, firmware: fn(Board) -> !) -> Output {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("cc100".into())
        .stack_size(64 << 20)
        .spawn(move || {
            // A factory-formatted EEPROM, written by the firmware's own routines:
            // `eeprom_format(0)` (erase all, device defaults, user defaults) without its final
            // endless LED blink.
            let mut cc = Box::new(Cc100::new(Board::new(Vec::new(), opts.usb)));
            cc.tick_timer_init();
            cc.eeprom_erase_all();
            cc.eeprom_load_defaults();
            cc.eeprom_format(10000);
            let eeprom = std::mem::replace(&mut cc.hal.eeprom, Eeprom::new());
            let mut board = Board::new(input, opts.usb);
            board.eeprom = eeprom;
            board.echo = opts.echo;
            board.done = Some(tx);
            board.max_time = opts.max_seconds * 1000 * MS;
            // short press: power on; more than ~10 s also plays the ROM demo
            let hold = if opts.demo { 12_000 * MS } else { 100 * MS };
            board.press_key(200 * MS, hold);
            firmware(board)
        })
        .expect("spawn firmware thread");
    rx.recv().expect("firmware thread ended without a result")
}
