/*
 * Built-in stroke font interpreter (subsys_E.c, notes/font.md).
 *
 * The engine lives at ROM 0xadae-0xc994. Glyph programs are in rom_font (ROM 0x26794..);
 * the RAM pointer tables 0xFFC278/0xFFC298/0xFFC2B8 hold ROM addresses and are kept here as
 * uint32_t[8]. Interpreter stack slots hold byte offsets into rom_font.
 *
 * The byte-code helpers of the original take the current stack slot (er0) and the
 * interpreter's local context (er1, the locals of font_interp) by pointer. Since their stub
 * signatures take no arguments, that context lives in font.ctx / font.slot, and the operands
 * that were passed in registers (opcode, arc start/span, the point produced by
 * font_op_helper3/font_read_xy) go through font.op, font.arc_start, font.arc_span and font.pt.
 *
 * Notes on the decompile: Ghidra inverts H8 btst tests; every bit test below follows the
 * disassembly.
 */
#include <math.h>
#include <string.h>

#include "cc100.h"

#define PI	3.14159265358979323846

/* ROM 0x26794: code remap for mode bit 9 (codes < 0x0F). */
#define ROM_REMAP		0x26794UL
/* ROM metric tables (4 signed bytes per glyph). */
#define ROM_METRICS_A4		0x267a4UL
#define ROM_METRICS_A8		0x267a8UL
#define ROM_METRICS_BA8		0x26ba8UL
#define ROM_METRICS_C58		0x26c58UL
#define ROM_METRICS_DE0		0x26de0UL
/* ROM 0x28258: 16 special codes (u16) for font_map_code, 0x28278: their replacements. */
#define ROM_MAP_CODES		0x28258UL
#define ROM_MAP_REPL		0x28278UL
/* ROM 0x2865B: (base, accent) composite pairs for codes < 0x20 in the c2b8 fonts. */
#define ROM_COMPOSITE		0x2865bUL
/* ROM 0x28699: 4-byte code expansions used by font_map_code. */
#define ROM_EXPAND		0x28699UL
/* ROM 0x28954: symbol table (8 group pointers). */
#define ROM_SYMBOLS		0x28954UL
/* Sub-glyph pointers for F5..F9 are at 0x285A0 + 4*opcode. */
#define ROM_SUBGLYPH_BASE	0x285a0UL
/* ROM 0x28B25/0x28B26: '0' / 'O' variants, selected by mode bits 7..5. */
#define ROM_ZERO_VARIANT	0x28b25UL
#define ROM_O_VARIANT		0x28b26UL
/* ROM 0x28B2A: remap of 0xC0..0xD8 with mode bit 4. */
#define ROM_KANA_REMAP		0x28b2aUL
/* ROM 0x28B54: national variants of #$@[\]^_{|}~, 12 bytes per row. */
#define ROM_NATIONAL		0x28b54UL
/* ROM 0x28BCC: (base, accent) pairs for national variants below 0x0F. */
#define ROM_NAT_COMPOSITE	0x28bccUL

/* RAM addresses of the glyph pointer tables (.data). */
#define TAB_C278	0xffc278UL
#define TAB_C298	0xffc298UL
#define TAB_C2B8	0xffc2b8UL

struct font_state font;

static void font_push(uint32_t p);
static uint32_t font_find_glyph(uint16_t code);
static uint32_t font_find_glyph2(uint16_t code);
static uint32_t font_lookup(uint16_t code, const uint32_t *table);
static uint8_t font_read_byte(void);
static void font_draw_to(void);
static uint32_t font_metrics(uint32_t code, int16_t *out);

/* ROM address of a byte in rom_font, as a FONT offset. */
static uint32_t
fo(uint32_t addr)
{
	return addr - FONT_ADDR;
}

/*
 * A byte of ROM font data. Reads past the end of font.bin return 0xFF (a record end), so a
 * scan for a terminator cannot run away; the firmware would read further ROM there.
 */
static uint8_t
rb(uint32_t off)
{
	if (off < ROM_LEN(font))
		return rom_font[off];
	return 0xff;
}

static uint16_t
rb_be16(uint32_t off)
{
	return (uint16_t)((uint16_t)rb(off) << 8 | rb(off + 1));
}

static uint32_t
rb_be32(uint32_t off)
{
	return (uint32_t)rb_be16(off) << 16 | rb_be16(off + 2);
}

/* 8 group pointers stored at ROM address addr. */
static void
rom_table(uint32_t addr, uint32_t *t)
{
	uint16_t i;

	for (i = 0; i < 8; i++)
		t[i] = rb_be32(fo(addr) + 4 * (uint32_t)i);
}

/* 8 group pointers in the .data image at RAM address addr. */
static void
init_table(uint32_t addr, uint32_t *t)
{
	uint16_t i;

	for (i = 0; i < 8; i++)
		t[i] = init_u32(addr + 4 * (uint32_t)i);
}

/* __dtol: truncation toward zero. */
static int32_t
dtol(double v)
{
	return (int32_t)v;
}

/* font_unpack_xy (0xc450): x = high nibble * 256, y = low nibble * 256. */
static void
font_unpack_xy(uint8_t b, int16_t *x, int16_t *y)
{
	*x = (int16_t)((int16_t)(b & 0xf0) << 4);
	*y = (int16_t)((int16_t)(b & 0x0f) << 8);
}

void
font_state_default(void)
{
	memset(&font, 0, sizeof font);
	init_table(TAB_C278, font.tab_c278);
	init_table(TAB_C298, font.tab_c298);
	init_table(TAB_C2B8, font.tab_c2b8);
}

/* 0x0adae */
void
font_defaults(void)
{
	g.font_width = 600;
	g.font_height = 600;
	g.font_line_pitch = 900;
	g.font_char_pitch = 600;
	font.char_offset = 0;
	font.rot_cos = 0x4000;
	font.rot_sin = 0;
	font.arc_step = 8;
	font.slant = 0;
	(void)font_select(0);
}

/* 0x0ae22: the argument is ignored; 2.30 always selects font 1020. */
int16_t
font_select(int16_t _id)
{
	g.font_id = 0x3fc;
	return 0x3fc;
}

/* 0x0ae44 */
void
font_draw_char(uint8_t c)
{
	font_glyph(c);
}

/* 0x0ae5c: draw a NUL-terminated string from the current point, advancing along y. */
void
font_draw_string(const uint8_t *s, uint32_t s_len)
{
	int32_t x = g.cur_x;
	int32_t y = g.cur_y;
	uint32_t i;

	font_setup_matrix();
	for (i = 0; i < s_len; i++) {
		if (s[i] == 0)
			break;
		font_draw_char(s[i]);
		y = y + g.font_char_pitch;
		plot_solid(x, y, 0);
	}
}

/* 0x0aed6 */
void
font_print(const uint8_t *s, uint32_t s_len)
{
	font_draw_string(s, s_len);
}

/* 0x0aef2: glyph-to-plot matrix from the working scale, rotation and slant. */
void
font_scale_point(void)
{
	struct font_params p = font.cur;
	double sin_ = (double)p.sin;
	double cos_ = (double)p.cos;
	double slant = (double)p.slant;
	double sx = (double)p.sx;
	double sy = (double)p.sy;

	font.m_xx = sin_ * sx / 16384.0 / 256.0;
	font.m_xy = cos_ * sx / 16384.0 / 256.0;
	font.m_yx = (sin_ * slant / 256.0 - cos_) / 16384.0 * sy / 256.0;
	font.m_yy = (cos_ * slant / 256.0 + sin_) / 16384.0 * sy / 256.0;
}

/* 0x0b14a */
int16_t
font_begin(void)
{
	font.org_x = g.cur_x;
	font.org_y = g.cur_y;
	font.base.id = g.font_id;
	font.base.cos = font.rot_cos;
	font.base.sin = font.rot_sin;
	if (font.base.id < 1000)
		font.base.sx = g.font_width / 8;
	else
		font.base.sx = g.font_width / 14;
	font.base.sy = g.font_height / 14;
	font.base.slant = font.slant;
	font.w1ca = 0;
	font.w1cc = 0;
	return 0;
}

/* 0x0b212 */
void
font_setup_matrix(void)
{
	double sin_, t, u;
	int32_t cos_, pitch, off;

	(void)font_begin();
	sin_ = (double)font.rot_sin;
	cos_ = (int32_t)font.rot_cos;
	pitch = g.font_char_pitch;
	off = font.char_offset;
	t = sin_ * (double)pitch;
	u = (double)(off * cos_);
	font.adv_x = dtol((t - u) / 16384.0);
	t = sin_ * (double)off;
	u = (double)(pitch * cos_);
	font.adv_y = dtol((t + u) / 16384.0);
}

/* 0x0b352: draw one character at the current point. */
void
font_glyph(uint8_t c)
{
	int16_t m[4];
	uint32_t ret, p, gp;
	uint32_t tab[8];
	uint16_t code, hi, local, mode;
	uint16_t i;
	int16_t d;
	uint32_t k;

	(void)font_begin();
	if (font.base.id == 0x460) {
		font.step = 1;
		font.step_default = 1;
	} else {
		font.step = font.arc_step;
		font.step_default = font.arc_step;
	}
	c = (uint8_t)(c | (uint8_t)font.code_or);
	/* Codes 0x00..0x0F and 0x80..0x8F are not drawn at all. */
	if (((int16_t)(int8_t)c & 0x7f) < 0x10)
		return;
	font.cur = font.base;
	font_scale_point();
	memset(m, 0, sizeof m);
	ret = font_metrics((uint32_t)(uint16_t)font.base.id << 16 | c, m);
	memcpy(font.metrics, m, sizeof font.metrics);
	code = (uint16_t)ret; /* low word */
	hi = (uint16_t)(ret >> 16);
	local = code;
	font.sp = 0;
	mode = font.mode;

	if ((mode & 0x8000) == 0) {
		/* id < 1000: c2b8 fonts and the ROM symbol table */
		if ((mode & 0x2000) == 0) {
			font.step = 8;
			font.step_default = 8;
		}
		if ((mode & 0x4000) != 0) {
			d = (int16_t)((int16_t)(font.metrics[2] - font.metrics[0]) + -8);
			font.w1cc = (int16_t)(font.w1cc + d);
		}
		font.pen = 0;
		font.glyph_org = 0;
		if ((mode & 0xf00) == 0x200 && (uint8_t)code > 0xe0)
			return;
		if ((mode & 0x100) != 0) {
			if ((mode & 0x200) != 0) {
				if ((code & 0x200) == 0) {
					p = font_find_glyph2(code);
					font_push(p);
				}
				p = font_find_glyph2(hi);
				font_interp(p);
				return;
			}
			if (code < 0xf) {
				local = rb(fo(ROM_REMAP) + code);
				if (local >= 10) {
					(void)font_step((int16_t)local);
					font_run_glyph((int16_t)local);
					return;
				}
			} else {
				local = (uint16_t)(code - 0xe);
			}
			rom_table(ROM_SYMBOLS, tab);
			p = font_lookup(local, tab);
			font_interp(p);
			return;
		}
		if (code < 0x20) {
			p = fo(ROM_COMPOSITE) + 2 * (uint32_t)code;
			local = rb(p);
			if (local == 8) {
				/* backspace composite: overstrike on the previous character */
				font.org_x = font.org_x - font.adv_x;
				font.org_y = font.org_y - font.adv_y;
				local = rb(p + 1);
			} else {
				gp = font_find_glyph(rb(p + 1));
				font_push(gp);
				font_run_glyph((int16_t)local);
				return;
			}
		} else if ((code & 0x300) != 0) {
			local = (uint16_t)((code & 0xff) + 0x3b);
			rom_table(ROM_SYMBOLS, tab);
			p = font_lookup(local, tab);
			font_interp(p);
			return;
		}
		(void)font_step((int16_t)local);
		font_run_glyph((int16_t)local);
		return;
	}

	/* id >= 1000 (default font 1020): c278 / c298 */
	if (code < 0x20) {
		/* marks centred on the current point: pen down, origin (0x400, 0x400) */
		font.pen = -1;
		font.glyph_org = 0x400;
	} else {
		font.pen = 0;
		font.glyph_org = 0;
	}
	if (((uint8_t)code & 0x80) == 0) {
		(void)font_step((int16_t)code);
		k = (uint32_t)(((int16_t)mode >> 5) & 7);
		if (code == 0x30) {
			local = rb(fo(ROM_ZERO_VARIANT) + 2 * k);
		} else if (code == 0x4f) {
			local = rb(fo(ROM_O_VARIANT) + 2 * k);
		} else {
			for (i = 0; i < 12; i++) {
				if (code == rb(fo(ROM_NATIONAL) + i)) {
					local = rb(fo(ROM_NATIONAL) +
					    ((uint32_t)mode & 0xf) * 12 + i);
					if (local < 0xf) {
						uint16_t a = rb(fo(ROM_NAT_COMPOSITE) +
						    2 * (uint32_t)local + 1);

						gp = font_find_glyph(a);
						font_push(gp);
						local = rb(fo(ROM_NAT_COMPOSITE) +
						    2 * (uint32_t)local);
					}
					break;
				}
			}
		}
	} else if (code < 0xe0) {
		if ((mode & 0x10) != 0) {
			if (code < 0xc0)
				local = 0x20;
			else if (code > 0xd8)
				return;
			else
				local = rb(fo(ROM_KANA_REMAP) + code);
		}
	} else if (code < 0xf9) {
		/* italic Greek lowercase: extra slant of 0x2b/256 */
		font.cur.slant = (int16_t)(font.cur.slant + 0x2b);
		font_scale_point();
	}
	font_run_glyph((int16_t)local);
}

/* stack[sp++] = p (inline in font_glyph). */
static void
font_push(uint32_t p)
{
	int16_t i = font.sp;

	font.sp = (int16_t)(font.sp + 1);
	font.stack[i] = p;
}

/* 0x0b7ec */
static uint32_t
font_find_glyph(uint16_t code)
{
	const uint32_t *t;

	if ((font.mode & 0x8000) != 0) {
		if (font.base.id == 0x460)
			t = font.tab_c298;
		else
			t = font.tab_c278;
	} else {
		t = font.tab_c2b8;
	}
	return font_lookup(code, t);
}

/* 0x0b84a: code bit 8 selects the ROM symbol table (low byte), else table c2b8. */
static uint32_t
font_find_glyph2(uint16_t code)
{
	uint32_t tab[8];

	if ((code & 0x100) != 0) {
		rom_table(ROM_SYMBOLS, tab);
		return font_lookup(code & 0xff, tab);
	}
	return font_lookup(code, font.tab_c2b8);
}

/* 0x0b890: group = code bits 7..5, then skip code & 31 0xFF-terminated records. */
static uint32_t
font_lookup(uint16_t code, const uint32_t *table)
{
	uint32_t p = table[(code >> 5) & 7] - FONT_ADDR;
	uint16_t n = code & 0x1f;
	uint8_t b;

	while (n != 0) {
		for (;;) {
			b = rb(p);
			p += 1;
			if (b == 0xff)
				break;
		}
		n -= 1;
	}
	return p;
}

/* 0x0b904: arc step; halved (at least 1) for '0'. */
int16_t
font_step(int16_t op)
{
	int16_t v;

	if (op == 0x30) {
		v = (int16_t)(font.step / 2);
		if (v == 0)
			v = 1;
		font.step = v;
		return v;
	}
	font.step = font.step_default;
	return font.step;
}

/* 0x0b950 */
void
font_run_glyph(int16_t code)
{
	uint32_t p = font_find_glyph((uint16_t)code);

	font_interp(p);
}

/* 0x0b96a: run a glyph program (offset into rom_font). */
void
font_interp(uint32_t prog)
{
	bool more;
	int16_t s;
	uint8_t op;
	int32_t v;

	font.slot = font.sp;
	font.stack[font.slot] = prog;
	memset(&font.ctx, 0, sizeof font.ctx);
	font.ctx.step = font.step;
	font.base_x = font.org_x;
	font.base_y = font.org_y;
	while (font.sp >= 0) {
		if (font.ctx.r != 0) {
			font_continue();
			continue;
		}
		more = true;
		while (more) {
			s = font.slot;
			op = rb(font.stack[s]);
			font.stack[s] += 1;
			font.op = op;
			switch (op) {
			case 0xee:
				(void)font_op_draw_next();
				break;
			case 0xef:
				font_op_ef();
				break;
			case 0xf0: case 0xf1: case 0xf2: case 0xf3: case 0xf4:
				font_op_arc();
				more = false;
				break;
			case 0xf5: case 0xf6: case 0xf7: case 0xf8: case 0xf9:
				font.slot += 1;
				v = 0;
				font_op_call(&v, (int16_t)op);
				font.stack[font.slot] = (uint32_t)v;
				break;
			case 0xfa:
				font_op_fa();
				more = false;
				break;
			case 0xfb:
				font_op_fb();
				more = false;
				break;
			case 0xfc:
				font_op_fc();
				more = false;
				break;
			case 0xfd:
				font_op_fd();
				more = false;
				break;
			case 0xfe:
				(void)font_op_move_next();
				break;
			case 0xff:
				font.slot -= 1;
				more = font_op_return() != 0;
				break;
			default:
				font_unpack_xy(op, &font.ctx.x, &font.ctx.y);
				font_draw_to();
				more = false;
				break;
			}
		}
	}
}

/* 0x0bb5a: EE, the next point draws. */
int16_t
font_op_draw_next(void)
{
	font.pen = -1;
	return -1;
}

/* 0x0bb70: EF g, continue with glyph g at 5/8 x 19/32 scale (restored by the next FF). */
void
font_op_ef(void)
{
	uint8_t gl = font_read_byte();
	uint32_t p = font_find_glyph(gl);

	font.stack[font.slot] = p;
	font.cur.sx = font.cur.sx * 5 / 8;
	font.cur.sy = font.cur.sy * 0x13 / 0x20;
	font_scale_point();
}

/* 0x0bbe2: F0..F4 c v, arc of radius ((op & 7) + 1) cells around unpack(c). */
void
font_op_arc(void)
{
	int16_t v;

	font.ctx.r = (int16_t)((int16_t)((font.op & 7) + 1) << 8);
	font_read_xy();
	font.ctx.cx = font.pt[0];
	font.ctx.cy = font.pt[1];
	v = font_read_byte();
	font.arc_start = (int16_t)((v / 2) & 0x70);
	font.arc_span = (int16_t)(v << 3);
	font_arc_step();
}

/*
 * 0x0bc76: F5..F9, call sub-glyph *(0x285a0 + 4*n). sp receives the new slot's
 * program as a FONT offset.
 */
void
font_op_call(int32_t *sp, int16_t n)
{
	uint32_t addr;

	font.sp = (int16_t)(font.sp + 1);
	addr = rb_be32(fo(ROM_SUBGLYPH_BASE) + 4 * (uint32_t)(uint16_t)n);
	*sp = (int32_t)(addr - FONT_ADDR);
}

/* 0x0bcae: FA p (relative point), FA FA p n (fine point), FA EF ... (fine arc). */
void
font_op_fa(void)
{
	uint8_t n = rb(font.stack[font.slot]);
	int16_t dx, dy;

	if (n == 0xfa) {
		font_op_helper1();
	} else if (n == 0xef) {
		font_op_helper2();
	} else {
		font_read_xy();
		dx = font.pt[0];
		dy = font.pt[1];
		font.ctx.x = (int16_t)(font.ctx.x +
		    ((int16_t)(uint16_t)((uint16_t)dx << 4) >> 4));
		font.ctx.y = (int16_t)(font.ctx.y +
		    ((int16_t)(uint16_t)((uint16_t)dy << 4) >> 4));
		font_draw_to();
	}
}

/* 0x0bd38: FB v, arc continuing from the current point. */
void
font_op_fb(void)
{
	int16_t v = font_read_byte();
	int16_t r = (int16_t)(((v & 0xc0) + 0x40) << 2);
	int16_t q, span, rs;

	font.ctx.r = r;
	q = (int16_t)((v & 0x30) << 1);
	span = (int16_t)(v << 4);
	rs = (q & 0x40) == 0 ? (int16_t)-r : r;
	if ((q & 0x20) != 0) {
		font.ctx.cx = font.ctx.x;
		font.ctx.cy = (int16_t)(font.ctx.y + rs);
	} else {
		font.ctx.cx = (int16_t)(font.ctx.x + rs);
		font.ctx.cy = font.ctx.y;
	}
	font.arc_start = q;
	font.arc_span = span;
	font_arc_step();
}

/* 0x0bdf0: FC c v s, centre unpack(c), radius (v >> 5) + 1. */
void
font_op_fc(void)
{
	int16_t v, s;

	font_read_xy();
	font.ctx.cx = font.pt[0];
	font.ctx.cy = font.pt[1];
	v = font_read_byte();
	font.ctx.r = (int16_t)(((v & 0xe0) + 0x20) * 8);
	s = font_read_byte();
	font.arc_start = (int16_t)((v & 0x1f) << 2);
	font.arc_span = s;
	font_arc_step();
}

/* 0x0be78: FD b1 b2 b3 b4, signed 6-bit centre, 5-bit radius, 7-bit start, 8-bit span. */
void
font_op_fd(void)
{
	uint8_t b1, b2, b3, b4;

	b1 = font_read_byte();
	font.ctx.cx = (int16_t)((int16_t)(int8_t)(b1 & 0xfc) << 6);
	b2 = font_read_byte();
	font.ctx.cy = (int16_t)((int16_t)(int8_t)(((b1 & 3) << 6) |
	    ((b2 >> 2) & 0x3c)) << 6);
	b3 = font_read_byte();
	font.ctx.r = (int16_t)(((int16_t)(b2 & 0xf) << 8 | (int16_t)(b3 & 0x80)) << 1);
	b4 = font_read_byte();
	font.arc_start = b3;
	font.arc_span = b4;
	font_arc_step();
}

/* 0x0bf5a: FE, the next point is a move. */
int16_t
font_op_move_next(void)
{
	font.pen = 0;
	return 0;
}

/* 0x0bf6e: FF, pop the call stack. Returns 0 at the end of the glyph. */
int16_t
font_op_return(void)
{
	font.sp = (int16_t)(font.sp - 1);
	if (font.sp < 0)
		return 0;
	/* *slot = stack[sp]: the slot already is stack[sp] */
	font.cur.sx = font.base.sx;
	font.cur.sy = font.base.sy;
	font_scale_point();
	if ((font.mode & 0x8000) == 0)
		font.pen = 0;
	return 1;
}

/* 0x0bfe8: FA FA p n, fine point. */
void
font_op_helper1(void)
{
	font_op_helper3();
	font.ctx.x = font.pt[0];
	font.ctx.y = font.pt[1];
	font_draw_to();
}

/* 0x0c014: FA EF p n v w s, fine centre, free radius. */
void
font_op_helper2(void)
{
	int16_t v, w, s;

	font_op_helper3();
	font.ctx.cx = font.pt[0];
	font.ctx.cy = font.pt[1];
	v = font_read_byte();
	w = font_read_byte();
	font.ctx.r = (int16_t)(((v & 0xe0) << 3) | w);
	s = font_read_byte();
	font.arc_start = (int16_t)((v & 0x1f) << 2);
	font.arc_span = s;
	font_arc_step();
}

/* 0x0c0a8: skip the marker byte, read a point byte and a fraction byte into pt. */
void
font_op_helper3(void)
{
	int16_t s = font.slot;
	int16_t x, y, m;
	int8_t k;
	uint8_t b, n;

	font.stack[s] += 1;
	b = font_read_byte();
	font_unpack_xy(b, &x, &y);
	n = rb(font.stack[s]);
	m = 0x100;
	k = (int8_t)(n >> 6);
	for (;;) {
		k = (int8_t)(k - 1);
		if (k < 0)
			break;
		m = (int16_t)(m >> 1);
	}
	n = font_read_byte();
	x = (int16_t)(x + (int16_t)(((n >> 2) >> 1) & 7) * m);
	y = (int16_t)(y + (int16_t)(n & 7) * m);
	font.pt[0] = x;
	font.pt[1] = y;
}

/* 0x0c160: start an arc at arc_start with span byte arc_span, plot its first point. */
void
font_arc_step(void)
{
	struct font_ctx *c = &font.ctx;
	int64_t sy, q;
	int16_t mag, span;

	c->a = (int16_t)(font.arc_start & 0x7f);
	sy = (int64_t)font.cur.sy;
	if (sy < 0)
		sy = -sy;
	/*
	 * TODO: a zero radius would divide by zero on the H8 (result undefined); no glyph in
	 * the 2.30 ROM has one.
	 */
	q = c->r != 0 ? (int64_t)(int16_t)(0x6400 / c->r) : 0;
	mag = 0x10;
	if (q < sy) {
		mag = 8;
		if (q * 3 < sy)
			mag = 1;
	}
	if (c->step > mag)
		mag = c->step;
	c->mag = mag;
	span = (int16_t)(int8_t)(uint8_t)font.arc_span;
	if (span == 0)
		span = -128; /* a full turn */
	if (span < 0)
		mag = (int16_t)-mag;
	c->da = mag;
	c->end = (int16_t)(c->a + span);
	font_arc();
}

/* 0x0c24c: one chord of the arc in progress. */
void
font_continue(void)
{
	struct font_ctx *c = &font.ctx;
	int16_t d;

	c->a = (int16_t)((int16_t)(c->a + c->da) & (int16_t)-c->mag);
	d = (int16_t)(c->a - c->end);
	if (d == 0 || (int16_t)(d ^ c->da) >= 0) {
		c->a = c->end;
		font_arc();
		font.ctx.r = 0;
	} else {
		font_arc();
	}
}

/* 0x0c2b0: plot the arc point at angle a (128 = full turn). */
void
font_arc(void)
{
	struct font_ctx c = font.ctx;
	double t = (double)c.a / 32.0 * PI / 2.0;
	double r = (double)c.r;

	font.ctx.x = (int16_t)dtol((double)c.cx + r * cos(t));
	font.ctx.y = (int16_t)dtol((double)c.cy + r * sin(t));
	font_draw_to();
}

/* 0x0c412: read a point byte and unpack it into pt. */
void
font_read_xy(void)
{
	uint8_t b = font_read_byte();

	font_unpack_xy(b, &font.pt[0], &font.pt[1]);
}

/* 0x0c494: next byte of the current program. */
static uint8_t
font_read_byte(void)
{
	int16_t s = font.slot;
	uint8_t b = rb(font.stack[s]);

	font.stack[s] += 1;
	return b;
}

/* 0x0c4d8: map the context point through the matrix and plot it with the pen flag. */
static void
font_draw_to(void)
{
	double dx = (double)(int16_t)(font.ctx.x - font.glyph_org);
	double dy = (double)(int16_t)(font.ctx.y - font.glyph_org);
	int32_t x = dtol(font.m_xx * dx + font.m_yx * dy);
	int32_t y = dtol(font.m_xy * dx + font.m_yy * dy);

	plot_solid(x + font.base_x, y + font.base_y, font.pen);
	font.pen = -1;
}

/*
 * 0x0c5fc: code = font id << 16 | character. Sets the mode word 0xFFB1A2 and returns
 * the (possibly expanded) glyph code.
 */
uint32_t
font_map_code(uint32_t code)
{
	uint16_t u = (uint16_t)code;
	int16_t id = (int16_t)(code >> 16);
	uint32_t ret = u;
	uint16_t mode, b, k, i, j;
	uint32_t p;

	if (id >= 1000) {
		id = (int16_t)(id - 1000);
		mode = (uint16_t)((((id / 10) << 4) & 0xf0) | ((id % 10) & 0xf)) | 0x8000;
	} else {
		if (id == 0x65)
			id = 0;
		else if (id == 0x63)
			id = 0x3d;
		switch ((int16_t)((id / 10) % 3)) {
		case 1:
			mode = 0x6000;
			break;
		case 2:
			mode = 0x2000;
			break;
		default:
			mode = (uint16_t)((id / 10) % 3);
			break;
		}
		b = (uint16_t)((uint16_t)(id / 0x1e) * 10 + (uint16_t)(id % 10));
		if (b == 7) {
			b = 0x300;
			p = fo(ROM_EXPAND) +
			    (uint32_t)(uint16_t)((uint8_t)u - 0x20) * 4;
			for (j = 0; j < 4; j++) {
				ret = ret << 8 | rb(p);
				p = p + 1;
			}
		} else if (b == 8) {
			b = u < 0x60 ? 0x200 : 0x1200;
			ret |= 0x80;
		} else {
			if ((int16_t)b > 8)
				b = (uint16_t)(b - 2);
			if (b == 5 && ((u >= 0x41 && u < 0x52) ||
			    (u >= 0x61 && u <= 0x7a))) {
				ret = (uint32_t)(uint16_t)(u - 0x41);
				if ((int32_t)ret >= 0x11)
					ret -= 0xf;
				mode = 0x100;
			} else {
				for (i = 0; i < 0x10; i++) {
					if (u == rb_be16(fo(ROM_MAP_CODES) + 2 * (uint32_t)i)) {
						if (u == 0x26 && (mode & 0x2000) != 0) {
							k = 0x13;
						} else {
							b &= 0xff;
							k = b;
						}
						ret = (uint32_t)(int32_t)(int16_t)rb_be16(
						    fo(ROM_MAP_REPL) + (uint32_t)k * 32 +
						    (uint32_t)i * 2);
						if ((ret & 0xff00) == 0x100) {
							b = 0x300;
							p = (uint32_t)((int32_t)fo(ROM_EXPAND) +
							    ((int32_t)(ret & 0xff) - 0x20) * 4);
							for (j = 0; j < 4; j++) {
								ret = ret << 8 | rb(p);
								p = p + 1;
							}
						} else if ((ret & 0xff00) == 0x200) {
							ret |= 0x300;
						}
						break;
					}
				}
			}
		}
		mode |= b;
	}
	font.mode = mode;
	return ret;
}

/* 0x0c93a */
static __attribute__((unused)) void
font_metrics_a(uint8_t c, int16_t *out)
{
	uint32_t id;

	font.metrics_flag = 1;
	id = (uint32_t)(uint16_t)g.font_id;
	(void)font_metrics(id << 16 | c, out);
}

/* 0x0c968 */
static __attribute__((unused)) void
font_metrics_b(uint8_t c, int16_t *out)
{
	uint32_t id;

	font.metrics_flag = 0;
	id = (uint32_t)(uint16_t)g.font_id;
	(void)font_metrics(id << 16 | c, out);
}

/* 0x0c994: map the code and fetch its 4 signed metric bytes (out[4]). */
static uint32_t
font_metrics(uint32_t code, int16_t *out)
{
	uint32_t ret = font_map_code(code & 0xffff00ffUL);
	uint16_t mode = font.mode;
	uint16_t lo = (uint16_t)ret;
	uint8_t lob = (uint8_t)ret;
	uint32_t tbl = fo(ROM_METRICS_A4);
	uint16_t m, hi;
	int16_t idx;
	bool skip;
	uint16_t i;

	if ((mode & 0x8000) == 0) {
		tbl = fo(ROM_METRICS_A8);
		m = mode & 0xf00;
		skip = (m == 0x100 && lob < 0x10) ||
		    (m == 0x200 && lob >= 0xe0) ||
		    ((mode & 0x100) == 0 && lo < 0x20 &&
		    rb(fo(ROM_COMPOSITE) + 2 * (uint32_t)lo) == 8);
		if (!skip) {
			if ((font.metrics_flag & 1) == 0 && (mode & 0x4000) == 0) {
				tbl = fo(ROM_METRICS_A4);
			} else {
				if ((mode & 0x300) == 0x300) {
					hi = (uint16_t)(ret >> 16);
					if ((hi & 0x100) != 0) {
						idx = (int16_t)((int16_t)(hi & 0xff) - 0x1d);
						tbl = fo(ROM_METRICS_C58);
					} else {
						idx = (int16_t)hi;
					}
				} else {
					if ((mode & 0x300) == 0x100)
						tbl = fo(ROM_METRICS_BA8);
					if ((lo & 0x300) != 0) {
						idx = (int16_t)(lo & 0xff);
						tbl = fo(ROM_METRICS_DE0);
					} else {
						idx = (int16_t)lo;
					}
				}
				tbl = (uint32_t)((int32_t)tbl + (int32_t)idx * 4);
			}
		}
	}
	for (i = 0; i < 4; i++)
		out[i] = (int8_t)rb(tbl + i);
	return ret;
}
