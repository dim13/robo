//! Query, pen and tool commands; reply formatting (control.c).

use crate::{Cc100, Hal};

/// Parameter store (EEPROM) addresses.
const NV_SPEED: i32 = 0x300034;
const NV_FORCE: i32 = 0x300035;
const NV_THICKNESS: i32 = 0x30003b;

/// RAM private to this subsystem (globals not in `Globals`).
#[derive(Default)]
pub struct State {}

/// Signed long division as `__divmodsi4` (truncating).
// TODO: the original's result for a zero divisor is not known; 0 is returned.
fn div_l(a: i32, b: i32) -> i32 {
    if b == 0 {
        0
    } else {
        a.wrapping_div(b)
    }
}

impl<H: Hal> Cc100<H> {
    /// 0x074bc `!l[,n]`: speed 1..10 (101..110 accepted); the pen number is ignored.
    pub fn cmd_speed(&mut self) {
        let mut l = self.read_int() as i16;
        if l >= 100 {
            l = l.wrapping_sub(100);
        }
        if l <= 10 && l > 0 {
            if self.end_of_params() == 0 {
                self.read_int(); // pen number, unused
            }
            self.set_speed(l);
        }
    }

    /// 0x07570 `*a,f[,n]`: force level 1..3; `a` and the pen number are ignored.
    pub fn cmd_force(&mut self) {
        self.read_int();
        let f = self.read_int() as i16;
        if f > 0 && f <= 3 {
            if self.end_of_params() == 0 {
                self.read_int();
            }
            self.set_force(f);
        }
    }

    /// 0x08002 `TT`: stop, reset the pen parameters and home the carriage.
    pub fn cmd_TT(&mut self) {
        self.hook_nop();
        self.motion_flush();
        self.wait_motion_done();
        self.tool_set(0); // tool up
        self.set_media_mode(1);
        self.settings_apply();
        for i in 0..8 {
            self.g.pen_cutter_offset[i] = 0;
        }
        self.select_pen_params();
        self.home_carriage();
        self.load_cutter_offset();
    }

    /// 0x0a268 `FCp,q[,n]`: cutter offset p 0..45, q 1..3 (each ignored when out of range).
    pub fn cmd_FC(&mut self) {
        let mut p = self.read_int() as i16;
        if p > 0x2d {
            p = -1;
        }
        if p < 0 {
            p = -1;
        }
        let mut q = self.read_int() as i16;
        if q > 3 {
            q = -1;
        }
        if q < 1 {
            q = -1;
        }
        if self.end_of_params() == 0 {
            self.read_int(); // pen, unused
        }
        if p != -1 {
            self.set_cutter_offset(p);
        }
        if q != -1 {
            self.set_cutter_offset_q(q);
        }
        self.g.pen_params_dirty = 1;
        self.apply_pen_params();
    }

    /// 0x0a316 `FDθ[,n]`: blade rotation threshold, degrees with two decimals (0..600.00).
    pub fn cmd_FD(&mut self) {
        let mut a: i32 = -1;
        if self.end_of_params() == 0 {
            a = self.read_angle();
        }
        if a < 0 {
            a = -1;
        }
        if a > 60000 {
            a = -1;
        }
        if a != -1 {
            let n: i16 = if self.end_of_params() == 0 {
                self.read_int() as i16
            } else {
                0
            };
            if n > -1 && n <= 8 {
                self.set_blade_rotation(a);
                self.g.pen_params_dirty = 1;
                self.apply_pen_params();
            }
        }
    }

    /// 0x0a3cc `FEp[,n]`: p 0 or 1.
    pub fn cmd_FE(&mut self) {
        let mut p: i32 = -1;
        if self.end_of_params() == 0 {
            p = self.read_int();
        }
        if p < 0 {
            p = -1;
        }
        if p > 1 {
            p = -1;
        }
        if p != -1 {
            if self.end_of_params() == 0 {
                self.read_int(); // pen, unused
            }
            self.set_FE(p as i16);
            self.g.pen_params_dirty = 1;
            self.apply_pen_params();
        }
    }

    /// 0x0a46e `FFa,b[,n]`: a, b 0..9, n 0..8.
    pub fn cmd_FF(&mut self) {
        let mut a: i32 = -1;
        if self.end_of_params() == 0 {
            a = self.read_int();
        }
        if a < 0 {
            a = -1;
        }
        if a > 9 {
            a = -1;
        }
        if a == -1 {
            return;
        }
        let mut b: i32 = -1;
        if self.end_of_params() == 0 {
            b = self.read_int();
        }
        if b < 0 {
            b = -1;
        }
        if b > 9 {
            b = -1;
        }
        if b == -1 {
            return;
        }
        let n: i16 = if self.end_of_params() == 0 {
            self.read_int() as i16
        } else {
            0
        };
        if n > -1 && n <= 8 {
            // a in the low word, b in the high word
            self.set_FF(((b as u32 & 0xffff) << 16 | (a as u32 & 0xffff)) as i32);
            self.g.pen_params_dirty = 1;
            self.apply_pen_params();
        }
    }

    /// 0x0a580 `FK[n]`: `fk_flag = n != 0`.
    pub fn cmd_FK(&mut self) {
        let mut n: i16 = 0;
        if self.end_of_params() == 0 {
            n = self.read_int() as i16;
        }
        self.g.fk_flag = (n != 0) as u8;
    }

    /// 0x13c06 `F` / `FS`: the length is stored; the feed hook is empty.
    pub fn cmd_chart_feed(&mut self) {
        self.g.chart_feed_len = self.read_coord();
        self.chart_feed_hook();
    }

    /// 0x14008 `SO` / `NP`: parameters are not parsed.
    pub fn set_origin_here(&mut self) {
        self.hook_nop();
        self.motion_flush();
        self.pen_return_to_saved();
        self.motion_drain();
        self.wait_motion_done();
        self.sync_device_pos();
        let x = if self.g.cutoff_radius == 0 {
            0
        } else {
            self.g.tool_off_x
        };
        let y = self.g.motor_target_y;
        self.set_carriage_origin(x, y);
        self.sync_device_pos();
    }

    /// 0x1769e `@`: `cur_outcode & 0x2f`.
    pub fn cmd_read_status2(&mut self) {
        let s = self.g.cur_outcode as u16 & 0x2f;
        self.reply_begin(1);
        self.reply_number_end(5, s as i16 as i32);
    }

    /// 0x176d6 `G`: current position and pen state.
    pub fn cmd_gin(&mut self, cmd: i16) {
        let _ = cmd;
        self.pen_restore();
        self.reply_begin(3);
        let s = self.g.steps_per_unit as i32;
        let x = div_l(self.g.cur_x, s);
        self.reply_number_comma(6, x);
        let s = self.g.steps_per_unit as i32;
        let y = div_l(self.g.cur_y, s);
        self.reply_number_comma(6, y);
        let p = self.gin_pen_state();
        self.reply_number_end(6, p);
    }

    /// 0x17740 `C`: same as `G`.
    pub fn cmd_call_gin(&mut self) {
        self.cmd_gin(0x47);
    }

    /// 0x17752 `U`
    pub fn cmd_read_upper_right(&mut self) {
        let (x, y) = (self.g.win_ur_x, self.g.win_ur_y);
        self.reply_point(0x55, x, y);
    }

    /// 0x177b0 `[`
    pub fn cmd_read_lower_left(&mut self) {
        let (x, y) = (self.g.win_ll_x, self.g.win_ll_y);
        self.reply_point(0x5b, x, y);
    }

    /// 0x1780e `?`
    pub fn cmd_read_offset(&mut self) {
        let (x, y) = (self.g.offset_x, self.g.offset_y);
        self.reply_point(0x3f, x, y);
    }

    /// 0x18262: `cur_tool * 10 | (tool_state bit 5)`. The decompile shows the bit inverted;
    /// the disassembly (`btst #5; bne`) keeps 1 when bit 5 is set.
    pub fn gin_pen_state(&mut self) -> i32 {
        let bit = (self.g.tool_state as u16 >> 5) & 1;
        let t = (self.g.cur_tool as u16).wrapping_mul(10);
        (t | bit) as i16 as i32
    }

    /// 0x1829e: the same speed for all pens; saved to NV 0x34.
    pub fn set_speed(&mut self, speed: i16) {
        self.motion_flush();
        if speed as u16 != self.eeprom_read_byte(NV_SPEED) as u16 {
            self.eeprom_write_byte(speed as u8, NV_SPEED);
        }
        for i in 0..8 {
            self.g.pen_speed[i] = speed;
        }
        self.g.pen_params_dirty = 1;
        self.pen_select_hook();
        self.apply_pen_params();
    }

    /// 0x18316: the same force level for all pens; cancels FX (NV 0x3b) and saves NV 0x35.
    pub fn set_force(&mut self, force: i16) {
        self.g.cut_force = 0;
        if self.g.cut_force as u16 != self.eeprom_read_byte(NV_THICKNESS) as u16 {
            let v = self.g.cut_force as u8;
            self.eeprom_write_byte(v, NV_THICKNESS);
        }
        self.motion_flush();
        if force as u16 != self.eeprom_read_byte(NV_FORCE) as u16 {
            self.eeprom_write_byte(force as u8, NV_FORCE);
        }
        for i in 0..8 {
            self.g.pen_force[i] = force;
        }
        self.g.pen_params_dirty = 1;
        self.pen_select_hook();
        self.apply_pen_params();
        self.apply_force();
    }
}
