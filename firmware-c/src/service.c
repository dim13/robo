/* Lowercase service commands, factory tests, burn-in (device.c, subsys_F.c). */
#include <math.h>
#include <string.h>

#include "cc100.h"

/* ROM 0x28d2c / 0x28d34: test_circle uses 3.1415 / 180. */
#define TC_PI		3.1415
#define TC_DEG		180.0
/* ROM 0x28d3c / 0x28d44: radius and centre of test_circle. */
#define TC_RADIUS	5000.0
#define TC_CENTRE	5100.0
/* ROM 0x28d64: start angle of the burn-in circles, centidegrees. */
#define BURNIN_ARC_TH1	360000.0

/*
 * RAM private to this subsystem (globals not in `Globals`): none. The motion/solenoid RAM the
 * service commands write lives in `motion`.
 */
struct service_state service;

static int32_t cmp64_magnitude(int32_t ahi, int32_t alo, int32_t bhi, int32_t blo);

void
service_state_default(void)
{
	memset(&service, 0, sizeof service);
}

/*
 * First argument of the service handlers: valid when bits 15..8 of the number are 0;
 * returns bits 7..0, or -1 (None) when it is not valid.
 */
static int16_t
svc_op(void)
{
	uint16_t v = (uint16_t)read_int();

	if (v >> 8 != 0)
		return -1;
	return (int16_t)(uint8_t)v;
}

static void
port_rmw(uint32_t addr, bool set, uint8_t mask)
{
	uint8_t v = rd8(addr);

	wr8(addr, set ? (uint8_t)(v | mask) : (uint8_t)(v & ~mask));
}

/* Shared body of g0, g1, g3, g5: query or set one bit of the config byte. */
static void
svc_cfg_bit(uint8_t bit)
{
	switch (svc_op()) {
	case 0: {
		uint8_t b;

		reply_begin(1);
		b = (uint8_t)((g.config_byte >> bit) & 1);
		reply_number_end(5, (int32_t)b);
		break;
	}
	case 1: {
		int32_t v = read_int();
		uint8_t m = (uint8_t)(1U << bit);

		g.config_byte = (uint8_t)((g.config_byte & ~m) | ((v & 1) != 0 ? m : 0));
		config_word_save();
		break;
	}
	default:
		break;
	}
}

/*
 * 0x101fe `e`: `ea,b,c,d` compares the 64-bit magnitudes |a:b| and |c:d| (0x1631a) and
 * replies the result (1, 0, -1) and two zeros, `%10d` each.
 */
void
svc_e_calc(void)
{
	int32_t ahi = read_int();
	int32_t alo = read_int();
	int32_t bhi = read_int();
	int32_t blo = read_int();
	int32_t r = cmp64_magnitude(ahi, alo, bhi, blo);

	reply_begin(1);
	reply_number_comma(10, r);
	reply_number_comma(10, 0);
	reply_number_end(10, 0);
}

/* 0x12ad0 `j`: the three heat integrators of the thermal model. */
void
svc_j_counters(void)
{
	int32_t x, y, s;

	reply_begin(1);
	x = g.heat_x;
	y = g.heat_y;
	s = power.heat_solenoid;
	reply_number_comma(6, x);
	reply_number_comma(6, y);
	reply_number_end(6, s);
}

/* 0x1344e: factory test 3, the LED follows the key (pressed = LED dark). Endless. */
void
test_key_led(void)
{
	wr8(IER, 0);
	for (;;) {
		bool pressed = (rd8(PORT_KEY) & 1) == 0;

		port_rmw(PORT_LED, pressed, 0x08);
		delay_ticks(1);
	}
}

/* 0x13486: factory test 9, port 0xFFFF06 bit 4 follows the key (pressed = 0). Endless. */
void
test_key_port(void)
{
	wr8(IER, 0);
	for (;;) {
		bool pressed = (rd8(PORT_KEY) & 1) == 0;

		port_rmw(PORT_FF06, !pressed, 0x10);
		delay_ticks(1);
	}
}

/* 0x134be: factory test 4, endless diagonal move with pen up/down. Endless. */
void
test_motion_xy(void)
{
	g.motion_test_mode = 1;
	for (;;) {
		wait_motion_done();
		tool_set(0);
		motion_line_to(0, 0, 0);
		tool_set(1);
		motion_line_to(0x1540, 0xed8, 1);
		motion_drain();
		wait_motion_done();
	}
}

/* 0x13516: endless diagonal move pen down (boot_wait_key without the key). */
void
test_motion_loop(void)
{
	wait_motion_done();
	tool_set(1);
	for (;;) {
		motion_line_to(0, 0, 1);
		motion_line_to(5000, 0xe10, 1);
		motion_drain();
	}
}

/*
 * 0x1355e: factory test 5. On every key press draws a 3-turn circle (0..1070 deg in 10 deg
 * steps, radius 5000 around (5100, 5100)). Endless.
 */
void
test_circle(void)
{
	wr8(IER, 0);
	for (;;) {
		int32_t i;

		/* wait for a press (key active low) */
		while ((rd8(PORT_KEY) & 1) != 0)
			delay_ticks(1);
		i = 0;
		while (i < 0x438) {
			double th = (double)i * TC_PI / TC_DEG;
			int32_t x = (int32_t)(TC_RADIUS * cos(th) + TC_CENTRE);
			int32_t y = (int32_t)(TC_RADIUS * sin(th) + TC_CENTRE);

			motion_line_wait(x, y, -1);
			i += 10;
		}
	}
}

/* 0x136b4: factory test 6, X jog ramping up to speed 10. Endless. */
void
test_jog(void)
{
	int16_t v = 0;

	for (;;) {
		motor_run_continuous(1, v, 0);
		v = (int16_t)(v + 1);
		if (v > 10)
			v = 10;
	}
}

/* 0x136f6: factory test 7, 100 x angle_to_sincos. */
void
test_sincos_bench(void)
{
	float sc[2] = { 0.0f, 0.0f };
	uint16_t i;

	for (i = 0; i < 100; i++)
		angle_to_sincos(0x7b, sc);
}

/* 0x13736: factory test selected by jumpers 0xFFFFB2 bits 5..2. */
void
factory_test_select(void)
{
	uint8_t sel = (uint8_t)(((int16_t)rd8(PORT_JUMPERS) >> 2) & 0xf);

	switch (sel) {
	case 1:
		eeprom_format(0);
		break;
	case 3:
		test_key_led();
		break;
	case 4:
		test_motion_xy();
		break;
	case 5:
		test_circle();
		break;
	case 6:
		test_jog();
		break;
	case 7:
		test_sincos_bench();
		break;
	case 8:
		sensor_autocal_gain(1);
		break;
	case 9:
		test_key_port();
		break;
	default:
		break;
	}
}

/* 0x13a64: dead test code, result discarded. */
void
muldiv_test(void)
{
	muldiv_l(10, 20, 30);
}

/* 0x146ee: two burn-in circles joined by a vertical line at `x`. */
void
burnin_circles(int32_t x)
{
	int32_t y = 0xabe0;

	burnin_circle_at(x, y);
	y -= 300;
	plot_solid(x, y, 0);
	y -= 0x99e8;
	plot_solid(x, y, 1);
	burnin_circle_at(x, y - 300);
}

/* 0x1476a: burn-in rectangle at `x`. */
void
burnin_rect(int32_t x)
{
	int32_t y = 0xabe0;

	x += 300;
	plot_solid(x, y, 0);
	x += 0x99e8;
	plot_solid(x, y, 1);
	y -= 0x9c40;
	plot_solid(x, y, 0);
	x -= 0x99e8;
	plot_solid(x, y, 1);
	plot_solid(x, y, 0);
}

/* 0x14806: dot at (x, y), then a circle of radius 300 around it. */
void
burnin_circle_at(int32_t x, int32_t y)
{
	struct arc arc = {
		.x0 = x,
		.y0 = y,
		.r1 = 300,
		.r2 = 300,
		.th1 = BURNIN_ARC_TH1,
		.th2 = 0.0,
		.pad = 0.0,
		.d = 0.0,
		.pen = 0,
		.flag = 0,
	};

	plot_solid(x, y, 0);
	plot_solid(x, y, 1);
	plot_solid(x, y, 0);
	arc_draw(&arc, 0);
}

/* 0x16bc0 `g`: `gN,...` parameter dispatcher (table 0x28F14). */
void
svc_g_param(void)
{
	uint16_t n = (uint16_t)read_int();

	if (n >= 0x13)
		return;
	switch (n) {
	case 0:
		svc_g0_cfg_bit1();
		break;
	case 1:
		svc_g1_cfg_bit6();
		break;
	case 2:
		svc_g2_axis_correction();
		break;
	case 3:
		svc_g3_cfg_bit7();
		break;
	case 4:
		svc_g4_motion_param();
		break;
	case 5:
		svc_g5_cfg_bit4();
		break;
	case 6:
		svc_g6_step_size();
		break;
	case 7:
		svc_g7_solenoid_profile();
		break;
	case 10:
		svc_g10_power_save();
		break;
	case 11:
		svc_g11_force_table();
		break;
	case 12:
		svc_g12_regmark_param();
		break;
	case 13:
		svc_g13_regmark_nibbles();
		break;
	case 14:
		svc_g14_sensor_offset();
		break;
	case 15:
		svc_g15_regmark_calibrate();
		break;
	case 16: {
		uint16_t r = (uint16_t)sensor_autocal_gain(0);

		reply_begin(1);
		reply_number_end(5, (int32_t)r);
		break;
	}
	case 17:
		eeprom_factory_reset();
		break;
	case 18:
		svc_g18_track_passes();
		break;
	default:
		break;
	}
}

/* 0x16c8e */
void
svc_g0_cfg_bit1(void)
{
	svc_cfg_bit(1);
}

/* 0x16cfc */
void
svc_g1_cfg_bit6(void)
{
	svc_cfg_bit(6);
}

/* 0x16d6a: axis tweak bytes EEPROM 0x13/0x14; op 2 draws the calibration pattern. */
void
svc_g2_axis_correction(void)
{
	switch (svc_op()) {
	case 0: {
		int8_t a = (int8_t)eeprom_read_byte(0x300013);
		int8_t b = (int8_t)eeprom_read_byte(0x300014);

		reply_begin(1);
		reply_number_comma(5, (int32_t)a);
		reply_number_end(5, (int32_t)b);
		break;
	}
	case 1: {
		int32_t a = read_int();
		int32_t b = read_int();

		eeprom_write_byte((uint8_t)a, 0x300013);
		eeprom_write_byte((uint8_t)b, 0x300014);
		load_axis_correction();
		break;
	}
	case 2:
		axis_correction_pattern();
		break;
	default:
		break;
	}
}

/* 0x16e22 */
void
svc_g3_cfg_bit7(void)
{
	svc_cfg_bit(7);
}

/* 0x16e90: X backlash, EEPROM 0x2a. */
void
svc_g4_motion_param(void)
{
	switch (svc_op()) {
	case 0: {
		uint8_t v;

		reply_begin(1);
		v = eeprom_read_byte(0x30002a);
		reply_number_end(5, (int32_t)v);
		break;
	}
	case 1: {
		int32_t v = read_int();

		eeprom_write_byte((uint8_t)v, 0x30002a);
		motion.backlash_x = (int16_t)eeprom_read_byte(0x30002a);
		break;
	}
	default:
		break;
	}
}

/* 0x16f0c */
void
svc_g5_cfg_bit4(void)
{
	svc_cfg_bit(4);
}

/* 0x16f7a: step size index, config bits 3..2. */
void
svc_g6_step_size(void)
{
	switch (svc_op()) {
	case 0: {
		uint8_t v;

		reply_begin(1);
		v = (uint8_t)((g.config_byte >> 2) & 3);
		reply_number_end(5, (int32_t)v);
		break;
	}
	case 1: {
		int32_t v = read_int();

		/* __bitfield_helper(&0xffb368, v, width 2, 4 bits from the MSB) */
		g.config_byte = (uint8_t)((g.config_byte & ~0x0c) | (((uint8_t)v & 3) << 2));
		config_word_save();
		load_step_size();
		break;
	}
	default:
		break;
	}
}

/* 0x16ff8: solenoid press profile 0/1, EEPROM 0x2c. */
void
svc_g7_solenoid_profile(void)
{
	switch (svc_op()) {
	case 0: {
		int8_t v;

		reply_begin(1);
		v = motion.press_profile_sel;
		reply_number_end(5, (int32_t)v);
		break;
	}
	case 1: {
		int32_t v = read_int();
		int8_t p = (int8_t)v;

		if (p < 0)
			p = 0;
		else if (p > 1)
			p = 1;
		motion.press_profile_sel = p;
		eeprom_write_byte((uint8_t)p, 0x30002c);
		break;
	}
	default:
		break;
	}
}

/* 0x17082: power-save idle minutes, EEPROM word 0x1a. */
void
svc_g10_power_save(void)
{
	switch (svc_op()) {
	case 0: {
		uint16_t v;

		reply_begin(1);
		v = power.idle_limit;
		reply_number_end(5, (int32_t)v);
		break;
	}
	case 1: {
		int32_t v = read_int();

		power.idle_limit = (uint16_t)v;
		eeprom_write_word((int16_t)v, 0x30001a);
		break;
	}
	default:
		break;
	}
}

/*
 * 0x170e8: `g11,i`: 0..2 query force table word i (EEPROM 0x08+2i); 3..5 set word i-3
 * and reload; 6..8 press the solenoid at that level; 9 lift.
 */
void
svc_g11_force_table(void)
{
	int16_t op = svc_op();
	int32_t i;

	if (op < 0)
		return;
	i = (int32_t)op;
	switch (op) {
	case 0:
	case 1:
	case 2: {
		int16_t v;

		reply_begin(1);
		v = eeprom_read_word(0x300008 + i * 2);
		reply_number_end(5, (int32_t)v);
		break;
	}
	case 3:
	case 4:
	case 5: {
		int32_t v = read_int();

		eeprom_write_word((int16_t)v, 0x300002 + i * 2);
		load_force_table();
		apply_pen_params();
		break;
	}
	case 6:
	case 7:
	case 8: {
		int16_t v = eeprom_read_word(0x2ffffc + i * 2);

		solenoid_set(v);
		break;
	}
	case 9:
		solenoid_set(0);
		break;
	default:
		break;
	}
}

/* 0x171b2: reg-mark parameter, EEPROM 0x28. */
void
svc_g12_regmark_param(void)
{
	switch (svc_op()) {
	case 0: {
		uint8_t v;

		reply_begin(1);
		v = eeprom_read_byte(0x300028);
		reply_number_end(5, (int32_t)v);
		break;
	}
	case 1: {
		int32_t v = read_int();

		eeprom_write_byte((uint8_t)v, 0x300028);
		regmark_init();
		break;
	}
	default:
		break;
	}
}

/* 0x17220: reg-mark nibbles, EEPROM 0x29 (reply low, high). */
void
svc_g13_regmark_nibbles(void)
{
	switch (svc_op()) {
	case 0: {
		uint8_t lo = (uint8_t)(eeprom_read_byte(0x300029) & 0xf);
		uint8_t hi = (uint8_t)(eeprom_read_byte(0x300029) >> 4);

		reply_begin(1);
		reply_number_comma(5, (int32_t)lo);
		reply_number_end(5, (int32_t)hi);
		break;
	}
	case 1: {
		int32_t lo = read_int();
		int32_t hi = read_int();

		eeprom_write_byte((uint8_t)(((uint8_t)lo & 0xf) | (uint8_t)((uint32_t)hi << 4)),
		    0x300029);
		regmark_init();
		break;
	}
	default:
		break;
	}
}

/* 0x172dc: mark-sensor offset words EEPROM 0x20/0x22. */
void
svc_g14_sensor_offset(void)
{
	switch (svc_op()) {
	case 0: {
		int16_t x = eeprom_read_word(0x300020);
		int16_t y = eeprom_read_word(0x300022);

		reply_begin(1);
		reply_number_comma(5, (int32_t)x);
		reply_number_end(5, (int32_t)y);
		break;
	}
	case 1: {
		int32_t x = read_int();
		int32_t y = read_int();

		eeprom_write_word((int16_t)x, 0x300020);
		eeprom_write_word((int16_t)y, 0x300022);
		regmark_init();
		break;
	}
	default:
		break;
	}
}

/* 0x17386: `g15,0` runs the reg-mark calibration. */
void
svc_g15_regmark_calibrate(void)
{
	if (svc_op() == 0)
		regmark_calibrate();
}

/*
 * 0x173b4: axis-correction test pattern (ROM 0x28F28: 9 records {x, y: i32, pen: i16}),
 * each point passed through distcorr_to_user.
 */
void
axis_correction_pattern(void)
{
	const uint8_t *pat = rom_axis_pattern;
	int32_t y0 = (int32_t)be32(pat, 4);
	int32_t p[2];
	uint32_t i;

	motion_line_wait(46000, y0, 0);
	for (i = 0; i < 9; i++) {
		uint32_t o = i * 10;
		int16_t pen;

		p[0] = (int32_t)be32(pat, o);
		p[1] = (int32_t)be32(pat, o + 4);
		distcorr_to_user(p);
		pen = (int16_t)be16(pat, o + 8);
		queue_segment(p[0], p[1], pen);
	}
	p[0] = 2000;
	p[1] = 2000;
	distcorr_to_user(p);
	queue_segment(p[0], p[1], 0);
	p[0] = 42000;
	p[1] = 32000;
	distcorr_to_user(p);
	queue_segment(p[0], p[1], 1);
	motion_line_wait_set(0, 0, 0);
}

/* 0x174fc `i`: feed +8000 (40 mm) and back to Y 0, then make that the origin. */
void
svc_i_feed_test(void)
{
	int32_t xy[2] = { 0, 0 };

	motion_get_pos_wait(xy);
	motion_line_wait(xy[0] + 8000, xy[1], 0);
	motion_line_wait(xy[0] + 8000, 0, 0);
	set_carriage_origin(0, 0);
}

/* 0x17556 `m`: endless burn-in. */
void
svc_m_burn_in(void)
{
	uint16_t i;

	g.motion_test_mode = 1;
	for (;;) {
		for (i = 0; i < 10; i++) {
			motion_line_wait(52000, 38000, 1);
			motion_line_wait(0, 0, 1);
		}
		for (i = 0; i < 100; i++) {
			tool_set(0);
			tool_set(1);
		}
	}
}

/* 0x175de: track-enhancing pass count, EEPROM 0x39. */
void
svc_g18_track_passes(void)
{
	switch (svc_op()) {
	case 0: {
		uint8_t v;

		reply_begin(1);
		v = eeprom_read_byte(0x300039);
		reply_number_end(5, (int32_t)v);
		break;
	}
	case 1: {
		int32_t v = read_int();

		eeprom_write_byte((uint8_t)v, 0x300039);
		break;
	}
	default:
		break;
	}
}

/* 0x1799e `z`: raw access to ports and solenoid tables (jump table 0x28F82, ops 1..13). */
void
svc_z_port(void)
{
	uint8_t op = (uint8_t)read_int();
	uint32_t i;

	switch (op) {
	case 1: {
		uint8_t v = (uint8_t)read_int();

		port_rmw(PORT_FF0E, v != 0, 0x02);
		break;
	}
	case 2: {
		uint8_t v = (uint8_t)read_int();

		port_rmw(PORT_FF0E, v != 0, 0x04);
		break;
	}
	case 3: {
		uint8_t v = (uint8_t)read_int();

		wr8(DA_SOLENOID, v);
		break;
	}
	case 4: {
		/* press profile: speed 1..3, then five (ticks, level) pairs */
		uint8_t spd = (uint8_t)((uint8_t)read_int() - 1);
		int32_t sel;

		if (spd > 2)
			spd = 2;
		/* byte offsets profile * 0x3c + speed * 0x14 + step * 4 into 0xFFC2F0 */
		sel = (int32_t)motion.press_profile_sel;
		for (i = 0; i < 5; i++) {
			int16_t t = (int16_t)read_int();
			uint16_t v = (uint16_t)read_int();

			if (sel >= 0 && (uint32_t)sel < sizeof motion.press_profiles /
			    sizeof motion.press_profiles[0]) {
				struct da_step *st = &motion.press_profiles[sel][spd][i];

				st->ticks = t;
				st->pad = (uint8_t)(v >> 8);
				st->da = (uint8_t)v;
			}
			/*
			 * TODO: with press_profile_sel outside 0..1 the original writes past the
			 * table; those stores are dropped here.
			 */
		}
		break;
	}
	case 5:
		for (i = 0; i < 5; i++) {
			int16_t t = (int16_t)read_int();
			uint16_t v = (uint16_t)read_int();
			struct da_step *st = &motion.lift_profile[i];

			st->ticks = t;
			st->pad = (uint8_t)(v >> 8);
			st->da = (uint8_t)v;
		}
		break;
	case 6: {
		int16_t v;

		motion.solenoid_press_settle = (int16_t)read_int();
		v = motion.solenoid_press_settle;
		eeprom_write_word(v, 0x30002e);
		break;
	}
	case 7: {
		int16_t v;

		motion.solenoid_lift_settle = (int16_t)read_int();
		v = motion.solenoid_lift_settle;
		eeprom_write_word(v, 0x300032);
		break;
	}
	case 8: {
		int16_t v;

		motion.solenoid_prelift_delay = (int16_t)read_int();
		v = motion.solenoid_prelift_delay;
		eeprom_write_word(v, 0x300030);
		break;
	}
	case 9:
	case 10:
	case 11: {
		uint32_t k = (uint32_t)(op - 9);

		for (i = 0; i < 0x18; i++)
			motion.dir_force_trim[k * 0x18 + i] = (int8_t)read_int();
		break;
	}
	case 12:
		/* 0xFFC386.. = media_force_pct[1..14] */
		for (i = 0; i < 13; i++)
			motion.media_force_pct[1 + i] = (int8_t)read_int();
		break;
	case 13: {
		int16_t a, b;

		reply_begin(1);
		a = motion.da_last_level;	/* 0xffb126 */
		b = motion.da_last_force;	/* 0xffb124 */
		reply_number_comma(5, (int32_t)a);
		reply_number_end(5, (int32_t)b);
		break;
	}
	default:
		break;
	}
}

/* 0x19758 `c`: X backlash. */
void
svc_c_motion_param(void)
{
	motion.backlash_x = (int16_t)read_int();
}

/*
 * 0x19764 `h`: new start speed, then falls into motion_build_profile (0x19780) with the
 * current up/down speeds.
 */
int32_t
svc_h_speed_profile(void)
{
	uint32_t speeds;

	motion.start_speed = (int16_t)read_int();
	speeds = (uint32_t)(uint16_t)motion.speed_up << 16 | (uint32_t)(uint16_t)motion.speed_down;
	return motion_build_profile(speeds);
}

/* 0x1d698: `op 0,v` sets, `op 1` queries the X backlash (no caller in 2.30). */
void
svc_param_b620(void)
{
	switch (svc_op()) {
	case 0:
		motion.backlash_x = (int16_t)read_int();
		break;
	case 1: {
		int16_t v;

		reply_begin(1);
		v = motion.backlash_x;
		reply_number_end(5, (int32_t)v);
		break;
	}
	default:
		break;
	}
}

/* Magnitude of the sign-magnitude 64-bit number hi:lo. */
static uint64_t
mag64(int32_t hi, int32_t lo)
{
	uint64_t v = (uint64_t)(uint32_t)hi << 32 | (uint32_t)lo;

	if (hi < 0)
		return -v;
	return v;
}

/*
 * 0x1631a: compare the magnitudes of two sign-magnitude 64-bit numbers (hi:lo), as the
 * original negates each 64-bit value when its high word is negative. Returns 1, 0 or -1.
 */
static int32_t
cmp64_magnitude(int32_t ahi, int32_t alo, int32_t bhi, int32_t blo)
{
	uint64_t a = mag64(ahi, alo);
	uint64_t b = mag64(bhi, blo);

	if (a > b)
		return 1;
	if (a < b)
		return -1;
	return 0;
}
