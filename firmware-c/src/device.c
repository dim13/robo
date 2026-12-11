/* F* commands, test cut, endless test plot, demo (device.c, notes/device.md). */
#include <string.h>

#include "cc100.h"

/* EEPROM (serial, reached through eeprom_* at 0x300000 + offset). */
#define EE_DIST_CORR_A	0x30001cL
#define EE_DIST_CORR_B	0x30001eL
#define EE_SPEED	0x300034L
#define EE_ACCEL	0x300035L
#define EE_FQ2		0x300036L
#define EE_ORIENT	0x300037L
#define EE_FQ3		0x300038L
#define EE_TRACK_PASSES	0x300039L
#define EE_MEDIA	0x30003aL
#define EE_FORCE	0x30003bL
#define EE_TRACK_OFF	0x30003cL

/* I/O port data register (8 bit); bit 4 drives the registration-mark sensor LED. */
#define PORT_FFFF06	0xffff06UL
#define SENSOR_LED	0x10
/* I/O port data register (8 bit), output bits (service `z`); bit 2 is set before the demo job. */
#define PORT_FFFF0E	0xffff0eUL
/* Write-only 16-bit latch: motor current (bits 3..2 X, 1..0 Y; 0xF = all windings off) and LEDs. */
#define LATCH_600010	0x600010UL

/*
 * Byte at receive pointer `ptr` when it does not point into the work buffer, or -1 (None).
 *
 * demo_run points rx_rd_ptr at the ROM job (0xDB9A..0xF096), i.e. at an absolute ROM
 * address, which can never collide with a work-buffer offset (< 0x1800). The receive side
 * must read through this function when rx_rd_ptr >= WORKBUF_SIZE, and must not apply the
 * ring-buffer wrap to such a pointer (the firmware compares absolute addresses, and a ROM
 * address is always below rx_buf_base + rx_buf_size). Outside the job the firmware would
 * read code bytes; this returns -1 there.
 */
int16_t
rx_rom_byte(uint32_t ptr)
{
	uint32_t o;

	if (ptr < DEMO_JOB_ADDR)
		return -1;
	o = ptr - DEMO_JOB_ADDR;
	if (o >= ROM_LEN(demo_job))
		return -1;
	return rom_demo_job[o];
}

/* FI burn-in constants (doubles at ROM 0x28D4C, 0x28D54, 0x28D5C, 0x28D64). */
#define FI_R_INNER	8000.0
#define FI_CENTRE	2000.0
#define FI_R_OUTER	28000.0

/* s16 of the FI tables at ROM address `addr`. */
static int16_t
fi_word(uint32_t addr)
{
	return (int16_t)be16(rom_fi_tables, addr - FI_TABLES_ADDR);
}

/* RAM private to this subsystem (none: its shared RAM lives in `g`). */
struct device_state device;

void
device_state_default(void)
{
	memset(&device, 0, sizeof device);
}

/* 0x0767a: FA, reply `%5d,%5d` of the distance corrections. */
void
cmd_FA_get_distance_corr(void)
{
	int16_t a, b;

	reply_begin(1);
	a = eeprom_read_word(EE_DIST_CORR_A);
	reply_number_comma(5, (int32_t)a);
	b = eeprom_read_word(EE_DIST_CORR_B);
	reply_number_end(5, (int32_t)b);
}

/* 0x076be: FBa,b, distance corrections -200..200, keeping the logical position. */
void
cmd_FB_set_distance_corr(void)
{
	int32_t dev[2] = { 0, 0 };
	int16_t a, b;

	if (g.orient_off_x != 0 || g.orient_off_y != 0) {
		int32_t x = g.orient_off_x, y = g.orient_off_y;

		g.orient_off_x = 0;
		g.orient_off_y = 0;
		apply_orientation(x, y, dev);
		distcorr_to_user(dev);
	}
	a = (int16_t)read_int();
	if (a < -200)
		a = -200;
	else if (a > 200)
		a = 200;
	b = (int16_t)read_int();
	if (b < -200)
		b = -200;
	else if (b > 200)
		b = 200;
	eeprom_write_word(a, EE_DIST_CORR_A);
	eeprom_write_word(b, EE_DIST_CORR_B);
	load_axis_correction();
	sync_device_pos();
	if (dev[0] != 0 || dev[1] != 0) {
		distcorr_to_device(dev);
		if (g.landscape != 0) {
			int32_t t = dev[1];

			dev[1] = dev[0];
			dev[0] = g.page_width - t;
		}
		g.orient_off_x = dev[0];
		g.orient_off_y = dev[1];
	}
}

/* 0x07832: FJ, make the current position the origin (multiple of 20 units). */
void
cmd_FJ(void)
{
	int32_t x, y;

	hook_nop();
	motion_flush();
	wait_motion_done();
	regmark_clear_transform();
	g.regmark_off_y = 0;
	g.regmark_off_x = 0;
	g.orient_off_y = 0;
	g.orient_off_x = 0;
	sync_device_pos();
	/*
	 * The firmware reads 0xFFB544/0xFFB548, written by device_to_logical as rm_last_x/y
	 * before the orientation and mark offsets are subtracted. Both offsets were just
	 * cleared and the transform is off, so rm_last_x/y hold the same values here.
	 */
	x = g.rm_last_x / 20 * 20;
	y = g.rm_last_y / 20 * 20;
	/*
	 * The rest is an inline copy of set_area_extent (0x7984): 0xFFB51C/20 = 0xFFB514/18
	 * minus (x, y) (both landscape branches are identical), zero -> 1, origin_reset(1),
	 * orient_off = (x, y), sync_device_pos().
	 */
	set_area_extent(x, y);
}

/* 0x07a3a: FL, reply the media mode. */
void
cmd_FL_get_media_mode(void)
{
	reply_begin(2);
	reply_number_end(6, (int32_t)(int8_t)g.media_mode);
}

/* 0x07a64: FMn, ignored while the registration transform is active. */
void
cmd_FM_set_media_mode(void)
{
	int32_t n = read_int();
	uint8_t mode = (uint8_t)(n != 0);

	if (g.regmark_active == 0)
		set_media_mode(mode);
}

/* 0x07aa4: mode 0 = paper (5 mm Y offset, 190 mm), mode 1 = mat (no offset, 200 mm). */
void
set_media_mode(uint8_t mode)
{
	int32_t x, y, pos[2];
	bool had_pos;

	if (g.media_mode == mode)
		return;
	hook_nop();
	motion_flush();
	wait_motion_done();
	x = g.orient_off_x;
	y = g.orient_off_y;
	had_pos = x != 0 || y != 0;
	g.media_mode = mode;
	if (g.media_mode == 0) {
		int32_t *w;

		g.motor_y_bias = 1000;
		g.page_width = 38000L;
		w = g.landscape == 0 ? &y : &x;
		*w = *w - 1000;
		if (*w < 0)
			*w = 0;
		else if (g.page_width < *w)
			*w = g.page_width - 1;
	} else {
		g.motor_y_bias = 0;
		g.page_width = 40000L;
		if (g.landscape == 0)
			y = y + 1000;
		else
			x = x + 1000;
	}
	page_limits_update();
	pen_reset();
	page_limits_apply(1);
	pos[0] = 0;
	pos[1] = 0;
	motion_get_pos_wait(pos);
	g.motor_target_x = pos[0];
	g.motor_target_y = pos[1];
	sync_device_pos();
	if (had_pos)
		set_area_extent(x, y);
}

/* 0x07c82: FO[len], page length; 0 or missing = 1000 mm. */
void
cmd_FO_page_length(void)
{
	int32_t n = end_of_params() == 0 ? read_coord() : 0;

	if (g.regmark_active == 0) {
		g.page_length = n == 0 ? 200000L : n;
	} else {
		/* only for manual mark search in landscape */
		if (((uint8_t)(g.regmark_cfg >> 8) & 0x30) != 0x10 || g.landscape == 0)
			return;
		g.page_length = n + g.regmark_feed_origin;
	}
	g.mach_xmin = 0;
	g.mach_ymin = 0;
	g.mach_xmax = g.page_length;
	g.mach_ymax = g.page_width;
	g.page_set = 1;
}

/* 0x07d46: FQn, query stored parameters. */
void
cmd_FQ_query(void)
{
	int32_t n = read_int();

	if ((uint8_t)(n >> 8) != 0)
		return;
	switch ((uint8_t)n) {
	case 0: {
		uint16_t v;

		reply_begin(1);
		v = eeprom_read_byte(EE_SPEED);
		if (v == 0 || v > 10)
			v = 10;
		reply_number_end(5, (int32_t)(int16_t)v);
		break;
	}
	case 1: {
		uint16_t v;

		reply_begin(1);
		v = eeprom_read_byte(EE_ACCEL);
		if (v == 0 || v > 3)
			v = 3;
		reply_number_end(5, (int32_t)(int16_t)v);
		break;
	}
	case 2: {
		uint16_t v;

		reply_begin(1);
		v = eeprom_read_byte(EE_FQ2);
		if (v > 0x2d)
			v = 0;
		reply_number_end(5, (int32_t)(int16_t)v);
		break;
	}
	case 3: {
		uint8_t v;

		reply_begin(1);
		v = eeprom_read_byte(EE_FQ3);
		reply_number_end(5, (int32_t)v);
		break;
	}
	case 4: {
		uint8_t v;

		reply_begin(1);
		v = eeprom_read_byte(EE_ORIENT);
		reply_number_end(5, (int32_t)v);
		break;
	}
	case 5:
		reply_begin(1);
		reply_number_end(5, (int32_t)(int8_t)g.regmark_active);
		break;
	default:
		break;
	}
}

/* 0x07ec8: FV, reply the media type (0 or > 13 reported as 13). */
void
cmd_FV_get_media(void)
{
	uint16_t v;

	reply_begin(1);
	v = eeprom_read_byte(EE_MEDIA);
	if (v == 0 || v > 0xd)
		v = 0xd;
	reply_number_end(5, (int32_t)(int16_t)v);
}

/* 0x07f1a: FWn, media type 1..13. */
void
cmd_FW_set_media(void)
{
	uint16_t n = (uint16_t)read_int();

	if ((int16_t)n < 1 || (int16_t)n > 0xd)
		n = 0xd;
	motion_flush();
	if (n != (uint16_t)eeprom_read_byte(EE_MEDIA))
		eeprom_write_byte((uint8_t)n, EE_MEDIA);
	g.media_type = (uint8_t)n;
}

/* 0x07f7a: FXn[,m], cutting force 1..30, m ignored. */
void
cmd_FX_force(void)
{
	int16_t n;

	motion_flush();
	n = (int16_t)read_int();
	read_int();
	if (n < 1)
		n = 1;
	if (n > 0x1d)
		n = 0x1e;
	g.cut_force = n;
	if ((uint16_t)g.cut_force != (uint16_t)eeprom_read_byte(EE_FORCE))
		eeprom_write_byte((uint8_t)g.cut_force, EE_FORCE);
	g.pen_params_dirty = 1;
	pen_select_hook();
	apply_pen_params();
	apply_force();
}

/* Jog test speed profiles of demo_run. */
#define DEMO_F	0x640064UL
#define DEMO_M	0x320032UL
#define DEMO_S	0x10001UL

/* One step of the demo jog test: (speed profile, target in mm); prof 0 = None. */
struct demo_step {
	uint32_t prof;
	int32_t x, y;
};

#define DEMO_DRAIN	{ 0, 0, 0 }

static const struct demo_step demo_seq[] = {
	{ DEMO_F, 10, 10 }, { DEMO_M, 0, 10 }, { DEMO_F, 3, 10 }, { DEMO_S, 0, 10 }, DEMO_DRAIN,
	{ DEMO_F, -3, 10 }, { DEMO_S, 0, 10 }, DEMO_DRAIN,
	{ DEMO_F, 10, 10 }, { DEMO_M, 10, 0 }, { DEMO_F, 10, 3 }, { DEMO_S, 10, 0 }, DEMO_DRAIN,
	{ DEMO_F, 10, -3 }, { DEMO_S, 10, 0 }, DEMO_DRAIN,
	{ DEMO_F, 260, 10 }, { DEMO_M, 270, 10 }, { DEMO_F, 267, 10 }, { DEMO_S, 270, 10 }, DEMO_DRAIN,
	{ DEMO_F, 273, 10 }, { DEMO_S, 270, 10 }, DEMO_DRAIN,
	{ DEMO_F, 270, 10 }, { DEMO_M, 270, 0 }, { DEMO_F, 270, 3 }, { DEMO_S, 270, 0 }, DEMO_DRAIN,
	{ DEMO_F, 270, -3 }, { DEMO_S, 270, 0 }, DEMO_DRAIN,
	{ DEMO_F, 10, 170 }, { DEMO_M, 10, 180 }, { DEMO_F, 10, 177 }, { DEMO_S, 10, 180 }, DEMO_DRAIN,
	{ DEMO_F, 10, 183 }, { DEMO_S, 10, 180 }, DEMO_DRAIN,
	{ DEMO_F, 10, 180 }, { DEMO_M, 0, 180 }, { DEMO_F, 3, 180 }, { DEMO_S, 0, 180 }, DEMO_DRAIN,
	{ DEMO_F, -3, 180 }, { DEMO_S, 0, 180 }, DEMO_DRAIN,
};

/* 0x0d512: mechanical self test, then play the ROM GP-GL job through gpgl_loop. */
void
demo_run(void)
{
	uint16_t i;
	uint8_t p;

	g.demo_mode = 1;
	/* save_return_addr (0x1f644) stores the return address in 0xFFEFBA, never read. */
	move_mm(0, 0);
	motion_drain();
	/* all motor windings off, then wait until both motors have cooled down */
	g.port600010_shadow = 0xf;
	wr16(LATCH_600010, (uint16_t)g.port600010_shadow);
	while (g.heat_x > 100 || g.heat_y > 100)
		delay_ticks(10);
	for (i = 0; i < 8; i++) {
		g.pen_speed[i] = 10;
		g.pen_tab_b426[i] = 1;
		g.pen_force[i] = 1;
		g.pen_cutter_offset[i] = 0;
		g.pen_cutter_q[i] = 1;
		g.pen_blade_rot[i] = 30000;
		g.pen_FE[i] = 0;
		g.pen_FF_a[i] = 2;
		g.pen_FF_b[i] = 2;
	}
	g.fk_flag = 0;
	g.force_table[1] = 0x32;
	g.force_table[2] = 0x32;
	g.force_table[3] = 0x32;
	g.regmark_scan_mode = 1;
	p = rd8(PORT_FFFF06);
	wr8(PORT_FFFF06, (uint8_t)(p | SENSOR_LED));

	/*
	 * Jog test: (speed profile, target in mm); None = drain + delay_ticks(100).
	 * Every profile call also passes r1 = 3000 (see report).
	 */
	for (i = 0; i < sizeof demo_seq / sizeof demo_seq[0]; i++) {
		const struct demo_step *step = &demo_seq[i];

		if (step->prof != 0) {
			motion_build_profile(step->prof);
			move_mm(step->x, step->y);
		} else {
			motion_drain();
			delay_ticks(100);
		}
	}

	p = rd8(PORT_FFFF06);
	wr8(PORT_FFFF06, (uint8_t)(p & ~SENSOR_LED));
	g.regmark_scan_mode = 0;
	apply_pen_params();
	p = rd8(PORT_FFFF0E);
	wr8(PORT_FFFF0E, (uint8_t)(p | 0x04));
	/* Point the parser at the ROM job (see rx_rom_byte). */
	g.rx_rd_ptr = DEMO_JOB_ADDR;
	g.rx_count = (int32_t)(DEMO_JOB_END - DEMO_JOB_ADDR);
	gpgl_loop();
}

/* 0x0ff4e: FG, firmware version. */
void
cmd_FG_version(void)
{
	uint16_t i;

	reply_begin(3);
	for (i = 0; i < sizeof rom_version; i++)
		reply_putc(rom_version[i]);
	reply_putc(g.term1);
	if (g.term1 != g.term2)
		reply_putc(g.term2);
	reply_send();
}

/* 0x14068: 10 mm square with a triangle inside, at the current position. */
void
draw_test_cut_mark(void)
{
	int32_t x = g.cur_x;
	int32_t y = g.cur_y;

	plot_solid(x + 200, y + 400, 0);
	plot_solid(x + 1800, y + 400, 1);
	plot_solid(x + 1000, y + 1800, 1);
	plot_solid(x + 200, y + 400, 1);
	plot_solid(x, y, 0);
	plot_solid(x + 2000, y, 1);
	plot_solid(x + 2000, y + 2000, 1);
	plot_solid(x, y + 2000, 1);
	plot_solid(x, y, 1);
	plot_solid(x, y, 0);
	wait_motion_done();
	sync_device_pos();
}

/* 0x141d2: FH, test cut, then step 10.5 mm along feed. */
void
cmd_FH_test_cut(void)
{
	int32_t x, y;

	sync_device_pos();
	x = g.cur_x;
	y = g.cur_y;
	g.pending_up = 0;
	draw_test_cut_mark();
	plot_solid(x + 0x834, y, 0);
	motion_flush();
	sync_device_pos();
	tool_set(0);
	pen_return_to_saved();
	motion_drain();
}

/* 0x14246: FI, endless burn-in plot. Never returns. */
void
cmd_FI_test_plot_loop(void)
{
	for (;;) {
		int32_t c, x, y;
		uint32_t i, j;

		wait_motion_done();
		/* 91 radial strokes, 0..90 degrees */
		for (c = 0; c <= 0x5a; c++) {
			float sc[2] = { 0.0f, 0.0f };

			wait_motion_done();
			angle_to_sincos(c * 1000, sc);
			x = (int32_t)((double)sc[1] * FI_R_INNER + FI_CENTRE);
			y = (int32_t)((double)sc[0] * FI_R_INNER + FI_CENTRE);
			plot_solid(x, y, 0);
			x = (int32_t)((double)sc[1] * FI_R_OUTER + FI_CENTRE);
			y = (int32_t)((double)sc[0] * FI_R_OUTER + FI_CENTRE);
			plot_solid(x, y, 1);
		}
		/* two zig-zags (start points at 0x28D6C, steps at 0x28D74) */
		for (i = 0; i < 2; i++) {
			wait_motion_done();
			x = (int32_t)fi_word(0x28d6cUL + 4 * i) * 10;
			y = (int32_t)fi_word(0x28d6eUL + 4 * i) * 10;
			plot_solid(x, y, 0);
			for (j = 0; j < 7; j++) {
				int32_t d = (int32_t)fi_word(0x28d74UL + 2 * j) * 10;

				y = y + d;
				x = x + d;
				plot_solid(x, y, 1);
				if (i != 0) {
					x = x + d;
					y = y - d;
				} else {
					x = x - d;
					y = y + d;
				}
				plot_solid(x, y, 1);
			}
		}
		/* 12-segment polyline (relative steps at 0x28D82) */
		wait_motion_done();
		y = 24000;
		x = 34000L;
		plot_solid(x, y, 0);
		for (i = 0; i < 0xc; i++) {
			x = x + (int32_t)fi_word(0x28d82UL + 4 * i) * 10;
			y = y + (int32_t)fi_word(0x28d84UL + 4 * i) * 10;
			plot_solid(x, y, 1);
		}
		wait_motion_done();
		burnin_circles(33000L);
		burnin_circles(73000L);
		burnin_rect(33000L);
		wait_motion_done();
		/* six 40 mm lines in line types 0..5 */
		y = 22000;
		for (c = 0; c < 6; c++) {
			plot_solid(52000L, y, 0);
			set_line_type((int16_t)c, 2000);
			plot_linetype(60000L, y, 1);
			y -= 0x640;
		}
		set_line_type(0, 2000);
		wait_motion_done();
		plot_solid(48000L, 11000, 0);
		wait_motion_done();
	}
}

/* 0x148ce: FT, pen-up move to the origin. */
void
cmd_FT_origin(void)
{
	plot_to(0, 0, 0);
}

/*
 * Word at 0xFFB434 + 2·cur_pen (pen_force[cur_pen - 1]; pen 0 reads the last entry of
 * the table at 0xFFB426).
 */
static int16_t
pen_force_of_cur(void)
{
	if (g.cur_pen >= 1 && g.cur_pen <= 8)
		return g.pen_force[g.cur_pen - 1];
	if (g.cur_pen == 0)
		return g.pen_tab_b426[7];
	/* TODO: other pen numbers read unrelated RAM in the firmware */
	return 0;
}

/* 0x148e8: FUlen,w, track-enhancing feed back and forth over `len`. */
void
cmd_FU_track_feed(void)
{
	int32_t len = read_coord();
	uint8_t passes;
	bool feed;
	int8_t i;

	read_coord();
	if (g.cut_force < 1) {
		if (pen_force_of_cur() != 3)
			return;
	} else if (g.cut_force < 0x13) {
		return;
	}
	if (g.track_enhance_off == 1)
		return;
	passes = eeprom_read_byte(EE_TRACK_PASSES);
	if (passes == 0)
		return;
	feed = g.regmark_active == 0 ||
	    (((uint8_t)(g.regmark_cfg >> 8) & 0x30) == 0x10 && g.landscape != 0);
	if (feed) {
		int32_t p[2];

		p[0] = len;
		p[1] = 0;
		distcorr_to_user(p);
		len = p[0];
		pen_save_position();
		motion_build_profile(0x640064UL);
		i = 0;
		while (i < (int8_t)passes) {
			motion_line(-g.feed_total, 0, 0);
			motion_line(len - g.feed_total, 0, 0);
			i = (int8_t)(i + 1);
		}
		motion_line(-g.feed_total, 0, 0);
		pen_return_to_saved();
		wait_motion_done();
		apply_pen_params();
	} else {
		/* registration active: shuttle between the stored mark-area corners */
		motion_build_profile(0x640064UL);
		i = 0;
		while (i < (int8_t)passes) {
			device_plot(g.rm_area_xmin, g.rm_area_ymin, 0);
			pen_return_to_saved();
			if (g.landscape == 0)
				device_plot(g.rm_area_xmax, g.rm_area_ymin, 0);
			else
				device_plot(g.rm_area_xmin, g.rm_area_ymax, 0);
			pen_return_to_saved();
			i = (int8_t)(i + 1);
		}
		device_plot(g.rm_last_x, g.rm_last_y, 0);
		motion_flush();
		apply_pen_params();
	}
}

/* 0x14b12: FYn, 1 = track enhancing off. */
void
cmd_FY_track_enhance(void)
{
	uint8_t v;

	g.track_enhance_off = (uint8_t)(read_int() != 0);
	v = eeprom_read_byte(EE_TRACK_OFF);
	if ((int16_t)(int8_t)g.track_enhance_off != (int16_t)v)
		eeprom_write_byte(g.track_enhance_off, EE_TRACK_OFF);
}

/* 0x201f8: FN[n], orientation, persisted. */
void
cmd_FN_orientation(void)
{
	int32_t n = end_of_params() == 0 ? read_int() : 0;
	int32_t l = n != 0;

	if ((int32_t)eeprom_read_byte(EE_ORIENT) != l)
		eeprom_write_byte((uint8_t)l, EE_ORIENT);
	set_orientation((uint8_t)l);
}
