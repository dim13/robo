/*
 * Pen tables and cutter-offset (blade swivel) compensation (subsys_E.c 0x10332-0x10fd8).
 *
 * The compensation is for a drag knife whose tip trails the tool axis by cutoff_radius.
 * Angles are in 1/1000 degree (360000 = full turn). Each pen-down move turns the blade to the
 * new direction (cutoff_swivel), then moves the axis to the target plus the lead vector
 * (r*cos, r*sin) so that the tip lands on the target.
 */
#include <string.h>

#include "cc100.h"

/* tool_state bit: tool is down. */
#define TOOL_DOWN	0x20
/* Swivel step: 15.000 degrees. */
#define SWIVEL_STEP	15000

struct cutoff_state cutoff;

static void cutoff_relower(int16_t saved_force);
static int16_t pen_table_word(uint32_t addr);

void
cutoff_state_default(void)
{
	memset(&cutoff, 0, sizeof cutoff);
}

/* 0x10332: fill the per-pen tables from the EEPROM defaults. */
void
pen_tables_init(void)
{
	int8_t speed, force, offset, fe, m;
	uint16_t i;

	speed = (int8_t)eeprom_read_byte(0x300034);
	if (speed <= 0 || speed > 10)
		speed = 10;
	force = (int8_t)eeprom_read_byte(0x300035);
	if (force <= 0 || force > 3)
		force = 3;
	offset = 0;
	fe = (int8_t)eeprom_read_byte(0x300038);
	if (fe < 0 || fe > 1)
		fe = 0;
	for (i = 0; i < 8; i++) {
		g.pen_speed[i] = speed;
		g.pen_tab_b426[i] = 1;
		g.pen_force[i] = force;
		g.pen_cutter_offset[i] = offset;
		g.pen_cutter_q[i] = 1;
		g.pen_blade_rot[i] = 30000; /* 30.000 deg swivel threshold */
		g.pen_FE[i] = fe;
		g.pen_FF_a[i] = 2;
		g.pen_FF_b[i] = 2;
	}
	g.fk_flag = 0;
	g.cut_force = (int16_t)eeprom_read_byte(0x30003b);
	g.media_type = eeprom_read_byte(0x30003a);
	m = (int8_t)g.media_type;
	if (m <= 0 || m > 13)
		g.media_type = 13;
	g.track_enhance_off = eeprom_read_byte(0x30003c);
}

/* 0x104e6: cutter offset of all pens from EEPROM 0x36 (0..45), then reload the working set. */
void
load_cutter_offset(void)
{
	int8_t off;
	uint16_t i;

	off = (int8_t)eeprom_read_byte(0x300036);
	if (off < 0 || off > 0x2d)
		off = 0;
	for (i = 0; i < 8; i++)
		g.pen_cutter_offset[i] = off;
	(void)select_pen_params();
}

/* 0x1054c: load the current pen's parameters into the cutter-offset working set. */
int32_t
select_pen_params(void)
{
	int16_t p;
	uint8_t q;

	p = (int16_t)(g.cur_pen - 1);
	if (p < 0)
		p = 0;
	g.cutoff_angle = 0;
	g.cutoff_angle_prev = 0;
	g.tool_off_y = 0;
	g.tool_off_x = 0;
	g.pen_params_dirty = 1;
	g.motor_hold_off = 0;
	pen_select_hook();
	/* low byte of the big-endian FE word */
	g.cutoff_mode = (uint8_t)g.pen_FE[p];
	g.cutoff_radius = (int32_t)g.pen_cutter_offset[p] * 5;
	if (g.cutoff_radius > 240)
		g.cutoff_radius = 240; /* 1.2 mm max */
	q = (uint8_t)g.pen_cutter_q[p];
	cutoff.cut_force_da = force_level_value(q);
	g.cutoff_min_angle = g.pen_blade_rot[p];
	cutoff.backoff_len = (int16_t)(g.pen_FF_a[p] * 20);
	g.overcut_len = (int16_t)(g.pen_FF_b[p] * 20);
	g.seg_merge_dist = 0;
	g.overcut_pending = 0;
	g.blade_init_active = 0;
	return 0;
}

/*
 * 0x10686: per pen-down move: compute the new direction and swivel the blade.
 * The firmware returns no meaningful value; this returns 0.
 */
uint32_t
cutoff_on_move(int32_t x, int32_t y, int16_t pen)
{
	int32_t v[2];
	int16_t a;

	g.cutoff_angle_prev = g.cutoff_angle;
	if (pen == 0)
		return 0;
	v[0] = x - g.cutoff_tip_x;
	v[1] = y - g.cutoff_tip_y;
	if (v[0] == 0 && v[1] == 0)
		return 0;
	a = vector_angle(v);
	g.cutoff_angle = (int32_t)a * 100;
	cutoff_swivel(g.cutoff_angle);
	g.pen_params_dirty = 0;
	return 0;
}

/*
 * 0x10718: turn the blade from cutoff_angle_prev to cutoff_angle. The argument is not
 * used by the firmware (it reads the globals).
 */
void
cutoff_swivel(int32_t _angle)
{
	int16_t saved_force, pen, n, i;
	int32_t d, step, x, y, nx, ny;
	float sc[2], b, vx, vy;

	cutoff.swivel_in_place = 0;
	if (g.cutoff_mode == 2 && (g.tool_state & TOOL_DOWN) != 0)
		cutoff.swivel_in_place = 1;
	/* small turns are cut through while the tool is down */
	if (g.cutoff_min_angle != 0 && (g.tool_state & TOOL_DOWN) != 0) {
		d = g.cutoff_angle - g.cutoff_angle_prev;
		if (d < 0)
			d = -d;
		if (d > 180000)
			d = 360000 - d;
		if (d < g.cutoff_min_angle)
			return;
	}
	saved_force = 0;
	if (g.cutoff_mode != 0) {
		cutoff.vec_x = g.motor_target_x;
		cutoff.vec_y = g.motor_target_y;
		if (cutoff.swivel_in_place == 0 && g.overcut_pending != 0)
			cutoff_overcut();
		saved_force = g.force_da_value;
		if (cutoff.swivel_in_place == 0) {
			/* lift, back off along the new direction, lower with the cutting force */
			tool_set(0);
			sc[0] = sc[1] = 0;
			angle_to_sincos(g.cutoff_angle, sc);
			b = (float)cutoff.backoff_len;
			x = (int32_t)((float)cutoff.vec_x - b * sc[1]);
			y = (int32_t)((float)cutoff.vec_y - b * sc[0]);
			motion_line(x, y, 0);
			g.force_da_value = cutoff.cut_force_da;
			tool_set(1);
			b = (float)cutoff.backoff_len;
			g.cutoff_tip_x = (int32_t)((float)g.cutoff_tip_x - b * sc[1]);
			b = (float)cutoff.backoff_len;
			g.cutoff_tip_y = (int32_t)((float)g.cutoff_tip_y - b * sc[0]);
		} else {
			g.force_da_value = cutoff.cut_force_da;
			tool_set(1);
			wait_motion_done();
		}
	}
	pen = g.pen_params_dirty == 0 ? 1 : 0;
	cutoff_set_lead(g.cutoff_angle_prev, pen);
	d = g.cutoff_angle_prev - g.cutoff_angle;
	step = SWIVEL_STEP;
	if (d == 0) {
		cutoff_set_lead(g.cutoff_angle, 1);
		cutoff_relower(saved_force);
		return;
	}
	/* shortest way round; step sign gives the turning direction */
	if (d < 0) {
		d = -d;
		if (d >= 180000) {
			d -= 360000;
			step = -step;
		}
	} else {
		if (d < 180000)
			step = -step;
		else
			d -= 360000;
		d = -d;
	}
	if (d < 0)
		d = -d;
	n = (int16_t)(d / SWIVEL_STEP);
	sc[0] = sc[1] = 0;
	angle_to_sincos(step, sc);
	if (n > 2) {
		/* pivot the tip around the axis in 15 degree steps */
		motion_drain();
		g.motor_hold_off = 1;
		n = (int16_t)(n - 1);
		i = 0;
		while (i < n) {
			vx = (float)cutoff.vec_x;
			vy = (float)cutoff.vec_y;
			nx = (int32_t)(vx * sc[1] - vy * sc[0]);
			vx = (float)cutoff.vec_x;
			vy = (float)cutoff.vec_y;
			ny = (int32_t)(vy * sc[1] + vx * sc[0]);
			cutoff.vec_x = nx;
			cutoff.vec_y = ny;
			cutoff_move(nx, ny, 1);
			i = (int16_t)(i + 1);
		}
		cutoff_set_lead(g.cutoff_angle, 1);
		motion_drain();
		g.motor_hold_off = 0;
	} else {
		cutoff_set_lead(g.cutoff_angle, 1);
	}
	cutoff_relower(saved_force);
}

/* Tail of cutoff_swivel: lower the knife again (full-force touchdown first with FK). */
static void
cutoff_relower(int16_t saved_force)
{
	if (g.cutoff_mode != 0) {
		if (g.fk_flag != 0) {
			g.force_da_value = 0xff;
			tool_set(1);
		}
		g.force_da_value = saved_force;
		tool_set(1);
	}
}

/* 0x10c1e: set the swivel vector to (r*cos, r*sin) of angle and move there. */
void
cutoff_set_lead(int32_t angle, int16_t pen)
{
	float sc[2] = { 0, 0 };

	angle_to_sincos(angle, sc);
	cutoff.vec_x = (int32_t)((float)g.cutoff_radius * sc[1]);
	cutoff.vec_y = (int32_t)((float)g.cutoff_radius * sc[0]);
	cutoff_move(cutoff.vec_x, cutoff.vec_y, pen);
}

/* 0x10ca4: move the axis to the blade tip plus (dx, dy). */
void
cutoff_move(int32_t dx, int32_t dy, int16_t pen)
{
	int32_t x = dx + g.cutoff_tip_x;
	int32_t y = dy + g.cutoff_tip_y;

	motion_line(x, y, pen);
}

/*
 * 0x10ce0: finish a move: set the lead for the current direction and move to the tip plus
 * the lead. Arms the overcut for pen-down moves in FE mode. x, y are not used.
 */
void
cutoff_end(int32_t _x, int32_t _y, int16_t pen)
{
	float sc[2] = { 0, 0 };

	g.overcut_pending = 0;
	if (g.cutoff_mode != 0 && pen != 0)
		g.overcut_pending = 1;
	angle_to_sincos(g.cutoff_angle, sc);
	g.tool_off_x = (int32_t)((float)g.cutoff_radius * sc[1]);
	g.tool_off_y = (int32_t)((float)g.cutoff_radius * sc[0]);
	cutoff_move(g.tool_off_x, g.tool_off_y, pen);
}

/*
 * 0x10d90: at the first pen-down after a parameter change, cut a short alignment stroke
 * so the blade points in a known direction.
 */
void
cutoff_blade_init(int16_t pen)
{
	int16_t saved_da, saved_level;
	int32_t x, y;

	if (pen == 0 || g.pen_params_dirty == 0)
		return;
	wait_motion_done();
	saved_da = g.force_da_value;
	saved_level = g.force_level;
	g.force_da_value = cutoff.cut_force_da;
	/* word at 0xffb454 + 2 * cur_pen, i.e. pen_cutter_q[cur_pen - 1] */
	g.force_level = pen_table_word(0xffb454UL + 2 * (uint32_t)(int32_t)g.cur_pen);
	if ((g.config_byte & 0x02) == 0) {
		x = g.cutoff_tip_x;
		y = g.cutoff_tip_y - 400;
	} else if (g.regmark_active == 0) {
		/* at the media edge */
		x = g.cutoff_tip_x;
		y = -g.motor_y_bias;
	} else {
		/* at the registration origin */
		x = 0;
		y = 0;
		device_to_user_pos(&x, &y);
		if (g.landscape == 0)
			y = 0;
		else
			x = -400;
		user_to_motor_point(&x, &y);
	}
	g.blade_init_active = 1;
	motion_line(x, y, 0);
	y = y - 200;
	motion_line(x, y, 1);
	x = x + g.cutoff_radius * 6;
	motion_line(x, y, 1);
	g.blade_init_active = 0;
	wait_motion_done();
	g.force_da_value = saved_da;
	g.force_level = saved_level;
	g.pen_params_dirty = 0;
	g.cutoff_angle = 0;
	cutoff_set_lead(g.cutoff_angle, 0);
}

/* 0x10f4e: whether the move to (x, y) needs to be made (pen-up after an overcut flushes it). */
int32_t
cutoff_need_move(int32_t x, int32_t y, int16_t pen)
{
	if (g.cutoff_mode == 0)
		return 1;
	if (pen == 0 && g.overcut_pending != 0) {
		cutoff_overcut_restore();
		g.overcut_pending = 0;
		return 1;
	}
	if (x == g.cutoff_tip_x && y == g.cutoff_tip_y)
		return 0;
	return 1;
}

/* 0x10fba */
void
cutoff_overcut_restore(void)
{
	g.cutoff_angle_prev = g.cutoff_angle;
	cutoff_overcut();
}

/* 0x10fd8: extend the cut past the end point by overcut_len in the last direction. */
void
cutoff_overcut(void)
{
	float sc[2] = { 0, 0 };
	float len;
	int32_t x, y;

	angle_to_sincos(g.cutoff_angle_prev, sc);
	len = (float)g.overcut_len;
	x = (int32_t)((float)g.motor_target_x + len * sc[1]);
	len = (float)g.overcut_len;
	y = (int32_t)((float)g.motor_target_y + len * sc[0]);
	motion_line(x, y, 1);
}

/* A 16-bit word of the per-pen tables 0xffb416..0xffb465 by RAM address. */
static int16_t
pen_table_word(uint32_t addr)
{
	uint32_t i = (addr - 0xffb416UL) / 2;
	uint32_t k = i % 8;

	switch (i / 8) {
	case 0:
		return g.pen_speed[k];
	case 1:
		return g.pen_tab_b426[k];
	case 2:
		return g.pen_force[k];
	case 3:
		return g.pen_cutter_offset[k];
	case 4:
		return g.pen_cutter_q[k];
	default:
		/* TODO: outside the i16 tables (cur_pen > 8 cannot happen) */
		return 0;
	}
}
