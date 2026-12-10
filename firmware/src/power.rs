//! Startup, main, tick timer, delays, thermal model, power key, power off (boot.c, subsys_F.c).
//!
//! Interrupt model. The firmware runs the H8S in interrupt control mode 2 (SYSCR = 0x21): the
//! mask is EXR I2..I0, and the priorities programmed by `hw_init_bus_ports` (IPRx at
//! 0xFFFEC0..0xFFFECC) are: TPU X/Y timers 7, USB 6, SCI0 3, TMR0 tick 2, power key (IRQ2) 1.
//! The code sets EXR explicitly (`ldc rN,exr`) around critical sections and, importantly, sets it
//! to 0 inside handlers that never return (the power key ISR runs `gpgl_loop` from interrupt
//! context). [`Cc100::imask_set`] maps those writes onto the cooperative model of `lib.rs`.

use crate::{Cc100, Hal};

/// Port with the panel/power key: bit 0, **active low** (0 = pressed). The decompile shows the
/// test inverted (Ghidra models H8 `btst` with the wrong Z polarity); the disassembly is clear.
pub const PORT_KEY: u32 = 0xffffbe;
/// Busy/power LED: bit 3, active low (0 = lit).
pub const PORT_LED: u32 = 0xffff09;
/// Factory test jumpers / DIP switches: bits 5..2.
pub const PORT_JUMPERS: u32 = 0xffffb2;
/// Output port: bit 4 cleared on power down; mirrored from the key by factory test 9.
pub const PORT_FF06: u32 = 0xffff06;
/// Output port: bit 2 set on power down, cleared on power up (service `z1`/`z2` set bits 1/2).
pub const PORT_FF0E: u32 = 0xffff0e;
/// Output port: bit 6 cleared at init and on power off.
pub const PORT_FF02: u32 = 0xffff02;
/// IRQ enable register (IER): bit 2 = IRQ2, the power key. 4 = enabled, 0 = disabled.
pub const IER: u32 = 0xfffe14;
/// IRQ status register (ISR): bit 2 = IRQ2 request flag, cleared by the key ISR.
pub const ISR: u32 = 0xfffe15;
/// Module stop control A: bit 4 = TMR0/TMR1 (cleared = running).
pub const MSTPCRA: u32 = 0xfffde8;
/// Module stop control B: bit 0 = USB block, bit 7 set on power off.
pub const MSTPCRB: u32 = 0xfffde9;
/// TMR0 control register: 0x4A = CMIEA | clear on compare match A | clock phi/64.
pub const TMR0_TCR: u32 = 0xffff68;
/// TMR0 control/status: bit 6 CMFA, cleared by the tick ISR.
pub const TMR0_TCSR: u32 = 0xffff6a;
/// TMR0 time constant A: 250 -> 16 MHz / 64 / 250 = 1 kHz.
pub const TMR0_TCORA: u32 = 0xffff6c;
/// D/A channel driving the tool solenoid (8 bit).
pub const DA_SOLENOID: u32 = 0xfffdac;
/// External latch: motor current, bits 3..2 X, 1..0 Y (0x0A run, 0x0F off). 16-bit write.
pub const LATCH_CURRENT: u32 = 0x600010;
/// USB controller: bit 0 = soft disconnect.
pub const USB_CTRL: u32 = 0xc00080;
/// USB controller interrupt enable (32 bit, big-endian); bit 0 lives in byte 0xC000C7.
pub const USB_IER: u32 = 0xc000c4;
/// USB controller register written with 0x36 at power up.
pub const USB_REG86: u32 = 0xc00086;
/// TPU channel X/Y timer control/status bytes written at power down (0x40) and their 16-bit
/// counters cleared; TSTR-like register 0xFFFEB0 bits 1,2 (channel start) cleared.
pub const TPU_X_FF24: u32 = 0xffff24;
pub const TPU_X_TCNT: u32 = 0xffff26;
pub const TPU_Y_FF34: u32 = 0xffff34;
pub const TPU_Y_TCNT: u32 = 0xffff36;
pub const TPU_TSTR: u32 = 0xfffeb0;

/// Return address of `jsr main` in `reset` (0x400), recorded by `save_return_addr`.
const RESET_RET_ADDR: u32 = 0x412;
/// SP seen by `record_stack_ptr` when called from `main` (reset SP 0xFFEFB0, push er6,
/// jsr main, push er6, jsr).
const MAIN_STACK_PTR: u32 = 0xffefa0;

/// RAM private to this subsystem (globals not in `Globals`).
#[derive(Default)]
pub struct State {
    /// 0xffb37e: countdown of `delay_ticks_jog`, decremented by the tick ISR
    pub jog_delay: i16,
    /// 0xffb380: ms since the last activity (wraps into `idle_minutes` every 60001 ticks)
    pub idle_ticks: u16,
    /// 0xffb382: idle minutes
    pub idle_minutes: u16,
    /// 0xffb384: tick prescaler for `thermal_protect` (every 101 ticks)
    pub thermal_ticks: u16,
    /// 0xffb386: tick prescaler for the LED blink (every 501 ticks)
    pub blink_ticks: u16,
    /// 0xffb388: power-save idle minutes (EEPROM word 0x1a, service `g10`)
    pub idle_limit: u16,
    // 0xffb38a / 0xffb38e motor heat integrators: `self.g.heat_x` / `heat_y`
    /// 0xffb392: solenoid heat integrator
    pub heat_solenoid: i32,
    /// 0xffb398
    pub boot_key_ticks: i16,
    /// 0xffb39a
    pub boot_key_seen: i16,
    /// 0xffefba: return address of the caller of `main`, never read
    pub boot_caller_ret: u32,
}

impl<H: Hal> Cc100<H> {
    /// Model of an `ldc rN,exr` that sets the interrupt mask level. Level 0 or 1 lets the
    /// interrupts that matter (tick, SCI, USB, motor timers) through, so `idle` may deliver them
    /// again even inside a handler; level 2 and above masks the tick and is treated as "all
    /// masked". The power key (level 1) nests only when the board raises `Irq::Key`, which it
    /// must only do while IER bit 2 is set.
    pub(crate) fn imask_set(&mut self, level: u8) {
        self.in_irq = level >= 2;
    }

    fn port_bset(&mut self, addr: u32, mask: u8) {
        let v = self.hal.read8(addr);
        self.hal.write8(addr, v | mask);
    }

    fn port_bclr(&mut self, addr: u32, mask: u8) {
        let v = self.hal.read8(addr);
        self.hal.write8(addr, v & !mask);
    }

    /// 0x238ec `_INITSCT`: clear BSS 0xFFB048..0xFFC230 and copy `.data` to 0xFFC230.
    /// The 6 KiB work buffer at 0xFFC800 is outside both and is kept.
    fn initsct(&mut self) {
        self.g = crate::Globals::default();
        self.g.init_data(crate::rom::INIT_DATA);
        self.control = Default::default();
        self.cutoff = Default::default();
        self.device = Default::default();
        self.dump = Default::default();
        self.eeprom = Default::default();
        self.font = Default::default();
        self.input = Default::default();
        self.math = Default::default();
        self.motion = Default::default();
        self.pipeline = Default::default();
        self.plot = Default::default();
        self.power = Default::default();
        self.regmark = Default::default();
        self.service = Default::default();
    }

    /// 0x13940 `main`: hardware init, startup sequence, then `gpgl_loop` forever.
    ///
    /// `main` itself ends in `power_off(0)`: the plotter boots into the soft-off state and spins
    /// there. The power key interrupt (`power_key_isr`) powers up and enters `gpgl_loop` through
    /// `warm_restart` / `enter_gpgl`, from interrupt context.
    pub fn fw_main(&mut self) -> ! {
        // orc #0x80,ccr: no effect on masking in interrupt control mode 2
        self.power.boot_caller_ret = RESET_RET_ADDR; // 0x1f644 save_return_addr
        self.hw_init_bus_ports(0);
        self.initsct(); // 0x238ec _INITSCT
                        // 0x1f660: empty
        self.g.boot_stack_ptr = MAIN_STACK_PTR; // 0x1f656 record_stack_ptr
        self.tick_timer_init();
        self.eeprom_check_format();
        self.workbuf_init();
        self.rx_init();
        self.usb_tx_idle();
        self.sci0_init();
        self.g.usb_suspended = 0; // really: soft power-off flag
        self.g.motion_test_mode = 0;
        // andc #0x7f,ccr; EXR = 0: all interrupts enabled
        self.imask_set(0);
        self.g.cur_pen = 1;
        self.motion_init();
        self.settings_apply();
        self.solenoid_init();
        self.pen_reset();
        self.select_pen_params();
        self.sensor_init();
        if self.hal.read8(PORT_JUMPERS) & 0x3c != 0 {
            self.factory_test_select();
        }
        self.power_off(0); // boot into soft-off; the power key starts gpgl_loop
                           // main returned: reset executes `sleep`
        loop {
            self.idle();
        }
    }

    /// 0x0739c: system, bus, interrupt-priority and port set-up.
    pub fn hw_init_bus_ports(&mut self, keep_port: i16) {
        let w = |s: &mut Self, a: u32, v: u8| s.hal.write8(a, v);
        w(self, 0xfffde6, 0x00); // SCKCR
        w(self, 0xfffdec, 0x03); // LPWRCR
        w(self, 0xfffde5, 0x21); // SYSCR: interrupt control mode 2, RAM enabled
        w(self, 0xfffde4, 0xd8); // SBYCR
        w(self, 0xfffde8, 0xff); // MSTPCRA..C: all modules stopped
        w(self, 0xfffde9, 0xff);
        w(self, 0xfffdea, 0xff);
        w(self, 0xfffed0, 0x40); // bus width / wait state control
        w(self, 0xfffed1, 0x41);
        w(self, 0xfffed2, 0x00);
        w(self, 0xfffed3, 0x00);
        w(self, 0xfffed4, 0x00);
        w(self, 0xfffed5, 0x08);
        w(self, 0xfffdeb, 0x0a); // PFCR
        w(self, 0xfffe30, 0xee); // port data direction registers
        w(self, 0xfffe32, 0x41);
        w(self, 0xfffe46, 0x00);
        w(self, 0xfffe36, 0x14);
        w(self, 0xfffe39, 0x0c);
        w(self, 0xfffe47, 0x00);
        w(self, 0xfffe3b, 0xff);
        w(self, 0xfffe3e, 0x06);
        w(self, 0xfffe3f, 0x1e);
        // IPRA..IPRM interrupt priorities: IRQ2 (key) 1, TPU X/Y 7, TMR0 2, SCI0 3, USB 6
        w(self, 0xfffec0, 0x00);
        w(self, 0xfffec1, 0x10);
        w(self, 0xfffec2, 0x00);
        w(self, 0xfffec3, 0x00);
        w(self, 0xfffec4, 0x00);
        w(self, 0xfffec5, 0x07);
        w(self, 0xfffec6, 0x70);
        w(self, 0xfffec8, 0x20);
        w(self, 0xfffec9, 0x03);
        w(self, 0xfffeca, 0x00);
        w(self, 0xfffecc, 0x60);
        w(self, 0xfffe12, 0x10); // ISCRH/ISCRL: IRQ sense control
        w(self, 0xfffe13, 0x00);
        w(self, ISR, 0x00);
        // IER: IRQ2 (power key) enabled, unless an external loader keeps it off
        w(self, IER, if keep_port == 0 { 4 } else { 0 });
        self.port_bclr(PORT_FF02, 0x40);
    }

    /// 0x12a2e: TMR0 = phi/64, clear on compare A, CMIA interrupt, TCORA = 250 -> 1 kHz.
    pub fn tick_timer_init(&mut self) {
        self.power.idle_ticks = 0;
        self.power.idle_minutes = 0;
        self.power.thermal_ticks = 0;
        self.power.blink_ticks = 0;
        self.g.heat_y = 0;
        self.g.heat_x = 0;
        self.power.heat_solenoid = 0;
        self.port_bclr(MSTPCRA, 0x10); // start TMR0/1
        self.hal.write8(TMR0_TCORA, 0xfa);
        self.hal.write8(TMR0_TCR, 0x4a);
        self.hal.write8(TMR0_TCSR, 0);
    }

    /// 0x12a88
    pub fn idle_timer_reset(&mut self) {
        self.imask_set(2);
        self.power.idle_ticks = 0;
        self.power.idle_minutes = 0;
        self.imask_set(0);
    }

    /// 0x12ab4
    pub fn idle_timer_reset2(&mut self) {
        self.power.idle_ticks = 0;
        self.power.idle_minutes = 0;
    }

    /// One heat integrator step for a motor current selector (0 = full current .. 3 = standby).
    fn heat_step(acc: i32, sel: u16) -> i32 {
        let acc = match sel {
            0 => acc.wrapping_add(4),
            1 => acc.wrapping_add(2),
            2 => {
                if acc < 0x93a9 {
                    acc.wrapping_add(2)
                } else {
                    acc.wrapping_sub(2)
                }
            }
            _ => {
                if acc < 0x93a9 {
                    acc.wrapping_sub(4)
                } else {
                    acc.wrapping_sub(6)
                }
            }
        };
        if acc < 0 {
            0
        } else {
            acc
        }
    }

    /// 0x12b18: thermal model, run every 101 ticks from the tick ISR.
    pub fn thermal_protect(&mut self) {
        if self.g.motion_test_mode != 0 {
            return;
        }
        let shadow = self.g.port600010_shadow as u16;
        self.g.heat_x = Self::heat_step(self.g.heat_x, (shadow >> 2) & 3);
        if self.g.heat_x > 54000 {
            self.power_off(1);
        }
        let shadow = self.g.port600010_shadow as u16;
        self.g.heat_y = Self::heat_step(self.g.heat_y, shadow & 3);
        if self.g.heat_y > 54000 {
            self.power_off(1);
        }
        // solenoid: (D/A - 180) / 10 per step, at least -2
        let mut delta = (self.hal.read8(DA_SOLENOID) as i16 - 0xb4) / 10;
        if delta < -2 {
            delta = -2;
        }
        self.power.heat_solenoid = self.power.heat_solenoid.wrapping_add(delta as i32);
        if self.power.heat_solenoid < 0 {
            self.power.heat_solenoid = 0;
        }
        if self.power.heat_solenoid > 0xa8c0 {
            self.power_off(1);
        }
    }

    /// 0x12d7a: TMR0 compare-match A interrupt (vector 64), 1 ms.
    pub fn timer_tick_isr(&mut self) {
        self.port_bclr(TMR0_TCSR, 0x40); // clear CMFA
        if self.g.delay_counter != 0 {
            self.g.delay_counter -= 1;
        }
        if self.power.jog_delay != 0 {
            self.power.jog_delay -= 1;
        }
        let t = self.power.idle_ticks;
        self.power.idle_ticks = t.wrapping_add(1);
        if t > 60000 {
            self.power.idle_ticks = 0;
            self.power.idle_minutes = self.power.idle_minutes.wrapping_add(1);
            if self.power.idle_minutes >= self.power.idle_limit {
                // power save: all motor windings off
                self.g.port600010_shadow = 0xf;
                self.hal
                    .write16(LATCH_CURRENT, self.g.port600010_shadow as u16);
            }
        }
        self.power.thermal_ticks = self.power.thermal_ticks.wrapping_add(1);
        if self.power.thermal_ticks > 100 {
            self.power.thermal_ticks = 0;
            self.thermal_protect();
        }
        self.power.blink_ticks = self.power.blink_ticks.wrapping_add(1);
        if self.power.blink_ticks > 500 {
            self.power.blink_ticks = 0;
            if self.g.usb_suspended == 0 {
                if self.g.rx_count == 0 {
                    self.port_bclr(PORT_LED, 0x08); // steady on
                } else {
                    let v = self.hal.read8(PORT_LED);
                    self.hal.write8(PORT_LED, v ^ 0x08); // blink while data is pending
                }
            }
        }
        self.usb_rx_flow_check();
    }

    /// 0x12e66: wait `ticks` ms; the tick ISR counts `delay_counter` down.
    pub fn delay_ticks(&mut self, ticks: i16) {
        self.g.delay_counter = ticks;
        while self.g.delay_counter != 0 {
            self.idle();
        }
    }

    /// 0x12e88: like `delay_ticks`, but serves remote jog requests meanwhile.
    pub fn delay_ticks_jog(&mut self, ticks: i16) {
        self.power.jog_delay = ticks;
        while self.power.jog_delay != 0 {
            if self.g.jog_keys != 0 {
                self.jog_with_keys();
                self.power.jog_delay = 5;
            }
            self.idle();
        }
    }

    /// 0x12ec0: enter the soft-off state; `error != 0` is the overheat shutdown (LED double
    /// flash forever). Returns only if already off; otherwise spins until the power key ISR
    /// takes over.
    pub fn power_off(&mut self, error: i16) {
        if self.g.usb_suspended != 0 {
            return;
        }
        self.imask_set(7);
        self.g.usb_suspended = 1;
        self.g.pending_up = 0;
        self.g.deferred_valid = 0;
        self.g.overcut_pending = 0;
        self.power_down_hw();
        self.port_bset(USB_CTRL, 0x01); // soft-disconnect from the bus
        self.port_bclr(PORT_FF02, 0x40);
        self.port_bset(MSTPCRB, 0x80);
        self.port_bset(MSTPCRB, 0x01); // USB block stopped
        self.imask_set(0); // the power key (IRQ2) can now interrupt
        if error != 0 {
            loop {
                self.port_bclr(PORT_LED, 0x08);
                self.spin_delay(100);
                self.port_bset(PORT_LED, 0x08);
                self.spin_delay(100);
                self.port_bclr(PORT_LED, 0x08);
                self.spin_delay(100);
                self.port_bset(PORT_LED, 0x08);
                self.spin_delay(1000);
            }
        }
        loop {
            self.idle(); // wait for power_key_isr
        }
    }

    /// 0x12f64
    pub fn power_down_hw(&mut self) {
        self.g.port600010_shadow = 0xf;
        self.hal
            .write16(LATCH_CURRENT, self.g.port600010_shadow as u16);
        self.hal.write8(DA_SOLENOID, 0);
        self.port_bset(PORT_FF0E, 0x04);
        self.port_bset(PORT_LED, 0x08); // LED off
        self.port_bclr(PORT_FF06, 0x10);
        self.hal.write8(TPU_X_FF24, 0x40);
        self.hal.write8(TPU_Y_FF34, 0x40);
        self.port_bclr(TPU_TSTR, 0x06); // stop both axis timers
        self.hal.write16(TPU_X_TCNT, 0);
        self.hal.write16(TPU_Y_TCNT, 0);
    }

    /// 0x12fb8
    pub fn power_up_hw(&mut self) -> i16 {
        self.g.port600010_shadow = 10; // both motors at standby current
        self.hal
            .write16(LATCH_CURRENT, self.g.port600010_shadow as u16);
        self.port_bclr(PORT_FF0E, 0x04);
        self.port_bclr(PORT_LED, 0x08); // LED on
        self.power.idle_ticks = 0;
        self.power.idle_minutes = 0;
        0
    }

    /// Sample the key 100 times, one `spin_delay(1)` apart. True if it read pressed (bit 0 low)
    /// at least once.
    fn key_chunk_held(&mut self) -> bool {
        let mut held = false;
        for _ in 0..100 {
            if self.hal.read8(PORT_KEY) & 1 == 0 {
                held = true;
            }
            self.spin_delay(1);
        }
        held
    }

    /// 0x12ff2: power key interrupt (IRQ2, vector 18). Never returns: it either powers off
    /// (spinning in `power_off`) or powers up and enters `gpgl_loop` via `warm_restart`.
    pub fn power_key_isr(&mut self) {
        let mut chunks: i16 = 0;
        // Accepted at EXR level 1 (IRQ2 priority 1): every other source still preempts it.
        self.imask_set(1);
        self.port_bclr(ISR, 0x04); // clear the IRQ2 request flag
        if self.g.usb_suspended == 0 {
            // on -> off: wait until the key has been released for a whole chunk
            self.spin_delay(100);
            self.hal.write8(IER, 0);
            while self.key_chunk_held() {}
            self.hal.write8(IER, 4);
            self.power_off(0);
        } else {
            // off -> on: count how long the key is held (chunks of 100 samples, max 51)
            self.hal.write8(IER, 0);
            loop {
                let held = self.key_chunk_held();
                chunks += 1;
                if chunks > 0x33 {
                    chunks = 0x33;
                }
                if !held {
                    break;
                }
            }
            self.hal.write8(IER, 4);
            self.workbuf_init();
            self.g.usb_tx_remaining = 0;
            self.power_up_hw();
            self.g.usb_suspended = 0;
            // USB power-up, the same sequence as in boot_wait_key
            self.port_bclr(USB_IER + 3, 0x01);
            self.g.usb_ier_shadow = self.hal.read32(USB_IER) | 10;
            self.g.usb_cfg_pending = 1;
            self.imask_set(6);
            self.port_bclr(MSTPCRB, 0x01); // USB block running
            self.hal.write8(USB_REG86, 0x36);
            self.imask_set(1);
            if chunks > 0x32 {
                // long press: home and run the ROM demo
                self.home_carriage();
                self.demo_run();
            }
            self.warm_restart();
        }
    }

    /// 0x13164: busy delay of `n` x ~2 ms (`spin_nop` runs 1000 iterations of ~32 states at
    /// 16 MHz).
    pub fn spin_delay(&mut self, n: i16) {
        let mut n = n;
        loop {
            let c = n;
            n = n.wrapping_sub(1);
            if c == 0 {
                break;
            }
            self.spin_nop();
        }
    }

    /// 0x1318a: calibrated busy loop. The original takes the iteration count (always 1000 from
    /// `spin_delay`) and spins on `inc`/`dec` pairs, about 2 ms. Here it is one `idle`.
    pub fn spin_nop(&mut self) {
        self.idle();
    }

    /// 0x137c4
    pub fn enter_gpgl(&mut self) {
        self.g.service_mode = 0;
        self.g.rx_starved = 0;
        self.home_carriage();
        self.load_cutter_offset();
        self.gpgl_loop(); // never returns
    }

    /// 0x137ec: alternative application entry (only via the entry table at 0x4000, entry 10).
    /// Waits for the key, does the full init, homes, then runs the demo (key pressed during the
    /// second second) or the endless motion test.
    pub fn boot_wait_key(&mut self) {
        self.power.boot_caller_ret = RESET_RET_ADDR; // TODO: caller unknown (a boot loader)
        self.hw_init_bus_ports(1);
        self.hal.write8(PORT_LED, 0);
        self.initsct();
        self.g.boot_stack_ptr = MAIN_STACK_PTR; // TODO: SP depends on the unknown caller
        self.tick_timer_init();
        self.eeprom_check_format();

        // wait until the key has read released for 100 consecutive ticks
        self.power.boot_key_ticks = 0;
        while self.power.boot_key_ticks < 100 {
            self.delay_ticks(1);
            if self.hal.read8(PORT_KEY) & 1 == 0 {
                self.power.boot_key_ticks = 0; // pressed: restart the count
            } else {
                self.power.boot_key_ticks += 1;
            }
        }
        // then watch it for 1 s
        self.power.boot_key_seen = 0;
        self.power.boot_key_ticks = 0;
        while self.power.boot_key_ticks < 1000 {
            self.delay_ticks(1);
            if self.hal.read8(PORT_KEY) & 1 == 0 {
                self.power.boot_key_seen = 1;
            }
            self.power.boot_key_ticks += 1;
        }

        self.hal.write8(IER, 4);
        self.workbuf_init();
        self.rx_init();
        self.g.usb_tx_remaining = 0;
        self.port_bclr(USB_IER + 3, 0x01);
        self.g.usb_ier_shadow = self.hal.read32(USB_IER) | 10;
        self.g.usb_cfg_pending = 1;
        self.port_bclr(MSTPCRB, 0x01);
        self.hal.write8(USB_REG86, 0x36);
        self.sci0_init();
        self.g.usb_suspended = 0;
        self.g.motion_test_mode = 0;
        self.imask_set(0);
        self.motion_init();
        self.settings_apply();
        self.solenoid_init();
        self.pen_reset();
        self.select_pen_params();
        self.sensor_init();
        self.home_carriage();
        if self.power.boot_key_seen != 0 {
            self.demo_run(); // self test + ROM GP-GL job
        } else {
            self.test_motion_loop(); // endless
        }
    }

    /// 0x139ce: software part of init, then `enter_gpgl`.
    pub fn warm_restart(&mut self) {
        // 0x1f644 save_return_addr / 0x1f656 record_stack_ptr: the real values depend on the
        // interrupt nesting (SP is not modelled); the values recorded by main are kept.
        self.sci0_init();
        self.g.reply_via_sci = 0;
        // andc #0x7f,ccr; EXR = 0 (twice): from here on everything preempts, even when called
        // from the power key ISR, which never returns.
        self.imask_set(0);
        self.imask_set(0);
        self.imask_set(6);
        self.rx_init();
        self.imask_set(0);
        self.motion_init();
        self.settings_apply();
        self.solenoid_init();
        self.pen_reset();
        self.select_pen_params();
        self.sensor_init();
        self.enter_gpgl();
    }
}
