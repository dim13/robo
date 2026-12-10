//! 93Cxx serial EEPROM driver and settings (subsys_F.c).
//!
//! The settings live in a Microwire EEPROM, a ROHM BR93LC56 (128 x 16-bit words; 8-bit word
//! address field with bit 7 ignored, the same commands as a 93C66).
//! Only words 0x00..0x1E are used. It is bit-banged on port 0xFFFF00 (bit 5 SK, bit 6 CS, bit 7 DI)
//! with DO read on port 0xFFFFB0 bit 4. All lines are active high (non-inverted); DO high also
//! means "ready" after a write or erase. The firmware addresses EEPROM bytes as
//! 0x300000 + offset; words are big-endian (even byte offset = high byte).

use crate::{Cc100, Hal};

/// Microwire outputs: bit 5 SK, bit 6 CS, bit 7 DI.
pub const PORT_UWIRE: u32 = 0xffff00;
/// Microwire input: bit 4 DO (data out of the EEPROM, high = ready).
pub const PORT_UWIRE_DO: u32 = 0xffffb0;
const SK: u8 = 0x20;
const CS: u8 = 0x40;
const DI: u8 = 0x80;
const DO: u8 = 0x10;

/// Base of the firmware's EEPROM byte address space.
pub const EEPROM_BASE: i32 = 0x300000;

/// RAM private to this subsystem (globals not in `Globals`).
#[derive(Default)]
pub struct State {
    /// 0xffb369: low byte of the 16-bit config word at 0xFFB368 (the high byte is
    /// `Globals::config_byte`).
    pub config_low: u8,
    /// 0xffb500: set to 1000000 by `load_config_word`, not read anywhere in 2.30.
    pub ffb500: i32,
}

impl<H: Hal> Cc100<H> {
    /// Config word at 0xFFB368 (high byte `config_byte`, low byte `config_low`).
    fn config_word(&self) -> u16 {
        (self.g.config_byte as u16) << 8 | self.eeprom.config_low as u16
    }

    /// 0x11dc2: format / upgrade the EEPROM. A fall-through switch in the original:
    /// 0 = erase all, device defaults, hook, user defaults, then blink the LED forever (factory
    /// test); 10000 = hook + user defaults; 10001 = hook only; 10002..10004 = nothing;
    /// -1 = user defaults only.
    pub fn eeprom_format(&mut self, version: i16) {
        let mut stage = match version {
            0 => 0,
            10000 | 10001 => 1,
            10002..=10004 => 2,
            -1 => 3,
            _ => 4,
        };
        if stage == 0 {
            self.eeprom_erase_all();
            self.eeprom_load_defaults();
            stage = 1;
        }
        if stage == 1 {
            self.eeprom_format_hook();
            stage = 2;
        }
        if stage == 2 {
            stage = if version <= 10000 { 3 } else { 4 };
        }
        if stage == 3 {
            self.eeprom_factory_reset();
        }
        self.delay_ticks(10);
        if version == 0 {
            loop {
                self.delay_ticks(500);
                let v = self.hal.read8(crate::power::PORT_LED);
                self.hal.write8(crate::power::PORT_LED, v & !0x08);
                self.delay_ticks(500);
                let v = self.hal.read8(crate::power::PORT_LED);
                self.hal.write8(crate::power::PORT_LED, v | 0x08);
            }
        }
    }

    /// 0x11e3e: factory defaults of the device-calibration area.
    pub fn eeprom_load_defaults(&mut self) {
        self.eeprom_write_word(10001, 0x300002); // format marker
        self.eeprom_write_byte(14, 0x300013); // axis tweak X
        self.eeprom_write_byte(0, 0x300014); // axis tweak Y
        self.eeprom_write_word(0, 0x300016); // axis tweak diagonal
        self.eeprom_write_word(164, 0x300008); // force table levels 1..3
        self.eeprom_write_word(177, 0x30000a);
        self.eeprom_write_word(203, 0x30000c);
        self.eeprom_write_byte(0, 0x300012);
        self.eeprom_write_byte(b'x', 0x300029); // reg-mark nibbles 8 / 7
        self.eeprom_write_byte(0, 0x300018);
        self.eeprom_write_byte(5, 0x300028); // reg-mark parameter
        self.eeprom_write_word(0, 0x300020); // mark sensor offset X
        self.eeprom_write_word(0, 0x300022); // mark sensor offset Y
        self.eeprom_write_word(5, 0x30001a); // power-save idle minutes
        self.eeprom_write_byte(0, 0x30002a); // X backlash
        self.eeprom_write_byte(0, 0x300019); // sensor calibration result
        self.eeprom_write_byte(0, 0x30002c); // solenoid press profile
        self.eeprom_write_byte(3, 0x300039); // track-enhancing passes
                                             // Default config word, built in an uninitialised stack word: bits 7..4 cleared, step
                                             // size index (bits 3..2) = 1, bit 1 set. Bit 0 and the low byte are stack garbage in
                                             // the original; 0 here.
        let hi: u8 = 0x04 | 0x02;
        self.config_word_store(u16::from_be_bytes([hi, 0]));
    }

    /// 0x11f7e: factory defaults of the user settings (service `g17`).
    pub fn eeprom_factory_reset(&mut self) {
        self.eeprom_write_word(0, 0x30001c); // distance correction A
        self.eeprom_write_word(0, 0x30001e); // distance correction B
        self.eeprom_write_word(0, 0x300024); // registration calibration X
        self.eeprom_write_word(0, 0x300026); // registration calibration Y
        self.eeprom_write_byte(10, 0x300034); // speed
        self.eeprom_write_byte(3, 0x300035); // acceleration
        self.eeprom_write_byte(0, 0x300036);
        self.eeprom_write_byte(0, 0x300037); // orientation
        self.eeprom_write_byte(0, 0x300038);
        self.eeprom_write_byte(1, 0x30002b);
        self.eeprom_write_byte(1, 0x30003a); // media type
        self.eeprom_write_byte(0, 0x30003b); // cutting force
        self.eeprom_write_byte(0, 0x30003c); // track enhancing disabled
    }

    /// 0x12034: empty hook.
    pub fn eeprom_format_hook(&mut self) {}

    /// 0x12040: distance correction (EEPROM 0x1c/0x1e, ±200 = ±2 %) and axis tweaks.
    pub fn load_axis_correction(&mut self) {
        let a = self.eeprom_read_word(0x30001c) as i32;
        let b = self.eeprom_read_word(0x30001e) as i32;
        self.g.distcorr_inv_x = 1.0 + a as f64 / 10000.0;
        self.g.distcorr_inv_y = 1.0 + b as f64 / 10000.0;
        let mut tx = self.eeprom_read_byte(0x300013) as i8 as i32;
        let mut ty = self.eeprom_read_byte(0x300014) as i8 as i32;
        let diag = self.eeprom_read_word(0x300016) as i32;
        tx = tx.clamp(-60, 60);
        ty = ty.clamp(-60, 60);
        // 0xf096 distcorr_compute(er0 = tx, er1 = ty, stack = diag)
        self.distcorr_compute_args(tx, ty, diag);
    }

    /// 0x121aa
    pub fn clear_device_offsets(&mut self) -> i32 {
        self.g.origin_y = 0;
        self.g.origin_x = 0;
        self.g.offset_y = 0;
        self.g.offset_x = 0;
        0
    }

    /// 0x121da: load all persistent settings (boot, `TT`).
    pub fn settings_load(&mut self) -> i32 {
        self.load_force_table();
        self.load_config_word();
        self.apply_force();
        self.regmark_init();
        self.load_axis_correction();
        self.pen_tables_init();
        self.power.idle_limit = self.eeprom_read_word(0x30001a) as u16;
        if self.power.idle_limit == 0 {
            self.power.idle_limit = 5;
        }
        self.motion.press_profile_sel = (self.eeprom_read_byte(0x30002c) as i8).clamp(0, 1);
        self.g.media_mode = 1;
        self.g.motor_y_bias = 0;
        0
    }

    /// 0x1228e
    pub fn load_config_word(&mut self) {
        self.g.kana_enabled = 0; // 0xffb26c
        self.eeprom.ffb500 = 1000000;
        self.config_word_read();
        self.load_step_size();
    }

    /// 0x122c0: read the config word into 0xFFB368. The original reads the long at EEPROM 0x04
    /// (low word at 0x04, high word at 0x06) into a stack long and stores its first, i.e. high,
    /// word: the config word lives in EEPROM word 0x06.
    pub fn config_word_read(&mut self) {
        let l = self.eeprom_read_long(0x300004) as u32;
        let w = (l >> 16) as u16;
        self.g.config_byte = (w >> 8) as u8;
        self.eeprom.config_low = w as u8;
    }

    /// 0x12302: save the config word. Callers push the 16-bit word; the original reads a long
    /// at the argument address, so the word becomes the high half (EEPROM 0x06) and the low
    /// half (EEPROM 0x04) is two bytes of the caller's stack frame (0 here).
    pub fn config_word_save(&mut self) {
        let w = self.config_word();
        self.config_word_store(w);
    }

    /// 0x12302 with an explicit argument (the original takes the word on the stack).
    fn config_word_store(&mut self, w: u16) {
        self.eeprom_write_long(((w as u32) << 16) as i32, 0x300004);
    }

    /// 0x12332: called at every boot. Word 0x02 is the format marker.
    pub fn eeprom_check_format(&mut self) {
        let mut marker = self.eeprom_read_word(0x300002);
        if marker < 1 {
            marker = 9999;
        }
        if marker < 10001 {
            self.eeprom_format(marker + 1);
            self.eeprom_write_word(10001, 0x300002);
        }
    }

    fn uwire_pin(&mut self, mask: u8, level: u8) {
        let v = self.hal.read8(PORT_UWIRE);
        self.hal
            .write8(PORT_UWIRE, if level == 0 { v & !mask } else { v | mask });
    }

    /// 0x12380
    pub fn uwire_sk(&mut self, level: u8) {
        self.uwire_pin(SK, level);
    }

    /// 0x123a0
    pub fn uwire_cs(&mut self, level: u8) {
        self.uwire_pin(CS, level);
    }

    /// 0x123c0
    pub fn uwire_di(&mut self, level: u8) {
        self.uwire_pin(DI, level);
    }

    /// 0x123e0: one dummy clock, then `nbits` bits MSB first (DI set while SK is low, latched
    /// by the rising edge); DI is left low.
    pub fn uwire_shift_out(&mut self, nbits: i16, bits: u32) {
        let mut bits = bits;
        self.uwire_sk(1);
        self.uwire_sk(0);
        let mut i: u16 = 0;
        while i < nbits as u16 {
            self.uwire_di((bits >> 31) as u8);
            bits <<= 1;
            self.uwire_sk(1);
            self.uwire_sk(0);
            i += 1;
        }
        self.uwire_di(0);
    }

    /// 0x12440: CS high, shift, CS low.
    pub fn uwire_command(&mut self, nbits: i16, bits: u32) {
        self.uwire_cs(1);
        self.uwire_shift_out(nbits, bits);
        self.uwire_cs(0);
    }

    /// 0x1246a: EWEN, 1 00 11xxxxxx.
    pub fn eeprom_ewen(&mut self) {
        self.uwire_command(11, 0x9800_0000);
    }

    /// 0x12492: EWDS, 1 00 00xxxxxx.
    pub fn eeprom_ewds(&mut self) {
        self.uwire_command(11, 0x8000_0000);
    }

    /// Raise CS after a programming command and wait until DO reads high (ready).
    fn uwire_wait_ready(&mut self) {
        self.spin_delay(10);
        self.uwire_cs(1);
        self.spin_delay(1);
        while self.hal.read8(PORT_UWIRE_DO) & DO == 0 {
            self.spin_delay(1);
        }
        self.uwire_cs(0);
    }

    /// 0x124ba "erase all": really WRAL (1 00 01xxxxxx + 16 data bits = 27 bits) with data
    /// 0x0000, so every word becomes 0. Waits for ready.
    pub fn eeprom_erase_all(&mut self) {
        self.imask_set(2);
        self.eeprom_ewen();
        self.uwire_command(27, 0x8800_0000);
        self.uwire_wait_ready();
        self.eeprom_ewds();
        self.imask_set(0);
    }

    /// 0x12528: READ, 1 10 + 8-bit word address, then 16 data bits (D15 first), each sampled
    /// after a SK pulse.
    fn eeprom_read_word_raw(&mut self, off: u32) -> u16 {
        self.imask_set(2);
        let cmd = ((off >> 1) & 0xff) << 21 | 0xc000_0000;
        self.uwire_cs(1);
        self.uwire_shift_out(11, cmd);
        let mut v: u16 = 0;
        for _ in 0..16 {
            self.uwire_sk(1);
            self.uwire_sk(0);
            v = v << 1 | ((self.hal.read8(PORT_UWIRE_DO) >> 4) & 1) as u16;
        }
        self.uwire_cs(0);
        self.imask_set(0);
        v
    }

    /// 0x125f4: even offset = high byte of the word.
    fn eeprom_read_byte_raw(&mut self, off: u32) -> u8 {
        let w = self.eeprom_read_word_raw(off & 0xfffe);
        if off & 1 != 0 {
            w as u8
        } else {
            (w >> 8) as u8
        }
    }

    /// 0x12654: EWEN, WRITE (1 01 + 8-bit address + 16 data bits = 27 bits), wait ready, EWDS.
    fn eeprom_write_word_raw(&mut self, value: u16, off: u32) {
        self.imask_set(2);
        let cmd = ((((off >> 1) & 0xff) << 16) | value as u32) << 5 | 0xa000_0000;
        self.eeprom_ewen();
        self.uwire_command(27, cmd);
        self.uwire_wait_ready();
        self.eeprom_ewds();
        self.imask_set(0);
    }

    /// 0x1270c: read-modify-write of the containing word.
    fn eeprom_write_byte_raw(&mut self, value: u8, off: u32) {
        let w = self.eeprom_read_word_raw(off & 0xfffe);
        let w = if off & 1 != 0 {
            (w & 0xff00) | value as u16
        } else {
            (w & 0x00ff) | (value as u16) << 8
        };
        self.eeprom_write_word_raw(w, off & 0xfffe);
    }

    /// 0x12786
    pub fn eeprom_write_byte(&mut self, value: u8, addr: i32) {
        self.eeprom_write_byte_raw(value, addr.wrapping_sub(EEPROM_BASE) as u32);
    }

    /// 0x127d8
    pub fn eeprom_read_byte(&mut self, addr: i32) -> u8 {
        self.eeprom_read_byte_raw(addr.wrapping_sub(EEPROM_BASE) as u32)
    }

    /// 0x12828
    pub fn eeprom_write_word(&mut self, value: i16, addr: i32) {
        self.eeprom_write_word_raw(value as u16, addr.wrapping_sub(EEPROM_BASE) as u32);
    }

    /// 0x1287a
    pub fn eeprom_read_word(&mut self, addr: i32) -> i16 {
        self.eeprom_read_word_raw(addr.wrapping_sub(EEPROM_BASE) as u32) as i16
    }

    /// 0x128ca: low word at `addr`, high word at `addr + 2`.
    pub fn eeprom_write_long(&mut self, value: i32, addr: i32) {
        self.eeprom_write_word(value as i16, addr);
        self.eeprom_write_word((value >> 16) as i16, addr.wrapping_add(2));
    }

    /// 0x12922
    pub fn eeprom_read_long(&mut self, addr: i32) -> i32 {
        let hi = self.eeprom_read_word(addr.wrapping_add(2)) as u16 as u32;
        let lo = self.eeprom_read_word(addr) as u16 as u32;
        (hi << 16 | lo) as i32
    }

    /// `1 << bit` as the bit helpers compute it (shift loop on a signed char count).
    fn bit_mask(bit: u8) -> u8 {
        let n = bit as i8;
        if n <= 0 {
            1
        } else {
            1u16.checked_shl(n as u32).unwrap_or(0) as u8
        }
    }

    /// 0x1298a
    pub fn eeprom_set_bit(&mut self, bit: u8, addr: i32) {
        let v = self.eeprom_read_byte(addr);
        self.eeprom_write_byte(v | Self::bit_mask(bit), addr);
    }

    /// 0x129c0
    pub fn eeprom_clear_bit(&mut self, bit: u8, addr: i32) {
        let v = self.eeprom_read_byte(addr);
        self.eeprom_write_byte(v & !Self::bit_mask(bit), addr);
    }

    /// 0x129f8
    pub fn eeprom_toggle_bit(&mut self, bit: u8, addr: i32) {
        let v = self.eeprom_read_byte(addr);
        self.eeprom_write_byte(v ^ Self::bit_mask(bit), addr);
    }

    /// 0x13436
    pub fn settings_apply(&mut self) {
        self.settings_load();
        // 0x18256: empty hook
        self.apply_pen_params();
    }
}
