//! Motion planner, speed profiles, stepper interrupts, solenoid force, jog, pen selection (motion.c).
//!
//! Transcribed from the H8S disassembly of 0x14b5e, 0x178c4..0x18626, 0x19780..0x1c146 and
//! 0x1ed42..0x1f3ea (the Ghidra decompile inverts every `btst`; the disassembly was followed).
//!
//! Units: one motor count is one half-step (0.05 mm); the TPU counts at φ/1 = 16 MHz; speeds are
//! in mm/s, acceleration in mm/s².

#![allow(clippy::too_many_arguments, clippy::needless_range_loop)]

use crate::rom;
use crate::{Cc100, Hal};

// ---- hardware ------------------------------------------------------------------------------

/// 8-bit D/A channel 0 data (DADR0): solenoid (tool force) drive.
const DA_SOLENOID: u32 = 0xfffdac;
/// D/A control (DACR): 0x40 = output 0 enabled.
const DA_CONTROL: u32 = 0xfffdae;
/// Module stop control A: bit 5 = TPU stopped.
const MSTPCRA: u32 = 0xfffde8;
/// Module stop control C: bit 5 cleared by `solenoid_init` (D/A).
const MSTPCRC: u32 = 0xfffdea;
/// Output port: bit 1 set, bit 2 cleared by `solenoid_init` (solenoid driver enable).
const PORT_FF0E: u32 = 0xffff0e;
/// TPU timer start register (TSTR): bit 1 = X counter (TPU1) runs, bit 2 = Y counter (TPU2).
const TPU_TSTR: u32 = 0xfffeb0;
const TPU_X_TCR: u32 = 0xffff20;
const TPU_X_TIER: u32 = 0xffff24;
const TPU_X_TSR: u32 = 0xffff25;
const TPU_X_TCNT: u32 = 0xffff26;
const TPU_X_TGRA: u32 = 0xffff28;
const TPU_Y_TCR: u32 = 0xffff30;
const TPU_Y_TIER: u32 = 0xffff34;
const TPU_Y_TSR: u32 = 0xffff35;
const TPU_Y_TCNT: u32 = 0xffff36;
const TPU_Y_TGRA: u32 = 0xffff38;
/// X phase latch (16-bit write of a `step_phase_table` entry).
const LATCH_STEP_X: u32 = 0x600008;
/// Y phase latch.
const LATCH_STEP_Y: u32 = 0x600000;
/// Motor current latch: bits 3..2 X, bits 1..0 Y (00 full, 01 medium, 10 hold/low, 11 off).
const LATCH_CURRENT: u32 = 0x600010;
/// USB interrupt enable register (32-bit, big-endian); byte 0xC000C5 bit 2 = bit 18 = bulk OUT.
const USB_IER: u32 = 0xc000c4;
const USB_IER_B2: u32 = 0xc000c5;

/// TIER: TGIEA (compare-A interrupt) plus the reserved bit 6 that reads 1.
const TIER_RUN: u8 = 0x41;
const TIER_STOP: u8 = 0x40;
/// TCR: CCLR = 001 (clear TCNT on TGRA compare match), clock φ/1.
const TCR_PHI1_CLEAR_ON_TGRA: u8 = 0x20;

/// Periods at or above this do not fit TGRA ...
const PERIOD_MAX: i32 = 0xf06e;
/// ... and are counted down in chunks of this size.
const PERIOD_CHUNK: i32 = 60000;
const PERIOD_MIN: i32 = 0x212;
const ACCEL: i16 = 3000;
const RAMP_MAX: i16 = 40;
const CORNER_STOP: i16 = 250;
const TURN_FULL: i16 = 1800;

/// Base of the speed ramp table (RAM 0xffb640), for addresses found in the code.
const SPEED_RAMP_LONGS: usize = 96;

// ---- data structures -----------------------------------------------------------------------

/// One step of a solenoid kick profile: hold `da` on the D/A for `ticks` ms.
#[derive(Clone, Copy, Default, Debug)]
pub struct DaStep {
    pub ticks: i16,
    pub pad: u8,
    pub da: u8,
}

/// Per-axis part of a queued segment (offsets for X; Y is +8 / +0x14).
#[derive(Clone, Copy, Default, Debug)]
pub struct SegAxis {
    /// +0x00: 0 none, 1 ramped, 4 constant speed
    pub state: i16,
    /// +0x02: +1 / -1
    pub dir: i16,
    /// +0x04
    pub reserved: i16,
    /// +0x06: axis ramp counts
    pub ramp_steps: i16,
    /// +0x18: first period
    pub start_period: i32,
    /// +0x1c: path ramp index per axis count, 10-bit fraction
    pub ramp_rate: i32,
    /// +0x20
    pub cruise_steps: i32,
    /// +0x24: total cruise time
    pub time: i32,
    /// +0x28: ramp time at the top of the axis ramp
    pub top: i32,
}

/// Queued segment, 8 × 0x42 bytes at 0xffb7e2 (`seg_ring`).
#[derive(Clone, Copy, Default, Debug)]
pub struct Segment {
    pub ax: [SegAxis; 2],
    /// +0x10: ramp index kept at the start junction
    pub junction_idx: i16,
    /// +0x12
    pub ramp_idx: i16,
    /// +0x14: timer counts
    pub duration: i32,
    /// +0x40: D/A value for the segment, 0 = unchanged
    pub force: u8,
}

/// Junction blend record, 8 × 0x34 bytes at 0xffb9f2 (`seg_blend`); index = the later segment.
#[derive(Clone, Copy, Default, Debug)]
pub struct Blend {
    /// +0x00 / +0x06: axis state for the shortened start
    pub state: [i16; 2],
    /// +0x02 / +0x08: remaining acceleration counts
    pub accel: [i16; 2],
    /// +0x04 / +0x0a: remaining deceleration counts of the previous segment
    pub prev_decel: [i16; 2],
    /// +0x0c / +0x1c
    pub steps: [i32; 2],
    /// +0x10 / +0x20
    pub period: [i32; 2],
    /// +0x14 / +0x24
    pub time: [i32; 2],
    /// +0x18 / +0x28
    pub prev_time: [i32; 2],
    /// +0x2c
    pub t_cur: i32,
    /// +0x30
    pub t_prev: i32,
}

/// Per-axis stepper state: `axis_x` 0xffbf12, `axis_y` 0xffbf56. The state word (+0x02) is
/// `motor_busy_x/y` and the phase (+0x14) is `motor_pos_x/y`, both in `Globals`.
#[derive(Clone, Copy, Default, Debug)]
pub struct Axis {
    /// +0x04
    pub dir: i16,
    /// +0x06: TGRA address
    pub tgra: u32,
    /// +0x0a: TSR address
    pub tsr: u32,
    /// +0x0e: TIER address
    pub tier: u32,
    /// +0x12
    pub reserved: i16,
    /// +0x18: timer counts still to wait
    pub period_left: i32,
    /// +0x1c: ramp time at the previous count
    pub t_prev: i32,
    /// +0x20
    pub accel_left: i32,
    /// +0x24: path ramp index, 10-bit fraction
    pub ramp_pos: i32,
    /// +0x28
    pub ramp_rate: i32,
    /// +0x2c
    pub decel_left: i32,
    /// +0x30
    pub cruise_left: i32,
    /// +0x34: fractional period, 16-bit
    pub cruise_frac: i32,
    /// +0x38
    pub cruise_period: i32,
    /// +0x3c: starts at 0x8000
    pub frac_acc: i32,
    /// +0x40: phase latch address
    pub latch: u32,
}

/// RAM private to this subsystem (globals not in `Globals`).
pub struct State {
    /// 0xffb124 last segment D/A value (read by service `z`)
    pub da_last_force: i16,
    /// 0xffb126 force level at the last segment (read by service `z`)
    pub da_last_level: i16,
    /// 0xffb26e never written by the firmware: pen helpers flush the deferred segment while 0
    pub flush_inhibit: i16,
    /// 0xffb408
    pub solenoid_press_settle: i16,
    /// 0xffb40a
    pub solenoid_prelift_delay: i16,
    /// 0xffb40c
    pub solenoid_lift_settle: i16,
    /// 0xffb40e
    pub solenoid_level: i16,
    /// 0xffb410
    pub solenoid_down: u8,
    /// 0xffb411 set to 100 by solenoid_init, otherwise unused
    pub solenoid_ffb411: u8,
    /// 0xffb412 press profile, EEPROM 0x2c (service g7)
    pub press_profile_sel: i8,
    /// 0xffb5e8 cleared by motion_init, otherwise unused
    pub ffb5e8: i32,
    /// 0xffb5ec cleared by motion_init, otherwise unused
    pub ffb5ec: i32,
    /// 0xffb60c
    pub ramp_steps: i32,
    /// 0xffb610
    pub ramp_time: i32,
    /// 0xffb614
    pub max_subseg_len: i32,
    /// 0xffb61c
    pub last_dir_tenths: i16,
    /// 0xffb61e
    pub backlash_cur: i16,
    /// 0xffb620 X backlash, EEPROM 0x2a
    pub backlash_x: i16,
    /// 0xffb626
    pub start_speed: i16,
    /// 0xffb628
    pub ramp_steps_down: i32,
    /// 0xffb62c
    pub ramp_time_down: i32,
    /// 0xffb630
    pub max_subseg_down: i32,
    /// 0xffb634
    pub ramp_steps_up: i32,
    /// 0xffb638
    pub ramp_time_up: i32,
    /// 0xffb63c
    pub max_subseg_up: i32,
    /// 0xffb640 pairs (time, period×256), flat as in the firmware
    pub speed_ramp: [i32; SPEED_RAMP_LONGS],
    /// 0xffb7d0
    pub seg_head: i32,
    /// 0xffb7d4
    pub seg_tail: i32,
    /// 0xffb7d8
    pub speed_down: i16,
    /// 0xffb7da
    pub speed_up: i16,
    /// 0xffb7dc
    pub accel: i16,
    /// 0xffb7de
    pub speed_cur: i16,
    /// 0xffb7e0
    pub speed_start: i16,
    /// 0xffb7e2
    pub seg_ring: [Segment; 8],
    /// 0xffb9f2
    pub seg_blend: [Blend; 8],
    /// 0xffbb92
    pub corner_ramp_idx: [i16; 32],
    /// 0xffbbd2
    pub motion_loading: i16,
    /// 0xffbbd4
    pub motion_pen_state: i16,
    /// 0xffbbd8 from ROM 0x28fd2
    pub dir_force_trim: [i8; 72],
    /// 0xffbf02 jog_axis_ramp: signed speed
    jog_v: i16,
    /// 0xffbf04 jog_axis_ramp: |speed|
    jog_a: i16,
    /// 0xffbf06 jog_axis_ramp: |speed| / 5
    jog_q: i16,
    /// 0xffbf08 jog_axis_ramp: predicted position
    jog_pred: i32,
    /// 0xffbf12 / 0xffbf56
    pub axis: [Axis; 2],
    /// 0xffbf9a cleared by motion_init, otherwise unused
    pub ffbf9a: i16,
    /// 0xffc2f0 [profile][level][step], .data
    pub press_profiles: [[[DaStep; 5]; 3]; 2],
    /// 0xffc368 .data
    pub lift_profile: [DaStep; 5],
    /// 0xffc385 per media type, .data
    pub media_force_pct: [i8; 14],
    /// 0xffc39e .data
    pub ramp_steps_max: i32,
    /// 0xffc3a2 half-step phase patterns, .data
    pub step_phase_table: [u16; 32],
    /// 0xffc3e2 corner speed per 1.6° of turn, .data
    pub corner_speed_tab: [i16; 32],
}

fn da_step_at(addr: u32) -> DaStep {
    let o = (addr - rom::INIT_DATA_ADDR) as usize;
    DaStep {
        ticks: rom::be16(rom::INIT_DATA, o) as i16,
        pad: rom::INIT_DATA[o + 2],
        da: rom::INIT_DATA[o + 3],
    }
}

fn init_byte(addr: u32) -> u8 {
    rom::INIT_DATA[(addr - rom::INIT_DATA_ADDR) as usize]
}

fn init_word(addr: u32) -> u16 {
    rom::be16(rom::INIT_DATA, (addr - rom::INIT_DATA_ADDR) as usize)
}

impl Default for State {
    fn default() -> Self {
        let mut press_profiles = [[[DaStep::default(); 5]; 3]; 2];
        for (p, prof) in press_profiles.iter_mut().enumerate() {
            for (l, lvl) in prof.iter_mut().enumerate() {
                for (i, s) in lvl.iter_mut().enumerate() {
                    *s = da_step_at(0xffc2f0 + (p * 0x3c + l * 0x14 + i * 4) as u32);
                }
            }
        }
        let mut lift_profile = [DaStep::default(); 5];
        for (i, s) in lift_profile.iter_mut().enumerate() {
            *s = da_step_at(0xffc368 + (i * 4) as u32);
        }
        let mut media_force_pct = [0i8; 14];
        for (i, v) in media_force_pct.iter_mut().enumerate() {
            *v = init_byte(0xffc385 + i as u32) as i8;
        }
        let mut step_phase_table = [0u16; 32];
        for (i, v) in step_phase_table.iter_mut().enumerate() {
            *v = init_word(0xffc3a2 + (i * 2) as u32);
        }
        let mut corner_speed_tab = [0i16; 32];
        for (i, v) in corner_speed_tab.iter_mut().enumerate() {
            *v = init_word(0xffc3e2 + (i * 2) as u32) as i16;
        }
        State {
            da_last_force: 0,
            da_last_level: 0,
            flush_inhibit: 0,
            solenoid_press_settle: 0,
            solenoid_prelift_delay: 0,
            solenoid_lift_settle: 0,
            solenoid_level: 0,
            solenoid_down: 0,
            solenoid_ffb411: 0,
            press_profile_sel: 0,
            ffb5e8: 0,
            ffb5ec: 0,
            ramp_steps: 0,
            ramp_time: 0,
            max_subseg_len: 0,
            last_dir_tenths: 0,
            backlash_cur: 0,
            backlash_x: 0,
            start_speed: 0,
            ramp_steps_down: 0,
            ramp_time_down: 0,
            max_subseg_down: 0,
            ramp_steps_up: 0,
            ramp_time_up: 0,
            max_subseg_up: 0,
            speed_ramp: [0; SPEED_RAMP_LONGS],
            seg_head: 0,
            seg_tail: 0,
            speed_down: 0,
            speed_up: 0,
            accel: 0,
            speed_cur: 0,
            speed_start: 0,
            seg_ring: [Segment::default(); 8],
            seg_blend: [Blend::default(); 8],
            corner_ramp_idx: [0; 32],
            motion_loading: 0,
            motion_pen_state: 0,
            dir_force_trim: [0; 72],
            jog_v: 0,
            jog_a: 0,
            jog_q: 0,
            jog_pred: 0,
            axis: [Axis::default(); 2],
            ffbf9a: 0,
            press_profiles,
            lift_profile,
            media_force_pct,
            ramp_steps_max: rom::init_u32(0xffc39e) as i32,
            step_phase_table,
            corner_speed_tab,
        }
    }
}

// ---- arithmetic helpers (H8S runtime semantics) ------------------------------------------

/// `__divmodsi4`: signed 32-bit division, truncating.
fn div32(a: i32, b: i32) -> i32 {
    if b == 0 {
        // TODO: the runtime's result for a zero divisor is unknown; the planner never divides by 0.
        0
    } else {
        a.wrapping_div(b)
    }
}

/// `divxs.w`: 32/16 signed division, 16-bit quotient.
fn divxs(a: i32, b: i16) -> i16 {
    if b == 0 {
        0
    } else {
        a.wrapping_div(b as i32) as i16
    }
}

/// long × int as the compiler emits it: negate both when the int is negative, then multiply the
/// magnitudes, keeping the low 32 bits.
fn mul32x16(a: i32, b: i16) -> i32 {
    let (a, b) = if b < 0 {
        (a.wrapping_neg(), b.wrapping_neg())
    } else {
        (a, b)
    };
    (a as u32).wrapping_mul(b as u16 as u32) as i32
}

/// Path length without a square root: max·(1 + ~0.41 (min/max)²), error < 1 %.
fn approx_len(dx: i32, dy: i32) -> i32 {
    let (hi, lo) = if dx >= dy { (dx, dy) } else { (dy, dx) };
    if hi == 0 {
        return 0;
    }
    let r = div32(lo.wrapping_shl(8), hi);
    let m = r.wrapping_mul(0x16d).wrapping_add(0x3b00);
    let f = (((m as u32).wrapping_mul(r as u32) >> 16) as u16 as i16 as i32) + 0x400;
    ((f as u32).wrapping_mul(hi as u32) as i32) >> 10
}

/// Current bits for the X field (bits 3..2) from a cruise period in timer counts.
fn current_bits_x_segment(period: i32) -> u16 {
    if period > 80000 {
        8 // < 10 mm/s
    } else if period > 16000 {
        4 // 10..50 mm/s
    } else {
        0 // full
    }
}

impl<H: Hal> Cc100<H> {
    // ---- small helpers ------------------------------------------------------------------

    /// `speed_ramp` as the flat long array the firmware indexes.
    fn rt(&self, i: i32) -> i32 {
        if (0..SPEED_RAMP_LONGS as i32).contains(&i) {
            self.motion.speed_ramp[i as usize]
        } else {
            // TODO: past the table the firmware reads unrelated RAM; never happens with N < 40.
            0
        }
    }

    /// Ramp time at a 10-bit fractional path index (planner variant, 32-bit difference).
    fn ramp_time_at(&self, pos: i32, round: bool) -> i32 {
        let i = (pos >> 9) & 0xfffe;
        self.ramp_interp(i, pos & 0x3ff, round)
    }

    /// `T[i/2] + (T[i/2+1] − T[i/2])·frac >> 10` with `i` a flat long index.
    fn ramp_interp(&self, i: i32, frac: i32, round: bool) -> i32 {
        let t0 = self.rt(i);
        let mut p = self.rt(i + 2).wrapping_sub(t0).wrapping_mul(frac);
        if round {
            p = p.wrapping_add(0x200);
        }
        (p >> 10).wrapping_add(t0)
    }

    /// Interrupt variant (0x14c2c): the time difference is taken in 16 bits.
    fn ramp_time_at_isr(&self, pos: i32) -> i32 {
        let i = (pos >> 9) & 0xfffe;
        let t0 = self.rt(i);
        let d = (self.rt(i + 2) as u16).wrapping_sub(t0 as u16) as u32;
        let p = d.wrapping_mul((pos & 0x3ff) as u32).wrapping_add(0x200) as i32;
        t0.wrapping_add(p >> 10)
    }

    fn motors_idle(&self) -> bool {
        self.g.motor_busy_x == 0 && self.g.motor_busy_y == 0
    }

    fn ax_state(&self, a: usize) -> i16 {
        if a == 0 {
            self.g.motor_busy_x
        } else {
            self.g.motor_busy_y
        }
    }

    fn set_ax_state(&mut self, a: usize, v: i16) {
        if a == 0 {
            self.g.motor_busy_x = v;
        } else {
            self.g.motor_busy_y = v;
        }
    }

    fn bclr8(&mut self, addr: u32, bit: u8) {
        let v = self.hal.read8(addr);
        self.hal.write8(addr, v & !(1 << bit));
    }

    fn bset8(&mut self, addr: u32, bit: u8) {
        let v = self.hal.read8(addr);
        self.hal.write8(addr, v | (1 << bit));
    }

    fn write_current(&mut self) {
        let v = self.g.port600010_shadow as u16;
        self.hal.write16(LATCH_CURRENT, v);
    }

    /// Byte of the RAM block 0xffc230..0xffc4cc that holds the solenoid tables, for the indexed
    /// reads that can leave their arrays.
    fn data_byte(&self, addr: u32) -> u8 {
        let m = &self.motion;
        match addr {
            0xffc2f0..=0xffc367 => {
                let o = (addr - 0xffc2f0) as usize;
                let s = m.press_profiles[o / 0x3c][(o % 0x3c) / 0x14][(o % 0x14) / 4];
                da_byte(s, o % 4)
            }
            0xffc368..=0xffc37b => {
                let o = (addr - 0xffc368) as usize;
                da_byte(m.lift_profile[o / 4], o % 4)
            }
            0xffc37c..=0xffc383 => {
                let o = (addr - 0xffc37c) as usize;
                self.g.force_table[o / 2].to_be_bytes()[o % 2]
            }
            0xffc385..=0xffc392 => m.media_force_pct[(addr - 0xffc385) as usize] as u8,
            0xffc230..=0xffc4cb => {
                // TODO: RAM owned by other modules; its reset value is used.
                init_byte(addr)
            }
            _ => 0,
        }
    }

    fn data_word(&self, addr: u32) -> u16 {
        (self.data_byte(addr) as u16) << 8 | self.data_byte(addr + 1) as u16
    }

    /// `dir_force_trim` byte at offset `off` from 0xffbbd8. A force level of 0 reads the bytes
    /// before the table (corner_ramp_idx, motion_loading, motion_pen_state, jog_dir_x/y).
    fn dir_trim_byte(&self, off: i32) -> i8 {
        let m = &self.motion;
        if (0..72).contains(&off) {
            return m.dir_force_trim[off as usize];
        }
        let addr = (0xffbbd8i32 + off) as u32;
        let b = match addr {
            0xffbb92..=0xffbbd1 => {
                let o = (addr - 0xffbb92) as usize;
                m.corner_ramp_idx[o / 2].to_be_bytes()[o % 2]
            }
            0xffbbd2..=0xffbbd3 => m.motion_loading.to_be_bytes()[(addr - 0xffbbd2) as usize],
            0xffbbd4..=0xffbbd5 => m.motion_pen_state.to_be_bytes()[(addr - 0xffbbd4) as usize],
            0xffbbd6 => self.g.jog_dir_x,
            0xffbbd7 => self.g.jog_dir_y,
            // TODO: force levels above 3 read unrelated RAM after the table.
            _ => 0,
        };
        b as i8
    }

    /// Plan the pending point and wait until the ring is empty (inline in motion_line_to).
    fn drain_ring(&mut self) {
        if (self.motion.seg_head.wrapping_add(1) & 7) == self.motion.seg_tail && self.motors_idle()
        {
            self.motion_start_next();
        }
        if self.g.last_target_x_bl != self.g.plan_pos_x || self.g.last_target_y != self.g.plan_pos_y
        {
            let (x, y) = (self.g.last_target_x_bl, self.g.last_target_y);
            self.motion_plan_segment(x, y, TURN_FULL);
        }
        while self.motion.seg_head != self.motion.seg_tail {
            if self.motors_idle() {
                self.motion_start_next();
            } else {
                self.idle();
                self.delay_ticks(1);
            }
        }
    }

    // ---- top level ------------------------------------------------------------------------

    /// 0x1108a
    pub fn motion_flush(&mut self) {
        self.hook_nop();
        self.flush_deferred_segment();
        if self.g.overcut_pending != 0 {
            self.cutoff_overcut_restore();
            self.g.overcut_pending = 0;
        }
        self.pen_return_to_saved();
        self.motion_drain();
    }

    // ---- solenoid / force -----------------------------------------------------------------

    /// 0x178c4
    pub fn load_force_table(&mut self) {
        self.g.force_table[1] = self.eeprom_read_word(0x300008);
        self.g.force_table[2] = self.eeprom_read_word(0x30000a);
        self.g.force_table[3] = self.eeprom_read_word(0x30000c);
    }

    /// 0x17900
    pub fn solenoid_init(&mut self) -> i16 {
        self.bclr8(MSTPCRC, 5); // D/A module on
        self.hal.write8(DA_CONTROL, 0x40); // DAOE0
        self.bset8(PORT_FF0E, 1);
        self.bclr8(PORT_FF0E, 2);
        self.hal.write8(DA_SOLENOID, 0);
        self.motion.solenoid_down = 0;
        self.motion.solenoid_ffb411 = 100;
        self.motion.solenoid_level = 0;
        self.motion.solenoid_press_settle = self.eeprom_read_word(0x30002e);
        if self.motion.solenoid_press_settle == 0 {
            self.motion.solenoid_press_settle = 0x14;
        }
        self.motion.solenoid_prelift_delay = self.eeprom_read_word(0x300030);
        self.motion.solenoid_lift_settle = self.eeprom_read_word(0x300032);
        if self.motion.solenoid_lift_settle == 0 {
            self.motion.solenoid_lift_settle = 0x46;
        }
        self.motion.solenoid_lift_settle
    }

    /// 0x17992: empty hook.
    pub fn pen_select_hook(&mut self) {}

    /// Block USB bulk-OUT while the solenoid kicks.
    fn rx_block(&mut self) {
        self.g.rx_blocked = 1;
        self.bclr8(USB_IER_B2, 2); // bit 18 of 0xC000C4: bulk OUT interrupt off
        self.g.usb_ier_shadow = self.hal.read32(USB_IER);
        self.g.usb_ier_shadow |= 10;
    }

    /// 0x17c1c: tool down with D/A `level`, or up when `level` is 0.
    pub fn solenoid_set(&mut self, level: i16) -> u8 {
        let mut level = level;
        if level == 0 {
            if self.motion.solenoid_prelift_delay != 0 {
                let d = self.motion.solenoid_prelift_delay;
                self.delay_ticks(d);
            }
            self.rx_block();
            let mut i = 0u32;
            while i < 5 {
                let ticks = self.data_word(0xffc368 + i * 4) as i16;
                if ticks == 0 {
                    break;
                }
                let da = self.data_byte(0xffc368 + i * 4 + 3);
                self.hal.write8(DA_SOLENOID, da);
                self.delay_ticks(ticks);
                i += 1;
            }
            self.hal.write8(DA_SOLENOID, 0);
            self.g.rx_blocked = 0;
            let d = self.motion.solenoid_lift_settle;
            self.delay_ticks(d);
            self.motion.solenoid_down = 0;
            self.motion.solenoid_level = 0;
            return 0;
        }
        if self.g.blade_init_active == 0 && self.g.cut_force < 1 {
            let idx = self.g.media_type as i8 as i32;
            let pct = self.data_byte((0xffc385i32 + idx) as u32) as i8 as i32;
            level = level.wrapping_add(divxs(pct * level as i32, 100));
            level = level.clamp(0, 0xff);
        }
        if self.motion.solenoid_down == 1 {
            self.hal.write8(DA_SOLENOID, level as u8);
            self.motion.solenoid_level = level;
            return 1;
        }
        // press profile row: low byte of force_level minus one
        let lvl = (self.g.force_level as u8).wrapping_sub(1) as i8 as i32;
        self.rx_block();
        self.delay_ticks(1);
        let sel = self.motion.press_profile_sel as i32;
        let base = 0xffc2f0i32 + sel * 0x3c + lvl * 0x14;
        let mut i = 0i32;
        while i < 5 {
            let a = (base + i * 4) as u32;
            let ticks = self.data_word(a) as i16;
            if ticks == 0 {
                break;
            }
            let da = self.data_byte(a + 3);
            self.hal.write8(DA_SOLENOID, da); // kick
            self.delay_ticks(ticks);
            i += 1;
        }
        self.g.rx_blocked = 0;
        self.hal.write8(DA_SOLENOID, level as u8); // hold
        self.motion.solenoid_level = level;
        let d = self.motion.solenoid_press_settle;
        self.delay_ticks(d);
        self.motion.solenoid_down = 1;
        1
    }

    // ---- pens -----------------------------------------------------------------------------

    /// 0x17e8e
    pub fn pen_reset(&mut self) {
        self.g.cur_pen = 1;
        self.pen_restore();
    }

    /// 0x17ea6: remember the tool tip as the pending pen-up target.
    pub fn pen_save_position(&mut self) -> i32 {
        if self.motion.flush_inhibit == 0 {
            self.flush_deferred_segment();
        }
        if self.g.pending_up & 1 != 0 {
            return self.g.pending_up as i32;
        }
        self.g.pending_up |= 1;
        self.g.pending_up_x = self.g.cutoff_tip_x.wrapping_add(self.g.home_off_x);
        self.g.pending_up_y = self.g.cutoff_tip_y.wrapping_add(self.g.home_off_y);
        self.g.pending_up_y
    }

    /// 0x17f1e
    pub fn pen_restore(&mut self) {
        // 0x17f12: empty hook
        self.pen_return_to_saved();
    }

    /// 0x17f2e: move back to the saved position, if any.
    pub fn pen_return_to_saved(&mut self) {
        if self.motion.flush_inhibit == 0 {
            self.flush_deferred_segment();
        }
        if self.g.pending_up & 1 != 0 {
            self.g.pending_up = 0;
            let x = self.g.pending_up_x.wrapping_sub(self.g.home_off_x);
            let y = self.g.pending_up_y.wrapping_sub(self.g.home_off_y);
            self.motion_emit(x, y, 0);
            self.motion_drain();
        }
    }

    /// 0x17fac
    pub fn select_pen(&mut self, pen: i16) {
        if pen == self.g.cur_pen || !(0..=8).contains(&pen) {
            return;
        }
        self.motion_flush();
        self.wait_motion_done();
        self.pen_save_position();
        self.g.cur_pen = pen;
        self.g.cur_tool = pen;
        self.apply_pen_params();
        self.g.pen_params_dirty = 1;
        self.pen_select_hook();
        self.g.tool_off_y = 0;
        self.g.tool_off_x = 0;
        self.select_pen_params();
        self.pen_return_to_saved();
        self.solenoid_set(0);
    }

    /// 0x18020: `!` level l gives l·10 mm/s for both pen states.
    pub fn apply_pen_params(&mut self) {
        let p = self.g.cur_pen;
        if p != 0 {
            let i = (p - 1) as usize & 7;
            let v = self.g.pen_speed[i];
            // (the firmware also reads the word array after pen_speed ×5 into dead locals)
            let lvl = self.g.pen_force[i] as u8;
            self.set_force_level(lvl);
            let v10 = v.wrapping_mul(10) as u16 as u32;
            self.motion_build_profile(v10 << 16 | v10);
        }
        self.apply_force();
    }

    /// 0x180b2
    pub fn apply_force(&mut self) {
        let mut i = self.g.cur_pen.wrapping_sub(1);
        if i < 0 {
            i = 0;
        }
        let lvl = self.g.pen_force[i as usize & 7] as u8;
        self.set_force_level(lvl);
    }

    /// 0x180ec: D/A value and press-profile level from the `*` level or the `FX` force.
    pub fn set_force_level(&mut self, level: u8) {
        self.g.tool_state |= 0xf;
        let cf = self.g.cut_force;
        let f = self.g.force_table;
        if cf < 1 {
            self.g.force_da_value = self.force_level_value(level);
            self.g.force_level = level as i8 as i16;
            return;
        }
        if cf < 15 {
            let d = f[2].wrapping_sub(f[1]) as i32 * cf.wrapping_sub(2) as i32;
            self.g.force_da_value = f[1].wrapping_add(divxs(d, 8));
        } else {
            let d = f[3].wrapping_sub(f[2]) as i32 * cf.wrapping_sub(10) as i32;
            self.g.force_da_value = f[2].wrapping_add(divxs(d, 0x11));
        }
        self.g.force_level = if cf < 7 {
            1
        } else if cf < 0x13 {
            2
        } else {
            3
        };
    }

    /// 0x181da
    pub fn force_level_value(&mut self, level: u8) -> i16 {
        let mut l = level as i8;
        l = l.clamp(0, 3);
        self.g.force_table[l as usize]
    }

    /// 0x1820a
    pub fn force_hold_level(&mut self) -> i16 {
        self.g.force_table[3]
    }

    /// Common tail of the per-pen setters.
    fn pen_params_changed(&mut self) {
        self.pen_save_position();
        self.select_pen_params();
        self.pen_return_to_saved();
        self.g.pen_params_dirty = 1;
        self.pen_select_hook();
    }

    /// 0x183c0
    pub fn set_cutter_offset(&mut self, offset: i16) {
        self.motion_flush();
        let b = self.eeprom_read_byte(0x300036);
        if offset as u16 != b as u16 {
            self.eeprom_write_byte(offset as u8, 0x300036);
        }
        self.g.pen_cutter_offset = [offset; 8];
        self.pen_params_changed();
    }

    /// 0x18440
    pub fn set_cutter_offset_q(&mut self, q: i16) {
        self.motion_flush();
        self.g.pen_cutter_q = [q; 8];
        self.pen_params_changed();
    }

    /// 0x184a4
    pub fn set_blade_rotation(&mut self, angle100: i32) {
        self.motion_flush();
        self.g.pen_blade_rot = [angle100; 8];
        self.pen_params_changed();
    }

    /// 0x1850a
    pub fn set_FE(&mut self, on: i16) {
        self.motion_flush();
        let b = self.eeprom_read_byte(0x300038);
        if on as u16 != b as u16 {
            self.eeprom_write_byte(on as u8, 0x300038);
        }
        self.g.pen_FE = [on; 8];
        self.pen_params_changed();
    }

    /// 0x18598: `a` in the low word, `b` in the high word.
    pub fn set_FF(&mut self, ab: i32) {
        self.motion_flush();
        self.g.pen_FF_a = [ab as i16; 8];
        self.g.pen_FF_b = [(ab >> 16) as i16; 8];
        self.pen_params_changed();
    }

    /// 0x1860e
    pub fn select_pen_wrap(&mut self, pen: i16) {
        self.select_pen(pen);
    }

    // ---- speed profile --------------------------------------------------------------------

    /// 0x19780: build `speed_ramp` for the pen-down (low word) and pen-up (high word) speeds.
    /// Returns 0xffff in the low word when the ramp would be 40 counts or longer.
    pub fn motion_build_profile(&mut self, speeds: u32) -> i32 {
        let vd = speeds as u16 as i16;
        let vu = (speeds >> 16) as u16 as i16;
        let mut v0 = self.motion.start_speed;
        let m = &mut self.motion;
        m.speed_down = vd;
        m.speed_up = vu;
        m.accel = ACCEL;
        let vmax;
        if vu > vd {
            vmax = vu;
            if vd < v0 {
                v0 = vd;
            }
        } else {
            vmax = vd;
            if vu < v0 {
                v0 = vu;
            }
        }
        m.speed_start = v0;
        // ramp length: (v² − v0²) taken in 16 bits, ×10 in 32 bits, divxs by 3000
        let ramp = |v: i16| -> (i16, i16) {
            let d = (v as u16)
                .wrapping_mul(v as u16)
                .wrapping_sub((v0 as u16).wrapping_mul(v0 as u16));
            let p = d as i16 as i32 * 10;
            ((p / ACCEL as i32) as i16, (p % ACCEL as i32) as i16)
        };
        let (n, rem) = ramp(vmax);
        if n >= RAMP_MAX {
            return ((rem as u16 as u32) << 16 | 0xffff) as i32;
        }
        m.ramp_steps = n as i32;
        if m.ramp_steps_max < n as i32 {
            m.ramp_steps_max = n as i32;
        }
        m.ramp_steps_down = ramp(vd).0 as i32;
        m.ramp_steps_up = ramp(vu).0 as i32;

        let a = ACCEL as f64;
        let x0 = v0 as f64 / a; // v0/A
        let a0 = x0 * x0;
        let mut i: i16 = 0;
        while (i as i32) <= m.ramp_steps.wrapping_add(8) {
            let s2 = ((i as f64 + 0.5) / 10.0) / a; // 2·s/A, s = (i+0.5)/20 mm
            let t = crate::fmath::sqrt(a0 + s2) - x0; // seconds from v0
            let tv = (t * 16_000_000.0 + 0.5) as i32;
            let pv = (2.048e8 / (a * t + v0 as f64) + 0.5) as i32;
            let k = i as usize * 2;
            if k + 1 < SPEED_RAMP_LONGS {
                m.speed_ramp[k] = tv;
                m.speed_ramp[k + 1] = pv;
            }
            i = i.wrapping_add(1);
        }
        let rd = m.ramp_steps_down;
        let ru = m.ramp_steps_up;
        let td = self.rt(rd.wrapping_mul(2));
        let tu = self.rt(ru.wrapping_mul(2));
        let m = &mut self.motion;
        m.ramp_time_down = td;
        m.ramp_time_up = tu;
        m.max_subseg_down = (vd as i32 * 0x640).min(100000);
        m.max_subseg_up = (vu as i32 * 0x640).min(100000);
        let mut rem = 0i16;
        for k in 0..32 {
            let c = m.corner_speed_tab[k];
            let p = c.wrapping_mul(10) as i32 * c as i32;
            m.corner_ramp_idx[k] = (p / ACCEL as i32) as i16;
            rem = (p % ACCEL as i32) as i16;
        }
        ((rem as u16 as u32) << 16) as i32
    }

    // ---- planner --------------------------------------------------------------------------

    /// 0x19acc: plan the pending point and wait until everything has moved.
    pub fn motion_drain(&mut self) {
        self.drain_ring();
        while !self.motors_idle() {
            self.idle();
            self.delay_ticks(1);
        }
    }

    /// 0x19b9c: queue a move to (x, y) in counts. Returns the direction in 0.1°.
    pub fn motion_line_to(&mut self, x: i32, y: i32, pen_down: i16) -> i16 {
        self.idle_timer_reset();
        let pen = (pen_down != 0) as i16;
        if pen != self.motion.motion_pen_state {
            // inline drain without the final wait for the motors
            self.drain_ring();
            self.motion.motion_pen_state = pen;
        }
        let dx = (self.motion.backlash_cur as i32)
            .wrapping_sub(self.g.plan_pos_x)
            .wrapping_add(x);
        let dy = y.wrapping_sub(self.g.plan_pos_y);
        let dir = self.atan_tenths(dy, dx);
        if dx == 0 && dy == 0 {
            return 0;
        }
        let mut turn: i16;
        if self.motion.seg_head == self.motion.seg_tail {
            turn = TURN_FULL;
        } else {
            turn = dir.wrapping_sub(self.motion.last_dir_tenths);
            if turn < 0 {
                turn = turn.wrapping_neg();
            }
            if turn > 1800 && turn <= 3600 {
                turn = 3600 - turn;
            }
            if turn > CORNER_STOP {
                if dx.wrapping_abs() < 0x51 {
                    if self.motors_idle() {
                        self.motion_start_next();
                    }
                } else {
                    self.motion_drain(); // sharp corner on a long move: stop
                }
            }
        }
        let m = &mut self.motion;
        if pen == 0 {
            m.ramp_steps = m.ramp_steps_up;
            m.max_subseg_len = m.max_subseg_up;
            m.ramp_time = m.ramp_time_up;
            m.speed_cur = m.speed_up;
        } else {
            m.ramp_steps = m.ramp_steps_down;
            m.max_subseg_len = m.max_subseg_down;
            m.ramp_time = m.ramp_time_down;
            m.speed_cur = m.speed_down;
        }
        // X backlash: the offset goes toward 0 (moving -X) or backlash_x (moving +X)
        if dx != 0 {
            let want = if dx < 1 { 0 } else { self.motion.backlash_x };
            if self.motion.backlash_cur != want {
                if turn >= CORNER_STOP {
                    if dx.wrapping_abs() < dy.wrapping_abs().wrapping_mul(2) && pen != 0 {
                        // take up the play first
                        let tx = (want as i32).wrapping_add(self.g.last_target_x);
                        let ty = self.g.last_target_y;
                        self.motion_plan_segment(tx, ty, TURN_FULL);
                    }
                    turn = TURN_FULL;
                    self.motion.backlash_cur = want;
                } else {
                    let step = if dx.wrapping_abs() < 3 { 1 } else { 2 };
                    let m = &mut self.motion;
                    if want > m.backlash_cur {
                        m.backlash_cur = m.backlash_cur.wrapping_add(step);
                        if m.backlash_cur > m.backlash_x {
                            m.backlash_cur = m.backlash_x;
                        }
                    } else {
                        m.backlash_cur = m.backlash_cur.wrapping_sub(step);
                        if m.backlash_cur < 0 {
                            m.backlash_cur = 0;
                        }
                    }
                }
            }
        }
        let tx = (self.motion.backlash_cur as i32).wrapping_add(x);
        self.g.last_target_x_bl = tx;
        self.motion_plan_segment(tx, y, turn);
        if pen == 0 && self.motors_idle() {
            self.motion_start_next();
        }
        self.g.last_target_x = x;
        self.g.last_target_y = y;
        self.motion.last_dir_tenths = dir;
        dir
    }

    /// Fill one axis of a record (0x1a390 / 0x1a654). Returns false when nothing was planned.
    fn plan_axis(
        &self,
        sa: &mut SegAxis,
        d: i32,
        dir: i16,
        a: i32,
        n: i16,
        tn: i32,
        cruise_t: i32,
        duration: i32,
    ) {
        if d == 0 {
            sa.state = 0;
            sa.ramp_steps = 0;
            sa.cruise_steps = 0;
            return;
        }
        let rs = ((n as f64) * (d as f64) / (a as f64)) as i32 as i16;
        sa.ramp_steps = rs;
        if rs == 0 {
            // too short to ramp: constant speed for the whole axis move
            sa.cruise_steps = d;
            sa.time = duration;
            sa.start_period = div32(duration, d);
            sa.top = 0;
            sa.dir = dir;
            sa.reserved = 0;
            sa.state = 4;
            return;
        }
        sa.cruise_steps = d.wrapping_sub(rs as i32 * 2);
        sa.dir = dir;
        sa.ramp_rate = div32((d >> 1).wrapping_add(a.wrapping_shl(10)), d);
        sa.start_period = self.ramp_time_at(sa.ramp_rate, true);
        let top = self.ramp_time_at(mul32x16(sa.ramp_rate, rs), true);
        sa.time = tn.wrapping_sub(top).wrapping_mul(2).wrapping_add(cruise_t);
        sa.top = top;
        sa.state = 1;
    }

    /// 0x19f8c: plan the move from plan_pos to (x, y). `max_angle` = turn at the start (0.1°).
    pub fn motion_plan_segment(&mut self, x: i32, y: i32, max_angle: i16) -> u32 {
        let mut turn = max_angle;
        let mut resonance_checked = false;
        let save_steps = self.motion.ramp_steps;
        let save_time = self.motion.ramp_time;
        let save_max = self.motion.max_subseg_len;
        let dir_tenths = self.atan_tenths(
            y.wrapping_sub(self.g.plan_pos_y),
            x.wrapping_sub(self.g.plan_pos_x),
        );

        'again: loop {
            let mut sx: i16 = 1;
            let mut sy: i16 = 1;
            let mut dx = x.wrapping_sub(self.g.plan_pos_x);
            if dx < 0 {
                dx = dx.wrapping_neg();
                sx = -1;
            }
            let mut dy = y.wrapping_sub(self.g.plan_pos_y);
            if dy < 0 {
                dy = dy.wrapping_neg();
                sy = -1;
            }
            let mut a = approx_len(dx, dy);
            if a == 0 {
                return 0xffff;
            }
            let mut parts: i16 = if a > self.motion.max_subseg_len {
                (div32(a, self.motion.max_subseg_len) as i16).wrapping_add(1)
            } else {
                0
            };
            let mut rem_x = dx;
            let mut rem_y = dy;
            let bucket0 = dir_tenths / 150;

            loop {
                let h = (self.motion.seg_head & 7) as usize;
                let mut s = self.motion.seg_ring[h];
                if parts != 0 {
                    dx = div32(rem_x, parts as i32);
                    dy = div32(rem_y, parts as i32);
                    a = approx_len(dx, dy);
                    parts -= 1;
                }
                let (n, tn) = if (a >> 2) <= self.motion.ramp_steps {
                    let n = (a >> 2) as i16;
                    (n, self.rt(n as i32 * 2))
                } else {
                    (self.motion.ramp_steps as i16, self.motion.ramp_time)
                };
                let cruise = a.wrapping_sub(n as i32 * 2);
                let p_n = self.rt(n as i32 * 2 + 1);
                let cruise_t = ((cruise as f64) * (p_n as f64) / 256.0) as i32;
                let duration = tn.wrapping_mul(2).wrapping_add(cruise_t);
                if parts != 0 {
                    rem_x = rem_x.wrapping_sub(dx);
                    rem_y = rem_y.wrapping_sub(dy);
                }

                // direction-dependent force trim, only with the cutter offset and the tool down
                let lvl = self.motion.solenoid_level;
                s.force = if lvl == 0 {
                    0
                } else if self.g.cutoff_radius == 0 {
                    lvl as u8
                } else {
                    let mut b = bucket0;
                    if b < 0 {
                        b -= 1;
                    }
                    b += 12;
                    b = b.clamp(0, 23);
                    let off = self.g.force_level.wrapping_sub(1) as i32 * 24 + b as i32;
                    let trim = self.dir_trim_byte(off) as i16;
                    let prod = (trim as u16 as u32).wrapping_mul(lvl as u16 as u32) as u16;
                    (lvl as u8).wrapping_add((prod << 1 >> 8) as u8)
                };
                self.motion.da_last_level = self.g.force_level;
                self.motion.da_last_force = s.force as i16;

                let mut sa = s.ax[0];
                self.plan_axis(&mut sa, dx, sx, a, n, tn, cruise_t, duration);
                s.ax[0] = sa;
                if dx != 0 && !resonance_checked && s.ax[0].cruise_steps != 0 {
                    resonance_checked = true;
                    let p = div32(s.ax[0].time, s.ax[0].cruise_steps);
                    // X resonance band: average X period 22858..39999 counts (X 20..35 mm/s)
                    if p < 40000 && p > 0x5949 {
                        let v = div32(mul32x16(p, self.motion.speed_cur), 40000) as i16;
                        let mut st = self.motion.speed_start;
                        if v < st {
                            st = v;
                        }
                        let d = (v as u16)
                            .wrapping_mul(v as u16)
                            .wrapping_sub((st as u16).wrapping_mul(st as u16));
                        let rs = divxs(d as i16 as i32 * 10, self.motion.accel) as i32;
                        self.motion.seg_ring[h] = s;
                        self.motion.ramp_time = self.rt(rs.wrapping_mul(2));
                        self.motion.ramp_steps = rs;
                        self.motion.max_subseg_len = (v as i32 * 0x640).min(100000);
                        continue 'again; // re-plan at the lower speed
                    }
                }
                let mut sa = s.ax[1];
                self.plan_axis(&mut sa, dy, sy, a, n, tn, cruise_t, duration);
                s.ax[1] = sa;

                self.g.plan_pos_x = self.g.plan_pos_x.wrapping_add(mul32x16(dx, s.ax[0].dir));
                self.g.plan_pos_y = self.g.plan_pos_y.wrapping_add(mul32x16(dy, s.ax[1].dir));
                s.ramp_idx = n;

                let j = if self.motion.seg_head == self.motion.seg_tail || turn >= CORNER_STOP {
                    0
                } else {
                    self.blend_junction(h, &s, n, tn, cruise, turn)
                };
                s.junction_idx = j;
                s.duration = duration;
                self.motion.seg_ring[h] = s;

                let next = self.motion.seg_head.wrapping_add(1) & 7;
                while next == self.motion.seg_tail {
                    // ring full
                    if self.motors_idle() {
                        self.motion_start_next();
                    } else {
                        self.idle();
                        self.delay_ticks(5);
                    }
                }
                if self.motors_idle() {
                    let mut q = self.motion.seg_head.wrapping_sub(self.motion.seg_tail);
                    if q < 0 {
                        q += 8;
                    }
                    if q > 2 {
                        self.motion_start_next();
                    }
                }
                self.motion.seg_head = next;
                if parts == 0 {
                    self.motion.ramp_steps = save_steps;
                    self.motion.ramp_time = save_time;
                    self.motion.max_subseg_len = save_max;
                    return save_max as u32 & 0xffff_0000;
                }
                turn = 0; // sub-segments join straight
            }
        }
    }

    /// Junction blend (0x1a8a4..0x1ae48): fills `seg_blend[h]` and returns the junction ramp
    /// index (the speed kept through the corner), 0 for a full stop.
    fn blend_junction(
        &mut self,
        h: usize,
        cur: &Segment,
        n: i16,
        tn: i32,
        cruise: i32,
        turn: i16,
    ) -> i16 {
        let ph = ((self.motion.seg_head as u16).wrapping_sub(1) & 7) as usize;
        let prev = self.motion.seg_ring[ph];
        let np = prev.ramp_idx;
        let mut j = if n > np { np } else { n };
        let ci = turn >> 4;
        let c = if (0..32).contains(&ci) {
            self.motion.corner_ramp_idx[ci as usize]
        } else {
            0
        };
        if c < j {
            j = c;
        }
        if j == 0 {
            return 0;
        }
        let mut b = self.motion.seg_blend[h];
        let k = (self.rt(n as i32 * 2 + 1) >> 5).wrapping_mul((j as i32).wrapping_add(cruise)) >> 3;

        let ramped = |st: i16| st == 1 || st == 2;
        if np == j {
            b.prev_decel = [0, 0];
            b.prev_time[0] = prev.ax[0].top >> 1;
            b.prev_time[1] = prev.ax[1].top >> 1;
        } else {
            let dj = np.wrapping_sub(j);
            if ramped(prev.ax[0].state) {
                b.prev_decel[0] = divxs(prev.ax[0].ramp_steps as i32 * dj as i32, np);
                let p = div32(prev.ax[0].time, prev.ax[0].cruise_steps);
                b.prev_time[0] = mul32x16(p, prev.ax[0].ramp_steps.wrapping_sub(b.prev_decel[0]));
            } else {
                b.prev_decel[0] = 0;
                b.prev_time[0] = if ramped(prev.ax[1].state) {
                    // uses the Y record and the stale Y value of this blend record
                    let p = div32(prev.ax[1].time, prev.ax[1].cruise_steps);
                    mul32x16(p, prev.ax[1].ramp_steps.wrapping_sub(b.prev_decel[1]))
                } else {
                    0
                };
            }
            if ramped(prev.ax[1].state) {
                let prod =
                    (prev.ax[1].ramp_steps as u16 as u32).wrapping_mul(dj as u16 as u32) as u16;
                b.prev_decel[1] = divxs(prod as i16 as i32 * 2, np) >> 1;
                let p = div32(prev.ax[1].time, prev.ax[1].cruise_steps);
                b.prev_time[1] = mul32x16(p, prev.ax[1].ramp_steps.wrapping_sub(b.prev_decel[1]));
            } else {
                b.prev_decel[1] = 0;
                b.prev_time[1] = b.prev_time[0];
            }
        }
        b.t_prev = self
            .rt(j as i32 * 2)
            .wrapping_sub(mul32x16(self.rt(np as i32 * 2 + 1), j) >> 8);
        let t_end = tn.wrapping_add(k);

        if n == j {
            b.accel = [0, 0];
            b.time[0] = cur.ax[0].top >> 1;
            b.time[1] = cur.ax[1].top >> 1;
            for i in 0..2 {
                if cur.ax[i].state == 1 {
                    b.steps[i] = cur.ax[i]
                        .cruise_steps
                        .wrapping_add(cur.ax[i].ramp_steps as i32);
                    b.period[i] = div32(t_end, b.steps[i]);
                    b.state[i] = 2;
                }
            }
        } else {
            for i in 0..2 {
                let ca = cur.ax[i];
                if ca.state != 1 {
                    continue;
                }
                b.accel[i] = divxs(ca.ramp_steps as i32 * n.wrapping_sub(j) as i32, n);
                b.steps[i] = ca
                    .cruise_steps
                    .wrapping_add(ca.ramp_steps.wrapping_sub(b.accel[i]) as i32);
                let p = div32(ca.time, ca.cruise_steps);
                b.time[i] = mul32x16(p, ca.ramp_steps.wrapping_sub(b.accel[i]));
                let idx2 = (ca.ramp_rate >> 10).wrapping_add(j as i32).wrapping_shl(1);
                let v = if idx2 > self.motion.ramp_steps.wrapping_shl(1) {
                    b.accel[i] = 0;
                    b.time[i] = ca.top >> 1;
                    b.steps[i] = ca.cruise_steps.wrapping_add(ca.ramp_steps as i32);
                    div32(t_end, b.steps[i])
                } else {
                    self.ramp_interp(idx2, ca.ramp_rate & 0x3ff, false)
                        .wrapping_sub(self.rt(j as i32 * 2))
                };
                b.period[i] = v;
                b.state[i] = if b.accel[i] == 0 { 2 } else { 1 };
            }
        }
        b.t_cur = self
            .rt(j as i32 * 2)
            .wrapping_sub(mul32x16(self.rt(n as i32 * 2 + 1), j) >> 8);
        self.motion.seg_blend[h] = b;
        j
    }

    /// 0x1af28: orphan, superseded by the clears in motion_init.
    pub fn motion_clear_counters(&mut self) {
        self.g.motor_pos_x = 0;
        self.g.plan_pos_x = 0;
        self.g.last_target_x = 0;
        self.g.last_target_x_bl = 0;
        self.g.motor_pos_y = 0;
        self.g.plan_pos_y = 0;
        self.g.last_target_y = 0;
    }

    /// 0x1af64
    pub fn motion_init(&mut self) {
        self.bclr8(MSTPCRA, 5); // TPU on
        self.motion.start_speed = 10;
        self.motion.motion_loading = 1;
        let b = self.eeprom_read_byte(0x30002a) as i16;
        self.motion.backlash_cur = b;
        self.motion.backlash_x = b;
        self.motion.backlash_cur = 0;
        self.motion.ffbf9a = 0;
        self.g.last_target_x_bl = 0;
        self.g.last_target_y = 0;
        self.g.last_target_x = 0;
        self.motion.ffb5ec = 0;
        self.motion.ffb5e8 = 0;
        self.g.plan_pos_y = 0;
        self.g.plan_pos_x = 0;
        self.motion.motion_pen_state = 0;
        self.motion.seg_tail = 0;
        self.motion.seg_head = 0;
        let p0 = self.motion.step_phase_table[0];
        self.hal.write16(LATCH_STEP_X, p0);
        self.hal.write16(LATCH_STEP_Y, p0);
        self.hal.write8(TPU_Y_TCR, TCR_PHI1_CLEAR_ON_TGRA);
        self.hal.write8(TPU_X_TCR, TCR_PHI1_CLEAR_ON_TGRA);
        self.motion_build_profile(0x0064_0064); // 100 mm/s up and down
        self.g.motor_busy_y = 0;
        self.g.motor_busy_x = 0;
        self.motion.axis[1].reserved = 0;
        self.motion.axis[0].reserved = 0;
        self.g.motor_pos_y = 0;
        self.g.motor_pos_x = 0;
        let ax = &mut self.motion.axis;
        ax[0].tgra = TPU_X_TGRA;
        ax[1].tgra = TPU_Y_TGRA;
        ax[0].tsr = TPU_X_TSR;
        ax[1].tsr = TPU_Y_TSR;
        ax[0].tier = TPU_X_TIER;
        ax[1].tier = TPU_Y_TIER;
        ax[0].latch = LATCH_STEP_X;
        ax[1].latch = LATCH_STEP_Y;
        self.g.jog_keys = 0;
        self.g.jog_dir_y = 0;
        self.g.jog_dir_x = 0;
        self.g.jog_speed_y = 0;
        self.g.jog_speed_x = 0;
        self.g.jog_run_y = 0;
        self.g.jog_run_x = 0;
        self.g.jog_period_left_y = 0;
        self.g.jog_period_left_x = 0;
        self.g.port600010_shadow = 0x0a;
        self.hal.write16(LATCH_CURRENT, 0x0a);
        for (i, v) in self.motion.dir_force_trim.iter_mut().enumerate() {
            *v = rom::MOTION_TABLE[i] as i8;
        }
    }

    // ---- segment start and current control ------------------------------------------------

    /// 0x1b162: take the next record from the ring and start both axes.
    pub fn motion_start_next(&mut self) -> u32 {
        if self.motion.seg_head == self.motion.seg_tail {
            self.g.port600010_shadow = 0x0a; // both axes hold current
            self.hal.write16(LATCH_CURRENT, 0x0a);
            return 0xaffff;
        }
        let t = (self.motion.seg_tail & 7) as usize;
        let s = self.motion.seg_ring[t];
        let bl = self.motion.seg_blend[t];
        self.motion.motion_loading = 1;
        let mut dur = s.duration;
        let mut atime = [s.ax[0].time, s.ax[1].time];
        for i in 0..2 {
            let ax = &mut self.motion.axis[i];
            ax.dir = s.ax[i].dir;
            ax.reserved = s.ax[i].reserved;
            ax.ramp_rate = s.ax[i].ramp_rate;
            ax.frac_acc = 0x8000;
            ax.decel_left = s.ax[i].ramp_steps as i32;
            ax.period_left = s.ax[i].start_period;
        }
        self.g.motor_busy_x = s.ax[0].state;
        self.g.motor_busy_y = s.ax[1].state;
        let j = s.junction_idx;
        if j == 0 {
            for i in 0..2 {
                let ax = &mut self.motion.axis[i];
                ax.ramp_pos = ax.ramp_rate;
                ax.t_prev = s.ax[i].start_period;
                ax.accel_left = s.ax[i].ramp_steps as i32;
                ax.cruise_left = s.ax[i].cruise_steps;
            }
        } else {
            for i in 0..2 {
                if self.ax_state(i) == 1 {
                    // start inside the ramp at the junction speed
                    let rs2 = self.motion.ramp_steps.wrapping_shl(1);
                    let ax = &mut self.motion.axis[i];
                    ax.period_left = bl.period[i];
                    ax.ramp_pos = (j as i32 * 0x400).wrapping_add(ax.ramp_rate);
                    let mut idx = (ax.ramp_pos >> 10).wrapping_shl(1);
                    let mut frac = ax.ramp_pos & 0x3ff;
                    if idx > rs2 {
                        let r = self.motion.ramp_steps;
                        self.motion.axis[i].ramp_pos = r.wrapping_shl(10);
                        idx = r.wrapping_shl(1);
                        frac = 0;
                    }
                    let tp = self.ramp_interp(idx, frac, false);
                    let ax = &mut self.motion.axis[i];
                    ax.t_prev = tp;
                    ax.cruise_left = bl.steps[i];
                    ax.accel_left = bl.accel[i] as i32;
                    self.set_ax_state(i, bl.state[i]);
                    atime[i] = atime[i].wrapping_add(bl.time[i]);
                } else {
                    let ax = &mut self.motion.axis[i];
                    ax.period_left = s.ax[i].start_period;
                    ax.t_prev = s.ax[i].start_period;
                    ax.decel_left = s.ax[i].ramp_steps as i32;
                    ax.accel_left = s.ax[i].ramp_steps as i32;
                    ax.cruise_left = s.ax[i].cruise_steps;
                    ax.ramp_pos = ax.ramp_rate;
                }
            }
            dur = dur.wrapping_sub(bl.t_cur);
        }

        // blend into the next segment: shorten this deceleration
        let nt = ((self.motion.seg_tail as u16).wrapping_add(1) & 7) as i32;
        let nj = if self.motion.seg_head == nt {
            0
        } else {
            self.motion.seg_ring[nt as usize].junction_idx
        };
        if nj != 0 {
            let nb = self.motion.seg_blend[nt as usize];
            for i in 0..2 {
                let ax = &mut self.motion.axis[i];
                ax.decel_left = nb.prev_decel[i] as i32;
                ax.cruise_left = ax
                    .cruise_left
                    .wrapping_add((s.ax[i].ramp_steps as i32).wrapping_sub(ax.decel_left));
            }
            dur = dur.wrapping_sub(nb.t_prev);
            for i in 0..2 {
                if self.ax_state(i) == 2 && self.motion.axis[i].decel_left == 0 {
                    self.set_ax_state(i, 4);
                } else {
                    atime[i] = atime[i].wrapping_add(nb.prev_time[i]);
                }
            }
        }

        // cruise period with a 16-bit fractional part
        for i in 0..2 {
            let st = self.ax_state(i);
            let ax = &mut self.motion.axis[i];
            if st != 0 && ax.cruise_left != 0 {
                if st == 4 {
                    atime[i] = dur;
                    ax.cruise_period = div32(dur, ax.cruise_left);
                    ax.period_left = ax.cruise_period;
                } else {
                    ax.cruise_period = div32(atime[i], ax.cruise_left);
                }
                let r = atime[i].wrapping_sub(ax.cruise_period.wrapping_mul(ax.cruise_left));
                ax.cruise_frac = div32(r.wrapping_shl(12), ax.cruise_left).wrapping_shl(4);
            }
        }

        // the axis with fewer counts starts half a cruise period early
        let total = |a: &Axis| {
            a.accel_left
                .wrapping_add(a.cruise_left)
                .wrapping_add(a.decel_left)
        };
        let i = if total(&self.motion.axis[0]) > total(&self.motion.axis[1]) {
            1
        } else {
            0
        };
        let ax = &mut self.motion.axis[i];
        ax.period_left = ax.period_left.wrapping_sub(ax.cruise_period >> 1);
        if ax.period_left < PERIOD_MIN {
            ax.period_left = PERIOD_MIN;
        }

        self.motion.seg_tail = nt;
        self.hal.write8(TPU_Y_TIER, TIER_STOP);
        self.hal.write8(TPU_X_TIER, TIER_STOP);
        self.hal.write16(TPU_Y_TCNT, 0);
        self.hal.write16(TPU_X_TCNT, 0);
        self.bclr8(TPU_X_TSR, 0);
        self.bclr8(TPU_Y_TSR, 0);

        // (axis, current mask, shift of the X-style bits, TSTR bit, TGRA, TIER)
        let regs = [
            (0xf3u16, 0u32, 1u8, TPU_X_TGRA, TPU_X_TIER),
            (0xfc, 2, 2, TPU_Y_TGRA, TPU_Y_TIER),
        ];
        for (i, &(mask, shift, cst, tgra, tier)) in regs.iter().enumerate() {
            let hold_off = self.g.motor_hold_off != 0;
            if self.ax_state(i) != 0 {
                let mut sh = self.g.port600010_shadow as u16 & mask;
                let ax = self.motion.axis[i];
                if !hold_off && ax.cruise_left != 0 {
                    sh |= current_bits_x_segment(ax.cruise_period) >> shift;
                }
                self.g.port600010_shadow = sh as i16;
                self.write_current();
                let ax = &mut self.motion.axis[i];
                let p = if ax.period_left < PERIOD_MAX {
                    let p = ax.period_left;
                    ax.period_left = 0;
                    p
                } else {
                    ax.period_left = ax.period_left.wrapping_sub(PERIOD_CHUNK);
                    PERIOD_CHUNK
                };
                self.hal.write16(tgra, p as u16);
                self.bset8(TPU_TSTR, cst);
                self.hal.write8(tier, TIER_RUN);
            } else {
                let mut sh = self.g.port600010_shadow as u16 & mask;
                if !hold_off {
                    sh |= 8 >> shift; // hold current
                }
                self.g.port600010_shadow = sh as i16;
                self.write_current();
                self.bclr8(TPU_TSTR, cst);
                self.motion.axis[i].period_left = 0;
            }
        }
        if s.force != 0 {
            self.hal.write8(DA_SOLENOID, s.force);
        }
        self.motion.motion_loading = 0;
        0
    }

    // ---- stepper interrupts ---------------------------------------------------------------

    fn axis_step(&mut self, a: usize) {
        let dir = self.motion.axis[a].dir as i32;
        let ph = if a == 0 {
            self.g.motor_pos_x = self.g.motor_pos_x.wrapping_add(dir);
            self.g.motor_pos_x
        } else {
            self.g.motor_pos_y = self.g.motor_pos_y.wrapping_add(dir);
            self.g.motor_pos_y
        };
        let v = self.motion.step_phase_table[(ph & 0x1f) as usize];
        let latch = self.motion.axis[a].latch;
        self.hal.write16(latch, v);
    }

    /// 0x14b5e `axis_profile_step`: per-count state machine; programs the next compare value.
    fn axis_profile_step(&mut self, a: usize) {
        let tsr = self.motion.axis[a].tsr;
        self.bclr8(tsr, 0);
        let st = self.ax_state(a);
        let tier = self.motion.axis[a].tier;
        let mut decel = false;
        if self.motion.axis[a].period_left == 0 && (st as u16 >> 8) == 0 {
            match st & 0xff {
                0 => {
                    self.motion.axis[a].period_left = 0xffff;
                    self.hal.write8(tier, TIER_STOP);
                    return;
                }
                1 => {
                    // accelerate
                    self.axis_step(a);
                    let ax = &mut self.motion.axis[a];
                    ax.accel_left = ax.accel_left.wrapping_sub(1);
                    if ax.accel_left > 0 {
                        ax.ramp_pos = ax.ramp_pos.wrapping_add(ax.ramp_rate);
                        let pos = ax.ramp_pos;
                        let t = self.ramp_time_at_isr(pos);
                        let ax = &mut self.motion.axis[a];
                        ax.period_left = t.wrapping_sub(ax.t_prev);
                        ax.t_prev = t;
                    } else if ax.cruise_left != 0 {
                        ax.period_left = ax.cruise_period;
                        self.set_ax_state(a, 2);
                    } else {
                        self.set_ax_state(a, 3);
                        decel = true;
                    }
                }
                2 => {
                    // cruise
                    self.axis_step(a);
                    let ax = &mut self.motion.axis[a];
                    ax.period_left = ax.cruise_period;
                    ax.frac_acc = ax.frac_acc.wrapping_add(ax.cruise_frac);
                    if ax.frac_acc > 0xffff {
                        ax.period_left = ax.period_left.wrapping_add(1);
                        ax.frac_acc &= 0xffff;
                    }
                    ax.cruise_left = ax.cruise_left.wrapping_sub(1);
                    if ax.cruise_left < 1 {
                        let ns = if ax.decel_left == 0 { 0 } else { 3 };
                        self.set_ax_state(a, ns);
                    }
                }
                3 => {
                    // decelerate
                    self.axis_step(a);
                    decel = true;
                }
                4 => {
                    // constant speed to the end
                    self.axis_step(a);
                    let ax = &mut self.motion.axis[a];
                    ax.cruise_left = ax.cruise_left.wrapping_sub(1);
                    if ax.cruise_left < 1 {
                        self.hal.write8(tier, TIER_STOP);
                        self.set_ax_state(a, 0);
                    }
                    let ax = &mut self.motion.axis[a];
                    ax.period_left = ax.cruise_period;
                    ax.frac_acc = ax.frac_acc.wrapping_add(ax.cruise_frac);
                    if ax.frac_acc > 0xffff {
                        ax.period_left = ax.period_left.wrapping_add(1);
                        ax.frac_acc &= 0xffff;
                    }
                }
                _ => {}
            }
        }
        if decel {
            let ax = &mut self.motion.axis[a];
            ax.decel_left = ax.decel_left.wrapping_sub(1);
            if ax.decel_left < 1 {
                self.hal.write8(tier, TIER_STOP);
                self.set_ax_state(a, 0);
            }
            let ax = &mut self.motion.axis[a];
            ax.ramp_pos = ax.ramp_pos.wrapping_sub(ax.ramp_rate);
            let pos = ax.ramp_pos;
            let t = self.ramp_time_at_isr(pos);
            let ax = &mut self.motion.axis[a];
            ax.period_left = ax.t_prev.wrapping_sub(t);
            ax.t_prev = t;
        }
        // program the next compare value, long periods in chunks
        let ax = &mut self.motion.axis[a];
        let p = if ax.period_left < PERIOD_MAX {
            ax.period_left
        } else {
            PERIOD_CHUNK
        };
        ax.period_left = ax.period_left.wrapping_sub(p);
        let tgra = ax.tgra;
        self.hal.write16(tgra, p as u16);
    }

    /// Common body of the two compare interrupts.
    fn timer_axis_isr(&mut self, a: usize) {
        let (tsr, other_tsr) = if a == 0 {
            (TPU_X_TSR, TPU_Y_TSR)
        } else {
            (TPU_Y_TSR, TPU_X_TSR)
        };
        self.bclr8(tsr, 0);
        if self.motion.motion_loading == 0 && self.ax_state(a) != 0 {
            self.axis_profile_step(a);
            // the other axis' compare is already pending: service it here (keeps lockstep)
            if self.hal.read8(other_tsr) & 1 != 0 && self.ax_state(1 - a) != 0 {
                self.axis_profile_step(1 - a);
            }
            if self.motors_idle() {
                self.motion_start_next();
            }
        }
    }

    /// 0x1bc6a: X compare interrupt (TPU1 TGIA).
    pub fn timer_x_isr(&mut self) {
        if self.g.jog_dir_x != 0 {
            self.jog_x_step();
            return;
        }
        self.timer_axis_isr(0);
    }

    /// 0x1bcc4: Y compare interrupt (TPU2 TGIA).
    pub fn timer_y_isr(&mut self) {
        if self.g.jog_dir_y != 0 {
            self.jog_y_step();
            return;
        }
        self.timer_axis_isr(1);
    }

    /// Jog interrupt body (0x1bd1e X / 0x1bf32 Y). Speed `jog_speed` gives 5·jog_speed mm/s.
    fn jog_step(&mut self, a: usize) {
        let (tsr, tgra, tier, latch, mask, shift, cst) = if a == 0 {
            (
                TPU_X_TSR,
                TPU_X_TGRA,
                TPU_X_TIER,
                LATCH_STEP_X,
                0xf3u16,
                0u32,
                1u8,
            )
        } else {
            (TPU_Y_TSR, TPU_Y_TGRA, TPU_Y_TIER, LATCH_STEP_Y, 0xfc, 2, 2)
        };
        self.bclr8(tsr, 0);
        let left = if a == 0 {
            self.g.jog_period_left_x
        } else {
            self.g.jog_period_left_y
        };
        if left != 0 {
            // long period in chunks
            let nl = if left as u32 > PERIOD_MAX as u32 {
                self.hal.write16(tgra, PERIOD_CHUNK as u16);
                left - PERIOD_CHUNK
            } else {
                self.hal.write16(tgra, left as u16);
                0
            };
            self.set_jog_left(a, nl);
            return;
        }
        let pos = if a == 0 {
            self.g.motor_pos_x = self
                .g
                .motor_pos_x
                .wrapping_add(self.g.jog_dir_x as i8 as i32);
            self.g.motor_pos_x
        } else {
            self.g.motor_pos_y = self
                .g
                .motor_pos_y
                .wrapping_add(self.g.jog_dir_y as i8 as i32);
            self.g.motor_pos_y
        };
        let v = self.motion.step_phase_table[(pos & 0x1f) as usize];
        self.hal.write16(latch, v);

        let speed = if a == 0 {
            self.g.jog_speed_x
        } else {
            self.g.jog_speed_y
        };
        let mut idx = if a == 0 {
            self.g.jog_ramp_idx_x
        } else {
            self.g.jog_ramp_idx_y
        };
        if speed == 0 && idx == 1 {
            // ramped down: stop
            if a == 0 {
                self.g.jog_speed_x = 0;
                self.g.jog_run_x = 0;
            } else {
                self.g.jog_speed_y = 0;
                self.g.jog_run_y = 0;
            }
            self.hal.write8(tier, TIER_STOP);
            self.bclr8(TPU_TSTR, cst);
            if a == 0 {
                self.g.jog_dir_x = 0;
            } else {
                self.g.jog_dir_y = 0;
            }
        }
        let speed = if a == 0 {
            self.g.jog_speed_x
        } else {
            self.g.jog_speed_y
        };
        let target: i32 = if speed != 0 {
            (160000u32 / speed as i32 as u32) as i32
        } else {
            160000
        };
        let ri = |i: i16| (i as u16 as i32) * 2;
        let ti = self.rt(ri(idx));
        let slower = ti.wrapping_sub(self.rt(ri(idx.wrapping_sub(1))));
        let faster = self.rt(ri(idx.wrapping_add(1))).wrapping_sub(ti);
        let mut period = target;
        let mut from_ramp = false;
        if target < slower {
            if target <= faster {
                // speed up one ramp index
                idx = idx.wrapping_add(1);
                let m = self.motion.ramp_steps_max;
                if idx as u16 as i32 > m.wrapping_add(4) {
                    idx = (m as i16).wrapping_add(4);
                }
                from_ramp = true;
            }
        } else if target > faster {
            // slow down one ramp index
            idx = idx.wrapping_sub(1);
            if idx == 0 {
                idx = 1;
            } else {
                from_ramp = true;
            }
        }
        if from_ramp {
            period = self
                .rt(ri(idx))
                .wrapping_sub(self.rt(ri(idx.wrapping_sub(1))));
        }
        if a == 0 {
            self.g.jog_ramp_idx_x = idx;
        } else {
            self.g.jog_ramp_idx_y = idx;
        }
        let mut sh = self.g.port600010_shadow as u16 & mask;
        if period >= 80000 {
            sh |= 8 >> shift;
        } else if period > 16000 {
            sh |= 4 >> shift;
        }
        self.g.port600010_shadow = sh as i16;
        self.write_current();
        let nl = if period as u32 > PERIOD_MAX as u32 {
            self.hal.write16(tgra, PERIOD_CHUNK as u16);
            period - PERIOD_CHUNK
        } else {
            self.hal.write16(tgra, period as u16);
            0
        };
        self.set_jog_left(a, nl);
    }

    fn set_jog_left(&mut self, a: usize, v: i32) {
        if a == 0 {
            self.g.jog_period_left_x = v;
        } else {
            self.g.jog_period_left_y = v;
        }
    }

    /// 0x1bd1e: jog interrupt for X.
    pub fn jog_x_step(&mut self) {
        self.jog_step(0);
    }

    /// 0x1bf32: jog interrupt for Y.
    pub fn jog_y_step(&mut self) {
        self.jog_step(1);
    }

    // ---- jogging with the arrow keys (ESC 00 n) -------------------------------------------

    /// 0x1ed42 with its real argument, `int st[4]`: st[0] X direction, st[1] Y direction,
    /// st[2] |= X, st[3] |= Y. Returns X | Y. `jog_keys` bits are active high:
    /// bit 0 +X, bit 1 −X, bit 2 +Y, bit 3 −Y.
    pub fn jog_read_keys4(&mut self, st: &mut [i16; 4]) -> i16 {
        st[0] = 0;
        st[1] = 0;
        let k = self.g.jog_keys;
        if k & 4 != 0 {
            st[1] += 1;
        }
        if k & 8 != 0 {
            st[1] -= 1;
        }
        if k & 1 != 0 {
            st[0] += 1;
        }
        if k & 2 != 0 {
            st[0] -= 1;
        }
        st[2] |= st[0];
        st[3] |= st[1];
        st[0] | st[1]
    }

    /// 0x1ed42: the C argument is `int st[4]`; this signature only carries st[0]. Writes the X
    /// direction to `st` and returns X | Y. Use [`Self::jog_read_keys4`] for the full array.
    pub fn jog_read_keys(&mut self, st: &mut i16) -> i16 {
        let mut a = [*st, 0, 0, 0];
        let r = self.jog_read_keys4(&mut a);
        *st = a[0];
        r
    }

    /// 0x1f0ec `jog_axis_ramp`: one ramp step of a key jog for one axis.
    /// `ax` = {speed, last dir, pos lo/hi, min lo/hi, max lo/hi} as in the caller's frame.
    fn jog_axis_ramp(&mut self, dir: i16, ax: &mut JogAxis, accel_ticks: i16, check_max: bool) {
        let m = &mut self.motion;
        m.jog_v = ax.v;
        if dir != 0 {
            if dir != ax.last_dir {
                ax.last_dir = 0;
                m.jog_v = m.jog_v.wrapping_add(dir.wrapping_mul(5));
            }
            m.jog_a = m.jog_v.wrapping_abs();
            if accel_ticks != 0 {
                if m.jog_a > 2 {
                    m.jog_a = 2;
                }
            } else if m.jog_a > 0xf {
                m.jog_a = 0xf;
            }
        } else if m.jog_v != 0 {
            m.jog_a = m.jog_v.wrapping_abs().wrapping_sub(5);
            if m.jog_a < 0 {
                m.jog_a = 0;
            }
        } else {
            m.jog_a = 0;
        }
        m.jog_v = if m.jog_v < 0 {
            m.jog_a.wrapping_neg()
        } else {
            m.jog_a
        };
        if m.jog_v != 0 {
            // stopping distance in counts
            m.jog_q = m.jog_a / 5;
            let v = m.jog_v;
            let e = (v % 5).wrapping_add(v).wrapping_add(-5);
            let prod = (m.jog_q as u16 as u32).wrapping_mul(e as u16 as u32) as u16;
            let d = (prod as i16).wrapping_add(v.wrapping_shl(1)) as i32;
            let mut d20 = d.wrapping_mul(0x14);
            if d20 < 0 {
                d20 += 1;
            }
            m.jog_pred = ax.pos.wrapping_add(d20 >> 1);
            let out = m.jog_pred < ax.min || (check_max && m.jog_pred > ax.max);
            if out {
                ax.last_dir = dir;
                m.jog_a = m.jog_v.wrapping_abs().wrapping_sub(5);
                if m.jog_a < 0 {
                    m.jog_a = 0;
                }
                m.jog_v = if m.jog_v < 0 {
                    m.jog_a.wrapping_neg()
                } else {
                    m.jog_a
                };
            }
        }
        ax.v = self.motion.jog_v;
    }

    /// 0x1edd6: jog with the arrow keys (ESC 00 n): one 0.5 mm nudge, then continuous motion
    /// while a key is held, then the remembered target is restored or set to the travel limit.
    pub fn jog_with_keys(&mut self) {
        self.wait_motion_done();
        let mut st = [0i16; 4];
        let saved = (self.g.motor_target_x, self.g.motor_target_y);
        let mut jx = JogAxis {
            min: self.g.tool_off_x,
            max: self.g.travel_max_x.wrapping_add(self.g.tool_off_x),
            ..Default::default()
        };
        let mut jy = JogAxis {
            min: self.g.tool_off_y,
            max: self.g.travel_max_y.wrapping_add(self.g.tool_off_y),
            ..Default::default()
        };
        if self.jog_read_keys4(&mut st) == 0 {
            return;
        }
        jx.pos = (st[0] as i32 * 10).wrapping_add(self.g.motor_target_x);
        jy.pos = (st[1] as i32 * 10).wrapping_add(self.g.motor_target_y);
        if jy.pos > jy.max {
            jy.pos = jy.max;
        } else if jy.pos < jy.min {
            jy.pos = jy.min;
        }
        if jx.pos < jx.min {
            jx.pos = jx.min;
        }
        let pen = self.g.tool_state & 0x20;
        self.motion_line_wait_set(jx.pos, jy.pos, pen);
        self.motion_drain();
        jx.v = 0;
        jy.v = 0;
        let mut accel_ticks: i16 = 100;
        let mut k: i16 = 0;
        for _ in 0..20 {
            self.delay_ticks(10);
            k = self.jog_read_keys4(&mut st);
            if k == 0 {
                break;
            }
        }
        if k != 0 {
            jx.last_dir = 0;
            jy.last_dir = 0;
            loop {
                let mut p = [0i32; 2];
                self.motion_get_pos(&mut p);
                jx.pos = p[0];
                self.jog_axis_ramp(st[0], &mut jx, accel_ticks, false);
                self.motion_get_pos(&mut p);
                jy.pos = p[1];
                self.jog_axis_ramp(st[1], &mut jy, accel_ticks, true);
                self.motor_run_continuous(0x14, jx.v, jy.v);
                if self.jog_read_keys4(&mut st) != 0 {
                    if accel_ticks != 0 {
                        accel_ticks -= 1;
                    }
                } else {
                    accel_ticks = 0;
                }
                if jx.v == 0 && jy.v == 0 {
                    break;
                }
            }
            let mut p = [0i32; 2];
            self.motion_get_pos_wait(&mut p);
            self.g.motor_target_x = p[0];
            self.g.motor_target_y = p[1];
            if st[3] != 0 {
                if jy.last_dir > 0 {
                    p[1] = jy.max;
                } else if jy.last_dir < 0 {
                    p[1] = jy.min;
                }
            } else {
                p[1] = saved.1;
            }
            if st[2] != 0 {
                if jx.last_dir > 0 {
                    p[0] = jx.max;
                } else if jx.last_dir < 0 {
                    p[0] = jx.min;
                }
            } else {
                p[0] = saved.0;
            }
            let pen = self.g.tool_state & 0x20;
            self.motion_line_wait_set(p[0], p[1], pen);
        }
        self.sync_device_pos();
    }
}

/// Per-axis jog block in `jog_with_keys`' frame, passed to `jog_axis_ramp`.
#[derive(Clone, Copy, Default)]
struct JogAxis {
    v: i16,
    last_dir: i16,
    pos: i32,
    min: i32,
    max: i32,
}

fn da_byte(s: DaStep, o: usize) -> u8 {
    match o {
        0 => (s.ticks >> 8) as u8,
        1 => s.ticks as u8,
        2 => s.pad,
        _ => s.da,
    }
}
