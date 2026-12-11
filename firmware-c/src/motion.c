/*
 * Motion planner, speed profiles, stepper interrupts, solenoid force, jog, pen selection
 * (firmware/src/motion.rs).
 *
 * Transcribed from the H8S disassembly of 0x14b5e, 0x178c4..0x18626, 0x19780..0x1c146 and
 * 0x1ed42..0x1f3ea (the Ghidra decompile inverts every `btst`; the disassembly was followed).
 *
 * Units: one motor count is one half-step (0.05 mm); the TPU counts at phi/1 = 16 MHz; speeds
 * are in mm/s, acceleration in mm/s^2.
 */
#include <math.h>
#include <string.h>

#include "cc100.h"

/* ---- hardware ---- */

/*
 * DA_SOLENOID (D/A channel 0 data, solenoid drive), MSTPCRA (bit 5 = TPU stopped), PORT_FF0E
 * (bit 1 set, bit 2 cleared by solenoid_init), TPU_TSTR (bit 1 = X counter runs, bit 2 = Y),
 * TPU_X_TCNT, TPU_Y_TCNT, LATCH_CURRENT (motor current latch: bits 3..2 X, bits 1..0 Y; 00 full,
 * 01 medium, 10 hold/low, 11 off) and USB_IER are in state.h.
 */
/* D/A control (DACR): 0x40 = output 0 enabled. */
#define DA_CONTROL	0xfffdaeUL
/* Module stop control C: bit 5 cleared by `solenoid_init` (D/A). */
#define MSTPCRC		0xfffdeaUL
#define TPU_X_TCR	0xffff20UL
#define TPU_X_TIER	0xffff24UL
#define TPU_X_TSR	0xffff25UL
#define TPU_X_TGRA	0xffff28UL
#define TPU_Y_TCR	0xffff30UL
#define TPU_Y_TIER	0xffff34UL
#define TPU_Y_TSR	0xffff35UL
#define TPU_Y_TGRA	0xffff38UL
/* X phase latch (16-bit write of a `step_phase_table` entry). */
#define LATCH_STEP_X	0x600008UL
/* Y phase latch. */
#define LATCH_STEP_Y	0x600000UL
/* USB interrupt enable register byte 0xC000C5: bit 2 = bit 18 = bulk OUT. */
#define USB_IER_B2	0xc000c5UL

/* TIER: TGIEA (compare-A interrupt) plus the reserved bit 6 that reads 1. */
#define TIER_RUN	((uint8_t)0x41)
#define TIER_STOP	((uint8_t)0x40)
/* TCR: CCLR = 001 (clear TCNT on TGRA compare match), clock phi/1. */
#define TCR_PHI1_CLEAR_ON_TGRA	((uint8_t)0x20)

/* Periods at or above this do not fit TGRA ... */
#define PERIOD_MAX	((int32_t)0xf06e)
/* ... and are counted down in chunks of this size. */
#define PERIOD_CHUNK	((int32_t)60000)
#define PERIOD_MIN	((int32_t)0x212)
#define ACCEL		((int16_t)3000)
#define RAMP_MAX	((int16_t)40)
#define CORNER_STOP	((int16_t)250)
#define TURN_FULL	((int16_t)1800)

struct motion_state motion;

static int16_t blend_junction(uint16_t h, const struct segment *cur, int16_t n, int32_t tn,
    int32_t cruise, int16_t turn);
static void set_jog_left(uint8_t a, int32_t v);
static uint8_t da_byte(struct da_step s, uint32_t o);

static struct da_step
da_step_at(uint32_t addr)
{
	uint32_t o = addr - INIT_DATA_ADDR;
	struct da_step s;

	s.ticks = (int16_t)be16(rom_init_data, o);
	s.pad = rom_init_data[o + 2];
	s.da = rom_init_data[o + 3];
	return s;
}

static uint8_t
init_byte(uint32_t addr)
{
	return rom_init_data[addr - INIT_DATA_ADDR];
}

static uint16_t
init_word(uint32_t addr)
{
	return be16(rom_init_data, addr - INIT_DATA_ADDR);
}

void
motion_state_default(void)
{
	uint16_t p, l, i;

	memset(&motion, 0, sizeof motion);
	for (p = 0; p < 2; p++)
		for (l = 0; l < 3; l++)
			for (i = 0; i < 5; i++)
				motion.press_profiles[p][l][i] = da_step_at(0xffc2f0UL +
				    ((uint32_t)p * 0x3c + (uint32_t)l * 0x14 + (uint32_t)i * 4));
	for (i = 0; i < 5; i++)
		motion.lift_profile[i] = da_step_at(0xffc368UL + (uint32_t)i * 4);
	for (i = 0; i < 14; i++)
		motion.media_force_pct[i] = (int8_t)init_byte(0xffc385UL + i);
	for (i = 0; i < 32; i++)
		motion.step_phase_table[i] = init_word(0xffc3a2UL + (uint32_t)i * 2);
	for (i = 0; i < 32; i++)
		motion.corner_speed_tab[i] = (int16_t)init_word(0xffc3e2UL + (uint32_t)i * 2);
	motion.ramp_steps_max = (int32_t)init_u32(0xffc39eUL);
}

/* ---- arithmetic helpers (H8S runtime semantics) ---- */

/* `__divmodsi4`: signed 32-bit division, truncating. */
static int32_t
div32(int32_t a, int32_t b)
{
	if (b == 0) {
		/* TODO: the runtime's result for a zero divisor is unknown; the planner never divides by 0. */
		return 0;
	}
	if (b == -1)
		return -a;
	return a / b;
}

/* `divxs.w`: 32/16 signed division, 16-bit quotient. */
static int16_t
divxs(int32_t a, int16_t b)
{
	if (b == 0)
		return 0;
	if (b == -1)
		return (int16_t)-a;
	return (int16_t)(a / b);
}

/*
 * long x int as the compiler emits it: negate both when the int is negative, then multiply the
 * magnitudes, keeping the low 32 bits.
 */
static int32_t
mul32x16(int32_t a, int16_t b)
{
	if (b < 0) {
		a = -a;
		b = (int16_t)-b;
	}
	return (int32_t)((uint32_t)a * (uint32_t)(uint16_t)b);
}

/* Path length without a square root: max*(1 + ~0.41 (min/max)^2), error < 1 %. */
static int32_t
approx_len(int32_t dx, int32_t dy)
{
	int32_t hi, lo, r, m, f;

	if (dx >= dy) {
		hi = dx;
		lo = dy;
	} else {
		hi = dy;
		lo = dx;
	}
	if (hi == 0)
		return 0;
	r = div32((int32_t)((uint32_t)lo << 8), hi);
	m = r * 0x16d + 0x3b00;
	f = (int32_t)(int16_t)(uint16_t)(((uint32_t)m * (uint32_t)r) >> 16) + 0x400;
	return (int32_t)((uint32_t)f * (uint32_t)hi) >> 10;
}

/* Current bits for the X field (bits 3..2) from a cruise period in timer counts. */
static uint16_t
current_bits_x_segment(int32_t period)
{
	if (period > 80000L)
		return 8; /* < 10 mm/s */
	else if (period > 16000)
		return 4; /* 10..50 mm/s */
	else
		return 0; /* full */
}

static int32_t
abs32(int32_t v)
{
	return v < 0 ? -v : v;
}

static int16_t
abs16(int16_t v)
{
	return (int16_t)(v < 0 ? -v : v);
}

/* ---- small helpers ---- */

/* `speed_ramp` as the flat long array the firmware indexes. */
static int32_t
rt(int32_t i)
{
	if (i >= 0 && i < SPEED_RAMP_LONGS)
		return motion.speed_ramp[i];
	/* TODO: past the table the firmware reads unrelated RAM; never happens with N < 40. */
	return 0;
}

static int32_t ramp_interp(int32_t i, int32_t frac, bool round);

/* Ramp time at a 10-bit fractional path index (planner variant, 32-bit difference). */
static int32_t
ramp_time_at(int32_t pos, bool round)
{
	int32_t i = (pos >> 9) & 0xfffeL;

	return ramp_interp(i, pos & 0x3ff, round);
}

/* `T[i/2] + (T[i/2+1] - T[i/2])*frac >> 10` with `i` a flat long index. */
static int32_t
ramp_interp(int32_t i, int32_t frac, bool round)
{
	int32_t t0 = rt(i);
	int32_t p = (rt(i + 2) - t0) * frac;

	if (round)
		p += 0x200;
	return (p >> 10) + t0;
}

/* Interrupt variant (0x14c2c): the time difference is taken in 16 bits. */
static int32_t
ramp_time_at_isr(int32_t pos)
{
	int32_t i = (pos >> 9) & 0xfffeL;
	int32_t t0 = rt(i);
	uint32_t d = (uint16_t)((uint16_t)rt(i + 2) - (uint16_t)t0);
	int32_t p = (int32_t)(d * (uint32_t)(pos & 0x3ff) + 0x200);

	return t0 + (p >> 10);
}

static bool
motors_idle(void)
{
	return g.motor_busy_x == 0 && g.motor_busy_y == 0;
}

static int16_t
ax_state(uint8_t a)
{
	if (a == 0)
		return g.motor_busy_x;
	else
		return g.motor_busy_y;
}

static void
set_ax_state(uint8_t a, int16_t v)
{
	if (a == 0)
		g.motor_busy_x = v;
	else
		g.motor_busy_y = v;
}

static void
bclr8(uint32_t addr, uint8_t bit)
{
	uint8_t v = rd8(addr);

	wr8(addr, (uint8_t)(v & ~(1u << bit)));
}

static void
bset8(uint32_t addr, uint8_t bit)
{
	uint8_t v = rd8(addr);

	wr8(addr, (uint8_t)(v | (1u << bit)));
}

static void
write_current(void)
{
	uint16_t v = (uint16_t)g.port600010_shadow;

	wr16(LATCH_CURRENT, v);
}

/*
 * Byte of the RAM block 0xffc230..0xffc4cc that holds the solenoid tables, for the indexed
 * reads that can leave their arrays.
 */
static uint8_t
data_byte(uint32_t addr)
{
	uint32_t o;
	struct da_step s;

	if (addr >= 0xffc2f0UL && addr <= 0xffc367UL) {
		o = addr - 0xffc2f0UL;
		s = motion.press_profiles[o / 0x3c][(o % 0x3c) / 0x14][(o % 0x14) / 4];
		return da_byte(s, o % 4);
	}
	if (addr >= 0xffc368UL && addr <= 0xffc37bUL) {
		o = addr - 0xffc368UL;
		return da_byte(motion.lift_profile[o / 4], o % 4);
	}
	if (addr >= 0xffc37cUL && addr <= 0xffc383UL) {
		o = addr - 0xffc37cUL;
		if (o % 2 == 0)
			return (uint8_t)((uint16_t)g.force_table[o / 2] >> 8);
		return (uint8_t)g.force_table[o / 2];
	}
	if (addr >= 0xffc385UL && addr <= 0xffc392UL)
		return (uint8_t)motion.media_force_pct[addr - 0xffc385UL];
	if (addr >= 0xffc230UL && addr <= 0xffc4cbUL) {
		/* TODO: RAM owned by other modules; its reset value is used. */
		return init_byte(addr);
	}
	return 0;
}

static uint16_t
data_word(uint32_t addr)
{
	return (uint16_t)((uint16_t)data_byte(addr) << 8 | data_byte(addr + 1));
}

/* High (o == 0) or low byte of a big-endian 16-bit value. */
static uint8_t
be_byte(int16_t v, uint32_t o)
{
	return o == 0 ? (uint8_t)((uint16_t)v >> 8) : (uint8_t)v;
}

/*
 * `dir_force_trim` byte at offset `off` from 0xffbbd8. A force level of 0 reads the bytes
 * before the table (corner_ramp_idx, motion_loading, motion_pen_state, jog_dir_x/y).
 */
static int8_t
dir_trim_byte(int32_t off)
{
	uint32_t addr, o;
	uint8_t b;

	if (off >= 0 && off < 72)
		return motion.dir_force_trim[off];
	addr = (uint32_t)(0xffbbd8L + off);
	if (addr >= 0xffbb92UL && addr <= 0xffbbd1UL) {
		o = addr - 0xffbb92UL;
		b = be_byte(motion.corner_ramp_idx[o / 2], o % 2);
	} else if (addr >= 0xffbbd2UL && addr <= 0xffbbd3UL)
		b = be_byte(motion.motion_loading, addr - 0xffbbd2UL);
	else if (addr >= 0xffbbd4UL && addr <= 0xffbbd5UL)
		b = be_byte(motion.motion_pen_state, addr - 0xffbbd4UL);
	else if (addr == 0xffbbd6UL)
		b = g.jog_dir_x;
	else if (addr == 0xffbbd7UL)
		b = g.jog_dir_y;
	else {
		/* TODO: force levels above 3 read unrelated RAM after the table. */
		b = 0;
	}
	return (int8_t)b;
}

/* Plan the pending point and wait until the ring is empty (inline in motion_line_to). */
static void
drain_ring(void)
{
	if (((motion.seg_head + 1) & 7) == motion.seg_tail && motors_idle())
		motion_start_next();
	if (g.last_target_x_bl != g.plan_pos_x || g.last_target_y != g.plan_pos_y)
		motion_plan_segment(g.last_target_x_bl, g.last_target_y, TURN_FULL);
	while (motion.seg_head != motion.seg_tail) {
		if (motors_idle())
			motion_start_next();
		else {
			idle();
			delay_ticks(1);
		}
	}
}

/* ---- top level ---- */

/* 0x1108a */
void
motion_flush(void)
{
	hook_nop();
	flush_deferred_segment();
	if (g.overcut_pending != 0) {
		cutoff_overcut_restore();
		g.overcut_pending = 0;
	}
	pen_return_to_saved();
	motion_drain();
}

/* ---- solenoid / force ---- */

/* 0x178c4 */
void
load_force_table(void)
{
	g.force_table[1] = eeprom_read_word(0x300008L);
	g.force_table[2] = eeprom_read_word(0x30000aL);
	g.force_table[3] = eeprom_read_word(0x30000cL);
}

/* 0x17900 */
int16_t
solenoid_init(void)
{
	bclr8(MSTPCRC, 5); /* D/A module on */
	wr8(DA_CONTROL, 0x40); /* DAOE0 */
	bset8(PORT_FF0E, 1);
	bclr8(PORT_FF0E, 2);
	wr8(DA_SOLENOID, 0);
	motion.solenoid_down = 0;
	motion.solenoid_ffb411 = 100;
	motion.solenoid_level = 0;
	motion.solenoid_press_settle = eeprom_read_word(0x30002eL);
	if (motion.solenoid_press_settle == 0)
		motion.solenoid_press_settle = 0x14;
	motion.solenoid_prelift_delay = eeprom_read_word(0x300030L);
	motion.solenoid_lift_settle = eeprom_read_word(0x300032L);
	if (motion.solenoid_lift_settle == 0)
		motion.solenoid_lift_settle = 0x46;
	return motion.solenoid_lift_settle;
}

/* 0x17992: empty hook. */
void
pen_select_hook(void)
{
}

/* Block USB bulk-OUT while the solenoid kicks. */
static void
rx_block(void)
{
	g.rx_blocked = 1;
	bclr8(USB_IER_B2, 2); /* bit 18 of 0xC000C4: bulk OUT interrupt off */
	g.usb_ier_shadow = rd32(USB_IER);
	g.usb_ier_shadow |= 10;
}

/* 0x17c1c: tool down with D/A `level`, or up when `level` is 0. */
uint8_t
solenoid_set(int16_t level)
{
	uint32_t i;
	int32_t idx, pct, lvl, sel, base, k;
	int16_t ticks;
	uint8_t da;

	if (level == 0) {
		if (motion.solenoid_prelift_delay != 0)
			delay_ticks(motion.solenoid_prelift_delay);
		rx_block();
		i = 0;
		while (i < 5) {
			ticks = (int16_t)data_word(0xffc368UL + i * 4);
			if (ticks == 0)
				break;
			da = data_byte(0xffc368UL + i * 4 + 3);
			wr8(DA_SOLENOID, da);
			delay_ticks(ticks);
			i++;
		}
		wr8(DA_SOLENOID, 0);
		g.rx_blocked = 0;
		delay_ticks(motion.solenoid_lift_settle);
		motion.solenoid_down = 0;
		motion.solenoid_level = 0;
		return 0;
	}
	if (g.blade_init_active == 0 && g.cut_force < 1) {
		idx = (int32_t)(int8_t)g.media_type;
		pct = (int32_t)(int8_t)data_byte((uint32_t)(0xffc385L + idx));
		level = (int16_t)(level + divxs(pct * level, 100));
		if (level < 0)
			level = 0;
		if (level > 0xff)
			level = 0xff;
	}
	if (motion.solenoid_down == 1) {
		wr8(DA_SOLENOID, (uint8_t)level);
		motion.solenoid_level = level;
		return 1;
	}
	/* press profile row: low byte of force_level minus one */
	lvl = (int32_t)(int8_t)(uint8_t)((uint8_t)g.force_level - 1);
	rx_block();
	delay_ticks(1);
	sel = (int32_t)motion.press_profile_sel;
	base = 0xffc2f0L + sel * 0x3c + lvl * 0x14;
	k = 0;
	while (k < 5) {
		uint32_t a = (uint32_t)(base + k * 4);

		ticks = (int16_t)data_word(a);
		if (ticks == 0)
			break;
		da = data_byte(a + 3);
		wr8(DA_SOLENOID, da); /* kick */
		delay_ticks(ticks);
		k++;
	}
	g.rx_blocked = 0;
	wr8(DA_SOLENOID, (uint8_t)level); /* hold */
	motion.solenoid_level = level;
	delay_ticks(motion.solenoid_press_settle);
	motion.solenoid_down = 1;
	return 1;
}

/* ---- pens ---- */

/* 0x17e8e */
void
pen_reset(void)
{
	g.cur_pen = 1;
	pen_restore();
}

/* 0x17ea6: remember the tool tip as the pending pen-up target. */
int32_t
pen_save_position(void)
{
	if (motion.flush_inhibit == 0)
		flush_deferred_segment();
	if (g.pending_up & 1)
		return (int32_t)g.pending_up;
	g.pending_up |= 1;
	g.pending_up_x = g.cutoff_tip_x + g.home_off_x;
	g.pending_up_y = g.cutoff_tip_y + g.home_off_y;
	return g.pending_up_y;
}

/* 0x17f1e */
void
pen_restore(void)
{
	/* 0x17f12: empty hook */
	pen_return_to_saved();
}

/* 0x17f2e: move back to the saved position, if any. */
void
pen_return_to_saved(void)
{
	int32_t x, y;

	if (motion.flush_inhibit == 0)
		flush_deferred_segment();
	if (g.pending_up & 1) {
		g.pending_up = 0;
		x = g.pending_up_x - g.home_off_x;
		y = g.pending_up_y - g.home_off_y;
		motion_emit(x, y, 0);
		motion_drain();
	}
}

/* 0x17fac */
void
select_pen(int16_t pen)
{
	if (pen == g.cur_pen || pen < 0 || pen > 8)
		return;
	motion_flush();
	wait_motion_done();
	pen_save_position();
	g.cur_pen = pen;
	g.cur_tool = pen;
	apply_pen_params();
	g.pen_params_dirty = 1;
	pen_select_hook();
	g.tool_off_y = 0;
	g.tool_off_x = 0;
	select_pen_params();
	pen_return_to_saved();
	solenoid_set(0);
}

/* 0x18020: `!` level l gives l*10 mm/s for both pen states. */
void
apply_pen_params(void)
{
	int16_t p = g.cur_pen;
	uint16_t i;
	int16_t v;
	uint8_t lvl;
	uint32_t v10;

	if (p != 0) {
		i = (uint16_t)(p - 1) & 7;
		v = g.pen_speed[i];
		/* (the firmware also reads the word array after pen_speed x5 into dead locals) */
		lvl = (uint8_t)g.pen_force[i];
		set_force_level(lvl);
		v10 = (uint16_t)(v * 10);
		motion_build_profile(v10 << 16 | v10);
	}
	apply_force();
}

/* 0x180b2 */
void
apply_force(void)
{
	int16_t i = (int16_t)(g.cur_pen - 1);
	uint8_t lvl;

	if (i < 0)
		i = 0;
	lvl = (uint8_t)g.pen_force[i & 7];
	set_force_level(lvl);
}

/* 0x180ec: D/A value and press-profile level from the `*` level or the `FX` force. */
void
set_force_level(uint8_t level)
{
	int16_t cf, f[4];
	int32_t d;

	g.tool_state |= 0xf;
	cf = g.cut_force;
	memcpy(f, g.force_table, sizeof f);
	if (cf < 1) {
		g.force_da_value = force_level_value(level);
		g.force_level = (int16_t)(int8_t)level;
		return;
	}
	if (cf < 15) {
		d = (int32_t)(int16_t)(f[2] - f[1]) * (int16_t)(cf - 2);
		g.force_da_value = (int16_t)(f[1] + divxs(d, 8));
	} else {
		d = (int32_t)(int16_t)(f[3] - f[2]) * (int16_t)(cf - 10);
		g.force_da_value = (int16_t)(f[2] + divxs(d, 0x11));
	}
	if (cf < 7)
		g.force_level = 1;
	else if (cf < 0x13)
		g.force_level = 2;
	else
		g.force_level = 3;
}

/* 0x181da */
int16_t
force_level_value(uint8_t level)
{
	int8_t l = (int8_t)level;

	if (l < 0)
		l = 0;
	if (l > 3)
		l = 3;
	return g.force_table[l];
}

/* 0x1820a */
int16_t
force_hold_level(void)
{
	return g.force_table[3];
}

/* Common tail of the per-pen setters. */
static void
pen_params_changed(void)
{
	pen_save_position();
	select_pen_params();
	pen_return_to_saved();
	g.pen_params_dirty = 1;
	pen_select_hook();
}

/* 0x183c0 */
void
set_cutter_offset(int16_t offset)
{
	uint8_t b;
	uint16_t i;

	motion_flush();
	b = eeprom_read_byte(0x300036L);
	if ((uint16_t)offset != (uint16_t)b)
		eeprom_write_byte((uint8_t)offset, 0x300036L);
	for (i = 0; i < 8; i++)
		g.pen_cutter_offset[i] = offset;
	pen_params_changed();
}

/* 0x18440 */
void
set_cutter_offset_q(int16_t q)
{
	uint16_t i;

	motion_flush();
	for (i = 0; i < 8; i++)
		g.pen_cutter_q[i] = q;
	pen_params_changed();
}

/* 0x184a4 */
void
set_blade_rotation(int32_t angle100)
{
	uint16_t i;

	motion_flush();
	for (i = 0; i < 8; i++)
		g.pen_blade_rot[i] = angle100;
	pen_params_changed();
}

/* 0x1850a */
void
set_FE(int16_t on)
{
	uint8_t b;
	uint16_t i;

	motion_flush();
	b = eeprom_read_byte(0x300038L);
	if ((uint16_t)on != (uint16_t)b)
		eeprom_write_byte((uint8_t)on, 0x300038L);
	for (i = 0; i < 8; i++)
		g.pen_FE[i] = on;
	pen_params_changed();
}

/* 0x18598: `a` in the low word, `b` in the high word. */
void
set_FF(int32_t ab)
{
	uint16_t i;

	motion_flush();
	for (i = 0; i < 8; i++) {
		g.pen_FF_a[i] = (int16_t)ab;
		g.pen_FF_b[i] = (int16_t)(ab >> 16);
	}
	pen_params_changed();
}

/* 0x1860e */
void
select_pen_wrap(int16_t pen)
{
	select_pen(pen);
}

/* ---- speed profile ---- */

/* Ramp length: (v^2 - v0^2) taken in 16 bits, x10 in 32 bits, divxs by 3000; remainder to *rem. */
static int16_t
ramp_len(int16_t v, int16_t v0, int16_t *rem)
{
	uint16_t d = (uint16_t)((uint32_t)(uint16_t)v * (uint16_t)v -
	    (uint32_t)(uint16_t)v0 * (uint16_t)v0);
	int32_t p = (int32_t)(int16_t)d * 10;

	*rem = (int16_t)(p % ACCEL);
	return (int16_t)(p / ACCEL);
}

/*
 * 0x19780: build `speed_ramp` for the pen-down (low word) and pen-up (high word) speeds.
 * Returns 0xffff in the low word when the ramp would be 40 counts or longer.
 */
int32_t
motion_build_profile(uint32_t speeds)
{
	int16_t vd = (int16_t)(uint16_t)speeds;
	int16_t vu = (int16_t)(uint16_t)(speeds >> 16);
	int16_t v0 = motion.start_speed;
	int16_t vmax, n, rem, i, c;
	double a, x0, a0, s2, t;
	int32_t tv, pv, p;
	uint32_t k;

	motion.speed_down = vd;
	motion.speed_up = vu;
	motion.accel = ACCEL;
	if (vu > vd) {
		vmax = vu;
		if (vd < v0)
			v0 = vd;
	} else {
		vmax = vd;
		if (vu < v0)
			v0 = vu;
	}
	motion.speed_start = v0;
	n = ramp_len(vmax, v0, &rem);
	if (n >= RAMP_MAX)
		return (int32_t)((uint32_t)(uint16_t)rem << 16 | 0xffffUL);
	motion.ramp_steps = n;
	if (motion.ramp_steps_max < n)
		motion.ramp_steps_max = n;
	motion.ramp_steps_down = ramp_len(vd, v0, &rem);
	motion.ramp_steps_up = ramp_len(vu, v0, &rem);

	a = (double)ACCEL;
	x0 = (double)v0 / a; /* v0/A */
	a0 = x0 * x0;
	i = 0;
	while ((int32_t)i <= motion.ramp_steps + 8) {
		s2 = (((double)i + 0.5) / 10.0) / a; /* 2*s/A, s = (i+0.5)/20 mm */
		t = sqrt(a0 + s2) - x0; /* seconds from v0 */
		tv = (int32_t)(t * 16000000.0 + 0.5);
		pv = (int32_t)(2.048e8 / (a * t + (double)v0) + 0.5);
		k = (uint32_t)i * 2;
		if (k + 1 < SPEED_RAMP_LONGS) {
			motion.speed_ramp[k] = tv;
			motion.speed_ramp[k + 1] = pv;
		}
		i = (int16_t)(i + 1);
	}
	motion.ramp_time_down = rt(motion.ramp_steps_down * 2);
	motion.ramp_time_up = rt(motion.ramp_steps_up * 2);
	p = (int32_t)vd * 0x640;
	motion.max_subseg_down = p < 100000L ? p : 100000L;
	p = (int32_t)vu * 0x640;
	motion.max_subseg_up = p < 100000L ? p : 100000L;
	rem = 0;
	for (k = 0; k < 32; k++) {
		c = motion.corner_speed_tab[k];
		p = (int32_t)(int16_t)(c * 10) * c;
		motion.corner_ramp_idx[k] = (int16_t)(p / ACCEL);
		rem = (int16_t)(p % ACCEL);
	}
	return (int32_t)((uint32_t)(uint16_t)rem << 16);
}

/* ---- planner ---- */

/* 0x19acc: plan the pending point and wait until everything has moved. */
void
motion_drain(void)
{
	drain_ring();
	while (!motors_idle()) {
		idle();
		delay_ticks(1);
	}
}

/* 0x19b9c: queue a move to (x, y) in counts. Returns the direction in 0.1 degree. */
int16_t
motion_line_to(int32_t x, int32_t y, int16_t pen_down)
{
	int16_t pen, dir, turn, want, step;
	int32_t dx, dy, tx, ty;

	idle_timer_reset();
	pen = pen_down != 0;
	if (pen != motion.motion_pen_state) {
		/* inline drain without the final wait for the motors */
		drain_ring();
		motion.motion_pen_state = pen;
	}
	dx = (int32_t)motion.backlash_cur - g.plan_pos_x + x;
	dy = y - g.plan_pos_y;
	dir = atan_tenths(dy, dx);
	if (dx == 0 && dy == 0)
		return 0;
	if (motion.seg_head == motion.seg_tail)
		turn = TURN_FULL;
	else {
		turn = (int16_t)(dir - motion.last_dir_tenths);
		if (turn < 0)
			turn = (int16_t)-turn;
		if (turn > 1800 && turn <= 3600)
			turn = (int16_t)(3600 - turn);
		if (turn > CORNER_STOP) {
			if (abs32(dx) < 0x51) {
				if (motors_idle())
					motion_start_next();
			} else
				motion_drain(); /* sharp corner on a long move: stop */
		}
	}
	if (pen == 0) {
		motion.ramp_steps = motion.ramp_steps_up;
		motion.max_subseg_len = motion.max_subseg_up;
		motion.ramp_time = motion.ramp_time_up;
		motion.speed_cur = motion.speed_up;
	} else {
		motion.ramp_steps = motion.ramp_steps_down;
		motion.max_subseg_len = motion.max_subseg_down;
		motion.ramp_time = motion.ramp_time_down;
		motion.speed_cur = motion.speed_down;
	}
	/* X backlash: the offset goes toward 0 (moving -X) or backlash_x (moving +X) */
	if (dx != 0) {
		want = dx < 1 ? 0 : motion.backlash_x;
		if (motion.backlash_cur != want) {
			if (turn >= CORNER_STOP) {
				if (abs32(dx) < abs32(dy) * 2 && pen != 0) {
					/* take up the play first */
					tx = (int32_t)want + g.last_target_x;
					ty = g.last_target_y;
					motion_plan_segment(tx, ty, TURN_FULL);
				}
				turn = TURN_FULL;
				motion.backlash_cur = want;
			} else {
				step = abs32(dx) < 3 ? 1 : 2;
				if (want > motion.backlash_cur) {
					motion.backlash_cur = (int16_t)(motion.backlash_cur + step);
					if (motion.backlash_cur > motion.backlash_x)
						motion.backlash_cur = motion.backlash_x;
				} else {
					motion.backlash_cur = (int16_t)(motion.backlash_cur - step);
					if (motion.backlash_cur < 0)
						motion.backlash_cur = 0;
				}
			}
		}
	}
	tx = (int32_t)motion.backlash_cur + x;
	g.last_target_x_bl = tx;
	motion_plan_segment(tx, y, turn);
	if (pen == 0 && motors_idle())
		motion_start_next();
	g.last_target_x = x;
	g.last_target_y = y;
	motion.last_dir_tenths = dir;
	return dir;
}

/* Fill one axis of a record (0x1a390 / 0x1a654). */
static void
plan_axis(struct seg_axis *sa, int32_t d, int16_t dir, int32_t a, int16_t n, int32_t tn,
    int32_t cruise_t, int32_t duration)
{
	int16_t rs;
	int32_t top;

	if (d == 0) {
		sa->state = 0;
		sa->ramp_steps = 0;
		sa->cruise_steps = 0;
		return;
	}
	rs = (int16_t)(int32_t)((double)n * (double)d / (double)a);
	sa->ramp_steps = rs;
	if (rs == 0) {
		/* too short to ramp: constant speed for the whole axis move */
		sa->cruise_steps = d;
		sa->time = duration;
		sa->start_period = div32(duration, d);
		sa->top = 0;
		sa->dir = dir;
		sa->reserved = 0;
		sa->state = 4;
		return;
	}
	sa->cruise_steps = d - (int32_t)rs * 2;
	sa->dir = dir;
	sa->ramp_rate = div32((d >> 1) + (int32_t)((uint32_t)a << 10), d);
	sa->start_period = ramp_time_at(sa->ramp_rate, true);
	top = ramp_time_at(mul32x16(sa->ramp_rate, rs), true);
	sa->time = (tn - top) * 2 + cruise_t;
	sa->top = top;
	sa->state = 1;
}

/* 0x19f8c: plan the move from plan_pos to (x, y). `max_angle` = turn at the start (0.1 degree). */
uint32_t
motion_plan_segment(int32_t x, int32_t y, int16_t max_angle)
{
	int16_t turn = max_angle;
	bool resonance_checked = false;
	int32_t save_steps = motion.ramp_steps;
	int32_t save_time = motion.ramp_time;
	int32_t save_max = motion.max_subseg_len;
	int16_t dir_tenths = atan_tenths(y - g.plan_pos_y, x - g.plan_pos_x);
	int16_t sx, sy, parts, bucket0, n, lvl, b, trim, v, st, j;
	int32_t dx, dy, a, rem_x, rem_y, tn, cruise, p_n, cruise_t, duration, off, p, rs, q, next;
	uint16_t h, prod, d;
	struct segment s;

again:
	sx = 1;
	sy = 1;
	dx = x - g.plan_pos_x;
	if (dx < 0) {
		dx = -dx;
		sx = -1;
	}
	dy = y - g.plan_pos_y;
	if (dy < 0) {
		dy = -dy;
		sy = -1;
	}
	a = approx_len(dx, dy);
	if (a == 0)
		return 0xffff;
	if (a > motion.max_subseg_len)
		parts = (int16_t)((int16_t)div32(a, motion.max_subseg_len) + 1);
	else
		parts = 0;
	rem_x = dx;
	rem_y = dy;
	bucket0 = (int16_t)(dir_tenths / 150);

	for (;;) {
		h = (uint16_t)(motion.seg_head & 7);
		s = motion.seg_ring[h];
		if (parts != 0) {
			dx = div32(rem_x, parts);
			dy = div32(rem_y, parts);
			a = approx_len(dx, dy);
			parts--;
		}
		if ((a >> 2) <= motion.ramp_steps) {
			n = (int16_t)(a >> 2);
			tn = rt((int32_t)n * 2);
		} else {
			n = (int16_t)motion.ramp_steps;
			tn = motion.ramp_time;
		}
		cruise = a - (int32_t)n * 2;
		p_n = rt((int32_t)n * 2 + 1);
		cruise_t = (int32_t)((double)cruise * (double)p_n / 256.0);
		duration = tn * 2 + cruise_t;
		if (parts != 0) {
			rem_x -= dx;
			rem_y -= dy;
		}

		/* direction-dependent force trim, only with the cutter offset and the tool down */
		lvl = motion.solenoid_level;
		if (lvl == 0)
			s.force = 0;
		else if (g.cutoff_radius == 0)
			s.force = (uint8_t)lvl;
		else {
			b = bucket0;
			if (b < 0)
				b--;
			b += 12;
			if (b < 0)
				b = 0;
			if (b > 23)
				b = 23;
			off = (int32_t)(int16_t)(g.force_level - 1) * 24 + b;
			trim = (int16_t)dir_trim_byte(off);
			prod = (uint16_t)((uint32_t)(uint16_t)trim * (uint16_t)lvl);
			s.force = (uint8_t)((uint8_t)lvl + (uint8_t)((uint16_t)(prod << 1) >> 8));
		}
		motion.da_last_level = g.force_level;
		motion.da_last_force = (int16_t)s.force;

		plan_axis(&s.ax[0], dx, sx, a, n, tn, cruise_t, duration);
		if (dx != 0 && !resonance_checked && s.ax[0].cruise_steps != 0) {
			resonance_checked = true;
			p = div32(s.ax[0].time, s.ax[0].cruise_steps);
			/* X resonance band: average X period 22858..39999 counts (X 20..35 mm/s) */
			if (p < 40000L && p > 0x5949) {
				v = (int16_t)div32(mul32x16(p, motion.speed_cur), 40000L);
				st = motion.speed_start;
				if (v < st)
					st = v;
				d = (uint16_t)((uint32_t)(uint16_t)v * (uint16_t)v -
				    (uint32_t)(uint16_t)st * (uint16_t)st);
				rs = (int32_t)divxs((int32_t)(int16_t)d * 10, motion.accel);
				motion.seg_ring[h] = s;
				motion.ramp_time = rt(rs * 2);
				motion.ramp_steps = rs;
				p = (int32_t)v * 0x640;
				motion.max_subseg_len = p < 100000L ? p : 100000L;
				goto again; /* re-plan at the lower speed */
			}
		}
		plan_axis(&s.ax[1], dy, sy, a, n, tn, cruise_t, duration);

		g.plan_pos_x += mul32x16(dx, s.ax[0].dir);
		g.plan_pos_y += mul32x16(dy, s.ax[1].dir);
		s.ramp_idx = n;

		if (motion.seg_head == motion.seg_tail || turn >= CORNER_STOP)
			j = 0;
		else
			j = blend_junction(h, &s, n, tn, cruise, turn);
		s.junction_idx = j;
		s.duration = duration;
		motion.seg_ring[h] = s;

		next = (motion.seg_head + 1) & 7;
		while (next == motion.seg_tail) {
			/* ring full */
			if (motors_idle())
				motion_start_next();
			else {
				idle();
				delay_ticks(5);
			}
		}
		if (motors_idle()) {
			q = motion.seg_head - motion.seg_tail;
			if (q < 0)
				q += 8;
			if (q > 2)
				motion_start_next();
		}
		motion.seg_head = next;
		if (parts == 0) {
			motion.ramp_steps = save_steps;
			motion.ramp_time = save_time;
			motion.max_subseg_len = save_max;
			return (uint32_t)save_max & 0xffff0000UL;
		}
		turn = 0; /* sub-segments join straight */
	}
}

static bool
ramped(int16_t st)
{
	return st == 1 || st == 2;
}

/*
 * Junction blend (0x1a8a4..0x1ae48): fills `seg_blend[h]` and returns the junction ramp
 * index (the speed kept through the corner), 0 for a full stop.
 */
static int16_t
blend_junction(uint16_t h, const struct segment *cur, int16_t n, int32_t tn, int32_t cruise,
    int16_t turn)
{
	uint16_t ph = (uint16_t)((uint16_t)motion.seg_head - 1) & 7;
	struct segment prev = motion.seg_ring[ph];
	int16_t np = prev.ramp_idx;
	int16_t j = n > np ? np : n;
	int16_t ci = (int16_t)(turn >> 4);
	int16_t c, dj;
	struct blend b;
	struct seg_axis ca;
	int32_t k, p, t_end, idx2, v;
	uint16_t prod, i;

	c = (ci >= 0 && ci < 32) ? motion.corner_ramp_idx[ci] : 0;
	if (c < j)
		j = c;
	if (j == 0)
		return 0;
	b = motion.seg_blend[h];
	k = ((rt((int32_t)n * 2 + 1) >> 5) * ((int32_t)j + cruise)) >> 3;

	if (np == j) {
		b.prev_decel[0] = 0;
		b.prev_decel[1] = 0;
		b.prev_time[0] = prev.ax[0].top >> 1;
		b.prev_time[1] = prev.ax[1].top >> 1;
	} else {
		dj = (int16_t)(np - j);
		if (ramped(prev.ax[0].state)) {
			b.prev_decel[0] = divxs((int32_t)prev.ax[0].ramp_steps * dj, np);
			p = div32(prev.ax[0].time, prev.ax[0].cruise_steps);
			b.prev_time[0] = mul32x16(p,
			    (int16_t)(prev.ax[0].ramp_steps - b.prev_decel[0]));
		} else {
			b.prev_decel[0] = 0;
			if (ramped(prev.ax[1].state)) {
				/* uses the Y record and the stale Y value of this blend record */
				p = div32(prev.ax[1].time, prev.ax[1].cruise_steps);
				b.prev_time[0] = mul32x16(p,
				    (int16_t)(prev.ax[1].ramp_steps - b.prev_decel[1]));
			} else
				b.prev_time[0] = 0;
		}
		if (ramped(prev.ax[1].state)) {
			prod = (uint16_t)((uint32_t)(uint16_t)prev.ax[1].ramp_steps *
			    (uint16_t)dj);
			b.prev_decel[1] = (int16_t)(divxs((int32_t)(int16_t)prod * 2, np) >> 1);
			p = div32(prev.ax[1].time, prev.ax[1].cruise_steps);
			b.prev_time[1] = mul32x16(p,
			    (int16_t)(prev.ax[1].ramp_steps - b.prev_decel[1]));
		} else {
			b.prev_decel[1] = 0;
			b.prev_time[1] = b.prev_time[0];
		}
	}
	b.t_prev = rt((int32_t)j * 2) - (mul32x16(rt((int32_t)np * 2 + 1), j) >> 8);
	t_end = tn + k;

	if (n == j) {
		b.accel[0] = 0;
		b.accel[1] = 0;
		b.time[0] = cur->ax[0].top >> 1;
		b.time[1] = cur->ax[1].top >> 1;
		for (i = 0; i < 2; i++) {
			if (cur->ax[i].state == 1) {
				b.steps[i] = cur->ax[i].cruise_steps +
				    (int32_t)cur->ax[i].ramp_steps;
				b.period[i] = div32(t_end, b.steps[i]);
				b.state[i] = 2;
			}
		}
	} else {
		for (i = 0; i < 2; i++) {
			ca = cur->ax[i];
			if (ca.state != 1)
				continue;
			b.accel[i] = divxs((int32_t)ca.ramp_steps * (int16_t)(n - j), n);
			b.steps[i] = ca.cruise_steps + (int16_t)(ca.ramp_steps - b.accel[i]);
			p = div32(ca.time, ca.cruise_steps);
			b.time[i] = mul32x16(p, (int16_t)(ca.ramp_steps - b.accel[i]));
			idx2 = (int32_t)((uint32_t)((ca.ramp_rate >> 10) + j) << 1);
			if (idx2 > (int32_t)((uint32_t)motion.ramp_steps << 1)) {
				b.accel[i] = 0;
				b.time[i] = ca.top >> 1;
				b.steps[i] = ca.cruise_steps + (int32_t)ca.ramp_steps;
				v = div32(t_end, b.steps[i]);
			} else
				v = ramp_interp(idx2, ca.ramp_rate & 0x3ff, false) -
				    rt((int32_t)j * 2);
			b.period[i] = v;
			b.state[i] = b.accel[i] == 0 ? 2 : 1;
		}
	}
	b.t_cur = rt((int32_t)j * 2) - (mul32x16(rt((int32_t)n * 2 + 1), j) >> 8);
	motion.seg_blend[h] = b;
	return j;
}

/* 0x1af28: orphan, superseded by the clears in motion_init. */
void
motion_clear_counters(void)
{
	g.motor_pos_x = 0;
	g.plan_pos_x = 0;
	g.last_target_x = 0;
	g.last_target_x_bl = 0;
	g.motor_pos_y = 0;
	g.plan_pos_y = 0;
	g.last_target_y = 0;
}

/* 0x1af64 */
void
motion_init(void)
{
	int16_t b;
	uint16_t p0, i;

	bclr8(MSTPCRA, 5); /* TPU on */
	motion.start_speed = 10;
	motion.motion_loading = 1;
	b = (int16_t)eeprom_read_byte(0x30002aL);
	motion.backlash_cur = b;
	motion.backlash_x = b;
	motion.backlash_cur = 0;
	motion.ffbf9a = 0;
	g.last_target_x_bl = 0;
	g.last_target_y = 0;
	g.last_target_x = 0;
	motion.ffb5ec = 0;
	motion.ffb5e8 = 0;
	g.plan_pos_y = 0;
	g.plan_pos_x = 0;
	motion.motion_pen_state = 0;
	motion.seg_tail = 0;
	motion.seg_head = 0;
	p0 = motion.step_phase_table[0];
	wr16(LATCH_STEP_X, p0);
	wr16(LATCH_STEP_Y, p0);
	wr8(TPU_Y_TCR, TCR_PHI1_CLEAR_ON_TGRA);
	wr8(TPU_X_TCR, TCR_PHI1_CLEAR_ON_TGRA);
	motion_build_profile(0x00640064UL); /* 100 mm/s up and down */
	g.motor_busy_y = 0;
	g.motor_busy_x = 0;
	motion.axis[1].reserved = 0;
	motion.axis[0].reserved = 0;
	g.motor_pos_y = 0;
	g.motor_pos_x = 0;
	motion.axis[0].tgra = TPU_X_TGRA;
	motion.axis[1].tgra = TPU_Y_TGRA;
	motion.axis[0].tsr = TPU_X_TSR;
	motion.axis[1].tsr = TPU_Y_TSR;
	motion.axis[0].tier = TPU_X_TIER;
	motion.axis[1].tier = TPU_Y_TIER;
	motion.axis[0].latch = LATCH_STEP_X;
	motion.axis[1].latch = LATCH_STEP_Y;
	g.jog_keys = 0;
	g.jog_dir_y = 0;
	g.jog_dir_x = 0;
	g.jog_speed_y = 0;
	g.jog_speed_x = 0;
	g.jog_run_y = 0;
	g.jog_run_x = 0;
	g.jog_period_left_y = 0;
	g.jog_period_left_x = 0;
	g.port600010_shadow = 0x0a;
	wr16(LATCH_CURRENT, 0x0a);
	for (i = 0; i < sizeof motion.dir_force_trim; i++)
		motion.dir_force_trim[i] = (int8_t)rom_motion_table[i];
}

/* ---- segment start and current control ---- */

static int32_t
axis_total(const struct axis *a)
{
	return a->accel_left + a->cruise_left + a->decel_left;
}

/* 0x1b162: take the next record from the ring and start both axes. */
uint32_t
motion_start_next(void)
{
	/* (current mask, shift of the X-style bits, TSTR bit, TGRA, TIER) per axis */
	static const struct {
		uint16_t mask;
		uint16_t shift;
		uint8_t cst;
		uint32_t tgra;
		uint32_t tier;
	} regs[2] = {
		{ 0xf3, 0, 1, TPU_X_TGRA, TPU_X_TIER },
		{ 0xfc, 2, 2, TPU_Y_TGRA, TPU_Y_TIER },
	};
	uint16_t t, sh;
	uint8_t i;
	struct segment s;
	struct blend bl, nb;
	struct axis *ax;
	int32_t dur, atime[2], rs2, idx, frac, r, tp, nt, p;
	int16_t j, nj, st;
	bool hold_off;

	if (motion.seg_head == motion.seg_tail) {
		g.port600010_shadow = 0x0a; /* both axes hold current */
		wr16(LATCH_CURRENT, 0x0a);
		return 0xaffffUL;
	}
	t = (uint16_t)(motion.seg_tail & 7);
	s = motion.seg_ring[t];
	bl = motion.seg_blend[t];
	motion.motion_loading = 1;
	dur = s.duration;
	atime[0] = s.ax[0].time;
	atime[1] = s.ax[1].time;
	for (i = 0; i < 2; i++) {
		ax = &motion.axis[i];
		ax->dir = s.ax[i].dir;
		ax->reserved = s.ax[i].reserved;
		ax->ramp_rate = s.ax[i].ramp_rate;
		ax->frac_acc = 0x8000L;
		ax->decel_left = (int32_t)s.ax[i].ramp_steps;
		ax->period_left = s.ax[i].start_period;
	}
	g.motor_busy_x = s.ax[0].state;
	g.motor_busy_y = s.ax[1].state;
	j = s.junction_idx;
	if (j == 0) {
		for (i = 0; i < 2; i++) {
			ax = &motion.axis[i];
			ax->ramp_pos = ax->ramp_rate;
			ax->t_prev = s.ax[i].start_period;
			ax->accel_left = (int32_t)s.ax[i].ramp_steps;
			ax->cruise_left = s.ax[i].cruise_steps;
		}
	} else {
		for (i = 0; i < 2; i++) {
			ax = &motion.axis[i];
			if (ax_state(i) == 1) {
				/* start inside the ramp at the junction speed */
				rs2 = (int32_t)((uint32_t)motion.ramp_steps << 1);
				ax->period_left = bl.period[i];
				ax->ramp_pos = (int32_t)j * 0x400 + ax->ramp_rate;
				idx = (int32_t)((uint32_t)(ax->ramp_pos >> 10) << 1);
				frac = ax->ramp_pos & 0x3ff;
				if (idx > rs2) {
					r = motion.ramp_steps;
					ax->ramp_pos = (int32_t)((uint32_t)r << 10);
					idx = (int32_t)((uint32_t)r << 1);
					frac = 0;
				}
				tp = ramp_interp(idx, frac, false);
				ax->t_prev = tp;
				ax->cruise_left = bl.steps[i];
				ax->accel_left = (int32_t)bl.accel[i];
				set_ax_state(i, bl.state[i]);
				atime[i] += bl.time[i];
			} else {
				ax->period_left = s.ax[i].start_period;
				ax->t_prev = s.ax[i].start_period;
				ax->decel_left = (int32_t)s.ax[i].ramp_steps;
				ax->accel_left = (int32_t)s.ax[i].ramp_steps;
				ax->cruise_left = s.ax[i].cruise_steps;
				ax->ramp_pos = ax->ramp_rate;
			}
		}
		dur -= bl.t_cur;
	}

	/* blend into the next segment: shorten this deceleration */
	nt = (int32_t)((uint16_t)((uint16_t)motion.seg_tail + 1) & 7);
	if (motion.seg_head == nt)
		nj = 0;
	else
		nj = motion.seg_ring[nt].junction_idx;
	if (nj != 0) {
		nb = motion.seg_blend[nt];
		for (i = 0; i < 2; i++) {
			ax = &motion.axis[i];
			ax->decel_left = (int32_t)nb.prev_decel[i];
			ax->cruise_left += (int32_t)s.ax[i].ramp_steps - ax->decel_left;
		}
		dur -= nb.t_prev;
		for (i = 0; i < 2; i++) {
			if (ax_state(i) == 2 && motion.axis[i].decel_left == 0)
				set_ax_state(i, 4);
			else
				atime[i] += nb.prev_time[i];
		}
	}

	/* cruise period with a 16-bit fractional part */
	for (i = 0; i < 2; i++) {
		st = ax_state(i);
		ax = &motion.axis[i];
		if (st != 0 && ax->cruise_left != 0) {
			if (st == 4) {
				atime[i] = dur;
				ax->cruise_period = div32(dur, ax->cruise_left);
				ax->period_left = ax->cruise_period;
			} else
				ax->cruise_period = div32(atime[i], ax->cruise_left);
			r = atime[i] - ax->cruise_period * ax->cruise_left;
			ax->cruise_frac = (int32_t)((uint32_t)div32((int32_t)((uint32_t)r << 12),
			    ax->cruise_left) << 4);
		}
	}

	/* the axis with fewer counts starts half a cruise period early */
	i = axis_total(&motion.axis[0]) > axis_total(&motion.axis[1]) ? 1 : 0;
	ax = &motion.axis[i];
	ax->period_left -= ax->cruise_period >> 1;
	if (ax->period_left < PERIOD_MIN)
		ax->period_left = PERIOD_MIN;

	motion.seg_tail = nt;
	wr8(TPU_Y_TIER, TIER_STOP);
	wr8(TPU_X_TIER, TIER_STOP);
	wr16(TPU_Y_TCNT, 0);
	wr16(TPU_X_TCNT, 0);
	bclr8(TPU_X_TSR, 0);
	bclr8(TPU_Y_TSR, 0);

	for (i = 0; i < 2; i++) {
		hold_off = g.motor_hold_off != 0;
		if (ax_state(i) != 0) {
			sh = (uint16_t)((uint16_t)g.port600010_shadow & regs[i].mask);
			ax = &motion.axis[i];
			if (!hold_off && ax->cruise_left != 0)
				sh = (uint16_t)(sh |
				    (current_bits_x_segment(ax->cruise_period) >> regs[i].shift));
			g.port600010_shadow = (int16_t)sh;
			write_current();
			if (ax->period_left < PERIOD_MAX) {
				p = ax->period_left;
				ax->period_left = 0;
			} else {
				ax->period_left -= PERIOD_CHUNK;
				p = PERIOD_CHUNK;
			}
			wr16(regs[i].tgra, (uint16_t)p);
			bset8(TPU_TSTR, regs[i].cst);
			wr8(regs[i].tier, TIER_RUN);
		} else {
			sh = (uint16_t)((uint16_t)g.port600010_shadow & regs[i].mask);
			if (!hold_off)
				sh = (uint16_t)(sh | (8u >> regs[i].shift)); /* hold current */
			g.port600010_shadow = (int16_t)sh;
			write_current();
			bclr8(TPU_TSTR, regs[i].cst);
			motion.axis[i].period_left = 0;
		}
	}
	if (s.force != 0)
		wr8(DA_SOLENOID, s.force);
	motion.motion_loading = 0;
	return 0;
}

/* ---- stepper interrupts ---- */

static void
axis_step(uint8_t a)
{
	int32_t dir = (int32_t)motion.axis[a].dir;
	int32_t ph;
	uint16_t v;

	if (a == 0) {
		g.motor_pos_x += dir;
		ph = g.motor_pos_x;
	} else {
		g.motor_pos_y += dir;
		ph = g.motor_pos_y;
	}
	v = motion.step_phase_table[ph & 0x1f];
	wr16(motion.axis[a].latch, v);
}

/* 0x14b5e `axis_profile_step`: per-count state machine; programs the next compare value. */
static void
axis_profile_step(uint8_t a)
{
	uint32_t tsr = motion.axis[a].tsr;
	uint32_t tier;
	int16_t st;
	bool decel = false;
	struct axis *ax;
	int32_t t, p;

	bclr8(tsr, 0);
	st = ax_state(a);
	tier = motion.axis[a].tier;
	if (motion.axis[a].period_left == 0 && ((uint16_t)st >> 8) == 0) {
		switch (st & 0xff) {
		case 0:
			motion.axis[a].period_left = 0xffffL;
			wr8(tier, TIER_STOP);
			return;
		case 1:
			/* accelerate */
			axis_step(a);
			ax = &motion.axis[a];
			ax->accel_left--;
			if (ax->accel_left > 0) {
				ax->ramp_pos += ax->ramp_rate;
				t = ramp_time_at_isr(ax->ramp_pos);
				ax->period_left = t - ax->t_prev;
				ax->t_prev = t;
			} else if (ax->cruise_left != 0) {
				ax->period_left = ax->cruise_period;
				set_ax_state(a, 2);
			} else {
				set_ax_state(a, 3);
				decel = true;
			}
			break;
		case 2:
			/* cruise */
			axis_step(a);
			ax = &motion.axis[a];
			ax->period_left = ax->cruise_period;
			ax->frac_acc += ax->cruise_frac;
			if (ax->frac_acc > 0xffffL) {
				ax->period_left++;
				ax->frac_acc &= 0xffffL;
			}
			ax->cruise_left--;
			if (ax->cruise_left < 1)
				set_ax_state(a, ax->decel_left == 0 ? 0 : 3);
			break;
		case 3:
			/* decelerate */
			axis_step(a);
			decel = true;
			break;
		case 4:
			/* constant speed to the end */
			axis_step(a);
			ax = &motion.axis[a];
			ax->cruise_left--;
			if (ax->cruise_left < 1) {
				wr8(tier, TIER_STOP);
				set_ax_state(a, 0);
			}
			ax->period_left = ax->cruise_period;
			ax->frac_acc += ax->cruise_frac;
			if (ax->frac_acc > 0xffffL) {
				ax->period_left++;
				ax->frac_acc &= 0xffffL;
			}
			break;
		default:
			break;
		}
	}
	ax = &motion.axis[a];
	if (decel) {
		ax->decel_left--;
		if (ax->decel_left < 1) {
			wr8(tier, TIER_STOP);
			set_ax_state(a, 0);
		}
		ax->ramp_pos -= ax->ramp_rate;
		t = ramp_time_at_isr(ax->ramp_pos);
		ax->period_left = ax->t_prev - t;
		ax->t_prev = t;
	}
	/* program the next compare value, long periods in chunks */
	p = ax->period_left < PERIOD_MAX ? ax->period_left : PERIOD_CHUNK;
	ax->period_left -= p;
	wr16(ax->tgra, (uint16_t)p);
}

/* Common body of the two compare interrupts. */
static void
timer_axis_isr(uint8_t a)
{
	uint32_t tsr, other_tsr;
	uint8_t o = (uint8_t)(1 - a);

	if (a == 0) {
		tsr = TPU_X_TSR;
		other_tsr = TPU_Y_TSR;
	} else {
		tsr = TPU_Y_TSR;
		other_tsr = TPU_X_TSR;
	}
	bclr8(tsr, 0);
	if (motion.motion_loading == 0 && ax_state(a) != 0) {
		axis_profile_step(a);
		/* the other axis' compare is already pending: service it here (keeps lockstep) */
		if ((rd8(other_tsr) & 1) != 0 && ax_state(o) != 0)
			axis_profile_step(o);
		if (motors_idle())
			motion_start_next();
	}
}

/* 0x1bc6a: X compare interrupt (TPU1 TGIA). */
void
timer_x_isr(void)
{
	if (g.jog_dir_x != 0) {
		jog_x_step();
		return;
	}
	timer_axis_isr(0);
}

/* 0x1bcc4: Y compare interrupt (TPU2 TGIA). */
void
timer_y_isr(void)
{
	if (g.jog_dir_y != 0) {
		jog_y_step();
		return;
	}
	timer_axis_isr(1);
}

/* Flat `speed_ramp` index of the time at jog ramp index i. */
static int32_t
ri(int16_t i)
{
	return (int32_t)(uint16_t)i * 2;
}

/* Jog interrupt body (0x1bd1e X / 0x1bf32 Y). Speed `jog_speed` gives 5*jog_speed mm/s. */
static void
jog_step(uint8_t a)
{
	uint32_t tsr, tgra, tier, latch;
	uint16_t mask, shift, sh, v;
	uint8_t cst;
	int32_t left, nl, pos, target, ti, slower, faster, period, m;
	int16_t speed, idx;
	bool from_ramp;

	if (a == 0) {
		tsr = TPU_X_TSR;
		tgra = TPU_X_TGRA;
		tier = TPU_X_TIER;
		latch = LATCH_STEP_X;
		mask = 0xf3;
		shift = 0;
		cst = 1;
	} else {
		tsr = TPU_Y_TSR;
		tgra = TPU_Y_TGRA;
		tier = TPU_Y_TIER;
		latch = LATCH_STEP_Y;
		mask = 0xfc;
		shift = 2;
		cst = 2;
	}
	bclr8(tsr, 0);
	left = a == 0 ? g.jog_period_left_x : g.jog_period_left_y;
	if (left != 0) {
		/* long period in chunks */
		if ((uint32_t)left > (uint32_t)PERIOD_MAX) {
			wr16(tgra, (uint16_t)PERIOD_CHUNK);
			nl = left - PERIOD_CHUNK;
		} else {
			wr16(tgra, (uint16_t)left);
			nl = 0;
		}
		set_jog_left(a, nl);
		return;
	}
	if (a == 0) {
		g.motor_pos_x += (int32_t)(int8_t)g.jog_dir_x;
		pos = g.motor_pos_x;
	} else {
		g.motor_pos_y += (int32_t)(int8_t)g.jog_dir_y;
		pos = g.motor_pos_y;
	}
	v = motion.step_phase_table[pos & 0x1f];
	wr16(latch, v);

	speed = a == 0 ? g.jog_speed_x : g.jog_speed_y;
	idx = a == 0 ? g.jog_ramp_idx_x : g.jog_ramp_idx_y;
	if (speed == 0 && idx == 1) {
		/* ramped down: stop */
		if (a == 0) {
			g.jog_speed_x = 0;
			g.jog_run_x = 0;
		} else {
			g.jog_speed_y = 0;
			g.jog_run_y = 0;
		}
		wr8(tier, TIER_STOP);
		bclr8(TPU_TSTR, cst);
		if (a == 0)
			g.jog_dir_x = 0;
		else
			g.jog_dir_y = 0;
	}
	speed = a == 0 ? g.jog_speed_x : g.jog_speed_y;
	if (speed != 0)
		target = (int32_t)(160000UL / (uint32_t)(int32_t)speed);
	else
		target = 160000L;
	ti = rt(ri(idx));
	slower = ti - rt(ri((int16_t)(idx - 1)));
	faster = rt(ri((int16_t)(idx + 1))) - ti;
	period = target;
	from_ramp = false;
	if (target < slower) {
		if (target <= faster) {
			/* speed up one ramp index */
			idx = (int16_t)(idx + 1);
			m = motion.ramp_steps_max;
			if ((int32_t)(uint16_t)idx > m + 4)
				idx = (int16_t)((int16_t)m + 4);
			from_ramp = true;
		}
	} else if (target > faster) {
		/* slow down one ramp index */
		idx = (int16_t)(idx - 1);
		if (idx == 0)
			idx = 1;
		else
			from_ramp = true;
	}
	if (from_ramp)
		period = rt(ri(idx)) - rt(ri((int16_t)(idx - 1)));
	if (a == 0)
		g.jog_ramp_idx_x = idx;
	else
		g.jog_ramp_idx_y = idx;
	sh = (uint16_t)((uint16_t)g.port600010_shadow & mask);
	if (period >= 80000L)
		sh = (uint16_t)(sh | (8u >> shift));
	else if (period > 16000)
		sh = (uint16_t)(sh | (4u >> shift));
	g.port600010_shadow = (int16_t)sh;
	write_current();
	if ((uint32_t)period > (uint32_t)PERIOD_MAX) {
		wr16(tgra, (uint16_t)PERIOD_CHUNK);
		nl = period - PERIOD_CHUNK;
	} else {
		wr16(tgra, (uint16_t)period);
		nl = 0;
	}
	set_jog_left(a, nl);
}

static void
set_jog_left(uint8_t a, int32_t v)
{
	if (a == 0)
		g.jog_period_left_x = v;
	else
		g.jog_period_left_y = v;
}

/* 0x1bd1e: jog interrupt for X. */
void
jog_x_step(void)
{
	jog_step(0);
}

/* 0x1bf32: jog interrupt for Y. */
void
jog_y_step(void)
{
	jog_step(1);
}

/* ---- jogging with the arrow keys (ESC 00 n) ---- */

/*
 * 0x1ed42 with its real argument, `int st[4]`: st[0] X direction, st[1] Y direction,
 * st[2] |= X, st[3] |= Y. Returns X | Y. `jog_keys` bits are active high:
 * bit 0 +X, bit 1 -X, bit 2 +Y, bit 3 -Y.
 */
int16_t
jog_read_keys4(int16_t *st)
{
	uint8_t k;

	st[0] = 0;
	st[1] = 0;
	k = g.jog_keys;
	if (k & 4)
		st[1] = (int16_t)(st[1] + 1);
	if (k & 8)
		st[1] = (int16_t)(st[1] - 1);
	if (k & 1)
		st[0] = (int16_t)(st[0] + 1);
	if (k & 2)
		st[0] = (int16_t)(st[0] - 1);
	st[2] |= st[0];
	st[3] |= st[1];
	return (int16_t)(st[0] | st[1]);
}

/*
 * 0x1ed42: the C argument is `int st[4]`; this signature only carries st[0]. Writes the X
 * direction to `st` and returns X | Y. Use jog_read_keys4 for the full array.
 */
int16_t
jog_read_keys(int16_t *st)
{
	int16_t a[4] = { *st, 0, 0, 0 };
	int16_t r = jog_read_keys4(a);

	*st = a[0];
	return r;
}

/*
 * 0x1f0ec `jog_axis_ramp`: one ramp step of a key jog for one axis.
 * `ax` = {speed, last dir, pos lo/hi, min lo/hi, max lo/hi} as in the caller's frame.
 */
static void
jog_axis_ramp(int16_t dir, struct jog_axis *ax, int16_t accel_ticks, bool check_max)
{
	int16_t v, e;
	uint16_t prod;
	int32_t d, d20;
	bool out;

	motion.jog_v = ax->v;
	if (dir != 0) {
		if (dir != ax->last_dir) {
			ax->last_dir = 0;
			motion.jog_v = (int16_t)(motion.jog_v + (int16_t)(dir * 5));
		}
		motion.jog_a = abs16(motion.jog_v);
		if (accel_ticks != 0) {
			if (motion.jog_a > 2)
				motion.jog_a = 2;
		} else if (motion.jog_a > 0xf)
			motion.jog_a = 0xf;
	} else if (motion.jog_v != 0) {
		motion.jog_a = (int16_t)(abs16(motion.jog_v) - 5);
		if (motion.jog_a < 0)
			motion.jog_a = 0;
	} else
		motion.jog_a = 0;
	motion.jog_v = motion.jog_v < 0 ? (int16_t)-motion.jog_a : motion.jog_a;
	if (motion.jog_v != 0) {
		/* stopping distance in counts */
		motion.jog_q = (int16_t)(motion.jog_a / 5);
		v = motion.jog_v;
		e = (int16_t)((int16_t)(v % 5) + v - 5);
		prod = (uint16_t)((uint32_t)(uint16_t)motion.jog_q * (uint16_t)e);
		d = (int32_t)(int16_t)((int16_t)prod + (int16_t)((uint16_t)v << 1));
		d20 = d * 0x14;
		if (d20 < 0)
			d20 += 1;
		motion.jog_pred = ax->pos + (d20 >> 1);
		out = motion.jog_pred < ax->min || (check_max && motion.jog_pred > ax->max);
		if (out) {
			ax->last_dir = dir;
			motion.jog_a = (int16_t)(abs16(motion.jog_v) - 5);
			if (motion.jog_a < 0)
				motion.jog_a = 0;
			motion.jog_v = motion.jog_v < 0 ? (int16_t)-motion.jog_a : motion.jog_a;
		}
	}
	ax->v = motion.jog_v;
}

/*
 * 0x1edd6: jog with the arrow keys (ESC 00 n): one 0.5 mm nudge, then continuous motion
 * while a key is held, then the remembered target is restored or set to the travel limit.
 */
void
jog_with_keys(void)
{
	int16_t st[4] = { 0, 0, 0, 0 };
	int32_t saved_x, saved_y, p[2];
	struct jog_axis jx, jy;
	int16_t pen, accel_ticks, k;
	uint16_t n;

	wait_motion_done();
	saved_x = g.motor_target_x;
	saved_y = g.motor_target_y;
	memset(&jx, 0, sizeof jx);
	jx.min = g.tool_off_x;
	jx.max = g.travel_max_x + g.tool_off_x;
	memset(&jy, 0, sizeof jy);
	jy.min = g.tool_off_y;
	jy.max = g.travel_max_y + g.tool_off_y;
	if (jog_read_keys4(st) == 0)
		return;
	jx.pos = (int32_t)st[0] * 10 + g.motor_target_x;
	jy.pos = (int32_t)st[1] * 10 + g.motor_target_y;
	if (jy.pos > jy.max)
		jy.pos = jy.max;
	else if (jy.pos < jy.min)
		jy.pos = jy.min;
	if (jx.pos < jx.min)
		jx.pos = jx.min;
	pen = (int16_t)(g.tool_state & 0x20);
	motion_line_wait_set(jx.pos, jy.pos, pen);
	motion_drain();
	jx.v = 0;
	jy.v = 0;
	accel_ticks = 100;
	k = 0;
	for (n = 0; n < 20; n++) {
		delay_ticks(10);
		k = jog_read_keys4(st);
		if (k == 0)
			break;
	}
	if (k != 0) {
		jx.last_dir = 0;
		jy.last_dir = 0;
		for (;;) {
			p[0] = 0;
			p[1] = 0;
			motion_get_pos(p);
			jx.pos = p[0];
			jog_axis_ramp(st[0], &jx, accel_ticks, false);
			motion_get_pos(p);
			jy.pos = p[1];
			jog_axis_ramp(st[1], &jy, accel_ticks, true);
			motor_run_continuous(0x14, jx.v, jy.v);
			if (jog_read_keys4(st) != 0) {
				if (accel_ticks != 0)
					accel_ticks--;
			} else
				accel_ticks = 0;
			if (jx.v == 0 && jy.v == 0)
				break;
		}
		p[0] = 0;
		p[1] = 0;
		motion_get_pos_wait(p);
		g.motor_target_x = p[0];
		g.motor_target_y = p[1];
		if (st[3] != 0) {
			if (jy.last_dir > 0)
				p[1] = jy.max;
			else if (jy.last_dir < 0)
				p[1] = jy.min;
		} else
			p[1] = saved_y;
		if (st[2] != 0) {
			if (jx.last_dir > 0)
				p[0] = jx.max;
			else if (jx.last_dir < 0)
				p[0] = jx.min;
		} else
			p[0] = saved_x;
		pen = (int16_t)(g.tool_state & 0x20);
		motion_line_wait_set(p[0], p[1], pen);
	}
	sync_device_pos();
}

static uint8_t
da_byte(struct da_step s, uint32_t o)
{
	switch (o) {
	case 0:
		return (uint8_t)((uint16_t)s.ticks >> 8);
	case 1:
		return (uint8_t)s.ticks;
	case 2:
		return s.pad;
	default:
		return s.da;
	}
}
