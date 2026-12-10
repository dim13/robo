//! Lowercase service commands, factory tests, burn-in (device.c, subsys_F.c).

use crate::power::{IER, PORT_FF06, PORT_FF0E, PORT_JUMPERS, PORT_KEY, PORT_LED};
use crate::{fmath, rom, Cc100, Hal};

/// ROM 0x28d2c / 0x28d34: `test_circle` uses 3.1415 / 180.
#[allow(clippy::approx_constant)]
const TC_PI: f64 = 3.1415;
const TC_DEG: f64 = 180.0;
/// ROM 0x28d3c / 0x28d44: radius and centre of `test_circle`.
const TC_RADIUS: f64 = 5000.0;
const TC_CENTRE: f64 = 5100.0;
/// ROM 0x28d64: start angle of the burn-in circles, centidegrees.
pub const BURNIN_ARC_TH1: f64 = 360000.0;

/// RAM private to this subsystem (globals not in `Globals`): none. The motion/solenoid RAM the
/// service commands write lives in `self.motion`.
#[derive(Default)]
pub struct State {}

impl<H: Hal> Cc100<H> {
    /// First argument of the service handlers: valid when bits 15..8 of the number are 0;
    /// returns bits 7..0.
    fn svc_op(&mut self) -> Option<u8> {
        let v = self.read_int() as u16;
        if v >> 8 != 0 {
            None
        } else {
            Some(v as u8)
        }
    }

    fn port_rmw(&mut self, addr: u32, set: bool, mask: u8) {
        let v = self.hal.read8(addr);
        self.hal
            .write8(addr, if set { v | mask } else { v & !mask });
    }

    /// Shared body of `g0`, `g1`, `g3`, `g5`: query or set one bit of the config byte.
    fn svc_cfg_bit(&mut self, bit: u8) {
        match self.svc_op() {
            Some(0) => {
                self.reply_begin(1);
                let b = (self.g.config_byte >> bit) & 1;
                self.reply_number_end(5, b as i32);
            }
            Some(1) => {
                let v = self.read_int();
                let m = 1u8 << bit;
                self.g.config_byte = (self.g.config_byte & !m) | if v & 1 != 0 { m } else { 0 };
                self.config_word_save();
            }
            _ => {}
        }
    }

    /// 0x101fe `e`: `ea,b,c,d` compares the 64-bit magnitudes |a:b| and |c:d| (0x1631a) and
    /// replies the result (1, 0, -1) and two zeros, `%10d` each.
    pub fn svc_e_calc(&mut self) {
        let ahi = self.read_int();
        let alo = self.read_int();
        let bhi = self.read_int();
        let blo = self.read_int();
        let r = cmp64_magnitude(ahi, alo, bhi, blo);
        self.reply_begin(1);
        self.reply_number_comma(10, r);
        self.reply_number_comma(10, 0);
        self.reply_number_end(10, 0);
    }

    /// 0x12ad0 `j`: the three heat integrators of the thermal model.
    pub fn svc_j_counters(&mut self) {
        self.reply_begin(1);
        let (x, y, s) = (self.g.heat_x, self.g.heat_y, self.power.heat_solenoid);
        self.reply_number_comma(6, x);
        self.reply_number_comma(6, y);
        self.reply_number_end(6, s);
    }

    /// 0x1344e: factory test 3, the LED follows the key (pressed = LED dark). Endless.
    pub fn test_key_led(&mut self) {
        self.hal.write8(IER, 0);
        loop {
            let pressed = self.hal.read8(PORT_KEY) & 1 == 0;
            self.port_rmw(PORT_LED, pressed, 0x08);
            self.delay_ticks(1);
        }
    }

    /// 0x13486: factory test 9, port 0xFFFF06 bit 4 follows the key (pressed = 0). Endless.
    pub fn test_key_port(&mut self) {
        self.hal.write8(IER, 0);
        loop {
            let pressed = self.hal.read8(PORT_KEY) & 1 == 0;
            self.port_rmw(PORT_FF06, !pressed, 0x10);
            self.delay_ticks(1);
        }
    }

    /// 0x134be: factory test 4, endless diagonal move with pen up/down. Endless.
    pub fn test_motion_xy(&mut self) {
        self.g.motion_test_mode = 1;
        loop {
            self.wait_motion_done();
            self.tool_set(0);
            self.motion_line_to(0, 0, 0);
            self.tool_set(1);
            self.motion_line_to(0x1540, 0xed8, 1);
            self.motion_drain();
            self.wait_motion_done();
        }
    }

    /// 0x13516: endless diagonal move pen down (`boot_wait_key` without the key).
    pub fn test_motion_loop(&mut self) {
        self.wait_motion_done();
        self.tool_set(1);
        loop {
            self.motion_line_to(0, 0, 1);
            self.motion_line_to(5000, 0xe10, 1);
            self.motion_drain();
        }
    }

    /// 0x1355e: factory test 5. On every key press draws a 3-turn circle (0..1070 deg in 10 deg
    /// steps, radius 5000 around (5100, 5100)). Endless.
    pub fn test_circle(&mut self) {
        self.hal.write8(IER, 0);
        loop {
            // wait for a press (key active low)
            while self.hal.read8(PORT_KEY) & 1 != 0 {
                self.delay_ticks(1);
            }
            let mut i: i32 = 0;
            while i < 0x438 {
                let th = i as f64 * TC_PI / TC_DEG;
                let x = (TC_RADIUS * fmath::cos(th) + TC_CENTRE) as i32;
                let y = (TC_RADIUS * fmath::sin(th) + TC_CENTRE) as i32;
                self.motion_line_wait(x, y, -1);
                i += 10;
            }
        }
    }

    /// 0x136b4: factory test 6, X jog ramping up to speed 10. Endless.
    pub fn test_jog(&mut self) {
        let mut v: i16 = 0;
        loop {
            self.motor_run_continuous(1, v, 0);
            v += 1;
            if v > 10 {
                v = 10;
            }
        }
    }

    /// 0x136f6: factory test 7, 100 x `angle_to_sincos`.
    pub fn test_sincos_bench(&mut self) {
        let mut sc = [0f32; 2];
        for _ in 0..100 {
            self.angle_to_sincos(0x7b, &mut sc);
        }
    }

    /// 0x13736: factory test selected by jumpers 0xFFFFB2 bits 5..2.
    pub fn factory_test_select(&mut self) {
        let sel = ((self.hal.read8(PORT_JUMPERS) as i16 >> 2) & 0xf) as u8;
        match sel {
            1 => self.eeprom_format(0),
            3 => self.test_key_led(),
            4 => self.test_motion_xy(),
            5 => self.test_circle(),
            6 => self.test_jog(),
            7 => self.test_sincos_bench(),
            8 => {
                self.sensor_autocal_gain(1);
            }
            9 => self.test_key_port(),
            _ => {}
        }
    }

    /// 0x13a64: dead test code, result discarded.
    pub fn muldiv_test(&mut self) {
        self.muldiv_l(10, 20, 30);
    }

    /// 0x146ee: two burn-in circles joined by a vertical line at `x`.
    pub fn burnin_circles(&mut self, x: i32) {
        let mut y: i32 = 0xabe0;
        self.burnin_circle_at(x, y);
        y -= 300;
        self.plot_solid(x, y, 0);
        y -= 0x99e8;
        self.plot_solid(x, y, 1);
        self.burnin_circle_at(x, y - 300);
    }

    /// 0x1476a: burn-in rectangle at `x`.
    pub fn burnin_rect(&mut self, x: i32) {
        let mut x = x;
        let mut y: i32 = 0xabe0;
        x += 300;
        self.plot_solid(x, y, 0);
        x += 0x99e8;
        self.plot_solid(x, y, 1);
        y -= 0x9c40;
        self.plot_solid(x, y, 0);
        x -= 0x99e8;
        self.plot_solid(x, y, 1);
        self.plot_solid(x, y, 0);
    }

    /// 0x14806: dot at (x, y), then a circle of radius 300 around it.
    pub fn burnin_circle_at(&mut self, x: i32, y: i32) {
        self.plot_solid(x, y, 0);
        self.plot_solid(x, y, 1);
        self.plot_solid(x, y, 0);
        let mut arc = crate::plot::Arc {
            x0: x,
            y0: y,
            r1: 300,
            r2: 300,
            th1: BURNIN_ARC_TH1,
            th2: 0.0,
            pad: 0.0,
            d: 0.0,
            pen: 0,
            flag: 0,
        };
        self.arc_draw(&mut arc, 0);
    }

    /// 0x16bc0 `g`: `gN,...` parameter dispatcher (table 0x28F14).
    pub fn svc_g_param(&mut self) {
        let n = self.read_int() as u16;
        if n >= 0x13 {
            return;
        }
        match n {
            0 => self.svc_g0_cfg_bit1(),
            1 => self.svc_g1_cfg_bit6(),
            2 => self.svc_g2_axis_correction(),
            3 => self.svc_g3_cfg_bit7(),
            4 => self.svc_g4_motion_param(),
            5 => self.svc_g5_cfg_bit4(),
            6 => self.svc_g6_step_size(),
            7 => self.svc_g7_solenoid_profile(),
            10 => self.svc_g10_power_save(),
            11 => self.svc_g11_force_table(),
            12 => self.svc_g12_regmark_param(),
            13 => self.svc_g13_regmark_nibbles(),
            14 => self.svc_g14_sensor_offset(),
            15 => self.svc_g15_regmark_calibrate(),
            16 => {
                let r = self.sensor_autocal_gain(0) as u16;
                self.reply_begin(1);
                self.reply_number_end(5, r as i32);
            }
            17 => self.eeprom_factory_reset(),
            18 => self.svc_g18_track_passes(),
            _ => {}
        }
    }

    /// 0x16c8e
    pub fn svc_g0_cfg_bit1(&mut self) {
        self.svc_cfg_bit(1);
    }

    /// 0x16cfc
    pub fn svc_g1_cfg_bit6(&mut self) {
        self.svc_cfg_bit(6);
    }

    /// 0x16d6a: axis tweak bytes EEPROM 0x13/0x14; op 2 draws the calibration pattern.
    pub fn svc_g2_axis_correction(&mut self) {
        match self.svc_op() {
            Some(0) => {
                let a = self.eeprom_read_byte(0x300013) as i8;
                let b = self.eeprom_read_byte(0x300014) as i8;
                self.reply_begin(1);
                self.reply_number_comma(5, a as i32);
                self.reply_number_end(5, b as i32);
            }
            Some(1) => {
                let a = self.read_int();
                let b = self.read_int();
                self.eeprom_write_byte(a as u8, 0x300013);
                self.eeprom_write_byte(b as u8, 0x300014);
                self.load_axis_correction();
            }
            Some(2) => self.axis_correction_pattern(),
            _ => {}
        }
    }

    /// 0x16e22
    pub fn svc_g3_cfg_bit7(&mut self) {
        self.svc_cfg_bit(7);
    }

    /// 0x16e90: X backlash, EEPROM 0x2a.
    pub fn svc_g4_motion_param(&mut self) {
        match self.svc_op() {
            Some(0) => {
                self.reply_begin(1);
                let v = self.eeprom_read_byte(0x30002a);
                self.reply_number_end(5, v as i32);
            }
            Some(1) => {
                let v = self.read_int();
                self.eeprom_write_byte(v as u8, 0x30002a);
                self.motion.backlash_x = self.eeprom_read_byte(0x30002a) as i16;
            }
            _ => {}
        }
    }

    /// 0x16f0c
    pub fn svc_g5_cfg_bit4(&mut self) {
        self.svc_cfg_bit(4);
    }

    /// 0x16f7a: step size index, config bits 3..2.
    pub fn svc_g6_step_size(&mut self) {
        match self.svc_op() {
            Some(0) => {
                self.reply_begin(1);
                let v = (self.g.config_byte >> 2) & 3;
                self.reply_number_end(5, v as i32);
            }
            Some(1) => {
                let v = self.read_int();
                // __bitfield_helper(&0xffb368, v, width 2, 4 bits from the MSB)
                self.g.config_byte = (self.g.config_byte & !0x0c) | ((v as u8 & 3) << 2);
                self.config_word_save();
                self.load_step_size();
            }
            _ => {}
        }
    }

    /// 0x16ff8: solenoid press profile 0/1, EEPROM 0x2c.
    pub fn svc_g7_solenoid_profile(&mut self) {
        match self.svc_op() {
            Some(0) => {
                self.reply_begin(1);
                let v = self.motion.press_profile_sel;
                self.reply_number_end(5, v as i32);
            }
            Some(1) => {
                let v = self.read_int();
                let p = (v as i8).clamp(0, 1);
                self.motion.press_profile_sel = p;
                self.eeprom_write_byte(p as u8, 0x30002c);
            }
            _ => {}
        }
    }

    /// 0x17082: power-save idle minutes, EEPROM word 0x1a.
    pub fn svc_g10_power_save(&mut self) {
        match self.svc_op() {
            Some(0) => {
                self.reply_begin(1);
                let v = self.power.idle_limit;
                self.reply_number_end(5, v as i32);
            }
            Some(1) => {
                let v = self.read_int();
                self.power.idle_limit = v as u16;
                self.eeprom_write_word(v as i16, 0x30001a);
            }
            _ => {}
        }
    }

    /// 0x170e8: `g11,i`: 0..2 query force table word i (EEPROM 0x08+2i); 3..5 set word i-3
    /// and reload; 6..8 press the solenoid at that level; 9 lift.
    pub fn svc_g11_force_table(&mut self) {
        let Some(op) = self.svc_op() else { return };
        let i = op as i32;
        match op {
            0..=2 => {
                self.reply_begin(1);
                let v = self.eeprom_read_word(0x300008 + i * 2);
                self.reply_number_end(5, v as i32);
            }
            3..=5 => {
                let v = self.read_int();
                self.eeprom_write_word(v as i16, 0x300002 + i * 2);
                self.load_force_table();
                self.apply_pen_params();
            }
            6..=8 => {
                let v = self.eeprom_read_word(0x2ffffc + i * 2);
                self.solenoid_set(v);
            }
            9 => {
                self.solenoid_set(0);
            }
            _ => {}
        }
    }

    /// 0x171b2: reg-mark parameter, EEPROM 0x28.
    pub fn svc_g12_regmark_param(&mut self) {
        match self.svc_op() {
            Some(0) => {
                self.reply_begin(1);
                let v = self.eeprom_read_byte(0x300028);
                self.reply_number_end(5, v as i32);
            }
            Some(1) => {
                let v = self.read_int();
                self.eeprom_write_byte(v as u8, 0x300028);
                self.regmark_init();
            }
            _ => {}
        }
    }

    /// 0x17220: reg-mark nibbles, EEPROM 0x29 (reply low, high).
    pub fn svc_g13_regmark_nibbles(&mut self) {
        match self.svc_op() {
            Some(0) => {
                let lo = self.eeprom_read_byte(0x300029) & 0xf;
                let hi = self.eeprom_read_byte(0x300029) >> 4;
                self.reply_begin(1);
                self.reply_number_comma(5, lo as i32);
                self.reply_number_end(5, hi as i32);
            }
            Some(1) => {
                let lo = self.read_int();
                let hi = self.read_int();
                self.eeprom_write_byte((lo as u8 & 0xf) | (hi << 4) as u8, 0x300029);
                self.regmark_init();
            }
            _ => {}
        }
    }

    /// 0x172dc: mark-sensor offset words EEPROM 0x20/0x22.
    pub fn svc_g14_sensor_offset(&mut self) {
        match self.svc_op() {
            Some(0) => {
                let x = self.eeprom_read_word(0x300020);
                let y = self.eeprom_read_word(0x300022);
                self.reply_begin(1);
                self.reply_number_comma(5, x as i32);
                self.reply_number_end(5, y as i32);
            }
            Some(1) => {
                let x = self.read_int();
                let y = self.read_int();
                self.eeprom_write_word(x as i16, 0x300020);
                self.eeprom_write_word(y as i16, 0x300022);
                self.regmark_init();
            }
            _ => {}
        }
    }

    /// 0x17386: `g15,0` runs the reg-mark calibration.
    pub fn svc_g15_regmark_calibrate(&mut self) {
        if self.svc_op() == Some(0) {
            self.regmark_calibrate();
        }
    }

    /// 0x173b4: axis-correction test pattern (ROM 0x28F28: 9 records {x, y: i32, pen: i16}),
    /// each point passed through `distcorr_to_user`.
    pub fn axis_correction_pattern(&mut self) {
        let pat = rom::AXIS_PATTERN;
        let y0 = rom::be32(pat, 4) as i32;
        self.motion_line_wait(46000, y0, 0);
        for i in 0..9 {
            let o = i * 10;
            let mut p = [rom::be32(pat, o) as i32, rom::be32(pat, o + 4) as i32];
            self.distcorr_to_user(&mut p);
            let pen = rom::be16(pat, o + 8) as i16;
            self.queue_segment(p[0], p[1], pen);
        }
        let mut p = [2000, 2000];
        self.distcorr_to_user(&mut p);
        self.queue_segment(p[0], p[1], 0);
        let mut p = [42000, 32000];
        self.distcorr_to_user(&mut p);
        self.queue_segment(p[0], p[1], 1);
        self.motion_line_wait_set(0, 0, 0);
    }

    /// 0x174fc `i`: feed +8000 (40 mm) and back to Y 0, then make that the origin.
    pub fn svc_i_feed_test(&mut self) {
        let mut xy = [0i32; 2];
        self.motion_get_pos_wait(&mut xy);
        self.motion_line_wait(xy[0].wrapping_add(8000), xy[1], 0);
        self.motion_line_wait(xy[0].wrapping_add(8000), 0, 0);
        self.set_carriage_origin(0, 0);
    }

    /// 0x17556 `m`: endless burn-in.
    pub fn svc_m_burn_in(&mut self) {
        self.g.motion_test_mode = 1;
        loop {
            for _ in 0..10 {
                self.motion_line_wait(52000, 38000, 1);
                self.motion_line_wait(0, 0, 1);
            }
            for _ in 0..100 {
                self.tool_set(0);
                self.tool_set(1);
            }
        }
    }

    /// 0x175de: track-enhancing pass count, EEPROM 0x39.
    pub fn svc_g18_track_passes(&mut self) {
        match self.svc_op() {
            Some(0) => {
                self.reply_begin(1);
                let v = self.eeprom_read_byte(0x300039);
                self.reply_number_end(5, v as i32);
            }
            Some(1) => {
                let v = self.read_int();
                self.eeprom_write_byte(v as u8, 0x300039);
            }
            _ => {}
        }
    }

    /// 0x1799e `z`: raw access to ports and solenoid tables (jump table 0x28F82, ops 1..13).
    pub fn svc_z_port(&mut self) {
        let op = self.read_int() as u8;
        match op {
            1 => {
                let v = self.read_int() as u8;
                self.port_rmw(PORT_FF0E, v != 0, 0x02);
            }
            2 => {
                let v = self.read_int() as u8;
                self.port_rmw(PORT_FF0E, v != 0, 0x04);
            }
            3 => {
                let v = self.read_int() as u8;
                self.hal.write8(crate::power::DA_SOLENOID, v);
            }
            4 => {
                // press profile: speed 1..3, then five (ticks, level) pairs
                let mut spd = (self.read_int() as u8).wrapping_sub(1);
                if spd > 2 {
                    spd = 2;
                }
                // byte offsets profile * 0x3c + speed * 0x14 + step * 4 into 0xFFC2F0
                let sel = self.motion.press_profile_sel as i32;
                for i in 0..5usize {
                    let t = self.read_int() as i16;
                    let v = self.read_int() as u16;
                    if let Some(st) = usize::try_from(sel)
                        .ok()
                        .and_then(|p| self.motion.press_profiles.get_mut(p))
                        .map(|p| &mut p[spd as usize][i])
                    {
                        st.ticks = t;
                        st.pad = (v >> 8) as u8;
                        st.da = v as u8;
                    }
                    // TODO: with press_profile_sel outside 0..1 the original writes past the
                    // table; those stores are dropped here.
                }
            }
            5 => {
                for i in 0..5 {
                    let t = self.read_int() as i16;
                    let v = self.read_int() as u16;
                    let st = &mut self.motion.lift_profile[i];
                    st.ticks = t;
                    st.pad = (v >> 8) as u8;
                    st.da = v as u8;
                }
            }
            6 => {
                self.motion.solenoid_press_settle = self.read_int() as i16;
                let v = self.motion.solenoid_press_settle;
                self.eeprom_write_word(v, 0x30002e);
            }
            7 => {
                self.motion.solenoid_lift_settle = self.read_int() as i16;
                let v = self.motion.solenoid_lift_settle;
                self.eeprom_write_word(v, 0x300032);
            }
            8 => {
                self.motion.solenoid_prelift_delay = self.read_int() as i16;
                let v = self.motion.solenoid_prelift_delay;
                self.eeprom_write_word(v, 0x300030);
            }
            9..=11 => {
                let k = (op - 9) as usize;
                for i in 0..0x18 {
                    self.motion.dir_force_trim[k * 0x18 + i] = self.read_int() as i8;
                }
            }
            12 => {
                // 0xFFC386.. = media_force_pct[1..14]
                for i in 0..13 {
                    self.motion.media_force_pct[1 + i] = self.read_int() as i8;
                }
            }
            13 => {
                self.reply_begin(1);
                let (a, b) = (self.motion.da_last_level, self.motion.da_last_force); // 0xffb126, 0xffb124
                self.reply_number_comma(5, a as i32);
                self.reply_number_end(5, b as i32);
            }
            _ => {}
        }
    }

    /// 0x19758 `c`: X backlash.
    pub fn svc_c_motion_param(&mut self) {
        self.motion.backlash_x = self.read_int() as i16;
    }

    /// 0x19764 `h`: new start speed, then falls into `motion_build_profile` (0x19780) with the
    /// current up/down speeds.
    pub fn svc_h_speed_profile(&mut self) -> i32 {
        self.motion.start_speed = self.read_int() as i16;
        let speeds =
            (self.motion.speed_up as u16 as u32) << 16 | self.motion.speed_down as u16 as u32;
        self.motion_build_profile(speeds)
    }

    /// 0x1d698: `op 0,v` sets, `op 1` queries the X backlash (no caller in 2.30).
    pub fn svc_param_b620(&mut self) {
        match self.svc_op() {
            Some(0) => {
                self.motion.backlash_x = self.read_int() as i16;
            }
            Some(1) => {
                self.reply_begin(1);
                let v = self.motion.backlash_x;
                self.reply_number_end(5, v as i32);
            }
            _ => {}
        }
    }
}

/// 0x1631a: compare the magnitudes of two sign-magnitude 64-bit numbers (hi:lo), as the
/// original negates each 64-bit value when its high word is negative. Returns 1, 0 or -1.
fn cmp64_magnitude(ahi: i32, alo: i32, bhi: i32, blo: i32) -> i32 {
    let mag = |hi: i32, lo: i32| -> u64 {
        let v = (hi as u32 as u64) << 32 | lo as u32 as u64;
        if hi < 0 {
            v.wrapping_neg()
        } else {
            v
        }
    };
    let (a, b) = (mag(ahi, alo), mag(bhi, blo));
    if a > b {
        1
    } else if a < b {
        -1
    } else {
        0
    }
}
