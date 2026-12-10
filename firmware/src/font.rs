//! Built-in stroke font interpreter (subsys_E.c, notes/font.md).
//!
//! The engine lives at ROM 0xadae–0xc994. Glyph programs are in `rom::FONT` (ROM 0x26794..);
//! the RAM pointer tables 0xFFC278/0xFFC298/0xFFC2B8 hold ROM addresses and are kept here as
//! `[u32; 8]`. Interpreter stack slots hold byte offsets into `rom::FONT`.
//!
//! The byte-code helpers of the original take the current stack slot (er0) and the
//! interpreter's local context (er1, the locals of `font_interp`) by pointer. Since their stub
//! signatures take no arguments, that context lives in [`State::ctx`] / [`State::slot`], and
//! the operands that were passed in registers (opcode, arc start/span, the point produced by
//! `font_op_helper3`/`font_read_xy`) go through [`State::op`], [`State::arc_start`],
//! [`State::arc_span`] and [`State::pt`].
//!
//! Notes on the decompile: Ghidra inverts H8 `btst` tests; every bit test below follows the
//! disassembly.

use core::f64::consts::PI;

use crate::{fmath, rom, Cc100, Hal};

/// ROM address of a byte in `rom::FONT`, as a FONT offset.
const fn fo(addr: u32) -> usize {
    (addr - rom::FONT_ADDR) as usize
}

/// ROM 0x26794: code remap for mode bit 9 (codes < 0x0F).
const ROM_REMAP: u32 = 0x26794;
/// ROM metric tables (4 signed bytes per glyph).
const ROM_METRICS_A4: u32 = 0x267a4;
const ROM_METRICS_A8: u32 = 0x267a8;
const ROM_METRICS_BA8: u32 = 0x26ba8;
const ROM_METRICS_C58: u32 = 0x26c58;
const ROM_METRICS_DE0: u32 = 0x26de0;
/// ROM 0x28258: 16 special codes (u16) for `font_map_code`, 0x28278: their replacements.
const ROM_MAP_CODES: u32 = 0x28258;
const ROM_MAP_REPL: u32 = 0x28278;
/// ROM 0x2865B: (base, accent) composite pairs for codes < 0x20 in the c2b8 fonts.
const ROM_COMPOSITE: u32 = 0x2865b;
/// ROM 0x28699: 4-byte code expansions used by `font_map_code`.
const ROM_EXPAND: u32 = 0x28699;
/// ROM 0x28954: symbol table (8 group pointers).
const ROM_SYMBOLS: u32 = 0x28954;
/// Sub-glyph pointers for F5..F9 are at 0x285A0 + 4·opcode.
const ROM_SUBGLYPH_BASE: u32 = 0x285a0;
/// ROM 0x28B25/0x28B26: '0' / 'O' variants, selected by mode bits 7..5.
const ROM_ZERO_VARIANT: u32 = 0x28b25;
const ROM_O_VARIANT: u32 = 0x28b26;
/// ROM 0x28B2A: remap of 0xC0..0xD8 with mode bit 4.
const ROM_KANA_REMAP: u32 = 0x28b2a;
/// ROM 0x28B54: national variants of `#$@[\]^_{|}~`, 12 bytes per row.
const ROM_NATIONAL: u32 = 0x28b54;
/// ROM 0x28BCC: (base, accent) pairs for national variants below 0x0F.
const ROM_NAT_COMPOSITE: u32 = 0x28bcc;

/// RAM addresses of the glyph pointer tables (`.data`).
const TAB_C278: u32 = 0xffc278;
const TAB_C298: u32 = 0xffc298;
const TAB_C2B8: u32 = 0xffc2b8;

/// A byte of ROM font data. Reads past the end of `font.bin` return 0xFF (a record end), so a
/// scan for a terminator cannot run away; the firmware would read further ROM there.
fn rb(off: usize) -> u8 {
    rom::FONT.get(off).copied().unwrap_or(0xff)
}

fn rb_be16(off: usize) -> u16 {
    (rb(off) as u16) << 8 | rb(off + 1) as u16
}

fn rb_be32(off: usize) -> u32 {
    (rb_be16(off) as u32) << 16 | rb_be16(off + 2) as u32
}

/// 8 group pointers stored at ROM address `addr`.
fn rom_table(addr: u32) -> [u32; 8] {
    let mut t = [0u32; 8];
    for (i, v) in t.iter_mut().enumerate() {
        *v = rb_be32(fo(addr) + 4 * i);
    }
    t
}

/// 8 group pointers in the `.data` image at RAM address `addr`.
fn init_table(addr: u32) -> [u32; 8] {
    let mut t = [0u32; 8];
    for (i, v) in t.iter_mut().enumerate() {
        *v = rom::init_u32(addr + 4 * i as u32);
    }
    t
}

/// `__dtol`: truncation toward zero.
fn dtol(v: f64) -> i32 {
    v as i32
}

/// `font_unpack_xy` (0xc450): x = high nibble · 256, y = low nibble · 256.
fn font_unpack_xy(b: u8) -> (i16, i16) {
    ((((b & 0xf0) as i16) << 4), (((b & 0x0f) as i16) << 8))
}

/// Size/rotation parameter block (0xFFB20A..0xFFB219, working copy at 0xFFB21A..0xFFB229).
#[derive(Clone, Copy, Default)]
pub struct FontParams {
    /// +0 font id
    pub id: i16,
    /// +2 x unit (width/14, or width/8 for ids < 1000)
    pub sx: i32,
    /// +6 y unit (height/14)
    pub sy: i32,
    /// +10 slant (1/256)
    pub slant: i16,
    /// +12 rotation cosine (2.14)
    pub cos: i16,
    /// +14 rotation sine (2.14)
    pub sin: i16,
}

/// Locals of `font_interp` (er6-0x1a..), passed by pointer to the opcode helpers.
#[derive(Clone, Copy, Default)]
pub struct FontCtx {
    /// +0 current point x (1/256 cell)
    pub x: i16,
    /// +2 current point y
    pub y: i16,
    /// +4 minimum arc step
    pub step: i16,
    /// +6 radius; non-zero while an arc is in progress
    pub r: i16,
    /// +8 current angle (128 = full turn)
    pub a: i16,
    /// +10 final angle
    pub end: i16,
    /// +12 arc centre x
    pub cx: i16,
    /// +14 arc centre y
    pub cy: i16,
    /// +16 signed angle step
    pub da: i16,
    /// +18 step magnitude
    pub mag: i16,
}

/// RAM private to this subsystem (globals not in `Globals`).
pub struct State {
    /// 0xffb194 offset perpendicular to the advance (used by `font_setup_matrix`)
    pub char_offset: i32,
    /// 0xffb198 rotation cosine, 2.14
    pub rot_cos: i16,
    /// 0xffb19a rotation sine, 2.14
    pub rot_sin: i16,
    /// 0xffb19c default arc step
    pub arc_step: i16,
    /// 0xffb19e slant (1/256)
    pub slant: i16,
    /// 0xffb1a2 font mode word (`font_map_code`)
    pub mode: u16,
    /// 0xffb1a4 metrics of the current glyph (4 signed bytes widened)
    pub metrics: [i16; 4],
    /// 0xffb1ac metrics selector flag (`font_metrics_a`/`_b`)
    pub metrics_flag: i16,
    /// 0xffb1ae character origin x (cur_x at `font_begin`)
    pub org_x: i32,
    /// 0xffb1b2 character origin y
    pub org_y: i32,
    /// 0xffb1b6 advance vector x (`font_setup_matrix`)
    pub adv_x: i32,
    /// 0xffb1ba advance vector y
    pub adv_y: i32,
    /// 0xffb1be pen flag: 0 = next point is a move, 0xffff = draw
    pub pen: i16,
    /// 0xffb1c0 glyph origin subtracted from every point (0 or 0x400)
    pub glyph_org: i16,
    /// 0xffb1c2 base x of the glyph being interpreted
    pub base_x: i32,
    /// 0xffb1c6 base y
    pub base_y: i32,
    /// 0xffb1ca cleared by `font_begin`
    pub w1ca: i16,
    /// 0xffb1cc cleared by `font_begin`, accumulates metric widths (c2b8 fonts)
    pub w1cc: i16,
    /// 0xffb1ce current minimum arc step
    pub step: i16,
    /// 0xffb1d0 arc step for codes other than '0'
    pub step_default: i16,
    /// 0xffb1d2 OR-ed into every character code (never set in 2.30)
    pub code_or: i16,
    /// 0xffb1d4 call stack depth
    pub sp: i16,
    /// 0xffb1d6 call stack (FONT offsets), 5 slots up to 0xffb1ea
    pub stack: [usize; 5],
    /// 0xffb1ea glyph x → plot y
    pub m_xy: f64,
    /// 0xffb1f2 glyph x → plot x
    pub m_xx: f64,
    /// 0xffb1fa glyph y → plot y
    pub m_yy: f64,
    /// 0xffb202 glyph y → plot x
    pub m_yx: f64,
    /// 0xffb20a parameters set by `font_begin`
    pub base: FontParams,
    /// 0xffb21a working parameters (scaled by EF, restored by FF)
    pub cur: FontParams,
    /// 0xffc278 glyph table, font id ≥ 1000 (ROM addresses, from `.data`)
    pub tab_c278: [u32; 8],
    /// 0xffc298 glyph table, font id 1120
    pub tab_c298: [u32; 8],
    /// 0xffc2b8 glyph table, font id < 1000
    pub tab_c2b8: [u32; 8],
    /// `font_interp` locals (stack frame, not RAM globals)
    pub ctx: FontCtx,
    /// `font_interp` local: index of the current stack slot (plStack_26)
    pub slot: i16,
    /// register operand: the opcode byte (r1l) for `font_op_arc`
    pub op: u8,
    /// register operands of `font_arc_step`: start angle (r0) and span byte (e0)
    pub arc_start: i16,
    pub arc_span: i16,
    /// out-parameter of `font_read_xy` / `font_op_helper3`
    pub pt: (i16, i16),
}

impl Default for State {
    fn default() -> Self {
        State {
            char_offset: 0,
            rot_cos: 0,
            rot_sin: 0,
            arc_step: 0,
            slant: 0,
            mode: 0,
            metrics: [0; 4],
            metrics_flag: 0,
            org_x: 0,
            org_y: 0,
            adv_x: 0,
            adv_y: 0,
            pen: 0,
            glyph_org: 0,
            base_x: 0,
            base_y: 0,
            w1ca: 0,
            w1cc: 0,
            step: 0,
            step_default: 0,
            code_or: 0,
            sp: 0,
            stack: [0; 5],
            m_xy: 0.0,
            m_xx: 0.0,
            m_yy: 0.0,
            m_yx: 0.0,
            base: FontParams::default(),
            cur: FontParams::default(),
            tab_c278: init_table(TAB_C278),
            tab_c298: init_table(TAB_C298),
            tab_c2b8: init_table(TAB_C2B8),
            ctx: FontCtx::default(),
            slot: 0,
            op: 0,
            arc_start: 0,
            arc_span: 0,
            pt: (0, 0),
        }
    }
}

impl<H: Hal> Cc100<H> {
    /// 0x0adae
    pub fn font_defaults(&mut self) {
        self.g.font_width = 600;
        self.g.font_height = 600;
        self.g.font_line_pitch = 900;
        self.g.font_char_pitch = 600;
        self.font.char_offset = 0;
        self.font.rot_cos = 0x4000;
        self.font.rot_sin = 0;
        self.font.arc_step = 8;
        self.font.slant = 0;
        self.font_select(0);
    }

    /// 0x0ae22: the argument is ignored; 2.30 always selects font 1020.
    pub fn font_select(&mut self, _id: i16) -> i16 {
        self.g.font_id = 0x3fc;
        0x3fc
    }

    /// 0x0ae44
    pub fn font_draw_char(&mut self, c: u8) {
        self.font_glyph(c);
    }

    /// 0x0ae5c: draw a NUL-terminated string from the current point, advancing along y.
    pub fn font_draw_string(&mut self, s: &[u8]) {
        let x = self.g.cur_x;
        let mut y = self.g.cur_y;
        self.font_setup_matrix();
        for &c in s {
            if c == 0 {
                break;
            }
            self.font_draw_char(c);
            y = y.wrapping_add(self.g.font_char_pitch);
            self.plot_solid(x, y, 0);
        }
    }

    /// 0x0aed6
    pub fn font_print(&mut self, s: &[u8]) {
        self.font_draw_string(s);
    }

    /// 0x0aef2: glyph-to-plot matrix from the working scale, rotation and slant.
    pub fn font_scale_point(&mut self) {
        let p = self.font.cur;
        let sin = p.sin as f64;
        let cos = p.cos as f64;
        let slant = p.slant as f64;
        let sx = p.sx as f64;
        let sy = p.sy as f64;
        self.font.m_xx = sin * sx / 16384.0 / 256.0;
        self.font.m_xy = cos * sx / 16384.0 / 256.0;
        self.font.m_yx = (sin * slant / 256.0 - cos) / 16384.0 * sy / 256.0;
        self.font.m_yy = (cos * slant / 256.0 + sin) / 16384.0 * sy / 256.0;
    }

    /// 0x0b14a
    pub fn font_begin(&mut self) -> i16 {
        self.font.org_x = self.g.cur_x;
        self.font.org_y = self.g.cur_y;
        self.font.base.id = self.g.font_id;
        self.font.base.cos = self.font.rot_cos;
        self.font.base.sin = self.font.rot_sin;
        self.font.base.sx = if self.font.base.id < 1000 {
            self.g.font_width / 8
        } else {
            self.g.font_width / 14
        };
        self.font.base.sy = self.g.font_height / 14;
        self.font.base.slant = self.font.slant;
        self.font.w1ca = 0;
        self.font.w1cc = 0;
        0
    }

    /// 0x0b212
    pub fn font_setup_matrix(&mut self) {
        self.font_begin();
        let sin = self.font.rot_sin as f64;
        let cos = self.font.rot_cos as i32;
        let pitch = self.g.font_char_pitch;
        let off = self.font.char_offset;
        let t = sin * pitch as f64;
        let u = off.wrapping_mul(cos) as f64;
        self.font.adv_x = dtol((t - u) / 16384.0);
        let t = sin * off as f64;
        let u = pitch.wrapping_mul(cos) as f64;
        self.font.adv_y = dtol((t + u) / 16384.0);
    }

    /// 0x0b352: draw one character at the current point.
    pub fn font_glyph(&mut self, c: u8) {
        self.font_begin();
        if self.font.base.id == 0x460 {
            self.font.step = 1;
            self.font.step_default = 1;
        } else {
            self.font.step = self.font.arc_step;
            self.font.step_default = self.font.arc_step;
        }
        let c = c | self.font.code_or as u8;
        // Codes 0x00..0x0F and 0x80..0x8F are not drawn at all.
        if ((c as i8 as i16) & 0x7f) < 0x10 {
            return;
        }
        self.font.cur = self.font.base;
        self.font_scale_point();
        let mut m = [0i16; 4];
        let ret = self.font_metrics(((self.font.base.id as u16 as u32) << 16) | c as u32, &mut m);
        self.font.metrics = m;
        let code = ret as u16; // low word
        let hi = (ret >> 16) as u16;
        let mut local = code;
        self.font.sp = 0;
        let mode = self.font.mode;

        if mode & 0x8000 == 0 {
            // id < 1000: c2b8 fonts and the ROM symbol table
            if mode & 0x2000 == 0 {
                self.font.step = 8;
                self.font.step_default = 8;
            }
            if mode & 0x4000 != 0 {
                let d = self.font.metrics[2]
                    .wrapping_sub(self.font.metrics[0])
                    .wrapping_add(-8);
                self.font.w1cc = self.font.w1cc.wrapping_add(d);
            }
            self.font.pen = 0;
            self.font.glyph_org = 0;
            if mode & 0xf00 == 0x200 && (code as u8) > 0xe0 {
                return;
            }
            if mode & 0x100 != 0 {
                if mode & 0x200 != 0 {
                    if code & 0x200 == 0 {
                        let p = self.font_find_glyph2(code);
                        self.font_push(p);
                    }
                    let p = self.font_find_glyph2(hi);
                    self.font_interp(p);
                    return;
                }
                if code < 0xf {
                    local = rb(fo(ROM_REMAP) + code as usize) as u16;
                    if local >= 10 {
                        self.font_step(local as i16);
                        self.font_run_glyph(local as i16);
                        return;
                    }
                } else {
                    local = code.wrapping_sub(0xe);
                }
                let p = self.font_lookup(local, &rom_table(ROM_SYMBOLS));
                self.font_interp(p);
                return;
            }
            if code < 0x20 {
                let p = fo(ROM_COMPOSITE) + 2 * code as usize;
                let v = rb(p) as u16;
                local = v;
                if v == 8 {
                    // backspace composite: overstrike on the previous character
                    self.font.org_x = self.font.org_x.wrapping_sub(self.font.adv_x);
                    self.font.org_y = self.font.org_y.wrapping_sub(self.font.adv_y);
                    local = rb(p + 1) as u16;
                } else {
                    let g = self.font_find_glyph(rb(p + 1) as u16);
                    self.font_push(g);
                    self.font_run_glyph(local as i16);
                    return;
                }
            } else if code & 0x300 != 0 {
                local = (code & 0xff) + 0x3b;
                let p = self.font_lookup(local, &rom_table(ROM_SYMBOLS));
                self.font_interp(p);
                return;
            }
            self.font_step(local as i16);
            self.font_run_glyph(local as i16);
            return;
        }

        // id >= 1000 (default font 1020): c278 / c298
        if code < 0x20 {
            // marks centred on the current point: pen down, origin (0x400, 0x400)
            self.font.pen = -1;
            self.font.glyph_org = 0x400;
        } else {
            self.font.pen = 0;
            self.font.glyph_org = 0;
        }
        if code as u8 & 0x80 == 0 {
            self.font_step(code as i16);
            let k = (((mode as i16) >> 5) & 7) as usize;
            if code == 0x30 {
                local = rb(fo(ROM_ZERO_VARIANT) + 2 * k) as u16;
            } else if code == 0x4f {
                local = rb(fo(ROM_O_VARIANT) + 2 * k) as u16;
            } else {
                for i in 0..12usize {
                    if code == rb(fo(ROM_NATIONAL) + i) as u16 {
                        local = rb(fo(ROM_NATIONAL) + (mode as usize & 0xf) * 12 + i) as u16;
                        if local < 0xf {
                            let a = rb(fo(ROM_NAT_COMPOSITE) + 2 * local as usize + 1) as u16;
                            let g = self.font_find_glyph(a);
                            self.font_push(g);
                            local = rb(fo(ROM_NAT_COMPOSITE) + 2 * local as usize) as u16;
                        }
                        break;
                    }
                }
            }
        } else if code < 0xe0 {
            if mode & 0x10 != 0 {
                if code < 0xc0 {
                    local = 0x20;
                } else if code > 0xd8 {
                    return;
                } else {
                    local = rb(fo(ROM_KANA_REMAP) + code as usize) as u16;
                }
            }
        } else if code < 0xf9 {
            // italic Greek lowercase: extra slant of 0x2b/256
            self.font.cur.slant = self.font.cur.slant.wrapping_add(0x2b);
            self.font_scale_point();
        }
        self.font_run_glyph(local as i16);
    }

    /// `stack[sp++] = p` (inline in `font_glyph`).
    fn font_push(&mut self, p: usize) {
        let i = self.font.sp as usize;
        self.font.sp = self.font.sp.wrapping_add(1);
        self.font.stack[i] = p;
    }

    /// 0x0b7ec
    fn font_find_glyph(&mut self, code: u16) -> usize {
        let t = if self.font.mode & 0x8000 != 0 {
            if self.font.base.id == 0x460 {
                self.font.tab_c298
            } else {
                self.font.tab_c278
            }
        } else {
            self.font.tab_c2b8
        };
        self.font_lookup(code, &t)
    }

    /// 0x0b84a: code bit 8 selects the ROM symbol table (low byte), else table c2b8.
    fn font_find_glyph2(&mut self, code: u16) -> usize {
        if code & 0x100 != 0 {
            self.font_lookup(code & 0xff, &rom_table(ROM_SYMBOLS))
        } else {
            let t = self.font.tab_c2b8;
            self.font_lookup(code, &t)
        }
    }

    /// 0x0b890: group = code bits 7..5, then skip `code & 31` 0xFF-terminated records.
    fn font_lookup(&self, code: u16, table: &[u32; 8]) -> usize {
        let mut p = table[((code >> 5) & 7) as usize].wrapping_sub(rom::FONT_ADDR) as usize;
        let mut n = code & 0x1f;
        while n != 0 {
            loop {
                let b = rb(p);
                p += 1;
                if b == 0xff {
                    break;
                }
            }
            n -= 1;
        }
        p
    }

    /// 0x0b904: arc step; halved (at least 1) for '0'.
    pub fn font_step(&mut self, op: i16) -> i16 {
        if op == 0x30 {
            let mut v = self.font.step / 2;
            if v == 0 {
                v = 1;
            }
            self.font.step = v;
            v
        } else {
            self.font.step = self.font.step_default;
            self.font.step
        }
    }

    /// 0x0b950
    pub fn font_run_glyph(&mut self, code: i16) {
        let p = self.font_find_glyph(code as u16);
        self.font_interp(p);
    }

    /// 0x0b96a: run a glyph program (offset into `rom::FONT`).
    pub fn font_interp(&mut self, prog: usize) {
        self.font.slot = self.font.sp;
        self.font.stack[self.font.slot as usize] = prog;
        self.font.ctx = FontCtx {
            step: self.font.step,
            ..FontCtx::default()
        };
        self.font.base_x = self.font.org_x;
        self.font.base_y = self.font.org_y;
        while self.font.sp >= 0 {
            if self.font.ctx.r != 0 {
                self.font_continue();
                continue;
            }
            let mut more = true;
            while more {
                let s = self.font.slot as usize;
                let op = rb(self.font.stack[s]);
                self.font.stack[s] += 1;
                self.font.op = op;
                match op {
                    0xee => {
                        self.font_op_draw_next();
                    }
                    0xef => self.font_op_ef(),
                    0xf0..=0xf4 => {
                        self.font_op_arc();
                        more = false;
                    }
                    0xf5..=0xf9 => {
                        self.font.slot += 1;
                        let mut v = 0i32;
                        self.font_op_call(&mut v, op as i16);
                        self.font.stack[self.font.slot as usize] = v as usize;
                    }
                    0xfa => {
                        self.font_op_fa();
                        more = false;
                    }
                    0xfb => {
                        self.font_op_fb();
                        more = false;
                    }
                    0xfc => {
                        self.font_op_fc();
                        more = false;
                    }
                    0xfd => {
                        self.font_op_fd();
                        more = false;
                    }
                    0xfe => {
                        self.font_op_move_next();
                    }
                    0xff => {
                        self.font.slot -= 1;
                        more = self.font_op_return() != 0;
                    }
                    _ => {
                        let (x, y) = font_unpack_xy(op);
                        self.font.ctx.x = x;
                        self.font.ctx.y = y;
                        self.font_draw_to();
                        more = false;
                    }
                }
            }
        }
    }

    /// 0x0bb5a: EE, the next point draws.
    pub fn font_op_draw_next(&mut self) -> i16 {
        self.font.pen = -1;
        -1
    }

    /// 0x0bb70: EF g, continue with glyph g at 5/8 × 19/32 scale (restored by the next FF).
    pub fn font_op_ef(&mut self) {
        let g = self.font_read_byte();
        let p = self.font_find_glyph(g as u16);
        self.font.stack[self.font.slot as usize] = p;
        self.font.cur.sx = self.font.cur.sx.wrapping_mul(5) / 8;
        self.font.cur.sy = self.font.cur.sy.wrapping_mul(0x13) / 0x20;
        self.font_scale_point();
    }

    /// 0x0bbe2: F0..F4 c v, arc of radius ((op & 7) + 1) cells around `unpack(c)`.
    pub fn font_op_arc(&mut self) {
        self.font.ctx.r = (((self.font.op & 7) + 1) as i16) << 8;
        self.font_read_xy();
        self.font.ctx.cx = self.font.pt.0;
        self.font.ctx.cy = self.font.pt.1;
        let v = self.font_read_byte() as i16;
        self.font.arc_start = (v / 2) & 0x70;
        self.font.arc_span = v << 3;
        self.font_arc_step();
    }

    /// 0x0bc76: F5..F9, call sub-glyph `*(0x285a0 + 4·n)`. `sp` receives the new slot's
    /// program as a FONT offset.
    pub fn font_op_call(&mut self, sp: &mut i32, n: i16) {
        self.font.sp = self.font.sp.wrapping_add(1);
        let addr = rb_be32(fo(ROM_SUBGLYPH_BASE) + 4 * (n as u16 as usize));
        *sp = addr.wrapping_sub(rom::FONT_ADDR) as i32;
    }

    /// 0x0bcae: FA p (relative point), FA FA p n (fine point), FA EF ... (fine arc).
    pub fn font_op_fa(&mut self) {
        let n = rb(self.font.stack[self.font.slot as usize]);
        if n == 0xfa {
            self.font_op_helper1();
        } else if n == 0xef {
            self.font_op_helper2();
        } else {
            self.font_read_xy();
            let (dx, dy) = self.font.pt;
            self.font.ctx.x = self.font.ctx.x.wrapping_add((dx << 4) >> 4);
            self.font.ctx.y = self.font.ctx.y.wrapping_add((dy << 4) >> 4);
            self.font_draw_to();
        }
    }

    /// 0x0bd38: FB v, arc continuing from the current point.
    pub fn font_op_fb(&mut self) {
        let v = self.font_read_byte() as i16;
        let r = ((v & 0xc0) + 0x40) << 2;
        self.font.ctx.r = r;
        let q = (v & 0x30) << 1;
        let span = v << 4;
        let rs = if q & 0x40 == 0 { -r } else { r };
        if q & 0x20 != 0 {
            self.font.ctx.cx = self.font.ctx.x;
            self.font.ctx.cy = self.font.ctx.y.wrapping_add(rs);
        } else {
            self.font.ctx.cx = self.font.ctx.x.wrapping_add(rs);
            self.font.ctx.cy = self.font.ctx.y;
        }
        self.font.arc_start = q;
        self.font.arc_span = span;
        self.font_arc_step();
    }

    /// 0x0bdf0: FC c v s, centre `unpack(c)`, radius (v >> 5) + 1.
    pub fn font_op_fc(&mut self) {
        self.font_read_xy();
        self.font.ctx.cx = self.font.pt.0;
        self.font.ctx.cy = self.font.pt.1;
        let v = self.font_read_byte() as i16;
        self.font.ctx.r = ((v & 0xe0) + 0x20) * 8;
        let s = self.font_read_byte() as i16;
        self.font.arc_start = (v & 0x1f) << 2;
        self.font.arc_span = s;
        self.font_arc_step();
    }

    /// 0x0be78: FD b1 b2 b3 b4, signed 6-bit centre, 5-bit radius, 7-bit start, 8-bit span.
    pub fn font_op_fd(&mut self) {
        let b1 = self.font_read_byte();
        self.font.ctx.cx = ((b1 & 0xfc) as i8 as i16) << 6;
        let b2 = self.font_read_byte();
        self.font.ctx.cy = ((((b1 & 3) << 6) | ((b2 >> 2) & 0x3c)) as i8 as i16) << 6;
        let b3 = self.font_read_byte();
        self.font.ctx.r = ((((b2 & 0xf) as i16) << 8) | (b3 & 0x80) as i16) << 1;
        let b4 = self.font_read_byte();
        self.font.arc_start = b3 as i16;
        self.font.arc_span = b4 as i16;
        self.font_arc_step();
    }

    /// 0x0bf5a: FE, the next point is a move.
    pub fn font_op_move_next(&mut self) -> i16 {
        self.font.pen = 0;
        0
    }

    /// 0x0bf6e: FF, pop the call stack. Returns 0 at the end of the glyph.
    pub fn font_op_return(&mut self) -> i16 {
        self.font.sp = self.font.sp.wrapping_sub(1);
        if self.font.sp < 0 {
            return 0;
        }
        // *slot = stack[sp]: the slot already is stack[sp]
        self.font.cur.sx = self.font.base.sx;
        self.font.cur.sy = self.font.base.sy;
        self.font_scale_point();
        if self.font.mode & 0x8000 == 0 {
            self.font.pen = 0;
        }
        1
    }

    /// 0x0bfe8: FA FA p n, fine point.
    pub fn font_op_helper1(&mut self) {
        self.font_op_helper3();
        self.font.ctx.x = self.font.pt.0;
        self.font.ctx.y = self.font.pt.1;
        self.font_draw_to();
    }

    /// 0x0c014: FA EF p n v w s, fine centre, free radius.
    pub fn font_op_helper2(&mut self) {
        self.font_op_helper3();
        self.font.ctx.cx = self.font.pt.0;
        self.font.ctx.cy = self.font.pt.1;
        let v = self.font_read_byte() as i16;
        let w = self.font_read_byte() as i16;
        self.font.ctx.r = ((v & 0xe0) << 3) | w;
        let s = self.font_read_byte() as i16;
        self.font.arc_start = (v & 0x1f) << 2;
        self.font.arc_span = s;
        self.font_arc_step();
    }

    /// 0x0c0a8: skip the marker byte, read a point byte and a fraction byte into `pt`.
    pub fn font_op_helper3(&mut self) {
        let s = self.font.slot as usize;
        self.font.stack[s] += 1;
        let b = self.font_read_byte();
        let (mut x, mut y) = font_unpack_xy(b);
        let n = rb(self.font.stack[s]);
        let mut m: i16 = 0x100;
        let mut k = (n >> 6) as i8;
        loop {
            k -= 1;
            if k < 0 {
                break;
            }
            m >>= 1;
        }
        let n = self.font_read_byte();
        x = x.wrapping_add((((n >> 2) >> 1) & 7) as i16 * m);
        y = y.wrapping_add((n & 7) as i16 * m);
        self.font.pt = (x, y);
    }

    /// 0x0c160: start an arc at `arc_start` with span byte `arc_span`, plot its first point.
    pub fn font_arc_step(&mut self) {
        let c = &mut self.font.ctx;
        c.a = self.font.arc_start & 0x7f;
        let sy = (self.font.cur.sy as i64).abs();
        // TODO: a zero radius would divide by zero on the H8 (result undefined); no glyph in
        // the 2.30 ROM has one.
        let q = 0x6400i16.checked_div(c.r).unwrap_or(0) as i64;
        let mut mag: i16 = 0x10;
        if q < sy {
            mag = 8;
            if q * 3 < sy {
                mag = 1;
            }
        }
        if c.step > mag {
            mag = c.step;
        }
        c.mag = mag;
        let mut span = self.font.arc_span as u8 as i8 as i16;
        if span == 0 {
            span = -128; // a full turn
        }
        if span < 0 {
            mag = -mag;
        }
        c.da = mag;
        c.end = c.a.wrapping_add(span);
        self.font_arc();
    }

    /// 0x0c24c: one chord of the arc in progress.
    pub fn font_continue(&mut self) {
        let c = &mut self.font.ctx;
        c.a = c.a.wrapping_add(c.da) & c.mag.wrapping_neg();
        let d = c.a.wrapping_sub(c.end);
        if d == 0 || (d ^ c.da) >= 0 {
            c.a = c.end;
            self.font_arc();
            self.font.ctx.r = 0;
        } else {
            self.font_arc();
        }
    }

    /// 0x0c2b0: plot the arc point at angle `a` (128 = full turn).
    pub fn font_arc(&mut self) {
        let c = self.font.ctx;
        let t = c.a as f64 / 32.0 * PI / 2.0;
        let r = c.r as f64;
        self.font.ctx.x = dtol(c.cx as f64 + r * fmath::cos(t)) as i16;
        self.font.ctx.y = dtol(c.cy as f64 + r * fmath::sin(t)) as i16;
        self.font_draw_to();
    }

    /// 0x0c412: read a point byte and unpack it into `pt`.
    pub fn font_read_xy(&mut self) {
        let b = self.font_read_byte();
        self.font.pt = font_unpack_xy(b);
    }

    /// 0x0c494: next byte of the current program.
    fn font_read_byte(&mut self) -> u8 {
        let s = self.font.slot as usize;
        let b = rb(self.font.stack[s]);
        self.font.stack[s] += 1;
        b
    }

    /// 0x0c4d8: map the context point through the matrix and plot it with the pen flag.
    fn font_draw_to(&mut self) {
        let f = &self.font;
        let dx = f.ctx.x.wrapping_sub(f.glyph_org) as f64;
        let dy = f.ctx.y.wrapping_sub(f.glyph_org) as f64;
        let x = dtol(f.m_xx * dx + f.m_yx * dy);
        let y = dtol(f.m_xy * dx + f.m_yy * dy);
        let (bx, by, pen) = (f.base_x, f.base_y, f.pen);
        self.plot_solid(x.wrapping_add(bx), y.wrapping_add(by), pen);
        self.font.pen = -1;
    }

    /// 0x0c5fc: `code` = font id << 16 | character. Sets the mode word 0xFFB1A2 and returns
    /// the (possibly expanded) glyph code.
    pub fn font_map_code(&mut self, code: u32) -> u32 {
        let u = code as u16;
        let mut id = (code >> 16) as i16;
        let mut ret = u as u32;
        let mut mode: u16;
        if id >= 1000 {
            id -= 1000;
            mode = ((((id / 10) << 4) & 0xf0) | ((id % 10) & 0xf)) as u16 | 0x8000;
        } else {
            if id == 0x65 {
                id = 0;
            } else if id == 0x63 {
                id = 0x3d;
            }
            mode = match (id / 10) % 3 {
                1 => 0x6000,
                2 => 0x2000,
                v => v as u16,
            };
            let mut b = ((id / 0x1e) as u16)
                .wrapping_mul(10)
                .wrapping_add((id % 10) as u16);
            if b == 7 {
                b = 0x300;
                let mut p =
                    fo(ROM_EXPAND).wrapping_add(((u as u8 as u16).wrapping_sub(0x20) as usize) * 4);
                for _ in 0..4 {
                    ret = ret << 8 | rb(p) as u32;
                    p = p.wrapping_add(1);
                }
            } else if b == 8 {
                b = if u < 0x60 { 0x200 } else { 0x1200 };
                ret |= 0x80;
            } else {
                if (b as i16) > 8 {
                    b = b.wrapping_sub(2);
                }
                if b == 5 && ((0x41..0x52).contains(&u) || (0x61..=0x7a).contains(&u)) {
                    ret = (u - 0x41) as u32;
                    if (ret as i32) >= 0x11 {
                        ret -= 0xf;
                    }
                    mode = 0x100;
                } else {
                    for i in 0..0x10usize {
                        if u == rb_be16(fo(ROM_MAP_CODES) + 2 * i) {
                            let k = if u == 0x26 && mode & 0x2000 != 0 {
                                0x13
                            } else {
                                b &= 0xff;
                                b
                            };
                            ret = rb_be16(fo(ROM_MAP_REPL) + k as usize * 32 + i * 2) as i16 as i32
                                as u32;
                            if ret & 0xff00 == 0x100 {
                                b = 0x300;
                                let mut p = (fo(ROM_EXPAND) as i64
                                    + ((ret & 0xff) as i64 - 0x20) * 4)
                                    as usize;
                                for _ in 0..4 {
                                    ret = ret << 8 | rb(p) as u32;
                                    p = p.wrapping_add(1);
                                }
                            } else if ret & 0xff00 == 0x200 {
                                ret |= 0x300;
                            }
                            break;
                        }
                    }
                }
            }
            mode |= b;
        }
        self.font.mode = mode;
        ret
    }

    /// 0x0c93a
    #[allow(dead_code)]
    fn font_metrics_a(&mut self, c: u8, out: &mut [i16; 4]) {
        self.font.metrics_flag = 1;
        let id = self.g.font_id as u16 as u32;
        self.font_metrics(id << 16 | c as u32, out);
    }

    /// 0x0c968
    #[allow(dead_code)]
    fn font_metrics_b(&mut self, c: u8, out: &mut [i16; 4]) {
        self.font.metrics_flag = 0;
        let id = self.g.font_id as u16 as u32;
        self.font_metrics(id << 16 | c as u32, out);
    }

    /// 0x0c994: map the code and fetch its 4 signed metric bytes.
    fn font_metrics(&mut self, code: u32, out: &mut [i16; 4]) -> u32 {
        let ret = self.font_map_code(code & 0xffff_00ff);
        let mode = self.font.mode;
        let lo = ret as u16;
        let lob = ret as u8;
        let mut tbl = fo(ROM_METRICS_A4);
        if mode & 0x8000 == 0 {
            tbl = fo(ROM_METRICS_A8);
            let m = mode & 0xf00;
            let skip = (m == 0x100 && lob < 0x10)
                || (m == 0x200 && lob >= 0xe0)
                || (mode & 0x100 == 0 && lo < 0x20 && rb(fo(ROM_COMPOSITE) + 2 * lo as usize) == 8);
            if !skip {
                if self.font.metrics_flag & 1 == 0 && mode & 0x4000 == 0 {
                    tbl = fo(ROM_METRICS_A4);
                } else {
                    let idx: i16;
                    if mode & 0x300 == 0x300 {
                        let hi = (ret >> 16) as u16;
                        if hi & 0x100 != 0 {
                            idx = (hi & 0xff) as i16 - 0x1d;
                            tbl = fo(ROM_METRICS_C58);
                        } else {
                            idx = hi as i16;
                        }
                    } else {
                        if mode & 0x300 == 0x100 {
                            tbl = fo(ROM_METRICS_BA8);
                        }
                        if lo & 0x300 != 0 {
                            idx = (lo & 0xff) as i16;
                            tbl = fo(ROM_METRICS_DE0);
                        } else {
                            idx = lo as i16;
                        }
                    }
                    tbl = (tbl as i64 + idx as i64 * 4) as usize;
                }
            }
        }
        for (i, o) in out.iter_mut().enumerate() {
            *o = rb(tbl.wrapping_add(i)) as i8 as i16;
        }
        ret
    }
}
