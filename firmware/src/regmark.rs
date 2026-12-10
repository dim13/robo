//! Registration marks: sensor, scans, TB commands, calibration, transform (regmark.c).
//!
//! 1. mark-sensor driver (LED, digital pot, A/D, adaptive edge filter)
//! 2. scan primitives (one axis, diagonal, bar-centre locate)
//! 3. mark search (manual TB2x / automatic TB12x, mark types 1 and 2)
//! 4. geometry (corners from bar samples, rotation/skew/scale transform)
//! 5. use of the transform in the device pipeline (area clip, rotate)
//! 6. TB command handlers, TB70 calibration, service a/n/t sensor tests
//!
//! Units: all positions are internal device units, 1 unit = 0.005 mm (200 units = 1 mm).
//! `regmark_length` is in whole mm. The firmware does every floating-point step through the
//! soft-float runtime; it is written here as native `f64` arithmetic, `(long)` conversions
//! truncate.

#![allow(clippy::too_many_arguments)]

use crate::{Cc100, Hal, Pt};

/* ---- hardware ---- */

/// MSTPCR high byte (module stop). Bit 1 (MSTP9) is cleared by `sensor_init`: takes the A/D
/// converter out of module-stop.
const MSTPCRH: u32 = 0xfffde8;
/// Port data register: bit 1 data, bit 2 clock, bit 3 /CS of the LED-gain digital pot.
/// (Bit 5.. are the EEPROM microwire lines; always read-modify-write.)
const POT_PORT: u32 = 0xffff00;
/// Port data register, bit 4: sensor LED (1 = on).
const LED_PORT: u32 = 0xffff06;
/// Port data register, bit 3: front-panel LED (active low).
const STAT_LED: u32 = 0xffff09;
/// A/D data register A (channel AN0), 10-bit result left-aligned: high byte.
const ADDRAH: u32 = 0xffff90;
/// A/D data register A, low byte (bits 7..6 = result bits 1..0).
const ADDRAL: u32 = 0xffff91;
/// A/D control/status: 0x20 = start single conversion, 0x30 = start continuous scan (AN0),
/// 0 = stop. Bit 7 (ADF) = conversion end.
const ADCSR: u32 = 0xffff98;
/// A/D control register; the firmware always writes 0x37.
const ADCR: u32 = 0xffff99;

const LED_BIT: u8 = 0x10;

/* ---- regmark_cfg (0xffc100, 16 bit; byte 0xffc100 is bits 15..8) ---- */

/// bit15: build transform after search (TB99 / TB0)
const CFG_ENABLE: u8 = 0x80;
/// bit14: TB55, scale to nominal mark distance
const CFG_SCALE: u8 = 0x40;
/// bits13..12: 1 = 2 marks (TB22/122), 2 = 3 marks (TB23/123)
const CFG_SEARCH_MASK: u8 = 0x30;
const CFG_SEARCH_2MARK: u8 = 0x10;
/// bits11..10: mark type 1 (TB52,1) or 2 (default)
const CFG_TYPE_MASK: u8 = 0x0c;
const CFG_TYPE1: u8 = 0x04;
const CFG_TYPE2: u8 = 0x08;

/* ---- ROM constants ---- */

/// ROM 0x265ba
const D_ONE: f64 = 1.0;
/// ROM 0x265c2
const D_MINUS_ONE: f64 = -1.0;
/// ROM 0x265ca
const D_ZERO: f64 = 0.0;
/// ROM 0x265d2: |slope| limit between marks (5 deg); ROM 0x265da holds the negative
const TAN5: f64 = 0.087488663;
/// ROM 0x265e2: 2.14 fixed point
const FX14: f64 = 16384.0;
/// ROM 0x265f2
const SCALE_MIN: f64 = 0.6667;
/// ROM 0x265fa
const SCALE_MAX: f64 = 2.0;
/// ROM 0x26602: 3 mm added to the measured distance
const AREA_PAD: f64 = 600.0;

/// Number of entries of the edge-filter ring (0xffc12e..0xffc209).
const RING_LEN: usize = 110;

/// `sensor_trace` (RAM 0xffcf00) lies inside the work buffer: byte offset into `workbuf`.
const SENSOR_TRACE_OFF: usize = 0xffcf00 - crate::WORKBUF_ADDR as usize;

/// RAM private to this subsystem (globals not in `Globals`). All of it is BSS (zero at reset).
pub struct State {
    /// 0xffb08a 2.14 fixed copy of `rm_yx`
    pub rm_yx_fx: i16,
    /// 0xffb08c
    pub rm_xx_fx: i16,
    /// 0xffb08e
    pub rm_yy_fx: i16,
    /// 0xffb090
    pub rm_xy_fx: i16,
    /// 0xffb0a2 2.14 fixed scale, 0x4000 = 1.0
    pub rm_sx_fx: i16,
    /// 0xffb0a4
    pub rm_sy_fx: i16,
    /// 0xffb0a6 cleared with the transform, otherwise unused
    pub rm_unk_a6: i32,
    /// 0xffb0ac cleared with the transform, never set
    pub rm_flag_ac: u8,
    /// 0xffb0ae corners: mark1 x,y; mark2 x,y; mark3 x,y
    pub regmark_marks: [i32; 6],
    /// 0xffb3bc bar-centre samples P0..P5, see `regmark_find_type1/2`
    pub regmark_samples: [Pt; 6],
    /// 0xffb3ec type-1 start offset to mark 2
    pub span_x1: i32,
    /// 0xffb3f0 type-1 start offset to mark 3
    pub span_y1: i32,
    /// 0xffb3f4 type-2 start offset to mark 2
    pub span_x2: i32,
    /// 0xffb3f8 type-2 start offset to mark 3
    pub span_y2: i32,
    /// 0xffc102 TB54 x
    pub regmark_offset_x: i32,
    /// 0xffc106 TB54 y
    pub regmark_offset_y: i32,
    /// 0xffc112 nominal mark1->mark2 distance (TB2x/12x x)
    pub regmark_dist_x: i32,
    /// 0xffc116 nominal mark1->mark3 distance (TB2x/12x y)
    pub regmark_dist_y: i32,
    /// 0xffc12a
    pub sensor_filter_sum: i32,
    /// 0xffc12e..0xffc209
    pub sensor_ring: [i16; RING_LEN],
    /// 0xffc20a (index into `sensor_ring`)
    pub sensor_ring_tail: usize,
    /// 0xffc20e
    pub sensor_ring_head: usize,
    /// 0xffc212
    pub sensor_ring_mid: usize,
    /// 0xffc21a feed origin + 1100 mm
    pub scan_limit_xmax: i32,
    /// 0xffc21e position where the current scan started
    pub scan_start: i32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            rm_yx_fx: Default::default(),
            rm_xx_fx: Default::default(),
            rm_yy_fx: Default::default(),
            rm_xy_fx: Default::default(),
            rm_sx_fx: Default::default(),
            rm_sy_fx: Default::default(),
            rm_unk_a6: Default::default(),
            rm_flag_ac: Default::default(),
            regmark_marks: Default::default(),
            regmark_samples: Default::default(),
            span_x1: Default::default(),
            span_y1: Default::default(),
            span_x2: Default::default(),
            span_y2: Default::default(),
            regmark_offset_x: Default::default(),
            regmark_offset_y: Default::default(),
            regmark_dist_x: Default::default(),
            regmark_dist_y: Default::default(),
            sensor_filter_sum: Default::default(),
            sensor_ring: [0; RING_LEN],
            sensor_ring_tail: Default::default(),
            sensor_ring_head: Default::default(),
            sensor_ring_mid: Default::default(),
            scan_limit_xmax: Default::default(),
            scan_start: Default::default(),
        }
    }
}

impl<H: Hal> Cc100<H> {
    /* =====================================================================
     * Small helpers
     * ===================================================================== */

    /// `dev_pos` (0xffb54c, current position in device logical coords). It is owned by the
    /// pipeline (`device_to_logical` 0x18ae0 / `apply_orientation` 0x1c9c0 write it).
    fn rm_dev_pos(&self) -> Pt {
        Pt {
            x: self.g.dev_pos_x,
            y: self.g.dev_pos_y,
        }
    }

    /// High byte of `regmark_cfg` (bits 15..8).
    fn cfg_hi(&self) -> u8 {
        ((self.g.regmark_cfg as u16) >> 8) as u8
    }

    fn set_cfg_hi(&mut self, v: u8) {
        self.g.regmark_cfg = (((v as u16) << 8) | (self.g.regmark_cfg as u16 & 0x00ff)) as i16;
    }

    fn reg_set8(&mut self, addr: u32, bits: u8) {
        let v = self.hal.read8(addr);
        self.hal.write8(addr, v | bits);
    }

    fn reg_clr8(&mut self, addr: u32, bits: u8) {
        let v = self.hal.read8(addr);
        self.hal.write8(addr, v & !bits);
    }

    /// `ADC_VALUE()`: 10-bit result of AN0, 0..1023 (high byte read first).
    fn adc_value(&mut self) -> u16 {
        let h = self.hal.read8(ADDRAH) as u16;
        let l = self.hal.read8(ADDRAL) as u16;
        ((h << 8) | l) >> 6
    }

    fn get_pos(&mut self) -> Pt {
        let mut xy = [0i32; 2];
        self.motion_get_pos(&mut xy);
        Pt { x: xy[0], y: xy[1] }
    }

    fn get_pos_wait(&mut self) -> Pt {
        let mut xy = [0i32; 2];
        self.motion_get_pos_wait(&mut xy);
        Pt { x: xy[0], y: xy[1] }
    }

    fn trace_put(&mut self, idx: usize, v: i16) {
        let o = SENSOR_TRACE_OFF + idx * 2;
        if o + 1 < self.workbuf.len() {
            self.workbuf[o..o + 2].copy_from_slice(&v.to_be_bytes());
        }
    }

    fn trace_get(&self, idx: usize) -> i16 {
        let o = SENSOR_TRACE_OFF + idx * 2;
        if o + 1 < self.workbuf.len() {
            i16::from_be_bytes([self.workbuf[o], self.workbuf[o + 1]])
        } else {
            0
        }
    }

    /* =====================================================================
     * 1. Sensor hardware
     *
     * Reflective sensor: LED on port 0xffff06 bit 4, photo signal on A/D channel 0. The LED
     * drive (gain) is a 10-bit serial digital pot clocked on 0xffff00 (bit 1 data, bit 2
     * clock, bit 3 /CS). Paper reads high, a printed mark reads low; an edge is "value fell
     * below a threshold".
     * ===================================================================== */

    /// 0x2078a
    pub fn sensor_on(&mut self) {
        self.reg_set8(LED_PORT, LED_BIT);
        self.hal.write8(ADCR, 0x37);
        self.hal.write8(ADCSR, 0x30); // continuous conversion
        self.delay_ticks(30); // let the LED settle
    }

    /// 0x207bc
    pub fn sensor_off(&mut self) {
        self.hal.write8(ADCSR, 0);
        self.reg_clr8(LED_PORT, LED_BIT);
    }

    /// 0x219a0: shift the top `nbits` of `bits` out MSB first.
    fn sensor_pot_shift(&mut self, nbits: u16, mut bits: u16) {
        self.reg_clr8(POT_PORT, 0x08); // /CS low
        for _ in 0..nbits {
            if bits & 0x8000 != 0 {
                self.reg_set8(POT_PORT, 0x02);
            } else {
                self.reg_clr8(POT_PORT, 0x02);
            }
            bits <<= 1;
            self.reg_set8(POT_PORT, 0x04); // clock pulse
            self.reg_clr8(POT_PORT, 0x06);
        }
        self.reg_set8(POT_PORT, 0x08); // /CS high, latch
    }

    /// 0x219fa: set the LED gain, level 0..255.
    pub fn sensor_pot_set_level(&mut self, level: i16) {
        // 8 data bits + 2 trailing bits
        self.sensor_pot_shift(10, ((level as u16) << 6) & 0x3fc0);
        self.delay_ticks(10);
    }

    /// 0x2195c
    pub fn sensor_init(&mut self) {
        self.reg_clr8(MSTPCRH, 0x02); // A/D converter out of module stop
        let v = self.hal.read8(POT_PORT);
        self.hal.write8(POT_PORT, (v & 0xf9) | 0x08); // /CS high, clock and data low
        let level = self.eeprom_read_byte(0x300019); // gain found by auto-calibration
        self.sensor_pot_set_level(level as i16);
        self.g.sensor_threshold = 0x200; // 50 % of full scale
        self.reg_clr8(LED_PORT, LED_BIT);
    }

    /// 0x21a26 (service g16): raise the LED gain from 0 until a single A/D conversion exceeds
    /// `sensor_threshold`; store the level in EEPROM 0x19. Run with the sensor over blank
    /// paper.
    pub fn sensor_autocal_gain(&mut self, blink_forever: i16) -> i16 {
        let mut level: i16 = 0;

        self.reg_set8(LED_PORT, LED_BIT);
        self.hal.write8(ADCSR, 0);
        self.hal.write8(ADCR, 0x37);
        self.sensor_pot_set_level(level);
        loop {
            self.hal.write8(ADCSR, 0x20); // single conversion
            while self.hal.read8(ADCSR) & 0x80 == 0 {
                self.idle();
            }
            let v = self.adc_value();
            self.hal.write8(ADCSR, 0);
            if v > self.g.sensor_threshold as u16 {
                break;
            }
            level = level.wrapping_add(1);
            self.sensor_pot_set_level(level);
            if level == 0xff {
                break;
            }
        }
        self.eeprom_write_byte(level as u8, 0x300019);
        if blink_forever == 0 {
            return level;
        }
        loop {
            // service: show "done"
            self.delay_ticks(500);
            self.reg_clr8(STAT_LED, 0x08);
            self.delay_ticks(500);
            self.reg_set8(STAT_LED, 0x08);
        }
    }

    /// 0x21af8 (service n): threshold in percent of full scale.
    pub fn svc_n_threshold(&mut self) {
        let pct = self.read_int() as u32;
        self.g.sensor_threshold = (pct.wrapping_mul(1024) / 100) as i16;
    }

    /// 0x21c40: reply the current A/D value (%5d).
    pub fn sensor_reply_adc(&mut self) {
        self.hal.write8(ADCR, 0x37);
        self.hal.write8(ADCSR, 0);
        let v = self.adc_value();
        self.reply_begin(1);
        self.reply_number_end(5, v as i32);
    }

    /// 0x21cb6 (service t0)
    pub fn sensor_measure_reply(&mut self) {
        self.reg_set8(LED_PORT, LED_BIT);
        self.delay_ticks(50);
        self.sensor_reply_adc();
        self.reg_clr8(LED_PORT, LED_BIT);
    }

    /// 0x21b22 (service a)
    pub fn svc_a(&mut self) {
        match self.read_int() {
            0 => self.reg_set8(LED_PORT, LED_BIT), // LED on
            1 => {
                // set gain
                let l = self.read_int() as i16;
                self.sensor_pot_set_level(l);
            }
            2 => self.sensor_reply_adc(),
            3 => {
                for _ in 1u16..100 {
                    self.sensor_reply_adc();
                }
            }
            _ => {}
        }
    }

    /*
     * Adaptive edge filter, 0x207d0 / 0x208d0.
     *
     * A ring of 110 samples is pre-filled with the baseline (paper) reading. Each step writes
     * the new sample at `head`, which runs N = min(1000 / sensor_scan_speed, 105) entries
     * ahead of `tail`; `sum` is the sum of the 16 samples between `tail` and `mid`. So sum/16
     * is the average of the samples taken ~N steps ago, i.e. a few mm behind the sensor. The
     * step returns gain/10 of that average: the live sample must drop below e.g. 70 % (gain
     * nibble 7) of what the paper looked like just before.
     */

    /// 0x207d0
    fn sensor_filter_init(&mut self) {
        self.wait_motion_done();
        self.g.sensor_baseline = self.adc_value() as i16;
        let b = self.g.sensor_baseline;
        self.regmark.sensor_ring = [b; RING_LEN];
        self.regmark.sensor_ring_tail = 0;
        // 1000 / speed as a long division (speed 0 would trap on the H8S)
        let speed = self.g.sensor_scan_speed as i32;
        let mut n = if speed != 0 {
            (1000 / speed) as i16
        } else {
            105
        };
        if n > 0x69 {
            n = 0x69;
        }
        // the original only clamps the top; keep the index in the ring
        self.regmark.sensor_ring_head = (n as i32).rem_euclid(RING_LEN as i32) as usize;
        self.regmark.sensor_ring_mid = 16;
        self.regmark.sensor_filter_sum = (b as u16).wrapping_mul(16) as i32;
    }

    /// 0x208d0
    fn sensor_filter_step(&mut self, axis: u8, sample: u16) -> u16 {
        let gain = if axis == 0 {
            self.g.sensor_gain_x
        } else {
            self.g.sensor_gain_y
        };
        let r = &mut self.regmark;

        r.sensor_ring[r.sensor_ring_head] = sample as i16;
        r.sensor_ring_head += 1;
        if r.sensor_ring_head >= RING_LEN {
            r.sensor_ring_head = 0;
        }
        r.sensor_filter_sum = r
            .sensor_filter_sum
            .wrapping_sub(r.sensor_ring[r.sensor_ring_tail] as u16 as i32);
        r.sensor_ring_tail += 1;
        if r.sensor_ring_tail >= RING_LEN {
            r.sensor_ring_tail = 0;
        }
        r.sensor_filter_sum = r
            .sensor_filter_sum
            .wrapping_add(r.sensor_ring[r.sensor_ring_mid] as u16 as i32);
        r.sensor_ring_mid += 1;
        if r.sensor_ring_mid >= RING_LEN {
            r.sensor_ring_mid = 0;
        }
        (((gain as i32).wrapping_mul(r.sensor_filter_sum) as u32 / 10) >> 4) as u16
    }

    /* =====================================================================
     * 2. Scan primitives
     *
     * The scans drive the motors directly (motor_run_continuous) and ramp the speed by one
     * step per sample: v = (vx, vy), inc = (ix, iy). Stopping is done by flipping the
     * increments (scan_record_edge) and letting the loop ramp the speed back to zero. While
     * regmark_scan_mode is set, every ordinary move is offset by scan_off_x/y so that
     * positions refer to the sensor instead of the knife (motion_line 0x1d4aa).
     * ===================================================================== */

    /// 0x20a08: remember where the edge was and start decelerating.
    /// `v` is { vx, vy, ix, iy }.
    fn scan_record_edge(edge: &mut Pt, pos: &Pt, v: &mut [i16; 4]) {
        *edge = *pos;
        v[2] = v[2].wrapping_neg();
        v[3] = v[3].wrapping_neg();
        v[0] = v[0].wrapping_add(v[2]);
        v[1] = v[1].wrapping_add(v[3]);
    }

    /// 0x20a90: travel limits during a filtered scan. `wide` (set by the TB70 calibration)
    /// limits the scan to +-10000 (50 mm) around its start; otherwise X may run back to the
    /// sensor offset and forward to 1100 mm past the feed origin, Y between 4 mm and 200 mm
    /// of the sensor range.
    ///
    /// As in the original, the `wide` checks do not test `*fail` first, and in wide Y both
    /// tests may fire in the same call (flipping the increments twice).
    fn scan_check_limits(
        &mut self,
        axis: u8,
        wide: u8,
        speed: i16,
        edge: &mut Pt,
        v: &mut [i16; 4],
        fail: &mut u8,
    ) {
        let p = self.get_pos();
        let bias = self.g.motor_y_bias;
        let off_y = self.g.scan_off_y;
        let start = self.regmark.scan_start;

        if axis == 0 {
            if wide == 0 {
                let out = if speed <= 0 {
                    p.x < self.g.scan_off_x
                } else {
                    p.x > self.regmark.scan_limit_xmax
                };
                if out && *fail == 0 {
                    Self::scan_record_edge(edge, &p, v);
                    *fail = 1;
                }
            } else if speed <= 0 {
                if p.x < start.wrapping_sub(10000) {
                    Self::scan_record_edge(edge, &p, v);
                    *fail = 1;
                }
            } else if p.x > start.wrapping_add(10000) {
                Self::scan_record_edge(edge, &p, v);
                *fail = 1;
            }
        } else if wide == 0 {
            let out = if speed <= 0 {
                p.y.wrapping_add(bias) < off_y.wrapping_add(800)
            } else {
                p.y.wrapping_add(bias) > off_y.wrapping_add(40000)
            };
            if out && *fail == 0 {
                Self::scan_record_edge(edge, &p, v);
                *fail = 1;
            }
        } else if speed <= 0 {
            if p.y < start.wrapping_sub(10000) {
                Self::scan_record_edge(edge, &p, v);
                *fail = 1;
            }
            if p.y.wrapping_add(bias) < off_y.wrapping_add(800) {
                Self::scan_record_edge(edge, &p, v);
                *fail = 1;
            }
        } else {
            if p.y > start.wrapping_add(10000) {
                Self::scan_record_edge(edge, &p, v);
                *fail = 1;
            }
            if p.y > self.g.travel_max_y {
                Self::scan_record_edge(edge, &p, v);
                *fail = 1;
            }
        }
    }

    /// Common tail of the scans: convert the motor position of the edge into device logical
    /// coords (`dev_pos`), then restore the real position.
    fn scan_edge_to_logical(&mut self, edge: Pt) -> Pt {
        let saved = self.get_pos_wait();
        self.g.motor_target_x = edge.x;
        self.g.motor_target_y = edge.y;
        self.sync_device_pos();
        let e = self.rm_dev_pos();
        self.g.motor_target_x = saved.x;
        self.g.motor_target_y = saved.y;
        self.sync_device_pos();
        e
    }

    /// 0x20d6a: run one axis until the sensor sees a mark edge.
    ///
    /// * `axis`      0 = X, 1 = Y (motor axes)
    /// * `filtered`  1: adaptive threshold + travel limits (coarse "find" scan);
    ///   0: fixed threshold baseline*gain/10, at most 4000 units (20 mm)
    /// * `speed`     signed target speed (motor_run_continuous units)
    /// * `fail`      set when no edge was found (limit, window, ESC-cancel)
    /// * `edge_out`  position (device logical coords) where the edge was seen
    /// * `wide`      passed to scan_check_limits
    fn sensor_scan_axis(
        &mut self,
        axis: u8,
        filtered: u8,
        speed: i16,
        fail: &mut u8,
        edge_out: &mut Pt,
        wide: u8,
    ) {
        let mut v: [i16; 4] = [0; 4]; // vx, vy, ix, iy
        let dir: i16 = if speed > 0 { 1 } else { -1 };
        let vmax: i16 = speed.wrapping_abs();
        let mut found = false;
        let mut edge = Pt::default();
        let window_end: i32;
        let mut thr: u16;

        self.sensor_on();
        self.sensor_filter_init();
        *fail = 0;
        let start = self.get_pos();
        if axis == 0 {
            thr = (self.g.sensor_baseline.wrapping_mul(self.g.sensor_gain_x) as u16) / 10;
            v[2] = dir;
            window_end = start
                .x
                .wrapping_add(dir.wrapping_mul(4000) as i32)
                .wrapping_mul(dir as i32);
            self.regmark.scan_limit_xmax = self.g.regmark_feed_origin.wrapping_add(220000);
            self.regmark.scan_start = start.x;
        } else {
            thr = (self.g.sensor_baseline.wrapping_mul(self.g.sensor_gain_y) as u16) / 10;
            v[3] = dir;
            window_end = start
                .y
                .wrapping_add(dir.wrapping_mul(4000) as i32)
                .wrapping_mul(dir as i32);
            self.regmark.scan_start = start.y;
        }

        loop {
            // the scan polls as fast as the CPU runs; let the motor interrupts move
            self.idle();
            if v[0].wrapping_abs() < vmax {
                v[0] = v[0].wrapping_add(v[2]);
            }
            if v[1].wrapping_abs() < vmax {
                v[1] = v[1].wrapping_add(v[3]);
            }
            let adc = self.adc_value();
            if filtered != 0 {
                thr = self.sensor_filter_step(axis, adc);
                if *fail == 0 && !found {
                    self.scan_check_limits(axis, wide, speed, &mut edge, &mut v, fail);
                }
            } else {
                let p = self.get_pos();
                let c = if axis == 0 { p.x } else { p.y };
                if c.wrapping_mul(dir as i32) > window_end && *fail == 0 && !found {
                    Self::scan_record_edge(&mut edge, &p, &mut v);
                    *fail = 1;
                }
            }
            if self.g.cancel_request != 0 && !found && *fail == 0 {
                let p = self.get_pos();
                Self::scan_record_edge(&mut edge, &p, &mut v);
                *fail = 1;
            }
            if adc < thr && !found && *fail == 0 {
                let p = self.get_pos();
                Self::scan_record_edge(&mut edge, &p, &mut v);
                found = true;
            }
            self.motor_run_continuous(1, v[0], v[1]);
            if v[0] == 0 && v[1] == 0 {
                break;
            }
        }
        self.motor_run_continuous(1, 0, 0);
        self.sensor_off();
        self.wait_motion_done();
        *edge_out = self.scan_edge_to_logical(edge);
    }

    /// 0x21620: diagonal scan for the automatic first-mark search. Both motors run at the
    /// same speed. Portrait: speed > 0 runs (-X, +Y), speed <= 0 runs (+X, -Y). Landscape:
    /// (+X, +Y) / (-X, -Y). Fails when the sensor leaves the travel range; always uses the
    /// adaptive threshold.
    fn sensor_scan_diag(&mut self, axis_swap: u8, speed: i16, fail: &mut u8, edge_out: &mut Pt) {
        let mut v: [i16; 4] = [0; 4];
        let vmax: i16 = speed.wrapping_abs();
        let mut found = false;
        let mut edge = Pt::default();

        self.sensor_on();
        self.sensor_filter_init();
        *fail = 0;
        if axis_swap == 0 {
            v[2] = if speed > 0 { -1 } else { 1 };
            v[3] = if speed > 0 { 1 } else { -1 };
        } else {
            v[2] = if speed > 0 { 1 } else { -1 };
            v[3] = v[2];
        }
        loop {
            self.idle();
            if v[0].wrapping_abs() < vmax {
                v[0] = v[0].wrapping_add(v[2]);
            }
            if v[1].wrapping_abs() < vmax {
                v[1] = v[1].wrapping_add(v[3]);
            }
            let adc = self.adc_value();
            let thr = self.sensor_filter_step(0, adc);
            if *fail == 0 && !found {
                let mut p = self.get_pos();
                p.x = p.x.wrapping_sub(self.g.scan_off_x);
                p.y = p.y.wrapping_sub(self.g.scan_off_y);
                // both tests may fire in one pass, as in the original
                if p.x < -9 || p.y < -9 {
                    Self::scan_record_edge(&mut edge, &p, &mut v);
                    *fail = 1;
                }
                if p.x > self.g.travel_max_x.wrapping_add(10)
                    || p.y > self.g.travel_max_y.wrapping_add(10)
                {
                    Self::scan_record_edge(&mut edge, &p, &mut v);
                    *fail = 1;
                }
            }
            if self.g.cancel_request != 0 && !found && *fail == 0 {
                let p = self.get_pos();
                Self::scan_record_edge(&mut edge, &p, &mut v);
                *fail = 1;
            }
            if adc < thr && !found && *fail == 0 {
                let p = self.get_pos();
                Self::scan_record_edge(&mut edge, &p, &mut v);
                found = true;
            }
            self.motor_run_continuous(1, v[0], v[1]);
            if v[0] == 0 && v[1] == 0 {
                break;
            }
        }
        self.motor_run_continuous(1, 0, 0);
        self.sensor_off();
        self.wait_motion_done();
        *edge_out = self.scan_edge_to_logical(edge);
    }

    /// 0x2114c: find the centre line of a mark bar that crosses the logical X axis ahead of
    /// the sensor (dir = +1 or -1).
    ///
    /// 1. fast filtered scan in `dir` until the bar is hit (edge E1);
    /// 2. back off to E1 - dir*400 (2 mm), slow precise scan forward: E2;
    /// 3. go to E1 + dir*600 (3 mm, past the bar), slow scan back: E3;
    /// 4. centre = (E2 + E3) / 2, written to *out. regmark_result = fail.
    ///
    /// In landscape the logical X axis is motor Y and runs negative. `wide` is 1 only for the
    /// TB70 calibration (+-50 mm window).
    fn regmark_locate_x(&mut self, dir: i8, wide: u8, out: &mut Pt) {
        let axis: u8 = if self.g.landscape != 0 { 1 } else { 0 };
        let sign: i16 = if self.g.landscape != 0 { -1 } else { 1 };
        let dir16 = dir as i16;
        let mut fail = 0u8;
        let mut e1 = Pt::default();
        // the original leaves e2 uninitialised on early failure (callers ignore *out then)
        let mut e2 = Pt::default();
        let mut e3 = Pt::default();

        self.g.cancel_request = 0;
        self.wait_motion_done();
        self.sync_device_pos();
        let start = self.rm_dev_pos();

        let speed = dir16
            .wrapping_mul(self.g.sensor_scan_speed)
            .wrapping_mul(sign);
        self.sensor_scan_axis(axis, 1, speed, &mut fail, &mut e1, wide);
        self.g.regmark_result = fail;
        if fail != 0 {
            *out = e2;
            return;
        }
        self.move_clamped_wait(
            e1.x.wrapping_sub(dir16.wrapping_mul(400) as i32),
            start.y,
            0,
        );
        self.wait_motion_done();
        self.sensor_scan_axis(axis, 0, dir16.wrapping_mul(sign), &mut fail, &mut e2, wide);
        self.g.regmark_result = fail;
        if fail != 0 {
            *out = e2;
            return;
        }
        self.move_clamped_wait(
            e1.x.wrapping_add(dir16.wrapping_mul(600) as i32),
            start.y,
            0,
        );
        self.wait_motion_done();
        self.sensor_scan_axis(
            axis,
            0,
            dir16.wrapping_mul(sign).wrapping_neg(),
            &mut fail,
            &mut e3,
            wide,
        );
        self.g.regmark_result = fail;
        if fail != 0 {
            *out = e2;
            return;
        }
        out.x = e2.x.wrapping_add(e3.x) / 2;
        out.y = e2.y.wrapping_add(e3.y) / 2;
    }

    /// 0x2135c: same for a bar crossing the logical Y axis.
    fn regmark_locate_y(&mut self, dir: i8, wide: u8, out: &mut Pt) {
        let axis: u8 = if self.g.landscape != 0 { 0 } else { 1 };
        let dir16 = dir as i16;
        let mut fail = 0u8;
        let mut e1 = Pt::default();
        // the original leaves e2 uninitialised on early failure (callers ignore *out then)
        let mut e2 = Pt::default();
        let mut e3 = Pt::default();

        self.g.cancel_request = 0;
        self.wait_motion_done();
        self.sync_device_pos();
        let start = self.rm_dev_pos();

        let speed = dir16.wrapping_mul(self.g.sensor_scan_speed);
        self.sensor_scan_axis(axis, 1, speed, &mut fail, &mut e1, wide);
        self.g.regmark_result = fail;
        if fail != 0 {
            *out = e2;
            return;
        }
        self.move_clamped_wait(
            start.x,
            e1.y.wrapping_sub(dir16.wrapping_mul(400) as i32),
            0,
        );
        self.wait_motion_done();
        self.sensor_scan_axis(axis, 0, dir16, &mut fail, &mut e2, wide);
        self.g.regmark_result = fail;
        if fail != 0 {
            *out = e2;
            return;
        }
        self.move_clamped_wait(
            start.x,
            e1.y.wrapping_add(dir16.wrapping_mul(600) as i32),
            0,
        );
        self.wait_motion_done();
        self.sensor_scan_axis(axis, 0, dir16.wrapping_neg(), &mut fail, &mut e3, wide);
        self.g.regmark_result = fail;
        if fail != 0 {
            *out = e2;
            return;
        }
        out.x = e2.x.wrapping_add(e3.x) / 2;
        out.y = e2.y.wrapping_add(e3.y) / 2;
    }

    /// 0x21546: move (pen up/down) to a logical position, clamping Y to the machine range,
    /// and wait. Returns 1 if Y had to be clamped -- the searches treat that as "mark outside
    /// the reachable area".
    pub fn move_clamped_wait(&mut self, x: i32, y: i32, pen: i16) -> i16 {
        let mut p = [0i32; 2];
        let mut clamped = 0i16;

        self.apply_orientation(x, y, &mut p);
        if p[1] < self.g.mach_ymin {
            p[1] = self.g.mach_ymin;
            clamped = 1;
        }
        if p[1] > self.g.mach_ymax {
            p[1] = self.g.mach_ymax;
            clamped = 1;
        }
        self.distcorr_to_user(&mut p);
        self.g.move_last_x = p[0];
        self.g.move_last_y = p[1];
        self.queue_segment(p[0], p[1], pen);
        self.pen_return_to_saved();
        self.motion_drain();
        self.wait_motion_done();
        clamped
    }

    /* =====================================================================
     * 3. Mark search
     *
     * A mark is an "L" of two bars, each regmark_length mm long (TB51, 5..20, default 10).
     * Every bar is sampled once with locate_x / locate_y; the sample is a point on the bar's
     * centre line.
     *
     *   P0 Y-bar of mark 1      P1 X-bar of mark 1
     *   P2 Y-bar of mark 2      P3 X-bar of mark 2      (mark 2 along +X)
     *   P4 X-bar of mark 3      P5 Y-bar of mark 3      (mark 3 along +Y, 3-mark only)
     *
     * ("Y-bar" = bar parallel to Y, found by scanning along X.)
     * ===================================================================== */

    /// Arm length in units (`regmark_length * 200`).
    fn rm_len(&self) -> i32 {
        (self.g.regmark_length as i8 as i32).wrapping_mul(200)
    }

    /// 0x15a1a: where to start looking for marks 2/3 relative to mark 1. If a nominal
    /// distance d was given (TB23,d,...) start 10 mm short of it; otherwise scan from right
    /// next to mark 1 until the next bar.
    pub fn regmark_compute_spans(&mut self) {
        let len = self.rm_len();
        let r = &mut self.regmark;

        let dx = r.regmark_dist_x.wrapping_sub(2000);
        if dx < len {
            r.span_x1 = 0;
            r.span_x2 = len / 2;
        } else {
            r.span_x1 = dx;
            r.span_x2 = dx;
        }
        let dy = r.regmark_dist_y.wrapping_sub(2000);
        if dy < len {
            r.span_y1 = 0;
            r.span_y2 = len / 2;
        } else {
            r.span_y1 = dy;
            r.span_y2 = dy;
        }
    }

    /// 0x15b16: distance between mark 1 and the new feed origin.
    pub fn regmark_origin_margin(&mut self) -> i32 {
        let mut m: i32 = 0;

        if self.cfg_hi() & CFG_TYPE_MASK == CFG_TYPE2 {
            m = self.rm_len() / 2;
        }
        if self.g.landscape == 0 {
            if self.regmark.regmark_offset_x < 0 {
                m = m.wrapping_sub(self.regmark.regmark_offset_x);
            }
        } else if self.regmark.regmark_offset_y < 0 {
            m = m.wrapping_sub(self.regmark.regmark_offset_y);
        }
        m.wrapping_add(4000) // + 20 mm
    }

    /// 0x15212: type-1 marks (TB52,1). Every scan runs in the + direction: the arms of each L
    /// point away from the page (outward corners). Returns 0x10 when the 2-mark search ends
    /// early; regmark_result is the real status.
    pub fn regmark_find_type1(&mut self) -> u8 {
        let half = self.rm_len() / 2;
        let mut s = Pt::default();

        self.regmark_locate_x(1, 0, &mut s); // Y-bar of mark 1
        self.regmark.regmark_samples[0] = s;
        if self.g.regmark_result != 0 {
            return self.g.regmark_result;
        }
        let mut a = self.regmark.regmark_samples[0];
        let mut b = a;
        a.x = a.x.wrapping_add(self.regmark.span_x1);
        if self.move_clamped_wait(a.x, a.y, 0) != 0 {
            self.g.regmark_result = 1;
            return 1;
        }
        self.regmark_locate_x(1, 0, &mut s); // Y-bar of mark 2
        self.regmark.regmark_samples[2] = s;
        if self.g.regmark_result != 0 {
            return self.g.regmark_result;
        }
        a = self.regmark.regmark_samples[2];
        a.x = a.x.wrapping_add(half);
        if self.move_clamped_wait(a.x, a.y, 0) != 0 {
            self.g.regmark_result = 1;
            return 1;
        }
        self.regmark_locate_y(1, 0, &mut s); // X-bar of mark 2, +X of its Y-bar
        self.regmark.regmark_samples[3] = s;
        if self.g.regmark_result != 0 {
            return self.g.regmark_result;
        }
        b.x = b.x.wrapping_sub(half);
        if self.move_clamped_wait(b.x, b.y, 0) != 0 {
            self.g.regmark_result = 1;
            return 1;
        }
        self.regmark_locate_y(1, 0, &mut s); // X-bar of mark 1, -X of its Y-bar
        self.regmark.regmark_samples[1] = s;
        if self.g.regmark_result != 0 {
            return self.g.regmark_result;
        }
        if self.cfg_hi() & CFG_SEARCH_MASK == CFG_SEARCH_2MARK {
            return 0x10;
        }
        a = self.regmark.regmark_samples[1];
        a.y = a.y.wrapping_add(self.regmark.span_y1);
        if self.move_clamped_wait(a.x, a.y, 0) != 0 {
            self.g.regmark_result = 1;
            return 1;
        }
        self.regmark_locate_y(1, 0, &mut s); // X-bar of mark 3
        self.regmark.regmark_samples[4] = s;
        if self.g.regmark_result != 0 {
            return self.g.regmark_result;
        }
        a = self.regmark.regmark_samples[4];
        a.y = a.y.wrapping_add(half);
        if self.move_clamped_wait(a.x, a.y, 0) != 0 {
            self.g.regmark_result = 1;
            return 1;
        }
        self.regmark_locate_x(1, 0, &mut s); // Y-bar of mark 3
        self.regmark.regmark_samples[5] = s;
        self.g.regmark_result
    }

    /// 0x154ca: type-2 marks (default). The arms of each L point into the page (inward
    /// corners): mark 1 is found by scanning back (-X, -Y), mark 2 by scanning +X, mark 3 by
    /// scanning +Y.
    pub fn regmark_find_type2(&mut self) -> u8 {
        let half = self.rm_len() / 2;
        let mut s = Pt::default();

        self.regmark_locate_x(-1, 0, &mut s); // Y-bar of mark 1, behind the sensor
        self.regmark.regmark_samples[0] = s;
        let mut a = self.regmark.regmark_samples[0];
        let p0x = a.x;
        if self.g.regmark_result != 0 {
            return self.g.regmark_result;
        }
        a.x = a.x.wrapping_add(half);
        if self.move_clamped_wait(a.x, a.y, 0) != 0 {
            self.g.regmark_result = 1;
            return 1;
        }
        self.regmark_locate_y(-1, 0, &mut s); // X-bar of mark 1
        self.regmark.regmark_samples[1] = s;
        let p1y = s.y;
        if self.g.regmark_result != 0 {
            return self.g.regmark_result;
        }
        if self.move_clamped_wait(p0x.wrapping_add(self.regmark.span_x2), a.y, 0) != 0 {
            self.g.regmark_result = 1;
            return 1;
        }
        self.regmark_locate_x(1, 0, &mut s); // Y-bar of mark 2
        self.regmark.regmark_samples[2] = s;
        let mut b = s;
        if self.g.regmark_result != 0 {
            return self.g.regmark_result;
        }
        b.x = b.x.wrapping_sub(half);
        if self.move_clamped_wait(b.x, b.y, 0) != 0 {
            self.g.regmark_result = 1;
            return 1;
        }
        self.regmark_locate_y(-1, 0, &mut s); // X-bar of mark 2
        self.regmark.regmark_samples[3] = s;
        if self.g.regmark_result != 0 {
            return self.g.regmark_result;
        }
        if self.cfg_hi() & CFG_SEARCH_MASK == CFG_SEARCH_2MARK {
            return 0x10;
        }
        if self.move_clamped_wait(a.x, p1y.wrapping_add(self.regmark.span_y2), 0) != 0 {
            self.g.regmark_result = 1;
            return 1;
        }
        self.regmark_locate_y(1, 0, &mut s); // X-bar of mark 3
        self.regmark.regmark_samples[4] = s;
        if self.g.regmark_result != 0 {
            return self.g.regmark_result;
        }
        b = s;
        b.y = b.y.wrapping_sub(half);
        if self.move_clamped_wait(b.x, b.y, 0) != 0 {
            self.g.regmark_result = 1;
            return 1;
        }
        self.regmark_locate_x(-1, 0, &mut s); // Y-bar of mark 3
        self.regmark.regmark_samples[5] = s;
        self.g.regmark_result
    }

    /// 0x15bbc: automatic search for mark 1 (TB12x). From the current position it sweeps
    /// diagonals between the X and Y axes, alternating (k*s, 0) -> up-left and (0, k*s) ->
    /// down-right, with s = 1.6*L mm, until a diagonal crosses a bar, giving up after 100 mm.
    /// It then crosses the other arm along X or Y and parks the sensor half an arm inside the
    /// bar, which is where find_type1/2 expect to start.
    pub fn regmark_scan_first(&mut self) -> i32 {
        let len = self.g.regmark_length as i8 as i16;
        // 0.8 * L mm, 16-bit as in the original
        let step = len.wrapping_mul(0x640) / 10;
        let step = step as i32;
        let mut dx: i32 = -step;
        let mut dy: i32 = 0;
        let mut speed = self.g.sensor_scan_speed.wrapping_mul(10) / 14;
        let mut fail = 0u8;
        let mut hit = Pt::default();
        let mut e = Pt::default();
        let landscape = self.g.landscape;

        if speed < 1 {
            speed = 1;
        }
        self.g.regmark_result = 0;
        loop {
            dx = dx.wrapping_add(step.wrapping_mul(2));
            if dx > 20000 {
                self.g.regmark_result = 1;
                return 1;
            }
            self.move_clamped_wait(dx, 0, 0);
            self.sensor_scan_diag(landscape, speed, &mut fail, &mut hit);
            if fail == 0 {
                // hit the Y-bar: cross it along +X from 1.5 L before it
                hit.x = hit.x.wrapping_sub((len.wrapping_mul(600) / 2) as i32);
                if hit.x < 0 {
                    hit.x = 0;
                }
                hit.y = hit.y.wrapping_add((len.wrapping_mul(200) / 2) as i32);
                self.move_clamped_wait(hit.x, hit.y, 0);
                let (axis, spd) = if landscape != 0 {
                    (1, self.g.sensor_scan_speed.wrapping_neg())
                } else {
                    (0, self.g.sensor_scan_speed)
                };
                self.sensor_scan_axis(axis, 1, spd, &mut fail, &mut e, 1);
                self.g.regmark_result = fail;
                if fail != 0 {
                    return 1;
                }
                return self.move_clamped_wait(
                    e.x.wrapping_add((len.wrapping_mul(200) / 2) as i32),
                    e.y,
                    0,
                ) as i32;
            }
            dy = dy.wrapping_add(step.wrapping_mul(2));
            if dy > 20000 {
                self.g.regmark_result = 1;
                return 1;
            }
            self.move_clamped_wait(0, dy, 0);
            self.sensor_scan_diag(landscape, speed.wrapping_neg(), &mut fail, &mut hit);
            if fail == 0 {
                break;
            }
        }
        // hit the X-bar: cross it along +Y from 1.5 L before it
        hit.y = hit.y.wrapping_sub((len.wrapping_mul(600) / 2) as i32);
        if hit.y < 0 {
            hit.y = 0;
        }
        hit.x = hit.x.wrapping_add((len.wrapping_mul(200) / 2) as i32);
        self.move_clamped_wait(hit.x, hit.y, 0);
        let axis = if landscape != 0 { 0 } else { 1 };
        let spd = self.g.sensor_scan_speed;
        self.sensor_scan_axis(axis, 1, spd, &mut fail, &mut e, 1);
        self.g.regmark_result = fail;
        if fail != 0 {
            return 1;
        }
        self.move_clamped_wait(e.x, e.y.wrapping_add((len.wrapping_mul(200) / 2) as i32), 0) as i32
    }

    /// Common tail of both searches: undo the page set-up after a failure.
    fn regmark_search_failed(&mut self, saved_media_mode: u8) {
        self.wait_motion_done();
        self.set_media_mode(saved_media_mode);
        let pos = self.get_pos_wait();
        if self.g.cancel_request == 0 {
            self.set_carriage_origin(pos.x.wrapping_add(self.g.feed_total), pos.y);
        } else {
            self.set_carriage_origin(0, pos.y);
        }
        self.g.feed_total = 0;
        self.regmark_clear_transform();
        self.g.page_length = 200000; // 1000 mm
        self.g.page_width = 40000; // 200 mm
        self.g.mach_xmax = self.g.page_length; // __movblk(&page_length, &mach_xmax, 8)
        self.g.mach_ymax = self.g.page_width;
    }

    /// Common set-up of both searches.
    fn regmark_search_begin(&mut self) -> u8 {
        self.motion_flush();
        self.pen_return_to_saved();
        self.motion_drain();
        self.wait_motion_done();
        self.page_limits_apply(1);
        let saved = self.g.media_mode;
        self.set_media_mode(1);
        self.g.orient_off_y = 0;
        self.g.orient_off_x = 0;
        self.regmark_clear_transform();
        self.regmark_compute_spans();
        self.regmark_clear_transform();
        saved
    }

    /// Common end: compute transform if enabled, report "%5d" + ETX.
    fn regmark_search_end(&mut self, saved: u8) {
        if self.g.regmark_result == 0 {
            if self.cfg_hi() & CFG_ENABLE != 0 {
                self.regmark_compute_transform();
                if self.g.regmark_result != 0 {
                    self.regmark_search_failed(saved);
                } else {
                    self.wait_motion_done();
                }
            } else {
                self.wait_motion_done();
                self.wait_motion_done();
            }
        } else {
            self.regmark_search_failed(saved);
        }
        self.regmark_goto_origin();
        self.reply_begin(1);
        let r = self.g.regmark_result as i8 as i32;
        self.reply_number_end(5, r); // "    0" = found
    }

    /// 0x1575a, TB22 / TB23: the user has put the sensor on mark 1. The feed origin is moved
    /// to `margin` behind the sensor, the page is set to 1100 mm minus that, and the marks are
    /// searched.
    pub fn regmark_search_manual(&mut self) {
        let saved = self.regmark_search_begin();

        let pos = self.get_pos_wait();
        self.g.regmark_feed_origin = self.regmark_origin_margin();
        let n = pos.x.wrapping_sub(self.g.regmark_feed_origin);
        self.g.feed_total = self.g.feed_total.wrapping_add(n);
        self.g.page_length = 220000i32.wrapping_sub(n);
        self.g.page_width = 40000;
        self.g.mach_xmax = self.g.page_length;
        self.g.mach_ymax = self.g.page_width;
        self.set_carriage_origin(self.g.regmark_feed_origin, pos.y);
        self.sync_device_pos();
        self.g.cancel_request = 0;
        self.g.regmark_scan_mode = 1; // moves now position the sensor
        let dp = self.rm_dev_pos();
        self.move_clamped_wait(dp.x, dp.y, 0);
        if self.cfg_hi() & CFG_TYPE_MASK == CFG_TYPE1 {
            self.regmark_find_type1();
        } else {
            self.regmark_find_type2();
        }
        self.g.regmark_scan_mode = 0;
        self.regmark_search_end(saved);
    }

    /// 0x15fb2, TB122 / TB123: find mark 1 automatically, then as above.
    pub fn regmark_search_auto(&mut self) {
        let saved = self.regmark_search_begin();

        self.g.cancel_request = 0;
        self.g.regmark_scan_mode = 1;
        self.regmark_scan_first();
        if self.g.regmark_result == 0 {
            if self.cfg_hi() & CFG_TYPE_MASK == CFG_TYPE1 {
                self.regmark_find_type1();
            } else {
                self.regmark_find_type2();
            }
        }
        self.g.regmark_scan_mode = 0;
        self.regmark_search_end(saved);
    }

    /// 0x1596c: put the knife at user (0,0) of the registered page.
    pub fn regmark_goto_origin(&mut self) {
        let mut p = Pt { x: 0, y: 0 };

        if self.g.regmark_active != 0 {
            self.regmark_transform(&mut p, 0, 0);
        }
        p.x = p.x.wrapping_add(self.g.regmark_off_x);
        p.y = p.y.wrapping_add(self.g.regmark_off_y);
        self.device_plot_nocal(p.x, p.y, 0);
        self.pen_return_to_saved();
        self.motion_drain();
        self.wait_motion_done();
        self.sync_device_pos();
    }

    /* =====================================================================
     * 4. Geometry
     * ===================================================================== */

    /// 0x05452
    pub fn regmark_get_mark(&mut self, idx: i16, x: &mut i32, y: &mut i32) {
        let m = &self.regmark.regmark_marks;
        match idx {
            0 | 1 => {
                *x = m[0];
                *y = m[1];
            }
            2 => {
                *x = m[2];
                *y = m[3];
            }
            3 => {
                *x = m[4];
                *y = m[5];
            }
            _ => {}
        }
    }

    /// 0x05082: foot of the perpendicular from point a onto the line b-c, i.e. the corner of
    /// an L whose second arm passes through `a` at a right angle. *parallel = 1 (and (0,0)) if
    /// a lies on the line in the degenerate axis-parallel cases.
    pub fn regmark_axis_intersect(
        &mut self,
        parallel: &mut i16,
        out: &mut Pt,
        c: Pt,
        b: Pt,
        a: Pt,
    ) {
        *parallel = 0;
        if c.x == b.x {
            // line b-c vertical
            if a.x == c.x {
                out.x = 0;
                out.y = 0;
                *parallel = 1;
            } else {
                out.x = c.x;
                out.y = a.y;
            }
            return;
        }
        if c.y == b.y {
            // line b-c horizontal
            if a.y == c.y {
                out.x = 0;
                out.y = 0;
                *parallel = 1;
            } else {
                out.x = a.x;
                out.y = c.y;
            }
            return;
        }
        let m = (c.y as f64 - b.y as f64) / (c.x as f64 - b.x as f64);
        let b1 = (c.y as f64 * b.x as f64 - b.y as f64 * c.x as f64) / (b.x as f64 - c.x as f64);
        let m2 = D_MINUS_ONE / m;
        let b2 = a.y as f64 - m2 * a.x as f64;
        if m == m2 {
            out.x = 0;
            out.y = 0;
            *parallel = 1;
            return;
        }
        let x = (b2 - b1) / (m - m2);
        out.x = x as i32;
        out.y = (m * x + b1) as i32;
    }

    /// 0x048ba: intersection of line a-b with line c-d (3-mark origin corner).
    pub fn regmark_line_intersect(
        &mut self,
        parallel: &mut i16,
        out: &mut Pt,
        d: Pt,
        c: Pt,
        b: Pt,
        a: Pt,
    ) {
        let (mut m1, mut b1, mut m2, mut b2) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);

        *parallel = 0;
        if d.x == c.x && b.x == a.x {
            out.x = 0;
            out.y = 0;
            *parallel = 1;
            return;
        }
        if b.x != a.x {
            m2 = (a.y as f64 - b.y as f64) / (a.x as f64 - b.x as f64);
            b2 = (a.y as f64 * b.x as f64 - b.y as f64 * a.x as f64) / (b.x as f64 - a.x as f64);
        }
        if d.x != c.x {
            m1 = (c.y as f64 - d.y as f64) / (c.x as f64 - d.x as f64);
            b1 = (c.y as f64 * d.x as f64 - d.y as f64 * c.x as f64) / (d.x as f64 - c.x as f64);
        }
        if d.x == c.x {
            // c-d vertical
            out.x = d.x;
            out.y = (m2 * d.x as f64 + b2) as i32;
            return;
        }
        if b.x == a.x {
            // a-b vertical
            out.x = b.x;
            out.y = (m1 * b.x as f64 + b1) as i32;
            return;
        }
        if m1 == m2 {
            out.x = 0;
            out.y = 0;
            *parallel = 1;
            return;
        }
        let x = (b2 - b1) / (m1 - m2);
        out.x = x as i32;
        out.y = (m1 * x + b1) as i32;
    }

    fn set_mark(&mut self, i: usize, p: Pt) {
        self.regmark.regmark_marks[i * 2] = p.x;
        self.regmark.regmark_marks[i * 2 + 1] = p.y;
    }

    /// 0x046b8: mark corners from the bar samples. The parallel flag is ignored.
    pub fn regmark_find_corners(&mut self) {
        let p = self.regmark.regmark_samples;
        let mut par = 0i16;
        let mut m = Pt::default();

        if self.cfg_hi() & CFG_SEARCH_MASK == CFG_SEARCH_2MARK {
            // X-axis line through both X-bars; drop the Y-bar samples onto it
            self.regmark_axis_intersect(&mut par, &mut m, p[1], p[3], p[0]);
            self.set_mark(0, m);
            self.regmark_axis_intersect(&mut par, &mut m, p[1], p[3], p[2]);
            self.set_mark(1, m);
        } else {
            // origin = X-line (P1,P3) x Y-line (P0,P5); marks 2, 3 projected
            self.regmark_line_intersect(&mut par, &mut m, p[1], p[3], p[0], p[5]);
            self.set_mark(0, m);
            self.regmark_axis_intersect(&mut par, &mut m, p[1], p[3], p[2]);
            self.set_mark(1, m);
            self.regmark_axis_intersect(&mut par, &mut m, p[0], p[5], p[4]);
            self.set_mark(2, m);
        }
    }

    /// 0x045e4 (the firmware leaves rm_yy = 0 and rm_xy = 1.0 here; harmless, the transform
    /// is only used while regmark_active is set)
    pub fn regmark_clear_transform(&mut self) {
        self.g.regmark_active = 0;
        self.g.rm_scale_on = 0;
        self.regmark.rm_flag_ac = 0;
        self.g.rm_yx = D_ZERO;
        self.g.rm_xx = D_ONE;
        self.g.rm_yy = D_ZERO;
        self.g.rm_xy = D_ONE;
        self.regmark.rm_yy_fx = 0;
        self.regmark.rm_yx_fx = 0;
        self.regmark.rm_xy_fx = 0x4000;
        self.regmark.rm_xx_fx = 0x4000;
        self.g.rm_sx = D_ONE;
        self.g.rm_sy = D_ONE;
        self.regmark.rm_sx_fx = 0x4000;
        self.regmark.rm_sy_fx = 0x4000;
        self.g.regmark_off_x = 0;
        self.g.regmark_off_y = 0;
        self.regmark.rm_unk_a6 = 0;
    }

    /// 0x05bc0: mark1->mark2 distance. With TB55 enabled and a nominal distance given
    /// (TB2x/12x x), store the scale nominal/measured (accepted 0.6667..2.0, else 1.0) and
    /// return the nominal distance; otherwise return measured + 3 mm. Used as the clip-area
    /// size.
    pub fn regmark_scale_x(&mut self, dx: f64, dy: f64) -> i32 {
        let meas = crate::fmath::sqrt(dx * dx + dy * dy);

        if self.regmark.regmark_dist_x == 0 || self.cfg_hi() & CFG_SCALE == 0 {
            self.g.rm_sx = D_ONE;
            self.regmark.rm_sx_fx = 0x4000;
        } else {
            self.g.rm_sx = self.regmark.regmark_dist_x as f64 / meas;
            if self.g.rm_sx < SCALE_MIN || self.g.rm_sx > SCALE_MAX {
                self.regmark_scale_fail_hook(); // empty
                self.g.rm_sx = D_ONE;
                self.regmark.rm_sx_fx = 0x4000;
            } else {
                // (int)(long): 2.0 gives 0x8000, which wraps negative as on the H8S
                self.regmark.rm_sx_fx = (self.g.rm_sx * FX14) as i32 as i16;
            }
        }
        if self.regmark.rm_sx_fx != 0x4000 {
            self.g.rm_scale_on = 1;
            return self.regmark.regmark_dist_x;
        }
        (meas + AREA_PAD) as i32
    }

    /// 0x05d40: same for mark1->mark3.
    pub fn regmark_scale_y(&mut self, dx: f64, dy: f64) -> i32 {
        let meas = crate::fmath::sqrt(dx * dx + dy * dy);

        if self.regmark.regmark_dist_y == 0 || self.cfg_hi() & CFG_SCALE == 0 {
            self.g.rm_sy = D_ONE;
            self.regmark.rm_sy_fx = 0x4000;
        } else {
            self.g.rm_sy = self.regmark.regmark_dist_y as f64 / meas;
            if self.g.rm_sy < SCALE_MIN || self.g.rm_sy > SCALE_MAX {
                self.regmark_scale_fail_hook();
                self.g.rm_sy = D_ONE;
                self.regmark.rm_sy_fx = 0x4000;
            } else {
                self.regmark.rm_sy_fx = (self.g.rm_sy * FX14) as i32 as i16;
            }
        }
        if self.regmark.rm_sy_fx != 0x4000 {
            self.g.rm_scale_on = 1;
            return self.regmark.regmark_dist_y;
        }
        (meas + AREA_PAD) as i32
    }

    /// 0x05ec0: empty hook called when a TB55 scale is out of range.
    pub fn regmark_scale_fail_hook(&mut self) {}

    fn regmark_fail_park(&mut self) {
        self.g.regmark_result = 1;
        self.device_plot_nocal(0, 0, 0);
        self.pen_return_to_saved();
        self.motion_drain();
    }

    /// 0x054e4: build the registration transform from the mark corners.
    ///
    /// * X axis = unit vector mark1->mark2 (must point +X within +-5 deg)
    /// * Y axis = 2 marks: X axis turned by +90 deg;
    ///   3 marks: unit vector mark1->mark3 (must point +Y within +-5 deg), so a skewed
    ///   (non-square) print is followed too
    ///
    /// `x' = rm_xx*x + rm_xy*y,   y' = rm_yy*y + rm_yx*x`
    ///
    /// The page origin (regmark_off) is mark 1 plus the TB54 offset rotated into the mark
    /// frame. Plotting is clipped to the rectangle spanned by the marks (rm_area_*):
    /// 0..dist+3 mm - offset, Y unbounded (1000 mm) with 2 marks. On success the knife goes to
    /// the new origin.
    pub fn regmark_compute_transform(&mut self) {
        let (mut m1x, mut m1y, mut m2x, mut m2y, mut m3x, mut m3y, mut ox, mut oy) =
            (0, 0, 0, 0, 0, 0, 0, 0);
        let mut slope = 0.0f64;
        let mut off = Pt::default();

        self.regmark_find_corners();
        self.regmark_clear_transform();
        self.g.rm_area_xmin = 0;
        self.g.rm_area_ymin = 0;
        self.g.rm_last_outcode = 0;
        self.regmark_get_mark(1, &mut m1x, &mut m1y);
        self.regmark_get_mark(2, &mut m2x, &mut m2y);
        let mut dx = m2x.wrapping_sub(m1x) as f64;
        let dy = m2y.wrapping_sub(m1y) as f64;
        if dx == D_ZERO && dy == D_ZERO {
            self.g.regmark_result = 1;
            self.regmark_clear_transform();
            self.device_plot_nocal(0, 0, 0);
            self.pen_return_to_saved();
            self.motion_drain();
            return;
        }
        if dx == D_ZERO {
            dx = D_MINUS_ONE; // forces the failure below
        } else {
            slope = dy / dx;
        }
        if dx <= D_ZERO || slope > TAN5 || slope < -TAN5 {
            self.regmark_fail_park();
            return;
        }
        let len = crate::fmath::sqrt(dx * dx + dy * dy);

        if self.cfg_hi() & CFG_SEARCH_MASK == CFG_SEARCH_2MARK {
            self.g.rm_yx = dy / len; // sin
            self.g.rm_xx = dx / len; // cos
            self.regmark.rm_yx_fx = (self.g.rm_yx * FX14) as i32 as i16;
            self.regmark.rm_xx_fx = (self.g.rm_xx * FX14) as i32 as i16;
            self.g.rm_yy = self.g.rm_xx;
            self.g.rm_xy = -self.g.rm_yx;
            self.regmark.rm_yy_fx = self.regmark.rm_xx_fx;
            self.regmark.rm_xy_fx = self.regmark.rm_yx_fx.wrapping_neg();
            let sx = self.regmark_scale_x(dx, dy);
            self.g.rm_area_xmax = sx.wrapping_sub(self.regmark.regmark_offset_x);
            self.g.rm_area_ymax = 200000;
        } else {
            self.regmark_get_mark(3, &mut m3x, &mut m3y);
            self.g.rm_yx = dy / len;
            self.g.rm_xx = dx / len;
            self.regmark.rm_yx_fx = (self.g.rm_yx * FX14) as i32 as i16;
            self.regmark.rm_xx_fx = (self.g.rm_xx * FX14) as i32 as i16;
            let ex = m3x.wrapping_sub(m1x) as f64;
            let mut ey = m3y.wrapping_sub(m1y) as f64;
            if ey == D_ZERO {
                ey = D_MINUS_ONE;
            } else {
                slope = ex / ey;
            }
            if ey <= D_ZERO || slope > TAN5 || slope < -TAN5 {
                self.regmark_fail_park();
                return;
            }
            let len = crate::fmath::sqrt(ex * ex + ey * ey);
            if len == D_ZERO {
                self.regmark_fail_park();
                return;
            }
            self.g.rm_yy = ey / len;
            self.g.rm_xy = ex / len;
            self.regmark.rm_yy_fx = (self.g.rm_yy * FX14) as i32 as i16;
            self.regmark.rm_xy_fx = (self.g.rm_xy * FX14) as i32 as i16;
            let sx = self.regmark_scale_x(dx, dy);
            self.g.rm_area_xmax = sx.wrapping_sub(self.regmark.regmark_offset_x);
            let sy = self.regmark_scale_y(ex, ey);
            self.g.rm_area_ymax = sy.wrapping_sub(self.regmark.regmark_offset_y);
        }

        self.regmark_get_mark(0, &mut ox, &mut oy);
        let (offx, offy) = (self.regmark.regmark_offset_x, self.regmark.regmark_offset_y);
        self.regmark_transform(&mut off, offx, offy);
        ox = ox.wrapping_add(off.x);
        oy = oy.wrapping_add(off.y);
        self.g.regmark_active = 1;
        let save_ox = self.g.orient_off_x;
        let save_oy = self.g.orient_off_y;
        self.origin_reset(1);
        self.g.orient_off_x = save_ox;
        self.g.orient_off_y = save_oy;
        self.g.regmark_off_x = ox;
        self.g.regmark_off_y = oy;
        self.device_plot_raw(0, 0, 0);
        self.pen_return_to_saved();
        self.motion_drain();
        self.sync_device_pos();
    }

    /// 0x05ecc: lengthen p1-p2 by 3000 units (15 mm) at both ends.
    pub fn regmark_extend_segment(&mut self, p1: &mut [i32; 2], p2: &mut [i32; 2]) {
        let dx = p1[0].wrapping_sub(p2[0]) as f64;
        let dy = p1[1].wrapping_sub(p2[1]) as f64;
        let len = crate::fmath::sqrt(dx * dx + dy * dy);

        let ext = |a: i32, b: i32| -> i32 {
            (a as f64 + a.wrapping_sub(b).wrapping_mul(3000) as f64 / len) as i32
        };
        let a0 = ext(p1[0], p2[0]);
        let a1 = ext(p1[1], p2[1]);
        let b0 = ext(p2[0], p1[0]);
        let b1 = ext(p2[1], p1[1]);
        p1[0] = a0;
        p1[1] = a1;
        p2[0] = b0;
        p2[1] = b1;
    }

    /* =====================================================================
     * 5. Use in the device pipeline
     *
     * plot_device (0x1c572) adds the origin offsets, then, while regmark_active, clips every
     * segment against rm_area_* (regmark_clip_plot) before device_plot; apply_regmark_and_cal
     * (0x1c918) applies regmark_transform and adds regmark_off. With TB55 scaling the point
     * is first multiplied by rm_sx/rm_sy.
     * ===================================================================== */

    /// 0x1c6c4
    pub fn regmark_transform(&mut self, out: &mut Pt, x: i32, y: i32) {
        let (mut x, mut y) = (x, y);
        if self.g.rm_scale_on != 0 {
            x = (x as f64 * self.g.rm_sx) as i32;
            y = (y as f64 * self.g.rm_sy) as i32;
        }
        out.x = (x as f64 * self.g.rm_xx + y as f64 * self.g.rm_xy) as i32;
        out.y = (y as f64 * self.g.rm_yy + x as f64 * self.g.rm_yx) as i32;
    }

    /// 0x1c242
    pub fn regmark_area_outcode(&mut self, p: &[i32; 2]) -> i16 {
        let mut c: i16 = 0;

        if p[0] > self.g.rm_area_xmax {
            c = 1;
        } else if p[0] < self.g.rm_area_xmin {
            c = 2;
        }
        if p[1] > self.g.rm_area_ymax {
            c |= 4;
        } else if p[1] < self.g.rm_area_ymin {
            c |= 8;
        }
        c
    }

    /* =====================================================================
     * 6. Commands
     * ===================================================================== */

    /// 0x20616: power-on defaults.
    pub fn regmark_init(&mut self) {
        let mut hi = self.cfg_hi();
        hi &= !CFG_SEARCH_MASK;
        hi &= !CFG_SCALE;
        hi = (hi & !CFG_TYPE_MASK) | CFG_TYPE2;
        hi &= !CFG_ENABLE;
        self.set_cfg_hi(hi);
        self.g.regmark_length = 10;
        self.regmark.regmark_offset_x = 0;
        self.regmark.regmark_offset_y = 0;
        self.regmark.regmark_dist_x = 0;
        self.regmark.regmark_dist_y = 0;
        // edge = below gain/10 of paper (EEPROM 0x29 is read twice, as in the original)
        let b = self.eeprom_read_byte(0x300029);
        self.g.sensor_gain_x = (b & 0x0f) as i16;
        let b = self.eeprom_read_byte(0x300029);
        self.g.sensor_gain_y = (b >> 4) as i16;
        let s = self.eeprom_read_byte(0x300028);
        self.g.sensor_scan_speed = (s as i16) << 1;
        self.regmark_load_calibration();
        self.g.regmark_scan_mode = 0;
        self.g.landscape = 0;
    }

    /// 0x206d6: sensor position relative to the knife. Nominally 15 mm along -Y (3000
    /// units); trimmed by service g14 (EEPROM 0x20/0x22, 0.1 mm steps) and by the user
    /// calibration TB72 (EEPROM 0x24/0x26, 0.05 mm steps). The products are 16-bit, as in the
    /// original.
    pub fn regmark_load_calibration(&mut self) {
        self.g.scan_off_x = 0;
        self.g.scan_off_y = -3000;
        let w = self.eeprom_read_word(0x300020);
        self.g.scan_off_x = self.g.scan_off_x.wrapping_sub(w.wrapping_mul(20) as i32);
        let w = self.eeprom_read_word(0x300022);
        self.g.scan_off_y = self.g.scan_off_y.wrapping_sub(w.wrapping_mul(20) as i32);
        let w = self.eeprom_read_word(0x300024);
        self.g.scan_off_x = self.g.scan_off_x.wrapping_sub(w.wrapping_mul(10) as i32);
        let w = self.eeprom_read_word(0x300026);
        self.g.scan_off_y = self.g.scan_off_y.wrapping_sub(w.wrapping_mul(10) as i32);
    }

    /// 0x1f930: TB0 / TB99
    pub fn regmark_enable(&mut self, on: i16) -> u8 {
        let hi = (self.cfg_hi() & !CFG_ENABLE) | if on != 0 { CFG_ENABLE } else { 0 };
        self.set_cfg_hi(hi);
        (on != 0) as u8
    }

    /// 0x1f79c: TB50 orientation change, keeping the media position.
    pub fn regmark_set_orientation(&mut self, landscape: u8) {
        if self.g.landscape == landscape {
            return;
        }
        let mut ox = self.g.orient_off_x;
        let mut oy = self.g.orient_off_y;
        let had_offset = ox != 0 || oy != 0;
        self.g.landscape = landscape;
        self.g.regmark_off_y = 0;
        self.g.regmark_off_x = 0;
        self.regmark_clear_transform();
        self.page_limits_apply(1);
        if had_offset {
            if self.g.landscape == 0 {
                ox = self.g.page_width.wrapping_sub(ox);
            } else {
                oy = self.g.page_width.wrapping_sub(oy);
            }
            let d = ox.wrapping_sub(oy);
            let a = ox.wrapping_sub(d); // = oy
            self.set_area_extent(a, d.wrapping_add(a)); // = (oy, ox): swapped
        }
    }

    /// 0x1f8aa: TB50[,n]
    pub fn cmd_TB50_orientation(&mut self) {
        let mut n: i32 = 0;

        self.hook_nop();
        self.motion_flush();
        self.wait_motion_done();
        if self.end_of_params() == 0 {
            n = self.read_int();
        }
        if self.g.regmark_active == 0 {
            self.regmark_set_orientation((n != 0) as u8);
        }
    }

    /// 0x1f90a: TB98 -> "     1"
    pub fn cmd_TB98_query(&mut self) {
        self.reply_begin(2);
        self.reply_number_end(6, 1);
    }

    /// 0x1f956: TB51,len -- arm length, 5..20 mm, else ignored.
    pub fn cmd_TB51_mark_length(&mut self) {
        // TODO: with the parameter missing the original tests an uninitialised local; 0 here
        // (= ignored).
        let mut mm: i16 = 0;

        if self.end_of_params() == 0 {
            mm = (self.read_coord() / 200) as i16;
        }
        if mm > 4 && mm < 21 {
            self.g.regmark_length = mm as u8;
        }
    }

    /// 0x1f9a0: TB52[,n] -- n == 1 (or missing): type 1, otherwise type 2.
    pub fn cmd_TB52_mark_type(&mut self) {
        let mut n: i16 = 1;

        if self.end_of_params() == 0 {
            n = self.read_int() as i16;
        }
        let t = if n == 1 { CFG_TYPE1 } else { CFG_TYPE2 };
        let hi = (self.cfg_hi() & !CFG_TYPE_MASK) | t;
        self.set_cfg_hi(hi);
    }

    /// 0x1f9ee: TB53,w -- bar width 60..200 units (0.3..1.0 mm). Stored, never used.
    pub fn cmd_TB53_mark_width(&mut self) {
        // TODO: uninitialised local in the original when the parameter is missing; 0 here.
        let mut w: i16 = 0;

        if self.end_of_params() == 0 {
            w = self.read_coord() as i16;
        }
        if w > 59 && w < 201 {
            self.g.regmark_width = w as u8;
        }
    }

    /// 0x1fa30: TB54[,x[,y]] -- page origin relative to mark 1 (mark frame).
    pub fn cmd_TB54_mark_offset(&mut self) {
        if self.end_of_params() != 0 {
            return;
        }
        self.regmark.regmark_offset_x = self.read_coord();
        if self.end_of_params() == 0 {
            self.regmark.regmark_offset_y = self.read_coord();
        }
    }

    /// 0x1fa6c: TB55,n -- scale to the nominal mark distances given with TB2x/12x.
    pub fn cmd_TB55_flag(&mut self) {
        if self.end_of_params() == 0 {
            let on = self.read_int() != 0;
            let hi = (self.cfg_hi() & !CFG_SCALE) | if on { CFG_SCALE } else { 0 };
            self.set_cfg_hi(hi);
        }
    }

    /// 0x1fa9c
    pub fn cmd_TB70_calibrate(&mut self) {
        self.regmark_calibrate();
    }

    /// 0x1fab4: TB71 -> "x,y" (%5d)
    pub fn cmd_TB71_get_calibration(&mut self) {
        self.reply_begin(1);
        let x = self.eeprom_read_word(0x300024);
        self.reply_number_comma(5, x as i32);
        let y = self.eeprom_read_word(0x300026);
        self.reply_number_end(5, y as i32);
    }

    /// 0x1faf8: TB72,x,y -- sensor/knife trim, -40..40 x 0.05 mm.
    pub fn cmd_TB72_set_calibration(&mut self) {
        let x = (self.read_int() as i16).clamp(-40, 40);
        let y = (self.read_int() as i16).clamp(-40, 40);

        self.eeprom_write_word(x, 0x300024);
        self.eeprom_write_word(y, 0x300026);
        self.regmark_load_calibration();
    }

    /// TB2x / TB12x [,dx[,dy]]: nominal mark distances.
    fn read_nominal_distance(&mut self) {
        self.regmark.regmark_dist_x = 0;
        self.regmark.regmark_dist_y = 0;
        if self.end_of_params() != 0 {
            return;
        }
        self.regmark.regmark_dist_x = self.read_coord();
        if self.end_of_params() == 0 {
            self.regmark.regmark_dist_y = self.read_coord();
        }
    }

    fn set_search_type(&mut self, type_: i16) {
        let hi = (self.cfg_hi() & !CFG_SEARCH_MASK) | (((type_ & 3) as u8) << 4);
        self.set_cfg_hi(hi);
    }

    /// 0x1fb80: TB22 / TB23 [,dx,dy] -- type = 1 (2 marks) or 2 (3 marks).
    pub fn cmd_TB2x_search_manual(&mut self, type_: i16) {
        self.set_search_type(type_);
        self.read_nominal_distance();
        self.regmark_search_manual();
    }

    /// 0x1fbe6: TB122 / TB123 [,dx,dy]
    pub fn cmd_TB12x_search_auto(&mut self, type_: i16) {
        self.set_search_type(type_);
        self.read_nominal_distance();
        self.regmark_search_auto();
    }

    /// 0x1f6cc: TBn[,...] -- bits 15..8 of n must be zero.
    pub fn cmd_TB(&mut self) {
        let n = self.read_int();

        if (n >> 8) as u8 != 0 {
            return;
        }
        let n16 = n as i16;
        match n as u8 {
            0 => {
                self.regmark_enable(0);
            }
            22 | 23 => self.cmd_TB2x_search_manual(n16.wrapping_sub(21)),
            122 | 123 => self.cmd_TB12x_search_auto(n16.wrapping_sub(121)),
            50 => self.cmd_TB50_orientation(),
            51 => self.cmd_TB51_mark_length(),
            52 => self.cmd_TB52_mark_type(),
            53 => self.cmd_TB53_mark_width(),
            54 => self.cmd_TB54_mark_offset(),
            55 => self.cmd_TB55_flag(),
            70 => self.cmd_TB70_calibrate(),
            71 => self.cmd_TB71_get_calibration(),
            72 => self.cmd_TB72_set_calibration(),
            98 => self.cmd_TB98_query(),
            99 => {
                self.regmark_enable(99);
            }
            _ => {}
        }
    }

    /// `move_clamped_wait` + `pen_return_to_saved` + `motion_drain`, as the calibration does
    /// after each repositioning.
    fn cal_move(&mut self, x: i32, y: i32) {
        self.move_clamped_wait(x, y, 0);
        self.pen_return_to_saved();
        self.motion_drain();
    }

    /// 0x1fc4c (portrait) / 0x1ff2a (`regmark_find_and_mark`, landscape): TB70 calibration.
    ///
    /// The sensor starts on the centre of a printed "+" cross. It samples the vertical bar
    /// below the crossing (E1), the horizontal bar 8 mm to one side (E2), the vertical bar
    /// again 8 mm above (E3) and the horizontal bar 8 mm to the other side (E4), then cuts
    /// E1-E3 and E2-E4, each lengthened by 15 mm at both ends, i.e. a "+" where the sensor
    /// thinks the cross is. The user measures the offset between printed and cut cross and
    /// corrects it with TB72 (read back with TB71). Ends 30 mm back, at Y = 0. Returns 0 on
    /// success, 1 if a bar was not found (no reply).
    fn regmark_cut_cross(&mut self, landscape_order: bool) -> i16 {
        let wide = 1u8;
        let mut e = [Pt::default(); 4];

        self.wait_motion_done();
        self.sync_device_pos();
        let mut s = self.rm_dev_pos();
        self.g.regmark_scan_mode = 1;
        self.cal_move(s.x, s.y);

        let ok = 'scan: {
            if !landscape_order {
                self.regmark_locate_x(1, wide, &mut e[0]);
                if self.g.regmark_result != 0 {
                    break 'scan false;
                }
                self.cal_move(e[0].x.wrapping_add(1600), e[0].y);
                self.regmark_locate_y(1, wide, &mut e[1]);
                if self.g.regmark_result != 0 {
                    break 'scan false;
                }
                self.cal_move(e[1].x, e[1].y.wrapping_add(1600));
                self.regmark_locate_x(-1, wide, &mut e[2]);
                if self.g.regmark_result != 0 {
                    break 'scan false;
                }
                self.cal_move(e[2].x.wrapping_sub(1600), e[2].y);
                self.regmark_locate_y(-1, wide, &mut e[3]);
                if self.g.regmark_result != 0 {
                    break 'scan false;
                }
            } else {
                self.regmark_locate_y(1, wide, &mut e[0]);
                if self.g.regmark_result != 0 {
                    break 'scan false;
                }
                self.cal_move(e[0].x, e[0].y.wrapping_add(1600));
                self.regmark_locate_x(-1, wide, &mut e[1]);
                if self.g.regmark_result != 0 {
                    break 'scan false;
                }
                self.cal_move(e[1].x.wrapping_sub(1600), e[1].y);
                self.regmark_locate_y(-1, wide, &mut e[2]);
                if self.g.regmark_result != 0 {
                    break 'scan false;
                }
                self.cal_move(e[2].x, e[2].y.wrapping_sub(1600));
                self.regmark_locate_x(1, wide, &mut e[3]);
                if self.g.regmark_result != 0 {
                    break 'scan false;
                }
            }
            true
        };
        if !ok {
            self.g.regmark_scan_mode = 0;
            self.cal_move(s.x, s.y);
            return 1;
        }

        self.g.regmark_scan_mode = 0; // from here on: knife positions
        let mut a = [e[0].x, e[0].y];
        let mut b = [e[2].x, e[2].y];
        self.regmark_extend_segment(&mut a, &mut b);
        e[0] = Pt { x: a[0], y: a[1] };
        e[2] = Pt { x: b[0], y: b[1] };
        let mut a = [e[1].x, e[1].y];
        let mut b = [e[3].x, e[3].y];
        self.regmark_extend_segment(&mut a, &mut b);
        e[1] = Pt { x: a[0], y: a[1] };
        e[3] = Pt { x: b[0], y: b[1] };
        self.move_clamped_wait(e[0].x, e[0].y, 0);
        self.move_clamped_wait(e[2].x, e[2].y, 1);
        self.move_clamped_wait(e[1].x, e[1].y, 0);
        self.move_clamped_wait(e[3].x, e[3].y, 1);
        self.move_clamped_wait(e[3].x, e[3].y, 0);
        s.x = s.x.wrapping_sub(6000);
        if s.x < 0 {
            s.x = 0;
        }
        self.cal_move(s.x, 0);
        0
    }

    /// 0x1fc4c: TB70 / service g15 calibration cross.
    pub fn regmark_calibrate(&mut self) -> i16 {
        if self.g.landscape != 0 {
            self.regmark_find_and_mark()
        } else {
            self.regmark_cut_cross(false)
        }
    }

    /// 0x1ff2a: landscape variant of the calibration cross.
    fn regmark_find_and_mark(&mut self) -> i16 {
        self.regmark_cut_cross(true)
    }

    /* =====================================================================
     * Service t: sensor tests (only after FPGRFCC1)
     * ===================================================================== */

    /// 0x21dfa: trace the raw sensor along one axis. Ramps to speed 8, stores (A/D, distance
    /// from start) pairs at 0xffcf00 (in the work buffer); the first sample below
    /// baseline*gain/10 is stored negated and followed by a (baseline, 0) marker. Reverses
    /// after 800 samples or 6000 units (30 mm) and stops back at the start. Returns the number
    /// of ints stored (2 per sample; the marker is not counted, as in the original).
    fn sensor_trace_scan(&mut self, axis: u8) -> i16 {
        let mut v: [i16; 2] = [0, 0];
        let mut inc: [i16; 2] = [0, 0];
        let mut w: usize = 0; // index into sensor_trace (ints)
        let mut n: i16 = 0;
        let mut reversed = false;
        let mut marked = false;

        self.sensor_on();
        self.sensor_filter_init();
        let start = self.get_pos();
        let gain = if axis == 0 {
            inc[0] = 1;
            self.g.sensor_gain_x
        } else {
            inc[1] = 1;
            self.g.sensor_gain_y
        };
        let thr = ((self.g.sensor_baseline.wrapping_mul(gain) as u16) / 10) as i16;
        loop {
            self.idle();
            if v[0] < 8 {
                v[0] = v[0].wrapping_add(inc[0]);
            }
            if v[1] < 8 {
                v[1] = v[1].wrapping_add(inc[1]);
            }
            n = n.wrapping_add(1);
            let mut s = self.adc_value() as i16;
            if s < thr && !marked {
                s = s.wrapping_neg();
                marked = true;
                self.trace_put(w, s);
                self.trace_put(w + 1, self.g.sensor_baseline);
                self.trace_put(w + 2, 0);
                w += 2;
            } else {
                self.trace_put(w, s);
            }
            w += 1;
            let p = self.get_pos();
            let d = if axis == 0 {
                (p.x as i16).wrapping_sub(start.x as i16)
            } else {
                (p.y as i16).wrapping_sub(start.y as i16)
            };
            self.trace_put(w, d);
            w += 1;
            if !reversed && (n > 800 || d > 6000) {
                inc[0] = inc[0].wrapping_neg();
                v[0] = v[0].wrapping_add(inc[0]);
                inc[1] = inc[1].wrapping_neg();
                v[1] = v[1].wrapping_add(inc[1]);
                reversed = true;
            }
            self.motor_run_continuous(1, v[0], v[1]);
            if !(v[0] >= 0 && v[1] >= 0) {
                break;
            }
        }
        self.motor_run_continuous(1, 0, 0);
        self.sensor_off();
        let p = self.get_pos_wait();
        self.g.motor_target_x = p.x;
        self.g.motor_target_y = p.y;
        self.sync_device_pos();
        n.wrapping_mul(2)
    }

    /// 0x21cd6: t3,axis -- replies "    -1" first, then traces.
    pub fn sensor_trace_start(&mut self) {
        let axis = self.read_int();

        self.rx_flush_masked();
        self.reply_begin(1);
        self.reply_number_end(6, -1);
        if (axis >> 8) as u8 == 0 {
            match axis as u8 {
                0 => self.g.sensor_trace_len = self.sensor_trace_scan(0),
                1 => self.g.sensor_trace_len = self.sensor_trace_scan(1),
                _ => {}
            }
        }
        self.g.sensor_trace_rd = 0;
    }

    /// 0x21d42: t4 -- next pair "%6d,%6d", or "-1,-1" at the end.
    pub fn sensor_trace_read(&mut self) {
        self.reply_begin(1);
        if (self.g.sensor_trace_rd as u16) < (self.g.sensor_trace_len as u16) {
            let rd = self.g.sensor_trace_rd as u16 as usize;
            let a = self.trace_get(rd);
            let b = self.trace_get(rd + 1);
            self.reply_number_comma(6, a as i32);
            self.reply_number_end(6, b as i32);
            self.g.sensor_trace_rd = self.g.sensor_trace_rd.wrapping_add(2);
        } else {
            self.reply_number_comma(6, -1);
            self.reply_number_end(6, -1);
            self.rx_flush_masked();
        }
    }

    /// 0x21b96 (service t)
    pub fn svc_t_sensor(&mut self) {
        let mut fail = 0u8;
        let mut e = Pt::default();

        match self.read_int() {
            0 => self.sensor_measure_reply(), // t0: LED on, reply A/D
            1 => {
                // t1,axis,speed: filtered scan
                let axis = self.read_int() as u8;
                let speed = self.read_int() as i16;
                self.g.cancel_request = 0;
                self.sensor_scan_axis(axis, 1, speed, &mut fail, &mut e, 0);
            }
            2 => {
                // t2,dir: locate a bar along X
                let dir = self.read_int() as i8;
                self.regmark_locate_x(dir, 0, &mut e);
            }
            3 => self.sensor_trace_start(),
            4 => self.sensor_trace_read(),
            _ => {}
        }
    }
}
