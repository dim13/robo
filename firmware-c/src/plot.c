/*
 * Drawing commands, line types, curves, factor, rotation, window, clipping (plot.c, curve
 * helpers). Translated from firmware/src/plot.rs.
 *
 * The ROM addresses in the comments are the original functions. Where the Ghidra decompile
 * and the disassembly disagree (Ghidra inverts the H8 `btst` test), the disassembly was followed:
 * `factor_unity` bits mean "factor is *not* 1", `orient_flags` bit 6/5 set means "mirror x/y",
 * and an odd touch count in the clip-polygon code means "start pen up".
 */
#include <math.h>
#include <string.h>

#include "cc100.h"

/* ROM 0x29064: second set of line patterns (period 100), used when `kana_enabled` != 0. */
#define LINETYPES_SET_B_ADDR	0x29064UL
/* ROM 0x2665a / 0x2669a / 0x28cf6: the firmware's value of pi. */
#define FW_PI		3.14159265358979
/* ROM 0x26662 / 0x266a2: half a turn in the angle unit of `angle_to_sincos`. */
#define HALF_TURN	180000.0
/* ROM 0x2666a / 0x266aa: a full turn. */
#define FULL_TURN	360000.0
/* ROM 0x28dba: result of the guarded atan2 for (0,0). */
#define ATAN2_ZERO	1.570796327
/* At most this many clip-polygon crossings are kept per segment. */
#define MAX_CLIP_HITS	30

struct plot_state plot;

static void bezier_draw(int16_t a, int32_t nseg, const double *p);
static void ellipse_draw(const struct arc *e);
static void spline_step(int16_t pen);
static void dash_select_pattern(void);
static void user_dash_restart(void);
static void user_dash_next(void);
static void load_line_pattern(int16_t idx, int16_t slot, const uint8_t *src, uint32_t src_len);

/* All of this RAM is BSS (below 0xffc230): zero at reset. */
void
plot_state_default(void)
{
	memset(&plot, 0, sizeof plot);
}

/* ---- small helpers (runtime replacements) ---- */

/* `__dtol` 0x23174: double to long, truncating. (Out-of-range values saturate here, NaN is 0.) */
static int32_t
dtol(double v)
{
	if (v != v)
		return 0;
	if (v >= 2147483647.0)
		return INT32_MAX;
	if (v <= -2147483648.0)
		return INT32_MIN;
	return (int32_t)v;
}

/* `__ftol` 0x23276: float to long, truncating. (Saturating, NaN is 0, as dtol.) */
static int32_t
ftol(float v)
{
	if (v != v)
		return 0;
	if (v >= 2147483648.0f)
		return INT32_MAX;
	if (v <= -2147483648.0f)
		return INT32_MIN;
	return (int32_t)v;
}

/* Wrapping absolute value. */
static int32_t
wabs32(int32_t v)
{
	return v < 0 ? -v : v;
}

/*
 * `__divmodsi4` quotient. The firmware never divides by zero on these paths; 0 is returned
 * instead of trapping.
 */
static int32_t
div_l(int32_t a, int32_t b)
{
	if (b == 0)
		return 0;
	if (b == -1)
		return -a;
	return a / b;
}

/* `__divmodsi4` remainder. */
static int32_t
rem_l(int32_t a, int32_t b)
{
	if (b == 0 || b == -1)
		return 0;
	return a % b;
}

/*
 * 0x1626a via 0x162c8/0x162e6: sign of the 64-bit `a*b - c*d`; the difference itself goes to
 * *diff if diff is not NULL.
 */
static int32_t
cross_sign(int32_t a, int32_t b, int32_t c, int32_t d, int64_t *diff)
{
	int64_t v = (int64_t)a * b - (int64_t)c * d;

	if (diff != NULL)
		*diff = v;
	return v > 0 ? 1 : v < 0 ? -1 : 0;
}

/* `cmp64` 0x1631a: compares |a| with |b| (64-bit): 1, 0 or -1. */
static int32_t
cmp64(int64_t a, int64_t b)
{
	uint64_t ua = a < 0 ? (uint64_t)0 - (uint64_t)a : (uint64_t)a;
	uint64_t ub = b < 0 ? (uint64_t)0 - (uint64_t)b : (uint64_t)b;

	if (ua > ub)
		return 1;
	if (ua == ub)
		return 0;
	return -1;
}

/* 0x16440: atan2(y, x), except that (0, 0) gives the ROM constant 1.570796327. */
static double
atan2_guard(double y, double x)
{
	if (x == 0.0 && y == 0.0)
		return ATAN2_ZERO;
	return atan2(y, x);
}

/* Big-endian u16 of a byte table; past the end reads as the 0xffff terminator. */
static uint16_t
word_at(const uint8_t *b, uint32_t len, uint32_t off)
{
	if (off < len && off + 1 < len)
		return be16(b, off);
	return 0xffff;
}

/* Long at a work-buffer offset (0 outside the buffer). */
static int32_t
wb_rd32(uint32_t off)
{
	if (off > WORKBUF_SIZE - 4)
		return 0;
	return (int32_t)be32(workbuf, off);
}

/* Store a long at a work-buffer offset (ignored outside the buffer). */
static void
wb_wr32(uint32_t off, int32_t v)
{
	uint32_t u = (uint32_t)v;

	if (off > WORKBUF_SIZE - 4)
		return;
	workbuf[off] = (uint8_t)(u >> 24);
	workbuf[off + 1] = (uint8_t)(u >> 16);
	workbuf[off + 2] = (uint8_t)(u >> 8);
	workbuf[off + 3] = (uint8_t)u;
}

/* Offset `p` moved by `bytes` (pointer arithmetic on work-buffer offsets, wrapping). */
static uint32_t
wb_off(uint32_t p, int32_t bytes)
{
	return p + (uint32_t)bytes;
}

/* =====================================================================
 * Clip polygons ('>')
 * ===================================================================== */

/*
 * 0x04100
 *
 * Exchange sort of `n` (x,y) pairs along the segment: `mode` bit 0 sorts by y (steep
 * segment), bit 1 sorts descending (segment runs towards negative major axis).
 */
void
clip_sort_hits(uint8_t mode, int32_t n, int32_t *pts, uint32_t pts_len)
{
	uint32_t key, lim, i, j;
	bool desc;
	int32_t a, b, t;

	if (n <= 1)
		return;
	key = mode & 1;
	desc = (mode & 2) != 0;
	lim = (uint32_t)(n - 1) * 2;
	if (lim > (pts_len < 2 ? 0 : pts_len - 2))
		lim = pts_len < 2 ? 0 : pts_len - 2;
	i = 0;
	while (i < lim) {
		j = i + 2;
		while (j <= lim) {
			a = pts[i + key];
			b = pts[j + key];
			if ((desc && a < b) || (!desc && b < a)) {
				t = pts[i];
				pts[i] = pts[j];
				pts[j] = t;
				t = pts[i + 1];
				pts[i + 1] = pts[j + 1];
				pts[j + 1] = t;
			}
			j += 2;
		}
		i += 2;
	}
}

/*
 * 0x06140
 *
 * Intersects the segment (x0,y0)->(x1,y1) with every edge of every clip polygon on the
 * stack whose count lives at work-buffer offset `poly_top` (the firmware passes the
 * pointer at 0xffb11c). Crossings go to `out` as (x,y) pairs, the segment end is
 * appended. `n_touch` counts edges whose end points the segment line separates but which
 * the segment does not reach from its start; `flags` bit 0 = steep (x/y swapped),
 * bit 1 = runs towards negative major axis.
 */
void
clip_segment_hits(int32_t poly_top, int32_t *out, uint32_t out_len, int32_t x0, int32_t y0,
    int32_t x1, int32_t y1, int16_t *n_hits, int16_t *n_touch, int16_t *flags)
{
	int32_t dx, dy, t, ax, ay, ex, ey, hx, hy, l, u, v, s, sa, sb, s1, s2;
	int64_t d1, d2;
	double num, den;
	uint32_t p, first, last, q, oi;
	int16_t npolys, nv, ipoly;

	*flags = 0;
	plot.clip_org_x = x0;
	plot.clip_org_y = y0;
	dx = x1 - x0;
	dy = y1 - y0;
	if ((dx | dy) == 0)
		dx = 1;
	if (wabs32(dx) < wabs32(dy)) {
		t = dx;
		dx = dy;
		dy = t;
		plot.clip_swapped = 1;
		*flags |= 1;
	} else {
		plot.clip_swapped = 0;
	}
	if (dx < 0)
		*flags |= 2;
	*n_touch = 0;
	*n_hits = 0;

	p = (uint32_t)poly_top;
	/* Low word of the polygon count. */
	npolys = (int16_t)wb_rd32(p);
	p = wb_off(p, -4);
	oi = 0;
	ipoly = 1;
	while (ipoly <= npolys) {
		nv = (int16_t)wb_rd32(p);
		p = wb_off(p, -4);
		first = p;
		p = wb_off(p, -((int32_t)(int16_t)(nv * 2 + 1) * 4));
		last = wb_off(first, -((int32_t)(int16_t)(nv - 1) * 2 * 4));
		q = first;
		while (q >= last) {
			/* Find an edge start A that is not on the segment's line. */
			plot.clip_pa = q;
			plot.clip_pb = wb_off(q, -8);
			for (;;) {
				if (plot.clip_pa == plot.clip_pb)
					goto next_poly;
				if (first < plot.clip_pa)
					plot.clip_pa = last;
				if (plot.clip_pb < last)
					plot.clip_pb = first;
				if (plot.clip_pa == plot.clip_pb)
					goto next_poly;
				clip_edge_local();
				s = cross_sign(dx, plot.clip_ay, dy, plot.clip_ax, NULL);
				if (s != 0)
					break;
				plot.clip_pa = wb_off(plot.clip_pa, 8);
			}
			sa = s;
			sb = cross_sign(dx, plot.clip_by, dy, plot.clip_bx, NULL);
			if (sb != 0 && sa * sb < 0) {
				/* A and B lie on opposite sides of the segment's line. */
				plot.clip_pa = q;
				plot.clip_pb = wb_off(q, -8);
				if (plot.clip_pb < last)
					plot.clip_pb = first;
				clip_edge_local();
				ax = plot.clip_ax;
				ay = plot.clip_ay;
				ex = plot.clip_bx - ax;
				ey = plot.clip_by - ay;
				s1 = cross_sign(ex, dy, ey, dx, &d1);
				if (s1 == 0) {
					/* Edge parallel to the segment. */
					l = dx;
					u = ax;
					v = plot.clip_bx;
					if (dx < 0) {
						l = -l;
						u = -u;
						v = -v;
					}
					if (u < 0 || u > l || (v >= 0 && v <= l)) {
						q = wb_off(q, -8);
						continue;
					}
					hx = ax;
					hy = ay;
				} else {
					s2 = cross_sign(ex, ay, ey, ax, &d2);
					if (s2 == 0) {
						hx = 0;
						hy = 0;
					} else if (s1 * s2 < 0) {
						*n_touch = (int16_t)(*n_touch + 1);
						q = wb_off(q, -8);
						continue;
					} else if (cmp64(d1, d2) < 0) {
						q = wb_off(q, -8);
						continue;
					} else {
						num = (double)ex * (double)ay - (double)ey * (double)ax;
						den = (double)ex * (double)dy - (double)ey * (double)dx;
						hx = dround((double)dx * num / den);
						hy = dround((double)dy * num / den);
					}
				}
				if (plot.clip_swapped == 1) {
					t = hx;
					hx = hy;
					hy = t;
				}
				if (oi + 1 < out_len) {
					out[oi] = hx + plot.clip_org_x;
					out[oi + 1] = hy + plot.clip_org_y;
				}
				oi += 2;
				*n_hits = (int16_t)(*n_hits + 1);
				if (*n_hits >= MAX_CLIP_HITS)
					goto done;
			}
			q = wb_off(q, -8);
		}
next_poly:
		ipoly = (int16_t)(ipoly + 1);
	}
done:
	if (oi + 1 < out_len) {
		out[oi] = x1;
		out[oi + 1] = y1;
	}
}

/*
 * 0x06950
 *
 * Loads the edge `clip_pa`->`clip_pb` relative to the segment origin, swapping x/y for a
 * steep segment. The firmware's return value is a leftover register that the caller
 * ignores; 0 is returned.
 */
int32_t
clip_edge_local(void)
{
	uint32_t pa = plot.clip_pa, pb = plot.clip_pb;
	int32_t ox = plot.clip_org_x, oy = plot.clip_org_y;
	int32_t t;

	plot.clip_ax = wb_rd32(pa) - ox;
	plot.clip_ay = wb_rd32(wb_off(pa, -4)) - oy;
	plot.clip_bx = wb_rd32(pb) - ox;
	plot.clip_by = wb_rd32(wb_off(pb, -4)) - oy;
	if (plot.clip_swapped == 1) {
		t = plot.clip_ax;
		plot.clip_ax = plot.clip_ay;
		plot.clip_ay = t;
		t = plot.clip_bx;
		plot.clip_bx = plot.clip_by;
		plot.clip_by = t;
	}
	return 0;
}

/* =====================================================================
 * Bezier
 * ===================================================================== */

/* 0x071d6: `BZ a,x1,y1,x2,y2,x3,y3,x4,y4[,d]` */
void
cmd_BZ(void)
{
	int16_t a, i;
	int32_t v[8], x, y, d;
	double p[8];

	a = (int16_t)read_int();
	if (a < 0)
		a = 0;
	for (i = 0; i < 4; i++) {
		x = 0;
		y = 0;
		read_point(&x, &y);
		v[2 * i] = x;
		v[2 * i + 1] = y;
	}
	if (end_of_params() == 0)
		d = read_int();
	else
		d = 0;
	for (i = 0; i < 8; i++)
		p[i] = (double)v[i];
	bezier_draw(a, d, p);
}

/*
 * 0x06cda: cubic Bezier in power form, `nseg` = 0 picks the segment count from the
 * control polygon length.
 */
static void
bezier_draw(int16_t a, int32_t nseg, const double *p)
{
	int32_t d1, d2, d3, l, i, x, y;
	double cx3, cx2, cx1, cy3, cy2, cy1, dt, t;

	if (nseg == 0) {
		d1 = approx_dist(dtol(p[0] - p[2]), dtol(p[1] - p[3]));
		d2 = approx_dist(dtol(p[2] - p[4]), dtol(p[3] - p[5]));
		d3 = approx_dist(dtol(p[4] - p[6]), dtol(p[5] - p[7]));
		l = div_l(d1 + d2 + d3, 10);
		if (l > 0x618)
			nseg = 40;
		else if (l <= 0x14)
			nseg = 4;
		else
			nseg = dtol(sqrt((double)l) + 0.5);
	}
	cx3 = (p[2] - p[4]) * 3.0 - p[0] + p[6];
	cx2 = (p[0] - p[2] * 2.0 + p[4]) * 3.0;
	cx1 = (p[2] - p[0]) * 3.0;
	cy3 = (p[3] - p[5]) * 3.0 - p[1] + p[7];
	cy2 = (p[1] - p[3] * 2.0 + p[5]) * 3.0;
	cy1 = (p[3] - p[1]) * 3.0;
	plot_to(dtol(p[0]), dtol(p[1]), a);
	dt = 1.0 / (double)nseg;
	t = 0.0;
	i = 0;
	while (i < nseg - 1) {
		t += dt;
		x = dtol(((cx3 * t + cx2) * t + cx1) * t + p[0]);
		y = dtol(((cy3 * t + cy2) * t + cy1) * t + p[1]);
		plot_to(x, y, 1);
		i++;
	}
	plot_to(dtol(p[6]), dtol(p[7]), 1);
}

/* =====================================================================
 * Factor, rotation
 * ===================================================================== */

/* 0x07522: `& p,q,r` */
void
cmd_factor(void)
{
	int32_t p, q, r;

	p = read_int();
	q = read_int();
	r = read_int();
	set_factor(p, q, r);
}

/* 0x075e2: `/ x,y,theta` rotation centre and angle; theta = 0 disables rotation. */
void
cmd_rotate(void)
{
	int32_t cx = 0, cy = 0, a;
	float sc[2] = { 0, 0 };

	read_point(&cx, &cy);
	g.rot_cx = cx;
	g.rot_cy = cy;
	a = read_angle();
	g.rot_enabled = (int16_t)(a != 0);
	angle_to_sincos(a, sc);
	g.rot_sin = sc[0];
	g.rot_cos = sc[1];
	sync_user_pos();
}

/* =====================================================================
 * Arcs, circles, ellipses, splines
 * ===================================================================== */

/* 0x0806a: optional trailing angle, 0 if absent. */
int32_t
read_opt_angle(void)
{
	if (end_of_params() == 0)
		return read_angle();
	return 0;
}

/*
 * 0x0808c: shared body of `Y` and `_`. With `relative`, each point offsets the previous
 * one (the running origin starts at (x0,y0)).
 */
void
curve_cmd(int16_t relative, int32_t x0, int32_t y0)
{
	int32_t ox = x0, oy = y0, x = 0, y = 0;
	bool moved = false;
	int16_t state = 0, closed;

	closed = (int16_t)read_int() != 0 ? 4 : 0;
	spline_feed(closed, x, y);
	while (end_of_params() == 0) {
		read_point(&x, &y);
		ox += x;
		oy += y;
		if (state == 0 && ox == g.cur_x && oy == g.cur_y) {
			/* Starts at the current point: draw from here. */
			spline_feed(closed == 0 ? 1 : closed, ox, oy);
			state = 2;
		}
		spline_feed(2, ox, oy);
		if (!moved && closed != 4) {
			moved = true;
			if (state != 2)
				plot_solid(ox, oy, 0);
		}
		if (relative == 0) {
			ox = 0;
			oy = 0;
		}
		state = 1;
	}
	spline_feed(3, x, y);
}

/* 0x081f8: `) a,x0,y0,r1,r2,theta1,theta2,theta3[,d]` */
void
cmd_ellipse(void)
{
	struct arc e;

	memset(&e, 0, sizeof e);
	e.pen = (int16_t)read_int();
	if (e.pen < 0)
		e.pen = 0;
	read_point(&e.x0, &e.y0);
	read_point(&e.r1, &e.r2);
	e.th1 = (double)read_angle();
	e.th2 = (double)read_angle();
	e.pad = (double)read_angle();
	e.d = (double)read_opt_angle();
	e.flag = 1;
	ellipse_draw(&e);
}

/* 0x0828e: `WP a,x1,y1,x2,y2,x3,y3[,d]` three-point circle. */
void
cmd_WP(void)
{
	int16_t a;
	int32_t x1 = 0, y1 = 0, x2 = 0, y2 = 0, x3 = 0, y3 = 0;
	double d;

	a = (int16_t)read_int();
	if (a < 0)
		a = 0;
	read_point(&x1, &y1);
	read_point(&x2, &y2);
	read_point(&x3, &y3);
	d = (double)read_opt_angle();
	circle3_draw(x1, y1, x2, y2, x3, y3, a, d);
}

/*
 * 0x0834c
 *
 * Circle through three points: pen `a` to P1, then the arc through P2 to P3 with step
 * `d`. Collinear points (or a radius >= 4e7) degrade to two straight lines.
 */
void
circle3_draw(int32_t x1, int32_t y1, int32_t x2, int32_t y2, int32_t x3, int32_t y3,
    int16_t a, double d)
{
	struct arc arc;
	int32_t ex, ey, ax, ay, bx, by, ux, uy;
	double cx, cy, den, aa, bb, r;
	bool too_big;

	/* The arc structure is passed by value; only `d` and the pen are set by `cmd_WP`. */
	memset(&arc, 0, sizeof arc);
	arc.pen = a;
	arc.d = d;
	plot_to(x1, y1, a);
	if ((x2 == x3 && y2 == y3) || (x2 == x1 && y2 == y1)) {
		plot_to(x3, y3, 1);
		return;
	}
	ex = x3;
	ey = y3;
	ax = x2 - x1;
	ay = y2 - y1;
	bx = x3 - x1;
	by = y3 - y1;
	if (bx == 0 && by == 0) {
		/* P3 == P1: full circle with P1P2 as diameter. */
		cx = (double)(ax / 2);
		cy = (double)(ay / 2);
		den = 0.0;
	} else {
		den = ((double)bx * (double)ay - (double)ax * (double)by) * 2.0;
		if (den == 0.0) {
			plot_to(ax + x1, ay + y1, 1);
			plot_to(ex, ey, 1);
			return;
		}
		aa = (double)ax * (double)ax + (double)ay * (double)ay;
		bb = (double)bx * (double)bx + (double)by * (double)by;
		cx = ((double)ay * bb - (double)by * aa) / den;
		cy = ((double)(int32_t)-ax * bb + (double)bx * aa) / den;
	}
	r = sqrt(cx * cx + cy * cy);
	/* Also taken for NaN, as the firmware's `__dlt` is. */
	too_big = !(r < 40000000.0);
	if (too_big) {
		plot_to(ax + x1, ay + y1, 1);
		plot_to(ex, ey, 1);
		return;
	}
	cx += (double)x1;
	cy += (double)y1;
	ux = dtol((double)x1 - cx);
	uy = dtol((double)y1 - cy);
	arc.th1 = atan2_guard((double)uy, (double)ux) / FW_PI * HALF_TURN;
	arc.th2 = atan2_guard((double)(int32_t)(by + uy), (double)(int32_t)(bx + ux)) / FW_PI *
	    HALF_TURN;
	if (den == 0.0) {
		arc.th1 += FULL_TURN;
	} else if (den > 0.0) {
		if (arc.th1 == arc.th2) {
			if (((double)ey - cy) * (double)ux - ((double)ex - cx) * (double)uy > 0.0)
				arc.th1 += FULL_TURN;
		} else if (arc.th1 < arc.th2) {
			arc.th1 += FULL_TURN;
		}
	} else if (arc.th1 == arc.th2) {
		if (((double)ey - cy) * (double)ux - ((double)ex - cx) * (double)uy < 0.0)
			arc.th2 += FULL_TURN;
	} else if (arc.th1 > arc.th2) {
		arc.th2 += FULL_TURN;
	}
	arc.pen = 1;
	arc.flag = 1;
	arc.x0 = dtol(cx);
	arc.y0 = dtol(cy);
	arc.r1 = dtol(r);
	arc.r2 = dtol(r);
	/* flag 1: the end points are drawn separately, skip them on the arc. */
	arc_draw(&arc, 1);
	plot_to(ex, ey, 1);
}

/* 0x08c36: `W x0,y0,r1,r2,theta1,theta2[,d]` arc/spiral, or `WP`. */
void
cmd_W(void)
{
	struct arc a;

	if (rx_peek() == 'P') {
		rx_getc();
		cmd_WP();
		return;
	}
	memset(&a, 0, sizeof a);
	read_point(&a.x0, &a.y0);
	read_point(&a.r1, &a.r2);
	a.th1 = (double)read_angle();
	a.th2 = (double)read_angle();
	a.pad = 0.0;
	a.d = (double)read_opt_angle();
	a.pen = 0;
	a.flag = 1;
	/* Setting bit 6 with a cutter offset: continue with the pen of the last segment. */
	if ((g.config_byte & 0x40) != 0 && g.cutoff_radius != 0)
		a.pen = g.last_queued_pen;
	arc_draw(&a, 0);
}

/* 0x08cf8: `Y a,x1,y1,...` */
void
cmd_Y(void)
{
	curve_cmd(0, 0, 0);
}

/* 0x08d14: `] r1,r2,theta1,theta2[,d]` arc whose start is the current point. */
void
cmd_rel_circle(void)
{
	struct arc a;
	float sc[2] = { 0, 0 };

	memset(&a, 0, sizeof a);
	read_point(&a.r1, &a.r2);
	a.th1 = (double)read_angle();
	a.th2 = (double)read_angle();
	a.pad = 0.0;
	a.d = (double)read_opt_angle();
	a.pen = 1;
	a.flag = 1;
	angle_to_sincos(dtol(a.th1), sc);
	a.x0 = g.cur_x - ftol((float)a.r1 * sc[1]);
	a.y0 = g.cur_y - ftol((float)a.r1 * sc[0]);
	arc_draw(&a, 0);
}

/* 0x08df8: `_ a,dx1,dy1,...` */
void
cmd_rel_curve(void)
{
	int32_t x = g.cur_x, y = g.cur_y;

	curve_cmd(1, x, y);
}

/*
 * 0x08e22: degenerate check and step selection. Returns 0 (after plotting a dot at the
 * centre) when both radii are below 10 units.
 */
int16_t
arc_prepare(struct arc *a)
{
	int32_t r1, r2, rmax;
	double span;

	r1 = wabs32(a->r1);
	r2 = wabs32(a->r2);
	rmax = r1 < r2 ? r2 : r1;
	if (rmax < 10) {
		plot_to(a->x0, a->y0, 0);
		plot_to(a->x0, a->y0, 1);
		return 0;
	}
	span = a->th2 - a->th1;
	if (a->d == 0.0) {
		a->d = 315000.0 / sqrt((double)rmax);
		if (a->d > 5000.0)
			a->d = 5000.0;
	} else if (a->d < 0.0) {
		/* -n*100 -> n segments */
		a->d = span * 100.0 / a->d;
		if (a->d < 0.0)
			a->d = -a->d;
		if (a->d == 0.0)
			a->d = 1.0;
	}
	if ((dtol(span) ^ dtol(a->d)) < 0)
		a->d = -a->d;
	return 1;
}

/*
 * 0x09070: draw an arc/spiral (radius linear in the angle). `flag` != 0 skips the end
 * points (`circle3_draw` draws them itself). Also used by `burnin_circle_at`.
 */
void
arc_draw(struct arc *a, uint8_t flag)
{
	double span, rem, r;
	int64_t n, i;
	float sc[2];
	int16_t pen;
	int32_t x, y;

	if (arc_prepare(a) == 0)
		return;
	if (flag != 0) {
		a->th1 += a->d;
		a->th2 -= a->d;
	}
	span = a->th2 - a->th1;
	n = dtol(ceil(span / a->d));
	if (a->pen != 0)
		a->pen = -1;
	i = 0;
	while (i <= n) {
		if (i == n)
			a->th1 = a->th2;
		rem = a->th2 - a->th1;
		if (span == 0.0)
			r = (double)a->r2;
		else
			r = rem / span * (double)(int32_t)(a->r1 - a->r2) + (double)a->r2;
		sc[0] = 0;
		sc[1] = 0;
		angle_to_sincos(dtol(a->th1), sc);
		pen = a->pen;
		y = a->y0 + dtol((double)sc[0] * r);
		x = a->x0 + dtol((double)sc[1] * r);
		plot_to(x, y, pen);
		a->pen = -1;
		a->th1 += a->d;
		i++;
	}
}

/*
 * 0x092e8: ellipse (`)`). `e->pad` holds the axis rotation theta3. The start/end polar angles
 * are turned into parametric angles first.
 */
static void
ellipse_draw(const struct arc *e)
{
	struct arc l;
	float sc[2] = { 0, 0 }, sc3[2] = { 0, 0 };
	double py, px, r1c, r1s, r2c, r2s, span, s, c;
	bool adjust;
	int64_t n, i;
	int32_t x, y;

	if (e->th1 - e->th2 == 0.0)
		return;
	l = *e;
	l.r1 = wabs32(e->r1);
	l.r2 = wabs32(e->r2);
	angle_to_sincos(dtol(e->th1), sc);
	py = (double)((float)l.r1 * sc[0]);
	px = (double)((float)l.r2 * sc[1]);
	l.th1 = atan2_guard(py, px) / FW_PI * HALF_TURN;
	angle_to_sincos(dtol(e->th2), sc);
	py = (double)((float)l.r1 * sc[0]);
	px = (double)((float)l.r2 * sc[1]);
	l.th2 = atan2_guard(py, px) / FW_PI * HALF_TURN;
	adjust = l.th1 == l.th2 || (dtol(e->th1 - e->th2) ^ dtol(l.th1 - l.th2)) < 0;
	if (adjust) {
		if (e->th1 < e->th2)
			l.th2 += FULL_TURN;
		else
			l.th1 += FULL_TURN;
	}
	if (arc_prepare(&l) == 0)
		return;
	angle_to_sincos(dtol(l.pad), sc3);
	r1c = (double)((float)e->r1 * sc3[1]);
	r1s = (double)((float)e->r1 * sc3[0]);
	r2c = (double)((float)e->r2 * sc3[1]);
	r2s = (double)((float)e->r2 * sc3[0]);
	span = l.th2 - l.th1;
	n = dtol((span - l.d / 2.0) / l.d + 1.0);
	if (n == 0)
		n = 1;
	i = 0;
	while (i <= n) {
		if (i == n)
			l.th1 = l.th2;
		angle_to_sincos(dtol(l.th1), sc);
		s = (double)sc[0];
		c = (double)sc[1];
		x = l.x0 + dtol(r1c * c - r2s * s);
		y = l.y0 + dtol(r2c * s + r1s * c);
		plot_to(x, y, l.pen);
		l.pen = l.flag != 0 ? -1 : 0;
		l.th1 += l.d;
		i++;
	}
}

/*
 * 0x09824: arc renderer with single-precision sin/cos, starting one step after theta1.
 * Unreferenced in 2.30.
 */
static void __attribute__((unused))
arc_draw_float(struct arc *a)
{
	double span;
	int64_t n, i;
	int16_t pen;
	float sc[2];
	int32_t x, y;

	if (arc_prepare(a) == 0)
		return;
	span = a->th2 - a->th1;
	n = dtol((span - a->d / 2.0) / a->d);
	if (n == 0)
		return;
	pen = a->flag != 0 ? -1 : 0;
	i = 0;
	while (i < n) {
		a->th1 += a->d;
		sc[0] = 0;
		sc[1] = 0;
		angle_to_sincos(dtol(a->th1), sc);
		x = a->x0 + ftol((float)a->r1 * sc[1]);
		y = a->y0 + ftol((float)a->r2 * sc[0]);
		plot_to(x, y, pen);
		i++;
	}
}

/*
 * 0x09992
 *
 * Spline state machine. op 0/1 = start open curve (pen 0/1 for the first segment), 4/5 =
 * start closed curve, 2 = add point, 3 = finish. Only the low byte selects the op, and
 * only when the high byte is 0.
 */
void
spline_feed(int16_t op, int32_t x, int32_t y)
{
	int16_t n, pen, k;

	if (((uint16_t)op >> 8) != 0)
		return;
	switch ((uint8_t)op) {
	case 0:
		plot.spline_closed = 0;
		plot.spline_n = 1;
		plot.spline_pen = 0;
		break;
	case 1:
		plot.spline_closed = 0;
		plot.spline_n = 1;
		plot.spline_pen = 1;
		break;
	case 4:
		plot.spline_closed = 1;
		plot.spline_n = 0;
		plot.spline_pen = 0;
		break;
	case 5:
		plot.spline_closed = 1;
		plot.spline_n = 0;
		plot.spline_pen = 1;
		break;
	case 2:
		n = plot.spline_n;
		if (n >= 0 && n < 4) {
			plot.spline_x[n] = x;
			plot.spline_y[n] = y;
		}
		if (n >= 3) {
			if (plot.spline_closed == 0 && plot.spline_pen != -1) {
				/* First segment of an open curve: extrapolate p0. */
				plot.spline_x[0] = plot.spline_x[1] * 3 - plot.spline_x[2] * 2 +
				    plot.spline_x[3] - plot.spline_x[2];
				plot.spline_y[0] = plot.spline_y[1] * 3 - plot.spline_y[2] * 2 +
				    plot.spline_y[3] - plot.spline_y[2];
			}
			pen = plot.spline_pen;
			spline_step(pen);
			plot.spline_pen = -1;
		} else {
			if (n == 2 && plot.spline_closed == 1) {
				memcpy(plot.spline_first_x, plot.spline_x, sizeof plot.spline_first_x);
				memcpy(plot.spline_first_y, plot.spline_y, sizeof plot.spline_first_y);
			}
			plot.spline_n = (int16_t)(n + 1);
		}
		break;
	case 3:
		if (plot.spline_n < 3)
			return;
		if (plot.spline_closed == 0) {
			if (plot.spline_pen != -1) {
				/* Only two points: extrapolate p0 too. */
				plot.spline_x[0] = plot.spline_x[1] + plot.spline_x[1] - plot.spline_x[2];
				plot.spline_y[0] = plot.spline_y[1] + plot.spline_y[1] - plot.spline_y[2];
			}
			plot.spline_x[3] = plot.spline_x[2] * 3 - plot.spline_x[1] * 2 -
			    plot.spline_x[1] + plot.spline_x[0];
			plot.spline_y[3] = plot.spline_y[2] * 3 - plot.spline_y[1] * 2 -
			    plot.spline_y[1] + plot.spline_y[0];
			pen = plot.spline_pen;
			spline_step(pen);
		} else {
			/* Close the curve through the first three points. */
			for (k = 0; k < 3; k++) {
				plot.spline_x[3] = plot.spline_first_x[k];
				plot.spline_y[3] = plot.spline_first_y[k];
				pen = plot.spline_pen;
				spline_step(pen);
				plot.spline_pen = -1;
			}
		}
		break;
	default:
		break;
	}
}

/*
 * `spline_segment` on the RAM window followed by the window shift that the firmware does
 * inside `spline_segment` (the stub takes shared slices). Equivalent: the shift happens
 * after the coefficients are computed.
 */
static void
spline_step(int16_t pen)
{
	int32_t xs[4], ys[4];

	memcpy(xs, plot.spline_x, sizeof xs);
	memcpy(ys, plot.spline_y, sizeof ys);
	spline_segment(xs, 4, ys, 4, pen);
	memmove(&plot.spline_x[0], &plot.spline_x[1], 3 * sizeof plot.spline_x[0]);
	memmove(&plot.spline_y[0], &plot.spline_y[1], 3 * sizeof plot.spline_y[0]);
}

/*
 * 0x09d24
 *
 * Draws the Catmull-Rom segment p1..p2 of the 4-point window. The parameter runs over
 * 0..0x8000 (0..0.5 in 16.16), which supplies the basis' 1/2 factors. The window shift of
 * the original is done by the caller (`spline_feed`).
 */
void
spline_segment(const int32_t *xs, uint32_t xs_len, const int32_t *ys, uint32_t ys_len,
    int16_t pen)
{
	int32_t cx[4] = { 0, 0, 0, 0 }, cy[4] = { 0, 0, 0, 0 }, x, y;
	uint32_t nx, n;
	uint16_t step, t;

	nx = (uint32_t)spline_coeffs(cx, 4, xs, xs_len);
	n = (uint32_t)spline_coeffs(cy, 4, ys, ys_len);
	if (n < nx)
		n = nx;
	if (n < 4)
		n = 4;
	/*
	 * Note: for n > 0x10000 (|p1-p2| > 4M units) the step is 0 and the firmware loops
	 * forever here; kept as is.
	 */
	step = (uint16_t)((UINT32_C(0x10000) / n + 1) >> 1);
	t = 0;
	for (;;) {
		y = spline_eval_fx(cy, 4, t);
		x = spline_eval_fx(cx, 4, t);
		plot_to(x, y, pen);
		pen = -1;
		t = (uint16_t)(t + step);
		if ((int16_t)t < 0)
			break;
	}
	y = spline_eval_fx(cy, 4, 0x8000);
	x = spline_eval_fx(cx, 4, 0x8000);
	plot_to(x, y, pen);
}

/*
 * 0x09ebc
 *
 * Per-axis coefficients of the window `p[0..4]`; returns |p1-p2|/64, the step hint.
 */
int32_t
spline_coeffs(int32_t *c, uint32_t c_len, const int32_t *p, uint32_t p_len)
{
	int32_t d1, d2, d3, diff, a;

	d1 = p[1] - p[0];
	d2 = p[2] - p[0];
	d3 = p[3] - p[0];
	c[0] = (d1 * 3 - d2 * 3 + d3) * 4;
	c[1] = (d2 * 4 - d1 * 5 - d3) * 2;
	c[2] = d2;
	c[3] = p[1];
	diff = d1 - d2;
	a = diff < 0 ? d2 - d1 : diff;
	return a / 64;
}

/*
 * 0x09fc4
 *
 * Horner evaluation of `c` at `t` (16.16), with a rounded sign-magnitude multiply.
 */
int32_t
spline_eval_fx(const int32_t *c, uint32_t c_len, uint16_t t)
{
	uint32_t tt = t, m, r;
	int32_t v, ci;
	bool neg;
	uint16_t k;

	v = c[0];
	for (k = 1; k < 4; k++) {
		ci = c[k];
		neg = v < 0;
		m = v < 0 ? (uint32_t)0 - (uint32_t)v : (uint32_t)v;
		r = (m >> 16) * tt + (((m & 0xffff) * tt + 0x8000) >> 16);
		v = neg ? -(int32_t)r : (int32_t)r;
		v = v + ci;
	}
	return v;
}

/* =====================================================================
 * Resets
 * ===================================================================== */

/* 0x102ae */
void
plot_soft_reset(int16_t keep_term)
{
	cmd_nop_A();
	reset_line_type();
	if (keep_term == 0)
		init_terminators();
	clip_reset();
}

/* 0x110ba: empty the clip polygon stack (top of work-buffer region 1, growing down). */
void
clip_reset(void)
{
	uint32_t sp = wb_off(g.workbuf_ptrs[2], -4);

	wb_wr32(sp, 0); /* polygon count */
	plot.clip_sp = wb_off(sp, -4);
	plot.clip_top = plot.clip_sp;
	clip_begin();
}

/* 0x11102 */
void
clip_begin(void)
{
	plot.clip_limit = g.workbuf_ptrs[1];
	wb_wr32(plot.clip_limit, 0);
}

/* 0x1112c: `> x1,y1,...` adds a clip polygon; no parameters clears them all. */
void
cmd_clip(void)
{
	uint32_t cnt_at, count;
	int32_t polys, n, x, y;

	if (end_of_params() != 0) {
		clip_reset();
		return;
	}
	clip_begin();
	cnt_at = wb_off(g.workbuf_ptrs[2], -4);
	polys = wb_rd32(cnt_at);
	wb_wr32(cnt_at, polys + 1);
	count = plot.clip_sp;
	wb_wr32(count, 0);
	plot.clip_sp = wb_off(plot.clip_sp, -4);
	while (end_of_params() == 0) {
		if (plot.clip_sp <= plot.clip_limit)
			break;
		x = 0;
		y = 0;
		read_point(&x, &y);
		n = wb_rd32(count);
		wb_wr32(count, n + 1);
		wb_wr32(plot.clip_sp, x);
		plot.clip_sp = wb_off(plot.clip_sp, -4);
		wb_wr32(plot.clip_sp, y);
		plot.clip_sp = wb_off(plot.clip_sp, -4);
	}
	plot.clip_sp = wb_off(plot.clip_sp, -4);
}

/*
 * 0x11d50: angle as number*100 + first two fraction digits. Leaves the combined fraction
 * in `num_frac1`, as the firmware does.
 */
int32_t
read_angle(void)
{
	int32_t v;

	v = read_number() * 100;
	g.num_frac1 = (int16_t)(g.num_frac1 * 10 + g.num_frac2);
	if (v < 0)
		g.num_frac1 = (int16_t)-g.num_frac1;
	return v + (int32_t)g.num_frac1;
}

/* 0x131f2 */
void
set_lower_left(int32_t x, int32_t y)
{
	g.win_ll_x = x;
	g.win_ll_y = y;
	update_window();
}

/* 0x1321e */
int16_t
set_upper_right(int32_t x, int32_t y)
{
	g.win_ur_x = x;
	g.win_ur_y = y;
	update_window();
	g.ur_set = 1;
	return 1;
}

/* 0x13a8c */
void
reset_line_type(void)
{
	g.line_pitch_arg = 2000;
	g.line_type_arg = 0;
	set_line_type(0, 2000);
}

/* =====================================================================
 * Line commands
 * ===================================================================== */

/* 0x13ada */
void
plot_abs(int16_t pen)
{
	int32_t x = 0, y = 0;

	read_point(&x, &y);
	plot_to(x, y, pen);
}

/* 0x13b16 */
void
plot_rel(int16_t pen)
{
	int32_t x = 0, y = 0;

	read_point(&x, &y);
	x = x + g.cur_x;
	y = y + g.cur_y;
	plot_to(x, y, pen);
}

/* 0x13b7e: `B l` line pitch, `BS` (no-op), `BZ` Bezier. */
void
cmd_B(void)
{
	int32_t pitch;
	int16_t t;

	if (rx_peek() == 'S') {
		rx_getc();
		hook_B();
	} else if (rx_peek() == 'Z') {
		rx_getc();
		cmd_BZ();
	} else {
		pitch = read_coord();
		g.line_pitch_arg = pitch;
		t = g.line_type_arg;
		set_line_type(t, pitch);
	}
}

/* 0x13bca: `D x1,y1,...` */
void
cmd_D(void)
{
	while (end_of_params() == 0)
		plot_abs(1);
}

/* 0x13be8: `E dx1,dy1,...` */
void
cmd_E(void)
{
	while (end_of_params() == 0)
		plot_rel(1);
}

/* 0x13c22: `H` home: undo the accumulated chart feed. */
void
cmd_H(void)
{
	int32_t f;

	hook_nop();
	motion_flush();
	f = -g.feed_total;
	motion_line_wait(f, 0, 0);
	wait_motion_done();
	sync_device_pos();
}

/* 0x13c58: `J n` pen select, ignored. */
void
cmd_J(void)
{
	read_int();
}

/* 0x13c68: `L p` | `L 100,n,a,b[,c]` */
void
cmd_L(void)
{
	int32_t p, v;
	int16_t n;

	p = read_int();
	if (p != 100) {
		g.line_type_arg = (int16_t)p;
		set_line_type(g.line_type_arg, g.line_pitch_arg);
		return;
	}
	g.user_lt_n = (int16_t)read_int();
	if (g.user_lt_n > 3 || g.user_lt_n <= 0)
		return;
	v = read_coord();
	if (v <= 0)
		return;
	g.user_lt_a = v;
	v = read_coord();
	if (v <= 0)
		return;
	g.user_lt_b = v;
	if (g.user_lt_n > 1) {
		v = read_coord();
		if (v < 1)
			return;
		g.user_lt_c = v;
	}
	g.line_type = 100;
	g.line_type_arg = 100;
	n = g.user_lt_n;
	set_user_line_type(n);
}

/* 0x13d3e: `M x,y` */
void
cmd_M(void)
{
	plot_abs(0);
}

/* 0x13d50: `O dx,dy` */
void
cmd_O(void)
{
	plot_rel(0);
}

/* =====================================================================
 * Axis 'X'
 * ===================================================================== */

/* 0x13d62: relative pen-down step `d` along and `t` across the axis. */
void
axis_draw_rel(int32_t d, int32_t t)
{
	int32_t dx, dy, x, y;

	if (g.axis_type == 0 || g.axis_type == 2) {
		dx = t;
		dy = d;
	} else {
		dx = d;
		dy = t;
	}
	x = dx + g.cur_x;
	y = dy + g.cur_y;
	plot_solid(x, y, 1);
}

/* 0x13dc2: tick position computed from the start: (x0,y0) + q*(r-n) along the axis. */
void
axis_tick_exact(int32_t x0, int32_t y0, int32_t q, int16_t n, int16_t r)
{
	double s;
	int32_t x = x0, y = y0;

	s = (double)(int16_t)(r - n) * (double)q / (double)r;
	if (g.axis_type == 0 || g.axis_type == 2)
		y = y + dtol(s);
	else
		x = x + dtol(s);
	plot_solid(x, y, 1);
}

/* 0x13eb4: `X p,q,r[,t1,t2]` axis with r intervals of q and r+1 ticks. */
void
cmd_X(void)
{
	int32_t x0, y0, q, t1, t2, back;
	int16_t r, n;

	x0 = g.cur_x;
	y0 = g.cur_y;
	g.axis_type = (int16_t)read_int();
	q = read_coord();
	r = (int16_t)read_int();
	if (r == 0)
		return;
	/* The firmware computes q / r here and never uses the result. */
	t2 = 200;
	t1 = 200;
	if (end_of_params() == 0)
		t1 = read_coord();
	if (end_of_params() == 0)
		t2 = read_coord();
	back = -t1 - t2;
	n = r;
	for (;;) {
		axis_draw_rel(0, t1);
		axis_draw_rel(0, back);
		axis_draw_rel(0, t2);
		n = (int16_t)(n - 1);
		if (n < 0)
			break;
		if (g.axis_type >= 2)
			axis_tick_exact(x0, y0, q, n, r);
		else
			axis_draw_rel(q, 0);
	}
}

/* 0x13ffa */
void
cmd_set_origin(void)
{
	set_origin_here();
}

/* =====================================================================
 * Window, offset, factor
 * ===================================================================== */

/* 0x1777c: `Z x,y` */
void
cmd_upper_right(void)
{
	int32_t x = 0, y = 0;

	read_point(&x, &y);
	set_upper_right(x, y);
}

/* 0x177da: `\ x,y` */
void
cmd_lower_left(void)
{
	int32_t x = 0, y = 0;

	read_point(&x, &y);
	set_lower_left(x, y);
}

/* 0x17838: `^ x,y` offset; the physical pen position is kept. */
void
cmd_offset(void)
{
	int32_t x = 0, y = 0;

	read_point(&x, &y);
	g.dev_x = g.dev_x + (g.offset_x - x);
	g.dev_y = g.dev_y + (g.offset_y - y);
	g.offset_x = x;
	g.offset_y = y;
	sync_user_pos();
}

/*
 * 0x1919a
 *
 * Accepted only if all are non-zero, |p/r|,|q/r| < 9 and |r/p|,|r/q| <= 4096. The
 * `factor_unity` bits flag an axis whose factor is *not* 1 (0x5555 x, 0xaaaa y); the
 * firmware computes them twice.
 */
void
set_factor(int32_t p, int32_t q, int32_t r)
{
	int16_t k;

	if (r == 0 || p == 0 || q == 0)
		return;
	if (wabs32(div_l(p, r)) >= 9 || wabs32(div_l(q, r)) >= 9)
		return;
	if (wabs32(div_l(r, p)) > 0x1000 || wabs32(div_l(r, q)) > 0x1000)
		return;
	g.factor_p = p;
	g.factor_q = q;
	g.factor_r = r;
	for (k = 0; k < 2; k++) {
		g.factor_unity = (double)p / (double)r == 1.0 ? 0 : 0x5555;
		if ((double)q / (double)r != 1.0)
			g.factor_unity = (int16_t)((uint16_t)g.factor_unity | 0xaaaau);
	}
	sync_user_pos();
}

/*
 * 0x19444: window corners -> clip box; a reversed corner sets `orient_flags` bit 6 (for
 * either axis, as in the firmware).
 */
void
update_window(void)
{
	g.orient_flags = 0;
	if (g.win_ll_x < g.win_ur_x) {
		g.clip_xmin = g.win_ll_x;
		g.clip_xmax = g.win_ur_x;
	} else {
		g.clip_xmin = g.win_ur_x;
		g.clip_xmax = g.win_ll_x;
		g.orient_flags |= 0x40;
	}
	if (g.win_ll_y < g.win_ur_y) {
		g.clip_ymin = g.win_ll_y;
		g.clip_ymax = g.win_ur_y;
	} else {
		g.clip_ymin = g.win_ur_y;
		g.clip_ymax = g.win_ll_y;
		g.orient_flags |= 0x40;
	}
	sync_user_pos();
}

/* =====================================================================
 * Plot pipeline
 * ===================================================================== */

/* 0x1db80: plot entry point: line type -> clip polygons -> transform -> device. */
void
plot_to(int32_t x, int32_t y, int16_t pen)
{
	plot_linetype(x, y, pen);
}

/* 0x1dba8 */
void
set_line_type_raw(int16_t lt)
{
	g.line_type = lt;
}

/*
 * 0x1dbc0
 *
 * Accepts types -8..9 (the firmware's compare excludes -9); a non-zero pitch is stored as
 * its absolute value. The dash state restarts in any case, except for type 100.
 */
void
set_line_type(int16_t type_, int32_t pitch)
{
	if (type_ == 100)
		return;
	if (type_ > -9 && type_ <= 9) {
		g.line_type = type_;
		if (pitch != 0)
			g.line_pitch = wabs32(pitch);
	}
	dash_restart();
}

/* 0x1dc18 */
void
dash_restart(void)
{
	int16_t lt = g.line_type;

	if (lt != 0 && lt != 9) {
		if (lt == 100) {
			user_dash_restart();
			user_dash_next();
		} else {
			dash_select_pattern();
			dash_next_element();
		}
	}
}

/* 0x1dc5e */
void
dash_next(void)
{
	int16_t lt = g.line_type;

	if (lt != 0 && lt != 9) {
		if (lt == 100)
			user_dash_next();
		else
			dash_next_element();
	}
}

/* 0x1dc9e: point the dash state at the start of pattern |line_type|. */
static void
dash_select_pattern(void)
{
	uint16_t n;

	n = g.line_type < 0 ? (uint16_t)-(int32_t)g.line_type : (uint16_t)g.line_type;
	if (n == 0 || n == 9)
		return;
	if (n == 10) {
		plot.dash_pat = 10;
		plot.dash_period_left = plot.pattern10_period;
	} else {
		/*
		 * TODO: only 1..8 are reachable (`set_line_type` limits the type); other values
		 * would make the firmware read RAM past the pattern table. Wrapped into 1..8 here.
		 */
		n = (uint16_t)(((n - 1) & 7) + 1);
		plot.dash_pat = n;
		plot.dash_period_left = (int32_t)plot.line_periods[n - 1];
	}
	plot.dash_idx = 0;
	plot.dash_pitch_left = g.line_pitch;
}

/* Word at the dash pattern pointer (0xffff past the end of a slot). */
static uint16_t
dash_word(void)
{
	uint32_t i = plot.dash_idx, k;

	if (plot.dash_pat == 10) {
		if (i < sizeof plot.pattern10 / sizeof plot.pattern10[0])
			return plot.pattern10[i];
		return 0xffff;
	}
	k = (uint32_t)plot.dash_pat - 1;
	if (k < 8 && i < PATTERN_WORDS)
		return plot.line_patterns[k][i];
	return 0xffff;
}

/*
 * 0x1dd5a
 *
 * Next pattern element; its length is scaled so that the whole period spreads exactly
 * over `line_pitch` (remaining length x remaining pitch / remaining period).
 */
void
dash_next_element(void)
{
	uint16_t elem, w;
	int32_t len, pitch, period;

	for (;;) {
		w = dash_word();
		if (w != 0xffff) {
			plot.dash_idx++;
			elem = w;
			break;
		}
		dash_select_pattern();
	}
	plot.dash_elem = elem;
	len = (int32_t)(elem & 0x7fff);
	pitch = plot.dash_pitch_left;
	period = plot.dash_period_left;
	plot.dash_len = muldiv(len, pitch, period);
	plot.dash_period_left = plot.dash_period_left - len;
	plot.dash_pitch_left = plot.dash_pitch_left - plot.dash_len;
}

/* 0x1de20 */
static void
user_dash_restart(void)
{
	plot.user_dash_count = (int16_t)(g.user_lt_n * 2);
	plot.user_dash_idx = 0;
}

/* 0x1de48 */
static void
user_dash_next(void)
{
	uint32_t v;

	if (plot.user_dash_count == 0)
		user_dash_restart();
	plot.user_dash_count = (int16_t)(plot.user_dash_count - 1);
	v = plot.user_dash_idx < 6 ? plot.user_lt[plot.user_dash_idx] : 0;
	plot.dash_elem = (uint16_t)(v >> 16);
	plot.dash_len = (int32_t)(v & 0x7fffffffUL);
	plot.user_dash_idx++;
}

/* 0x1deb6: length of the segment from the current point (also stored with its vector). */
int32_t
seg_length(int32_t x, int32_t y)
{
	int32_t dx, dy, len;

	dx = x - g.cur_x;
	dy = y - g.cur_y;
	len = hypot_l(dx, dy);
	if (len == 0) {
		plot.seg_len = 0;
	} else {
		plot.seg_dx = dx;
		plot.seg_dy = dy;
		plot.seg_len = len;
	}
	return plot.seg_len;
}

/*
 * 0x1df5e
 *
 * Line-type stage. Pen up restarts the pattern. Type 9 draws dots at the vertices
 * (pen 0x20 at the start). Other types split the segment into dashes; a negative type
 * fits a whole number of periods into the segment, starting with half a first dash.
 */
void
plot_linetype(int32_t x, int32_t y, int16_t pen)
{
	int32_t len, cx, cy, x0, y0, saved_pitch, seg, n, pos, sdx, sdy, sl, px, py;
	int16_t lt, p;

	if (g.linetype_hold == 0) {
		plot.lt_target_x = x;
		plot.lt_target_y = y;
	}
	if (pen == 0) {
		dash_restart();
		plot_raw(x, y, 0);
		return;
	}
	len = seg_length(x, y);
	lt = g.line_type;
	if (lt == 0) {
		plot_raw(x, y, pen);
	} else if (lt == 9) {
		cx = g.cur_x;
		cy = g.cur_y;
		plot_raw(cx, cy, 0x20);
		plot_raw(x, y, 0);
		plot_raw(x, y, pen);
	} else if (len == 0) {
		p = (plot.dash_elem & 0x8000) != 0 ? pen : 0;
		plot_raw(x, y, p);
	} else {
		plot.dashing = 1;
		x0 = g.cur_x;
		y0 = g.cur_y;
		saved_pitch = g.line_pitch;
		if (g.line_type < 0) {
			seg = plot.seg_len;
			n = div_l(seg, g.line_pitch);
			if (rem_l(seg, g.line_pitch) != 0)
				n = n + 1;
			g.line_pitch = div_l(seg, n);
			dash_restart();
			plot.dash_len /= 2;
		}
		pos = plot.dash_len;
		while (pos < plot.seg_len) {
			p = (plot.dash_elem & 0x8000) != 0 ? pen : 0;
			sdx = plot.seg_dx;
			sdy = plot.seg_dy;
			sl = plot.seg_len;
			py = y0 + muldiv(sdy, pos, sl);
			px = x0 + muldiv(sdx, pos, sl);
			plot_raw(px, py, p);
			dash_next();
			pos = pos + plot.dash_len;
		}
		plot.dash_len = pos - plot.seg_len;
		g.line_pitch = saved_pitch;
		if ((plot.dash_elem & 0x8000) != 0) {
			plot_raw(x, y, pen);
		} else {
			plot_raw(x, y, 0);
			if (g.line_type == -1 && pen != 0)
				plot_raw(x, y, pen);
		}
		plot.dashing = 0;
	}
}

/*
 * 0x1e23e
 *
 * User -> device: factor (axes flagged in `factor_unity`), rotation, orientation (swap
 * unless 0x60, bit 6 mirrors x, bit 5 mirrors y), then Cohen-Sutherland clipping against
 * the window and `plot_device`. When the start was outside, a pen-up move to the entry
 * point is emitted first.
 */
void
plot_transform(int32_t x, int32_t y, int16_t pen)
{
	int32_t prev[2], pt[2], t;
	int16_t of, c0, c1;

	if ((g.factor_unity & 1) != 0)
		x = muldiv(x, g.factor_p, g.factor_r);
	if ((g.factor_unity & 2) != 0)
		y = muldiv(y, g.factor_q, g.factor_r);
	if (g.rot_enabled != 0)
		rotate_point(&x, &y);
	of = g.orient_flags;
	if (of != 0) {
		if (of != 0x60) {
			t = x;
			x = y;
			y = t;
		}
		if ((of & 0x40) != 0)
			x = g.hw_max_x - x;
		if ((of & 0x20) != 0)
			y = g.hw_max_y - y;
	}
	prev[0] = g.dev_x;
	prev[1] = g.dev_y;
	g.dev_x = x;
	g.dev_y = y;
	c0 = g.cur_outcode;
	pt[0] = x;
	pt[1] = y;
	c1 = window_outcode(pt);
	g.cur_outcode = c1;
	if (c0 != 0 || c1 != 0) {
		if ((c0 & c1) != 0)
			return; /* nop_1e792 */
		if (c0 != 0) {
			switch (c0 & 3) {
			case 1:
				prev[1] = clip_isect_xmax(prev[0], prev[1], x, y);
				prev[0] = g.clip_xmax;
				c0 = window_outcode(prev);
				break;
			case 2:
				prev[1] = clip_isect_xmin(prev[0], prev[1], x, y);
				prev[0] = g.clip_xmin;
				c0 = window_outcode(prev);
				break;
			default:
				break;
			}
			switch (c0 & 0xc) {
			case 4:
				prev[0] = clip_isect_ymax(prev[0], prev[1], x, y);
				prev[1] = g.clip_ymax;
				c0 = window_outcode(prev);
				break;
			case 8:
				prev[0] = clip_isect_ymin(prev[0], prev[1], x, y);
				prev[1] = g.clip_ymin;
				c0 = window_outcode(prev);
				break;
			default:
				break;
			}
			if (c0 == 0)
				plot_device(prev[0], prev[1], 0);
		}
		if (c0 != 0 || c1 != 0) {
			if ((c0 & c1) != 0)
				return;
			switch (c1 & 3) {
			case 1:
				y = clip_isect_xmax(x, y, prev[0], prev[1]);
				x = g.clip_xmax;
				pt[0] = x;
				pt[1] = y;
				c1 = window_outcode(pt);
				break;
			case 2:
				y = clip_isect_xmin(x, y, prev[0], prev[1]);
				x = g.clip_xmin;
				pt[0] = x;
				pt[1] = y;
				c1 = window_outcode(pt);
				break;
			default:
				break;
			}
			switch (c1 & 0xc) {
			case 4:
				x = clip_isect_ymax(x, y, prev[0], prev[1]);
				y = g.clip_ymax;
				pt[0] = x;
				pt[1] = y;
				c1 = window_outcode(pt);
				break;
			case 8:
				x = clip_isect_ymin(x, y, prev[0], prev[1]);
				y = g.clip_ymin;
				pt[0] = x;
				pt[1] = y;
				c1 = window_outcode(pt);
				break;
			default:
				break;
			}
			if ((c0 & c1) != 0)
				return;
		}
	}
	plot_device(x, y, pen);
}

/*
 * 0x1e7a8
 *
 * Outcode 1: x > xmax, 2: x < xmin, 4: y > ymax, 8: y < ymin. Until `Z` is given
 * (`ur_set`), the roll-feed axis is unbounded (x in portrait, y in landscape).
 */
int16_t
window_outcode(const int32_t *pt)
{
	uint16_t code;

	if (pt[0] > g.clip_xmax)
		code = 1;
	else if (pt[0] < g.clip_xmin)
		code = 2;
	else
		code = 0;
	if (pt[1] > g.clip_ymax)
		code |= 4;
	else if (pt[1] < g.clip_ymin)
		code |= 8;
	if (g.ur_set == 0)
		code &= g.landscape == 0 ? 0xfffe : 0xfffb;
	return (int16_t)code;
}

/* 0x1e86a: rotate about (`rot_cx`,`rot_cy`) by the stored float sin/cos. */
void
rotate_point(int32_t *x, int32_t *y)
{
	double dx, dy, s, c;

	dx = (double)(int32_t)(*x - g.rot_cx);
	dy = (double)(int32_t)(*y - g.rot_cy);
	s = (double)g.rot_sin;
	c = (double)g.rot_cos;
	*x = dtol(c * dx - s * dy) + g.rot_cx;
	*y = dtol(s * dx + c * dy) + g.rot_cy;
}

/* 0x1e9a6: y where (x1,y1)->(x2,y2) meets x = clip_xmax. */
int32_t
clip_isect_xmax(int32_t x1, int32_t y1, int32_t x2, int32_t y2)
{
	int32_t e;

	if (x2 == x1)
		return y1;
	e = g.clip_xmax;
	return muldiv(y2 - y1, e - x1, x2 - x1) + y1;
}

/* 0x1e9fc: y where the segment meets x = clip_xmin. */
int32_t
clip_isect_xmin(int32_t x1, int32_t y1, int32_t x2, int32_t y2)
{
	int32_t e;

	if (x2 == x1)
		return y1;
	e = g.clip_xmin;
	return muldiv(y2 - y1, e - x1, x2 - x1) + y1;
}

/* 0x1ea52: x where the segment meets y = clip_ymax. */
int32_t
clip_isect_ymax(int32_t x1, int32_t y1, int32_t x2, int32_t y2)
{
	int32_t e;

	if (y2 == y1)
		return x1;
	e = g.clip_ymax;
	return muldiv(x2 - x1, e - y1, y2 - y1) + x1;
}

/* 0x1eaa8: x where the segment meets y = clip_ymin. */
int32_t
clip_isect_ymin(int32_t x1, int32_t y1, int32_t x2, int32_t y2)
{
	int32_t e;

	if (y2 == y1)
		return x1;
	e = g.clip_ymin;
	return muldiv(x2 - x1, e - y1, y2 - y1) + x1;
}

/* 0x1eafe: plot without line type (updates the segment vector first). */
void
plot_solid(int32_t x, int32_t y, int16_t pen)
{
	seg_length(x, y);
	plot_raw(x, y, pen);
}

/* 0x1eb2c */
void
plot_raw(int32_t x, int32_t y, int16_t pen)
{
	set_pos_and_plot(x, y, pen);
}

/* 0x1eb52 */
void
set_pos_and_plot(int32_t x, int32_t y, int16_t pen)
{
	g.cur_x = x;
	g.cur_y = y;
	plot_clip_poly(x, y, pen);
}

/*
 * 0x1eb88
 *
 * Clip-polygon stage: a pen-down segment is cut at every polygon edge crossing and the
 * pieces alternate pen up/down (even-odd), starting up if the touch count is odd.
 */
void
plot_clip_poly(int32_t x, int32_t y, int16_t pen)
{
	uint32_t end4, i;
	int16_t n, touch, flags, p, k;
	int32_t hits[64], px, py, hx, hy;

	plot.clip_end_x = x;
	plot.clip_end_y = y;
	if (pen != 0) {
		/* 0xffb11c: pointer to the polygon count (end of work-buffer region 2, minus 4). */
		end4 = wb_off(g.workbuf_ptrs[3], -4);
		if (plot.clip_sp < wb_off(end4, -0x10)) {
			n = 0;
			touch = 0;
			flags = 0;
			/* A copy: the loop below plots, which may re-enter this stage. */
			memcpy(hits, plot.clip_hits, sizeof hits);
			px = g.clip_prev_x;
			py = g.clip_prev_y;
			clip_segment_hits((int32_t)end4, hits, 64, px, py, x, y, &n, &touch,
			    &flags);
			if (n != 0) {
				n = (int16_t)(n + 1);
				clip_sort_hits((uint8_t)flags, (int32_t)n, hits, 64);
				memcpy(plot.clip_hits, hits, sizeof hits);
				p = (touch & 1) != 0 ? 0 : 1;
				hx = x;
				hy = y;
				k = 1;
				i = 0;
				while (k <= n && i + 1 < 64) {
					hx = hits[i];
					hy = hits[i + 1];
					i += 2;
					plot_transform(hx, hy, p);
					if (hx == plot.clip_end_x && hy == plot.clip_end_y)
						break;
					p ^= 1;
					k++;
				}
				g.clip_prev_x = hx;
				g.clip_prev_y = hy;
				return;
			}
			memcpy(plot.clip_hits, hits, sizeof hits);
			if ((touch & 1) != 0)
				pen = 0;
		}
	}
	g.clip_prev_x = x;
	g.clip_prev_y = y;
	plot_transform(x, y, pen);
}

/* =====================================================================
 * Line patterns
 * ===================================================================== */

/* 0x2032e: user line type 100: [a down, b up] (+ [c down, b up] for n >= 2, twice for 3). */
void
set_user_line_type(int16_t n)
{
	int32_t a = g.user_lt_a, b = g.user_lt_b, c = g.user_lt_c;

	plot.user_lt[0] = (uint32_t)a | 0x80000000UL;
	plot.user_lt[1] = (uint32_t)b;
	g.line_pitch = a + b;
	if (n != 1) {
		plot.user_lt[2] = (uint32_t)c | 0x80000000UL;
		plot.user_lt[3] = (uint32_t)b;
		g.line_pitch = g.line_pitch + c + b;
		if (n != 2) {
			plot.user_lt[4] = (uint32_t)c | 0x80000000UL;
			plot.user_lt[5] = (uint32_t)b;
			g.line_pitch = g.line_pitch + c + b;
		}
	}
	dash_restart();
}

/*
 * 0x20478
 *
 * `n` = 0 reloads all 8 ROM patterns into RAM.
 */
void
load_line_patterns(int16_t n)
{
	int16_t k;

	if (n == 0) {
		for (k = 0; k < 8; k++)
			load_line_pattern(0, k, NULL, 0);
	} else {
		/*
		 * TODO: for n != 0 the firmware calls load_line_pattern(n-1, E0-1, ER1) with two
		 * more register arguments (slot+1 in E0, a source pointer in ER1) that this stub's
		 * signature does not carry. The only caller (`plot_state_reset`) passes n = 0, so
		 * the path is unreachable in 2.30; nothing is done here.
		 */
	}
}

/*
 * 0x204ce
 *
 * Loads pattern `slot` (0..7 = line types 1..8) into RAM: from ROM (set A, or set B if
 * `kana_enabled`) when `idx` = 0, else from `src` (big-endian u16 words). Lengths
 * alternate pen down/up starting with down; the period is stored alongside.
 */
static void
load_line_pattern(int16_t idx, int16_t slot, const uint8_t *src, uint32_t src_len)
{
	const uint8_t *data;
	uint32_t len, off, base, j;
	int16_t k, sum;
	uint16_t pen, w;

	if (idx == 0) {
		if (g.kana_enabled == 0)
			base = 0;
		else
			base = LINETYPES_SET_B_ADDR - LINETYPES_ADDR;
		off = base;
		k = slot;
		data = rom_linetypes;
		len = ROM_LEN(linetypes);
		/* Each ROM pattern is preceded by 0xffff: skip slot+1 markers. */
		while (k >= 0) {
			while (word_at(data, len, off) != 0xffff)
				off += 2;
			off += 2;
			k--;
		}
	} else {
		data = src;
		len = src_len;
		off = 0;
	}
	if (slot < 0 || slot >= 8) {
		/* TODO: the firmware would write past the pattern table; not reachable. */
		return;
	}
	pen = 0;
	sum = 0;
	j = 0;
	for (;;) {
		w = word_at(data, len, off);
		if (w == 0xffff)
			break;
		pen ^= 0x8000;
		sum = (int16_t)(sum + (int16_t)(w & 0x7fff));
		if (j < PATTERN_WORDS)
			plot.line_patterns[slot][j] = (uint16_t)(pen | (w & 0x7fff));
		j++;
		off += 2;
	}
	plot.line_periods[slot] = sum;
	if (j < PATTERN_WORDS)
		plot.line_patterns[slot][j] = 0xffff;
}
