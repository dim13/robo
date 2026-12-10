//! F* commands, test cut, endless test plot, demo (device.c, notes/device.md).

use crate::{rom, Cc100, Hal};

/// EEPROM (serial, reached through `eeprom_*` at 0x300000 + offset).
const EE_DIST_CORR_A: i32 = 0x30001c;
const EE_DIST_CORR_B: i32 = 0x30001e;
const EE_SPEED: i32 = 0x300034;
const EE_ACCEL: i32 = 0x300035;
const EE_FQ2: i32 = 0x300036;
const EE_ORIENT: i32 = 0x300037;
const EE_FQ3: i32 = 0x300038;
const EE_TRACK_PASSES: i32 = 0x300039;
const EE_MEDIA: i32 = 0x30003a;
const EE_FORCE: i32 = 0x30003b;
const EE_TRACK_OFF: i32 = 0x30003c;

/// I/O port data register (8 bit); bit 4 drives the registration-mark sensor LED.
const PORT_FFFF06: u32 = 0xffff06;
const SENSOR_LED: u8 = 0x10;
/// I/O port data register (8 bit), output bits (service `z`); bit 2 is set before the demo job.
const PORT_FFFF0E: u32 = 0xffff0e;
/// Write-only 16-bit latch: motor current (bits 3..2 X, 1..0 Y; 0xF = all windings off) and LEDs.
const LATCH_600010: u32 = 0x600010;

/// ROM address of the demo GP-GL job (`rom::DEMO_JOB`) and its end.
pub const DEMO_JOB_ADDR: usize = 0xdb9a;
pub const DEMO_JOB_END: usize = 0xf096;

/// Byte at receive pointer `ptr` when it does not point into the work buffer.
///
/// `demo_run` points `rx_rd_ptr` at the ROM job (0xDB9A..0xF096), i.e. at an absolute ROM
/// address, which can never collide with a work-buffer offset (< 0x1800). The receive side
/// must read through this function when `rx_rd_ptr >= WORKBUF_SIZE`, and must not apply the
/// ring-buffer wrap to such a pointer (the firmware compares absolute addresses, and a ROM
/// address is always below `rx_buf_base + rx_buf_size`). Outside the job the firmware would
/// read code bytes; this returns `None` there.
pub fn rx_rom_byte(ptr: usize) -> Option<u8> {
    ptr.checked_sub(DEMO_JOB_ADDR)
        .and_then(|o| rom::DEMO_JOB.get(o).copied())
}

/// FI burn-in constants (doubles at ROM 0x28D4C, 0x28D54, 0x28D5C, 0x28D64).
const FI_R_INNER: f64 = 8000.0;
const FI_CENTRE: f64 = 2000.0;
const FI_R_OUTER: f64 = 28000.0;
/// s16 of the FI tables at ROM address `addr`.
fn fi_word(addr: u32) -> i16 {
    rom::be16(rom::FI_TABLES, (addr - rom::FI_TABLES_ADDR) as usize) as i16
}

/// RAM private to this subsystem (none: its shared RAM lives in `Globals`).
#[derive(Default)]
pub struct State {}

impl<H: Hal> Cc100<H> {
    /// 0x0767a: FA, reply `%5d,%5d` of the distance corrections.
    pub fn cmd_FA_get_distance_corr(&mut self) {
        self.reply_begin(1);
        let a = self.eeprom_read_word(EE_DIST_CORR_A);
        self.reply_number_comma(5, a as i32);
        let b = self.eeprom_read_word(EE_DIST_CORR_B);
        self.reply_number_end(5, b as i32);
    }

    /// 0x076be: FBa,b, distance corrections -200..200, keeping the logical position.
    pub fn cmd_FB_set_distance_corr(&mut self) {
        let mut dev = [0i32; 2];
        if self.g.orient_off_x != 0 || self.g.orient_off_y != 0 {
            let (x, y) = (self.g.orient_off_x, self.g.orient_off_y);
            self.g.orient_off_x = 0;
            self.g.orient_off_y = 0;
            self.apply_orientation(x, y, &mut dev);
            self.distcorr_to_user(&mut dev);
        }
        let a = (self.read_int() as i16).clamp(-200, 200);
        let b = (self.read_int() as i16).clamp(-200, 200);
        self.eeprom_write_word(a, EE_DIST_CORR_A);
        self.eeprom_write_word(b, EE_DIST_CORR_B);
        self.load_axis_correction();
        self.sync_device_pos();
        if dev[0] != 0 || dev[1] != 0 {
            self.distcorr_to_device(&mut dev);
            if self.g.landscape != 0 {
                let t = dev[1];
                dev[1] = dev[0];
                dev[0] = self.g.page_width.wrapping_sub(t);
            }
            self.g.orient_off_x = dev[0];
            self.g.orient_off_y = dev[1];
        }
    }

    /// 0x07832: FJ, make the current position the origin (multiple of 20 units).
    pub fn cmd_FJ(&mut self) {
        self.hook_nop();
        self.motion_flush();
        self.wait_motion_done();
        self.regmark_clear_transform();
        self.g.regmark_off_y = 0;
        self.g.regmark_off_x = 0;
        self.g.orient_off_y = 0;
        self.g.orient_off_x = 0;
        self.sync_device_pos();
        // The firmware reads 0xFFB544/0xFFB548, written by `device_to_logical` as rm_last_x/y
        // before the orientation and mark offsets are subtracted. Both offsets were just
        // cleared and the transform is off, so rm_last_x/y hold the same values here.
        let x = self.g.rm_last_x / 20 * 20;
        let y = self.g.rm_last_y / 20 * 20;
        // The rest is an inline copy of `set_area_extent` (0x7984): 0xFFB51C/20 = 0xFFB514/18
        // minus (x, y) (both landscape branches are identical), zero → 1, origin_reset(1),
        // orient_off = (x, y), sync_device_pos().
        self.set_area_extent(x, y);
    }

    /// 0x07a3a: FL, reply the media mode.
    pub fn cmd_FL_get_media_mode(&mut self) {
        self.reply_begin(2);
        self.reply_number_end(6, self.g.media_mode as i8 as i32);
    }

    /// 0x07a64: FMn, ignored while the registration transform is active.
    pub fn cmd_FM_set_media_mode(&mut self) {
        let n = self.read_int();
        let mode = (n != 0) as u8;
        if self.g.regmark_active == 0 {
            self.set_media_mode(mode);
        }
    }

    /// 0x07aa4: mode 0 = paper (5 mm Y offset, 190 mm), mode 1 = mat (no offset, 200 mm).
    pub fn set_media_mode(&mut self, mode: u8) {
        if self.g.media_mode == mode {
            return;
        }
        self.hook_nop();
        self.motion_flush();
        self.wait_motion_done();
        let mut x = self.g.orient_off_x;
        let mut y = self.g.orient_off_y;
        let had_pos = x != 0 || y != 0;
        self.g.media_mode = mode;
        if self.g.media_mode == 0 {
            self.g.motor_y_bias = 1000;
            self.g.page_width = 38000;
            let w = if self.g.landscape == 0 {
                &mut y
            } else {
                &mut x
            };
            *w = w.wrapping_sub(1000);
            if *w < 0 {
                *w = 0;
            } else if self.g.page_width < *w {
                *w = self.g.page_width - 1;
            }
        } else {
            self.g.motor_y_bias = 0;
            self.g.page_width = 40000;
            if self.g.landscape == 0 {
                y = y.wrapping_add(1000);
            } else {
                x = x.wrapping_add(1000);
            }
        }
        self.page_limits_update();
        self.pen_reset();
        self.page_limits_apply(1);
        let mut pos = [0i32; 2];
        self.motion_get_pos_wait(&mut pos);
        self.g.motor_target_x = pos[0];
        self.g.motor_target_y = pos[1];
        self.sync_device_pos();
        if had_pos {
            self.set_area_extent(x, y);
        }
    }

    /// 0x07c82: FO[len], page length; 0 or missing = 1000 mm.
    pub fn cmd_FO_page_length(&mut self) {
        let n = if self.end_of_params() == 0 {
            self.read_coord()
        } else {
            0
        };
        if self.g.regmark_active == 0 {
            self.g.page_length = if n == 0 { 200000 } else { n };
        } else {
            // only for manual mark search in landscape
            if ((self.g.regmark_cfg >> 8) as u8) & 0x30 != 0x10 || self.g.landscape == 0 {
                return;
            }
            self.g.page_length = n.wrapping_add(self.g.regmark_feed_origin);
        }
        self.g.mach_xmin = 0;
        self.g.mach_ymin = 0;
        self.g.mach_xmax = self.g.page_length;
        self.g.mach_ymax = self.g.page_width;
        self.g.page_set = 1;
    }

    /// 0x07d46: FQn, query stored parameters.
    pub fn cmd_FQ_query(&mut self) {
        let n = self.read_int();
        if (n >> 8) as u8 != 0 {
            return;
        }
        match n as u8 {
            0 => {
                self.reply_begin(1);
                let mut v = self.eeprom_read_byte(EE_SPEED) as u16;
                if v == 0 || v > 10 {
                    v = 10;
                }
                self.reply_number_end(5, v as i16 as i32);
            }
            1 => {
                self.reply_begin(1);
                let mut v = self.eeprom_read_byte(EE_ACCEL) as u16;
                if v == 0 || v > 3 {
                    v = 3;
                }
                self.reply_number_end(5, v as i16 as i32);
            }
            2 => {
                self.reply_begin(1);
                let mut v = self.eeprom_read_byte(EE_FQ2) as u16;
                if v > 0x2d {
                    v = 0;
                }
                self.reply_number_end(5, v as i16 as i32);
            }
            3 => {
                self.reply_begin(1);
                let v = self.eeprom_read_byte(EE_FQ3);
                self.reply_number_end(5, v as i32);
            }
            4 => {
                self.reply_begin(1);
                let v = self.eeprom_read_byte(EE_ORIENT);
                self.reply_number_end(5, v as i32);
            }
            5 => {
                self.reply_begin(1);
                self.reply_number_end(5, self.g.regmark_active as i8 as i32);
            }
            _ => {}
        }
    }

    /// 0x07ec8: FV, reply the media type (0 or > 13 reported as 13).
    pub fn cmd_FV_get_media(&mut self) {
        self.reply_begin(1);
        let mut v = self.eeprom_read_byte(EE_MEDIA) as u16;
        if v == 0 || v > 0xd {
            v = 0xd;
        }
        self.reply_number_end(5, v as i16 as i32);
    }

    /// 0x07f1a: FWn, media type 1..13.
    pub fn cmd_FW_set_media(&mut self) {
        let mut n = self.read_int() as u16;
        if (n as i16) < 1 || (n as i16) > 0xd {
            n = 0xd;
        }
        self.motion_flush();
        if n != self.eeprom_read_byte(EE_MEDIA) as u16 {
            self.eeprom_write_byte(n as u8, EE_MEDIA);
        }
        self.g.media_type = n as u8;
    }

    /// 0x07f7a: FXn[,m], cutting force 1..30, m ignored.
    pub fn cmd_FX_force(&mut self) {
        self.motion_flush();
        let mut n = self.read_int() as i16;
        self.read_int();
        if n < 1 {
            n = 1;
        }
        if n > 0x1d {
            n = 0x1e;
        }
        self.g.cut_force = n;
        if self.g.cut_force as u16 != self.eeprom_read_byte(EE_FORCE) as u16 {
            self.eeprom_write_byte(self.g.cut_force as u8, EE_FORCE);
        }
        self.g.pen_params_dirty = 1;
        self.pen_select_hook();
        self.apply_pen_params();
        self.apply_force();
    }

    /// 0x0d512: mechanical self test, then play the ROM GP-GL job through `gpgl_loop`.
    pub fn demo_run(&mut self) {
        self.g.demo_mode = 1;
        // save_return_addr (0x1f644) stores the return address in 0xFFEFBA, never read.
        self.move_mm(0, 0);
        self.motion_drain();
        // all motor windings off, then wait until both motors have cooled down
        self.g.port600010_shadow = 0xf;
        self.hal
            .write16(LATCH_600010, self.g.port600010_shadow as u16);
        while self.g.heat_x > 100 || self.g.heat_y > 100 {
            self.delay_ticks(10);
        }
        for i in 0..8 {
            self.g.pen_speed[i] = 10;
            self.g.pen_tab_b426[i] = 1;
            self.g.pen_force[i] = 1;
            self.g.pen_cutter_offset[i] = 0;
            self.g.pen_cutter_q[i] = 1;
            self.g.pen_blade_rot[i] = 30000;
            self.g.pen_FE[i] = 0;
            self.g.pen_FF_a[i] = 2;
            self.g.pen_FF_b[i] = 2;
        }
        self.g.fk_flag = 0;
        self.g.force_table[1] = 0x32;
        self.g.force_table[2] = 0x32;
        self.g.force_table[3] = 0x32;
        self.g.regmark_scan_mode = 1;
        let p = self.hal.read8(PORT_FFFF06);
        self.hal.write8(PORT_FFFF06, p | SENSOR_LED);

        // Jog test: (speed profile, target in mm); `None` = drain + delay_ticks(100).
        // Every profile call also passes r1 = 3000 (see report).
        const F: u32 = 0x640064;
        const M: u32 = 0x320032;
        const S: u32 = 0x10001;
        #[rustfmt::skip]
        const SEQ: &[Option<(u32, i32, i32)>] = &[
            Some((F, 10, 10)), Some((M, 0, 10)), Some((F, 3, 10)), Some((S, 0, 10)), None,
            Some((F, -3, 10)), Some((S, 0, 10)), None,
            Some((F, 10, 10)), Some((M, 10, 0)), Some((F, 10, 3)), Some((S, 10, 0)), None,
            Some((F, 10, -3)), Some((S, 10, 0)), None,
            Some((F, 260, 10)), Some((M, 270, 10)), Some((F, 267, 10)), Some((S, 270, 10)), None,
            Some((F, 273, 10)), Some((S, 270, 10)), None,
            Some((F, 270, 10)), Some((M, 270, 0)), Some((F, 270, 3)), Some((S, 270, 0)), None,
            Some((F, 270, -3)), Some((S, 270, 0)), None,
            Some((F, 10, 170)), Some((M, 10, 180)), Some((F, 10, 177)), Some((S, 10, 180)), None,
            Some((F, 10, 183)), Some((S, 10, 180)), None,
            Some((F, 10, 180)), Some((M, 0, 180)), Some((F, 3, 180)), Some((S, 0, 180)), None,
            Some((F, -3, 180)), Some((S, 0, 180)), None,
        ];
        for step in SEQ {
            match *step {
                Some((prof, x, y)) => {
                    self.motion_build_profile(prof);
                    self.move_mm(x, y);
                }
                None => {
                    self.motion_drain();
                    self.delay_ticks(100);
                }
            }
        }

        let p = self.hal.read8(PORT_FFFF06);
        self.hal.write8(PORT_FFFF06, p & !SENSOR_LED);
        self.g.regmark_scan_mode = 0;
        self.apply_pen_params();
        let p = self.hal.read8(PORT_FFFF0E);
        self.hal.write8(PORT_FFFF0E, p | 0x04);
        // Point the parser at the ROM job (see `rx_rom_byte`).
        self.g.rx_rd_ptr = DEMO_JOB_ADDR;
        self.g.rx_count = (DEMO_JOB_END - DEMO_JOB_ADDR) as i32;
        self.gpgl_loop();
    }

    /// 0x0ff4e: FG, firmware version.
    pub fn cmd_FG_version(&mut self) {
        self.reply_begin(3);
        for &c in rom::VERSION.iter() {
            self.reply_putc(c);
        }
        self.reply_putc(self.g.term1);
        if self.g.term1 != self.g.term2 {
            self.reply_putc(self.g.term2);
        }
        self.reply_send();
    }

    /// 0x14068: 10 mm square with a triangle inside, at the current position.
    pub fn draw_test_cut_mark(&mut self) {
        let x = self.g.cur_x;
        let y = self.g.cur_y;
        self.plot_solid(x + 200, y + 400, 0);
        self.plot_solid(x + 1800, y + 400, 1);
        self.plot_solid(x + 1000, y + 1800, 1);
        self.plot_solid(x + 200, y + 400, 1);
        self.plot_solid(x, y, 0);
        self.plot_solid(x + 2000, y, 1);
        self.plot_solid(x + 2000, y + 2000, 1);
        self.plot_solid(x, y + 2000, 1);
        self.plot_solid(x, y, 1);
        self.plot_solid(x, y, 0);
        self.wait_motion_done();
        self.sync_device_pos();
    }

    /// 0x141d2: FH, test cut, then step 10.5 mm along feed.
    pub fn cmd_FH_test_cut(&mut self) {
        self.sync_device_pos();
        let x = self.g.cur_x;
        let y = self.g.cur_y;
        self.g.pending_up = 0;
        self.draw_test_cut_mark();
        self.plot_solid(x.wrapping_add(0x834), y, 0);
        self.motion_flush();
        self.sync_device_pos();
        self.tool_set(0);
        self.pen_return_to_saved();
        self.motion_drain();
    }

    /// 0x14246: FI, endless burn-in plot. Never returns.
    pub fn cmd_FI_test_plot_loop(&mut self) {
        loop {
            self.wait_motion_done();
            // 91 radial strokes, 0..90 degrees
            for c in 0..=0x5ai32 {
                self.wait_motion_done();
                let mut sc = [0f32; 2];
                self.angle_to_sincos(c * 1000, &mut sc);
                let x = (sc[1] as f64 * FI_R_INNER + FI_CENTRE) as i32;
                let y = (sc[0] as f64 * FI_R_INNER + FI_CENTRE) as i32;
                self.plot_solid(x, y, 0);
                let x = (sc[1] as f64 * FI_R_OUTER + FI_CENTRE) as i32;
                let y = (sc[0] as f64 * FI_R_OUTER + FI_CENTRE) as i32;
                self.plot_solid(x, y, 1);
            }
            // two zig-zags (start points at 0x28D6C, steps at 0x28D74)
            for i in 0..2u32 {
                self.wait_motion_done();
                let mut x = fi_word(0x28d6c + 4 * i) as i32 * 10;
                let mut y = fi_word(0x28d6e + 4 * i) as i32 * 10;
                self.plot_solid(x, y, 0);
                for j in 0..7u32 {
                    let d = fi_word(0x28d74 + 2 * j) as i32 * 10;
                    y = y.wrapping_add(d);
                    x = x.wrapping_add(d);
                    self.plot_solid(x, y, 1);
                    if i != 0 {
                        x = x.wrapping_add(d);
                        y = y.wrapping_sub(d);
                    } else {
                        x = x.wrapping_sub(d);
                        y = y.wrapping_add(d);
                    }
                    self.plot_solid(x, y, 1);
                }
            }
            // 12-segment polyline (relative steps at 0x28D82)
            self.wait_motion_done();
            let mut y = 24000i32;
            let mut x = 34000i32;
            self.plot_solid(x, y, 0);
            for i in 0..0xcu32 {
                x = x.wrapping_add(fi_word(0x28d82 + 4 * i) as i32 * 10);
                y = y.wrapping_add(fi_word(0x28d84 + 4 * i) as i32 * 10);
                self.plot_solid(x, y, 1);
            }
            self.wait_motion_done();
            self.burnin_circles(33000);
            self.burnin_circles(73000);
            self.burnin_rect(33000);
            self.wait_motion_done();
            // six 40 mm lines in line types 0..5
            let mut y = 22000i32;
            for i in 0..6i32 {
                self.plot_solid(52000, y, 0);
                self.set_line_type(i as i16, 2000);
                self.plot_linetype(60000, y, 1);
                y -= 0x640;
            }
            self.set_line_type(0, 2000);
            self.wait_motion_done();
            self.plot_solid(48000, 11000, 0);
            self.wait_motion_done();
        }
    }

    /// 0x148ce: FT, pen-up move to the origin.
    pub fn cmd_FT_origin(&mut self) {
        self.plot_to(0, 0, 0);
    }

    /// Word at 0xFFB434 + 2·cur_pen (`pen_force[cur_pen - 1]`; pen 0 reads the last entry of
    /// the table at 0xFFB426).
    fn pen_force_of_cur(&self) -> i16 {
        match self.g.cur_pen {
            1..=8 => self.g.pen_force[self.g.cur_pen as usize - 1],
            0 => self.g.pen_tab_b426[7],
            // TODO: other pen numbers read unrelated RAM in the firmware
            _ => 0,
        }
    }

    /// 0x148e8: FUlen,w, track-enhancing feed back and forth over `len`.
    pub fn cmd_FU_track_feed(&mut self) {
        let mut len = self.read_coord();
        self.read_coord();
        if self.g.cut_force < 1 {
            if self.pen_force_of_cur() != 3 {
                return;
            }
        } else if self.g.cut_force < 0x13 {
            return;
        }
        if self.g.track_enhance_off == 1 {
            return;
        }
        let passes = self.eeprom_read_byte(EE_TRACK_PASSES);
        if passes == 0 {
            return;
        }
        let feed = self.g.regmark_active == 0
            || (((self.g.regmark_cfg >> 8) as u8) & 0x30 == 0x10 && self.g.landscape != 0);
        if feed {
            let mut p = [len, 0];
            self.distcorr_to_user(&mut p);
            len = p[0];
            self.pen_save_position();
            self.motion_build_profile(0x640064);
            let mut i: i8 = 0;
            while i < passes as i8 {
                self.motion_line(self.g.feed_total.wrapping_neg(), 0, 0);
                self.motion_line(len.wrapping_sub(self.g.feed_total), 0, 0);
                i = i.wrapping_add(1);
            }
            self.motion_line(self.g.feed_total.wrapping_neg(), 0, 0);
            self.pen_return_to_saved();
            self.wait_motion_done();
            self.apply_pen_params();
        } else {
            // registration active: shuttle between the stored mark-area corners
            self.motion_build_profile(0x640064);
            let mut i: i8 = 0;
            while i < passes as i8 {
                self.device_plot(self.g.rm_area_xmin, self.g.rm_area_ymin, 0);
                self.pen_return_to_saved();
                if self.g.landscape == 0 {
                    self.device_plot(self.g.rm_area_xmax, self.g.rm_area_ymin, 0);
                } else {
                    self.device_plot(self.g.rm_area_xmin, self.g.rm_area_ymax, 0);
                }
                self.pen_return_to_saved();
                i = i.wrapping_add(1);
            }
            self.device_plot(self.g.rm_last_x, self.g.rm_last_y, 0);
            self.motion_flush();
            self.apply_pen_params();
        }
    }

    /// 0x14b12: FYn, 1 = track enhancing off.
    pub fn cmd_FY_track_enhance(&mut self) {
        self.g.track_enhance_off = (self.read_int() != 0) as u8;
        let v = self.eeprom_read_byte(EE_TRACK_OFF);
        if self.g.track_enhance_off as i8 as i16 != v as i16 {
            self.eeprom_write_byte(self.g.track_enhance_off, EE_TRACK_OFF);
        }
    }

    /// 0x201f8: FN[n], orientation, persisted.
    pub fn cmd_FN_orientation(&mut self) {
        let n = if self.end_of_params() == 0 {
            self.read_int()
        } else {
            0
        };
        let l = (n != 0) as i32;
        if self.eeprom_read_byte(EE_ORIENT) as i32 != l {
            self.eeprom_write_byte(l as u8, EE_ORIENT);
        }
        self.set_orientation(l as u8);
    }
}
