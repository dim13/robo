/* Query, pen and tool commands; reply formatting (firmware/src/control.rs). */
#include "cc100.h"

/* Parameter store (EEPROM) addresses. */
#define NV_SPEED	((int32_t)0x300034)
#define NV_FORCE	((int32_t)0x300035)
#define NV_THICKNESS	((int32_t)0x30003b)

struct control_state control;

void
control_state_default(void)
{
}

/*
 * Signed long division as `__divmodsi4` (truncating).
 * TODO: the original's result for a zero divisor is not known; 0 is returned.
 */
static int32_t
div_l(int32_t a, int32_t b)
{
	if (b == 0)
		return 0;
	if (b == -1)
		return -a;	/* wrapping_div: MIN / -1 = MIN */
	return a / b;
}

/* 0x074bc `!l[,n]`: speed 1..10 (101..110 accepted); the pen number is ignored. */
void
cmd_speed(void)
{
	int16_t l = (int16_t)read_int();

	if (l >= 100)
		l = (int16_t)(l - 100);
	if (l <= 10 && l > 0) {
		if (end_of_params() == 0)
			read_int();	/* pen number, unused */
		set_speed(l);
	}
}

/* 0x07570 `*a,f[,n]`: force level 1..3; `a` and the pen number are ignored. */
void
cmd_force(void)
{
	int16_t f;

	read_int();
	f = (int16_t)read_int();
	if (f > 0 && f <= 3) {
		if (end_of_params() == 0)
			read_int();
		set_force(f);
	}
}

/* 0x08002 `TT`: stop, reset the pen parameters and home the carriage. */
void
cmd_TT(void)
{
	uint16_t i;

	hook_nop();
	motion_flush();
	wait_motion_done();
	tool_set(0);	/* tool up */
	set_media_mode(1);
	settings_apply();
	for (i = 0; i < 8; i++)
		g.pen_cutter_offset[i] = 0;
	select_pen_params();
	home_carriage();
	load_cutter_offset();
}

/* 0x0a268 `FCp,q[,n]`: cutter offset p 0..45, q 1..3 (each ignored when out of range). */
void
cmd_FC(void)
{
	int16_t p, q;

	p = (int16_t)read_int();
	if (p > 0x2d)
		p = -1;
	if (p < 0)
		p = -1;
	q = (int16_t)read_int();
	if (q > 3)
		q = -1;
	if (q < 1)
		q = -1;
	if (end_of_params() == 0)
		read_int();	/* pen, unused */
	if (p != -1)
		set_cutter_offset(p);
	if (q != -1)
		set_cutter_offset_q(q);
	g.pen_params_dirty = 1;
	apply_pen_params();
}

/* 0x0a316 `FDθ[,n]`: blade rotation threshold, degrees with two decimals (0..600.00). */
void
cmd_FD(void)
{
	int32_t a = -1;
	int16_t n;

	if (end_of_params() == 0)
		a = read_angle();
	if (a < 0)
		a = -1;
	if (a > 60000)
		a = -1;
	if (a != -1) {
		if (end_of_params() == 0)
			n = (int16_t)read_int();
		else
			n = 0;
		if (n > -1 && n <= 8) {
			set_blade_rotation(a);
			g.pen_params_dirty = 1;
			apply_pen_params();
		}
	}
}

/* 0x0a3cc `FEp[,n]`: p 0 or 1. */
void
cmd_FE(void)
{
	int32_t p = -1;

	if (end_of_params() == 0)
		p = read_int();
	if (p < 0)
		p = -1;
	if (p > 1)
		p = -1;
	if (p != -1) {
		if (end_of_params() == 0)
			read_int();	/* pen, unused */
		set_FE((int16_t)p);
		g.pen_params_dirty = 1;
		apply_pen_params();
	}
}

/* 0x0a46e `FFa,b[,n]`: a, b 0..9, n 0..8. */
void
cmd_FF(void)
{
	int32_t a = -1, b = -1;
	int16_t n;

	if (end_of_params() == 0)
		a = read_int();
	if (a < 0)
		a = -1;
	if (a > 9)
		a = -1;
	if (a == -1)
		return;
	if (end_of_params() == 0)
		b = read_int();
	if (b < 0)
		b = -1;
	if (b > 9)
		b = -1;
	if (b == -1)
		return;
	if (end_of_params() == 0)
		n = (int16_t)read_int();
	else
		n = 0;
	if (n > -1 && n <= 8) {
		/* a in the low word, b in the high word */
		set_FF((int32_t)(((uint32_t)b & 0xffff) << 16 | ((uint32_t)a & 0xffff)));
		g.pen_params_dirty = 1;
		apply_pen_params();
	}
}

/* 0x0a580 `FK[n]`: `fk_flag = n != 0`. */
void
cmd_FK(void)
{
	int16_t n = 0;

	if (end_of_params() == 0)
		n = (int16_t)read_int();
	g.fk_flag = (uint8_t)(n != 0);
}

/* 0x13c06 `F` / `FS`: the length is stored; the feed hook is empty. */
void
cmd_chart_feed(void)
{
	g.chart_feed_len = read_coord();
	chart_feed_hook();
}

/* 0x14008 `SO` / `NP`: parameters are not parsed. */
void
set_origin_here(void)
{
	int32_t x, y;

	hook_nop();
	motion_flush();
	pen_return_to_saved();
	motion_drain();
	wait_motion_done();
	sync_device_pos();
	if (g.cutoff_radius == 0)
		x = 0;
	else
		x = g.tool_off_x;
	y = g.motor_target_y;
	set_carriage_origin(x, y);
	sync_device_pos();
}

/* 0x1769e `@`: `cur_outcode & 0x2f`. */
void
cmd_read_status2(void)
{
	uint16_t s = (uint16_t)((uint16_t)g.cur_outcode & 0x2f);

	reply_begin(1);
	reply_number_end(5, (int32_t)(int16_t)s);
}

/* 0x176d6 `G`: current position and pen state. */
void
cmd_gin(int16_t cmd)
{
	int32_t s, x, y, p;

	(void)cmd;
	pen_restore();
	reply_begin(3);
	s = (int32_t)g.steps_per_unit;
	x = div_l(g.cur_x, s);
	reply_number_comma(6, x);
	s = (int32_t)g.steps_per_unit;
	y = div_l(g.cur_y, s);
	reply_number_comma(6, y);
	p = gin_pen_state();
	reply_number_end(6, p);
}

/* 0x17740 `C`: same as `G`. */
void
cmd_call_gin(void)
{
	cmd_gin(0x47);
}

/* 0x17752 `U` */
void
cmd_read_upper_right(void)
{
	int32_t x = g.win_ur_x, y = g.win_ur_y;

	reply_point(0x55, x, y);
}

/* 0x177b0 `[` */
void
cmd_read_lower_left(void)
{
	int32_t x = g.win_ll_x, y = g.win_ll_y;

	reply_point(0x5b, x, y);
}

/* 0x1780e `?` */
void
cmd_read_offset(void)
{
	int32_t x = g.offset_x, y = g.offset_y;

	reply_point(0x3f, x, y);
}

/*
 * 0x18262: `cur_tool * 10 | (tool_state bit 5)`. The decompile shows the bit inverted;
 * the disassembly (`btst #5; bne`) keeps 1 when bit 5 is set.
 */
int32_t
gin_pen_state(void)
{
	uint16_t bit = (uint16_t)(((uint16_t)g.tool_state >> 5) & 1);
	uint16_t t = (uint16_t)((uint16_t)g.cur_tool * 10);

	return (int32_t)(int16_t)(uint16_t)(t | bit);
}

/* 0x1829e: the same speed for all pens; saved to NV 0x34. */
void
set_speed(int16_t speed)
{
	uint16_t i;

	motion_flush();
	if ((uint16_t)speed != (uint16_t)eeprom_read_byte(NV_SPEED))
		eeprom_write_byte((uint8_t)speed, NV_SPEED);
	for (i = 0; i < 8; i++)
		g.pen_speed[i] = speed;
	g.pen_params_dirty = 1;
	pen_select_hook();
	apply_pen_params();
}

/* 0x18316: the same force level for all pens; cancels FX (NV 0x3b) and saves NV 0x35. */
void
set_force(int16_t force)
{
	uint16_t i;
	uint8_t v;

	g.cut_force = 0;
	if ((uint16_t)g.cut_force != (uint16_t)eeprom_read_byte(NV_THICKNESS)) {
		v = (uint8_t)g.cut_force;
		eeprom_write_byte(v, NV_THICKNESS);
	}
	motion_flush();
	if ((uint16_t)force != (uint16_t)eeprom_read_byte(NV_FORCE))
		eeprom_write_byte((uint8_t)force, NV_FORCE);
	for (i = 0; i < 8; i++)
		g.pen_force[i] = force;
	g.pen_params_dirty = 1;
	pen_select_hook();
	apply_pen_params();
	apply_force();
}
