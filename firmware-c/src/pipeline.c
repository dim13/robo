/*
 * Device transform pipeline, machine clipping, segment queueing, distance correction, origins
 * (subsys_G.c; firmware/src/pipeline.rs).
 *
 * Units: "internal" = 0.005 mm (1 mm = 200). The motion planner and the motor position counters
 * use internal / 10 (0.05 mm per count).
 *
 * Logical -> device chain (`plot_device`): origin offsets, registration-area clip (when reg-marks
 * are active), registration transform + calibration offset, orientation, machine-limit clip,
 * feed tracking, distance correction, short-move merging (`queue_segment`), cutter-offset
 * compensation (`motion_emit`, see `cutoff.c`) and finally the motion planner.
 * The `xform_*` stages and `device_to_logical` run the other direction (device -> user).
 */
#include <math.h>
#include <string.h>

#include "cc100.h"

/* Motor current latch: two bits per axis (bits 3..2 = X, 1..0 = Y), 16-bit write. */
#define PORT_MOTOR_CURRENT	0x600010UL
/* TPU timer start register (bit 1 = X channel, bit 2 = Y channel): TPU_TSTR in state.h. */
/* X axis timer channel: control, counter (TPU_X_TCNT in state.h), compare (period). */
#define TPU_X_TCR		0xffff24UL
#define TPU_X_TGR		0xffff28UL
/* Y axis timer channel: control, counter (TPU_Y_TCNT in state.h), compare (period). */
#define TPU_Y_TCR		0xffff34UL
#define TPU_Y_TGR		0xffff38UL
/* Input port with the Y home sensor on bit 3 (1 = carriage at the home switch). */
#define PORT_HOME_SENSOR	0xffffb6UL
#define HOME_SENSOR_BIT		((uint8_t)(1 << 3))

/* `tool_state` bit: tool is down. */
#define TOOL_DOWN	0x20

/* Outcode bits of the Cohen-Sutherland clippers. */
#define OUT_XMAX	1
#define OUT_XMIN	2
#define OUT_YMAX	4
#define OUT_YMIN	8

/* Distance-correction reference lengths in internal units (ROM 0x28c78 / 0x28c80). */
#define DC_REF_X	40000.0
#define DC_REF_Y	30000.0

struct pipeline_state pipeline;

static void xform_call_long(xform_fn f, int32_t *x, int32_t *y) __attribute__((unused));
static void regmark_inverse(int32_t x, int32_t y, int32_t *rx, int32_t *ry);
static void regmark_clip_plot(int32_t x, int32_t y, int16_t pen);
static int16_t regmark_clip_segment(int32_t *p, const int32_t *q, int16_t pen, int16_t c);
static int16_t regmark_clip_x(int32_t *p, const int32_t *q, int32_t lim);
static int16_t regmark_clip_y(int32_t *p, const int32_t *q, int32_t lim);
static pt_t apply_origin_offsets(int32_t x, int32_t y, bool no_user_offset);
static pt_t apply_regmark_and_cal(pt_t p);
static void machine_clip_plot(int32_t x, int32_t y, int16_t pen);
static int16_t machine_clip_segment(int32_t *p, const int32_t *q, int16_t pen, int16_t c);
static void machine_origin_point(int32_t *p);
static void flush_deferred_inline(void);
static void motor_current_x_standby(void);
static void motor_current_y_standby(void);

void
pipeline_state_default(void)
{
	memset(&pipeline, 0, sizeof pipeline);
	pipeline.distcorr_skew = 0.0;
	pipeline.origin2_x = (int32_t)init_u32(0xffc2e4);
	pipeline.origin2_y = (int32_t)init_u32(0xffc2e8);
}

/* `|a - b|` as the firmware computes it (`ref - v`, negated when negative). */
static int32_t
abs_diff(int32_t r, int32_t v)
{
	int32_t d = r - v;

	if (d < 0)
		return v - r;
	return d;
}

/* 0x07984 */
void
set_area_extent(int32_t x, int32_t y)
{
	/* The firmware branches on `landscape` here, but both branches are identical. */
	pipeline.area_ext_x = pipeline.page_ext_x - x;
	pipeline.area_ext_y = pipeline.page_ext_y - y;
	if (pipeline.area_ext_x == 0)
		pipeline.area_ext_x = 1;
	if (pipeline.area_ext_y == 0)
		pipeline.area_ext_y = 1;
	origin_reset(1);
	g.orient_off_x = x;
	g.orient_off_y = y;
	sync_device_pos();
}

/* 0x0d4c8: pen-up move in millimetres (200 internal units per mm). */
void
move_mm(int32_t x_mm, int32_t y_mm)
{
	int32_t y = y_mm * 200;
	int32_t x = x_mm * 200;

	motion_line(x, y, 0);
}

/*
 * 0x0f096 (argument-less form). The firmware routine takes the axis tweaks and the
 * diagonal correction as arguments (see `distcorr_compute_args`); this form fetches
 * them from the EEPROM exactly as its only caller `load_axis_correction` (0x12040) does.
 */
void
distcorr_compute(void)
{
	int32_t tx, ty, diag;

	tx = (int32_t)(int8_t)eeprom_read_byte(0x300013);
	if (tx < -60)
		tx = -60;
	if (tx > 60)
		tx = 60;
	ty = (int32_t)(int8_t)eeprom_read_byte(0x300014);
	if (ty < -60)
		ty = -60;
	if (ty > 60)
		ty = 60;
	diag = (int32_t)eeprom_read_word(0x300016);
	distcorr_compute_args(tx, ty, diag);
}

/*
 * 0x0f096: build the distance-correction factors from the X/Y tweaks (EEPROM 0x13/0x14,
 * ±60) and the diagonal correction (EEPROM 0x16).
 *
 * The tweaks shorten the reference lengths 40000 (X) and 30000 (Y) by 20 units per step.
 * A non-zero diagonal value is the measured diagonal; the law of cosines then gives the
 * skew (cosine of the angle between the axes) and the Y length is scaled by its sine.
 */
void
distcorr_compute_args(int32_t tweak_x, int32_t tweak_y, int32_t diag)
{
	double a = DC_REF_X - (double)(tweak_x * 20);
	double b = DC_REF_Y - (double)(tweak_y * 20);
	double d, e, s, k, c;

	if (diag == 0)
		pipeline.distcorr_skew = 0.0;
	else {
		d = sqrt(a * a + b * b);
		e = (double)diag - d;
		s = a * a + b * b;
		k = (e * e - s) / (a * b * 2.0);
		pipeline.distcorr_skew = k;
		c = sqrt((1.0 - k) * (1.0 + k));
		b *= c;
	}
	g.distcorr_x = DC_REF_X / a;
	g.distcorr_y = DC_REF_Y / b;
}

/* 0x0f330: rescale the page size from the travel limits (unreferenced in 2.30). */
void
distcorr_apply_page(void)
{
	int32_t skew;

	g.page_length = dround((double)g.travel_max_x / g.distcorr_x);
	g.page_width = dround((double)g.travel_max_y / g.distcorr_y);
	g.page_length = dround((double)g.page_length / g.distcorr_inv_x);
	g.page_width = dround((double)g.page_width / g.distcorr_inv_y);
	skew = dround((double)g.page_width * pipeline.distcorr_skew);
	g.page_length = g.page_length + skew;
}

/*
 * 0x0f4b2: apply skew, axis correction and distance correction to a point
 * (used on the way to the motors).
 */
void
distcorr_to_user(int32_t *pt)
{
	int32_t skew = dround((double)pt[1] * pipeline.distcorr_skew);

	pt[0] = pt[0] - skew;
	pt[0] = dround((double)pt[0] * g.distcorr_inv_x);
	pt[1] = dround((double)pt[1] * g.distcorr_inv_y);
	pt[0] = dround((double)pt[0] * g.distcorr_x);
	pt[1] = dround((double)pt[1] * g.distcorr_y);
}

/* 0x0f61e: inverse of `distcorr_to_user`. */
void
distcorr_to_device(int32_t *pt)
{
	int32_t skew;

	pt[0] = dround((double)pt[0] / g.distcorr_x);
	pt[1] = dround((double)pt[1] / g.distcorr_y);
	pt[0] = dround((double)pt[0] / g.distcorr_inv_x);
	pt[1] = dround((double)pt[1] / g.distcorr_inv_y);
	skew = dround((double)pt[1] * pipeline.distcorr_skew);
	pt[0] = pt[0] + skew;
}

/* 0x14ef0: home the carriage (Y axis against the home switch) and reset the page. */
void
home_carriage(void)
{
	g.feed_total = 0;
	motion_flush();
	pen_return_to_saved();
	motion_drain();
	wait_motion_done();
	g.page_set = 0;
	g.ur_set = 0;
	g.regmark_scan_mode = 0;
	g.pending_up = 0;
	set_carriage_origin(0, 0);
	/* config bit 4 set: no homing */
	if ((g.config_byte & 0x10) == 0) {
		/* run -Y until the home sensor triggers */
		while ((rd8(PORT_HOME_SENSOR) & HOME_SENSOR_BIT) == 0)
			motor_run_continuous(1, 0, -10);
		motor_run_continuous(1, 0, 0);
		/* creep +Y until it releases */
		while ((rd8(PORT_HOME_SENSOR) & HOME_SENSOR_BIT) != 0)
			motor_run_continuous(1, 0, 1);
		motor_run_continuous(1, 0, 0);
		/* the switch sits 13.6 mm before the origin */
		set_carriage_origin(0, -2720);
	}
	g.page_length = 200000;
	g.page_width = 40000;
	page_limits_update();
	pen_reset();
	page_limits_apply(0);
	/* pen-down / pen-up speed 100 (the call also passes acceleration 3000 in er1) */
	motion_build_profile(0x00640064UL);
	device_plot_nocal(0, 0, 0);
	pen_return_to_saved();
	motion_drain();
	wait_motion_done();
	apply_pen_params();
	sync_device_pos();
}

/* 0x14ff4: round the page to 1 mm and derive the travel limits. */
void
page_limits_update(void)
{
	int32_t l = g.page_length / 20 * 20;
	int32_t w = g.page_width / 20 * 20;
	int32_t p[2], q[2];

	pipeline.area_ext_x = l;
	pipeline.area_ext_y = w;
	g.page_length = l;
	g.page_width = w;
	p[0] = g.page_length;
	p[1] = 0;
	q[0] = g.page_length;
	q[1] = g.page_width;
	distcorr_to_user(p);
	g.travel_max_x = p[0];
	distcorr_to_user(q);
	g.travel_max_y = q[1];
	regmark_clear_transform();
}

/* 0x150dc: copy the page size to the page and area extents (swapped in landscape). */
void
page_limits_apply(int16_t arg)
{
	pipeline.page_ext_x = g.page_length;
	pipeline.page_ext_y = g.page_width;
	pipeline.area_ext_x = g.page_length;
	pipeline.area_ext_y = g.page_width;
	if (g.landscape != 0) {
		/* swap by subtraction, as the firmware does */
		pipeline.page_ext_y = pipeline.page_ext_x - pipeline.page_ext_y;
		pipeline.page_ext_x = pipeline.page_ext_x - pipeline.page_ext_y;
		pipeline.page_ext_y = pipeline.page_ext_y + pipeline.page_ext_x;
		pipeline.area_ext_y = pipeline.area_ext_x - pipeline.area_ext_y;
		pipeline.area_ext_x = pipeline.area_ext_x - pipeline.area_ext_y;
		pipeline.area_ext_y = pipeline.area_ext_y + pipeline.area_ext_x;
	}
	origin_reset(arg);
}

/* 0x151be: reset plot state and origin; `arg` is passed to `plot_soft_reset` (keep_term). */
void
origin_reset(int16_t arg)
{
	pipeline.saved_area_x = pipeline.area_ext_x;
	pipeline.saved_area_y = pipeline.area_ext_y;
	pipeline.origin_reset_b = 0;
	pipeline.origin_reset_a = 0;
	clear_device_offsets();
	plot_state_reset();
	plot_soft_reset(arg);
	sync_device_pos();
}

/* 0x18236: clear the per-tool offset. */
int32_t
clear_tool_offset(void)
{
	g.home_off_x = 0;
	g.home_off_y = 0;
	return 0;
}

/* 0x1863e: undo the orientation flags (mirror, then swap). */
void
xform_orientation(double *x, double *y)
{
	int16_t f = g.orient_flags;
	double t;

	if ((f & 0x20) != 0)
		*y = (double)g.hw_max_y - *y;
	if ((f & 0x40) != 0)
		*x = (double)g.hw_max_x - *x;
	if (f != 0 && f != 0x60) {
		t = *x;
		*x = *y;
		*y = t;
	}
}

/* 0x186e6: rotation about (rot_cx, rot_cy) with the single-precision sin/cos of `/`. */
void
xform_rotate(double *x, double *y)
{
	double dx, dy, c, s;

	if (g.rot_enabled == 0)
		return;
	dx = *x - (double)g.rot_cx;
	dy = *y - (double)g.rot_cy;
	c = (double)g.rot_cos;
	s = (double)g.rot_sin;
	*x = (dx * c + dy * s) + (double)g.rot_cx;
	*y = (dy * c - dx * s) + (double)g.rot_cy;
}

/* 0x18864: undo the `&` factor: x = x / p * r, y = y / q * r. */
void
xform_factor(double *x, double *y)
{
	*x = *x / (double)g.factor_p * (double)g.factor_r;
	*y = *y / (double)g.factor_q * (double)g.factor_r;
}

/* 0x18930: record the pre-offset position, then remove the origin terms. */
void
xform_device_offset(double *x, double *y)
{
	/* 0x18918: empty hook */
	pipeline.pre_offset_x = (int32_t)*x;
	pipeline.pre_offset_y = (int32_t)*y;
	*x -= (double)pipeline.origin2_x;
	/* The firmware subtracts the X term (0xffc2e4) from Y as well. */
	*y -= (double)pipeline.origin2_x;
	*x -= (double)g.origin_x;
	*y -= (double)g.origin_y;
}

/* 0x189ea */
void
xform_device_offset_wrap(double *x, double *y)
{
	xform_device_offset(x, y);
}

/* 0x18a12: device offsets, then add the window origin. */
void
xform_window_origin(double *x, double *y)
{
	xform_device_offset_wrap(x, y);
	*x += (double)pipeline.win_origin_x;
	*y += (double)pipeline.win_origin_y;
}

/* 0x18a78: window origin, then remove the GP-GL `^` offset. */
void
xform_user_offset(double *x, double *y)
{
	xform_window_origin(x, y);
	*x -= (double)g.offset_x;
	*y -= (double)g.offset_y;
}

/* 0x18f86 (`xform_call_long`): run one stage on long coordinates. Unreferenced in 2.30. */
static void
xform_call_long(xform_fn f, int32_t *x, int32_t *y)
{
	double dx = (double)*x;
	double dy = (double)*y;

	f(&dx, &dy);
	*x = (int32_t)dx;
	*y = (int32_t)dy;
}

/*
 * 0x18ae0: turn the motor target back into the logical position (`rm_last_x/y`).
 * The firmware leaves no meaningful value in er0; this returns `rm_last_y`.
 */
int32_t
device_to_logical(void)
{
	int32_t m[2], t, rx, ry;

	if (g.regmark_scan_mode != 0) {
		g.cutoff_tip_x = g.motor_target_x - g.scan_off_x;
		g.cutoff_tip_y = g.motor_target_y - g.scan_off_y;
	} else if (g.cutoff_radius != 0) {
		g.cutoff_tip_x = g.motor_target_x - g.tool_off_x;
		g.cutoff_tip_y = g.motor_target_y - g.tool_off_y;
	} else {
		g.cutoff_tip_x = g.motor_target_x;
		g.cutoff_tip_y = g.motor_target_y;
	}
	g.move_last_x = g.cutoff_tip_x;
	pipeline.move_last2_x = g.cutoff_tip_x;
	g.move_last_y = g.cutoff_tip_y;
	pipeline.move_last2_y = g.cutoff_tip_y;
	g.mach_last_x = g.move_last_x;
	g.mach_last_y = g.move_last_y;
	m[0] = g.mach_last_x;
	m[1] = g.mach_last_y;
	distcorr_to_device(m);
	g.mach_last_x = m[0];
	g.mach_last_y = m[1];
	g.rm_last_x = m[0];
	g.rm_last_y = m[1];
	if (g.landscape != 0) {
		t = g.rm_last_y;
		g.rm_last_y = g.rm_last_x;
		g.rm_last_x = g.page_width - t;
	}
	pipeline.orient_pos_x = g.rm_last_x;
	pipeline.orient_pos_y = g.rm_last_y;
	g.rm_last_x = g.rm_last_x - g.orient_off_x;
	g.rm_last_y = g.rm_last_y - g.orient_off_y;
	g.dev_pos_x = g.rm_last_x;
	g.dev_pos_y = g.rm_last_y;
	g.rm_last_x = g.rm_last_x - g.regmark_off_x;
	g.rm_last_y = g.rm_last_y - g.regmark_off_y;
	if (g.regmark_active != 0) {
		regmark_inverse(g.rm_last_x, g.rm_last_y, &rx, &ry);
		g.rm_last_x = rx;
		g.rm_last_y = ry;
	}
	return g.rm_last_y;
}

/*
 * Inverse registration transform (rotation part `rm_xx`/`rm_yx`, then the optional scale),
 * inlined twice in the firmware (0x18ce4, 0x195ec). The result is returned in *rx, *ry.
 */
static void
regmark_inverse(int32_t x, int32_t y, int32_t *rx, int32_t *ry)
{
	double xf = (double)x;
	double yf = (double)y;
	int32_t ox = (int32_t)(xf * g.rm_xx + yf * g.rm_yx);
	int32_t oy = (int32_t)((double)(-x) * g.rm_yx + yf * g.rm_xx);

	if (g.rm_scale_on != 0) {
		ox = (int32_t)((double)ox / g.rm_sx);
		oy = (int32_t)((double)oy / g.rm_sy);
	}
	*rx = ox;
	*ry = oy;
}

/* 0x18e44: recompute the user position `cur_x/y` from the logical position `dev_x/y`. */
void
sync_user_pos(void)
{
	double x = (double)g.dev_x;
	double y = (double)g.dev_y;
	int32_t d[2], m[2];

	xform_orientation(&x, &y);
	xform_rotate(&x, &y);
	xform_factor(&x, &y);
	g.cur_x = (int32_t)x;
	g.cur_y = (int32_t)y;
	g.clip_prev_x = g.cur_x;
	g.clip_prev_y = g.cur_y;
	d[0] = g.dev_x;
	d[1] = g.dev_y;
	g.cur_outcode = window_outcode(d);
	m[0] = g.mach_last_x;
	m[1] = g.mach_last_y;
	g.mach_last_outcode = machine_outcode(m);
}

/* 0x18f0e: re-read the carriage position and update the logical and user positions. */
void
sync_device_pos(void)
{
	double x, y;

	pen_return_to_saved();
	device_to_logical();
	x = (double)g.rm_last_x;
	y = (double)g.rm_last_y;
	xform_user_offset(&x, &y);
	g.dev_x = (int32_t)x;
	g.dev_y = (int32_t)y;
	sync_user_pos();
}

/* 0x1900c: machine limits = page, window = area extent. */
void
window_reset(void)
{
	int32_t ax, ay;

	g.mach_xmin = 0;
	g.mach_ymin = 0;
	g.mach_xmax = g.page_length;
	g.mach_ymax = g.page_width;
	ax = pipeline.area_ext_x;
	ay = pipeline.area_ext_y;
	pipeline.win_origin_x = 0;
	g.win_ll_x = 0;
	pipeline.win_origin_y = 0;
	g.win_ll_y = 0;
	g.hw_max_x = ax;
	g.win_ur_x = ax;
	g.hw_max_y = ay;
	g.win_ur_y = ay;
	update_window();
}

/* 0x190bc: reset line type, factor, offsets, rotation and window. */
void
plot_state_reset(void)
{
	g.linetype_hold = 0;
	load_line_patterns(0);
	g.line_type = 0;
	g.cur_outcode = 0;
	g.mach_last_outcode = 0;
	g.orient_flags = 0;
	g.factor_unity = 0;
	g.factor_r = 1;
	g.factor_q = 1;
	g.factor_p = 1;
	g.regmark_off_y = 0;
	g.regmark_off_x = 0;
	g.orient_off_y = 0;
	g.orient_off_x = 0;
	g.offset_y = 0;
	g.offset_x = 0;
	g.rot_cos = 1.0f;
	g.rot_sin = 0.0f;
	g.rot_cy = 0;
	g.rot_cx = 0;
	window_reset();
	g.cur_y = 0;
	g.cur_x = 0;
	sync_device_pos();
}

/* 0x19518: logical position of the blade tip (`cutoff_tip_x/y`). The inputs are ignored. */
void
device_to_user_pos(int32_t *x, int32_t *y)
{
	int32_t p[2], t, rx, ry;

	p[0] = g.cutoff_tip_x;
	p[1] = g.cutoff_tip_y;
	distcorr_to_device(p);
	if (g.landscape != 0) {
		t = p[1];
		p[1] = p[0];
		p[0] = g.page_width - t;
	}
	p[0] = p[0] - g.orient_off_x;
	p[1] = p[1] - g.orient_off_y;
	p[0] = p[0] - g.regmark_off_x;
	p[1] = p[1] - g.regmark_off_y;
	if (g.regmark_active != 0) {
		regmark_inverse(p[0], p[1], &rx, &ry);
		p[0] = rx;
		p[1] = ry;
	}
	*x = p[0];
	*y = p[1];
}

/* 0x1c146: clip the segment rm_last -> (x,y) to the registration area, then `device_plot`. */
static void
regmark_clip_plot(int32_t x, int32_t y, int16_t pen)
{
	int32_t a[2], b[2];
	int16_t ca, cb;

	a[0] = g.rm_last_x;
	a[1] = g.rm_last_y;
	b[0] = x;
	b[1] = y;
	g.rm_last_x = x;
	g.rm_last_y = y;
	ca = g.rm_last_outcode;
	cb = regmark_area_outcode(b);
	g.rm_last_outcode = cb;
	if ((ca & cb) != 0)
		return;
	if (ca != 0)
		ca = regmark_clip_segment(a, b, 0, ca);
	if (ca != 0)
		return;
	if (cb != 0)
		cb = regmark_clip_segment(b, a, pen, cb);
	if (cb == 0) {
		/* b may have been clipped (and already plotted) above; the firmware plots it again */
		device_plot_noclip(b[0], b[1], pen);
	}
}

/* 0x1c2d6: move p onto the registration-area edge towards q; plot it if it lands inside. */
static int16_t
regmark_clip_segment(int32_t *p, const int32_t *q, int16_t pen, int16_t c)
{
	int32_t lim;

	if ((c & OUT_XMAX) != 0) {
		lim = g.rm_area_xmax;
		c = regmark_clip_x(p, q, lim);
	} else if ((c & OUT_XMIN) != 0) {
		lim = g.rm_area_xmin;
		c = regmark_clip_x(p, q, lim);
	}
	if ((c & OUT_YMAX) != 0) {
		lim = g.rm_area_ymax;
		c = regmark_clip_y(p, q, lim);
	} else if ((c & OUT_YMIN) != 0) {
		lim = g.rm_area_ymin;
		c = regmark_clip_y(p, q, lim);
	}
	if (c == 0)
		device_plot_noclip(p[0], p[1], pen);
	return c;
}

/* 0x1c39a */
static int16_t
regmark_clip_x(int32_t *p, const int32_t *q, int32_t lim)
{
	int32_t d;

	if (q[0] != p[0]) {
		d = muldiv(q[1] - p[1], lim - p[0], q[0] - p[0]);
		p[1] = p[1] + d;
	}
	p[0] = lim;
	return regmark_area_outcode(p);
}

/* 0x1c414 */
static int16_t
regmark_clip_y(int32_t *p, const int32_t *q, int32_t lim)
{
	int32_t d;

	if (q[1] != p[1]) {
		d = muldiv(q[0] - p[0], lim - p[1], q[1] - p[1]);
		p[0] = p[0] + d;
	}
	p[1] = lim;
	return regmark_area_outcode(p);
}

/* 0x1c492 */
void
device_plot_noclip(int32_t x, int32_t y, int16_t pen)
{
	device_plot(x, y, pen);
}

/* 0x1c4ba */
void
device_plot_origin(void)
{
	plot_device(0, 0, 0);
}

/* 0x1c4d4: like `plot_device` without the `^` offset and without area clipping. */
void
device_plot_raw(int32_t x, int32_t y, int16_t pen)
{
	pt_t p;
	int32_t o[2] = { 0, 0 };

	p = apply_origin_offsets(x, y, true);
	p = apply_regmark_and_cal(p);
	apply_orientation(p.x, p.y, o);
	machine_clip_plot(o[0], o[1], pen);
}

/* 0x1c572: logical point -> device. */
void
plot_device(int32_t x, int32_t y, int16_t pen)
{
	pt_t p = apply_origin_offsets(x, y, false);

	if (g.regmark_active != 0)
		regmark_clip_plot(p.x, p.y, pen);
	else {
		g.rm_last_x = p.x;
		g.rm_last_y = p.y;
		device_plot(p.x, p.y, pen);
	}
}

/* 0x1c608 */
void
device_plot(int32_t x, int32_t y, int16_t pen)
{
	pt_t p;
	int32_t o[2] = { 0, 0 };

	p.x = x;
	p.y = y;
	p = apply_regmark_and_cal(p);
	apply_orientation(p.x, p.y, o);
	machine_clip_plot(o[0], o[1], pen);
}

/* 0x1c678: device point without registration/calibration. */
void
device_plot_nocal(int32_t x, int32_t y, int16_t pen)
{
	int32_t o[2] = { 0, 0 };

	apply_orientation(x, y, o);
	machine_clip_plot(o[0], o[1], pen);
}

/* 0x1c824: add the `^` offset (unless `no_user_offset`), the origin and the second origin. */
static pt_t
apply_origin_offsets(int32_t x, int32_t y, bool no_user_offset)
{
	pt_t p;

	if (!no_user_offset) {
		x = x + g.offset_x;
		y = y + g.offset_y;
	}
	x = x + g.origin_x;
	y = y + g.origin_y;
	x = x + pipeline.origin2_x;
	y = y + pipeline.origin2_y;
	pipeline.pre_offset_x = x;
	pipeline.pre_offset_y = y;
	p.x = x;
	p.y = y;
	return p;
}

/* 0x1c918: registration transform (if active), then the calibration offset. */
static pt_t
apply_regmark_and_cal(pt_t p)
{
	int32_t x, y;

	if (g.regmark_active != 0) {
		x = p.x;
		y = p.y;
		regmark_transform(&p, x, y);
	}
	p.x = p.x + g.regmark_off_x;
	p.y = p.y + g.regmark_off_y;
	return p;
}

/* 0x1c9c0: add the orientation offset; in landscape (x, y) -> (y, page_width - x). */
void
apply_orientation(int32_t x, int32_t y, int32_t *out)
{
	int32_t a, b;

	g.dev_pos_x = x;
	g.dev_pos_y = y;
	a = x + g.orient_off_x;
	b = y + g.orient_off_y;
	pipeline.orient_pos_x = a;
	pipeline.orient_pos_y = b;
	if (g.landscape != 0) {
		/* x = W - x; y = x - y; x = x - y; y = y + x  ==>  (y, W - x) */
		a = g.page_width - a;
		b = a - b;
		a = a - b;
		b = b + a;
	}
	out[0] = a;
	out[1] = b;
}

/* 0x1caca: draw mach_last -> (x,y) clipped to the machine limits. */
static void
machine_clip_plot(int32_t x, int32_t y, int16_t pen)
{
	int32_t a[2], b[2];
	int16_t ca, cb;

	a[0] = g.mach_last_x;
	a[1] = g.mach_last_y;
	b[0] = x;
	b[1] = y;
	g.mach_last_x = x;
	g.mach_last_y = y;
	ca = g.mach_last_outcode;
	cb = machine_outcode(b);
	g.mach_last_outcode = cb;
	if ((ca & cb) != 0)
		return;	/* fully outside on one side */
	if (ca != 0) {
		/* re-enter: pen-up move to the entry point */
		ca = machine_clip_segment(a, b, 0, ca);
	}
	if (ca != 0)
		return;
	if (cb != 0)
		cb = machine_clip_segment(b, a, pen, cb);
	if (cb == 0) {
		/*
		 * When b was clipped it has already been queued by machine_clip_segment; the
		 * firmware queues the (clipped) point a second time.
		 */
		track_feed_min_and_queue(b[0], b[1], pen);
	}
}

/* 0x1cc6c: clip endpoint p towards q; queue it if it lands inside. */
static int16_t
machine_clip_segment(int32_t *p, const int32_t *q, int16_t pen, int16_t c)
{
	int32_t lim;

	if ((c & OUT_XMAX) != 0) {
		lim = g.mach_xmax;
		machine_clip_x(p, q, lim);
		c = machine_outcode(p);
	} else if ((c & OUT_XMIN) != 0) {
		lim = g.mach_xmin;
		machine_clip_x(p, q, lim);
		c = machine_outcode(p);
	}
	if ((c & OUT_YMAX) != 0) {
		lim = g.mach_ymax;
		machine_clip_y(p, q, lim);
		c = machine_outcode(p);
	} else if ((c & OUT_YMIN) != 0) {
		lim = g.mach_ymin;
		machine_clip_y(p, q, lim);
		c = machine_outcode(p);
	}
	if (c == 0)
		track_feed_min_and_queue(p[0], p[1], pen);
	return c;
}

/* 0x1cbc6 */
int16_t
machine_outcode(const int32_t *p)
{
	int16_t c;

	if (p[0] > g.mach_xmax)
		c = OUT_XMAX;
	else if (p[0] < g.mach_xmin)
		c = OUT_XMIN;
	else
		c = 0;
	if (p[1] > g.mach_ymax)
		c = (int16_t)(c | OUT_YMAX);
	else if (p[1] < g.mach_ymin)
		c = (int16_t)(c | OUT_YMIN);
	if (g.page_set == 0)
		c = (int16_t)(c & ~OUT_XMAX);	/* media may feed past the soft x limit */
	return c;
}

/* 0x1cd30: move p onto x = lim towards q (the firmware returns the new outcode). */
void
machine_clip_x(int32_t *p, const int32_t *q, int32_t lim)
{
	int32_t d;

	if (q[0] != p[0]) {
		d = muldiv(q[1] - p[1], lim - p[0], q[0] - p[0]);
		p[1] = p[1] + d;
	}
	p[0] = lim;
	machine_outcode(p);
}

/* 0x1cdaa: move p onto y = lim towards q (the firmware returns the new outcode). */
void
machine_clip_y(int32_t *p, const int32_t *q, int32_t lim)
{
	int32_t d;

	if (q[1] != p[1]) {
		d = muldiv(q[0] - p[0], lim - p[1], q[1] - p[1]);
		p[0] = p[0] + d;
	}
	p[1] = lim;
	machine_outcode(p);
}

/* 0x1ce28: track the minimum X of pen-down moves, then queue the point. */
void
track_feed_min_and_queue(int32_t x, int32_t y, int16_t pen)
{
	if (pen != 0 && x < g.feed_min_x)
		g.feed_min_x = x;
	queue_point(x, y, pen);
}

/* 0x1ce76: logical point -> motor coordinates (without clipping or queueing). */
void
user_to_motor_point(int32_t *x, int32_t *y)
{
	pt_t p;
	int32_t px, py, a, b, q[2];

	p.x = *x + g.origin_x + pipeline.origin2_x;
	p.y = *y + g.origin_y + pipeline.origin2_y;
	if (g.regmark_active != 0) {
		px = p.x;
		py = p.y;
		regmark_transform(&p, px, py);
	}
	a = p.x + g.regmark_off_x + g.orient_off_x;
	b = p.y + g.regmark_off_y + g.orient_off_y;
	if (g.landscape != 0) {
		a = g.page_width - a;
		b = a - b;
		a = a - b;
		b = b + a;
	}
	q[0] = a;
	q[1] = b;
	distcorr_to_user(q);
	*x = q[0];
	*y = q[1];
}

/* 0x1d00a: pen-up move to the machine origin. */
void
move_to_machine_origin(void)
{
	int32_t p[2];

	hook_nop();
	machine_origin_point(p);
	motion_emit(p[0], p[1], 0);
	pen_return_to_saved();
	motion_drain();
	sync_device_pos();
}

/* 0x1d052: (0, 0), or (0, page_width) in landscape, minus the tool offset. Result in p[0..2]. */
static void
machine_origin_point(int32_t *p)
{
	int32_t x = 0;
	int32_t y = 0;

	if (g.landscape != 0)
		y = g.page_width;
	sub_home_offset(&x, &y);
	p[0] = x;
	p[1] = y;
}

/* 0x1d0bc: distance correction, then `queue_segment`. */
void
queue_point(int32_t x, int32_t y, int16_t pen)
{
	int32_t p[2];

	p[0] = x;
	p[1] = y;
	distcorr_to_user(p);
	queue_segment(p[0], p[1], pen);
}

/* 0x1d10c: pen-up moves are made lazily; tiny pen-down moves right after are deferred. */
void
queue_segment(int32_t x, int32_t y, int16_t pen)
{
	int32_t dx, dy;

	g.last_queued_pen = pen;
	if (pen == 0 && (int8_t)g.config_byte >= 0) {
		/* config bit 7 clear: remember the pen-up target, lift the tool, move later */
		flush_deferred_inline();
		if (g.overcut_pending != 0) {
			cutoff_overcut_restore();
			g.overcut_pending = 0;
		}
		g.pending_up = 1;
		g.pending_up_x = x;
		g.pending_up_y = y;
		tool_set(0);
	} else if (pen == 0) {
		flush_deferred_inline();
		if (g.overcut_pending != 0) {
			cutoff_overcut_restore();
			g.overcut_pending = 0;
		}
		queue_segment_now(x, y, pen);
	} else {
		if (g.seg_merge_dist != 0) {
			if (g.deferred_valid == 0) {
				if (g.pending_up != 0) {
					pipeline.merge_ref_x = g.pending_up_x;
					pipeline.merge_ref_y = g.pending_up_y;
				} else {
					pipeline.merge_ref_x = g.cutoff_tip_x;
					pipeline.merge_ref_y = g.cutoff_tip_y;
				}
			}
			dx = abs_diff(pipeline.merge_ref_x, x);
			dy = abs_diff(pipeline.merge_ref_y, y);
			if (dx < g.seg_merge_dist && dy < g.seg_merge_dist) {
				g.deferred_valid = 0xff;
				g.deferred_x = x;
				g.deferred_y = y;
				g.deferred_pen = pen;
				return;
			}
		}
		g.deferred_valid = 0;
		queue_segment_now(x, y, pen);
	}
}

/* The inlined copy of `flush_deferred_segment` found in `queue_segment` and `tool_set`. */
static void
flush_deferred_inline(void)
{
	int32_t x, y;
	int16_t pen;

	if (g.deferred_valid != 0) {
		g.deferred_valid = 0;
		x = g.deferred_x;
		y = g.deferred_y;
		pen = g.deferred_pen;
		queue_segment_now(x, y, pen);
	}
}

/* 0x1d31a: emit a pending pen-up move first, then this one (minus the tool offset). */
void
queue_segment_now(int32_t x, int32_t y, int16_t pen)
{
	int32_t ux, uy;

	if (g.pending_up != 0) {
		g.pending_up = 0;
		ux = g.pending_up_x - g.home_off_x;
		uy = g.pending_up_y - g.home_off_y;
		motion_emit(ux, uy, 0);
	}
	/* 0x17f12: empty hook */
	sub_home_offset(&x, &y);
	pipeline.neg_pen = (uint8_t)(pen < 0 ? 1 : 0);
	motion_emit(x, y, pen);
}

/* 0x1d3c2 */
void
sub_home_offset(int32_t *x, int32_t *y)
{
	*x = *x - g.home_off_x;
	*y = *y - g.home_off_y;
}

/* 0x1d3fe: send a move, through the cutter-offset compensation when a blade offset is set. */
void
motion_emit(int32_t x, int32_t y, int16_t pen)
{
	g.pending_up = 0;
	g.blade_init_active = 0;
	if (g.cutoff_radius == 0 || g.regmark_scan_mode != 0) {
		g.cutoff_tip_x = x;
		g.cutoff_tip_y = y;
		motion_line(x, y, pen);
	} else if (cutoff_need_move(x, y, pen) != 0) {
		cutoff_blade_init(pen);
		cutoff_on_move(x, y, pen);
		g.cutoff_tip_x = x;
		g.cutoff_tip_y = y;
		cutoff_end(x, y, pen);
	}
}

/* 0x1d4aa: tool up/down, then a planner move (sensor-scan offset added in scan mode). */
void
motion_line(int32_t x, int32_t y, int16_t pen)
{
	if (g.regmark_scan_mode != 0) {
		x = x + g.scan_off_x;
		y = y + g.scan_off_y;
	}
	tool_set(pen);
	motion_move_steps(x, y, pen);
}

/* 0x1d4f6 */
void
motion_line_wait_set(int32_t x, int32_t y, int16_t pen)
{
	g.pending_up = 0;
	g.cutoff_tip_x = x;
	g.cutoff_tip_y = y;
	if (g.regmark_scan_mode != 0) {
		x = x + g.scan_off_x;
		y = y + g.scan_off_y;
	}
	motion_line_wait(x, y, pen);
}

/* 0x1d550 */
void
motion_line_wait(int32_t x, int32_t y, int16_t pen)
{
	tool_set(pen);
	motion_move_steps(x, y, pen);
	wait_motion_done();
}

/* 0x1d582: internal units -> motor counts (0.05 mm), then the planner. */
void
motion_move_steps(int32_t x, int32_t y, int16_t pen)
{
	int32_t mx, my;

	g.motor_target_x = x;
	g.motor_target_y = y;
	mx = x / 10;
	my = (y + g.motor_y_bias) / 10;
	motion_line_to(mx, my, pen);
}

/* 0x1d5e0 */
void
motion_get_pos_wait(int32_t *xy)
{
	wait_motion_done();
	motion_get_pos(xy);
}

/* 0x1d5fe: current motor position in internal units; also resets the planner start point. */
void
motion_get_pos(int32_t *xy)
{
	g.plan_pos_x = g.motor_pos_x;
	xy[0] = g.plan_pos_x;
	g.plan_pos_y = g.motor_pos_y;
	xy[1] = g.plan_pos_y;
	g.last_target_x = g.plan_pos_x;
	g.last_target_x_bl = g.plan_pos_x;
	g.last_target_y = g.plan_pos_y;
	xy[0] = xy[0] * 10;
	xy[1] = xy[1] * 10 - g.motor_y_bias;
}

/* 0x1d6f8: tool (blade/pen) up or down; down uses the current force `force_da_value`. */
void
tool_set(int16_t down)
{
	int16_t force;

	if (down == 0)
		flush_deferred_inline();
	if (down != 0) {
		if ((g.tool_state & TOOL_DOWN) != 0 &&
		    g.tool_force_applied == g.force_da_value)
			return;
		force = g.force_da_value;
		g.tool_force_applied = force;
		g.tool_state = (int16_t)(g.tool_state | TOOL_DOWN);
	} else {
		if ((g.tool_state & TOOL_DOWN) == 0)
			return;
		force = 0;
		g.tool_force_applied = 0;
		g.tool_state = (int16_t)(g.tool_state & ~TOOL_DOWN);
	}
	motion_drain();
	solenoid_set(force);
}

/*
 * 0x1d7ac: drive the axes at a constant rate without the planner (homing, jog, sensor
 * scans). `vx`/`vy`: 0 stops the axis, the sign is the direction, the magnitude the jog
 * speed. `run` is the number of ticks to wait afterwards.
 */
void
motor_run_continuous(int16_t run, int16_t vx, int16_t vy)
{
	uint8_t t, dir;

	/* X axis */
	if (vx == 0) {
		g.jog_speed_x = 0;
		while (g.jog_dir_x != 0)
			delay_ticks(1);
		motor_current_x_standby();
	} else if (g.jog_dir_x == 0) {
		motor_current_x_standby();
		g.jog_dir_x = (uint8_t)(vx > 0 ? 1 : 0xff);
		g.jog_run_x = 1;
		g.jog_speed_x = 1;
		g.jog_ramp_idx_x = 1;
		g.jog_period_left_x = 160000;
		if (g.jog_period_left_x <= (int32_t)0xf06e) {
			wr16(TPU_X_TGR, (uint16_t)g.jog_period_left_x);
			g.jog_period_left_x = 0;
		} else {
			g.jog_period_left_x -= 60000;
			wr16(TPU_X_TGR, (uint16_t)60000);
		}
		wr16(TPU_X_TCNT, 0);
		t = rd8(TPU_TSTR);
		wr8(TPU_TSTR, (uint8_t)(t | 0x02));
		wr8(TPU_X_TCR, 0x41);
	} else {
		dir = (uint8_t)(vx > 0 ? 1 : 0xff);
		if (dir != g.jog_dir_x) {
			/* reversal: stop the axis and return (no Y handling, no delay) */
			g.jog_speed_x = 0;
			while (g.jog_dir_x != 0)
				delay_ticks(1);
			motor_current_x_standby();
			return;
		}
		g.jog_speed_x = (int16_t)(vx < 0 ? -vx : vx);
	}
	/* Y axis */
	if (vy == 0) {
		g.jog_speed_y = 0;
		while (g.jog_dir_y != 0)
			delay_ticks(1);
		motor_current_y_standby();
	} else if (g.jog_dir_y == 0) {
		motor_current_y_standby();
		g.jog_dir_y = (uint8_t)(vy > 0 ? 1 : 0xff);
		g.jog_run_y = 1;
		g.jog_speed_y = 1;
		g.jog_ramp_idx_y = 1;
		g.jog_period_left_y = 160000;
		if (g.jog_period_left_y <= (int32_t)0xf06e) {
			wr16(TPU_Y_TGR, (uint16_t)g.jog_period_left_y);
			g.jog_period_left_y = 0;
		} else {
			g.jog_period_left_y -= 60000;
			wr16(TPU_Y_TGR, (uint16_t)60000);
		}
		wr16(TPU_Y_TCNT, 0);
		t = rd8(TPU_TSTR);
		wr8(TPU_TSTR, (uint8_t)(t | 0x04));
		wr8(TPU_Y_TCR, 0x41);
	} else {
		dir = (uint8_t)(vy > 0 ? 1 : 0xff);
		if (dir != g.jog_dir_y) {
			g.jog_speed_y = 0;
			while (g.jog_dir_y != 0)
				delay_ticks(1);
			motor_current_y_standby();
			return;
		}
		g.jog_speed_y = (int16_t)(vy < 0 ? -vy : vy);
	}
	delay_ticks(run);
}

/* X motor current bits (3..2) = 10b in the 0x600010 latch. */
static void
motor_current_x_standby(void)
{
	g.port600010_shadow = (int16_t)((g.port600010_shadow & 0xf3) | 0x08);
	wr16(PORT_MOTOR_CURRENT, (uint16_t)g.port600010_shadow);
}

/* Y motor current bits (1..0) = 10b in the 0x600010 latch. */
static void
motor_current_y_standby(void)
{
	g.port600010_shadow = (int16_t)((g.port600010_shadow & 0xfc) | 0x02);
	wr16(PORT_MOTOR_CURRENT, (uint16_t)g.port600010_shadow);
}

/* 0x1da92 */
void
flush_deferred_segment(void)
{
	flush_deferred_inline();
}

/* 0x1dacc: declare the carriage to be at (x, y) internal units. Returns the Y count. */
int32_t
set_carriage_origin(int32_t x, int32_t y)
{
	int32_t mx, my;

	g.motor_target_x = x;
	g.motor_target_y = y;
	mx = x / 10;
	my = y / 10 + g.motor_y_bias;
	g.motor_pos_x = mx;
	g.plan_pos_x = mx;
	g.last_target_x = mx;
	g.last_target_x_bl = mx;
	g.motor_pos_y = my;
	g.plan_pos_y = my;
	g.last_target_y = my;
	return my;
}

/* 0x1db52: flush the queue and wait until both axes are idle. */
void
wait_motion_done(void)
{
	pen_return_to_saved();
	motion_drain();
	while (g.motor_busy_x != 0 || g.motor_busy_y != 0)
		delay_ticks(1);
}

/* 0x20268: switch portrait/landscape. */
void
set_orientation(uint8_t landscape)
{
	int32_t back;

	hook_nop();
	motion_flush();
	wait_motion_done();
	if (g.regmark_active != 0) {
		regmark_clear_transform();
		back = -g.feed_total;
		motion_line_wait(back, 0, 0);
		set_carriage_origin(0, 0);
		g.feed_total = 0;
	}
	if (g.landscape != landscape) {
		g.landscape = landscape;
		g.regmark_off_y = 0;
		g.regmark_off_x = 0;
		g.orient_off_y = 0;
		g.orient_off_x = 0;
		regmark_clear_transform();
		page_limits_apply(1);
	}
	motion_build_profile(0x00640064UL);
	device_plot_nocal(0, 0, 0);
	hook_nop();
	motion_flush();
	wait_motion_done();
	apply_pen_params();
}
