//! Integer/fixed-point maths helpers and work-buffer layout.

use crate::{fmath, rom, Cc100, Hal, WORKBUF_SIZE};

/// ROM 0x2660a: default region sizes of the work buffer (receive buffer, clip buffer, ...).
const WORKBUF_DEFAULT_SIZES: [i32; 6] = [3072, 1024, 0, 0, 0, 0];
/// ROM 0x28cf6 / 0x28cfe: `angle_to_sincos` scale, millidegrees to radians.
#[allow(clippy::approx_constant)]
const SC_PI: f64 = 3.14159265358979;
const SC_DIV: f64 = 180000.0;

/// RAM private to this subsystem (globals not in `Globals`).
#[derive(Default)]
pub struct State {
    /// 0xffb11c `workbuf_end4`: end of region 2 minus 4 (offset into `workbuf`). Shared with
    /// the users of region 2.
    pub workbuf_end4: usize,
}

/// 0x23052 `__divmodsi4` quotient: signed 32-bit division, truncating.
/// TODO: a zero divisor leaves the H8S `divxu` result undefined; 0 is returned here.
pub(crate) fn divmodsi4(a: i32, b: i32) -> i32 {
    if b == 0 {
        0
    } else {
        a.wrapping_div(b)
    }
}

/// 0x161ae: signed 64/32 division. When |high word| >= |c| (quotient overflow, or c == 0) it
/// returns -1 (0xFFFFFFFF) without sign correction.
fn div64_32(n: i64, c: i32) -> i32 {
    let d = c.wrapping_abs();
    let un = n.wrapping_abs() as u64;
    let hi = (un >> 32) as i32;
    if hi.wrapping_sub(d) >= 0 {
        return -1;
    }
    let q = match un.checked_div(d as u32 as u64) {
        Some(q) => q as u32 as i32,
        None => return -1,
    };
    if ((n >> 32) as i32 ^ c) < 0 {
        q.wrapping_neg()
    } else {
        q
    }
}

impl<H: Hal> Cc100<H> {
    /// 0x06aac: offsets of the regions; `sizes[4]` is not used.
    pub fn workbuf_layout(&mut self) {
        let s = self.g.workbuf_sizes;
        let mut p: usize = 0;
        self.g.workbuf_ptrs[0] = p;
        p = p.wrapping_add(s[0] as usize);
        self.g.workbuf_ptrs[1] = p;
        p = p.wrapping_add(s[1] as usize);
        self.g.workbuf_ptrs[2] = p;
        p = p.wrapping_add(s[2] as usize);
        self.math.workbuf_end4 = p.wrapping_sub(4);
        self.g.workbuf_ptrs[3] = p;
        p = p.wrapping_add(s[3] as usize);
        self.g.workbuf_ptrs[4] = p;
        self.g.workbuf_ptrs[5] = p;
        p = p.wrapping_add(s[5] as usize);
        self.g.workbuf_ptrs[6] = p;
    }

    /// 0x06ba8: region 0 absorbs what the others leave of the 6 KiB.
    pub fn workbuf_fix_sizes(&mut self) {
        let sum = self
            .g
            .workbuf_sizes
            .iter()
            .fold(0i32, |a, &s| a.wrapping_add(s));
        self.g.workbuf_sizes[0] = self.g.workbuf_sizes[0].wrapping_add(WORKBUF_SIZE as i32 - sum);
    }

    /// 0x06c3c
    pub fn workbuf_init(&mut self) {
        self.g.workbuf_sizes = WORKBUF_DEFAULT_SIZES;
        self.workbuf_fix_sizes();
        self.workbuf_layout();
        self.clip_reset();
        self.rx_flush_masked();
    }

    /// 0x06c76: octagonal distance approximation (no sqrt), used by `bezier_draw`.
    pub fn approx_dist(&mut self, dx: i32, dy: i32) -> i32 {
        let a = dx.wrapping_abs();
        let b = dy.wrapping_abs();
        if a < b {
            if b < a.wrapping_mul(4) {
                return b.wrapping_add((a >> 1).wrapping_sub((b >> 2) >> 1));
            }
            b
        } else {
            if a < b.wrapping_mul(4) {
                return a.wrapping_add((b >> 1).wrapping_sub((a >> 2) >> 1));
            }
            a
        }
    }

    /// 0x0a12a: |a| x |b| / 2^14 with rounding, sign restored. No callers in 2.30.
    ///
    /// The original splits |a| into 16-bit halves through a big-endian stack long but treats
    /// the high partial product as the low one (and vice versa), so it does not compute the
    /// intended product; this reproduces it.
    pub fn fx_mul16(&mut self, a: i32, b: i16) -> i32 {
        let ub = b.wrapping_abs() as u16 as u32;
        let ua = a.wrapping_abs() as u32;
        let mut hi = (ua >> 16).wrapping_mul(ub);
        let mut lo = (ua & 0xffff).wrapping_mul(ub);
        hi = hi.wrapping_add(0x2000);
        if hi > 0x10000 {
            lo = lo.wrapping_add(1);
        }
        lo = lo.wrapping_add(hi >> 16);
        lo <<= 1;
        if hi & 0x8000 != 0 {
            lo |= 1;
        }
        lo <<= 1;
        if hi & 0x4000 != 0 {
            lo |= 1;
        }
        let r = lo as i32;
        if b < 0 {
            if a > 0 {
                return r.wrapping_neg();
            }
        } else if a < 0 {
            return r.wrapping_neg();
        }
        r
    }

    /// 0x100e2: sin/cos (single precision) of an angle in 1/1000 degree
    /// (float -> double, x pi / 180000, -> float).
    pub fn angle_to_sincos(&mut self, centideg: i32, sincos: &mut [f32; 2]) {
        let f = centideg as f32;
        let r = (f as f64 * SC_PI / SC_DIV) as f32;
        sincos[0] = fmath::sinf(r);
        sincos[1] = fmath::cosf(r);
    }

    /// 0x10180: sqrt(dx^2 + dy^2) in single precision, truncated.
    pub fn hypot_l(&mut self, dx: i32, dy: i32) -> i32 {
        let x = dx as f32;
        let y = dy as f32;
        let s = y * y + x * x;
        fmath::sqrtf(s) as i32
    }

    /// 0x13a28: a x b / c with 32-bit intermediate (`__mulsi3`, `__divmodsi4`).
    pub fn muldiv_l(&mut self, a: i32, b: i32, c: i32) -> i32 {
        divmodsi4(a.wrapping_mul(b), c)
    }

    /// 0x16130: a x b / c with a 64-bit intermediate, truncating. Overflow and c == 0 give -1.
    pub fn muldiv(&mut self, a: i32, b: i32, c: i32) -> i32 {
        div64_32(a as i64 * b as i64, c)
    }

    /// 0x164c6: direction of `v` in tenths of a degree from the ROM atan table 0x28DE2.
    pub fn vector_angle(&mut self, v: &[i32; 2]) -> i16 {
        let ax = v[0].wrapping_abs();
        let ay = v[1].wrapping_abs();
        let mut a: i16 = if ax > ay {
            atan_entry(divmodsi4(ay.wrapping_shl(7), ax))
        } else {
            900i16.wrapping_sub(atan_entry(divmodsi4(ax.wrapping_shl(7), ay)))
        };
        if (v[0] ^ v[1]) < 0 {
            a = a.wrapping_neg();
        }
        if v[0] < 0 {
            a = a.wrapping_add(0x708);
        }
        a
    }

    /// 0x165b0: integer square root, bit by bit, rounded.
    pub fn isqrt32(&mut self, x: u32) -> u32 {
        let mut x = x;
        let mut root: i32 = 0;
        if x == 0 {
            return 0;
        }
        let mut n: i32 = 16;
        while x < 0x4000_0000 {
            x <<= 2;
            n -= 1;
        }
        let mut rem: i32 = 0;
        let mut i: i32 = 0;
        while i < n {
            for _ in 0..2 {
                rem = rem.wrapping_shl(1);
                if (x as i32) < 0 {
                    rem = rem.wrapping_add(1);
                }
                x <<= 1;
            }
            root = root.wrapping_shl(1).wrapping_add(1);
            if root <= rem {
                rem = rem.wrapping_sub(root);
                root = root.wrapping_add(1);
            } else {
                root = root.wrapping_sub(1);
            }
            i += 1;
        }
        root >>= 1;
        if root <= rem {
            root = root.wrapping_add(1);
        }
        root as u32
    }

    /// 0x1bb22: fast approximation of sqrt(a^2 + b^2) for a, b >= 0. No callers in 2.30.
    pub fn hypot_approx(&mut self, a: i32, b: i32) -> i32 {
        let (hi, lo) = if a < b { (b, a) } else { (a, b) };
        if hi == 0 {
            return 0;
        }
        let t = divmodsi4(lo.wrapping_shl(8), hi);
        let p = t.wrapping_mul(365).wrapping_add(0x3b00).wrapping_mul(t);
        let q = ((p as u32 >> 16) as i16 as i32).wrapping_add(0x400);
        q.wrapping_mul(hi) >> 10
    }

    /// 0x1bba6: atan2(dy, dx) in tenths of a degree, -1800..1800, quadratic approximation.
    pub fn atan_tenths(&mut self, dy: i32, dx: i32) -> i16 {
        let mut x = dx;
        let mut y = dy;
        let mut flags = 0u8;
        if x < 0 {
            x = x.wrapping_neg();
            flags = 1;
        }
        if y < 0 {
            y = y.wrapping_neg();
            flags |= 2;
        }
        let (hi, lo) = if y > x {
            flags |= 4;
            (y, x)
        } else {
            (x, y)
        };
        if hi == 0 {
            return 0;
        }
        // ratio in 1/1024, rounded
        let t = divmodsi4((hi >> 1).wrapping_add(lo.wrapping_shl(10)), hi) as i16;
        let k = 0x9e64i32.wrapping_mul(t as i32) >> 10;
        let p = 0x26064i32.wrapping_sub(k);
        let r = p.wrapping_mul(t as i32).wrapping_add(0x20000);
        let mut a = ((r as u32 >> 16) as i16) >> 2;
        if flags & 4 != 0 {
            a = 900i16.wrapping_sub(a);
        }
        if flags & 1 != 0 {
            if flags & 2 != 0 {
                a = a.wrapping_sub(0x708);
            } else {
                a = 0x708i16.wrapping_sub(a);
            }
        } else if flags & 2 != 0 {
            a = a.wrapping_neg();
        }
        a
    }
}

/// Entry `i` of the ROM table atan(i/128) in 0.1 degree (129 entries).
/// TODO: an index outside 0..=128 (only for |v| >= 2^24, where `<< 7` overflows) reads past the
/// table in the original; it is clamped here.
fn atan_entry(i: i32) -> i16 {
    let i = i.clamp(0, 128) as usize;
    rom::be16(rom::ATAN_TABLE, i * 2) as i16
}
