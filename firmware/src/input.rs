//! Receive buffer, USB/SCI input ISRs, number parsing, replies, GP-GL main loop, no-op commands,
//! USB device driver (input.c, parts of subsys_E.c).
//!
//! Bytes from the host arrive through two interrupt paths and land in one receive ring buffer
//! (`rx_buf_base`.., offsets into [`Cc100::workbuf`]):
//!
//! * USB: an external function controller at 0xC00000. `usb_isr` dispatches on its interrupt
//!   status through the event table at ROM 0x290D2; bulk OUT data is read by `usb_bulk_out_rx`,
//!   which also handles the immediate `ESC n` sequences.
//! * RS-232: on-chip SCI0, `sci0_rxi_isr`, with its own small ESC state machine.
//!
//! The parser (`gpgl_loop`) pulls bytes with `rx_peek`/`rx_getc`; replies are built in `tx_buf`
//! and sent back on the interface the last data came from (`reply_send`).

use crate::{rom, Cc100, Hal, ESC, FS, WORKBUF_ADDR, WORKBUF_SIZE};

// ---- external USB function controller (0xC00000) --------------------------------------------

/// Endpoint configuration block, 0x73 bytes written on bus reset.
const USB_EP_CFG: u32 = 0xc00000;
/// Control: bit0/bit1 written on reset/resume, bits 2..4 set by `usb_tx_idle`.
const USB_CTRL0: u32 = 0xc00080;
const USB_C00082: u32 = 0xc00082;
/// FIFO trigger: 0x01 setup done, 0x02 EP0 IN packet ready, 0x04 EP0 OUT/status ack,
/// 0x10 EP2 IN packet ready, bit 5 (0x20) EP1 OUT FIFO ack / re-arm.
const USB_TRIG: u32 = 0xc00084;
/// EP0 configuration (0x06 on setup, 0x30 on printer SOFT_RESET, 0x36 on suspend/resume).
const USB_EP0_CFG: u32 = 0xc00086;
const USB_C00088: u32 = 0xc00088;
const USB_C00089: u32 = 0xc00089;
/// EP1 (bulk OUT, host -> plotter) FIFO data and byte count.
const USB_EP1_OUT_FIFO: u32 = 0xc000a4;
const USB_EP1_OUT_CNT: u32 = 0xc000bd;
/// Interrupt status, 32 bit. Writing a word with a 0 bit clears that flag; byte writes to
/// 0xC000C0 and 0xC000C3 do the same for one byte.
const USB_ISR: u32 = 0xc000c0;
const USB_ISR_B3: u32 = 0xc000c3;
/// Interrupt enable, 32 bit. Byte 0xC000C4 holds bits 31..24, 0xC000C5 bits 23..16,
/// 0xC000C7 bits 7..0 (the firmware uses bset/bclr on single bytes).
const USB_IER: u32 = 0xc000c4;
const USB_IER_B1: u32 = 0xc000c5;
const USB_IER_B3: u32 = 0xc000c7;
const USB_C000C8: u32 = 0xc000c8;
/// Bit 0 tested by the EP0 IN handler.
const USB_C000CC: u32 = 0xc000cc;

// ---- on-chip peripherals --------------------------------------------------------------------

const SCI0_SMR: u32 = 0xffff78;
const SCI0_BRR: u32 = 0xffff79;
/// SCR: 0x80 TIE, 0x40 RIE, 0x20 TE, 0x10 RE, 0x04 TEIE.
const SCI0_SCR: u32 = 0xffff7a;
const SCI0_TDR: u32 = 0xffff7b;
/// SSR: 0x80 TDRE, 0x40 RDRF, 0x20 ORER, 0x10 FER, 0x08 PER.
const SCI0_SSR: u32 = 0xffff7c;
const SCI0_RDR: u32 = 0xffff7d;
const SCI0_SCMR: u32 = 0xffff7e;
/// Module stop control B: bit 7 SCI0, bit 0 cleared by `usb_tx_idle`.
const MSTPCRB: u32 = 0xfffde9;
/// Cleared by `sci0_init` (SCI0 extended mode / IrDA control).
const SCI0_EXT: u32 = 0xfffdf8;
/// Port register, bit 6 toggled on USB resume (likely the D+ pull-up).
const PORT_FFFF02: u32 = 0xffff02;
/// Port read by service command `b` (bit 3).
const PORT_FFFFB6: u32 = 0xffffb6;
/// LED / power latch (16-bit write).
const PORT600010: u32 = 0x600010;

/// RAM 0xFFC42A: USB endpoint descriptor block (`.data`, stride 0x18). Per descriptor:
/// +2 u16 non-zero for non-control endpoints, +4 pointer to the byte count, +8 pointer to the
/// FIFO data register, +0x10 trigger value after a write, +0x11 trigger value after a read,
/// +0x12 EP0 configuration value, +0x16 max packet size. +0x14 of descriptor 0 is `usb_ep0_state`.
const USB_EP_DESC: u32 = 0xffc42a;
/// RAM 0xFFB000: setup packet, 0xFFB008..0xFFB047: control data buffer.
const USB_SETUP_ADDR: u32 = 0xffb000;
const USB_SETUP_LEN: usize = 0x48;
/// RAM 0xFFC2E2: printer port status byte.
const USB_PORT_STATUS_ADDR: u32 = 0xffc2e2;
/// RAM 0xFFC4AA: wrap base of the control ring.
const USB_CTL_BASE_ADDR: u32 = 0xffc4aa;
/// IEEE 1284 device ID (u16 length, text). ROM 0x28C98.
const IEEE1284_ADDR: u32 = 0x28c98;

/// ROM 0x290D2: USB event table {mask, endpoint, endpoint2, handler}, ended by endpoint 0xFF.
const USB_EVENTS: [(u32, u8, u8, u32); 10] = [
    (0x8000_0000, 1, 0, 0x2288c), // suspend
    (0x0100_0000, 0, 0, 0x0f942), // EP0 setup
    (0x0e00_0000, 1, 0, 0x0f9f8), // EP0 IN
    (0x0e00_0000, 2, 0, 0x0fa9c), // EP0 OUT
    (0x0004_0000, 3, 3, 0x11556), // EP1 bulk OUT
    (0x0001_0000, 4, 4, 0x0f78a), // EP2 bulk IN
    (0x0002_0000, 4, 4, 0x0f8ee), // EP2 IN start
    (0x0000_0080, 0, 0, 0x223f4), // bus reset
    (0x0000_0001, 0, 0, 0x228c0), // resume
    (0, 0xff, 0, 0),
];

/// ROM 0x29136: descriptor table: device {u16 len, ptr}, configuration {u16 len, ptr}, then the
/// string descriptors {u16 len, ptr} x 6 at 0x29142.
const USB_DESC_TABLE_ADDR: u32 = 0x29136;
const USB_DESC_TABLE: [u8; 48] = [
    0x00, 0x12, 0x00, 0x02, 0x91, 0x66, // device
    0x00, 0x20, 0x00, 0x02, 0x91, 0x78, // configuration
    0x00, 0x04, 0x00, 0x02, 0x91, 0x98, // string 0 (language)
    0x00, 0x08, 0x00, 0x02, 0x91, 0x9c, // string 1
    0x00, 0x05, 0x00, 0x02, 0x91, 0xa4, // string 2
    0x00, 0x05, 0x00, 0x02, 0x91, 0xa9, // string 3
    0x00, 0x05, 0x00, 0x02, 0x91, 0xae, // string 4
    0x00, 0x05, 0x00, 0x02, 0x91, 0xb3, // string 5
];

/// Bytes written to 0xC00000.. by `usb_bus_reset_handler` (endpoint configuration).
const USB_EP_CFG_INIT: [u8; 0x73] = [
    0x00, 0x00, 0x40, 0x00, 0x00, 0x34, 0x1c, 0x08, 0x00, 0x01, 0x24, 0x14, 0x40, 0x00, 0x02, 0x14,
    0x10, 0x40, 0x00, 0x03, 0x04, 0x1c, 0x00, 0x00, 0x04, 0x04, 0x08, 0x00, 0x00, 0x05, 0x04, 0x1c,
    0x00, 0x00, 0x06, 0x04, 0x08, 0x00, 0x00, 0x07, 0x04, 0x1c, 0x00, 0x00, 0x08, 0x04, 0x08, 0x00,
    0x00, 0x09, 0x04, 0x1c, 0x00, 0x00, 0x0a, 0x04, 0x08, 0x00, 0x00, 0x0b, 0x04, 0x1c, 0x00, 0x00,
    0x0c, 0x04, 0x08, 0x00, 0x00, 0x0d, 0x04, 0x1c, 0x00, 0x00, 0x0e, 0x04, 0x08, 0x00, 0x00, 0x0f,
    0x04, 0x1c, 0x00, 0x00, 0x10, 0x04, 0x08, 0x00, 0x00, 0x11, 0x04, 0x1c, 0x00, 0x00, 0x12, 0x04,
    0x08, 0x00, 0x00, 0x13, 0x04, 0x14, 0x00, 0x00, 0x14, 0x04, 0x10, 0x00, 0x00, 0x15, 0x04, 0x1c,
    0x00, 0x00, 0x16,
];

/// `read_digit` results.
const D_JUNK: i16 = -1;
const D_END: i16 = -2;
const D_POINT: i16 = -3;

/// RAM private to this subsystem (globals not in `Globals`).
pub struct State {
    /// 0xffb000: USB setup packet (8 bytes) and control data buffer (0xffb008..0xffb047).
    pub usb_setup: [u8; USB_SETUP_LEN],
    /// 0xffc4aa: wrap base of the control ring {usb_ctl_ptr, usb_ctl_buf, this, usb_ctl_end}.
    pub usb_ctl_base: u32,
    /// 0xffc4b2: setup packet ring {write, limit, base, last}.
    pub usb_setup_ring: [u32; 4],
    /// 0xffc4c2: SET_DESCRIPTOR target {ptr, end} (points into ROM; writes are lost).
    pub usb_desc_ring: [u32; 2],
    /// 0xffc2dc: length of the IEEE 1284 device ID reply.
    pub ieee1284_len: u16,
    /// 0xffc2de: address of the IEEE 1284 device ID (length prefix included).
    pub ieee1284_ptr: u32,
    /// 0xffc2e2: GET_PORT_STATUS reply byte.
    pub usb_port_status: u8,
    /// 0xffb2f0: cleared by `rx_init`, otherwise unused.
    pub rx_b2f0: i16,
    /// 0xffb35d: cleared by `rx_init`, otherwise unused.
    pub rx_b35d: u8,
    /// 0xffbf0e: SCI0 alternative input path selected (never set).
    pub sci_alt_input: u8,
    /// 0xffbf10: last SCI0 receive error bits (ORER/FER/PER).
    pub sci_error: u8,
    /// 0xffb358: cleared on entry to `gpgl_loop`.
    pub gpgl_b358: u8,
    /// 0xffb3ae: cleared on entry to `gpgl_loop`.
    pub gpgl_b3ae: u8,
    /// 0xffc2d8: service command `p` toggle.
    pub svc_p_state: u8,
}

fn init_u8(addr: u32) -> u8 {
    rom::INIT_DATA[(addr - rom::INIT_DATA_ADDR) as usize]
}

impl Default for State {
    fn default() -> Self {
        Self {
            usb_setup: [0; USB_SETUP_LEN],
            usb_ctl_base: rom::init_u32(0xffc4aa),
            usb_setup_ring: [
                rom::init_u32(0xffc4b2),
                rom::init_u32(0xffc4b6),
                rom::init_u32(0xffc4ba),
                rom::init_u32(0xffc4be),
            ],
            usb_desc_ring: [rom::init_u32(0xffc4c2), rom::init_u32(0xffc4c6)],
            ieee1284_len: rom::be16(rom::INIT_DATA, (0xffc2dc - rom::INIT_DATA_ADDR) as usize),
            ieee1284_ptr: rom::init_u32(0xffc2de),
            usb_port_status: init_u8(USB_PORT_STATUS_ADDR),
            rx_b2f0: 0,
            rx_b35d: 0,
            sci_alt_input: 0,
            sci_error: 0,
            gpgl_b358: 0,
            gpgl_b3ae: 0,
            svc_p_state: init_u8(0xffc2d8),
        }
    }
}

/// The rings the USB driver copies through.
#[derive(Clone, Copy)]
enum Ring {
    /// 0xffc4a2: {usb_ctl_ptr (data end), usb_ctl_buf (read position), base, usb_ctl_end}.
    Ctl,
    /// 0xffc4b2: setup packet.
    Setup,
}

/// Byte of an endpoint descriptor (`.data` at 0xFFC42A, never written apart from the EP0 state).
fn ep_u8(ep: u8, off: u32) -> u8 {
    let o = (USB_EP_DESC + ep as u32 * 0x18 + off - rom::INIT_DATA_ADDR) as usize;
    rom::INIT_DATA.get(o).copied().unwrap_or(0)
}

fn ep_u16(ep: u8, off: u32) -> u16 {
    (ep_u8(ep, off) as u16) << 8 | ep_u8(ep, off + 1) as u16
}

fn ep_u32(ep: u8, off: u32) -> u32 {
    (ep_u16(ep, off) as u32) << 16 | ep_u16(ep, off + 2) as u32
}

/// ROM byte, for the ROM data the USB driver points into.
fn rom_byte(addr: u32) -> u8 {
    let blk = |base: u32, d: &[u8]| -> Option<u8> {
        if addr >= base && ((addr - base) as usize) < d.len() {
            Some(d[(addr - base) as usize])
        } else {
            None
        }
    };
    blk(IEEE1284_ADDR, rom::IEEE1284_ID)
        .or_else(|| blk(USB_DESC_TABLE_ADDR, &USB_DESC_TABLE))
        .or_else(|| blk(rom::USB_DESCRIPTORS_ADDR, rom::USB_DESCRIPTORS))
        .or_else(|| blk(rom::DUMP_REPLIES_ADDR, rom::DUMP_REPLIES))
        .or_else(|| blk(rom::FONT_ADDR, rom::FONT))
        .or_else(|| blk(rom::FI_TABLES_ADDR, rom::FI_TABLES))
        .or_else(|| blk(rom::LINETYPES_ADDR, rom::LINETYPES))
        // TODO: code and other ROM data are not part of the port; they read as 0.
        .unwrap_or(0)
}

fn rom_u16(addr: u32) -> u16 {
    (rom_byte(addr) as u16) << 8 | rom_byte(addr + 1) as u16
}

fn rom_u32(addr: u32) -> u32 {
    (rom_u16(addr) as u32) << 16 | rom_u16(addr + 2) as u32
}

impl<H: Hal> Cc100<H> {
    // ---- small hardware helpers ---------------------------------------------------------------

    /// `bset #bit,@addr` (read-modify-write of one byte).
    fn io_bset8(&mut self, addr: u32, bit: u8) {
        let v = self.hal.read8(addr);
        self.hal.write8(addr, v | 1 << bit);
    }

    /// `bclr #bit,@addr`.
    fn io_bclr8(&mut self, addr: u32, bit: u8) {
        let v = self.hal.read8(addr);
        self.hal.write8(addr, v & !(1 << bit));
    }

    /// Every change of the USB interrupt enable is followed by `shadow = IER; shadow |= 0xa`.
    fn usb_ier_sync(&mut self) {
        self.g.usb_ier_shadow = self.hal.read32(USB_IER) | 0xa;
    }

    /// Memory the USB driver's pointers can refer to.
    fn usb_mem_read(&mut self, addr: u32) -> u8 {
        match addr {
            USB_SETUP_ADDR..=0xffb047 => self.input.usb_setup[(addr - USB_SETUP_ADDR) as usize],
            USB_PORT_STATUS_ADDR => self.input.usb_port_status,
            USB_CTL_BASE_ADDR..=0xffc4ad => {
                (self.input.usb_ctl_base >> (8 * (3 - (addr - USB_CTL_BASE_ADDR)))) as u8
            }
            0xffc4ca | 0xffc4cb => init_u8(addr), // constant packet sizes (0x40)
            0xc00000..=0xc000ff => self.hal.read8(addr),
            _ => rom_byte(addr),
        }
    }

    fn usb_mem_write(&mut self, addr: u32, v: u8) {
        match addr {
            USB_SETUP_ADDR..=0xffb047 => self.input.usb_setup[(addr - USB_SETUP_ADDR) as usize] = v,
            USB_PORT_STATUS_ADDR => self.input.usb_port_status = v,
            0xc00000..=0xc000ff => self.hal.write8(addr, v),
            _ => {} // ROM: the write has no effect
        }
    }

    fn ring_get(&self, r: Ring) -> [u32; 4] {
        match r {
            Ring::Ctl => [
                self.g.usb_ctl_ptr as u32,
                self.g.usb_ctl_buf as u32,
                self.input.usb_ctl_base,
                self.g.usb_ctl_end as u32,
            ],
            Ring::Setup => self.input.usb_setup_ring,
        }
    }

    fn ring_set(&mut self, r: Ring, v: [u32; 4]) {
        match r {
            Ring::Ctl => {
                self.g.usb_ctl_ptr = v[0] as usize;
                self.g.usb_ctl_buf = v[1] as usize;
                self.input.usb_ctl_base = v[2];
                self.g.usb_ctl_end = v[3] as usize;
            }
            Ring::Setup => self.input.usb_setup_ring = v,
        }
    }

    /// 0x221e0: read up to *count bytes from the endpoint FIFO into the ring at ring[0]
    /// (stopping at ring[1]). Acknowledges the FIFO when all bytes were taken.
    /// Returns (bytes left) << 16 | bytes read.
    fn usb_ep_read_to_ring(&mut self, ep: u8, r: Ring) -> u32 {
        let cnt = self.usb_mem_read(ep_u32(ep, 4)) as u16;
        let fifo = ep_u32(ep, 8);
        let mut ring = self.ring_get(r);
        let mut p = ring[0];
        let mut left = cnt;
        while left != 0 && p != ring[1] {
            let b = self.usb_mem_read(fifo);
            self.usb_mem_write(p, b);
            if p < ring[3] {
                p = p.wrapping_add(1);
            } else {
                p = ring[2];
            }
            left -= 1;
        }
        if left == 0 {
            self.hal.write8(USB_TRIG, ep_u8(ep, 0x11));
        }
        ring[0] = p;
        self.ring_set(r, ring);
        (left as u32) << 16 | cnt.wrapping_sub(left) as u32
    }

    /// 0x222b0: write up to *count bytes from the ring (ring[1] up to ring[0]) into the
    /// endpoint FIFO, then trigger the packet. Returns (bytes left) << 16 | bytes written.
    fn usb_ep_write_from_ring(&mut self, ep: u8, r: Ring) -> u32 {
        let cnt_ptr = ep_u32(ep, 4);
        let mut left = self.usb_mem_read(cnt_ptr) as u16;
        let fifo = ep_u32(ep, 8);
        let mut ring = self.ring_get(r);
        let mut p = ring[1];
        let last = ring[3];
        while left != 0 && p != ring[0] {
            let b = self.usb_mem_read(p);
            self.usb_mem_write(fifo, b);
            if p < last {
                p = p.wrapping_add(1);
            } else {
                p = ring[2];
            }
            left -= 1;
        }
        self.hal.write8(USB_TRIG, ep_u8(ep, 0x10));
        ring[1] = p;
        self.ring_set(r, ring);
        let cnt = self.usb_mem_read(cnt_ptr) as u16;
        (left as u32) << 16 | cnt.wrapping_sub(left) as u32
    }

    /// 0x22386: copy the control ring's data (usb_ctl_buf up to usb_ctl_ptr) to the
    /// SET_DESCRIPTOR target {ptr, end}. Always returns 0.
    fn ring_copy(&mut self) -> u16 {
        let mut s = self.ring_get(Ring::Ctl);
        let mut d = self.input.usb_desc_ring;
        if s[1] != s[0] {
            while s[1] != s[0] && d[0] != d[1] {
                let b = self.usb_mem_read(s[1]);
                self.usb_mem_write(d[0], b);
                d[0] = d[0].wrapping_add(1);
                s[1] = s[1].wrapping_add(1);
            }
        }
        self.input.usb_desc_ring = d;
        self.ring_set(Ring::Ctl, s);
        0
    }

    /// wLength of the setup packet (`le_bytes_to_ulong(0xffb006, 2)`, 0x22986).
    fn usb_wlength(&self) -> u32 {
        self.input.usb_setup[6] as u32 | (self.input.usb_setup[7] as u32) << 8
    }

    /// Point the control ring at `len` bytes at `buf`, clipped to wLength.
    fn usb_ctl_reply(&mut self, buf: u32, end: u32) {
        self.g.usb_ctl_buf = buf as usize;
        let mut ptr = buf.wrapping_add(self.usb_wlength() & 0xffff);
        self.g.usb_ctl_end = end as usize;
        if end < ptr {
            ptr = end;
        }
        self.g.usb_ctl_ptr = ptr as usize;
    }

    /// 0x1f6be: empty; called where a request should be stalled.
    fn usb_stall(&mut self) {}

    /// 0x1f62c: empty alternative SCI receive path.
    fn nop_1f62c(&mut self) {}

    /// 0x1f638: empty alternative SCI transmit path.
    fn nop_1f638(&mut self) {}

    /// 0x0f78a: bulk IN (EP2) FIFO empty: send the next packet of the reply in `tx_buf`.
    /// `ep` is the endpoint used for the FIFO, `ep2` the one whose packet size decides the
    /// last packet (both 4).
    fn usb_ep_in_fill(&mut self, ep: u8, ep2: u8) -> u16 {
        if self.g.usb_tx_remaining as u16 <= ep_u8(ep2, 0x16) as u16 {
            // last packet: disable the IN interrupts (bits 17, 16)
            self.io_bclr8(USB_IER_B1, 1);
            self.io_bclr8(USB_IER_B1, 0);
            self.usb_ier_sync();
        }
        let fifo = ep_u32(ep, 8);
        let max = ep_u8(ep, 0x16) as u16;
        let rem = self.g.usb_tx_remaining as u16;
        let n = if rem > max {
            self.g.usb_tx_remaining = rem.wrapping_sub(max) as i16;
            max
        } else {
            self.g.usb_tx_remaining = 0;
            self.g.tx_busy = 0;
            rem
        };
        if n != 0 {
            let off = self.g.usb_tx_offset as u16;
            for i in 0..n {
                let b = self
                    .g
                    .tx_buf
                    .get(i.wrapping_add(off) as usize)
                    .copied()
                    .unwrap_or(0);
                self.hal.write8(fifo, b);
            }
            self.g.usb_tx_offset = off.wrapping_add(n) as i16;
            self.hal.write8(USB_TRIG, ep_u8(ep, 0x10));
        }
        n
    }

    /// 0x0f942: setup packet received on EP0.
    fn usb_ep0_setup(&mut self, _status: u32, ep: u8) {
        self.hal.write32(USB_ISR, 0xfeff_ffff);
        self.hal.write8(USB_EP0_CFG, ep_u8(ep, 0x12));
        self.g.usb_ep0_state = 0;
        self.input.usb_setup_ring[0] = USB_SETUP_ADDR;
        self.input.usb_setup_ring[1] = USB_SETUP_ADDR + 8;
        self.usb_ep_read_to_ring(ep, Ring::Setup);
        self.usb_std_request();
        self.hal.write8(USB_TRIG, 1);
        if self.g.usb_ep0_state == 1 {
            // IN data stage: send the first packet now (IER bit 25 off)
            self.io_bclr8(USB_IER, 1);
            self.usb_ep_write_from_ring(1, Ring::Ctl);
        } else {
            self.io_bset8(USB_IER, 1);
        }
    }

    /// 0x0f9f8: EP0 IN events (data stage packets, status stage).
    fn usb_ep0_in(&mut self, status: u32, ep: u8) {
        if status & 0x0800_0000 == 0x0800_0000 {
            self.hal.write32(USB_ISR, 0xf1ff_ffff);
            self.g.usb_ep0_state = 0;
            self.hal.write8(USB_TRIG, ep_u8(ep, 0x11));
        } else if self.hal.read8(USB_C000CC) & 1 != 0 {
            if status & 0x0400_0000 != 0 {
                self.hal.write32(USB_ISR, 0xfbff_ffff);
            }
        } else {
            self.hal.write32(USB_ISR, 0xfdff_ffff);
            self.usb_ep_write_from_ring(ep, Ring::Ctl);
        }
    }

    /// 0x0fa9c: EP0 OUT events (data stage, status stage).
    fn usb_ep0_out(&mut self, status: u32, ep: u8) {
        if status & 0x0800_0000 == 0x0800_0000 {
            self.hal.write32(USB_ISR, 0xf7ff_ffff);
            self.usb_ep_read_to_ring(ep, Ring::Ctl);
        } else if status & 0x0400_0000 == 0x0400_0000 {
            self.hal.write32(USB_ISR, 0xfbff_ffff);
            if self.ring_copy() == 1 {
                self.usb_stall();
            } else {
                self.hal.write8(USB_TRIG, ep_u8(ep, 0x10));
            }
        } else {
            self.hal.write32(USB_ISR, 0xfdff_ffff);
            self.g.usb_ep0_state = 0;
        }
    }

    /// Call the handler of a USB event table entry.
    fn usb_dispatch(&mut self, handler: u32, status: u32, ep: u8, ep2: u8) {
        match handler {
            0x2288c => self.usb_suspend_handler(),
            0x0f942 => self.usb_ep0_setup(status, ep),
            0x0f9f8 => self.usb_ep0_in(status, ep),
            0x0fa9c => self.usb_ep0_out(status, ep),
            0x11556 => self.usb_bulk_out_rx(),
            0x0f78a => {
                self.usb_ep_in_fill(ep, ep2);
            }
            0x0f8ee => self.usb_ep_in_start(),
            0x223f4 => self.usb_bus_reset_handler(),
            0x228c0 => self.usb_resume_handler(),
            // TODO: the terminator entry has handler address 0; the original would jump to
            // address 0 (resume after a bus reset or resume event while usb_ep0_state == 2).
            _ => {}
        }
    }

    /// Byte at an arbitrary address, for service command `f`.
    fn mem_peek(&mut self, addr: u32) -> u8 {
        let a = addr & 0xff_ffff;
        if a >= WORKBUF_ADDR && a < WORKBUF_ADDR + WORKBUF_SIZE as u32 {
            return self.workbuf[(a - WORKBUF_ADDR) as usize];
        }
        match a {
            USB_SETUP_ADDR..=0xffb047 | USB_PORT_STATUS_ADDR | USB_CTL_BASE_ADDR..=0xffc4ad => {
                self.usb_mem_read(a)
            }
            0x30_0000..=0x3f_ffff | 0x60_0000..=0x6f_ffff | 0xc0_0000..=0xcf_ffff => {
                self.hal.read8(a)
            }
            0xff_fe00..=0xff_ffff => self.hal.read8(a),
            // TODO: other RAM is not byte-addressable in the port; `.data` reads its
            // initial value, the rest reads 0.
            0xff_c230..=0xff_c4cb => init_u8(a),
            _ if a < 0x3_0000 => rom_byte(a),
            _ => 0,
        }
    }

    /// Lowercase service commands (enabled by `FPGRFCC1`). Returns false for letters without
    /// a handler, which then go through the normal command path.
    fn gpgl_service(&mut self, c: u8) -> bool {
        match c {
            b'a' => self.svc_a(),
            b'b' => {
                self.reply_begin(1);
                let v = self.hal.read8(PORT_FFFFB6) & 8;
                self.reply_number_end(5, v as i32);
            }
            b'c' => self.svc_c_motion_param(),
            b'd' => {
                let i = self.read_int() as i16;
                if (0..=3).contains(&i) {
                    self.g.steps_per_unit = rom::STEP_TABLE[i as usize] as i16;
                    self.sync_device_pos();
                }
            }
            b'e' => self.svc_e_calc(),
            b'f' => {
                // peek at a memory byte
                let a = self.read_int();
                self.reply_begin(1);
                let v = self.mem_peek(a as u32);
                self.reply_number_end(5, v as i32);
            }
            b'g' => self.svc_g_param(),
            b'h' => {
                self.svc_h_speed_profile();
            }
            b'i' => self.svc_i_feed_test(),
            b'j' => self.svc_j_counters(),
            b'k' => {
                self.hook_nop();
                self.motion_flush();
                self.wait_motion_done();
                self.reply_begin(1);
                let x = self.g.motor_pos_x;
                self.reply_number_comma(6, x);
                let y = self.g.motor_pos_y;
                self.reply_number_end(8, y);
            }
            b'l' => self.g.motion_test_mode = self.read_int() as u8,
            b'm' => self.svc_m_burn_in(),
            b'n' => self.svc_n_threshold(),
            b'o' => self.svc_o_dump_mode(),
            b'p' => {
                if self.input.svc_p_state == 0 {
                    self.input.svc_p_state = 1;
                    self.g.port600010_shadow = 0xf;
                    self.hal.write16(PORT600010, 0xf);
                    self.solenoid_set(0);
                } else {
                    self.input.svc_p_state = 0;
                    self.g.port600010_shadow = 10;
                    self.hal.write16(PORT600010, 10);
                }
            }
            b'q' => {
                // solenoid test, never returns
                self.g.motion_test_mode = 1;
                loop {
                    self.tool_set(1);
                    self.delay_ticks(500);
                    self.tool_set(0);
                    self.delay_ticks(500);
                }
            }
            b't' => self.svc_t_sensor(),
            b'y' => {
                self.reply_begin(1);
                let v = self.g.boot_stack_ptr;
                self.reply_number_end(8, v as i32);
            }
            b'z' => self.svc_z_port(),
            _ => return false,
        }
        true
    }

    /// Single-letter commands that need no look-ahead (the first if/switch of `gpgl_loop`).
    fn gpgl_command(&mut self, c: u8) {
        match c {
            b'?' => {
                self.hook_nop();
                self.cmd_read_offset();
            }
            b'@' => {
                self.hook_nop();
                self.cmd_read_status2();
            }
            b'A' => self.cmd_nop_A(),
            b'C' => {
                self.hook_sync();
                self.cmd_call_gin();
            }
            b'G' => {
                self.hook_sync();
                self.cmd_gin(0x47);
            }
            b'H' => self.cmd_H(),
            b'U' => self.cmd_read_upper_right(),
            b'V' => {}
            b'!' => {
                self.hook_pen_param();
                self.cmd_speed();
            }
            b'"' => {
                self.hook_nop();
                self.cmd_error_mask();
            }
            b'$' => self.cmd_nop_dollar(),
            b'%' => self.cmd_nop_hatch(),
            b'&' => self.cmd_factor(),
            b'\'' => {}
            b')' => self.cmd_ellipse(),
            b'*' => {
                self.hook_pen_param();
                self.cmd_force();
            }
            b'/' => self.cmd_rotate(),
            b':' | b';' | b'<' | b'=' => {} // '=' (terminator) is a no-op, see cmd_term_unused
            b'>' => self.cmd_clip(),
            b'I' => self.cmd_nop_I(),
            b'J' => self.cmd_J(),
            b'K' | b'P' => self.cmd_nop_KP(),
            b'Q' => self.cmd_nop_Q(),
            b'W' => self.cmd_W(),
            b'X' => self.cmd_X(),
            b'Y' => self.cmd_Y(),
            b'[' => {
                self.hook_nop();
                self.cmd_read_lower_left();
            }
            b'\\' => self.cmd_lower_left(),
            b']' => self.cmd_rel_circle(),
            b'_' => self.cmd_rel_curve(),
            _ => self.gpgl_two_char(c),
        }
    }

    /// Two-letter commands: the second letter is peeked and consumed only on a match;
    /// otherwise the single-letter fallback runs with it still unread.
    fn gpgl_two_char(&mut self, c: u8) {
        let c2 = self.rx_peek();
        match (c as u16) << 8 | c2 {
            0x2850 => {
                self.rx_getc();
                self.cmd_nop_userpat(); // (P
            }
            0x4450 | 0x4d50 => {
                self.rx_getc();
                self.cmd_nop_DP_MP();
            }
            0x4550 | 0x4f50 => {
                self.rx_getc();
                self.cmd_nop_EP_OP();
            }
            0x4c50 => {
                self.rx_getc();
                self.cmd_nop_LP();
            }
            0x5250 => {
                self.rx_getc();
                self.cmd_nop_RP();
            }
            0x5243 => {
                self.rx_getc();
                self.cmd_nop_RC();
            }
            0x5350 => {
                self.rx_getc();
                self.cmd_nop_SP();
            }
            0x5341 => {
                self.rx_getc();
                self.cmd_nop_SA();
            }
            0x5a50 | 0x4652 => {
                // ZP, FR
                self.rx_getc();
                self.skip_command();
            }
            0x4644 => {
                self.rx_getc();
                self.hook_nop();
                self.cmd_FD();
            }
            0x4653 => {
                // FS: the 'S' is not consumed (it is skipped as a separator)
                self.hook_nop();
                self.cmd_chart_feed();
            }
            0x4643 => {
                self.rx_getc();
                self.hook_nop();
                self.cmd_FC();
            }
            0x4645 => {
                self.rx_getc();
                self.hook_nop();
                self.cmd_FE();
            }
            0x4646 => {
                self.rx_getc();
                self.hook_nop();
                self.cmd_FF();
            }
            0x464b => {
                self.rx_getc();
                self.hook_nop();
                self.cmd_FK();
            }
            0x4e50 | 0x534f => {
                // NP, SO
                self.rx_getc();
                self.cmd_set_origin();
            }
            0x5442 => {
                self.rx_getc();
                self.cmd_TB();
            }
            0x4647 => {
                self.rx_getc();
                self.cmd_FG_version();
            }
            0x4641 => {
                self.rx_getc();
                self.cmd_FA_get_distance_corr();
            }
            0x4642 => {
                self.rx_getc();
                self.cmd_FB_set_distance_corr();
            }
            0x4648 => {
                self.rx_getc();
                self.cmd_FH_test_cut();
            }
            0x4649 => {
                self.rx_getc();
                self.cmd_FI_test_plot_loop();
            }
            0x464a => {
                self.rx_getc();
                self.cmd_FJ();
            }
            0x464c => {
                self.rx_getc();
                self.cmd_FL_get_media_mode();
            }
            0x464d => {
                self.rx_getc();
                self.cmd_FM_set_media_mode();
            }
            0x464e => {
                self.rx_getc();
                self.cmd_FN_orientation();
            }
            0x464f => {
                self.rx_getc();
                self.cmd_FO_page_length();
            }
            0x4650 => {
                self.rx_getc();
                self.cmd_FP();
            }
            0x4658 => {
                self.rx_getc();
                self.cmd_FX_force();
            }
            0x4659 => {
                self.rx_getc();
                self.cmd_FY_track_enhance();
            }
            0x5454 => {
                self.rx_getc();
                self.cmd_TT();
            }
            0x4651 => {
                self.rx_getc();
                self.cmd_FQ_query();
            }
            0x4654 => {
                self.rx_getc();
                self.cmd_FT_origin();
            }
            0x4655 => {
                self.rx_getc();
                self.cmd_FU_track_feed();
            }
            0x4656 => {
                self.rx_getc();
                self.cmd_FV_get_media();
            }
            0x4657 => {
                self.rx_getc();
                self.cmd_FW_set_media();
            }
            _ => match c {
                b'(' => self.cmd_nop_paren(),
                b'D' => self.cmd_D(),
                b'E' => self.cmd_E(),
                b'L' => self.cmd_L(),
                b'M' => self.cmd_M(),
                b'O' => self.cmd_O(),
                b'R' => self.cmd_nop_R(),
                b'S' => self.cmd_nop_S(),
                b'T' => {
                    self.hook_nop();
                    self.cmd_nop_T();
                }
                b'^' => self.cmd_offset(),
                b'B' => self.cmd_B(),
                b'F' => {
                    self.hook_nop();
                    self.cmd_chart_feed();
                }
                b'N' => self.cmd_nop_N(),
                b'Z' => self.cmd_upper_right(),
                _ => self.set_error(1),
            },
        }
    }

    /// Store a received byte in the ring buffer (inlined in both receive ISRs).
    fn rx_put(&mut self, c: u8) {
        self.g.rx_count = self.g.rx_count.wrapping_add(1);
        let wr = self.g.rx_wr_ptr;
        if let Some(b) = self.workbuf.get_mut(wr) {
            *b = c;
        }
        self.g.rx_wr_ptr = wr.wrapping_add(1);
        if self.g.rx_wr_ptr >= self.rx_end() {
            self.g.rx_wr_ptr = self.g.rx_buf_base;
        }
    }

    /// Byte at a read pointer: an offset into the work buffer, or (from `demo_run`) an
    /// absolute ROM address of the demo job.
    fn rx_byte(&self, p: usize) -> u8 {
        if p >= WORKBUF_SIZE {
            crate::device::rx_rom_byte(p).unwrap_or(0)
        } else {
            self.workbuf[p]
        }
    }

    /// `rx_buf_base + rx_buf_size`.
    fn rx_end(&self) -> usize {
        (self.g.rx_buf_base as i64 + self.g.rx_buf_size as i64).max(0) as usize
    }

    /// The immediate replies of `ESC 02` / `ESC 05`.
    fn usb_immediate_reply(&mut self, c: u8) {
        self.g.tx_buf[0] = c;
        self.g.tx_len = 1;
        let t1 = self.g.term1;
        self.reply_putc(t1);
        if self.g.term1 != self.g.term2 {
            let t2 = self.g.term2;
            self.reply_putc(t2);
        }
        self.usb_reply_send();
    }

    // ---- stubs --------------------------------------------------------------------------------

    /// 0x07636: the real GP-GL `=t1,t2` handler. Unreferenced: `=` is a no-op in 2.30.
    pub fn cmd_term_unused(&mut self) {
        self.g.term1 = self.rx_getc() as u8;
        self.g.term2 = self.rx_getc() as u8;
        let t = self.g.term1;
        self.term_changed_hook(t);
    }

    /// 0x0766e
    pub fn cmd_nop_T(&mut self) {}

    /// 0x0cb3a: 1 if the parameter list ended (terminator, '/', ESC/FS, 0x80 or another
    /// command letter is next), 0 if another number follows. Skips ',' and control
    /// characters/space. The terminator itself is not consumed.
    pub fn end_of_params(&mut self) -> i16 {
        loop {
            let mut c = self.rx_peek();
            if self.is_terminator(c) != 0 || c == 0x80 {
                return 1;
            }
            c &= 0x7f;
            if c > 0x2a && c < 0x3a {
                // + , - . / 0-9
                if c == 0x2f {
                    return 1;
                }
                if c != 0x2c {
                    return 0;
                }
            } else if c == ESC as u16 || c == FS as u16 || c > 0x20 {
                return 1;
            }
            self.rx_getc();
        }
    }

    /// 0x0cbf2: the GP-GL command dispatcher. Never returns.
    pub fn gpgl_loop(&mut self) {
        let landscape = self.eeprom_read_byte(0x300037); // stored orientation (FN)
        if landscape != 0 {
            self.set_orientation(landscape);
        }
        self.input.gpgl_b358 = 0;
        self.input.gpgl_b3ae = 0;
        loop {
            let w = self.rx_getc();
            let mut c = w as u8;
            if c == ESC || c == FS {
                // escape pair inside the data stream
                self.rx_getc();
                continue;
            }
            if self.g.service_mode != 0 && c > 0x60 && c < 0x7b && self.gpgl_service(c) {
                continue;
            }
            self.g.last_cmd = (w & 0xff) as i16;
            while c == 0x80 {
                c = self.rx_getc() as u8; // filler
            }
            if c > 0x5f {
                self.set_error(1);
            }
            if self.cmd_class(c) < 0 || c == b'#' {
                continue;
            }
            self.gpgl_command(c);
        }
    }

    /// 0x0d412: skip to the next command character.
    pub fn skip_command(&mut self) {
        loop {
            let c = self.rx_peek();
            let k = self.cmd_class(c as u8);
            if (0..0x31).contains(&k) {
                break;
            }
            self.rx_getc();
        }
    }

    /// 0x0d448
    pub fn hook_pen_param(&mut self) {
        self.hook_nop();
    }

    /// 0x0d458: used before `C` and `G`.
    pub fn hook_sync(&mut self) {
        self.hook_nop();
        self.wait_motion_done();
    }

    /// 0x0d46c: "FP" + "GRFCC1" unlocks the lowercase service commands. A mismatch stops at
    /// the first wrong character, which is consumed.
    pub fn cmd_FP(&mut self) {
        for &k in b"GRFCC1" {
            if self.rx_getc() != k as u16 {
                return;
            }
        }
        self.g.service_mode = 1;
    }

    /// 0x0f8ee: EP2 IN start event: enable the bulk IN interrupt (bit 16).
    pub fn usb_ep_in_start(&mut self) {
        self.hal.write32(USB_ISR, 0xfffd_ffff);
        self.io_bset8(USB_IER_B1, 0);
        self.usb_ier_sync();
    }

    /// 0x0fb6c: decode the setup packet at 0xffb000. Returns the new `usb_ep0_state`
    /// (1 = IN data stage, 2 = OUT / no data).
    pub fn usb_std_request(&mut self) -> i16 {
        let rt = self.input.usb_setup[0];
        let req = self.input.usb_setup[1];
        match rt & 0x60 {
            0x00 => {
                if req == 6 {
                    // GET_DESCRIPTOR
                    let (len_at, ptr_at) = match self.input.usb_setup[3] {
                        1 => (0x29136, 0x29138),
                        3 => {
                            let i = self.input.usb_setup[2] as u32 * 6;
                            (0x29142 + i, 0x29144 + i)
                        }
                        _ => (0x2913c, 0x2913e),
                    };
                    let buf = rom_u32(ptr_at);
                    let end = buf.wrapping_add(rom_u16(len_at) as u32);
                    self.usb_ctl_reply(buf, end);
                } else if req == 7 {
                    // SET_DESCRIPTOR: receive into 0xffb008, target the descriptor in ROM
                    self.g.usb_ctl_ptr = 0xffb008;
                    self.g.usb_ctl_buf = 0xffb008;
                    let (len_at, ptr_at) = if self.input.usb_setup[3] == 1 {
                        (0x29136, 0x29138)
                    } else {
                        (0x2913c, 0x2913e)
                    };
                    let p = rom_u32(ptr_at);
                    self.input.usb_desc_ring = [p, p.wrapping_add(rom_u16(len_at) as u32)];
                }
            }
            0x20 => self.usb_class_request(),
            0x40 => {
                self.usb_vendor_request();
            }
            _ => self.usb_stall(),
        }
        self.g.usb_ep0_state = if rt & 0x80 == 0x80 { 1 } else { 2 };
        self.g.usb_ep0_state
    }

    /// 0x0fdf6: vendor request 0: `jog_keys = wValue` low byte (remote arrow keys).
    pub fn usb_vendor_request(&mut self) -> u8 {
        let req = self.input.usb_setup[1];
        if req == 0 {
            let v = self.input.usb_setup[2];
            self.g.jog_keys = v;
            return v;
        }
        req
    }

    /// 0x0fe12: printer class requests.
    pub fn usb_class_request(&mut self) {
        match self.input.usb_setup[1] {
            0 => {
                // GET_DEVICE_ID: the ID with its 2-byte length prefix
                let p = self.input.ieee1284_ptr;
                let end = p.wrapping_add(self.input.ieee1284_len as u32);
                self.usb_ctl_reply(p, end);
            }
            1 => {
                // GET_PORT_STATUS: 0x18 = selected, no error. The end bound uses the device
                // ID (sic), so the reply runs on into whatever the ring wraps to.
                self.input.usb_port_status = 0x18;
                let end = self
                    .input
                    .ieee1284_ptr
                    .wrapping_add(self.input.ieee1284_len as u32);
                self.usb_ctl_reply(USB_PORT_STATUS_ADDR, end);
            }
            2 => {
                // SOFT_RESET
                self.g.usb_ctl_buf = 0xffb008;
                self.g.usb_ctl_ptr = 0xffb008;
                self.g.usb_tx_remaining = 0;
                self.hal.write8(USB_EP0_CFG, 0x30);
            }
            _ => self.usb_stall(),
        }
    }

    /// 0x0ffbc: empty hook called before many commands.
    pub fn hook_nop(&mut self) {}

    /// 0x0ffc8
    pub fn hook_B(&mut self) {}

    /// 0x0ffd4
    pub fn cmd_nop_DP_MP(&mut self) {}

    /// 0x0ffe6
    pub fn cmd_nop_EP_OP(&mut self) {}

    /// 0x0fff8
    pub fn cmd_nop_LP(&mut self) {}

    /// 0x10004
    pub fn cmd_nop_RP(&mut self) {}

    /// 0x10010
    pub fn cmd_nop_KP(&mut self) {}

    /// 0x10022
    pub fn cmd_nop_RC(&mut self) {}

    /// 0x1002e
    pub fn cmd_nop_userpat(&mut self) {}

    /// 0x1003a
    pub fn cmd_nop_I(&mut self) {}

    /// 0x10046
    pub fn cmd_nop_N(&mut self) {}

    /// 0x10052
    pub fn cmd_nop_SA(&mut self) {}

    /// 0x1005e: follow-up of `F`/`FS`; empty, so a chart feed never moves.
    pub fn chart_feed_hook(&mut self) {}

    /// 0x1006a
    pub fn cmd_nop_hatch(&mut self) {}

    /// 0x10076
    pub fn cmd_nop_A(&mut self) {}

    /// 0x10082
    pub fn cmd_nop_dollar(&mut self) {}

    /// 0x1008e
    pub fn cmd_nop_SP(&mut self) {}

    /// 0x1009a
    pub fn cmd_nop_Q(&mut self) {}

    /// 0x100a6
    pub fn cmd_nop_S(&mut self) {}

    /// 0x100b2
    pub fn cmd_nop_R(&mut self) {}

    /// 0x100be
    pub fn cmd_nop_paren(&mut self) {}

    /// 0x100ca: empty.
    pub fn term_changed_hook(&mut self, t: u8) {
        let _ = t;
    }

    /// 0x102d4: `"m[,a,b]`: error mask (low word of a 32-bit store at 0xffb282).
    pub fn cmd_error_mask(&mut self) {
        let v = self.read_int();
        self.g.err_mask_long = v;
        self.g.error_mask = v as i16;
        self.read_int();
        self.read_int();
    }

    /// 0x10308: `error_status` is never read by any command.
    pub fn set_error(&mut self, bits: u16) {
        let m = bits & self.g.error_mask as u16;
        if m != 0 {
            self.g.error_status |= m as u8;
        }
    }

    /// 0x11228: next byte, not consumed. Blocks; while waiting it finishes queued motion,
    /// runs the demo if enabled, services the jog keys and eventually lifts the tool.
    pub fn rx_peek(&mut self) -> u16 {
        'wait: {
            if self.g.rx_count != 0 {
                break 'wait;
            }
            self.g.rx_starved = 1;
            for _ in 0..100 {
                self.delay_ticks(10);
                if self.g.rx_count != 0 {
                    break 'wait;
                }
            }
            // idle: finish everything that is queued
            self.hook_nop();
            self.motion_flush();
            self.pen_return_to_saved();
            self.motion_drain();
            self.wait_motion_done();
            self.g.reply_via_sci = 0;
            if self.g.demo_mode != 0 {
                self.demo_run();
            }
            for _ in 0..200 {
                self.delay_ticks_jog(10);
                if self.g.rx_count != 0 {
                    break 'wait;
                }
            }
            if self.g.config_byte & 0x20 == 0 {
                self.tool_set(0); // tool up
            }
            if self.g.jog_keys == 0 {
                self.g.port600010_shadow |= 0x0c;
                self.hal
                    .write16(PORT600010, self.g.port600010_shadow as u16);
            }
            self.idle_timer_reset();
            self.g.rx_starved = 1;
            while self.g.rx_count == 0 {
                if self.g.jog_keys == 0 {
                    self.g.port600010_shadow |= 0x0c;
                    self.hal
                        .write16(PORT600010, self.g.port600010_shadow as u16);
                }
                self.delay_ticks_jog(1);
            }
        }
        self.g.rx_starved = 0;
        self.idle_timer_reset();
        self.rx_byte(self.g.rx_rd_ptr) as u16
    }

    /// 0x11368
    pub fn rx_getc(&mut self) -> u16 {
        let c = self.rx_peek();
        self.g.rx_count = self.g.rx_count.wrapping_sub(1);
        self.g.rx_rd_ptr = self.g.rx_rd_ptr.wrapping_add(1);
        // A pointer into ROM (the demo job, see `demo_run`) is an absolute address above
        // the ring and never compares >= base + size in the original, so it never wraps.
        if self.g.rx_rd_ptr < WORKBUF_SIZE && self.g.rx_rd_ptr >= self.rx_end() {
            self.g.rx_rd_ptr = self.g.rx_buf_base;
        }
        c
    }

    /// 0x113e4: waits for the previous reply to go out; `nfields` is ignored.
    pub fn reply_begin(&mut self, nfields: i16) {
        let _ = nfields;
        while self.g.tx_busy != 0 {
            self.delay_ticks(10);
        }
        self.g.tx_buf[0] = 0;
        self.g.tx_len = 0;
    }

    /// 0x1141e: append to `tx_buf`, keeping it NUL-terminated.
    pub fn reply_putc(&mut self, c: u8) {
        let i = self.g.tx_len as u16 as usize;
        if let Some(b) = self.g.tx_buf.get_mut(i) {
            *b = c;
        }
        self.g.tx_len = self.g.tx_len.wrapping_add(1);
        if let Some(b) = self.g.tx_buf.get_mut(i + 1) {
            *b = 0;
        }
    }

    /// 0x1145a: start sending `tx_buf` on USB bulk IN.
    pub fn usb_reply_send(&mut self) {
        self.g.usb_tx_offset = 0;
        self.g.usb_tx_remaining = self.g.tx_len;
        self.g.tx_busy = (self.g.tx_len != 0) as u8;
        self.io_bset8(USB_IER_B1, 0);
        self.usb_ier_sync();
    }

    /// 0x114ba: send on the interface the last data came from.
    pub fn reply_send(&mut self) {
        if self.g.reply_via_sci == 0 {
            // (interrupts masked around the enable)
            self.g.usb_tx_offset = 0;
            self.g.usb_tx_remaining = self.g.tx_len;
            self.g.tx_busy = (self.g.tx_len != 0) as u8;
            self.io_bset8(USB_IER_B1, 0);
            self.usb_ier_sync();
        } else {
            self.g.tx_busy = (self.g.tx_len != 0) as u8;
            self.g.sci_tx_idx = 0;
            let v = self.hal.read8(SCI0_SCR);
            self.hal.write8(SCI0_SCR, v | 0x84); // TIE | TEIE
        }
    }

    /// 0x11556: USB bulk OUT (EP1) data. Handles the immediate `ESC n` sequences; ESC and
    /// its argument must be in the same packet.
    pub fn usb_bulk_out_rx(&mut self) {
        if self.g.rx_count as u32 > (self.g.rx_buf_size as u32).wrapping_sub(100) {
            // buffer almost full: stop accepting, the host gets NAKed
            self.io_bclr8(USB_IER_B1, 2);
            self.usb_ier_sync();
            return;
        }
        let mut n = self.hal.read8(USB_EP1_OUT_CNT) as u16;
        while n != 0 {
            let mut c = self.hal.read8(USB_EP1_OUT_FIFO);
            if c == ESC {
                c = self.hal.read8(USB_EP1_OUT_FIFO);
                match c {
                    0x00 => {
                        // ESC 00 n: remote jog keys (active low)
                        self.idle_timer_reset2();
                        self.g.jog_keys = self.hal.read8(USB_EP1_OUT_FIFO);
                        n = n.wrapping_sub(3);
                        continue;
                    }
                    0x01 => {
                        // enter the boot loader's update protocol (trapa #1, vector 9 is the
                        // loader's; in main.mot it is an empty rte and 0x01 is stored)
                        self.io_bset8(USB_TRIG, 5);
                    }
                    0x02 => {
                        // "1" = online, "0" = soft power off
                        let r = if self.g.usb_suspended == 0 {
                            b'1'
                        } else {
                            b'0'
                        };
                        self.usb_immediate_reply(r);
                        n = n.wrapping_sub(2);
                        continue;
                    }
                    0x03 => {
                        self.g.cancel_request = 1;
                        n = n.wrapping_sub(2);
                        continue;
                    }
                    0x04 => {
                        n = n.wrapping_sub(2);
                        continue;
                    }
                    0x05 => {
                        // "1" = busy / holding data, "0" = idle waiting for data
                        let r = if self.g.rx_starved == 0 { b'1' } else { b'0' };
                        self.usb_immediate_reply(r);
                        n = n.wrapping_sub(2);
                        continue;
                    }
                    // ESC x: ESC dropped, x stored. Bug: n is decremented only once.
                    _ => {}
                }
            }
            if self.g.usb_suspended == 0 {
                self.rx_put(c);
            }
            n = n.wrapping_sub(1);
        }
        self.io_bset8(USB_TRIG, 5); // re-arm the OUT FIFO
    }

    /// 0x11796: called every timer tick; re-enables bulk OUT once there is room again.
    pub fn usb_rx_flow_check(&mut self) {
        if self.g.usb_ier_shadow & 0x40000 == 0
            && (self.g.rx_count as u32) < (self.g.rx_buf_size as u32).wrapping_sub(110)
            && self.g.rx_blocked == 0
        {
            // (interrupts masked around the enable)
            self.io_bset8(USB_IER_B1, 2);
            self.usb_ier_sync();
        }
    }

    /// 0x1181c
    pub fn rx_flush(&mut self) {
        self.g.rx_count = 0;
        self.g.rx_wr_ptr = self.g.rx_buf_base;
        self.g.rx_rd_ptr = self.g.rx_buf_base;
    }

    /// 0x11852: `rx_flush` with interrupts masked (implicit in the cooperative model).
    pub fn rx_flush_masked(&mut self) {
        self.rx_flush();
    }

    /// 0x11882
    pub fn rx_init(&mut self) {
        self.g.rx_blocked = 0;
        self.g.rx_count = 0;
        self.g.rx_buf_base = self.g.workbuf_ptrs[0];
        self.g.rx_buf_size = self.g.workbuf_sizes[0].wrapping_sub(4);
        self.g.rx_wr_ptr = self.g.rx_buf_base;
        self.g.rx_rd_ptr = self.g.rx_buf_base;
        self.g.tx_len = 0;
        self.g.tx_busy = 0;
        self.input.rx_b35d = 0;
        self.input.rx_b2f0 = 0;
    }

    /// 0x11902
    pub fn is_terminator(&mut self, c: u16) -> i16 {
        (c == self.g.term1 as u16 || c == self.g.term2 as u16) as i16
    }

    /// 0x11936: >= 0 for characters that start a command ('!'..'*', '/', ':'..'_'), else -1.
    pub fn cmd_class(&mut self, c: u8) -> i16 {
        let c = c as i16;
        if c < 0x60 {
            if c < 0x3a {
                if c == 0x2f {
                    return 10;
                }
                if c < 0x2b && c > 0x20 {
                    return c - 0x21;
                }
                return -1;
            }
            return c - 0x2f;
        }
        -1
    }

    /// 0x1199e: 0..9 for a digit (consumed), -3 for '.' (consumed), -2 for a terminator or
    /// command character, -1 for anything else (not consumed). NUL bytes are skipped.
    pub fn read_digit(&mut self) -> i16 {
        let mut c;
        loop {
            c = self.rx_peek();
            if c != 0 {
                break;
            }
            self.rx_getc();
        }
        if (0x30..=0x39).contains(&c) {
            self.rx_getc();
            return c as i16 - 0x30;
        }
        if self.is_terminator(c) != 0 || self.cmd_class(c as u8) != -1 {
            return D_END;
        }
        if c == 0x2e {
            self.rx_getc();
            return D_POINT;
        }
        D_JUNK
    }

    /// 0x11a36: `[junk/'-']* digits* ['.' d1 [d2 [digits*]]]`. The magnitude is limited to
    /// 0x7fffff (+) / 0x800000 (-), overflow raises error 8. The fraction digits are left in
    /// `num_frac1`/`num_frac2` (unsigned).
    pub fn read_number(&mut self) -> i32 {
        let mut neg = false;
        let mut limit: i32 = 0x7fffff;
        let mut acc: i32;
        self.g.num_frac1 = 0;
        self.g.num_frac2 = 0;
        let mut d;
        loop {
            d = self.read_digit();
            if d != D_JUNK {
                break;
            }
            if self.rx_getc() == 0x2d {
                neg = true;
                limit = 0x800000;
            }
        }
        if d < 0 {
            acc = 0;
        } else {
            acc = d as i32;
            loop {
                d = self.read_digit();
                if d < 0 {
                    break;
                }
                if acc <= limit {
                    acc = acc.wrapping_mul(10).wrapping_add(d as i32);
                }
            }
        }
        if d == D_POINT {
            let f = self.read_digit();
            if f >= 0 {
                self.g.num_frac1 = f;
                let f = self.read_digit();
                if f >= 0 {
                    self.g.num_frac2 = f;
                    while self.read_digit() >= 0 {}
                }
            }
        }
        if acc > limit {
            self.set_error(8);
            acc = limit;
        }
        if neg {
            acc = acc.wrapping_neg();
        }
        acc
    }

    /// 0x11b72: rounded half away from zero (note: "-0.5" gives +1).
    pub fn read_int(&mut self) -> i32 {
        let mut v = self.read_number();
        if self.g.num_frac1 >= 5 {
            v = if v < 0 {
                v.wrapping_sub(1)
            } else {
                v.wrapping_add(1)
            };
        }
        v
    }

    /// 0x11bc6: coordinate in internal steps = value * steps_per_unit, the fraction rounded to
    /// the step grid (note: "-0.x" loses the sign).
    pub fn read_coord(&mut self) -> i32 {
        let mut v = self.read_number();
        let f: i16;
        match self.g.steps_per_unit {
            10 => {
                v = v.wrapping_mul(10);
                f = self.g.num_frac1 + (self.g.num_frac2 >= 5) as i16;
            }
            5 => {
                v = v.wrapping_mul(5);
                f = (self.g.num_frac1 + 1) / 2;
            }
            2 => {
                v = v.wrapping_mul(2);
                self.g.num_frac2 = self.g.num_frac1;
                let d = self.g.num_frac2;
                f = if d <= 7 {
                    if d <= 2 {
                        0
                    } else {
                        1
                    }
                } else {
                    2
                };
            }
            _ => {
                // 20
                v = v.wrapping_mul(20);
                let d = self.g.num_frac2;
                let r = if d <= 7 {
                    if d > 2 {
                        1
                    } else {
                        0
                    }
                } else {
                    2
                };
                f = self.g.num_frac1 + self.g.num_frac1 + r;
            }
        }
        let f = f as i32;
        v.wrapping_add(if v < 0 { -f } else { f })
    }

    /// 0x12264: step size from the persistent config bits 3..2.
    pub fn load_step_size(&mut self) -> u8 {
        let s = rom::STEP_TABLE[((self.g.config_byte >> 2) & 3) as usize];
        self.g.steps_per_unit = s as i16;
        s
    }

    /// 0x131c0: both terminators are ETX; `=` is a no-op, so this is the only setter.
    pub fn init_terminators(&mut self) {
        self.g.term2 = 0x03;
        self.g.term1 = 0x03;
        let t = self.g.term1;
        self.term_changed_hook(t);
    }

    /// 0x13252: right-aligned decimal, at least `width` characters, space padded. Non-zero
    /// values carry a sign character (' ' or '-'); zero is "0".
    pub fn reply_number(&mut self, width: i16, value: i32) {
        // b[1..=10] is the original 10-cell buffer; b[0] is the stack cell below it (the loop
        // counter), which receives the sign of a 10-digit number.
        let mut b = [b' ' as i16; 11];
        let mut p: isize = 10;
        let mut v = value;
        let start = if v == 0 {
            b[10] = b'0' as i16;
            (11 - width as isize).min(p)
        } else {
            let sign = if v < 0 {
                v = v.wrapping_neg();
                b'-'
            } else {
                b' '
            } as i16;
            let mut done = false;
            for _ in 0..10 {
                b[p as usize] = (v % 10) as i16 + 0x30;
                p -= 1;
                v /= 10;
                if v == 0 {
                    b[p as usize] = sign;
                    done = true;
                    break;
                }
            }
            if done {
                (11 - width as isize).min(p)
            } else {
                1
            }
        };
        // TODO: width > 11 would read stack cells below the buffer in the original; clamped.
        for k in start.max(0)..=10 {
            self.reply_putc(b[k as usize] as u8);
        }
    }

    /// 0x133be
    pub fn reply_number_comma(&mut self, width: i16, value: i32) {
        self.reply_number(width, value);
        self.reply_putc(b',');
    }

    /// 0x133ee: number, terminator(s), send.
    pub fn reply_number_end(&mut self, width: i16, value: i32) {
        self.reply_number(width, value);
        let t1 = self.g.term1;
        self.reply_putc(t1);
        if self.g.term1 != self.g.term2 {
            let t2 = self.g.term2;
            self.reply_putc(t2);
        }
        self.reply_send();
    }

    /// 0x13ab2
    pub fn read_point(&mut self, x: &mut i32, y: &mut i32) {
        *x = self.read_coord();
        *y = self.read_coord();
    }

    /// 0x17648: `x/steps_per_unit,y/steps_per_unit` (width 6, truncating division), ETX.
    pub fn reply_point(&mut self, cmd: i16, x: i32, y: i32) {
        let _ = cmd;
        self.reply_begin(2);
        let s = self.g.steps_per_unit as i32;
        self.reply_number_comma(6, div_l(x, s));
        let s = self.g.steps_per_unit as i32;
        self.reply_number_end(6, div_l(y, s));
    }

    /// 0x1f458: SCI0 async mode (SMR 0x08: 8 bits, no parity, 2 stop bits; BRR 0x33),
    /// receive interrupt on.
    pub fn sci0_init(&mut self) {
        self.io_bclr8(MSTPCRB, 7); // SCI0 module on
        self.g.reply_via_sci = 0;
        self.input.sci_alt_input = 0;
        self.g.sci_esc_state = 0;
        self.hal.write8(SCI0_SCR, 0);
        self.hal.write8(SCI0_SMR, 0x08);
        self.hal.write8(SCI0_SCMR, 0xf2);
        self.hal.write8(SCI0_EXT, 0);
        self.hal.write8(SCI0_BRR, 0x33);
        self.delay_ticks(2);
        self.hal.write8(SCI0_SCR, 0x70); // RIE | TE | RE
    }

    /// 0x1f4a4: SCI0 receive. Only `ESC 00 n` (jog) and `ESC 02` (cancel) are understood.
    pub fn sci0_rxi_isr(&mut self) {
        if self.input.sci_alt_input != 0 {
            self.nop_1f62c();
            return;
        }
        let c = self.hal.read8(SCI0_RDR);
        self.io_bclr8(SCI0_SSR, 6); // clear RDRF
        match self.g.sci_esc_state {
            0 => {
                if c == ESC {
                    self.g.sci_esc_state = 1;
                } else {
                    self.g.reply_via_sci = 1;
                    self.rx_put(c);
                }
            }
            1 => {
                if c == 0x00 {
                    self.g.sci_esc_state += 1;
                } else if c == 0x02 {
                    // ESC 02: cancel (USB uses ESC 03)
                    self.g.cancel_request = 1;
                    self.g.sci_esc_state = 0;
                }
                // any other byte: swallowed, state stays 1 (firmware bug)
            }
            _ => {
                self.g.jog_keys = c;
                self.g.sci_esc_state = 0;
            }
        }
    }

    /// 0x1f592: SCI0 receive error: remember and clear ORER/FER/PER.
    pub fn sci0_eri_isr(&mut self) {
        let s = self.hal.read8(SCI0_SSR);
        if s & 0x38 != 0 {
            self.input.sci_error = s & 0x38;
            let v = self.hal.read8(SCI0_SSR);
            self.hal.write8(SCI0_SSR, v & 0xc7);
        }
    }

    /// 0x1f5c6: SCI0 transmit data empty: next byte of `tx_buf`.
    pub fn sci0_txi_isr(&mut self) {
        if self.input.sci_alt_input != 0 {
            self.nop_1f638();
            return;
        }
        let i = self.g.sci_tx_idx as u16;
        self.g.sci_tx_idx = i.wrapping_add(1) as i16;
        let b = self.g.tx_buf.get(i as usize).copied().unwrap_or(0);
        self.hal.write8(SCI0_TDR, b);
        self.io_bclr8(SCI0_SSR, 7); // clear TDRE
        if self.g.sci_tx_idx as u16 >= self.g.tx_len as u16 {
            self.g.tx_busy = 0;
            self.io_bclr8(SCI0_SCR, 7); // TIE off
        }
    }

    /// 0x1f61c: SCI0 transmit end: TEIE off.
    pub fn sci0_tei_isr(&mut self) {
        self.io_bclr8(SCI0_SCR, 2);
    }

    /// 0x1f66c
    pub fn usb_tx_idle(&mut self) {
        self.g.usb_tx_remaining = 0;
        self.io_bclr8(USB_IER_B1, 1);
        self.usb_ier_sync();
        let v = self.hal.read8(USB_CTRL0);
        self.hal.write8(USB_CTRL0, v | 0x1c);
        self.io_bclr8(MSTPCRB, 0);
    }

    /// 0x220b2: USB interrupt (vector 104). Dispatches through the event table at ROM 0x290d2
    /// on `status & usb_ier_shadow`.
    pub fn usb_isr(&mut self) {
        let raw = self.hal.read32(USB_ISR);
        let mut i = if (raw >> 24) as u8 == 0 { 4 } else { 0 };
        let st = raw & self.g.usb_ier_shadow;
        loop {
            if USB_EVENTS[i].1 == 0xff {
                return;
            }
            if st & USB_EVENTS[i].0 != 0 {
                break;
            }
            i += 1;
        }
        // control endpoint in the OUT state: the next entry handles the event
        if ep_u16(USB_EVENTS[i].1, 2) == 0 && self.g.usb_ep0_state == 2 {
            i += 1;
        }
        let (_, ep, ep2, h) = USB_EVENTS[i];
        self.usb_dispatch(h, st, ep, ep2);
    }

    /// 0x223f4: USB bus reset. The first one after power-up only re-enables the interrupt;
    /// later ones reprogram the endpoint configuration.
    pub fn usb_bus_reset_handler(&mut self) {
        if self.g.usb_cfg_pending == 1 {
            self.hal.write8(USB_ISR_B3, 0x7f);
            self.g.usb_cfg_pending = 0;
            if self.hal.read32(USB_ISR) & 2 == 2 && self.hal.read32(USB_ISR) & 1 != 1 {
                self.hal.write8(USB_EP0_CFG, 0x36);
                self.io_bset8(PORT_FFFF02, 6);
                self.io_bclr8(USB_CTRL0, 0);
            }
            self.io_bset8(USB_IER_B3, 0);
            self.usb_ier_sync();
        } else {
            self.io_bclr8(USB_CTRL0, 1);
            self.hal.write8(USB_ISR_B3, 0x7f);
            for (i, &v) in USB_EP_CFG_INIT.iter().enumerate() {
                self.hal.write8(USB_EP_CFG + i as u32, v);
            }
            self.hal.write32(USB_IER, 0x8f06_0081);
            self.hal.write8(USB_C00082, 0);
            self.io_bset8(USB_C00089, 7);
            self.io_bclr8(USB_IER_B1, 1); // IER = 0x8f040081
            self.usb_ier_sync();
            self.hal.write32(USB_C000C8, 0);
        }
    }

    /// 0x2288c
    pub fn usb_suspend_handler(&mut self) {
        self.hal.write8(USB_ISR, 0x7f);
        self.hal.write8(USB_EP0_CFG, 0x36);
        self.hal.write16(USB_C00088, 0x80);
    }

    /// 0x228c0: resume; also releases the remote jog keys.
    pub fn usb_resume_handler(&mut self) {
        self.hal.write8(USB_ISR_B3, 0xfe);
        let s = self.hal.read32(USB_ISR);
        if s & 2 == 2 {
            self.hal.write8(USB_EP0_CFG, 0x36);
            self.io_bset8(PORT_FFFF02, 6);
            self.io_bclr8(USB_CTRL0, 0);
        } else {
            self.io_bset8(USB_CTRL0, 0);
            self.io_bclr8(PORT_FFFF02, 6);
        }
        self.g.jog_keys = 0;
    }
}

/// Signed long division as `__divmodsi4` (truncating).
// TODO: the original's result for a zero divisor is not known; 0 is returned.
fn div_l(a: i32, b: i32) -> i32 {
    if b == 0 {
        0
    } else {
        a.wrapping_div(b)
    }
}
