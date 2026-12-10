//! Drawing commands, line types, curves, factor, rotation, window, clipping (plot.c, curve helpers).
//!
//! The ROM addresses in the doc comments are the original functions. Where the Ghidra decompile
//! and the disassembly disagree (Ghidra inverts the H8 `btst` test), the disassembly was followed:
//! `factor_unity` bits mean "factor is *not* 1", `orient_flags` bit 6/5 set means "mirror x/y",
//! and an odd touch count in the clip-polygon code means "start pen up".

#![allow(
    clippy::too_many_arguments,
    clippy::approx_constant,
    clippy::field_reassign_with_default
)]

use crate::{fmath, rom, Cc100, Hal};

/// ROM 0x29064: second set of line patterns (period 100), used when `kana_enabled` != 0.
const LINETYPES_SET_B_ADDR: u32 = 0x29064;
/// Words per RAM line pattern slot (0x2a bytes, RAM 0xffbfa0 + k·0x2a).
const PATTERN_WORDS: usize = 21;
/// ROM 0x2665a / 0x2669a / 0x28cf6: the firmware's value of pi.
const FW_PI: f64 = 3.14159265358979;
/// ROM 0x26662 / 0x266a2: half a turn in the angle unit of `angle_to_sincos`.
const HALF_TURN: f64 = 180000.0;
/// ROM 0x2666a / 0x266aa: a full turn.
const FULL_TURN: f64 = 360000.0;
/// ROM 0x28dba: result of the guarded atan2 for (0,0).
const ATAN2_ZERO: f64 = 1.570796327;
/// At most this many clip-polygon crossings are kept per segment.
const MAX_CLIP_HITS: i16 = 30;

/// Arc/ellipse descriptor, the 0x34-byte stack structure shared by `arc_prepare` (0x8e22),
/// `arc_draw` (0x9070), `ellipse_draw` (0x92e8) and `arc_draw_float` (0x9824).
#[derive(Clone, Copy, Debug, Default)]
pub struct Arc {
    /// +0x00 centre
    pub x0: i32,
    /// +0x04
    pub y0: i32,
    /// +0x08 start radius (x semi-axis for ellipses)
    pub r1: i32,
    /// +0x0c end radius (y semi-axis for ellipses)
    pub r2: i32,
    /// +0x10 start angle (unit of `angle_to_sincos`)
    pub th1: f64,
    /// +0x18 end angle
    pub th2: f64,
    /// +0x20 unused by arcs (zeroed); axis rotation θ3 for ellipses
    pub pad: f64,
    /// +0x28 step angle: 0 = automatic, < 0 = -(segment count)·100
    pub d: f64,
    /// +0x30 pen for the first point (then -1)
    pub pen: i16,
    /// +0x32 ellipse/float arc: pen after the first point is -1 if non-zero, else 0
    pub flag: i16,
}

/// RAM private to this subsystem (globals not in `Globals`).
pub struct State {
    // ---- private ----
    /// 0xffbc6a / 0xffbc6e: last `plot_linetype` target (write-only)
    pub lt_target_x: i32,
    pub lt_target_y: i32,
    /// 0xffb278: 1 while a segment is being split into dashes (write-only)
    pub dashing: i16,
    /// 0xffbc7c: dash pattern pointer as (pattern number, word index); pattern 10 = `pattern10`
    pub dash_pat: u16,
    pub dash_idx: usize,
    /// 0xffbc80: user pattern pointer (index into `user_lt`)
    pub user_dash_idx: usize,
    /// 0xffbc88: user pattern elements left
    pub user_dash_count: i16,
    /// 0xffbc96: user pattern (`L100`), bit 31 = pen down
    pub user_lt: [u32; 6],
    /// 0xffbcae: pattern of line type ±10 (never written by the firmware)
    pub pattern10: [u16; 17],
    /// 0xffbcd0: its period
    pub pattern10_period: i32,
    /// 0xffbcd4: pattern units left in the current period
    pub dash_period_left: i32,
    /// 0xffbcdc: current dash element, bit 15 = pen down
    pub dash_elem: u16,
    /// 0xffbcde: pitch (device units) left in the current period
    pub dash_pitch_left: i32,
    /// 0xffbce2: length left of the current dash element
    pub dash_len: i32,
    /// 0xffbce6 / 0xffbcea / 0xffbcee: last segment vector and length (`seg_length`)
    pub seg_dx: i32,
    pub seg_dy: i32,
    pub seg_len: i32,
    /// 0xffbfa0 + k·0x2a: RAM line patterns for types 1..8
    pub line_patterns: [[u16; PATTERN_WORDS]; 8],
    /// 0xffc0f0 + 2k: their periods (sum of lengths)
    pub line_periods: [i16; 8],

    /// 0xffb2c4: clip polygon stack pointer (work-buffer offset, grows down)
    pub clip_sp: usize,
    /// 0xffb2c8: stack top after `clip_reset` (write-only)
    pub clip_top: usize,
    /// 0xffbc78: lower bound of the clip polygon stack
    pub clip_limit: usize,
    /// 0xffbdf2: crossings of the current segment (x,y pairs) plus its end point
    pub clip_hits: [i32; 64],
    /// 0xffbef2 / 0xffbef6: end of the segment being clipped
    pub clip_end_x: i32,
    pub clip_end_y: i32,
    /// 0xffb0c6 / 0xffb0ca: segment origin for `clip_segment_hits`
    pub clip_org_x: i32,
    pub clip_org_y: i32,
    /// 0xffb0ce..0xffb0da: current polygon edge relative to the origin (A, B)
    pub clip_ax: i32,
    pub clip_ay: i32,
    pub clip_bx: i32,
    pub clip_by: i32,
    /// 0xffb0de / 0xffb0e2: vertex pointers of the current edge (work-buffer offsets)
    pub clip_pa: usize,
    pub clip_pb: usize,
    /// 0xffb0e6: 1 when x and y are swapped (steep segment)
    pub clip_swapped: i16,

    /// 0xffb130: spline window x (p0..p3)
    pub spline_x: [i32; 4],
    /// 0xffb140: spline window y
    pub spline_y: [i32; 4],
    /// 0xffb150: first three x of a closed spline
    pub spline_first_x: [i32; 3],
    /// 0xffb15c: first three y of a closed spline
    pub spline_first_y: [i32; 3],
    /// 0xffb168: closed curve
    pub spline_closed: i16,
    /// 0xffb16a: window fill index
    pub spline_n: i16,
    /// 0xffb16c: pen for the next segment (-1 = continue)
    pub spline_pen: i16,
}

impl Default for State {
    fn default() -> Self {
        // All of this RAM is BSS (below 0xffc230): zero at reset.
        State {
            lt_target_x: 0,
            lt_target_y: 0,
            dashing: 0,
            dash_pat: 0,
            dash_idx: 0,
            user_dash_idx: 0,
            user_dash_count: 0,
            user_lt: [0; 6],
            pattern10: [0; 17],
            pattern10_period: 0,
            dash_period_left: 0,
            dash_elem: 0,
            dash_pitch_left: 0,
            dash_len: 0,
            seg_dx: 0,
            seg_dy: 0,
            seg_len: 0,
            line_patterns: [[0; PATTERN_WORDS]; 8],
            line_periods: [0; 8],
            clip_sp: 0,
            clip_top: 0,
            clip_limit: 0,
            clip_hits: [0; 64],
            clip_end_x: 0,
            clip_end_y: 0,
            clip_org_x: 0,
            clip_org_y: 0,
            clip_ax: 0,
            clip_ay: 0,
            clip_bx: 0,
            clip_by: 0,
            clip_pa: 0,
            clip_pb: 0,
            clip_swapped: 0,
            spline_x: [0; 4],
            spline_y: [0; 4],
            spline_first_x: [0; 3],
            spline_first_y: [0; 3],
            spline_closed: 0,
            spline_n: 0,
            spline_pen: 0,
        }
    }
}

// ---- small helpers (runtime replacements) ----

/// `__dtol` 0x23174: double to long, truncating. (Out-of-range values saturate here.)
fn dtol(v: f64) -> i32 {
    v as i32
}

/// `__ftol` 0x23276: float to long, truncating.
fn ftol(v: f32) -> i32 {
    v as i32
}

/// `__divmodsi4` quotient. The firmware never divides by zero on these paths; 0 is returned
/// instead of trapping.
fn div_l(a: i32, b: i32) -> i32 {
    if b == 0 {
        0
    } else {
        a.wrapping_div(b)
    }
}

/// `__divmodsi4` remainder.
fn rem_l(a: i32, b: i32) -> i32 {
    if b == 0 {
        0
    } else {
        a.wrapping_rem(b)
    }
}

/// 0x1626a via 0x162c8/0x162e6: sign of the 64-bit `a*b - c*d`, and the difference itself.
fn cross_sign(a: i32, b: i32, c: i32, d: i32) -> (i32, i64) {
    let diff = (a as i64 * b as i64).wrapping_sub(c as i64 * d as i64);
    (diff.signum() as i32, diff)
}

/// `cmp64` 0x1631a: compares |a| with |b| (64-bit): 1, 0 or -1.
fn cmp64(a: i64, b: i64) -> i32 {
    match a.unsigned_abs().cmp(&b.unsigned_abs()) {
        core::cmp::Ordering::Greater => 1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Less => -1,
    }
}

/// 0x16440: atan2(y, x), except that (0, 0) gives the ROM constant 1.570796327.
fn atan2_guard(y: f64, x: f64) -> f64 {
    if x == 0.0 && y == 0.0 {
        ATAN2_ZERO
    } else {
        fmath::atan2(y, x)
    }
}

/// Big-endian u16 of a byte table; past the end reads as the 0xffff terminator.
fn word_at(b: &[u8], off: usize) -> u16 {
    match (b.get(off), b.get(off + 1)) {
        (Some(&h), Some(&l)) => u16::from_be_bytes([h, l]),
        _ => 0xffff,
    }
}

/// Long at a work-buffer offset (0 outside the buffer).
fn wb_rd32(wb: &[u8], off: usize) -> i32 {
    match wb.get(off..off.wrapping_add(4)) {
        Some(s) => i32::from_be_bytes([s[0], s[1], s[2], s[3]]),
        None => 0,
    }
}

/// Store a long at a work-buffer offset (ignored outside the buffer).
fn wb_wr32(wb: &mut [u8], off: usize, v: i32) {
    if let Some(s) = wb.get_mut(off..off.wrapping_add(4)) {
        s.copy_from_slice(&v.to_be_bytes());
    }
}

/// Offset `p` moved by `bytes` (pointer arithmetic on work-buffer offsets, wrapping).
fn wb_off(p: usize, bytes: i32) -> usize {
    p.wrapping_add_signed(bytes as isize)
}

impl<H: Hal> Cc100<H> {
    // =====================================================================
    // Clip polygons ('>')
    // =====================================================================

    /// 0x04100
    ///
    /// Exchange sort of `n` (x,y) pairs along the segment: `mode` bit 0 sorts by y (steep
    /// segment), bit 1 sorts descending (segment runs towards negative major axis).
    pub fn clip_sort_hits(&mut self, mode: u8, n: i32, pts: &mut [i32]) {
        if n <= 1 {
            return;
        }
        let key = (mode & 1) as usize;
        let desc = mode & 2 != 0;
        let lim = ((n - 1) as usize)
            .saturating_mul(2)
            .min(pts.len().saturating_sub(2));
        let mut i = 0;
        while i < lim {
            let mut j = i + 2;
            while j <= lim {
                let a = pts[i + key];
                let b = pts[j + key];
                if (desc && a < b) || (!desc && b < a) {
                    pts.swap(i, j);
                    pts.swap(i + 1, j + 1);
                }
                j += 2;
            }
            i += 2;
        }
    }

    /// 0x06140
    ///
    /// Intersects the segment (x0,y0)→(x1,y1) with every edge of every clip polygon on the
    /// stack whose count lives at work-buffer offset `poly_top` (the firmware passes the
    /// pointer at 0xffb11c). Crossings go to `out` as (x,y) pairs, the segment end is
    /// appended. `n_touch` counts edges whose end points the segment line separates but which
    /// the segment does not reach from its start; `flags` bit 0 = steep (x/y swapped),
    /// bit 1 = runs towards negative major axis.
    pub fn clip_segment_hits(
        &mut self,
        poly_top: i32,
        out: &mut [i32],
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        n_hits: &mut i16,
        n_touch: &mut i16,
        flags: &mut i16,
    ) {
        *flags = 0;
        self.plot.clip_org_x = x0;
        self.plot.clip_org_y = y0;
        let mut dx = x1.wrapping_sub(x0);
        let mut dy = y1.wrapping_sub(y0);
        if dx | dy == 0 {
            dx = 1;
        }
        if dx.wrapping_abs() < dy.wrapping_abs() {
            core::mem::swap(&mut dx, &mut dy);
            self.plot.clip_swapped = 1;
            *flags |= 1;
        } else {
            self.plot.clip_swapped = 0;
        }
        if dx < 0 {
            *flags |= 2;
        }
        *n_touch = 0;
        *n_hits = 0;

        let mut p = poly_top as u32 as usize;
        // Low word of the polygon count.
        let npolys = wb_rd32(&self.workbuf, p) as i16;
        p = wb_off(p, -4);
        let mut oi = 0usize;
        let mut ipoly: i16 = 1;
        'polys: while ipoly <= npolys {
            let nv = wb_rd32(&self.workbuf, p) as i16;
            p = wb_off(p, -4);
            let first = p;
            p = wb_off(p, -((nv.wrapping_mul(2).wrapping_add(1)) as i32 * 4));
            let last = wb_off(first, -((nv.wrapping_sub(1) as i32) * 2 * 4));
            let mut q = first;
            'edges: while q >= last {
                // Find an edge start A that is not on the segment's line.
                self.plot.clip_pa = q;
                self.plot.clip_pb = wb_off(q, -8);
                let sa = loop {
                    if self.plot.clip_pa == self.plot.clip_pb {
                        break 'edges;
                    }
                    if first < self.plot.clip_pa {
                        self.plot.clip_pa = last;
                    }
                    if self.plot.clip_pb < last {
                        self.plot.clip_pb = first;
                    }
                    if self.plot.clip_pa == self.plot.clip_pb {
                        break 'edges;
                    }
                    self.clip_edge_local();
                    let s = cross_sign(dx, self.plot.clip_ay, dy, self.plot.clip_ax).0;
                    if s != 0 {
                        break s;
                    }
                    self.plot.clip_pa = wb_off(self.plot.clip_pa, 8);
                };
                let sb = cross_sign(dx, self.plot.clip_by, dy, self.plot.clip_bx).0;
                if sb != 0 && sa.wrapping_mul(sb) < 0 {
                    // A and B lie on opposite sides of the segment's line.
                    self.plot.clip_pa = q;
                    self.plot.clip_pb = wb_off(q, -8);
                    if self.plot.clip_pb < last {
                        self.plot.clip_pb = first;
                    }
                    self.clip_edge_local();
                    let (ax, ay) = (self.plot.clip_ax, self.plot.clip_ay);
                    let ex = self.plot.clip_bx.wrapping_sub(ax);
                    let ey = self.plot.clip_by.wrapping_sub(ay);
                    let (s1, d1) = cross_sign(ex, dy, ey, dx);
                    let (mut hx, mut hy);
                    if s1 == 0 {
                        // Edge parallel to the segment.
                        let (mut l, mut u, mut v) = (dx, ax, self.plot.clip_bx);
                        if dx < 0 {
                            l = l.wrapping_neg();
                            u = u.wrapping_neg();
                            v = v.wrapping_neg();
                        }
                        if u < 0 || u > l || (v >= 0 && v <= l) {
                            q = wb_off(q, -8);
                            continue 'edges;
                        }
                        hx = ax;
                        hy = ay;
                    } else {
                        let (s2, d2) = cross_sign(ex, ay, ey, ax);
                        if s2 == 0 {
                            hx = 0;
                            hy = 0;
                        } else if s1.wrapping_mul(s2) < 0 {
                            *n_touch = n_touch.wrapping_add(1);
                            q = wb_off(q, -8);
                            continue 'edges;
                        } else if cmp64(d1, d2) < 0 {
                            q = wb_off(q, -8);
                            continue 'edges;
                        } else {
                            let num = ex as f64 * ay as f64 - ey as f64 * ax as f64;
                            let den = ex as f64 * dy as f64 - ey as f64 * dx as f64;
                            hx = fmath::dround(dx as f64 * num / den);
                            hy = fmath::dround(dy as f64 * num / den);
                        }
                    }
                    if self.plot.clip_swapped == 1 {
                        core::mem::swap(&mut hx, &mut hy);
                    }
                    if oi + 1 < out.len() {
                        out[oi] = hx.wrapping_add(self.plot.clip_org_x);
                        out[oi + 1] = hy.wrapping_add(self.plot.clip_org_y);
                    }
                    oi += 2;
                    *n_hits = n_hits.wrapping_add(1);
                    if *n_hits >= MAX_CLIP_HITS {
                        break 'polys;
                    }
                }
                q = wb_off(q, -8);
            }
            ipoly = ipoly.wrapping_add(1);
        }
        if oi + 1 < out.len() {
            out[oi] = x1;
            out[oi + 1] = y1;
        }
    }

    /// 0x06950
    ///
    /// Loads the edge `clip_pa`→`clip_pb` relative to the segment origin, swapping x/y for a
    /// steep segment. The firmware's return value is a leftover register that the caller
    /// ignores; 0 is returned.
    pub fn clip_edge_local(&mut self) -> i32 {
        let (pa, pb) = (self.plot.clip_pa, self.plot.clip_pb);
        let (ox, oy) = (self.plot.clip_org_x, self.plot.clip_org_y);
        self.plot.clip_ax = wb_rd32(&self.workbuf, pa).wrapping_sub(ox);
        self.plot.clip_ay = wb_rd32(&self.workbuf, wb_off(pa, -4)).wrapping_sub(oy);
        self.plot.clip_bx = wb_rd32(&self.workbuf, pb).wrapping_sub(ox);
        self.plot.clip_by = wb_rd32(&self.workbuf, wb_off(pb, -4)).wrapping_sub(oy);
        if self.plot.clip_swapped == 1 {
            core::mem::swap(&mut self.plot.clip_ax, &mut self.plot.clip_ay);
            core::mem::swap(&mut self.plot.clip_bx, &mut self.plot.clip_by);
        }
        0
    }

    // =====================================================================
    // Bézier
    // =====================================================================

    /// 0x071d6: `BZ a,x1,y1,x2,y2,x3,y3,x4,y4[,d]`
    pub fn cmd_BZ(&mut self) {
        let mut a = self.read_int() as i16;
        if a < 0 {
            a = 0;
        }
        let mut v = [0i32; 8];
        for i in 0..4 {
            let (mut x, mut y) = (0, 0);
            self.read_point(&mut x, &mut y);
            v[2 * i] = x;
            v[2 * i + 1] = y;
        }
        let d = if self.end_of_params() == 0 {
            self.read_int()
        } else {
            0
        };
        let mut p = [0f64; 8];
        for i in 0..8 {
            p[i] = v[i] as f64;
        }
        self.bezier_draw(a, d, &p);
    }

    /// 0x06cda: cubic Bézier in power form, `nseg` = 0 picks the segment count from the
    /// control polygon length.
    fn bezier_draw(&mut self, a: i16, nseg: i32, p: &[f64; 8]) {
        let mut nseg = nseg;
        if nseg == 0 {
            let d1 = self.approx_dist(dtol(p[0] - p[2]), dtol(p[1] - p[3]));
            let d2 = self.approx_dist(dtol(p[2] - p[4]), dtol(p[3] - p[5]));
            let d3 = self.approx_dist(dtol(p[4] - p[6]), dtol(p[5] - p[7]));
            let l = div_l(d1.wrapping_add(d2).wrapping_add(d3), 10);
            nseg = if l > 0x618 {
                40
            } else if l <= 0x14 {
                4
            } else {
                dtol(fmath::sqrt(l as f64) + 0.5)
            };
        }
        let cx3 = (p[2] - p[4]) * 3.0 - p[0] + p[6];
        let cx2 = (p[0] - p[2] * 2.0 + p[4]) * 3.0;
        let cx1 = (p[2] - p[0]) * 3.0;
        let cy3 = (p[3] - p[5]) * 3.0 - p[1] + p[7];
        let cy2 = (p[1] - p[3] * 2.0 + p[5]) * 3.0;
        let cy1 = (p[3] - p[1]) * 3.0;
        self.plot_to(dtol(p[0]), dtol(p[1]), a);
        let dt = 1.0 / nseg as f64;
        let mut t = 0.0;
        let mut i: i32 = 0;
        while i < nseg.wrapping_sub(1) {
            t += dt;
            let x = dtol(((cx3 * t + cx2) * t + cx1) * t + p[0]);
            let y = dtol(((cy3 * t + cy2) * t + cy1) * t + p[1]);
            self.plot_to(x, y, 1);
            i += 1;
        }
        self.plot_to(dtol(p[6]), dtol(p[7]), 1);
    }

    // =====================================================================
    // Factor, rotation
    // =====================================================================

    /// 0x07522: `& p,q,r`
    pub fn cmd_factor(&mut self) {
        let p = self.read_int();
        let q = self.read_int();
        let r = self.read_int();
        self.set_factor(p, q, r);
    }

    /// 0x075e2: `/ x,y,θ` rotation centre and angle; θ = 0 disables rotation.
    pub fn cmd_rotate(&mut self) {
        let (mut cx, mut cy) = (0, 0);
        self.read_point(&mut cx, &mut cy);
        self.g.rot_cx = cx;
        self.g.rot_cy = cy;
        let a = self.read_angle();
        self.g.rot_enabled = (a != 0) as i16;
        let mut sc = [0f32; 2];
        self.angle_to_sincos(a, &mut sc);
        self.g.rot_sin = sc[0];
        self.g.rot_cos = sc[1];
        self.sync_user_pos();
    }

    // =====================================================================
    // Arcs, circles, ellipses, splines
    // =====================================================================

    /// 0x0806a: optional trailing angle, 0 if absent.
    pub fn read_opt_angle(&mut self) -> i32 {
        if self.end_of_params() == 0 {
            self.read_angle()
        } else {
            0
        }
    }

    /// 0x0808c: shared body of `Y` and `_`. With `relative`, each point offsets the previous
    /// one (the running origin starts at (x0,y0)).
    pub fn curve_cmd(&mut self, relative: i16, x0: i32, y0: i32) {
        let (mut ox, mut oy) = (x0, y0);
        let mut moved = false;
        let mut state = 0;
        let closed: i16 = if self.read_int() as i16 != 0 { 4 } else { 0 };
        let (mut x, mut y) = (0, 0);
        self.spline_feed(closed, x, y);
        while self.end_of_params() == 0 {
            self.read_point(&mut x, &mut y);
            ox = ox.wrapping_add(x);
            oy = oy.wrapping_add(y);
            if state == 0 && ox == self.g.cur_x && oy == self.g.cur_y {
                // Starts at the current point: draw from here.
                self.spline_feed(if closed == 0 { 1 } else { closed }, ox, oy);
                state = 2;
            }
            self.spline_feed(2, ox, oy);
            if !moved && closed != 4 {
                moved = true;
                if state != 2 {
                    self.plot_solid(ox, oy, 0);
                }
            }
            if relative == 0 {
                ox = 0;
                oy = 0;
            }
            state = 1;
        }
        self.spline_feed(3, x, y);
    }

    /// 0x081f8: `) a,x0,y0,r1,r2,θ1,θ2,θ3[,d]`
    pub fn cmd_ellipse(&mut self) {
        let mut e = Arc::default();
        e.pen = self.read_int() as i16;
        if e.pen < 0 {
            e.pen = 0;
        }
        self.read_point(&mut e.x0, &mut e.y0);
        self.read_point(&mut e.r1, &mut e.r2);
        e.th1 = self.read_angle() as f64;
        e.th2 = self.read_angle() as f64;
        e.pad = self.read_angle() as f64;
        e.d = self.read_opt_angle() as f64;
        e.flag = 1;
        self.ellipse_draw(&e);
    }

    /// 0x0828e: `WP a,x1,y1,x2,y2,x3,y3[,d]` three-point circle.
    pub fn cmd_WP(&mut self) {
        let mut a = self.read_int() as i16;
        if a < 0 {
            a = 0;
        }
        let (mut x1, mut y1, mut x2, mut y2, mut x3, mut y3) = (0, 0, 0, 0, 0, 0);
        self.read_point(&mut x1, &mut y1);
        self.read_point(&mut x2, &mut y2);
        self.read_point(&mut x3, &mut y3);
        let d = self.read_opt_angle() as f64;
        self.circle3_draw(x1, y1, x2, y2, x3, y3, a, d);
    }

    /// 0x0834c
    ///
    /// Circle through three points: pen `a` to P1, then the arc through P2 to P3 with step
    /// `d`. Collinear points (or a radius ≥ 4e7) degrade to two straight lines.
    pub fn circle3_draw(
        &mut self,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        x3: i32,
        y3: i32,
        a: i16,
        d: f64,
    ) {
        // The arc structure is passed by value; only `d` and the pen are set by `cmd_WP`.
        let mut arc = Arc {
            pen: a,
            d,
            ..Default::default()
        };
        self.plot_to(x1, y1, a);
        if (x2 == x3 && y2 == y3) || (x2 == x1 && y2 == y1) {
            self.plot_to(x3, y3, 1);
            return;
        }
        let (ex, ey) = (x3, y3);
        let ax = x2.wrapping_sub(x1);
        let ay = y2.wrapping_sub(y1);
        let bx = x3.wrapping_sub(x1);
        let by = y3.wrapping_sub(y1);
        let (mut cx, mut cy, den);
        if bx == 0 && by == 0 {
            // P3 == P1: full circle with P1P2 as diameter.
            cx = (ax / 2) as f64;
            cy = (ay / 2) as f64;
            den = 0.0;
        } else {
            den = (bx as f64 * ay as f64 - ax as f64 * by as f64) * 2.0;
            if den == 0.0 {
                self.plot_to(ax.wrapping_add(x1), ay.wrapping_add(y1), 1);
                self.plot_to(ex, ey, 1);
                return;
            }
            let aa = ax as f64 * ax as f64 + ay as f64 * ay as f64;
            let bb = bx as f64 * bx as f64 + by as f64 * by as f64;
            cx = (ay as f64 * bb - by as f64 * aa) / den;
            cy = (ax.wrapping_neg() as f64 * bb + bx as f64 * aa) / den;
        }
        let r = fmath::sqrt(cx * cx + cy * cy);
        // Also taken for NaN, as the firmware's `__dlt` is.
        #[allow(clippy::neg_cmp_op_on_partial_ord)]
        let too_big = !(r < 40000000.0);
        if too_big {
            self.plot_to(ax.wrapping_add(x1), ay.wrapping_add(y1), 1);
            self.plot_to(ex, ey, 1);
            return;
        }
        cx += x1 as f64;
        cy += y1 as f64;
        let ux = dtol(x1 as f64 - cx);
        let uy = dtol(y1 as f64 - cy);
        arc.th1 = atan2_guard(uy as f64, ux as f64) / FW_PI * HALF_TURN;
        arc.th2 =
            atan2_guard(by.wrapping_add(uy) as f64, bx.wrapping_add(ux) as f64) / FW_PI * HALF_TURN;
        let cross = || (ey as f64 - cy) * ux as f64 - (ex as f64 - cx) * uy as f64;
        if den == 0.0 {
            arc.th1 += FULL_TURN;
        } else if den > 0.0 {
            if arc.th1 == arc.th2 {
                if cross() > 0.0 {
                    arc.th1 += FULL_TURN;
                }
            } else if arc.th1 < arc.th2 {
                arc.th1 += FULL_TURN;
            }
        } else if arc.th1 == arc.th2 {
            if cross() < 0.0 {
                arc.th2 += FULL_TURN;
            }
        } else if arc.th1 > arc.th2 {
            arc.th2 += FULL_TURN;
        }
        arc.pen = 1;
        arc.flag = 1;
        arc.x0 = dtol(cx);
        arc.y0 = dtol(cy);
        arc.r1 = dtol(r);
        arc.r2 = dtol(r);
        // flag 1: the end points are drawn separately, skip them on the arc.
        self.arc_draw(&mut arc, 1);
        self.plot_to(ex, ey, 1);
    }

    /// 0x08c36: `W x0,y0,r1,r2,θ1,θ2[,d]` arc/spiral, or `WP`.
    pub fn cmd_W(&mut self) {
        if self.rx_peek() == b'P' as u16 {
            self.rx_getc();
            self.cmd_WP();
            return;
        }
        let mut a = Arc::default();
        self.read_point(&mut a.x0, &mut a.y0);
        self.read_point(&mut a.r1, &mut a.r2);
        a.th1 = self.read_angle() as f64;
        a.th2 = self.read_angle() as f64;
        a.pad = 0.0;
        a.d = self.read_opt_angle() as f64;
        a.pen = 0;
        a.flag = 1;
        // Setting bit 6 with a cutter offset: continue with the pen of the last segment.
        if self.g.config_byte & 0x40 != 0 && self.g.cutoff_radius != 0 {
            a.pen = self.g.last_queued_pen;
        }
        self.arc_draw(&mut a, 0);
    }

    /// 0x08cf8: `Y a,x1,y1,...`
    pub fn cmd_Y(&mut self) {
        self.curve_cmd(0, 0, 0);
    }

    /// 0x08d14: `] r1,r2,θ1,θ2[,d]` arc whose start is the current point.
    pub fn cmd_rel_circle(&mut self) {
        let mut a = Arc::default();
        self.read_point(&mut a.r1, &mut a.r2);
        a.th1 = self.read_angle() as f64;
        a.th2 = self.read_angle() as f64;
        a.pad = 0.0;
        a.d = self.read_opt_angle() as f64;
        a.pen = 1;
        a.flag = 1;
        let mut sc = [0f32; 2];
        self.angle_to_sincos(dtol(a.th1), &mut sc);
        a.x0 = self.g.cur_x.wrapping_sub(ftol(a.r1 as f32 * sc[1]));
        a.y0 = self.g.cur_y.wrapping_sub(ftol(a.r1 as f32 * sc[0]));
        self.arc_draw(&mut a, 0);
    }

    /// 0x08df8: `_ a,dx1,dy1,...`
    pub fn cmd_rel_curve(&mut self) {
        let (x, y) = (self.g.cur_x, self.g.cur_y);
        self.curve_cmd(1, x, y);
    }

    /// 0x08e22: degenerate check and step selection. Returns 0 (after plotting a dot at the
    /// centre) when both radii are below 10 units.
    pub fn arc_prepare(&mut self, a: &mut Arc) -> i16 {
        let r1 = a.r1.wrapping_abs();
        let r2 = a.r2.wrapping_abs();
        let rmax = if r1 < r2 { r2 } else { r1 };
        if rmax < 10 {
            self.plot_to(a.x0, a.y0, 0);
            self.plot_to(a.x0, a.y0, 1);
            return 0;
        }
        let span = a.th2 - a.th1;
        if a.d == 0.0 {
            a.d = 315000.0 / fmath::sqrt(rmax as f64);
            if a.d > 5000.0 {
                a.d = 5000.0;
            }
        } else if a.d < 0.0 {
            // -n·100 → n segments
            a.d = span * 100.0 / a.d;
            if a.d < 0.0 {
                a.d = -a.d;
            }
            if a.d == 0.0 {
                a.d = 1.0;
            }
        }
        if (dtol(span) ^ dtol(a.d)) < 0 {
            a.d = -a.d;
        }
        1
    }

    /// 0x09070: draw an arc/spiral (radius linear in the angle). `flag` != 0 skips the end
    /// points (`circle3_draw` draws them itself). Also used by `burnin_circle_at`.
    pub fn arc_draw(&mut self, a: &mut Arc, flag: u8) {
        if self.arc_prepare(a) == 0 {
            return;
        }
        if flag != 0 {
            a.th1 += a.d;
            a.th2 -= a.d;
        }
        let span = a.th2 - a.th1;
        let n = dtol(fmath::ceil(span / a.d)) as i64;
        if a.pen != 0 {
            a.pen = -1;
        }
        let mut i: i64 = 0;
        while i <= n {
            if i == n {
                a.th1 = a.th2;
            }
            let rem = a.th2 - a.th1;
            let r = if span == 0.0 {
                a.r2 as f64
            } else {
                rem / span * a.r1.wrapping_sub(a.r2) as f64 + a.r2 as f64
            };
            let mut sc = [0f32; 2];
            self.angle_to_sincos(dtol(a.th1), &mut sc);
            let pen = a.pen;
            let y = a.y0.wrapping_add(dtol(sc[0] as f64 * r));
            let x = a.x0.wrapping_add(dtol(sc[1] as f64 * r));
            self.plot_to(x, y, pen);
            a.pen = -1;
            a.th1 += a.d;
            i += 1;
        }
    }

    /// 0x092e8: ellipse (`)`). `e.pad` holds the axis rotation θ3. The start/end polar angles
    /// are turned into parametric angles first.
    fn ellipse_draw(&mut self, e: &Arc) {
        if e.th1 - e.th2 == 0.0 {
            return;
        }
        let mut l = *e;
        l.r1 = e.r1.wrapping_abs();
        l.r2 = e.r2.wrapping_abs();
        let mut sc = [0f32; 2];
        self.angle_to_sincos(dtol(e.th1), &mut sc);
        let py = (l.r1 as f32 * sc[0]) as f64;
        let px = (l.r2 as f32 * sc[1]) as f64;
        l.th1 = atan2_guard(py, px) / FW_PI * HALF_TURN;
        self.angle_to_sincos(dtol(e.th2), &mut sc);
        let py = (l.r1 as f32 * sc[0]) as f64;
        let px = (l.r2 as f32 * sc[1]) as f64;
        l.th2 = atan2_guard(py, px) / FW_PI * HALF_TURN;
        let adjust = l.th1 == l.th2 || (dtol(e.th1 - e.th2) ^ dtol(l.th1 - l.th2)) < 0;
        if adjust {
            if e.th1 < e.th2 {
                l.th2 += FULL_TURN;
            } else {
                l.th1 += FULL_TURN;
            }
        }
        if self.arc_prepare(&mut l) == 0 {
            return;
        }
        let mut sc3 = [0f32; 2];
        self.angle_to_sincos(dtol(l.pad), &mut sc3);
        let r1c = (e.r1 as f32 * sc3[1]) as f64;
        let r1s = (e.r1 as f32 * sc3[0]) as f64;
        let r2c = (e.r2 as f32 * sc3[1]) as f64;
        let r2s = (e.r2 as f32 * sc3[0]) as f64;
        let span = l.th2 - l.th1;
        let mut n = dtol((span - l.d / 2.0) / l.d + 1.0) as i64;
        if n == 0 {
            n = 1;
        }
        let mut i: i64 = 0;
        while i <= n {
            if i == n {
                l.th1 = l.th2;
            }
            self.angle_to_sincos(dtol(l.th1), &mut sc);
            let (s, c) = (sc[0] as f64, sc[1] as f64);
            let x = l.x0.wrapping_add(dtol(r1c * c - r2s * s));
            let y = l.y0.wrapping_add(dtol(r2c * s + r1s * c));
            self.plot_to(x, y, l.pen);
            l.pen = if l.flag != 0 { -1 } else { 0 };
            l.th1 += l.d;
            i += 1;
        }
    }

    /// 0x09824: arc renderer with single-precision sin/cos, starting one step after θ1.
    /// Unreferenced in 2.30.
    #[allow(dead_code)]
    fn arc_draw_float(&mut self, a: &mut Arc) {
        if self.arc_prepare(a) == 0 {
            return;
        }
        let span = a.th2 - a.th1;
        let n = dtol((span - a.d / 2.0) / a.d) as i64;
        if n == 0 {
            return;
        }
        let pen: i16 = if a.flag != 0 { -1 } else { 0 };
        let mut i: i64 = 0;
        while i < n {
            a.th1 += a.d;
            let mut sc = [0f32; 2];
            self.angle_to_sincos(dtol(a.th1), &mut sc);
            let x = a.x0.wrapping_add(ftol(a.r1 as f32 * sc[1]));
            let y = a.y0.wrapping_add(ftol(a.r2 as f32 * sc[0]));
            self.plot_to(x, y, pen);
            i += 1;
        }
    }

    /// 0x09992
    ///
    /// Spline state machine. op 0/1 = start open curve (pen 0/1 for the first segment), 4/5 =
    /// start closed curve, 2 = add point, 3 = finish. Only the low byte selects the op, and
    /// only when the high byte is 0.
    pub fn spline_feed(&mut self, op: i16, x: i32, y: i32) {
        if (op as u16) >> 8 != 0 {
            return;
        }
        let st = &mut self.plot;
        match op as u8 {
            0 => (st.spline_closed, st.spline_n, st.spline_pen) = (0, 1, 0),
            1 => (st.spline_closed, st.spline_n, st.spline_pen) = (0, 1, 1),
            4 => (st.spline_closed, st.spline_n, st.spline_pen) = (1, 0, 0),
            5 => (st.spline_closed, st.spline_n, st.spline_pen) = (1, 0, 1),
            2 => {
                let n = st.spline_n;
                if let Some(i) = usize::try_from(n).ok().filter(|&i| i < 4) {
                    st.spline_x[i] = x;
                    st.spline_y[i] = y;
                }
                if n >= 3 {
                    if st.spline_closed == 0 && st.spline_pen != -1 {
                        // First segment of an open curve: extrapolate p0.
                        let (xs, ys) = (st.spline_x, st.spline_y);
                        st.spline_x[0] = xs[1]
                            .wrapping_mul(3)
                            .wrapping_sub(xs[2].wrapping_mul(2))
                            .wrapping_add(xs[3])
                            .wrapping_sub(xs[2]);
                        st.spline_y[0] = ys[1]
                            .wrapping_mul(3)
                            .wrapping_sub(ys[2].wrapping_mul(2))
                            .wrapping_add(ys[3])
                            .wrapping_sub(ys[2]);
                    }
                    let pen = st.spline_pen;
                    self.spline_step(pen);
                    self.plot.spline_pen = -1;
                } else {
                    if n == 2 && st.spline_closed == 1 {
                        st.spline_first_x.copy_from_slice(&st.spline_x[..3]);
                        st.spline_first_y.copy_from_slice(&st.spline_y[..3]);
                    }
                    st.spline_n = n.wrapping_add(1);
                }
            }
            3 => {
                if st.spline_n < 3 {
                    return;
                }
                if st.spline_closed == 0 {
                    if st.spline_pen != -1 {
                        // Only two points: extrapolate p0 too.
                        let (xs, ys) = (st.spline_x, st.spline_y);
                        st.spline_x[0] = xs[1].wrapping_add(xs[1]).wrapping_sub(xs[2]);
                        st.spline_y[0] = ys[1].wrapping_add(ys[1]).wrapping_sub(ys[2]);
                    }
                    let (xs, ys) = (st.spline_x, st.spline_y);
                    st.spline_x[3] = xs[2]
                        .wrapping_mul(3)
                        .wrapping_sub(xs[1].wrapping_mul(2))
                        .wrapping_sub(xs[1])
                        .wrapping_add(xs[0]);
                    st.spline_y[3] = ys[2]
                        .wrapping_mul(3)
                        .wrapping_sub(ys[1].wrapping_mul(2))
                        .wrapping_sub(ys[1])
                        .wrapping_add(ys[0]);
                    let pen = st.spline_pen;
                    self.spline_step(pen);
                } else {
                    // Close the curve through the first three points.
                    for k in 0..3 {
                        self.plot.spline_x[3] = self.plot.spline_first_x[k];
                        self.plot.spline_y[3] = self.plot.spline_first_y[k];
                        let pen = self.plot.spline_pen;
                        self.spline_step(pen);
                        self.plot.spline_pen = -1;
                    }
                }
            }
            _ => {}
        }
    }

    /// `spline_segment` on the RAM window followed by the window shift that the firmware does
    /// inside `spline_segment` (the stub takes shared slices). Equivalent: the shift happens
    /// after the coefficients are computed.
    fn spline_step(&mut self, pen: i16) {
        let xs = self.plot.spline_x;
        let ys = self.plot.spline_y;
        self.spline_segment(&xs, &ys, pen);
        self.plot.spline_x.copy_within(1..4, 0);
        self.plot.spline_y.copy_within(1..4, 0);
    }

    /// 0x09d24
    ///
    /// Draws the Catmull-Rom segment p1..p2 of the 4-point window. The parameter runs over
    /// 0..0x8000 (0..0.5 in 16.16), which supplies the basis' ½ factors. The window shift of
    /// the original is done by the caller (`spline_feed`).
    pub fn spline_segment(&mut self, xs: &[i32], ys: &[i32], pen: i16) {
        let mut cx = [0i32; 4];
        let mut cy = [0i32; 4];
        let nx = self.spline_coeffs(&mut cx, xs) as u32;
        let mut n = self.spline_coeffs(&mut cy, ys) as u32;
        if n < nx {
            n = nx;
        }
        if n < 4 {
            n = 4;
        }
        // Note: for n > 0x10000 (|p1-p2| > 4M units) the step is 0 and the firmware loops
        // forever here; kept as is.
        let step = ((0x10000u32 / n).wrapping_add(1) >> 1) as u16;
        let mut t: u16 = 0;
        let mut pen = pen;
        loop {
            let y = self.spline_eval_fx(&cy, t);
            let x = self.spline_eval_fx(&cx, t);
            self.plot_to(x, y, pen);
            pen = -1;
            t = t.wrapping_add(step);
            if (t as i16) < 0 {
                break;
            }
        }
        let y = self.spline_eval_fx(&cy, 0x8000);
        let x = self.spline_eval_fx(&cx, 0x8000);
        self.plot_to(x, y, pen);
    }

    /// 0x09ebc
    ///
    /// Per-axis coefficients of the window `p[0..4]`; returns |p1−p2|/64, the step hint.
    pub fn spline_coeffs(&mut self, c: &mut [i32], p: &[i32]) -> i32 {
        let d1 = p[1].wrapping_sub(p[0]);
        let d2 = p[2].wrapping_sub(p[0]);
        let d3 = p[3].wrapping_sub(p[0]);
        c[0] = d1
            .wrapping_mul(3)
            .wrapping_sub(d2.wrapping_mul(3))
            .wrapping_add(d3)
            .wrapping_mul(4);
        c[1] = d2
            .wrapping_mul(4)
            .wrapping_sub(d1.wrapping_mul(5))
            .wrapping_sub(d3)
            .wrapping_mul(2);
        c[2] = d2;
        c[3] = p[1];
        let diff = d1.wrapping_sub(d2);
        let a = if diff < 0 { d2.wrapping_sub(d1) } else { diff };
        a.wrapping_div(64)
    }

    /// 0x09fc4
    ///
    /// Horner evaluation of `c` at `t` (16.16), with a rounded sign-magnitude multiply.
    pub fn spline_eval_fx(&mut self, c: &[i32], t: u16) -> i32 {
        let t = t as u32;
        let mut v = c[0];
        for &ci in &c[1..4] {
            let neg = v < 0;
            let m = v.unsigned_abs();
            let r = (m >> 16)
                .wrapping_mul(t)
                .wrapping_add(((m & 0xffff).wrapping_mul(t).wrapping_add(0x8000)) >> 16);
            v = if neg {
                (r as i32).wrapping_neg()
            } else {
                r as i32
            };
            v = v.wrapping_add(ci);
        }
        v
    }

    // =====================================================================
    // Resets
    // =====================================================================

    /// 0x102ae
    pub fn plot_soft_reset(&mut self, keep_term: i16) {
        self.cmd_nop_A();
        self.reset_line_type();
        if keep_term == 0 {
            self.init_terminators();
        }
        self.clip_reset();
    }

    /// 0x110ba: empty the clip polygon stack (top of work-buffer region 1, growing down).
    pub fn clip_reset(&mut self) {
        let sp = wb_off(self.g.workbuf_ptrs[2], -4);
        wb_wr32(&mut self.workbuf, sp, 0); // polygon count
        self.plot.clip_sp = wb_off(sp, -4);
        self.plot.clip_top = self.plot.clip_sp;
        self.clip_begin();
    }

    /// 0x11102
    pub fn clip_begin(&mut self) {
        self.plot.clip_limit = self.g.workbuf_ptrs[1];
        wb_wr32(&mut self.workbuf, self.plot.clip_limit, 0);
    }

    /// 0x1112c: `> x1,y1,...` adds a clip polygon; no parameters clears them all.
    pub fn cmd_clip(&mut self) {
        if self.end_of_params() != 0 {
            self.clip_reset();
            return;
        }
        self.clip_begin();
        let cnt_at = wb_off(self.g.workbuf_ptrs[2], -4);
        let polys = wb_rd32(&self.workbuf, cnt_at);
        wb_wr32(&mut self.workbuf, cnt_at, polys.wrapping_add(1));
        let count = self.plot.clip_sp;
        wb_wr32(&mut self.workbuf, count, 0);
        self.plot.clip_sp = wb_off(self.plot.clip_sp, -4);
        while self.end_of_params() == 0 {
            if self.plot.clip_sp <= self.plot.clip_limit {
                break;
            }
            let (mut x, mut y) = (0, 0);
            self.read_point(&mut x, &mut y);
            let n = wb_rd32(&self.workbuf, count);
            wb_wr32(&mut self.workbuf, count, n.wrapping_add(1));
            wb_wr32(&mut self.workbuf, self.plot.clip_sp, x);
            self.plot.clip_sp = wb_off(self.plot.clip_sp, -4);
            wb_wr32(&mut self.workbuf, self.plot.clip_sp, y);
            self.plot.clip_sp = wb_off(self.plot.clip_sp, -4);
        }
        self.plot.clip_sp = wb_off(self.plot.clip_sp, -4);
    }

    /// 0x11d50: angle as number·100 + first two fraction digits. Leaves the combined fraction
    /// in `num_frac1`, as the firmware does.
    pub fn read_angle(&mut self) -> i32 {
        let v = self.read_number().wrapping_mul(100);
        self.g.num_frac1 = self
            .g
            .num_frac1
            .wrapping_mul(10)
            .wrapping_add(self.g.num_frac2);
        if v < 0 {
            self.g.num_frac1 = self.g.num_frac1.wrapping_neg();
        }
        v.wrapping_add(self.g.num_frac1 as i32)
    }

    /// 0x131f2
    pub fn set_lower_left(&mut self, x: i32, y: i32) {
        self.g.win_ll_x = x;
        self.g.win_ll_y = y;
        self.update_window();
    }

    /// 0x1321e
    pub fn set_upper_right(&mut self, x: i32, y: i32) -> i16 {
        self.g.win_ur_x = x;
        self.g.win_ur_y = y;
        self.update_window();
        self.g.ur_set = 1;
        1
    }

    /// 0x13a8c
    pub fn reset_line_type(&mut self) {
        self.g.line_pitch_arg = 2000;
        self.g.line_type_arg = 0;
        self.set_line_type(0, 2000);
    }

    // =====================================================================
    // Line commands
    // =====================================================================

    /// 0x13ada
    pub fn plot_abs(&mut self, pen: i16) {
        let (mut x, mut y) = (0, 0);
        self.read_point(&mut x, &mut y);
        self.plot_to(x, y, pen);
    }

    /// 0x13b16
    pub fn plot_rel(&mut self, pen: i16) {
        let (mut x, mut y) = (0, 0);
        self.read_point(&mut x, &mut y);
        let x = x.wrapping_add(self.g.cur_x);
        let y = y.wrapping_add(self.g.cur_y);
        self.plot_to(x, y, pen);
    }

    /// 0x13b7e: `B l` line pitch, `BS` (no-op), `BZ` Bézier.
    pub fn cmd_B(&mut self) {
        if self.rx_peek() == b'S' as u16 {
            self.rx_getc();
            self.hook_B();
        } else if self.rx_peek() == b'Z' as u16 {
            self.rx_getc();
            self.cmd_BZ();
        } else {
            let pitch = self.read_coord();
            self.g.line_pitch_arg = pitch;
            let t = self.g.line_type_arg;
            self.set_line_type(t, pitch);
        }
    }

    /// 0x13bca: `D x1,y1,...`
    pub fn cmd_D(&mut self) {
        while self.end_of_params() == 0 {
            self.plot_abs(1);
        }
    }

    /// 0x13be8: `E dx1,dy1,...`
    pub fn cmd_E(&mut self) {
        while self.end_of_params() == 0 {
            self.plot_rel(1);
        }
    }

    /// 0x13c22: `H` home: undo the accumulated chart feed.
    pub fn cmd_H(&mut self) {
        self.hook_nop();
        self.motion_flush();
        let f = self.g.feed_total.wrapping_neg();
        self.motion_line_wait(f, 0, 0);
        self.wait_motion_done();
        self.sync_device_pos();
    }

    /// 0x13c58: `J n` pen select, ignored.
    pub fn cmd_J(&mut self) {
        self.read_int();
    }

    /// 0x13c68: `L p` | `L 100,n,a,b[,c]`
    pub fn cmd_L(&mut self) {
        let p = self.read_int();
        if p != 100 {
            self.g.line_type_arg = p as i16;
            let (t, pitch) = (self.g.line_type_arg, self.g.line_pitch_arg);
            self.set_line_type(t, pitch);
            return;
        }
        self.g.user_lt_n = self.read_int() as i16;
        if self.g.user_lt_n > 3 || self.g.user_lt_n <= 0 {
            return;
        }
        let v = self.read_coord();
        if v <= 0 {
            return;
        }
        self.g.user_lt_a = v;
        let v = self.read_coord();
        if v <= 0 {
            return;
        }
        self.g.user_lt_b = v;
        if self.g.user_lt_n > 1 {
            let v = self.read_coord();
            if v < 1 {
                return;
            }
            self.g.user_lt_c = v;
        }
        self.g.line_type = 100;
        self.g.line_type_arg = 100;
        let n = self.g.user_lt_n;
        self.set_user_line_type(n);
    }

    /// 0x13d3e: `M x,y`
    pub fn cmd_M(&mut self) {
        self.plot_abs(0);
    }

    /// 0x13d50: `O dx,dy`
    pub fn cmd_O(&mut self) {
        self.plot_rel(0);
    }

    // =====================================================================
    // Axis 'X'
    // =====================================================================

    /// 0x13d62: relative pen-down step `d` along and `t` across the axis.
    pub fn axis_draw_rel(&mut self, d: i32, t: i32) {
        let (dx, dy) = if self.g.axis_type == 0 || self.g.axis_type == 2 {
            (t, d)
        } else {
            (d, t)
        };
        let x = dx.wrapping_add(self.g.cur_x);
        let y = dy.wrapping_add(self.g.cur_y);
        self.plot_solid(x, y, 1);
    }

    /// 0x13dc2: tick position computed from the start: (x0,y0) + q·(r−n) along the axis.
    pub fn axis_tick_exact(&mut self, x0: i32, y0: i32, q: i32, n: i16, r: i16) {
        let s = (r.wrapping_sub(n) as f64) * (q as f64) / (r as f64);
        let (mut x, mut y) = (x0, y0);
        if self.g.axis_type == 0 || self.g.axis_type == 2 {
            y = y.wrapping_add(dtol(s));
        } else {
            x = x.wrapping_add(dtol(s));
        }
        self.plot_solid(x, y, 1);
    }

    /// 0x13eb4: `X p,q,r[,t1,t2]` axis with r intervals of q and r+1 ticks.
    pub fn cmd_X(&mut self) {
        let x0 = self.g.cur_x;
        let y0 = self.g.cur_y;
        self.g.axis_type = self.read_int() as i16;
        let q = self.read_coord();
        let r = self.read_int() as i16;
        if r == 0 {
            return;
        }
        // The firmware computes q / r here and never uses the result.
        let mut t2 = 200;
        let mut t1 = 200;
        if self.end_of_params() == 0 {
            t1 = self.read_coord();
        }
        if self.end_of_params() == 0 {
            t2 = self.read_coord();
        }
        let back = t1.wrapping_neg().wrapping_sub(t2);
        let mut n = r;
        loop {
            self.axis_draw_rel(0, t1);
            self.axis_draw_rel(0, back);
            self.axis_draw_rel(0, t2);
            n = n.wrapping_sub(1);
            if n < 0 {
                break;
            }
            if self.g.axis_type >= 2 {
                self.axis_tick_exact(x0, y0, q, n, r);
            } else {
                self.axis_draw_rel(q, 0);
            }
        }
    }

    /// 0x13ffa
    pub fn cmd_set_origin(&mut self) {
        self.set_origin_here();
    }

    // =====================================================================
    // Window, offset, factor
    // =====================================================================

    /// 0x1777c: `Z x,y`
    pub fn cmd_upper_right(&mut self) {
        let (mut x, mut y) = (0, 0);
        self.read_point(&mut x, &mut y);
        self.set_upper_right(x, y);
    }

    /// 0x177da: `\ x,y`
    pub fn cmd_lower_left(&mut self) {
        let (mut x, mut y) = (0, 0);
        self.read_point(&mut x, &mut y);
        self.set_lower_left(x, y);
    }

    /// 0x17838: `^ x,y` offset; the physical pen position is kept.
    pub fn cmd_offset(&mut self) {
        let (mut x, mut y) = (0, 0);
        self.read_point(&mut x, &mut y);
        self.g.dev_x = self.g.dev_x.wrapping_add(self.g.offset_x.wrapping_sub(x));
        self.g.dev_y = self.g.dev_y.wrapping_add(self.g.offset_y.wrapping_sub(y));
        self.g.offset_x = x;
        self.g.offset_y = y;
        self.sync_user_pos();
    }

    /// 0x1919a
    ///
    /// Accepted only if all are non-zero, |p/r|,|q/r| < 9 and |r/p|,|r/q| ≤ 4096. The
    /// `factor_unity` bits flag an axis whose factor is *not* 1 (0x5555 x, 0xaaaa y); the
    /// firmware computes them twice.
    pub fn set_factor(&mut self, p: i32, q: i32, r: i32) {
        if r == 0 || p == 0 || q == 0 {
            return;
        }
        if div_l(p, r).wrapping_abs() >= 9 || div_l(q, r).wrapping_abs() >= 9 {
            return;
        }
        if div_l(r, p).wrapping_abs() > 0x1000 || div_l(r, q).wrapping_abs() > 0x1000 {
            return;
        }
        self.g.factor_p = p;
        self.g.factor_q = q;
        self.g.factor_r = r;
        for _ in 0..2 {
            self.g.factor_unity = if p as f64 / r as f64 == 1.0 {
                0
            } else {
                0x5555
            };
            if q as f64 / r as f64 != 1.0 {
                self.g.factor_unity |= 0xaaaau16 as i16;
            }
        }
        self.sync_user_pos();
    }

    /// 0x19444: window corners → clip box; a reversed corner sets `orient_flags` bit 6 (for
    /// either axis, as in the firmware).
    pub fn update_window(&mut self) {
        self.g.orient_flags = 0;
        if self.g.win_ll_x < self.g.win_ur_x {
            self.g.clip_xmin = self.g.win_ll_x;
            self.g.clip_xmax = self.g.win_ur_x;
        } else {
            self.g.clip_xmin = self.g.win_ur_x;
            self.g.clip_xmax = self.g.win_ll_x;
            self.g.orient_flags |= 0x40;
        }
        if self.g.win_ll_y < self.g.win_ur_y {
            self.g.clip_ymin = self.g.win_ll_y;
            self.g.clip_ymax = self.g.win_ur_y;
        } else {
            self.g.clip_ymin = self.g.win_ur_y;
            self.g.clip_ymax = self.g.win_ll_y;
            self.g.orient_flags |= 0x40;
        }
        self.sync_user_pos();
    }

    // =====================================================================
    // Plot pipeline
    // =====================================================================

    /// 0x1db80: plot entry point: line type → clip polygons → transform → device.
    pub fn plot_to(&mut self, x: i32, y: i32, pen: i16) {
        self.plot_linetype(x, y, pen);
    }

    /// 0x1dba8
    pub fn set_line_type_raw(&mut self, lt: i16) {
        self.g.line_type = lt;
    }

    /// 0x1dbc0
    ///
    /// Accepts types −8..9 (the firmware's compare excludes −9); a non-zero pitch is stored as
    /// its absolute value. The dash state restarts in any case, except for type 100.
    pub fn set_line_type(&mut self, type_: i16, pitch: i32) {
        if type_ == 100 {
            return;
        }
        if type_ > -9 && type_ <= 9 {
            self.g.line_type = type_;
            if pitch != 0 {
                self.g.line_pitch = pitch.wrapping_abs();
            }
        }
        self.dash_restart();
    }

    /// 0x1dc18
    pub fn dash_restart(&mut self) {
        let lt = self.g.line_type;
        if lt != 0 && lt != 9 {
            if lt == 100 {
                self.user_dash_restart();
                self.user_dash_next();
            } else {
                self.dash_select_pattern();
                self.dash_next_element();
            }
        }
    }

    /// 0x1dc5e
    pub fn dash_next(&mut self) {
        let lt = self.g.line_type;
        if lt != 0 && lt != 9 {
            if lt == 100 {
                self.user_dash_next();
            } else {
                self.dash_next_element();
            }
        }
    }

    /// 0x1dc9e: point the dash state at the start of pattern |line_type|.
    fn dash_select_pattern(&mut self) {
        let n = self.g.line_type.unsigned_abs();
        if n == 0 || n == 9 {
            return;
        }
        if n == 10 {
            self.plot.dash_pat = 10;
            self.plot.dash_period_left = self.plot.pattern10_period;
        } else {
            // TODO: only 1..8 are reachable (`set_line_type` limits the type); other values
            // would make the firmware read RAM past the pattern table. Wrapped into 1..8 here.
            let n = ((n - 1) & 7) + 1;
            self.plot.dash_pat = n;
            self.plot.dash_period_left = self.plot.line_periods[n as usize - 1] as i32;
        }
        self.plot.dash_idx = 0;
        self.plot.dash_pitch_left = self.g.line_pitch;
    }

    /// Word at the dash pattern pointer (0xffff past the end of a slot).
    fn dash_word(&self) -> u16 {
        let i = self.plot.dash_idx;
        let w = if self.plot.dash_pat == 10 {
            self.plot.pattern10.get(i)
        } else {
            self.plot
                .line_patterns
                .get((self.plot.dash_pat as usize).wrapping_sub(1))
                .and_then(|p| p.get(i))
        };
        w.copied().unwrap_or(0xffff)
    }

    /// 0x1dd5a
    ///
    /// Next pattern element; its length is scaled so that the whole period spreads exactly
    /// over `line_pitch` (remaining length × remaining pitch / remaining period).
    pub fn dash_next_element(&mut self) {
        let elem = loop {
            let w = self.dash_word();
            if w != 0xffff {
                self.plot.dash_idx += 1;
                break w;
            }
            self.dash_select_pattern();
        };
        self.plot.dash_elem = elem;
        let len = (elem & 0x7fff) as i32;
        let (pitch, period) = (self.plot.dash_pitch_left, self.plot.dash_period_left);
        self.plot.dash_len = self.muldiv(len, pitch, period);
        self.plot.dash_period_left = self.plot.dash_period_left.wrapping_sub(len);
        self.plot.dash_pitch_left = self.plot.dash_pitch_left.wrapping_sub(self.plot.dash_len);
    }

    /// 0x1de20
    fn user_dash_restart(&mut self) {
        self.plot.user_dash_count = self.g.user_lt_n.wrapping_mul(2);
        self.plot.user_dash_idx = 0;
    }

    /// 0x1de48
    fn user_dash_next(&mut self) {
        if self.plot.user_dash_count == 0 {
            self.user_dash_restart();
        }
        self.plot.user_dash_count = self.plot.user_dash_count.wrapping_sub(1);
        let v = self
            .plot
            .user_lt
            .get(self.plot.user_dash_idx)
            .copied()
            .unwrap_or(0);
        self.plot.dash_elem = (v >> 16) as u16;
        self.plot.dash_len = (v & 0x7fff_ffff) as i32;
        self.plot.user_dash_idx += 1;
    }

    /// 0x1deb6: length of the segment from the current point (also stored with its vector).
    pub fn seg_length(&mut self, x: i32, y: i32) -> i32 {
        let dx = x.wrapping_sub(self.g.cur_x);
        let dy = y.wrapping_sub(self.g.cur_y);
        let len = self.hypot_l(dx, dy);
        if len == 0 {
            self.plot.seg_len = 0;
        } else {
            self.plot.seg_dx = dx;
            self.plot.seg_dy = dy;
            self.plot.seg_len = len;
        }
        self.plot.seg_len
    }

    /// 0x1df5e
    ///
    /// Line-type stage. Pen up restarts the pattern. Type 9 draws dots at the vertices
    /// (pen 0x20 at the start). Other types split the segment into dashes; a negative type
    /// fits a whole number of periods into the segment, starting with half a first dash.
    pub fn plot_linetype(&mut self, x: i32, y: i32, pen: i16) {
        if self.g.linetype_hold == 0 {
            self.plot.lt_target_x = x;
            self.plot.lt_target_y = y;
        }
        if pen == 0 {
            self.dash_restart();
            self.plot_raw(x, y, 0);
            return;
        }
        let len = self.seg_length(x, y);
        let lt = self.g.line_type;
        if lt == 0 {
            self.plot_raw(x, y, pen);
        } else if lt == 9 {
            let (cx, cy) = (self.g.cur_x, self.g.cur_y);
            self.plot_raw(cx, cy, 0x20);
            self.plot_raw(x, y, 0);
            self.plot_raw(x, y, pen);
        } else if len == 0 {
            let p = if self.plot.dash_elem & 0x8000 != 0 {
                pen
            } else {
                0
            };
            self.plot_raw(x, y, p);
        } else {
            self.plot.dashing = 1;
            let (x0, y0) = (self.g.cur_x, self.g.cur_y);
            let saved_pitch = self.g.line_pitch;
            if self.g.line_type < 0 {
                let seg = self.plot.seg_len;
                let mut n = div_l(seg, self.g.line_pitch);
                if rem_l(seg, self.g.line_pitch) != 0 {
                    n = n.wrapping_add(1);
                }
                self.g.line_pitch = div_l(seg, n);
                self.dash_restart();
                self.plot.dash_len /= 2;
            }
            let mut pos = self.plot.dash_len;
            while pos < self.plot.seg_len {
                let p = if self.plot.dash_elem & 0x8000 != 0 {
                    pen
                } else {
                    0
                };
                let (sdx, sdy, sl) = (self.plot.seg_dx, self.plot.seg_dy, self.plot.seg_len);
                let py = y0.wrapping_add(self.muldiv(sdy, pos, sl));
                let px = x0.wrapping_add(self.muldiv(sdx, pos, sl));
                self.plot_raw(px, py, p);
                self.dash_next();
                pos = pos.wrapping_add(self.plot.dash_len);
            }
            self.plot.dash_len = pos.wrapping_sub(self.plot.seg_len);
            self.g.line_pitch = saved_pitch;
            if self.plot.dash_elem & 0x8000 != 0 {
                self.plot_raw(x, y, pen);
            } else {
                self.plot_raw(x, y, 0);
                if self.g.line_type == -1 && pen != 0 {
                    self.plot_raw(x, y, pen);
                }
            }
            self.plot.dashing = 0;
        }
    }

    /// 0x1e23e
    ///
    /// User → device: factor (axes flagged in `factor_unity`), rotation, orientation (swap
    /// unless 0x60, bit 6 mirrors x, bit 5 mirrors y), then Cohen–Sutherland clipping against
    /// the window and `plot_device`. When the start was outside, a pen-up move to the entry
    /// point is emitted first.
    pub fn plot_transform(&mut self, x: i32, y: i32, pen: i16) {
        let (mut x, mut y) = (x, y);
        if self.g.factor_unity & 1 != 0 {
            let (p, r) = (self.g.factor_p, self.g.factor_r);
            x = self.muldiv(x, p, r);
        }
        if self.g.factor_unity & 2 != 0 {
            let (q, r) = (self.g.factor_q, self.g.factor_r);
            y = self.muldiv(y, q, r);
        }
        if self.g.rot_enabled != 0 {
            self.rotate_point(&mut x, &mut y);
        }
        let of = self.g.orient_flags;
        if of != 0 {
            if of != 0x60 {
                core::mem::swap(&mut x, &mut y);
            }
            if of & 0x40 != 0 {
                x = self.g.hw_max_x.wrapping_sub(x);
            }
            if of & 0x20 != 0 {
                y = self.g.hw_max_y.wrapping_sub(y);
            }
        }
        let mut prev = [self.g.dev_x, self.g.dev_y];
        self.g.dev_x = x;
        self.g.dev_y = y;
        let mut c0 = self.g.cur_outcode;
        let mut c1 = self.window_outcode(&[x, y]);
        self.g.cur_outcode = c1;
        if c0 != 0 || c1 != 0 {
            if c0 & c1 != 0 {
                return; // nop_1e792
            }
            if c0 != 0 {
                match c0 & 3 {
                    1 => {
                        prev[1] = self.clip_isect_xmax(prev[0], prev[1], x, y);
                        prev[0] = self.g.clip_xmax;
                        c0 = self.window_outcode(&prev);
                    }
                    2 => {
                        prev[1] = self.clip_isect_xmin(prev[0], prev[1], x, y);
                        prev[0] = self.g.clip_xmin;
                        c0 = self.window_outcode(&prev);
                    }
                    _ => {}
                }
                match c0 & 0xc {
                    4 => {
                        prev[0] = self.clip_isect_ymax(prev[0], prev[1], x, y);
                        prev[1] = self.g.clip_ymax;
                        c0 = self.window_outcode(&prev);
                    }
                    8 => {
                        prev[0] = self.clip_isect_ymin(prev[0], prev[1], x, y);
                        prev[1] = self.g.clip_ymin;
                        c0 = self.window_outcode(&prev);
                    }
                    _ => {}
                }
                if c0 == 0 {
                    self.plot_device(prev[0], prev[1], 0);
                }
            }
            if c0 != 0 || c1 != 0 {
                if c0 & c1 != 0 {
                    return;
                }
                match c1 & 3 {
                    1 => {
                        y = self.clip_isect_xmax(x, y, prev[0], prev[1]);
                        x = self.g.clip_xmax;
                        c1 = self.window_outcode(&[x, y]);
                    }
                    2 => {
                        y = self.clip_isect_xmin(x, y, prev[0], prev[1]);
                        x = self.g.clip_xmin;
                        c1 = self.window_outcode(&[x, y]);
                    }
                    _ => {}
                }
                match c1 & 0xc {
                    4 => {
                        x = self.clip_isect_ymax(x, y, prev[0], prev[1]);
                        y = self.g.clip_ymax;
                        c1 = self.window_outcode(&[x, y]);
                    }
                    8 => {
                        x = self.clip_isect_ymin(x, y, prev[0], prev[1]);
                        y = self.g.clip_ymin;
                        c1 = self.window_outcode(&[x, y]);
                    }
                    _ => {}
                }
                if c0 & c1 != 0 {
                    return;
                }
            }
        }
        self.plot_device(x, y, pen);
    }

    /// 0x1e7a8
    ///
    /// Outcode 1: x > xmax, 2: x < xmin, 4: y > ymax, 8: y < ymin. Until `Z` is given
    /// (`ur_set`), the roll-feed axis is unbounded (x in portrait, y in landscape).
    pub fn window_outcode(&mut self, pt: &[i32; 2]) -> i16 {
        let mut code: u16 = if pt[0] > self.g.clip_xmax {
            1
        } else if pt[0] < self.g.clip_xmin {
            2
        } else {
            0
        };
        if pt[1] > self.g.clip_ymax {
            code |= 4;
        } else if pt[1] < self.g.clip_ymin {
            code |= 8;
        }
        if self.g.ur_set == 0 {
            code &= if self.g.landscape == 0 {
                0xfffe
            } else {
                0xfffb
            };
        }
        code as i16
    }

    /// 0x1e86a: rotate about (`rot_cx`,`rot_cy`) by the stored float sin/cos.
    pub fn rotate_point(&mut self, x: &mut i32, y: &mut i32) {
        let dx = x.wrapping_sub(self.g.rot_cx) as f64;
        let dy = y.wrapping_sub(self.g.rot_cy) as f64;
        let s = self.g.rot_sin as f64;
        let c = self.g.rot_cos as f64;
        *x = dtol(c * dx - s * dy).wrapping_add(self.g.rot_cx);
        *y = dtol(s * dx + c * dy).wrapping_add(self.g.rot_cy);
    }

    /// 0x1e9a6: y where (x1,y1)→(x2,y2) meets x = clip_xmax.
    pub fn clip_isect_xmax(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) -> i32 {
        if x2 == x1 {
            return y1;
        }
        let e = self.g.clip_xmax;
        self.muldiv(y2.wrapping_sub(y1), e.wrapping_sub(x1), x2.wrapping_sub(x1))
            .wrapping_add(y1)
    }

    /// 0x1e9fc: y where the segment meets x = clip_xmin.
    pub fn clip_isect_xmin(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) -> i32 {
        if x2 == x1 {
            return y1;
        }
        let e = self.g.clip_xmin;
        self.muldiv(y2.wrapping_sub(y1), e.wrapping_sub(x1), x2.wrapping_sub(x1))
            .wrapping_add(y1)
    }

    /// 0x1ea52: x where the segment meets y = clip_ymax.
    pub fn clip_isect_ymax(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) -> i32 {
        if y2 == y1 {
            return x1;
        }
        let e = self.g.clip_ymax;
        self.muldiv(x2.wrapping_sub(x1), e.wrapping_sub(y1), y2.wrapping_sub(y1))
            .wrapping_add(x1)
    }

    /// 0x1eaa8: x where the segment meets y = clip_ymin.
    pub fn clip_isect_ymin(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) -> i32 {
        if y2 == y1 {
            return x1;
        }
        let e = self.g.clip_ymin;
        self.muldiv(x2.wrapping_sub(x1), e.wrapping_sub(y1), y2.wrapping_sub(y1))
            .wrapping_add(x1)
    }

    /// 0x1eafe: plot without line type (updates the segment vector first).
    pub fn plot_solid(&mut self, x: i32, y: i32, pen: i16) {
        self.seg_length(x, y);
        self.plot_raw(x, y, pen);
    }

    /// 0x1eb2c
    pub fn plot_raw(&mut self, x: i32, y: i32, pen: i16) {
        self.set_pos_and_plot(x, y, pen);
    }

    /// 0x1eb52
    pub fn set_pos_and_plot(&mut self, x: i32, y: i32, pen: i16) {
        self.g.cur_x = x;
        self.g.cur_y = y;
        self.plot_clip_poly(x, y, pen);
    }

    /// 0x1eb88
    ///
    /// Clip-polygon stage: a pen-down segment is cut at every polygon edge crossing and the
    /// pieces alternate pen up/down (even-odd), starting up if the touch count is odd.
    pub fn plot_clip_poly(&mut self, x: i32, y: i32, pen: i16) {
        self.plot.clip_end_x = x;
        self.plot.clip_end_y = y;
        let mut pen = pen;
        if pen != 0 {
            // 0xffb11c: pointer to the polygon count (end of work-buffer region 2, minus 4).
            let end4 = wb_off(self.g.workbuf_ptrs[3], -4);
            if self.plot.clip_sp < wb_off(end4, -0x10) {
                let (mut n, mut touch, mut flags) = (0i16, 0i16, 0i16);
                let mut hits = self.plot.clip_hits;
                let (px, py) = (self.g.clip_prev_x, self.g.clip_prev_y);
                self.clip_segment_hits(
                    end4 as i32,
                    &mut hits,
                    px,
                    py,
                    x,
                    y,
                    &mut n,
                    &mut touch,
                    &mut flags,
                );
                if n != 0 {
                    n = n.wrapping_add(1);
                    self.clip_sort_hits(flags as u8, n as i32, &mut hits);
                    self.plot.clip_hits = hits;
                    let mut p: i16 = if touch & 1 != 0 { 0 } else { 1 };
                    let (mut hx, mut hy) = (x, y);
                    let mut k: i16 = 1;
                    let mut i = 0usize;
                    while k <= n && i + 1 < hits.len() {
                        hx = hits[i];
                        hy = hits[i + 1];
                        i += 2;
                        self.plot_transform(hx, hy, p);
                        if hx == self.plot.clip_end_x && hy == self.plot.clip_end_y {
                            break;
                        }
                        p ^= 1;
                        k += 1;
                    }
                    self.g.clip_prev_x = hx;
                    self.g.clip_prev_y = hy;
                    return;
                }
                self.plot.clip_hits = hits;
                if touch & 1 != 0 {
                    pen = 0;
                }
            }
        }
        self.g.clip_prev_x = x;
        self.g.clip_prev_y = y;
        self.plot_transform(x, y, pen);
    }

    // =====================================================================
    // Line patterns
    // =====================================================================

    /// 0x2032e: user line type 100: [a down, b up] (+ [c down, b up] for n ≥ 2, twice for 3).
    pub fn set_user_line_type(&mut self, n: i16) {
        let (a, b, c) = (self.g.user_lt_a, self.g.user_lt_b, self.g.user_lt_c);
        self.plot.user_lt[0] = a as u32 | 0x8000_0000;
        self.plot.user_lt[1] = b as u32;
        self.g.line_pitch = a.wrapping_add(b);
        if n != 1 {
            self.plot.user_lt[2] = c as u32 | 0x8000_0000;
            self.plot.user_lt[3] = b as u32;
            self.g.line_pitch = self.g.line_pitch.wrapping_add(c).wrapping_add(b);
            if n != 2 {
                self.plot.user_lt[4] = c as u32 | 0x8000_0000;
                self.plot.user_lt[5] = b as u32;
                self.g.line_pitch = self.g.line_pitch.wrapping_add(c).wrapping_add(b);
            }
        }
        self.dash_restart();
    }

    /// 0x20478
    ///
    /// `n` = 0 reloads all 8 ROM patterns into RAM.
    pub fn load_line_patterns(&mut self, n: i16) {
        if n == 0 {
            for k in 0..8 {
                self.load_line_pattern(0, k, &[]);
            }
        } else {
            // TODO: for n != 0 the firmware calls load_line_pattern(n-1, E0-1, ER1) with two
            // more register arguments (slot+1 in E0, a source pointer in ER1) that this stub's
            // signature does not carry. The only caller (`plot_state_reset`) passes n = 0, so
            // the path is unreachable in 2.30; nothing is done here.
        }
    }

    /// 0x204ce
    ///
    /// Loads pattern `slot` (0..7 = line types 1..8) into RAM: from ROM (set A, or set B if
    /// `kana_enabled`) when `idx` = 0, else from `src` (big-endian u16 words). Lengths
    /// alternate pen down/up starting with down; the period is stored alongside.
    fn load_line_pattern(&mut self, idx: i16, slot: i16, src: &[u8]) {
        let (data, mut off): (&[u8], usize) = if idx == 0 {
            let base = if self.g.kana_enabled == 0 {
                0
            } else {
                (LINETYPES_SET_B_ADDR - rom::LINETYPES_ADDR) as usize
            };
            let mut off = base;
            let mut k = slot;
            // Each ROM pattern is preceded by 0xffff: skip slot+1 markers.
            while k >= 0 {
                while word_at(rom::LINETYPES, off) != 0xffff {
                    off += 2;
                }
                off += 2;
                k -= 1;
            }
            (rom::LINETYPES, off)
        } else {
            (src, 0)
        };
        let Some(s) = usize::try_from(slot).ok().filter(|&s| s < 8) else {
            // TODO: the firmware would write past the pattern table; not reachable.
            return;
        };
        let mut pen: u16 = 0;
        let mut sum: i16 = 0;
        let mut j = 0;
        loop {
            let w = word_at(data, off);
            if w == 0xffff {
                break;
            }
            pen ^= 0x8000;
            sum = sum.wrapping_add((w & 0x7fff) as i16);
            if j < PATTERN_WORDS {
                self.plot.line_patterns[s][j] = pen | (w & 0x7fff);
            }
            j += 1;
            off += 2;
        }
        self.plot.line_periods[s] = sum;
        if j < PATTERN_WORDS {
            self.plot.line_patterns[s][j] = 0xffff;
        }
    }
}
