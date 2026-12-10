//! Pen tables and cutter-offset (blade swivel) compensation (subsys_E.c 0x10332-0x10fd8).
//!
//! The compensation is for a drag knife whose tip trails the tool axis by `cutoff_radius`.
//! Angles are in 1/1000 degree (360000 = full turn). Each pen-down move turns the blade to the
//! new direction (`cutoff_swivel`), then moves the axis to the target plus the lead vector
//! (r·cos, r·sin) so that the tip lands on the target.

use crate::{Cc100, Hal};

/// `tool_state` bit: tool is down.
const TOOL_DOWN: i16 = 0x20;
/// Swivel step: 15.000 degrees.
const SWIVEL_STEP: i32 = 15000;

/// RAM private to this subsystem (globals not in `Globals`).
///
/// Fields marked *shared* are also used by code owned by other modules; they are kept here
/// until the integrator moves them into `Globals`.
#[derive(Default)]
pub struct State {
    /// 0xffb2a0 / 0xffb2a4: working vector of the swivel (back-off point, then rotated lead).
    pub vec_x: i32,
    pub vec_y: i32,
    /// 0xffb2b0: D/A force used while cutting (force_level_value of the pen's `cutter_q`).
    pub cut_force_da: i16,
    /// 0xffb2b8: back-off distance before a lifted swivel (FF a × 20).
    pub backoff_len: i16,
    /// 0xffb2c0: 1 when the blade swivels in place (FE mode 2 with the tool down).
    pub swivel_in_place: u8,
}

impl<H: Hal> Cc100<H> {
    /// 0x10332: fill the per-pen tables from the EEPROM defaults.
    pub fn pen_tables_init(&mut self) {
        let mut speed = self.eeprom_read_byte(0x300034) as i8;
        if speed <= 0 || speed > 10 {
            speed = 10;
        }
        let mut force = self.eeprom_read_byte(0x300035) as i8;
        if force <= 0 || force > 3 {
            force = 3;
        }
        let offset: i8 = 0;
        let mut fe = self.eeprom_read_byte(0x300038) as i8;
        if !(0..=1).contains(&fe) {
            fe = 0;
        }
        for i in 0..8 {
            self.g.pen_speed[i] = speed as i16;
            self.g.pen_tab_b426[i] = 1;
            self.g.pen_force[i] = force as i16;
            self.g.pen_cutter_offset[i] = offset as i16;
            self.g.pen_cutter_q[i] = 1;
            self.g.pen_blade_rot[i] = 30000; // 30.000 deg swivel threshold
            self.g.pen_FE[i] = fe as i16;
            self.g.pen_FF_a[i] = 2;
            self.g.pen_FF_b[i] = 2;
        }
        self.g.fk_flag = 0;
        self.g.cut_force = self.eeprom_read_byte(0x30003b) as i16;
        self.g.media_type = self.eeprom_read_byte(0x30003a);
        let m = self.g.media_type as i8;
        if m <= 0 || m > 13 {
            self.g.media_type = 13;
        }
        self.g.track_enhance_off = self.eeprom_read_byte(0x30003c);
    }

    /// 0x104e6: cutter offset of all pens from EEPROM 0x36 (0..45), then reload the working set.
    pub fn load_cutter_offset(&mut self) {
        let mut off = self.eeprom_read_byte(0x300036) as i8;
        if !(0..=0x2d).contains(&off) {
            off = 0;
        }
        for i in 0..8 {
            self.g.pen_cutter_offset[i] = off as i16;
        }
        self.select_pen_params();
    }

    /// 0x1054c: load the current pen's parameters into the cutter-offset working set.
    pub fn select_pen_params(&mut self) -> i32 {
        let mut p = self.g.cur_pen.wrapping_sub(1);
        if p < 0 {
            p = 0;
        }
        let p = p as usize;
        self.g.cutoff_angle = 0;
        self.g.cutoff_angle_prev = 0;
        self.g.tool_off_y = 0;
        self.g.tool_off_x = 0;
        self.g.pen_params_dirty = 1;
        self.g.motor_hold_off = 0;
        self.pen_select_hook();
        // low byte of the big-endian FE word
        self.g.cutoff_mode = self.g.pen_FE[p] as u8;
        self.g.cutoff_radius = self.g.pen_cutter_offset[p] as i32 * 5;
        if self.g.cutoff_radius > 240 {
            self.g.cutoff_radius = 240; // 1.2 mm max
        }
        let q = self.g.pen_cutter_q[p] as u8;
        self.cutoff.cut_force_da = self.force_level_value(q);
        self.g.cutoff_min_angle = self.g.pen_blade_rot[p];
        self.cutoff.backoff_len = self.g.pen_FF_a[p].wrapping_mul(20);
        self.g.overcut_len = self.g.pen_FF_b[p].wrapping_mul(20);
        self.g.seg_merge_dist = 0;
        self.g.overcut_pending = 0;
        self.g.blade_init_active = 0;
        0
    }

    /// 0x10686: per pen-down move: compute the new direction and swivel the blade.
    /// The firmware returns no meaningful value; this returns 0.
    pub fn cutoff_on_move(&mut self, x: i32, y: i32, pen: i16) -> u32 {
        self.g.cutoff_angle_prev = self.g.cutoff_angle;
        if pen == 0 {
            return 0;
        }
        let v = [
            x.wrapping_sub(self.g.cutoff_tip_x),
            y.wrapping_sub(self.g.cutoff_tip_y),
        ];
        if v[0] == 0 && v[1] == 0 {
            return 0;
        }
        let a = self.vector_angle(&v);
        self.g.cutoff_angle = a as i32 * 100;
        self.cutoff_swivel(self.g.cutoff_angle);
        self.g.pen_params_dirty = 0;
        0
    }

    /// 0x10718: turn the blade from `cutoff_angle_prev` to `cutoff_angle`. The argument is not
    /// used by the firmware (it reads the globals).
    pub fn cutoff_swivel(&mut self, _angle: i32) {
        self.cutoff.swivel_in_place = 0;
        if self.g.cutoff_mode == 2 && self.g.tool_state & TOOL_DOWN != 0 {
            self.cutoff.swivel_in_place = 1;
        }
        // small turns are cut through while the tool is down
        if self.g.cutoff_min_angle != 0 && self.g.tool_state & TOOL_DOWN != 0 {
            let mut d = self.g.cutoff_angle.wrapping_sub(self.g.cutoff_angle_prev);
            if d < 0 {
                d = d.wrapping_neg();
            }
            if d > 180000 {
                d = 360000 - d;
            }
            if d < self.g.cutoff_min_angle {
                return;
            }
        }
        let mut saved_force = 0;
        if self.g.cutoff_mode != 0 {
            self.cutoff.vec_x = self.g.motor_target_x;
            self.cutoff.vec_y = self.g.motor_target_y;
            if self.cutoff.swivel_in_place == 0 && self.g.overcut_pending != 0 {
                self.cutoff_overcut();
            }
            saved_force = self.g.force_da_value;
            if self.cutoff.swivel_in_place == 0 {
                // lift, back off along the new direction, lower with the cutting force
                self.tool_set(0);
                let mut sc = [0f32; 2];
                self.angle_to_sincos(self.g.cutoff_angle, &mut sc);
                let b = self.cutoff.backoff_len as f32;
                let x = (self.cutoff.vec_x as f32 - b * sc[1]) as i32;
                let y = (self.cutoff.vec_y as f32 - b * sc[0]) as i32;
                self.motion_line(x, y, 0);
                self.g.force_da_value = self.cutoff.cut_force_da;
                self.tool_set(1);
                let b = self.cutoff.backoff_len as f32;
                self.g.cutoff_tip_x = (self.g.cutoff_tip_x as f32 - b * sc[1]) as i32;
                let b = self.cutoff.backoff_len as f32;
                self.g.cutoff_tip_y = (self.g.cutoff_tip_y as f32 - b * sc[0]) as i32;
            } else {
                self.g.force_da_value = self.cutoff.cut_force_da;
                self.tool_set(1);
                self.wait_motion_done();
            }
        }
        let pen = if self.g.pen_params_dirty == 0 { 1 } else { 0 };
        self.cutoff_set_lead(self.g.cutoff_angle_prev, pen);
        let mut d = self.g.cutoff_angle_prev.wrapping_sub(self.g.cutoff_angle);
        let mut step = SWIVEL_STEP;
        if d == 0 {
            self.cutoff_set_lead(self.g.cutoff_angle, 1);
            self.cutoff_relower(saved_force);
            return;
        }
        // shortest way round; step sign gives the turning direction
        if d < 0 {
            d = d.wrapping_neg();
            if d >= 180000 {
                d -= 360000;
                step = -step;
            }
        } else {
            if d < 180000 {
                step = -step;
            } else {
                d -= 360000;
            }
            d = d.wrapping_neg();
        }
        if d < 0 {
            d = d.wrapping_neg();
        }
        let mut n = (d / SWIVEL_STEP) as i16;
        let mut sc = [0f32; 2];
        self.angle_to_sincos(step, &mut sc);
        if n > 2 {
            // pivot the tip around the axis in 15 degree steps
            self.motion_drain();
            self.g.motor_hold_off = 1;
            n -= 1;
            let mut i: i16 = 0;
            while i < n {
                let vx = self.cutoff.vec_x as f32;
                let vy = self.cutoff.vec_y as f32;
                let nx = (vx * sc[1] - vy * sc[0]) as i32;
                let vx = self.cutoff.vec_x as f32;
                let vy = self.cutoff.vec_y as f32;
                let ny = (vy * sc[1] + vx * sc[0]) as i32;
                self.cutoff.vec_x = nx;
                self.cutoff.vec_y = ny;
                self.cutoff_move(nx, ny, 1);
                i += 1;
            }
            self.cutoff_set_lead(self.g.cutoff_angle, 1);
            self.motion_drain();
            self.g.motor_hold_off = 0;
        } else {
            self.cutoff_set_lead(self.g.cutoff_angle, 1);
        }
        self.cutoff_relower(saved_force);
    }

    /// Tail of `cutoff_swivel`: lower the knife again (full-force touchdown first with `FK`).
    fn cutoff_relower(&mut self, saved_force: i16) {
        if self.g.cutoff_mode != 0 {
            if self.g.fk_flag != 0 {
                self.g.force_da_value = 0xff;
                self.tool_set(1);
            }
            self.g.force_da_value = saved_force;
            self.tool_set(1);
        }
    }

    /// 0x10c1e: set the swivel vector to (r·cos, r·sin) of `angle` and move there.
    pub fn cutoff_set_lead(&mut self, angle: i32, pen: i16) {
        let mut sc = [0f32; 2];
        self.angle_to_sincos(angle, &mut sc);
        self.cutoff.vec_x = (self.g.cutoff_radius as f32 * sc[1]) as i32;
        self.cutoff.vec_y = (self.g.cutoff_radius as f32 * sc[0]) as i32;
        let (x, y) = (self.cutoff.vec_x, self.cutoff.vec_y);
        self.cutoff_move(x, y, pen);
    }

    /// 0x10ca4: move the axis to the blade tip plus (dx, dy).
    pub fn cutoff_move(&mut self, dx: i32, dy: i32, pen: i16) {
        let x = dx.wrapping_add(self.g.cutoff_tip_x);
        let y = dy.wrapping_add(self.g.cutoff_tip_y);
        self.motion_line(x, y, pen);
    }

    /// 0x10ce0: finish a move: set the lead for the current direction and move to the tip plus
    /// the lead. Arms the overcut for pen-down moves in FE mode. `x`, `y` are not used.
    pub fn cutoff_end(&mut self, _x: i32, _y: i32, pen: i16) {
        self.g.overcut_pending = 0;
        if self.g.cutoff_mode != 0 && pen != 0 {
            self.g.overcut_pending = 1;
        }
        let mut sc = [0f32; 2];
        self.angle_to_sincos(self.g.cutoff_angle, &mut sc);
        self.g.tool_off_x = (self.g.cutoff_radius as f32 * sc[1]) as i32;
        self.g.tool_off_y = (self.g.cutoff_radius as f32 * sc[0]) as i32;
        let (x, y) = (self.g.tool_off_x, self.g.tool_off_y);
        self.cutoff_move(x, y, pen);
    }

    /// 0x10d90: at the first pen-down after a parameter change, cut a short alignment stroke
    /// so the blade points in a known direction.
    pub fn cutoff_blade_init(&mut self, pen: i16) {
        if pen == 0 || self.g.pen_params_dirty == 0 {
            return;
        }
        self.wait_motion_done();
        let saved_da = self.g.force_da_value;
        let saved_level = self.g.force_level;
        self.g.force_da_value = self.cutoff.cut_force_da;
        // word at 0xffb454 + 2 * cur_pen, i.e. pen_cutter_q[cur_pen - 1]
        self.g.force_level = self.pen_table_word(0xffb454 + 2 * self.g.cur_pen as i32 as u32);
        let mut x;
        let mut y;
        if self.g.config_byte & 0x02 == 0 {
            x = self.g.cutoff_tip_x;
            y = self.g.cutoff_tip_y.wrapping_sub(400);
        } else if self.g.regmark_active == 0 {
            // at the media edge
            x = self.g.cutoff_tip_x;
            y = self.g.motor_y_bias.wrapping_neg();
        } else {
            // at the registration origin
            x = 0;
            y = 0;
            self.device_to_user_pos(&mut x, &mut y);
            if self.g.landscape == 0 {
                y = 0;
            } else {
                x = -400;
            }
            self.user_to_motor_point(&mut x, &mut y);
        }
        self.g.blade_init_active = 1;
        self.motion_line(x, y, 0);
        y = y.wrapping_sub(200);
        self.motion_line(x, y, 1);
        x = x.wrapping_add(self.g.cutoff_radius.wrapping_mul(6));
        self.motion_line(x, y, 1);
        self.g.blade_init_active = 0;
        self.wait_motion_done();
        self.g.force_da_value = saved_da;
        self.g.force_level = saved_level;
        self.g.pen_params_dirty = 0;
        self.g.cutoff_angle = 0;
        self.cutoff_set_lead(self.g.cutoff_angle, 0);
    }

    /// 0x10f4e: whether the move to (x, y) needs to be made (pen-up after an overcut flushes it).
    pub fn cutoff_need_move(&mut self, x: i32, y: i32, pen: i16) -> i32 {
        if self.g.cutoff_mode == 0 {
            return 1;
        }
        if pen == 0 && self.g.overcut_pending != 0 {
            self.cutoff_overcut_restore();
            self.g.overcut_pending = 0;
            return 1;
        }
        if x == self.g.cutoff_tip_x && y == self.g.cutoff_tip_y {
            0
        } else {
            1
        }
    }

    /// 0x10fba
    pub fn cutoff_overcut_restore(&mut self) {
        self.g.cutoff_angle_prev = self.g.cutoff_angle;
        self.cutoff_overcut();
    }

    /// 0x10fd8: extend the cut past the end point by `overcut_len` in the last direction.
    pub fn cutoff_overcut(&mut self) {
        let mut sc = [0f32; 2];
        self.angle_to_sincos(self.g.cutoff_angle_prev, &mut sc);
        let len = self.g.overcut_len as f32;
        let x = (self.g.motor_target_x as f32 + len * sc[1]) as i32;
        let len = self.g.overcut_len as f32;
        let y = (self.g.motor_target_y as f32 + len * sc[0]) as i32;
        self.motion_line(x, y, 1);
    }

    /// A 16-bit word of the per-pen tables 0xffb416..0xffb465 by RAM address.
    fn pen_table_word(&self, addr: u32) -> i16 {
        let i = ((addr.wrapping_sub(0xffb416)) / 2) as usize;
        let k = i % 8;
        match i / 8 {
            0 => self.g.pen_speed[k],
            1 => self.g.pen_tab_b426[k],
            2 => self.g.pen_force[k],
            3 => self.g.pen_cutter_offset[k],
            4 => self.g.pen_cutter_q[k],
            // TODO: outside the i16 tables (cur_pen > 8 cannot happen)
            _ => 0,
        }
    }
}
