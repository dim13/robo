//! Hardware access.
//!
//! The original firmware talks to its peripherals through memory-mapped registers (on-chip H8S
//! peripherals at 0xFFFExx..0xFFFFxx, external latches at 0x600000, the USB controller at
//! 0xC00000, the EEPROM port at 0x300000). The port keeps that model: every register access goes
//! through [`Hal`] with the original address, so the code stays a line-by-line match of the
//! decompiled C and a board support package (or the simulator) decides what an address does.
//!
//! Interrupts are delivered cooperatively. Wherever the firmware busy-waits it calls
//! [`crate::Cc100::idle`], which drains [`Hal::poll_irq`] and runs the matching handler.

/// Interrupt sources used by the firmware (vector number in the comment).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Irq {
    /// vec 18, IRQ2: power / panel key (`power_key_isr`)
    Key,
    /// vec 40, TPU channel X TGIA (`timer_x_isr`)
    TimerX,
    /// vec 44, TPU channel Y TGIA (`timer_y_isr`)
    TimerY,
    /// vec 64, TMR0 CMIA0, 1 ms system tick (`timer_tick_isr`)
    Tick,
    /// vec 80, SCI0 receive error (`sci0_eri_isr`)
    SciEri,
    /// vec 81, SCI0 receive data full (`sci0_rxi_isr`)
    SciRxi,
    /// vec 82, SCI0 transmit data empty (`sci0_txi_isr`)
    SciTxi,
    /// vec 83, SCI0 transmit end (`sci0_tei_isr`)
    SciTei,
    /// vec 104, USB function controller (`usb_isr`)
    Usb,
}

/// Register bus of the CC100 board. Multi-byte accesses are big-endian, as on the H8S.
pub trait Hal {
    fn read8(&mut self, addr: u32) -> u8;
    fn write8(&mut self, addr: u32, v: u8);

    fn read16(&mut self, addr: u32) -> u16 {
        (self.read8(addr) as u16) << 8 | self.read8(addr + 1) as u16
    }
    fn write16(&mut self, addr: u32, v: u16) {
        self.write8(addr, (v >> 8) as u8);
        self.write8(addr + 1, v as u8);
    }
    fn read32(&mut self, addr: u32) -> u32 {
        (self.read16(addr) as u32) << 16 | self.read16(addr + 2) as u32
    }
    fn write32(&mut self, addr: u32, v: u32) {
        self.write16(addr, (v >> 16) as u16);
        self.write16(addr + 2, v as u16);
    }

    /// The next pending interrupt, if any. On hardware this reports latched interrupt flags; a
    /// simulator advances its clock to the next event.
    fn poll_irq(&mut self) -> Option<Irq>;
}
