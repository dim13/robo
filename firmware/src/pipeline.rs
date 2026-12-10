//! Device transform pipeline, machine clipping, segment queueing, distance correction, origins (subsys_G.c).
//!
//! Units: "internal" = 0.005 mm (1 mm = 200). The motion planner and the motor position counters
//! use internal / 10 (0.05 mm per count).
//!
//! Logical -> device chain (`plot_device`): origin offsets, registration-area clip (when reg-marks
//! are active), registration transform + calibration offset, orientation, machine-limit clip,
//! feed tracking, distance correction, short-move merging (`queue_segment`), cutter-offset
//! compensation (`motion_emit`, see `cutoff.rs`) and finally the motion planner.
//! The `xform_*` stages and `device_to_logical` run the other direction (device -> user).

use crate::fmath::dround;
use crate::{rom, Cc100, Hal, Pt};

/// Motor current latch: two bits per axis (bits 3..2 = X, 1..0 = Y), 16-bit write.
const PORT_MOTOR_CURRENT: u32 = 0x600010;
/// TPU timer start register (bit 1 = X channel, bit 2 = Y channel).
const TPU_TSTR: u32 = 0xfffeb0;
/// X axis timer channel: control, counter, compare (period).
const TPU_X_TCR: u32 = 0xffff24;
const TPU_X_TCNT: u32 = 0xffff26;
const TPU_X_TGR: u32 = 0xffff28;
/// Y axis timer channel: control, counter, compare (period).
const TPU_Y_TCR: u32 = 0xffff34;
const TPU_Y_TCNT: u32 = 0xffff36;
const TPU_Y_TGR: u32 = 0xffff38;
/// Input port with the Y home sensor on bit 3 (1 = carriage at the home switch).
const PORT_HOME_SENSOR: u32 = 0xffffb6;
const HOME_SENSOR_BIT: u8 = 1 << 3;

/// `tool_state` bit: tool is down.
const TOOL_DOWN: i16 = 0x20;

/// Outcode bits of the Cohen-Sutherland clippers.
const OUT_XMAX: i16 = 1;
const OUT_XMIN: i16 = 2;
const OUT_YMAX: i16 = 4;
const OUT_YMIN: i16 = 8;

/// Distance-correction reference lengths in internal units (ROM 0x28c78 / 0x28c80).
const DC_REF_X: f64 = 40000.0;
const DC_REF_Y: f64 = 30000.0;

/// RAM private to this subsystem (globals not in `Globals`).
///
/// Fields marked *shared* are also used by code owned by other modules; they are kept here
/// until the integrator moves them into `Globals`.
pub struct State {
    /// 0xffb25a: distance-correction skew factor (cosine of the axis angle error).
    pub distcorr_skew: f64,
    /// 0xffb270 / 0xffb274: second copy of the same position (write-only here).
    pub move_last2_x: i32,
    pub move_last2_y: i32,
    /// 0xffb27a / 0xffb27e: position after origin offsets, before the device transform.
    pub pre_offset_x: i32,
    pub pre_offset_y: i32,
    /// 0xffb514 / 0xffb518: page extent (page_length/width, swapped in landscape).
    /// *Shared* with `cmd_FJ` (device).
    pub page_ext_x: i32,
    pub page_ext_y: i32,
    /// 0xffb51c / 0xffb520: plotting area extent. *Shared* with `cmd_FJ` (device).
    pub area_ext_x: i32,
    pub area_ext_y: i32,
    /// 0xffb544 / 0xffb548: device position after the orientation offset, before the landscape
    /// swap. *Shared* with `cmd_FJ` (device).
    pub orient_pos_x: i32,
    pub orient_pos_y: i32,
    /// 0xffb57c / 0xffb580: window origin.
    pub win_origin_x: i32,
    pub win_origin_y: i32,
    /// 0xffb5cc / 0xffb5d0: cleared by `origin_reset`.
    pub origin_reset_a: i32,
    pub origin_reset_b: i32,
    /// 0xffb5d4 / 0xffb5d8: area extent saved by `origin_reset`.
    pub saved_area_x: i32,
    pub saved_area_y: i32,
    /// 0xffbc52: 1 when the last queued segment had a negative pen value.
    pub neg_pen: u8,
    /// 0xffbc5c / 0xffbc60: reference point for short-move merging.
    pub merge_ref_x: i32,
    pub merge_ref_y: i32,
    /// 0xffc2e4 / 0xffc2e8: second origin term (only ever its `.data` value).
    pub origin2_x: i32,
    pub origin2_y: i32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            distcorr_skew: 0.0,
            move_last2_x: 0,
            move_last2_y: 0,
            pre_offset_x: 0,
            pre_offset_y: 0,
            page_ext_x: 0,
            page_ext_y: 0,
            area_ext_x: 0,
            area_ext_y: 0,
            orient_pos_x: 0,
            orient_pos_y: 0,
            win_origin_x: 0,
            win_origin_y: 0,
            origin_reset_a: 0,
            origin_reset_b: 0,
            saved_area_x: 0,
            saved_area_y: 0,
            neg_pen: 0,
            merge_ref_x: 0,
            merge_ref_y: 0,
            origin2_x: rom::init_u32(0xffc2e4) as i32,
            origin2_y: rom::init_u32(0xffc2e8) as i32,
        }
    }
}

/// A transform stage of the double-precision chain (`xform_*`).
type XformFn<H> = fn(&mut Cc100<H>, &mut f64, &mut f64);

/// `|a - b|` as the firmware computes it (`ref - v`, negated when negative).
fn abs_diff(r: i32, v: i32) -> i32 {
    let d = r.wrapping_sub(v);
    if d < 0 {
        v.wrapping_sub(r)
    } else {
        d
    }
}

impl<H: Hal> Cc100<H> {
    /// 0x07984
    pub fn set_area_extent(&mut self, x: i32, y: i32) {
        // The firmware branches on `landscape` here, but both branches are identical.
        self.pipeline.area_ext_x = self.pipeline.page_ext_x.wrapping_sub(x);
        self.pipeline.area_ext_y = self.pipeline.page_ext_y.wrapping_sub(y);
        if self.pipeline.area_ext_x == 0 {
            self.pipeline.area_ext_x = 1;
        }
        if self.pipeline.area_ext_y == 0 {
            self.pipeline.area_ext_y = 1;
        }
        self.origin_reset(1);
        self.g.orient_off_x = x;
        self.g.orient_off_y = y;
        self.sync_device_pos();
    }

    /// 0x0d4c8: pen-up move in millimetres (200 internal units per mm).
    pub fn move_mm(&mut self, x_mm: i32, y_mm: i32) {
        let y = y_mm.wrapping_mul(200);
        let x = x_mm.wrapping_mul(200);
        self.motion_line(x, y, 0);
    }

    /// 0x0f096 (argument-less form). The firmware routine takes the axis tweaks and the
    /// diagonal correction as arguments (see [`Self::distcorr_compute_args`]); this form fetches
    /// them from the EEPROM exactly as its only caller `load_axis_correction` (0x12040) does.
    pub fn distcorr_compute(&mut self) {
        let tx = (self.eeprom_read_byte(0x300013) as i8 as i32).clamp(-60, 60);
        let ty = (self.eeprom_read_byte(0x300014) as i8 as i32).clamp(-60, 60);
        let diag = self.eeprom_read_word(0x300016) as i32;
        self.distcorr_compute_args(tx, ty, diag);
    }

    /// 0x0f096: build the distance-correction factors from the X/Y tweaks (EEPROM 0x13/0x14,
    /// ±60) and the diagonal correction (EEPROM 0x16).
    ///
    /// The tweaks shorten the reference lengths 40000 (X) and 30000 (Y) by 20 units per step.
    /// A non-zero diagonal value is the measured diagonal; the law of cosines then gives the
    /// skew (cosine of the angle between the axes) and the Y length is scaled by its sine.
    pub fn distcorr_compute_args(&mut self, tweak_x: i32, tweak_y: i32, diag: i32) {
        let a = DC_REF_X - tweak_x.wrapping_mul(20) as f64;
        let mut b = DC_REF_Y - tweak_y.wrapping_mul(20) as f64;
        if diag == 0 {
            self.pipeline.distcorr_skew = 0.0;
        } else {
            let d = crate::fmath::sqrt(a * a + b * b);
            let e = diag as f64 - d;
            let s = a * a + b * b;
            let k = (e * e - s) / (a * b * 2.0);
            self.pipeline.distcorr_skew = k;
            let c = crate::fmath::sqrt((1.0 - k) * (1.0 + k));
            b *= c;
        }
        self.g.distcorr_x = DC_REF_X / a;
        self.g.distcorr_y = DC_REF_Y / b;
    }

    /// 0x0f330: rescale the page size from the travel limits (unreferenced in 2.30).
    pub fn distcorr_apply_page(&mut self) {
        self.g.page_length = dround(self.g.travel_max_x as f64 / self.g.distcorr_x);
        self.g.page_width = dround(self.g.travel_max_y as f64 / self.g.distcorr_y);
        self.g.page_length = dround(self.g.page_length as f64 / self.g.distcorr_inv_x);
        self.g.page_width = dround(self.g.page_width as f64 / self.g.distcorr_inv_y);
        let skew = dround(self.g.page_width as f64 * self.pipeline.distcorr_skew);
        self.g.page_length = self.g.page_length.wrapping_add(skew);
    }

    /// 0x0f4b2: apply skew, axis correction and distance correction to a point
    /// (used on the way to the motors).
    pub fn distcorr_to_user(&mut self, pt: &mut [i32; 2]) {
        let skew = dround(pt[1] as f64 * self.pipeline.distcorr_skew);
        pt[0] = pt[0].wrapping_sub(skew);
        pt[0] = dround(pt[0] as f64 * self.g.distcorr_inv_x);
        pt[1] = dround(pt[1] as f64 * self.g.distcorr_inv_y);
        pt[0] = dround(pt[0] as f64 * self.g.distcorr_x);
        pt[1] = dround(pt[1] as f64 * self.g.distcorr_y);
    }

    /// 0x0f61e: inverse of [`Self::distcorr_to_user`].
    pub fn distcorr_to_device(&mut self, pt: &mut [i32; 2]) {
        pt[0] = dround(pt[0] as f64 / self.g.distcorr_x);
        pt[1] = dround(pt[1] as f64 / self.g.distcorr_y);
        pt[0] = dround(pt[0] as f64 / self.g.distcorr_inv_x);
        pt[1] = dround(pt[1] as f64 / self.g.distcorr_inv_y);
        let skew = dround(pt[1] as f64 * self.pipeline.distcorr_skew);
        pt[0] = pt[0].wrapping_add(skew);
    }

    /// 0x14ef0: home the carriage (Y axis against the home switch) and reset the page.
    pub fn home_carriage(&mut self) {
        self.g.feed_total = 0;
        self.motion_flush();
        self.pen_return_to_saved();
        self.motion_drain();
        self.wait_motion_done();
        self.g.page_set = 0;
        self.g.ur_set = 0;
        self.g.regmark_scan_mode = 0;
        self.g.pending_up = 0;
        self.set_carriage_origin(0, 0);
        // config bit 4 set: no homing
        if self.g.config_byte & 0x10 == 0 {
            // run -Y until the home sensor triggers
            while self.hal.read8(PORT_HOME_SENSOR) & HOME_SENSOR_BIT == 0 {
                self.motor_run_continuous(1, 0, -10);
            }
            self.motor_run_continuous(1, 0, 0);
            // creep +Y until it releases
            while self.hal.read8(PORT_HOME_SENSOR) & HOME_SENSOR_BIT != 0 {
                self.motor_run_continuous(1, 0, 1);
            }
            self.motor_run_continuous(1, 0, 0);
            // the switch sits 13.6 mm before the origin
            self.set_carriage_origin(0, -2720);
        }
        self.g.page_length = 200000;
        self.g.page_width = 40000;
        self.page_limits_update();
        self.pen_reset();
        self.page_limits_apply(0);
        // pen-down / pen-up speed 100 (the call also passes acceleration 3000 in er1)
        self.motion_build_profile(0x0064_0064);
        self.device_plot_nocal(0, 0, 0);
        self.pen_return_to_saved();
        self.motion_drain();
        self.wait_motion_done();
        self.apply_pen_params();
        self.sync_device_pos();
    }

    /// 0x14ff4: round the page to 1 mm and derive the travel limits.
    pub fn page_limits_update(&mut self) {
        let l = self.g.page_length / 20 * 20;
        let w = self.g.page_width / 20 * 20;
        self.pipeline.area_ext_x = l;
        self.pipeline.area_ext_y = w;
        self.g.page_length = l;
        self.g.page_width = w;
        let mut p = [self.g.page_length, 0];
        let mut q = [self.g.page_length, self.g.page_width];
        self.distcorr_to_user(&mut p);
        self.g.travel_max_x = p[0];
        self.distcorr_to_user(&mut q);
        self.g.travel_max_y = q[1];
        self.regmark_clear_transform();
    }

    /// 0x150dc: copy the page size to the page and area extents (swapped in landscape).
    pub fn page_limits_apply(&mut self, arg: i16) {
        self.pipeline.page_ext_x = self.g.page_length;
        self.pipeline.page_ext_y = self.g.page_width;
        self.pipeline.area_ext_x = self.g.page_length;
        self.pipeline.area_ext_y = self.g.page_width;
        if self.g.landscape != 0 {
            // swap by subtraction, as the firmware does
            let p = &mut self.pipeline;
            p.page_ext_y = p.page_ext_x.wrapping_sub(p.page_ext_y);
            p.page_ext_x = p.page_ext_x.wrapping_sub(p.page_ext_y);
            p.page_ext_y = p.page_ext_y.wrapping_add(p.page_ext_x);
            p.area_ext_y = p.area_ext_x.wrapping_sub(p.area_ext_y);
            p.area_ext_x = p.area_ext_x.wrapping_sub(p.area_ext_y);
            p.area_ext_y = p.area_ext_y.wrapping_add(p.area_ext_x);
        }
        self.origin_reset(arg);
    }

    /// 0x151be: reset plot state and origin; `arg` is passed to `plot_soft_reset` (keep_term).
    pub fn origin_reset(&mut self, arg: i16) {
        self.pipeline.saved_area_x = self.pipeline.area_ext_x;
        self.pipeline.saved_area_y = self.pipeline.area_ext_y;
        self.pipeline.origin_reset_b = 0;
        self.pipeline.origin_reset_a = 0;
        self.clear_device_offsets();
        self.plot_state_reset();
        self.plot_soft_reset(arg);
        self.sync_device_pos();
    }

    /// 0x18236: clear the per-tool offset.
    pub fn clear_tool_offset(&mut self) -> i32 {
        self.g.home_off_x = 0;
        self.g.home_off_y = 0;
        0
    }

    /// 0x1863e: undo the orientation flags (mirror, then swap).
    pub fn xform_orientation(&mut self, x: &mut f64, y: &mut f64) {
        let f = self.g.orient_flags;
        if f & 0x20 != 0 {
            *y = self.g.hw_max_y as f64 - *y;
        }
        if f & 0x40 != 0 {
            *x = self.g.hw_max_x as f64 - *x;
        }
        if f != 0 && f != 0x60 {
            core::mem::swap(x, y);
        }
    }

    /// 0x186e6: rotation about (rot_cx, rot_cy) with the single-precision sin/cos of `/`.
    pub fn xform_rotate(&mut self, x: &mut f64, y: &mut f64) {
        if self.g.rot_enabled == 0 {
            return;
        }
        let dx = *x - self.g.rot_cx as f64;
        let dy = *y - self.g.rot_cy as f64;
        let c = self.g.rot_cos as f64;
        let s = self.g.rot_sin as f64;
        *x = (dx * c + dy * s) + self.g.rot_cx as f64;
        *y = (dy * c - dx * s) + self.g.rot_cy as f64;
    }

    /// 0x18864: undo the `&` factor: x = x / p * r, y = y / q * r.
    pub fn xform_factor(&mut self, x: &mut f64, y: &mut f64) {
        *x = *x / self.g.factor_p as f64 * self.g.factor_r as f64;
        *y = *y / self.g.factor_q as f64 * self.g.factor_r as f64;
    }

    /// 0x18930: record the pre-offset position, then remove the origin terms.
    pub fn xform_device_offset(&mut self, x: &mut f64, y: &mut f64) {
        // 0x18918: empty hook
        self.pipeline.pre_offset_x = *x as i32;
        self.pipeline.pre_offset_y = *y as i32;
        *x -= self.pipeline.origin2_x as f64;
        // The firmware subtracts the X term (0xffc2e4) from Y as well.
        *y -= self.pipeline.origin2_x as f64;
        *x -= self.g.origin_x as f64;
        *y -= self.g.origin_y as f64;
    }

    /// 0x189ea
    pub fn xform_device_offset_wrap(&mut self, x: &mut f64, y: &mut f64) {
        self.xform_device_offset(x, y);
    }

    /// 0x18a12: device offsets, then add the window origin.
    pub fn xform_window_origin(&mut self, x: &mut f64, y: &mut f64) {
        self.xform_device_offset_wrap(x, y);
        *x += self.pipeline.win_origin_x as f64;
        *y += self.pipeline.win_origin_y as f64;
    }

    /// 0x18a78: window origin, then remove the GP-GL `^` offset.
    pub fn xform_user_offset(&mut self, x: &mut f64, y: &mut f64) {
        self.xform_window_origin(x, y);
        *x -= self.g.offset_x as f64;
        *y -= self.g.offset_y as f64;
    }

    /// 0x18f86 (`xform_call_long`): run one stage on long coordinates. Unreferenced in 2.30.
    #[allow(dead_code)]
    fn xform_call_long(&mut self, f: XformFn<H>, x: &mut i32, y: &mut i32) {
        let mut dx = *x as f64;
        let mut dy = *y as f64;
        f(self, &mut dx, &mut dy);
        *x = dx as i32;
        *y = dy as i32;
    }

    /// 0x18ae0: turn the motor target back into the logical position (`rm_last_x/y`).
    /// The firmware leaves no meaningful value in er0; this returns `rm_last_y`.
    pub fn device_to_logical(&mut self) -> i32 {
        if self.g.regmark_scan_mode != 0 {
            self.g.cutoff_tip_x = self.g.motor_target_x.wrapping_sub(self.g.scan_off_x);
            self.g.cutoff_tip_y = self.g.motor_target_y.wrapping_sub(self.g.scan_off_y);
        } else if self.g.cutoff_radius != 0 {
            self.g.cutoff_tip_x = self.g.motor_target_x.wrapping_sub(self.g.tool_off_x);
            self.g.cutoff_tip_y = self.g.motor_target_y.wrapping_sub(self.g.tool_off_y);
        } else {
            self.g.cutoff_tip_x = self.g.motor_target_x;
            self.g.cutoff_tip_y = self.g.motor_target_y;
        }
        self.g.move_last_x = self.g.cutoff_tip_x;
        self.pipeline.move_last2_x = self.g.cutoff_tip_x;
        self.g.move_last_y = self.g.cutoff_tip_y;
        self.pipeline.move_last2_y = self.g.cutoff_tip_y;
        self.g.mach_last_x = self.g.move_last_x;
        self.g.mach_last_y = self.g.move_last_y;
        let mut m = [self.g.mach_last_x, self.g.mach_last_y];
        self.distcorr_to_device(&mut m);
        self.g.mach_last_x = m[0];
        self.g.mach_last_y = m[1];
        self.g.rm_last_x = m[0];
        self.g.rm_last_y = m[1];
        if self.g.landscape != 0 {
            let t = self.g.rm_last_y;
            self.g.rm_last_y = self.g.rm_last_x;
            self.g.rm_last_x = self.g.page_width.wrapping_sub(t);
        }
        self.pipeline.orient_pos_x = self.g.rm_last_x;
        self.pipeline.orient_pos_y = self.g.rm_last_y;
        self.g.rm_last_x = self.g.rm_last_x.wrapping_sub(self.g.orient_off_x);
        self.g.rm_last_y = self.g.rm_last_y.wrapping_sub(self.g.orient_off_y);
        self.g.dev_pos_x = self.g.rm_last_x;
        self.g.dev_pos_y = self.g.rm_last_y;
        self.g.rm_last_x = self.g.rm_last_x.wrapping_sub(self.g.regmark_off_x);
        self.g.rm_last_y = self.g.rm_last_y.wrapping_sub(self.g.regmark_off_y);
        if self.g.regmark_active != 0 {
            let (rx, ry) = self.regmark_inverse(self.g.rm_last_x, self.g.rm_last_y);
            self.g.rm_last_x = rx;
            self.g.rm_last_y = ry;
        }
        self.g.rm_last_y
    }

    /// Inverse registration transform (rotation part `rm_xx`/`rm_yx`, then the optional scale),
    /// inlined twice in the firmware (0x18ce4, 0x195ec).
    fn regmark_inverse(&mut self, x: i32, y: i32) -> (i32, i32) {
        let xf = x as f64;
        let yf = y as f64;
        let mut rx = (xf * self.g.rm_xx + yf * self.g.rm_yx) as i32;
        let mut ry = ((x.wrapping_neg()) as f64 * self.g.rm_yx + yf * self.g.rm_xx) as i32;
        if self.g.rm_scale_on != 0 {
            rx = (rx as f64 / self.g.rm_sx) as i32;
            ry = (ry as f64 / self.g.rm_sy) as i32;
        }
        (rx, ry)
    }

    /// 0x18e44: recompute the user position `cur_x/y` from the logical position `dev_x/y`.
    pub fn sync_user_pos(&mut self) {
        let mut x = self.g.dev_x as f64;
        let mut y = self.g.dev_y as f64;
        self.xform_orientation(&mut x, &mut y);
        self.xform_rotate(&mut x, &mut y);
        self.xform_factor(&mut x, &mut y);
        self.g.cur_x = x as i32;
        self.g.cur_y = y as i32;
        self.g.clip_prev_x = self.g.cur_x;
        self.g.clip_prev_y = self.g.cur_y;
        let d = [self.g.dev_x, self.g.dev_y];
        self.g.cur_outcode = self.window_outcode(&d);
        let m = [self.g.mach_last_x, self.g.mach_last_y];
        self.g.mach_last_outcode = self.machine_outcode(&m);
    }

    /// 0x18f0e: re-read the carriage position and update the logical and user positions.
    pub fn sync_device_pos(&mut self) {
        self.pen_return_to_saved();
        self.device_to_logical();
        let mut x = self.g.rm_last_x as f64;
        let mut y = self.g.rm_last_y as f64;
        self.xform_user_offset(&mut x, &mut y);
        self.g.dev_x = x as i32;
        self.g.dev_y = y as i32;
        self.sync_user_pos();
    }

    /// 0x1900c: machine limits = page, window = area extent.
    pub fn window_reset(&mut self) {
        self.g.mach_xmin = 0;
        self.g.mach_ymin = 0;
        self.g.mach_xmax = self.g.page_length;
        self.g.mach_ymax = self.g.page_width;
        let ax = self.pipeline.area_ext_x;
        let ay = self.pipeline.area_ext_y;
        self.pipeline.win_origin_x = 0;
        self.g.win_ll_x = 0;
        self.pipeline.win_origin_y = 0;
        self.g.win_ll_y = 0;
        self.g.hw_max_x = ax;
        self.g.win_ur_x = ax;
        self.g.hw_max_y = ay;
        self.g.win_ur_y = ay;
        self.update_window();
    }

    /// 0x190bc: reset line type, factor, offsets, rotation and window.
    pub fn plot_state_reset(&mut self) {
        self.g.linetype_hold = 0;
        self.load_line_patterns(0);
        self.g.line_type = 0;
        self.g.cur_outcode = 0;
        self.g.mach_last_outcode = 0;
        self.g.orient_flags = 0;
        self.g.factor_unity = 0;
        self.g.factor_r = 1;
        self.g.factor_q = 1;
        self.g.factor_p = 1;
        self.g.regmark_off_y = 0;
        self.g.regmark_off_x = 0;
        self.g.orient_off_y = 0;
        self.g.orient_off_x = 0;
        self.g.offset_y = 0;
        self.g.offset_x = 0;
        self.g.rot_cos = 1.0;
        self.g.rot_sin = 0.0;
        self.g.rot_cy = 0;
        self.g.rot_cx = 0;
        self.window_reset();
        self.g.cur_y = 0;
        self.g.cur_x = 0;
        self.sync_device_pos();
    }

    /// 0x19518: logical position of the blade tip (`cutoff_tip_x/y`). The inputs are ignored.
    pub fn device_to_user_pos(&mut self, x: &mut i32, y: &mut i32) {
        let mut p = [self.g.cutoff_tip_x, self.g.cutoff_tip_y];
        self.distcorr_to_device(&mut p);
        if self.g.landscape != 0 {
            let t = p[1];
            p[1] = p[0];
            p[0] = self.g.page_width.wrapping_sub(t);
        }
        p[0] = p[0].wrapping_sub(self.g.orient_off_x);
        p[1] = p[1].wrapping_sub(self.g.orient_off_y);
        p[0] = p[0].wrapping_sub(self.g.regmark_off_x);
        p[1] = p[1].wrapping_sub(self.g.regmark_off_y);
        if self.g.regmark_active != 0 {
            let (rx, ry) = self.regmark_inverse(p[0], p[1]);
            p[0] = rx;
            p[1] = ry;
        }
        *x = p[0];
        *y = p[1];
    }

    /// 0x1c146: clip the segment rm_last -> (x,y) to the registration area, then `device_plot`.
    fn regmark_clip_plot(&mut self, x: i32, y: i32, pen: i16) {
        let mut a = [self.g.rm_last_x, self.g.rm_last_y];
        let mut b = [x, y];
        self.g.rm_last_x = x;
        self.g.rm_last_y = y;
        let mut ca = self.g.rm_last_outcode;
        let mut cb = self.regmark_area_outcode(&b);
        self.g.rm_last_outcode = cb;
        if ca & cb != 0 {
            return;
        }
        if ca != 0 {
            ca = self.regmark_clip_segment(&mut a, &b, 0, ca);
        }
        if ca != 0 {
            return;
        }
        if cb != 0 {
            cb = self.regmark_clip_segment(&mut b, &a, pen, cb);
        }
        if cb == 0 {
            // b may have been clipped (and already plotted) above; the firmware plots it again
            self.device_plot_noclip(b[0], b[1], pen);
        }
    }

    /// 0x1c2d6: move p onto the registration-area edge towards q; plot it if it lands inside.
    fn regmark_clip_segment(
        &mut self,
        p: &mut [i32; 2],
        q: &[i32; 2],
        pen: i16,
        mut c: i16,
    ) -> i16 {
        if c & OUT_XMAX != 0 {
            let lim = self.g.rm_area_xmax;
            c = self.regmark_clip_x(p, q, lim);
        } else if c & OUT_XMIN != 0 {
            let lim = self.g.rm_area_xmin;
            c = self.regmark_clip_x(p, q, lim);
        }
        if c & OUT_YMAX != 0 {
            let lim = self.g.rm_area_ymax;
            c = self.regmark_clip_y(p, q, lim);
        } else if c & OUT_YMIN != 0 {
            let lim = self.g.rm_area_ymin;
            c = self.regmark_clip_y(p, q, lim);
        }
        if c == 0 {
            self.device_plot_noclip(p[0], p[1], pen);
        }
        c
    }

    /// 0x1c39a
    fn regmark_clip_x(&mut self, p: &mut [i32; 2], q: &[i32; 2], lim: i32) -> i16 {
        if q[0] != p[0] {
            let d = self.muldiv(
                q[1].wrapping_sub(p[1]),
                lim.wrapping_sub(p[0]),
                q[0].wrapping_sub(p[0]),
            );
            p[1] = p[1].wrapping_add(d);
        }
        p[0] = lim;
        self.regmark_area_outcode(p)
    }

    /// 0x1c414
    fn regmark_clip_y(&mut self, p: &mut [i32; 2], q: &[i32; 2], lim: i32) -> i16 {
        if q[1] != p[1] {
            let d = self.muldiv(
                q[0].wrapping_sub(p[0]),
                lim.wrapping_sub(p[1]),
                q[1].wrapping_sub(p[1]),
            );
            p[0] = p[0].wrapping_add(d);
        }
        p[1] = lim;
        self.regmark_area_outcode(p)
    }

    /// 0x1c492
    pub fn device_plot_noclip(&mut self, x: i32, y: i32, pen: i16) {
        self.device_plot(x, y, pen);
    }

    /// 0x1c4ba
    pub fn device_plot_origin(&mut self) {
        self.plot_device(0, 0, 0);
    }

    /// 0x1c4d4: like `plot_device` without the `^` offset and without area clipping.
    pub fn device_plot_raw(&mut self, x: i32, y: i32, pen: i16) {
        let p = self.apply_origin_offsets(x, y, true);
        let p = self.apply_regmark_and_cal(p);
        let mut o = [0; 2];
        self.apply_orientation(p.x, p.y, &mut o);
        self.machine_clip_plot(o[0], o[1], pen);
    }

    /// 0x1c572: logical point -> device.
    pub fn plot_device(&mut self, x: i32, y: i32, pen: i16) {
        let p = self.apply_origin_offsets(x, y, false);
        if self.g.regmark_active != 0 {
            self.regmark_clip_plot(p.x, p.y, pen);
        } else {
            self.g.rm_last_x = p.x;
            self.g.rm_last_y = p.y;
            self.device_plot(p.x, p.y, pen);
        }
    }

    /// 0x1c608
    pub fn device_plot(&mut self, x: i32, y: i32, pen: i16) {
        let p = self.apply_regmark_and_cal(Pt { x, y });
        let mut o = [0; 2];
        self.apply_orientation(p.x, p.y, &mut o);
        self.machine_clip_plot(o[0], o[1], pen);
    }

    /// 0x1c678: device point without registration/calibration.
    pub fn device_plot_nocal(&mut self, x: i32, y: i32, pen: i16) {
        let mut o = [0; 2];
        self.apply_orientation(x, y, &mut o);
        self.machine_clip_plot(o[0], o[1], pen);
    }

    /// 0x1c824: add the `^` offset (unless `no_user_offset`), the origin and the second origin.
    fn apply_origin_offsets(&mut self, mut x: i32, mut y: i32, no_user_offset: bool) -> Pt {
        if !no_user_offset {
            x = x.wrapping_add(self.g.offset_x);
            y = y.wrapping_add(self.g.offset_y);
        }
        x = x.wrapping_add(self.g.origin_x);
        y = y.wrapping_add(self.g.origin_y);
        x = x.wrapping_add(self.pipeline.origin2_x);
        y = y.wrapping_add(self.pipeline.origin2_y);
        self.pipeline.pre_offset_x = x;
        self.pipeline.pre_offset_y = y;
        Pt { x, y }
    }

    /// 0x1c918: registration transform (if active), then the calibration offset.
    fn apply_regmark_and_cal(&mut self, mut p: Pt) -> Pt {
        if self.g.regmark_active != 0 {
            let (x, y) = (p.x, p.y);
            self.regmark_transform(&mut p, x, y);
        }
        p.x = p.x.wrapping_add(self.g.regmark_off_x);
        p.y = p.y.wrapping_add(self.g.regmark_off_y);
        p
    }

    /// 0x1c9c0: add the orientation offset; in landscape (x, y) -> (y, page_width - x).
    pub fn apply_orientation(&mut self, x: i32, y: i32, out: &mut [i32; 2]) {
        self.g.dev_pos_x = x;
        self.g.dev_pos_y = y;
        let mut a = x.wrapping_add(self.g.orient_off_x);
        let mut b = y.wrapping_add(self.g.orient_off_y);
        self.pipeline.orient_pos_x = a;
        self.pipeline.orient_pos_y = b;
        if self.g.landscape != 0 {
            // x = W - x; y = x - y; x = x - y; y = y + x  ==>  (y, W - x)
            a = self.g.page_width.wrapping_sub(a);
            b = a.wrapping_sub(b);
            a = a.wrapping_sub(b);
            b = b.wrapping_add(a);
        }
        out[0] = a;
        out[1] = b;
    }

    /// 0x1caca: draw mach_last -> (x,y) clipped to the machine limits.
    fn machine_clip_plot(&mut self, x: i32, y: i32, pen: i16) {
        let mut a = [self.g.mach_last_x, self.g.mach_last_y];
        let mut b = [x, y];
        self.g.mach_last_x = x;
        self.g.mach_last_y = y;
        let mut ca = self.g.mach_last_outcode;
        let mut cb = self.machine_outcode(&b);
        self.g.mach_last_outcode = cb;
        if ca & cb != 0 {
            return; // fully outside on one side
        }
        if ca != 0 {
            // re-enter: pen-up move to the entry point
            ca = self.machine_clip_segment(&mut a, &b, 0, ca);
        }
        if ca != 0 {
            return;
        }
        if cb != 0 {
            cb = self.machine_clip_segment(&mut b, &a, pen, cb);
        }
        if cb == 0 {
            // When b was clipped it has already been queued by machine_clip_segment; the
            // firmware queues the (clipped) point a second time.
            self.track_feed_min_and_queue(b[0], b[1], pen);
        }
    }

    /// 0x1cc6c: clip endpoint p towards q; queue it if it lands inside.
    fn machine_clip_segment(
        &mut self,
        p: &mut [i32; 2],
        q: &[i32; 2],
        pen: i16,
        mut c: i16,
    ) -> i16 {
        if c & OUT_XMAX != 0 {
            let lim = self.g.mach_xmax;
            self.machine_clip_x(p, q, lim);
            c = self.machine_outcode(p);
        } else if c & OUT_XMIN != 0 {
            let lim = self.g.mach_xmin;
            self.machine_clip_x(p, q, lim);
            c = self.machine_outcode(p);
        }
        if c & OUT_YMAX != 0 {
            let lim = self.g.mach_ymax;
            self.machine_clip_y(p, q, lim);
            c = self.machine_outcode(p);
        } else if c & OUT_YMIN != 0 {
            let lim = self.g.mach_ymin;
            self.machine_clip_y(p, q, lim);
            c = self.machine_outcode(p);
        }
        if c == 0 {
            self.track_feed_min_and_queue(p[0], p[1], pen);
        }
        c
    }

    /// 0x1cbc6
    pub fn machine_outcode(&mut self, p: &[i32; 2]) -> i16 {
        let mut c = if p[0] > self.g.mach_xmax {
            OUT_XMAX
        } else if p[0] < self.g.mach_xmin {
            OUT_XMIN
        } else {
            0
        };
        if p[1] > self.g.mach_ymax {
            c |= OUT_YMAX;
        } else if p[1] < self.g.mach_ymin {
            c |= OUT_YMIN;
        }
        if self.g.page_set == 0 {
            c &= !OUT_XMAX; // media may feed past the soft x limit
        }
        c
    }

    /// 0x1cd30: move p onto x = lim towards q (the firmware returns the new outcode).
    pub fn machine_clip_x(&mut self, p: &mut [i32; 2], q: &[i32; 2], lim: i32) {
        if q[0] != p[0] {
            let d = self.muldiv(
                q[1].wrapping_sub(p[1]),
                lim.wrapping_sub(p[0]),
                q[0].wrapping_sub(p[0]),
            );
            p[1] = p[1].wrapping_add(d);
        }
        p[0] = lim;
        self.machine_outcode(p);
    }

    /// 0x1cdaa: move p onto y = lim towards q (the firmware returns the new outcode).
    pub fn machine_clip_y(&mut self, p: &mut [i32; 2], q: &[i32; 2], lim: i32) {
        if q[1] != p[1] {
            let d = self.muldiv(
                q[0].wrapping_sub(p[0]),
                lim.wrapping_sub(p[1]),
                q[1].wrapping_sub(p[1]),
            );
            p[0] = p[0].wrapping_add(d);
        }
        p[1] = lim;
        self.machine_outcode(p);
    }

    /// 0x1ce28: track the minimum X of pen-down moves, then queue the point.
    pub fn track_feed_min_and_queue(&mut self, x: i32, y: i32, pen: i16) {
        if pen != 0 && x < self.g.feed_min_x {
            self.g.feed_min_x = x;
        }
        self.queue_point(x, y, pen);
    }

    /// 0x1ce76: logical point -> motor coordinates (without clipping or queueing).
    pub fn user_to_motor_point(&mut self, x: &mut i32, y: &mut i32) {
        let mut p = Pt {
            x: x.wrapping_add(self.g.origin_x)
                .wrapping_add(self.pipeline.origin2_x),
            y: y.wrapping_add(self.g.origin_y)
                .wrapping_add(self.pipeline.origin2_y),
        };
        if self.g.regmark_active != 0 {
            let (px, py) = (p.x, p.y);
            self.regmark_transform(&mut p, px, py);
        }
        let mut a =
            p.x.wrapping_add(self.g.regmark_off_x)
                .wrapping_add(self.g.orient_off_x);
        let mut b =
            p.y.wrapping_add(self.g.regmark_off_y)
                .wrapping_add(self.g.orient_off_y);
        if self.g.landscape != 0 {
            a = self.g.page_width.wrapping_sub(a);
            b = a.wrapping_sub(b);
            a = a.wrapping_sub(b);
            b = b.wrapping_add(a);
        }
        let mut q = [a, b];
        self.distcorr_to_user(&mut q);
        *x = q[0];
        *y = q[1];
    }

    /// 0x1d00a: pen-up move to the machine origin.
    pub fn move_to_machine_origin(&mut self) {
        self.hook_nop();
        let p = self.machine_origin_point();
        self.motion_emit(p[0], p[1], 0);
        self.pen_return_to_saved();
        self.motion_drain();
        self.sync_device_pos();
    }

    /// 0x1d052: (0, 0), or (0, page_width) in landscape, minus the tool offset.
    fn machine_origin_point(&mut self) -> [i32; 2] {
        let mut x = 0;
        let mut y = 0;
        if self.g.landscape != 0 {
            y = self.g.page_width;
        }
        self.sub_home_offset(&mut x, &mut y);
        [x, y]
    }

    /// 0x1d0bc: distance correction, then `queue_segment`.
    pub fn queue_point(&mut self, x: i32, y: i32, pen: i16) {
        let mut p = [x, y];
        self.distcorr_to_user(&mut p);
        self.queue_segment(p[0], p[1], pen);
    }

    /// 0x1d10c: pen-up moves are made lazily; tiny pen-down moves right after are deferred.
    pub fn queue_segment(&mut self, x: i32, y: i32, pen: i16) {
        self.g.last_queued_pen = pen;
        if pen == 0 && (self.g.config_byte as i8) >= 0 {
            // config bit 7 clear: remember the pen-up target, lift the tool, move later
            self.flush_deferred_inline();
            if self.g.overcut_pending != 0 {
                self.cutoff_overcut_restore();
                self.g.overcut_pending = 0;
            }
            self.g.pending_up = 1;
            self.g.pending_up_x = x;
            self.g.pending_up_y = y;
            self.tool_set(0);
        } else if pen == 0 {
            self.flush_deferred_inline();
            if self.g.overcut_pending != 0 {
                self.cutoff_overcut_restore();
                self.g.overcut_pending = 0;
            }
            self.queue_segment_now(x, y, pen);
        } else {
            if self.g.seg_merge_dist != 0 {
                if self.g.deferred_valid == 0 {
                    if self.g.pending_up != 0 {
                        self.pipeline.merge_ref_x = self.g.pending_up_x;
                        self.pipeline.merge_ref_y = self.g.pending_up_y;
                    } else {
                        self.pipeline.merge_ref_x = self.g.cutoff_tip_x;
                        self.pipeline.merge_ref_y = self.g.cutoff_tip_y;
                    }
                }
                let dx = abs_diff(self.pipeline.merge_ref_x, x);
                let dy = abs_diff(self.pipeline.merge_ref_y, y);
                if dx < self.g.seg_merge_dist && dy < self.g.seg_merge_dist {
                    self.g.deferred_valid = 0xff;
                    self.g.deferred_x = x;
                    self.g.deferred_y = y;
                    self.g.deferred_pen = pen;
                    return;
                }
            }
            self.g.deferred_valid = 0;
            self.queue_segment_now(x, y, pen);
        }
    }

    /// The inlined copy of `flush_deferred_segment` found in `queue_segment` and `tool_set`.
    fn flush_deferred_inline(&mut self) {
        if self.g.deferred_valid != 0 {
            self.g.deferred_valid = 0;
            let (x, y, pen) = (self.g.deferred_x, self.g.deferred_y, self.g.deferred_pen);
            self.queue_segment_now(x, y, pen);
        }
    }

    /// 0x1d31a: emit a pending pen-up move first, then this one (minus the tool offset).
    pub fn queue_segment_now(&mut self, x: i32, y: i32, pen: i16) {
        let mut x = x;
        let mut y = y;
        if self.g.pending_up != 0 {
            self.g.pending_up = 0;
            let ux = self.g.pending_up_x.wrapping_sub(self.g.home_off_x);
            let uy = self.g.pending_up_y.wrapping_sub(self.g.home_off_y);
            self.motion_emit(ux, uy, 0);
        }
        // 0x17f12: empty hook
        self.sub_home_offset(&mut x, &mut y);
        self.pipeline.neg_pen = if pen < 0 { 1 } else { 0 };
        self.motion_emit(x, y, pen);
    }

    /// 0x1d3c2
    pub fn sub_home_offset(&mut self, x: &mut i32, y: &mut i32) {
        *x = x.wrapping_sub(self.g.home_off_x);
        *y = y.wrapping_sub(self.g.home_off_y);
    }

    /// 0x1d3fe: send a move, through the cutter-offset compensation when a blade offset is set.
    pub fn motion_emit(&mut self, x: i32, y: i32, pen: i16) {
        self.g.pending_up = 0;
        self.g.blade_init_active = 0;
        if self.g.cutoff_radius == 0 || self.g.regmark_scan_mode != 0 {
            self.g.cutoff_tip_x = x;
            self.g.cutoff_tip_y = y;
            self.motion_line(x, y, pen);
        } else if self.cutoff_need_move(x, y, pen) != 0 {
            self.cutoff_blade_init(pen);
            self.cutoff_on_move(x, y, pen);
            self.g.cutoff_tip_x = x;
            self.g.cutoff_tip_y = y;
            self.cutoff_end(x, y, pen);
        }
    }

    /// 0x1d4aa: tool up/down, then a planner move (sensor-scan offset added in scan mode).
    pub fn motion_line(&mut self, x: i32, y: i32, pen: i16) {
        let mut x = x;
        let mut y = y;
        if self.g.regmark_scan_mode != 0 {
            x = x.wrapping_add(self.g.scan_off_x);
            y = y.wrapping_add(self.g.scan_off_y);
        }
        self.tool_set(pen);
        self.motion_move_steps(x, y, pen);
    }

    /// 0x1d4f6
    pub fn motion_line_wait_set(&mut self, x: i32, y: i32, pen: i16) {
        let mut x = x;
        let mut y = y;
        self.g.pending_up = 0;
        self.g.cutoff_tip_x = x;
        self.g.cutoff_tip_y = y;
        if self.g.regmark_scan_mode != 0 {
            x = x.wrapping_add(self.g.scan_off_x);
            y = y.wrapping_add(self.g.scan_off_y);
        }
        self.motion_line_wait(x, y, pen);
    }

    /// 0x1d550
    pub fn motion_line_wait(&mut self, x: i32, y: i32, pen: i16) {
        self.tool_set(pen);
        self.motion_move_steps(x, y, pen);
        self.wait_motion_done();
    }

    /// 0x1d582: internal units -> motor counts (0.05 mm), then the planner.
    pub fn motion_move_steps(&mut self, x: i32, y: i32, pen: i16) {
        self.g.motor_target_x = x;
        self.g.motor_target_y = y;
        let mx = x.wrapping_div(10);
        let my = y.wrapping_add(self.g.motor_y_bias).wrapping_div(10);
        self.motion_line_to(mx, my, pen);
    }

    /// 0x1d5e0
    pub fn motion_get_pos_wait(&mut self, xy: &mut [i32; 2]) {
        self.wait_motion_done();
        self.motion_get_pos(xy);
    }

    /// 0x1d5fe: current motor position in internal units; also resets the planner start point.
    pub fn motion_get_pos(&mut self, xy: &mut [i32; 2]) {
        self.g.plan_pos_x = self.g.motor_pos_x;
        xy[0] = self.g.plan_pos_x;
        self.g.plan_pos_y = self.g.motor_pos_y;
        xy[1] = self.g.plan_pos_y;
        self.g.last_target_x = self.g.plan_pos_x;
        self.g.last_target_x_bl = self.g.plan_pos_x;
        self.g.last_target_y = self.g.plan_pos_y;
        xy[0] = xy[0].wrapping_mul(10);
        xy[1] = xy[1].wrapping_mul(10).wrapping_sub(self.g.motor_y_bias);
    }

    /// 0x1d6f8: tool (blade/pen) up or down; down uses the current force `force_da_value`.
    pub fn tool_set(&mut self, down: i16) {
        if down == 0 {
            self.flush_deferred_inline();
        }
        let force;
        if down != 0 {
            if self.g.tool_state & TOOL_DOWN != 0
                && self.g.tool_force_applied == self.g.force_da_value
            {
                return;
            }
            force = self.g.force_da_value;
            self.g.tool_force_applied = force;
            self.g.tool_state |= TOOL_DOWN;
        } else {
            if self.g.tool_state & TOOL_DOWN == 0 {
                return;
            }
            force = 0;
            self.g.tool_force_applied = 0;
            self.g.tool_state &= !TOOL_DOWN;
        }
        self.motion_drain();
        self.solenoid_set(force);
    }

    /// 0x1d7ac: drive the axes at a constant rate without the planner (homing, jog, sensor
    /// scans). `vx`/`vy`: 0 stops the axis, the sign is the direction, the magnitude the jog
    /// speed. `run` is the number of ticks to wait afterwards.
    pub fn motor_run_continuous(&mut self, run: i16, vx: i16, vy: i16) {
        // X axis
        if vx == 0 {
            self.g.jog_speed_x = 0;
            while self.g.jog_dir_x != 0 {
                self.delay_ticks(1);
            }
            self.motor_current_x_standby();
        } else if self.g.jog_dir_x == 0 {
            self.motor_current_x_standby();
            self.g.jog_dir_x = if vx > 0 { 1 } else { 0xff };
            self.g.jog_run_x = 1;
            self.g.jog_speed_x = 1;
            self.g.jog_ramp_idx_x = 1;
            self.g.jog_period_left_x = 160000;
            if self.g.jog_period_left_x <= 0xf06e {
                self.hal.write16(TPU_X_TGR, self.g.jog_period_left_x as u16);
                self.g.jog_period_left_x = 0;
            } else {
                self.g.jog_period_left_x -= 60000;
                self.hal.write16(TPU_X_TGR, 60000);
            }
            self.hal.write16(TPU_X_TCNT, 0);
            let t = self.hal.read8(TPU_TSTR);
            self.hal.write8(TPU_TSTR, t | 0x02);
            self.hal.write8(TPU_X_TCR, 0x41);
        } else {
            let dir: u8 = if vx > 0 { 1 } else { 0xff };
            if dir != self.g.jog_dir_x {
                // reversal: stop the axis and return (no Y handling, no delay)
                self.g.jog_speed_x = 0;
                while self.g.jog_dir_x != 0 {
                    self.delay_ticks(1);
                }
                self.motor_current_x_standby();
                return;
            }
            self.g.jog_speed_x = vx.wrapping_abs();
        }
        // Y axis
        if vy == 0 {
            self.g.jog_speed_y = 0;
            while self.g.jog_dir_y != 0 {
                self.delay_ticks(1);
            }
            self.motor_current_y_standby();
        } else if self.g.jog_dir_y == 0 {
            self.motor_current_y_standby();
            self.g.jog_dir_y = if vy > 0 { 1 } else { 0xff };
            self.g.jog_run_y = 1;
            self.g.jog_speed_y = 1;
            self.g.jog_ramp_idx_y = 1;
            self.g.jog_period_left_y = 160000;
            if self.g.jog_period_left_y <= 0xf06e {
                self.hal.write16(TPU_Y_TGR, self.g.jog_period_left_y as u16);
                self.g.jog_period_left_y = 0;
            } else {
                self.g.jog_period_left_y -= 60000;
                self.hal.write16(TPU_Y_TGR, 60000);
            }
            self.hal.write16(TPU_Y_TCNT, 0);
            let t = self.hal.read8(TPU_TSTR);
            self.hal.write8(TPU_TSTR, t | 0x04);
            self.hal.write8(TPU_Y_TCR, 0x41);
        } else {
            let dir: u8 = if vy > 0 { 1 } else { 0xff };
            if dir != self.g.jog_dir_y {
                self.g.jog_speed_y = 0;
                while self.g.jog_dir_y != 0 {
                    self.delay_ticks(1);
                }
                self.motor_current_y_standby();
                return;
            }
            self.g.jog_speed_y = vy.wrapping_abs();
        }
        self.delay_ticks(run);
    }

    /// X motor current bits (3..2) = 10b in the 0x600010 latch.
    fn motor_current_x_standby(&mut self) {
        self.g.port600010_shadow = (self.g.port600010_shadow & 0xf3) | 0x08;
        self.hal
            .write16(PORT_MOTOR_CURRENT, self.g.port600010_shadow as u16);
    }

    /// Y motor current bits (1..0) = 10b in the 0x600010 latch.
    fn motor_current_y_standby(&mut self) {
        self.g.port600010_shadow = (self.g.port600010_shadow & 0xfc) | 0x02;
        self.hal
            .write16(PORT_MOTOR_CURRENT, self.g.port600010_shadow as u16);
    }

    /// 0x1da92
    pub fn flush_deferred_segment(&mut self) {
        self.flush_deferred_inline();
    }

    /// 0x1dacc: declare the carriage to be at (x, y) internal units. Returns the Y count.
    pub fn set_carriage_origin(&mut self, x: i32, y: i32) -> i32 {
        self.g.motor_target_x = x;
        self.g.motor_target_y = y;
        let mx = x.wrapping_div(10);
        let my = y.wrapping_div(10).wrapping_add(self.g.motor_y_bias);
        self.g.motor_pos_x = mx;
        self.g.plan_pos_x = mx;
        self.g.last_target_x = mx;
        self.g.last_target_x_bl = mx;
        self.g.motor_pos_y = my;
        self.g.plan_pos_y = my;
        self.g.last_target_y = my;
        my
    }

    /// 0x1db52: flush the queue and wait until both axes are idle.
    pub fn wait_motion_done(&mut self) {
        self.pen_return_to_saved();
        self.motion_drain();
        while self.g.motor_busy_x != 0 || self.g.motor_busy_y != 0 {
            self.delay_ticks(1);
        }
    }

    /// 0x20268: switch portrait/landscape.
    pub fn set_orientation(&mut self, landscape: u8) {
        self.hook_nop();
        self.motion_flush();
        self.wait_motion_done();
        if self.g.regmark_active != 0 {
            self.regmark_clear_transform();
            let back = self.g.feed_total.wrapping_neg();
            self.motion_line_wait(back, 0, 0);
            self.set_carriage_origin(0, 0);
            self.g.feed_total = 0;
        }
        if self.g.landscape != landscape {
            self.g.landscape = landscape;
            self.g.regmark_off_y = 0;
            self.g.regmark_off_x = 0;
            self.g.orient_off_y = 0;
            self.g.orient_off_x = 0;
            self.regmark_clear_transform();
            self.page_limits_apply(1);
        }
        self.motion_build_profile(0x0064_0064);
        self.device_plot_nocal(0, 0, 0);
        self.hook_nop();
        self.motion_flush();
        self.wait_motion_done();
        self.apply_pen_params();
    }
}
