/*
 * Registration marks: sensor, scans, TB commands, calibration, transform (regmark.c,
 * firmware/src/regmark.rs).
 *
 * 1. mark-sensor driver (LED, digital pot, A/D, adaptive edge filter)
 * 2. scan primitives (one axis, diagonal, bar-centre locate)
 * 3. mark search (manual TB2x / automatic TB12x, mark types 1 and 2)
 * 4. geometry (corners from bar samples, rotation/skew/scale transform)
 * 5. use of the transform in the device pipeline (area clip, rotate)
 * 6. TB command handlers, TB70 calibration, service a/n/t sensor tests
 *
 * Units: all positions are internal device units, 1 unit = 0.005 mm (200 units = 1 mm).
 * `regmark_length` is in whole mm. The firmware does every floating-point step through the
 * soft-float runtime; it is written here as native double arithmetic, (long) conversions
 * truncate.
 */
#include <math.h>
#include <string.h>

#include "cc100.h"

/* ---- hardware ---- */

/*
 * MSTPCR high byte (module stop). Bit 1 (MSTP9) is cleared by `sensor_init`: takes the A/D
 * converter out of module-stop.
 */
#define MSTPCRH		0xfffde8UL
/*
 * Port data register: bit 1 data, bit 2 clock, bit 3 /CS of the LED-gain digital pot.
 * (Bit 5.. are the EEPROM microwire lines; always read-modify-write.)
 */
#define POT_PORT	0xffff00UL
/* Port data register, bit 4: sensor LED (1 = on). */
#define LED_PORT	0xffff06UL
/* Port data register, bit 3: front-panel LED (active low). */
#define STAT_LED	0xffff09UL
/* A/D data register A (channel AN0), 10-bit result left-aligned: high byte. */
#define ADDRAH		0xffff90UL
/* A/D data register A, low byte (bits 7..6 = result bits 1..0). */
#define ADDRAL		0xffff91UL
/*
 * A/D control/status: 0x20 = start single conversion, 0x30 = start continuous scan (AN0),
 * 0 = stop. Bit 7 (ADF) = conversion end.
 */
#define ADCSR		0xffff98UL
/* A/D control register; the firmware always writes 0x37. */
#define ADCR		0xffff99UL

#define LED_BIT		0x10

/* ---- regmark_cfg (0xffc100, 16 bit; byte 0xffc100 is bits 15..8) ---- */

/* bit15: build transform after search (TB99 / TB0) */
#define CFG_ENABLE	0x80
/* bit14: TB55, scale to nominal mark distance */
#define CFG_SCALE	0x40
/* bits13..12: 1 = 2 marks (TB22/122), 2 = 3 marks (TB23/123) */
#define CFG_SEARCH_MASK	0x30
#define CFG_SEARCH_2MARK 0x10
/* bits11..10: mark type 1 (TB52,1) or 2 (default) */
#define CFG_TYPE_MASK	0x0c
#define CFG_TYPE1	0x04
#define CFG_TYPE2	0x08

/* ---- ROM constants ---- */

/* ROM 0x265ba */
#define D_ONE		1.0
/* ROM 0x265c2 */
#define D_MINUS_ONE	(-1.0)
/* ROM 0x265ca */
#define D_ZERO		0.0
/* ROM 0x265d2: |slope| limit between marks (5 deg); ROM 0x265da holds the negative */
#define TAN5		0.087488663
/* ROM 0x265e2: 2.14 fixed point */
#define FX14		16384.0
/* ROM 0x265f2 */
#define SCALE_MIN	0.6667
/* ROM 0x265fa */
#define SCALE_MAX	2.0
/* ROM 0x26602: 3 mm added to the measured distance */
#define AREA_PAD	600.0

/* `sensor_trace` (RAM 0xffcf00) lies inside the work buffer: byte offset into `workbuf`. */
#define SENSOR_TRACE_OFF ((uint32_t)(0xffcf00UL - WORKBUF_ADDR))

/* RAM private to this subsystem (globals not in `globals`). All of it is BSS (zero at reset). */
struct regmark_state regmark;

static int16_t regmark_find_and_mark(void);

void
regmark_state_default(void)
{
	memset(&regmark, 0, sizeof regmark);
}

/* Rust i16::wrapping_abs. */
static int16_t
wabs16(int16_t v)
{
	return (int16_t)(v < 0 ? -v : v);
}

/* =====================================================================
 * Small helpers
 * ===================================================================== */

/*
 * `dev_pos` (0xffb54c, current position in device logical coords). It is owned by the
 * pipeline (`device_to_logical` 0x18ae0 / `apply_orientation` 0x1c9c0 write it).
 */
static pt_t
rm_dev_pos(void)
{
	pt_t p;

	p.x = g.dev_pos_x;
	p.y = g.dev_pos_y;
	return p;
}

/* High byte of `regmark_cfg` (bits 15..8). */
static uint8_t
cfg_hi(void)
{
	return (uint8_t)((uint16_t)g.regmark_cfg >> 8);
}

static void
set_cfg_hi(uint8_t v)
{
	g.regmark_cfg = (int16_t)(((uint16_t)v << 8) | ((uint16_t)g.regmark_cfg & 0x00ff));
}

static void
reg_set8(uint32_t addr, uint8_t bits)
{
	uint8_t v = rd8(addr);

	wr8(addr, (uint8_t)(v | bits));
}

static void
reg_clr8(uint32_t addr, uint8_t bits)
{
	uint8_t v = rd8(addr);

	wr8(addr, (uint8_t)(v & ~bits));
}

/* `ADC_VALUE()`: 10-bit result of AN0, 0..1023 (high byte read first). */
static uint16_t
adc_value(void)
{
	uint16_t h = rd8(ADDRAH);
	uint16_t l = rd8(ADDRAL);

	return (uint16_t)((uint16_t)((uint16_t)(h << 8) | l) >> 6);
}

static pt_t
get_pos(void)
{
	int32_t xy[2] = { 0, 0 };
	pt_t p;

	motion_get_pos(xy);
	p.x = xy[0];
	p.y = xy[1];
	return p;
}

static pt_t
get_pos_wait(void)
{
	int32_t xy[2] = { 0, 0 };
	pt_t p;

	motion_get_pos_wait(xy);
	p.x = xy[0];
	p.y = xy[1];
	return p;
}

static void
trace_put(uint32_t idx, int16_t v)
{
	uint32_t o = SENSOR_TRACE_OFF + idx * 2;

	if (o + 1 < WORKBUF_SIZE) {
		workbuf[o] = (uint8_t)((uint16_t)v >> 8);
		workbuf[o + 1] = (uint8_t)v;
	}
}

static int16_t
trace_get(uint32_t idx)
{
	uint32_t o = SENSOR_TRACE_OFF + idx * 2;

	if (o + 1 < WORKBUF_SIZE)
		return (int16_t)((uint16_t)((uint16_t)workbuf[o] << 8) | workbuf[o + 1]);
	else
		return 0;
}

/* =====================================================================
 * 1. Sensor hardware
 *
 * Reflective sensor: LED on port 0xffff06 bit 4, photo signal on A/D channel 0. The LED
 * drive (gain) is a 10-bit serial digital pot clocked on 0xffff00 (bit 1 data, bit 2
 * clock, bit 3 /CS). Paper reads high, a printed mark reads low; an edge is "value fell
 * below a threshold".
 * ===================================================================== */

/* 0x2078a */
void
sensor_on(void)
{
	reg_set8(LED_PORT, LED_BIT);
	wr8(ADCR, 0x37);
	wr8(ADCSR, 0x30);	/* continuous conversion */
	delay_ticks(30);	/* let the LED settle */
}

/* 0x207bc */
void
sensor_off(void)
{
	wr8(ADCSR, 0);
	reg_clr8(LED_PORT, LED_BIT);
}

/* 0x219a0: shift the top `nbits` of `bits` out MSB first. */
static void
sensor_pot_shift(uint16_t nbits, uint16_t bits)
{
	uint16_t i;

	reg_clr8(POT_PORT, 0x08);	/* /CS low */
	for (i = 0; i < nbits; i++) {
		if ((bits & 0x8000) != 0)
			reg_set8(POT_PORT, 0x02);
		else
			reg_clr8(POT_PORT, 0x02);
		bits = (uint16_t)(bits << 1);
		reg_set8(POT_PORT, 0x04);	/* clock pulse */
		reg_clr8(POT_PORT, 0x06);
	}
	reg_set8(POT_PORT, 0x08);	/* /CS high, latch */
}

/* 0x219fa: set the LED gain, level 0..255. */
void
sensor_pot_set_level(int16_t level)
{
	/* 8 data bits + 2 trailing bits */
	sensor_pot_shift(10, (uint16_t)((uint16_t)((uint16_t)level << 6) & 0x3fc0));
	delay_ticks(10);
}

/* 0x2195c */
void
sensor_init(void)
{
	uint8_t v, level;

	reg_clr8(MSTPCRH, 0x02);	/* A/D converter out of module stop */
	v = rd8(POT_PORT);
	wr8(POT_PORT, (uint8_t)((v & 0xf9) | 0x08));	/* /CS high, clock and data low */
	level = eeprom_read_byte(0x300019);	/* gain found by auto-calibration */
	sensor_pot_set_level((int16_t)level);
	g.sensor_threshold = 0x200;	/* 50 % of full scale */
	reg_clr8(LED_PORT, LED_BIT);
}

/*
 * 0x21a26 (service g16): raise the LED gain from 0 until a single A/D conversion exceeds
 * `sensor_threshold`; store the level in EEPROM 0x19. Run with the sensor over blank
 * paper.
 */
int16_t
sensor_autocal_gain(int16_t blink_forever)
{
	int16_t level = 0;
	uint16_t v;

	reg_set8(LED_PORT, LED_BIT);
	wr8(ADCSR, 0);
	wr8(ADCR, 0x37);
	sensor_pot_set_level(level);
	for (;;) {
		wr8(ADCSR, 0x20);	/* single conversion */
		while ((rd8(ADCSR) & 0x80) == 0)
			idle();
		v = adc_value();
		wr8(ADCSR, 0);
		if (v > (uint16_t)g.sensor_threshold)
			break;
		level = (int16_t)(level + 1);
		sensor_pot_set_level(level);
		if (level == 0xff)
			break;
	}
	eeprom_write_byte((uint8_t)level, 0x300019);
	if (blink_forever == 0)
		return level;
	for (;;) {
		/* service: show "done" */
		delay_ticks(500);
		reg_clr8(STAT_LED, 0x08);
		delay_ticks(500);
		reg_set8(STAT_LED, 0x08);
	}
}

/* 0x21af8 (service n): threshold in percent of full scale. */
void
svc_n_threshold(void)
{
	uint32_t pct = (uint32_t)read_int();

	g.sensor_threshold = (int16_t)(pct * 1024 / 100);
}

/* 0x21c40: reply the current A/D value (%5d). */
void
sensor_reply_adc(void)
{
	uint16_t v;

	wr8(ADCR, 0x37);
	wr8(ADCSR, 0);
	v = adc_value();
	reply_begin(1);
	reply_number_end(5, (int32_t)v);
}

/* 0x21cb6 (service t0) */
void
sensor_measure_reply(void)
{
	reg_set8(LED_PORT, LED_BIT);
	delay_ticks(50);
	sensor_reply_adc();
	reg_clr8(LED_PORT, LED_BIT);
}

/* 0x21b22 (service a) */
void
svc_a(void)
{
	int16_t l;
	uint16_t i;

	switch (read_int()) {
	case 0:
		reg_set8(LED_PORT, LED_BIT);	/* LED on */
		break;
	case 1:
		/* set gain */
		l = (int16_t)read_int();
		sensor_pot_set_level(l);
		break;
	case 2:
		sensor_reply_adc();
		break;
	case 3:
		for (i = 1; i < 100; i++)
			sensor_reply_adc();
		break;
	default:
		break;
	}
}

/*
 * Adaptive edge filter, 0x207d0 / 0x208d0.
 *
 * A ring of 110 samples is pre-filled with the baseline (paper) reading. Each step writes
 * the new sample at `head`, which runs N = min(1000 / sensor_scan_speed, 105) entries
 * ahead of `tail`; `sum` is the sum of the 16 samples between `tail` and `mid`. So sum/16
 * is the average of the samples taken ~N steps ago, i.e. a few mm behind the sensor. The
 * step returns gain/10 of that average: the live sample must drop below e.g. 70 % (gain
 * nibble 7) of what the paper looked like just before.
 */

/* 0x207d0 */
static void
sensor_filter_init(void)
{
	int16_t b, n;
	int32_t speed, r;
	uint16_t i;

	wait_motion_done();
	g.sensor_baseline = (int16_t)adc_value();
	b = g.sensor_baseline;
	for (i = 0; i < RING_LEN; i++)
		regmark.sensor_ring[i] = b;
	regmark.sensor_ring_tail = 0;
	/* 1000 / speed as a long division (speed 0 would trap on the H8S) */
	speed = (int32_t)g.sensor_scan_speed;
	if (speed != 0)
		n = (int16_t)(1000 / speed);
	else
		n = 105;
	if (n > 0x69)
		n = 0x69;
	/* the original only clamps the top; keep the index in the ring */
	r = (int32_t)n % (int32_t)RING_LEN;
	if (r < 0)
		r += RING_LEN;
	regmark.sensor_ring_head = (uint32_t)r;
	regmark.sensor_ring_mid = 16;
	regmark.sensor_filter_sum = (int32_t)(uint16_t)((uint16_t)b * 16U);
}

/* 0x208d0 */
static uint16_t
sensor_filter_step(uint8_t axis, uint16_t sample)
{
	int16_t gain;
	struct regmark_state *r = &regmark;

	if (axis == 0)
		gain = g.sensor_gain_x;
	else
		gain = g.sensor_gain_y;

	r->sensor_ring[r->sensor_ring_head] = (int16_t)sample;
	r->sensor_ring_head += 1;
	if (r->sensor_ring_head >= RING_LEN)
		r->sensor_ring_head = 0;
	r->sensor_filter_sum = r->sensor_filter_sum -
	    (int32_t)(uint16_t)r->sensor_ring[r->sensor_ring_tail];
	r->sensor_ring_tail += 1;
	if (r->sensor_ring_tail >= RING_LEN)
		r->sensor_ring_tail = 0;
	r->sensor_filter_sum = r->sensor_filter_sum +
	    (int32_t)(uint16_t)r->sensor_ring[r->sensor_ring_mid];
	r->sensor_ring_mid += 1;
	if (r->sensor_ring_mid >= RING_LEN)
		r->sensor_ring_mid = 0;
	return (uint16_t)(((uint32_t)((int32_t)gain * r->sensor_filter_sum) / 10) >> 4);
}

/* =====================================================================
 * 2. Scan primitives
 *
 * The scans drive the motors directly (motor_run_continuous) and ramp the speed by one
 * step per sample: v = (vx, vy), inc = (ix, iy). Stopping is done by flipping the
 * increments (scan_record_edge) and letting the loop ramp the speed back to zero. While
 * regmark_scan_mode is set, every ordinary move is offset by scan_off_x/y so that
 * positions refer to the sensor instead of the knife (motion_line 0x1d4aa).
 * ===================================================================== */

/*
 * 0x20a08: remember where the edge was and start decelerating.
 * `v` is { vx, vy, ix, iy }.
 */
static void
scan_record_edge(pt_t *edge, const pt_t *pos, int16_t *v)
{
	*edge = *pos;
	v[2] = (int16_t)-v[2];
	v[3] = (int16_t)-v[3];
	v[0] = (int16_t)(v[0] + v[2]);
	v[1] = (int16_t)(v[1] + v[3]);
}

/*
 * 0x20a90: travel limits during a filtered scan. `wide` (set by the TB70 calibration)
 * limits the scan to +-10000 (50 mm) around its start; otherwise X may run back to the
 * sensor offset and forward to 1100 mm past the feed origin, Y between 4 mm and 200 mm
 * of the sensor range.
 *
 * As in the original, the `wide` checks do not test `*fail` first, and in wide Y both
 * tests may fire in the same call (flipping the increments twice).
 */
static void
scan_check_limits(uint8_t axis, uint8_t wide, int16_t speed, pt_t *edge, int16_t *v,
    uint8_t *fail)
{
	pt_t p = get_pos();
	int32_t bias = g.motor_y_bias;
	int32_t off_y = g.scan_off_y;
	int32_t start = regmark.scan_start;
	bool out;

	if (axis == 0) {
		if (wide == 0) {
			if (speed <= 0)
				out = p.x < g.scan_off_x;
			else
				out = p.x > regmark.scan_limit_xmax;
			if (out && *fail == 0) {
				scan_record_edge(edge, &p, v);
				*fail = 1;
			}
		} else if (speed <= 0) {
			if (p.x < start - 10000) {
				scan_record_edge(edge, &p, v);
				*fail = 1;
			}
		} else if (p.x > start + 10000) {
			scan_record_edge(edge, &p, v);
			*fail = 1;
		}
	} else if (wide == 0) {
		if (speed <= 0)
			out = p.y + bias < off_y + 800;
		else
			out = p.y + bias > off_y + 40000;
		if (out && *fail == 0) {
			scan_record_edge(edge, &p, v);
			*fail = 1;
		}
	} else if (speed <= 0) {
		if (p.y < start - 10000) {
			scan_record_edge(edge, &p, v);
			*fail = 1;
		}
		if (p.y + bias < off_y + 800) {
			scan_record_edge(edge, &p, v);
			*fail = 1;
		}
	} else {
		if (p.y > start + 10000) {
			scan_record_edge(edge, &p, v);
			*fail = 1;
		}
		if (p.y > g.travel_max_y) {
			scan_record_edge(edge, &p, v);
			*fail = 1;
		}
	}
}

/*
 * Common tail of the scans: convert the motor position of the edge into device logical
 * coords (`dev_pos`), then restore the real position.
 */
static pt_t
scan_edge_to_logical(pt_t edge)
{
	pt_t saved = get_pos_wait();
	pt_t e;

	g.motor_target_x = edge.x;
	g.motor_target_y = edge.y;
	sync_device_pos();
	e = rm_dev_pos();
	g.motor_target_x = saved.x;
	g.motor_target_y = saved.y;
	sync_device_pos();
	return e;
}

/*
 * 0x20d6a: run one axis until the sensor sees a mark edge.
 *
 * axis      0 = X, 1 = Y (motor axes)
 * filtered  1: adaptive threshold + travel limits (coarse "find" scan);
 *           0: fixed threshold baseline*gain/10, at most 4000 units (20 mm)
 * speed     signed target speed (motor_run_continuous units)
 * fail      set when no edge was found (limit, window, ESC-cancel)
 * edge_out  position (device logical coords) where the edge was seen
 * wide      passed to scan_check_limits
 */
static void
sensor_scan_axis(uint8_t axis, uint8_t filtered, int16_t speed, uint8_t *fail,
    pt_t *edge_out, uint8_t wide)
{
	int16_t v[4] = { 0, 0, 0, 0 };	/* vx, vy, ix, iy */
	int16_t dir = speed > 0 ? 1 : -1;
	int16_t vmax = wabs16(speed);
	bool found = false;
	pt_t edge = { 0, 0 };
	int32_t window_end;
	uint16_t thr, adc;
	pt_t start, p;
	int32_t c;

	sensor_on();
	sensor_filter_init();
	*fail = 0;
	start = get_pos();
	if (axis == 0) {
		thr = (uint16_t)((uint16_t)(g.sensor_baseline * g.sensor_gain_x) / 10);
		v[2] = dir;
		window_end = (start.x + (int32_t)(int16_t)(dir * 4000)) * (int32_t)dir;
		regmark.scan_limit_xmax = g.regmark_feed_origin + 220000;
		regmark.scan_start = start.x;
	} else {
		thr = (uint16_t)((uint16_t)(g.sensor_baseline * g.sensor_gain_y) / 10);
		v[3] = dir;
		window_end = (start.y + (int32_t)(int16_t)(dir * 4000)) * (int32_t)dir;
		regmark.scan_start = start.y;
	}

	for (;;) {
		/* the scan polls as fast as the CPU runs; let the motor interrupts move */
		idle();
		if (wabs16(v[0]) < vmax)
			v[0] = (int16_t)(v[0] + v[2]);
		if (wabs16(v[1]) < vmax)
			v[1] = (int16_t)(v[1] + v[3]);
		adc = adc_value();
		if (filtered != 0) {
			thr = sensor_filter_step(axis, adc);
			if (*fail == 0 && !found)
				scan_check_limits(axis, wide, speed, &edge, v, fail);
		} else {
			p = get_pos();
			c = axis == 0 ? p.x : p.y;
			if (c * (int32_t)dir > window_end && *fail == 0 && !found) {
				scan_record_edge(&edge, &p, v);
				*fail = 1;
			}
		}
		if (g.cancel_request != 0 && !found && *fail == 0) {
			p = get_pos();
			scan_record_edge(&edge, &p, v);
			*fail = 1;
		}
		if (adc < thr && !found && *fail == 0) {
			p = get_pos();
			scan_record_edge(&edge, &p, v);
			found = true;
		}
		motor_run_continuous(1, v[0], v[1]);
		if (v[0] == 0 && v[1] == 0)
			break;
	}
	motor_run_continuous(1, 0, 0);
	sensor_off();
	wait_motion_done();
	*edge_out = scan_edge_to_logical(edge);
}

/*
 * 0x21620: diagonal scan for the automatic first-mark search. Both motors run at the
 * same speed. Portrait: speed > 0 runs (-X, +Y), speed <= 0 runs (+X, -Y). Landscape:
 * (+X, +Y) / (-X, -Y). Fails when the sensor leaves the travel range; always uses the
 * adaptive threshold.
 */
static void
sensor_scan_diag(uint8_t axis_swap, int16_t speed, uint8_t *fail, pt_t *edge_out)
{
	int16_t v[4] = { 0, 0, 0, 0 };
	int16_t vmax = wabs16(speed);
	bool found = false;
	pt_t edge = { 0, 0 };
	uint16_t adc, thr;
	pt_t p;

	sensor_on();
	sensor_filter_init();
	*fail = 0;
	if (axis_swap == 0) {
		v[2] = speed > 0 ? -1 : 1;
		v[3] = speed > 0 ? 1 : -1;
	} else {
		v[2] = speed > 0 ? 1 : -1;
		v[3] = v[2];
	}
	for (;;) {
		idle();
		if (wabs16(v[0]) < vmax)
			v[0] = (int16_t)(v[0] + v[2]);
		if (wabs16(v[1]) < vmax)
			v[1] = (int16_t)(v[1] + v[3]);
		adc = adc_value();
		thr = sensor_filter_step(0, adc);
		if (*fail == 0 && !found) {
			p = get_pos();
			p.x = p.x - g.scan_off_x;
			p.y = p.y - g.scan_off_y;
			/* both tests may fire in one pass, as in the original */
			if (p.x < -9 || p.y < -9) {
				scan_record_edge(&edge, &p, v);
				*fail = 1;
			}
			if (p.x > g.travel_max_x + 10 || p.y > g.travel_max_y + 10) {
				scan_record_edge(&edge, &p, v);
				*fail = 1;
			}
		}
		if (g.cancel_request != 0 && !found && *fail == 0) {
			p = get_pos();
			scan_record_edge(&edge, &p, v);
			*fail = 1;
		}
		if (adc < thr && !found && *fail == 0) {
			p = get_pos();
			scan_record_edge(&edge, &p, v);
			found = true;
		}
		motor_run_continuous(1, v[0], v[1]);
		if (v[0] == 0 && v[1] == 0)
			break;
	}
	motor_run_continuous(1, 0, 0);
	sensor_off();
	wait_motion_done();
	*edge_out = scan_edge_to_logical(edge);
}

/*
 * 0x2114c: find the centre line of a mark bar that crosses the logical X axis ahead of
 * the sensor (dir = +1 or -1).
 *
 * 1. fast filtered scan in `dir` until the bar is hit (edge E1);
 * 2. back off to E1 - dir*400 (2 mm), slow precise scan forward: E2;
 * 3. go to E1 + dir*600 (3 mm, past the bar), slow scan back: E3;
 * 4. centre = (E2 + E3) / 2, written to *out. regmark_result = fail.
 *
 * In landscape the logical X axis is motor Y and runs negative. `wide` is 1 only for the
 * TB70 calibration (+-50 mm window).
 */
static void
regmark_locate_x(int8_t dir, uint8_t wide, pt_t *out)
{
	uint8_t axis = g.landscape != 0 ? 1 : 0;
	int16_t sign = g.landscape != 0 ? -1 : 1;
	int16_t dir16 = (int16_t)dir;
	uint8_t fail = 0;
	pt_t e1 = { 0, 0 };
	/* the original leaves e2 uninitialised on early failure (callers ignore *out then) */
	pt_t e2 = { 0, 0 };
	pt_t e3 = { 0, 0 };
	pt_t start;
	int16_t speed;

	g.cancel_request = 0;
	wait_motion_done();
	sync_device_pos();
	start = rm_dev_pos();

	speed = (int16_t)((int16_t)(dir16 * g.sensor_scan_speed) * sign);
	sensor_scan_axis(axis, 1, speed, &fail, &e1, wide);
	g.regmark_result = fail;
	if (fail != 0) {
		*out = e2;
		return;
	}
	move_clamped_wait(e1.x - (int32_t)(int16_t)(dir16 * 400), start.y, 0);
	wait_motion_done();
	sensor_scan_axis(axis, 0, (int16_t)(dir16 * sign), &fail, &e2, wide);
	g.regmark_result = fail;
	if (fail != 0) {
		*out = e2;
		return;
	}
	move_clamped_wait(e1.x + (int32_t)(int16_t)(dir16 * 600), start.y, 0);
	wait_motion_done();
	sensor_scan_axis(axis, 0, (int16_t)-(int16_t)(dir16 * sign), &fail, &e3, wide);
	g.regmark_result = fail;
	if (fail != 0) {
		*out = e2;
		return;
	}
	out->x = (e2.x + e3.x) / 2;
	out->y = (e2.y + e3.y) / 2;
}

/* 0x2135c: same for a bar crossing the logical Y axis. */
static void
regmark_locate_y(int8_t dir, uint8_t wide, pt_t *out)
{
	uint8_t axis = g.landscape != 0 ? 0 : 1;
	int16_t dir16 = (int16_t)dir;
	uint8_t fail = 0;
	pt_t e1 = { 0, 0 };
	/* the original leaves e2 uninitialised on early failure (callers ignore *out then) */
	pt_t e2 = { 0, 0 };
	pt_t e3 = { 0, 0 };
	pt_t start;
	int16_t speed;

	g.cancel_request = 0;
	wait_motion_done();
	sync_device_pos();
	start = rm_dev_pos();

	speed = (int16_t)(dir16 * g.sensor_scan_speed);
	sensor_scan_axis(axis, 1, speed, &fail, &e1, wide);
	g.regmark_result = fail;
	if (fail != 0) {
		*out = e2;
		return;
	}
	move_clamped_wait(start.x, e1.y - (int32_t)(int16_t)(dir16 * 400), 0);
	wait_motion_done();
	sensor_scan_axis(axis, 0, dir16, &fail, &e2, wide);
	g.regmark_result = fail;
	if (fail != 0) {
		*out = e2;
		return;
	}
	move_clamped_wait(start.x, e1.y + (int32_t)(int16_t)(dir16 * 600), 0);
	wait_motion_done();
	sensor_scan_axis(axis, 0, (int16_t)-dir16, &fail, &e3, wide);
	g.regmark_result = fail;
	if (fail != 0) {
		*out = e2;
		return;
	}
	out->x = (e2.x + e3.x) / 2;
	out->y = (e2.y + e3.y) / 2;
}

/*
 * 0x21546: move (pen up/down) to a logical position, clamping Y to the machine range,
 * and wait. Returns 1 if Y had to be clamped -- the searches treat that as "mark outside
 * the reachable area".
 */
int16_t
move_clamped_wait(int32_t x, int32_t y, int16_t pen)
{
	int32_t p[2] = { 0, 0 };
	int16_t clamped = 0;

	apply_orientation(x, y, p);
	if (p[1] < g.mach_ymin) {
		p[1] = g.mach_ymin;
		clamped = 1;
	}
	if (p[1] > g.mach_ymax) {
		p[1] = g.mach_ymax;
		clamped = 1;
	}
	distcorr_to_user(p);
	g.move_last_x = p[0];
	g.move_last_y = p[1];
	queue_segment(p[0], p[1], pen);
	pen_return_to_saved();
	motion_drain();
	wait_motion_done();
	return clamped;
}

/* =====================================================================
 * 3. Mark search
 *
 * A mark is an "L" of two bars, each regmark_length mm long (TB51, 5..20, default 10).
 * Every bar is sampled once with locate_x / locate_y; the sample is a point on the bar's
 * centre line.
 *
 *   P0 Y-bar of mark 1      P1 X-bar of mark 1
 *   P2 Y-bar of mark 2      P3 X-bar of mark 2      (mark 2 along +X)
 *   P4 X-bar of mark 3      P5 Y-bar of mark 3      (mark 3 along +Y, 3-mark only)
 *
 * ("Y-bar" = bar parallel to Y, found by scanning along X.)
 * ===================================================================== */

/* Arm length in units (`regmark_length * 200`). */
static int32_t
rm_len(void)
{
	return (int32_t)(int8_t)g.regmark_length * 200;
}

/*
 * 0x15a1a: where to start looking for marks 2/3 relative to mark 1. If a nominal
 * distance d was given (TB23,d,...) start 10 mm short of it; otherwise scan from right
 * next to mark 1 until the next bar.
 */
void
regmark_compute_spans(void)
{
	int32_t len = rm_len();
	struct regmark_state *r = &regmark;
	int32_t dx, dy;

	dx = r->regmark_dist_x - 2000;
	if (dx < len) {
		r->span_x1 = 0;
		r->span_x2 = len / 2;
	} else {
		r->span_x1 = dx;
		r->span_x2 = dx;
	}
	dy = r->regmark_dist_y - 2000;
	if (dy < len) {
		r->span_y1 = 0;
		r->span_y2 = len / 2;
	} else {
		r->span_y1 = dy;
		r->span_y2 = dy;
	}
}

/* 0x15b16: distance between mark 1 and the new feed origin. */
int32_t
regmark_origin_margin(void)
{
	int32_t m = 0;

	if ((cfg_hi() & CFG_TYPE_MASK) == CFG_TYPE2)
		m = rm_len() / 2;
	if (g.landscape == 0) {
		if (regmark.regmark_offset_x < 0)
			m = m - regmark.regmark_offset_x;
	} else if (regmark.regmark_offset_y < 0)
		m = m - regmark.regmark_offset_y;
	return m + 4000;	/* + 20 mm */
}

/*
 * 0x15212: type-1 marks (TB52,1). Every scan runs in the + direction: the arms of each L
 * point away from the page (outward corners). Returns 0x10 when the 2-mark search ends
 * early; regmark_result is the real status.
 */
uint8_t
regmark_find_type1(void)
{
	int32_t half = rm_len() / 2;
	pt_t s = { 0, 0 };
	pt_t a, b;

	regmark_locate_x(1, 0, &s);	/* Y-bar of mark 1 */
	regmark.regmark_samples[0] = s;
	if (g.regmark_result != 0)
		return g.regmark_result;
	a = regmark.regmark_samples[0];
	b = a;
	a.x = a.x + regmark.span_x1;
	if (move_clamped_wait(a.x, a.y, 0) != 0) {
		g.regmark_result = 1;
		return 1;
	}
	regmark_locate_x(1, 0, &s);	/* Y-bar of mark 2 */
	regmark.regmark_samples[2] = s;
	if (g.regmark_result != 0)
		return g.regmark_result;
	a = regmark.regmark_samples[2];
	a.x = a.x + half;
	if (move_clamped_wait(a.x, a.y, 0) != 0) {
		g.regmark_result = 1;
		return 1;
	}
	regmark_locate_y(1, 0, &s);	/* X-bar of mark 2, +X of its Y-bar */
	regmark.regmark_samples[3] = s;
	if (g.regmark_result != 0)
		return g.regmark_result;
	b.x = b.x - half;
	if (move_clamped_wait(b.x, b.y, 0) != 0) {
		g.regmark_result = 1;
		return 1;
	}
	regmark_locate_y(1, 0, &s);	/* X-bar of mark 1, -X of its Y-bar */
	regmark.regmark_samples[1] = s;
	if (g.regmark_result != 0)
		return g.regmark_result;
	if ((cfg_hi() & CFG_SEARCH_MASK) == CFG_SEARCH_2MARK)
		return 0x10;
	a = regmark.regmark_samples[1];
	a.y = a.y + regmark.span_y1;
	if (move_clamped_wait(a.x, a.y, 0) != 0) {
		g.regmark_result = 1;
		return 1;
	}
	regmark_locate_y(1, 0, &s);	/* X-bar of mark 3 */
	regmark.regmark_samples[4] = s;
	if (g.regmark_result != 0)
		return g.regmark_result;
	a = regmark.regmark_samples[4];
	a.y = a.y + half;
	if (move_clamped_wait(a.x, a.y, 0) != 0) {
		g.regmark_result = 1;
		return 1;
	}
	regmark_locate_x(1, 0, &s);	/* Y-bar of mark 3 */
	regmark.regmark_samples[5] = s;
	return g.regmark_result;
}

/*
 * 0x154ca: type-2 marks (default). The arms of each L point into the page (inward
 * corners): mark 1 is found by scanning back (-X, -Y), mark 2 by scanning +X, mark 3 by
 * scanning +Y.
 */
uint8_t
regmark_find_type2(void)
{
	int32_t half = rm_len() / 2;
	pt_t s = { 0, 0 };
	pt_t a, b;
	int32_t p0x, p1y;

	regmark_locate_x(-1, 0, &s);	/* Y-bar of mark 1, behind the sensor */
	regmark.regmark_samples[0] = s;
	a = regmark.regmark_samples[0];
	p0x = a.x;
	if (g.regmark_result != 0)
		return g.regmark_result;
	a.x = a.x + half;
	if (move_clamped_wait(a.x, a.y, 0) != 0) {
		g.regmark_result = 1;
		return 1;
	}
	regmark_locate_y(-1, 0, &s);	/* X-bar of mark 1 */
	regmark.regmark_samples[1] = s;
	p1y = s.y;
	if (g.regmark_result != 0)
		return g.regmark_result;
	if (move_clamped_wait(p0x + regmark.span_x2, a.y, 0) != 0) {
		g.regmark_result = 1;
		return 1;
	}
	regmark_locate_x(1, 0, &s);	/* Y-bar of mark 2 */
	regmark.regmark_samples[2] = s;
	b = s;
	if (g.regmark_result != 0)
		return g.regmark_result;
	b.x = b.x - half;
	if (move_clamped_wait(b.x, b.y, 0) != 0) {
		g.regmark_result = 1;
		return 1;
	}
	regmark_locate_y(-1, 0, &s);	/* X-bar of mark 2 */
	regmark.regmark_samples[3] = s;
	if (g.regmark_result != 0)
		return g.regmark_result;
	if ((cfg_hi() & CFG_SEARCH_MASK) == CFG_SEARCH_2MARK)
		return 0x10;
	if (move_clamped_wait(a.x, p1y + regmark.span_y2, 0) != 0) {
		g.regmark_result = 1;
		return 1;
	}
	regmark_locate_y(1, 0, &s);	/* X-bar of mark 3 */
	regmark.regmark_samples[4] = s;
	if (g.regmark_result != 0)
		return g.regmark_result;
	b = s;
	b.y = b.y - half;
	if (move_clamped_wait(b.x, b.y, 0) != 0) {
		g.regmark_result = 1;
		return 1;
	}
	regmark_locate_x(-1, 0, &s);	/* Y-bar of mark 3 */
	regmark.regmark_samples[5] = s;
	return g.regmark_result;
}

/*
 * 0x15bbc: automatic search for mark 1 (TB12x). From the current position it sweeps
 * diagonals between the X and Y axes, alternating (k*s, 0) -> up-left and (0, k*s) ->
 * down-right, with s = 1.6*L mm, until a diagonal crosses a bar, giving up after 100 mm.
 * It then crosses the other arm along X or Y and parks the sensor half an arm inside the
 * bar, which is where find_type1/2 expect to start.
 */
int32_t
regmark_scan_first(void)
{
	int16_t len = (int16_t)(int8_t)g.regmark_length;
	/* 0.8 * L mm, 16-bit as in the original */
	int32_t step = (int32_t)(int16_t)((int16_t)(len * 0x640) / 10);
	int32_t dx = -step;
	int32_t dy = 0;
	int16_t speed = (int16_t)((int16_t)(g.sensor_scan_speed * 10) / 14);
	uint8_t fail = 0;
	pt_t hit = { 0, 0 };
	pt_t e = { 0, 0 };
	uint8_t landscape = g.landscape;
	uint8_t axis;
	int16_t spd;

	if (speed < 1)
		speed = 1;
	g.regmark_result = 0;
	for (;;) {
		dx = dx + step * 2;
		if (dx > 20000) {
			g.regmark_result = 1;
			return 1;
		}
		move_clamped_wait(dx, 0, 0);
		sensor_scan_diag(landscape, speed, &fail, &hit);
		if (fail == 0) {
			/* hit the Y-bar: cross it along +X from 1.5 L before it */
			hit.x = hit.x - (int32_t)((int16_t)(len * 600) / 2);
			if (hit.x < 0)
				hit.x = 0;
			hit.y = hit.y + (int32_t)((int16_t)(len * 200) / 2);
			move_clamped_wait(hit.x, hit.y, 0);
			if (landscape != 0) {
				axis = 1;
				spd = (int16_t)-g.sensor_scan_speed;
			} else {
				axis = 0;
				spd = g.sensor_scan_speed;
			}
			sensor_scan_axis(axis, 1, spd, &fail, &e, 1);
			g.regmark_result = fail;
			if (fail != 0)
				return 1;
			return (int32_t)move_clamped_wait(
			    e.x + (int32_t)((int16_t)(len * 200) / 2), e.y, 0);
		}
		dy = dy + step * 2;
		if (dy > 20000) {
			g.regmark_result = 1;
			return 1;
		}
		move_clamped_wait(0, dy, 0);
		sensor_scan_diag(landscape, (int16_t)-speed, &fail, &hit);
		if (fail == 0)
			break;
	}
	/* hit the X-bar: cross it along +Y from 1.5 L before it */
	hit.y = hit.y - (int32_t)((int16_t)(len * 600) / 2);
	if (hit.y < 0)
		hit.y = 0;
	hit.x = hit.x + (int32_t)((int16_t)(len * 200) / 2);
	move_clamped_wait(hit.x, hit.y, 0);
	axis = landscape != 0 ? 0 : 1;
	spd = g.sensor_scan_speed;
	sensor_scan_axis(axis, 1, spd, &fail, &e, 1);
	g.regmark_result = fail;
	if (fail != 0)
		return 1;
	return (int32_t)move_clamped_wait(e.x, e.y + (int32_t)((int16_t)(len * 200) / 2), 0);
}

/* Common tail of both searches: undo the page set-up after a failure. */
static void
regmark_search_failed(uint8_t saved_media_mode)
{
	pt_t pos;

	wait_motion_done();
	set_media_mode(saved_media_mode);
	pos = get_pos_wait();
	if (g.cancel_request == 0)
		set_carriage_origin(pos.x + g.feed_total, pos.y);
	else
		set_carriage_origin(0, pos.y);
	g.feed_total = 0;
	regmark_clear_transform();
	g.page_length = 200000;	/* 1000 mm */
	g.page_width = 40000;	/* 200 mm */
	g.mach_xmax = g.page_length;	/* __movblk(&page_length, &mach_xmax, 8) */
	g.mach_ymax = g.page_width;
}

/* Common set-up of both searches. */
static uint8_t
regmark_search_begin(void)
{
	uint8_t saved;

	motion_flush();
	pen_return_to_saved();
	motion_drain();
	wait_motion_done();
	page_limits_apply(1);
	saved = g.media_mode;
	set_media_mode(1);
	g.orient_off_y = 0;
	g.orient_off_x = 0;
	regmark_clear_transform();
	regmark_compute_spans();
	regmark_clear_transform();
	return saved;
}

/* Common end: compute transform if enabled, report "%5d" + ETX. */
static void
regmark_search_end(uint8_t saved)
{
	int32_t r;

	if (g.regmark_result == 0) {
		if ((cfg_hi() & CFG_ENABLE) != 0) {
			regmark_compute_transform();
			if (g.regmark_result != 0)
				regmark_search_failed(saved);
			else
				wait_motion_done();
		} else {
			wait_motion_done();
			wait_motion_done();
		}
	} else
		regmark_search_failed(saved);
	regmark_goto_origin();
	reply_begin(1);
	r = (int32_t)(int8_t)g.regmark_result;
	reply_number_end(5, r);	/* "    0" = found */
}

/*
 * 0x1575a, TB22 / TB23: the user has put the sensor on mark 1. The feed origin is moved
 * to `margin` behind the sensor, the page is set to 1100 mm minus that, and the marks are
 * searched.
 */
void
regmark_search_manual(void)
{
	uint8_t saved = regmark_search_begin();
	pt_t pos, dp;
	int32_t n;

	pos = get_pos_wait();
	g.regmark_feed_origin = regmark_origin_margin();
	n = pos.x - g.regmark_feed_origin;
	g.feed_total = g.feed_total + n;
	g.page_length = 220000 - n;
	g.page_width = 40000;
	g.mach_xmax = g.page_length;
	g.mach_ymax = g.page_width;
	set_carriage_origin(g.regmark_feed_origin, pos.y);
	sync_device_pos();
	g.cancel_request = 0;
	g.regmark_scan_mode = 1;	/* moves now position the sensor */
	dp = rm_dev_pos();
	move_clamped_wait(dp.x, dp.y, 0);
	if ((cfg_hi() & CFG_TYPE_MASK) == CFG_TYPE1)
		regmark_find_type1();
	else
		regmark_find_type2();
	g.regmark_scan_mode = 0;
	regmark_search_end(saved);
}

/* 0x15fb2, TB122 / TB123: find mark 1 automatically, then as above. */
void
regmark_search_auto(void)
{
	uint8_t saved = regmark_search_begin();

	g.cancel_request = 0;
	g.regmark_scan_mode = 1;
	regmark_scan_first();
	if (g.regmark_result == 0) {
		if ((cfg_hi() & CFG_TYPE_MASK) == CFG_TYPE1)
			regmark_find_type1();
		else
			regmark_find_type2();
	}
	g.regmark_scan_mode = 0;
	regmark_search_end(saved);
}

/* 0x1596c: put the knife at user (0,0) of the registered page. */
void
regmark_goto_origin(void)
{
	pt_t p = { 0, 0 };

	if (g.regmark_active != 0)
		regmark_transform(&p, 0, 0);
	p.x = p.x + g.regmark_off_x;
	p.y = p.y + g.regmark_off_y;
	device_plot_nocal(p.x, p.y, 0);
	pen_return_to_saved();
	motion_drain();
	wait_motion_done();
	sync_device_pos();
}

/* =====================================================================
 * 4. Geometry
 * ===================================================================== */

/* 0x05452 */
void
regmark_get_mark(int16_t idx, int32_t *x, int32_t *y)
{
	const int32_t *m = regmark.regmark_marks;

	switch (idx) {
	case 0:
	case 1:
		*x = m[0];
		*y = m[1];
		break;
	case 2:
		*x = m[2];
		*y = m[3];
		break;
	case 3:
		*x = m[4];
		*y = m[5];
		break;
	default:
		break;
	}
}

/*
 * 0x05082: foot of the perpendicular from point a onto the line b-c, i.e. the corner of
 * an L whose second arm passes through `a` at a right angle. *parallel = 1 (and (0,0)) if
 * a lies on the line in the degenerate axis-parallel cases.
 */
void
regmark_axis_intersect(int16_t *parallel, pt_t *out, pt_t c, pt_t b, pt_t a)
{
	double m, b1, m2, b2, x;

	*parallel = 0;
	if (c.x == b.x) {
		/* line b-c vertical */
		if (a.x == c.x) {
			out->x = 0;
			out->y = 0;
			*parallel = 1;
		} else {
			out->x = c.x;
			out->y = a.y;
		}
		return;
	}
	if (c.y == b.y) {
		/* line b-c horizontal */
		if (a.y == c.y) {
			out->x = 0;
			out->y = 0;
			*parallel = 1;
		} else {
			out->x = a.x;
			out->y = c.y;
		}
		return;
	}
	m = ((double)c.y - (double)b.y) / ((double)c.x - (double)b.x);
	b1 = ((double)c.y * (double)b.x - (double)b.y * (double)c.x) /
	    ((double)b.x - (double)c.x);
	m2 = D_MINUS_ONE / m;
	b2 = (double)a.y - m2 * (double)a.x;
	if (m == m2) {
		out->x = 0;
		out->y = 0;
		*parallel = 1;
		return;
	}
	x = (b2 - b1) / (m - m2);
	out->x = (int32_t)x;
	out->y = (int32_t)(m * x + b1);
}

/* 0x048ba: intersection of line a-b with line c-d (3-mark origin corner). */
void
regmark_line_intersect(int16_t *parallel, pt_t *out, pt_t d, pt_t c, pt_t b, pt_t a)
{
	double m1 = 0.0, b1 = 0.0, m2 = 0.0, b2 = 0.0;
	double x;

	*parallel = 0;
	if (d.x == c.x && b.x == a.x) {
		out->x = 0;
		out->y = 0;
		*parallel = 1;
		return;
	}
	if (b.x != a.x) {
		m2 = ((double)a.y - (double)b.y) / ((double)a.x - (double)b.x);
		b2 = ((double)a.y * (double)b.x - (double)b.y * (double)a.x) /
		    ((double)b.x - (double)a.x);
	}
	if (d.x != c.x) {
		m1 = ((double)c.y - (double)d.y) / ((double)c.x - (double)d.x);
		b1 = ((double)c.y * (double)d.x - (double)d.y * (double)c.x) /
		    ((double)d.x - (double)c.x);
	}
	if (d.x == c.x) {
		/* c-d vertical */
		out->x = d.x;
		out->y = (int32_t)(m2 * (double)d.x + b2);
		return;
	}
	if (b.x == a.x) {
		/* a-b vertical */
		out->x = b.x;
		out->y = (int32_t)(m1 * (double)b.x + b1);
		return;
	}
	if (m1 == m2) {
		out->x = 0;
		out->y = 0;
		*parallel = 1;
		return;
	}
	x = (b2 - b1) / (m1 - m2);
	out->x = (int32_t)x;
	out->y = (int32_t)(m1 * x + b1);
}

static void
set_mark(uint32_t i, pt_t p)
{
	regmark.regmark_marks[i * 2] = p.x;
	regmark.regmark_marks[i * 2 + 1] = p.y;
}

/* 0x046b8: mark corners from the bar samples. The parallel flag is ignored. */
void
regmark_find_corners(void)
{
	pt_t p[6];
	int16_t par = 0;
	pt_t m = { 0, 0 };

	memcpy(p, regmark.regmark_samples, sizeof p);
	if ((cfg_hi() & CFG_SEARCH_MASK) == CFG_SEARCH_2MARK) {
		/* X-axis line through both X-bars; drop the Y-bar samples onto it */
		regmark_axis_intersect(&par, &m, p[1], p[3], p[0]);
		set_mark(0, m);
		regmark_axis_intersect(&par, &m, p[1], p[3], p[2]);
		set_mark(1, m);
	} else {
		/* origin = X-line (P1,P3) x Y-line (P0,P5); marks 2, 3 projected */
		regmark_line_intersect(&par, &m, p[1], p[3], p[0], p[5]);
		set_mark(0, m);
		regmark_axis_intersect(&par, &m, p[1], p[3], p[2]);
		set_mark(1, m);
		regmark_axis_intersect(&par, &m, p[0], p[5], p[4]);
		set_mark(2, m);
	}
}

/*
 * 0x045e4 (the firmware leaves rm_yy = 0 and rm_xy = 1.0 here; harmless, the transform
 * is only used while regmark_active is set)
 */
void
regmark_clear_transform(void)
{
	g.regmark_active = 0;
	g.rm_scale_on = 0;
	regmark.rm_flag_ac = 0;
	g.rm_yx = D_ZERO;
	g.rm_xx = D_ONE;
	g.rm_yy = D_ZERO;
	g.rm_xy = D_ONE;
	regmark.rm_yy_fx = 0;
	regmark.rm_yx_fx = 0;
	regmark.rm_xy_fx = 0x4000;
	regmark.rm_xx_fx = 0x4000;
	g.rm_sx = D_ONE;
	g.rm_sy = D_ONE;
	regmark.rm_sx_fx = 0x4000;
	regmark.rm_sy_fx = 0x4000;
	g.regmark_off_x = 0;
	g.regmark_off_y = 0;
	regmark.rm_unk_a6 = 0;
}

/*
 * 0x05bc0: mark1->mark2 distance. With TB55 enabled and a nominal distance given
 * (TB2x/12x x), store the scale nominal/measured (accepted 0.6667..2.0, else 1.0) and
 * return the nominal distance; otherwise return measured + 3 mm. Used as the clip-area
 * size.
 */
int32_t
regmark_scale_x(double dx, double dy)
{
	double meas = sqrt(dx * dx + dy * dy);

	if (regmark.regmark_dist_x == 0 || (cfg_hi() & CFG_SCALE) == 0) {
		g.rm_sx = D_ONE;
		regmark.rm_sx_fx = 0x4000;
	} else {
		g.rm_sx = (double)regmark.regmark_dist_x / meas;
		if (g.rm_sx < SCALE_MIN || g.rm_sx > SCALE_MAX) {
			regmark_scale_fail_hook();	/* empty */
			g.rm_sx = D_ONE;
			regmark.rm_sx_fx = 0x4000;
		} else {
			/* (int)(long): 2.0 gives 0x8000, which wraps negative as on the H8S */
			regmark.rm_sx_fx = (int16_t)(int32_t)(g.rm_sx * FX14);
		}
	}
	if (regmark.rm_sx_fx != 0x4000) {
		g.rm_scale_on = 1;
		return regmark.regmark_dist_x;
	}
	return (int32_t)(meas + AREA_PAD);
}

/* 0x05d40: same for mark1->mark3. */
int32_t
regmark_scale_y(double dx, double dy)
{
	double meas = sqrt(dx * dx + dy * dy);

	if (regmark.regmark_dist_y == 0 || (cfg_hi() & CFG_SCALE) == 0) {
		g.rm_sy = D_ONE;
		regmark.rm_sy_fx = 0x4000;
	} else {
		g.rm_sy = (double)regmark.regmark_dist_y / meas;
		if (g.rm_sy < SCALE_MIN || g.rm_sy > SCALE_MAX) {
			regmark_scale_fail_hook();
			g.rm_sy = D_ONE;
			regmark.rm_sy_fx = 0x4000;
		} else
			regmark.rm_sy_fx = (int16_t)(int32_t)(g.rm_sy * FX14);
	}
	if (regmark.rm_sy_fx != 0x4000) {
		g.rm_scale_on = 1;
		return regmark.regmark_dist_y;
	}
	return (int32_t)(meas + AREA_PAD);
}

/* 0x05ec0: empty hook called when a TB55 scale is out of range. */
void
regmark_scale_fail_hook(void)
{
}

static void
regmark_fail_park(void)
{
	g.regmark_result = 1;
	device_plot_nocal(0, 0, 0);
	pen_return_to_saved();
	motion_drain();
}

/*
 * 0x054e4: build the registration transform from the mark corners.
 *
 * X axis = unit vector mark1->mark2 (must point +X within +-5 deg)
 * Y axis = 2 marks: X axis turned by +90 deg;
 *          3 marks: unit vector mark1->mark3 (must point +Y within +-5 deg), so a skewed
 *          (non-square) print is followed too
 *
 * x' = rm_xx*x + rm_xy*y,   y' = rm_yy*y + rm_yx*x
 *
 * The page origin (regmark_off) is mark 1 plus the TB54 offset rotated into the mark
 * frame. Plotting is clipped to the rectangle spanned by the marks (rm_area_*):
 * 0..dist+3 mm - offset, Y unbounded (1000 mm) with 2 marks. On success the knife goes to
 * the new origin.
 */
void
regmark_compute_transform(void)
{
	int32_t m1x = 0, m1y = 0, m2x = 0, m2y = 0, m3x = 0, m3y = 0, ox = 0, oy = 0;
	double slope = 0.0;
	pt_t off = { 0, 0 };
	double dx, dy, len, ex, ey;
	int32_t sx, sy, offx, offy, save_ox, save_oy;

	regmark_find_corners();
	regmark_clear_transform();
	g.rm_area_xmin = 0;
	g.rm_area_ymin = 0;
	g.rm_last_outcode = 0;
	regmark_get_mark(1, &m1x, &m1y);
	regmark_get_mark(2, &m2x, &m2y);
	dx = (double)(int32_t)(m2x - m1x);
	dy = (double)(int32_t)(m2y - m1y);
	if (dx == D_ZERO && dy == D_ZERO) {
		g.regmark_result = 1;
		regmark_clear_transform();
		device_plot_nocal(0, 0, 0);
		pen_return_to_saved();
		motion_drain();
		return;
	}
	if (dx == D_ZERO)
		dx = D_MINUS_ONE;	/* forces the failure below */
	else
		slope = dy / dx;
	if (dx <= D_ZERO || slope > TAN5 || slope < -TAN5) {
		regmark_fail_park();
		return;
	}
	len = sqrt(dx * dx + dy * dy);

	if ((cfg_hi() & CFG_SEARCH_MASK) == CFG_SEARCH_2MARK) {
		g.rm_yx = dy / len;	/* sin */
		g.rm_xx = dx / len;	/* cos */
		regmark.rm_yx_fx = (int16_t)(int32_t)(g.rm_yx * FX14);
		regmark.rm_xx_fx = (int16_t)(int32_t)(g.rm_xx * FX14);
		g.rm_yy = g.rm_xx;
		g.rm_xy = -g.rm_yx;
		regmark.rm_yy_fx = regmark.rm_xx_fx;
		regmark.rm_xy_fx = (int16_t)-regmark.rm_yx_fx;
		sx = regmark_scale_x(dx, dy);
		g.rm_area_xmax = sx - regmark.regmark_offset_x;
		g.rm_area_ymax = 200000;
	} else {
		regmark_get_mark(3, &m3x, &m3y);
		g.rm_yx = dy / len;
		g.rm_xx = dx / len;
		regmark.rm_yx_fx = (int16_t)(int32_t)(g.rm_yx * FX14);
		regmark.rm_xx_fx = (int16_t)(int32_t)(g.rm_xx * FX14);
		ex = (double)(int32_t)(m3x - m1x);
		ey = (double)(int32_t)(m3y - m1y);
		if (ey == D_ZERO)
			ey = D_MINUS_ONE;
		else
			slope = ex / ey;
		if (ey <= D_ZERO || slope > TAN5 || slope < -TAN5) {
			regmark_fail_park();
			return;
		}
		len = sqrt(ex * ex + ey * ey);
		if (len == D_ZERO) {
			regmark_fail_park();
			return;
		}
		g.rm_yy = ey / len;
		g.rm_xy = ex / len;
		regmark.rm_yy_fx = (int16_t)(int32_t)(g.rm_yy * FX14);
		regmark.rm_xy_fx = (int16_t)(int32_t)(g.rm_xy * FX14);
		sx = regmark_scale_x(dx, dy);
		g.rm_area_xmax = sx - regmark.regmark_offset_x;
		sy = regmark_scale_y(ex, ey);
		g.rm_area_ymax = sy - regmark.regmark_offset_y;
	}

	regmark_get_mark(0, &ox, &oy);
	offx = regmark.regmark_offset_x;
	offy = regmark.regmark_offset_y;
	regmark_transform(&off, offx, offy);
	ox = ox + off.x;
	oy = oy + off.y;
	g.regmark_active = 1;
	save_ox = g.orient_off_x;
	save_oy = g.orient_off_y;
	origin_reset(1);
	g.orient_off_x = save_ox;
	g.orient_off_y = save_oy;
	g.regmark_off_x = ox;
	g.regmark_off_y = oy;
	device_plot_raw(0, 0, 0);
	pen_return_to_saved();
	motion_drain();
	sync_device_pos();
}

/* Endpoint a of a-b moved 3000 units further away from b (closure of regmark_extend_segment). */
static int32_t
ext(int32_t a, int32_t b, double len)
{
	return (int32_t)((double)a + (double)((int32_t)(a - b) * 3000) / len);
}

/* 0x05ecc: lengthen p1-p2 by 3000 units (15 mm) at both ends. */
void
regmark_extend_segment(int32_t *p1, int32_t *p2)
{
	double dx = (double)(int32_t)(p1[0] - p2[0]);
	double dy = (double)(int32_t)(p1[1] - p2[1]);
	double len = sqrt(dx * dx + dy * dy);
	int32_t a0, a1, b0, b1;

	a0 = ext(p1[0], p2[0], len);
	a1 = ext(p1[1], p2[1], len);
	b0 = ext(p2[0], p1[0], len);
	b1 = ext(p2[1], p1[1], len);
	p1[0] = a0;
	p1[1] = a1;
	p2[0] = b0;
	p2[1] = b1;
}

/* =====================================================================
 * 5. Use in the device pipeline
 *
 * plot_device (0x1c572) adds the origin offsets, then, while regmark_active, clips every
 * segment against rm_area_* (regmark_clip_plot) before device_plot; apply_regmark_and_cal
 * (0x1c918) applies regmark_transform and adds regmark_off. With TB55 scaling the point
 * is first multiplied by rm_sx/rm_sy.
 * ===================================================================== */

/* 0x1c6c4 */
void
regmark_transform(pt_t *out, int32_t x, int32_t y)
{
	if (g.rm_scale_on != 0) {
		x = (int32_t)((double)x * g.rm_sx);
		y = (int32_t)((double)y * g.rm_sy);
	}
	out->x = (int32_t)((double)x * g.rm_xx + (double)y * g.rm_xy);
	out->y = (int32_t)((double)y * g.rm_yy + (double)x * g.rm_yx);
}

/* 0x1c242 */
int16_t
regmark_area_outcode(const int32_t *p)
{
	int16_t c = 0;

	if (p[0] > g.rm_area_xmax)
		c = 1;
	else if (p[0] < g.rm_area_xmin)
		c = 2;
	if (p[1] > g.rm_area_ymax)
		c |= 4;
	else if (p[1] < g.rm_area_ymin)
		c |= 8;
	return c;
}

/* =====================================================================
 * 6. Commands
 * ===================================================================== */

/* 0x20616: power-on defaults. */
void
regmark_init(void)
{
	uint8_t hi = cfg_hi();
	uint8_t b, s;

	hi = (uint8_t)(hi & ~CFG_SEARCH_MASK);
	hi = (uint8_t)(hi & ~CFG_SCALE);
	hi = (uint8_t)((hi & ~CFG_TYPE_MASK) | CFG_TYPE2);
	hi = (uint8_t)(hi & ~CFG_ENABLE);
	set_cfg_hi(hi);
	g.regmark_length = 10;
	regmark.regmark_offset_x = 0;
	regmark.regmark_offset_y = 0;
	regmark.regmark_dist_x = 0;
	regmark.regmark_dist_y = 0;
	/* edge = below gain/10 of paper (EEPROM 0x29 is read twice, as in the original) */
	b = eeprom_read_byte(0x300029);
	g.sensor_gain_x = (int16_t)(b & 0x0f);
	b = eeprom_read_byte(0x300029);
	g.sensor_gain_y = (int16_t)(b >> 4);
	s = eeprom_read_byte(0x300028);
	g.sensor_scan_speed = (int16_t)((int16_t)s << 1);
	regmark_load_calibration();
	g.regmark_scan_mode = 0;
	g.landscape = 0;
}

/*
 * 0x206d6: sensor position relative to the knife. Nominally 15 mm along -Y (3000
 * units); trimmed by service g14 (EEPROM 0x20/0x22, 0.1 mm steps) and by the user
 * calibration TB72 (EEPROM 0x24/0x26, 0.05 mm steps). The products are 16-bit, as in the
 * original.
 */
void
regmark_load_calibration(void)
{
	int16_t w;

	g.scan_off_x = 0;
	g.scan_off_y = -3000;
	w = eeprom_read_word(0x300020);
	g.scan_off_x = g.scan_off_x - (int32_t)(int16_t)(w * 20);
	w = eeprom_read_word(0x300022);
	g.scan_off_y = g.scan_off_y - (int32_t)(int16_t)(w * 20);
	w = eeprom_read_word(0x300024);
	g.scan_off_x = g.scan_off_x - (int32_t)(int16_t)(w * 10);
	w = eeprom_read_word(0x300026);
	g.scan_off_y = g.scan_off_y - (int32_t)(int16_t)(w * 10);
}

/* 0x1f930: TB0 / TB99 */
uint8_t
regmark_enable(int16_t on)
{
	uint8_t hi = (uint8_t)((cfg_hi() & ~CFG_ENABLE) | (on != 0 ? CFG_ENABLE : 0));

	set_cfg_hi(hi);
	return (uint8_t)(on != 0);
}

/* 0x1f79c: TB50 orientation change, keeping the media position. */
void
regmark_set_orientation(uint8_t landscape)
{
	int32_t ox, oy, d, a;
	bool had_offset;

	if (g.landscape == landscape)
		return;
	ox = g.orient_off_x;
	oy = g.orient_off_y;
	had_offset = ox != 0 || oy != 0;
	g.landscape = landscape;
	g.regmark_off_y = 0;
	g.regmark_off_x = 0;
	regmark_clear_transform();
	page_limits_apply(1);
	if (had_offset) {
		if (g.landscape == 0)
			ox = g.page_width - ox;
		else
			oy = g.page_width - oy;
		d = ox - oy;
		a = ox - d;	/* = oy */
		set_area_extent(a, d + a);	/* = (oy, ox): swapped */
	}
}

/* 0x1f8aa: TB50[,n] */
void
cmd_TB50_orientation(void)
{
	int32_t n = 0;

	hook_nop();
	motion_flush();
	wait_motion_done();
	if (end_of_params() == 0)
		n = read_int();
	if (g.regmark_active == 0)
		regmark_set_orientation((uint8_t)(n != 0));
}

/* 0x1f90a: TB98 -> "     1" */
void
cmd_TB98_query(void)
{
	reply_begin(2);
	reply_number_end(6, 1);
}

/* 0x1f956: TB51,len -- arm length, 5..20 mm, else ignored. */
void
cmd_TB51_mark_length(void)
{
	/*
	 * TODO: with the parameter missing the original tests an uninitialised local; 0 here
	 * (= ignored).
	 */
	int16_t mm = 0;

	if (end_of_params() == 0)
		mm = (int16_t)(read_coord() / 200);
	if (mm > 4 && mm < 21)
		g.regmark_length = (uint8_t)mm;
}

/* 0x1f9a0: TB52[,n] -- n == 1 (or missing): type 1, otherwise type 2. */
void
cmd_TB52_mark_type(void)
{
	int16_t n = 1;
	uint8_t t, hi;

	if (end_of_params() == 0)
		n = (int16_t)read_int();
	t = n == 1 ? CFG_TYPE1 : CFG_TYPE2;
	hi = (uint8_t)((cfg_hi() & ~CFG_TYPE_MASK) | t);
	set_cfg_hi(hi);
}

/* 0x1f9ee: TB53,w -- bar width 60..200 units (0.3..1.0 mm). Stored, never used. */
void
cmd_TB53_mark_width(void)
{
	/* TODO: uninitialised local in the original when the parameter is missing; 0 here. */
	int16_t w = 0;

	if (end_of_params() == 0)
		w = (int16_t)read_coord();
	if (w > 59 && w < 201)
		g.regmark_width = (uint8_t)w;
}

/* 0x1fa30: TB54[,x[,y]] -- page origin relative to mark 1 (mark frame). */
void
cmd_TB54_mark_offset(void)
{
	if (end_of_params() != 0)
		return;
	regmark.regmark_offset_x = read_coord();
	if (end_of_params() == 0)
		regmark.regmark_offset_y = read_coord();
}

/* 0x1fa6c: TB55,n -- scale to the nominal mark distances given with TB2x/12x. */
void
cmd_TB55_flag(void)
{
	bool on;
	uint8_t hi;

	if (end_of_params() == 0) {
		on = read_int() != 0;
		hi = (uint8_t)((cfg_hi() & ~CFG_SCALE) | (on ? CFG_SCALE : 0));
		set_cfg_hi(hi);
	}
}

/* 0x1fa9c */
void
cmd_TB70_calibrate(void)
{
	regmark_calibrate();
}

/* 0x1fab4: TB71 -> "x,y" (%5d) */
void
cmd_TB71_get_calibration(void)
{
	int16_t x, y;

	reply_begin(1);
	x = eeprom_read_word(0x300024);
	reply_number_comma(5, (int32_t)x);
	y = eeprom_read_word(0x300026);
	reply_number_end(5, (int32_t)y);
}

/* Rust i16::clamp. */
static int16_t
clamp16(int16_t v, int16_t lo, int16_t hi)
{
	if (v < lo)
		return lo;
	if (v > hi)
		return hi;
	return v;
}

/* 0x1faf8: TB72,x,y -- sensor/knife trim, -40..40 x 0.05 mm. */
void
cmd_TB72_set_calibration(void)
{
	int16_t x = clamp16((int16_t)read_int(), -40, 40);
	int16_t y = clamp16((int16_t)read_int(), -40, 40);

	eeprom_write_word(x, 0x300024);
	eeprom_write_word(y, 0x300026);
	regmark_load_calibration();
}

/* TB2x / TB12x [,dx[,dy]]: nominal mark distances. */
static void
read_nominal_distance(void)
{
	regmark.regmark_dist_x = 0;
	regmark.regmark_dist_y = 0;
	if (end_of_params() != 0)
		return;
	regmark.regmark_dist_x = read_coord();
	if (end_of_params() == 0)
		regmark.regmark_dist_y = read_coord();
}

static void
set_search_type(int16_t type_)
{
	uint8_t hi = (uint8_t)((cfg_hi() & ~CFG_SEARCH_MASK) | (uint8_t)((uint8_t)(type_ & 3) << 4));

	set_cfg_hi(hi);
}

/* 0x1fb80: TB22 / TB23 [,dx,dy] -- type = 1 (2 marks) or 2 (3 marks). */
void
cmd_TB2x_search_manual(int16_t type_)
{
	set_search_type(type_);
	read_nominal_distance();
	regmark_search_manual();
}

/* 0x1fbe6: TB122 / TB123 [,dx,dy] */
void
cmd_TB12x_search_auto(int16_t type_)
{
	set_search_type(type_);
	read_nominal_distance();
	regmark_search_auto();
}

/* 0x1f6cc: TBn[,...] -- bits 15..8 of n must be zero. */
void
cmd_TB(void)
{
	int32_t n = read_int();
	int16_t n16;

	if ((uint8_t)(n >> 8) != 0)
		return;
	n16 = (int16_t)n;
	switch ((uint8_t)n) {
	case 0:
		regmark_enable(0);
		break;
	case 22:
	case 23:
		cmd_TB2x_search_manual((int16_t)(n16 - 21));
		break;
	case 122:
	case 123:
		cmd_TB12x_search_auto((int16_t)(n16 - 121));
		break;
	case 50:
		cmd_TB50_orientation();
		break;
	case 51:
		cmd_TB51_mark_length();
		break;
	case 52:
		cmd_TB52_mark_type();
		break;
	case 53:
		cmd_TB53_mark_width();
		break;
	case 54:
		cmd_TB54_mark_offset();
		break;
	case 55:
		cmd_TB55_flag();
		break;
	case 70:
		cmd_TB70_calibrate();
		break;
	case 71:
		cmd_TB71_get_calibration();
		break;
	case 72:
		cmd_TB72_set_calibration();
		break;
	case 98:
		cmd_TB98_query();
		break;
	case 99:
		regmark_enable(99);
		break;
	default:
		break;
	}
}

/*
 * `move_clamped_wait` + `pen_return_to_saved` + `motion_drain`, as the calibration does
 * after each repositioning.
 */
static void
cal_move(int32_t x, int32_t y)
{
	move_clamped_wait(x, y, 0);
	pen_return_to_saved();
	motion_drain();
}

/*
 * 0x1fc4c (portrait) / 0x1ff2a (`regmark_find_and_mark`, landscape): TB70 calibration.
 *
 * The sensor starts on the centre of a printed "+" cross. It samples the vertical bar
 * below the crossing (E1), the horizontal bar 8 mm to one side (E2), the vertical bar
 * again 8 mm above (E3) and the horizontal bar 8 mm to the other side (E4), then cuts
 * E1-E3 and E2-E4, each lengthened by 15 mm at both ends, i.e. a "+" where the sensor
 * thinks the cross is. The user measures the offset between printed and cut cross and
 * corrects it with TB72 (read back with TB71). Ends 30 mm back, at Y = 0. Returns 0 on
 * success, 1 if a bar was not found (no reply).
 */
static int16_t
regmark_cut_cross(bool landscape_order)
{
	uint8_t wide = 1;
	pt_t e[4] = { { 0, 0 }, { 0, 0 }, { 0, 0 }, { 0, 0 } };
	pt_t s;
	bool ok = false;
	int32_t a[2], b[2];

	wait_motion_done();
	sync_device_pos();
	s = rm_dev_pos();
	g.regmark_scan_mode = 1;
	cal_move(s.x, s.y);

	do {
		if (!landscape_order) {
			regmark_locate_x(1, wide, &e[0]);
			if (g.regmark_result != 0)
				break;
			cal_move(e[0].x + 1600, e[0].y);
			regmark_locate_y(1, wide, &e[1]);
			if (g.regmark_result != 0)
				break;
			cal_move(e[1].x, e[1].y + 1600);
			regmark_locate_x(-1, wide, &e[2]);
			if (g.regmark_result != 0)
				break;
			cal_move(e[2].x - 1600, e[2].y);
			regmark_locate_y(-1, wide, &e[3]);
			if (g.regmark_result != 0)
				break;
		} else {
			regmark_locate_y(1, wide, &e[0]);
			if (g.regmark_result != 0)
				break;
			cal_move(e[0].x, e[0].y + 1600);
			regmark_locate_x(-1, wide, &e[1]);
			if (g.regmark_result != 0)
				break;
			cal_move(e[1].x - 1600, e[1].y);
			regmark_locate_y(-1, wide, &e[2]);
			if (g.regmark_result != 0)
				break;
			cal_move(e[2].x, e[2].y - 1600);
			regmark_locate_x(1, wide, &e[3]);
			if (g.regmark_result != 0)
				break;
		}
		ok = true;
	} while (0);
	if (!ok) {
		g.regmark_scan_mode = 0;
		cal_move(s.x, s.y);
		return 1;
	}

	g.regmark_scan_mode = 0;	/* from here on: knife positions */
	a[0] = e[0].x;
	a[1] = e[0].y;
	b[0] = e[2].x;
	b[1] = e[2].y;
	regmark_extend_segment(a, b);
	e[0].x = a[0];
	e[0].y = a[1];
	e[2].x = b[0];
	e[2].y = b[1];
	a[0] = e[1].x;
	a[1] = e[1].y;
	b[0] = e[3].x;
	b[1] = e[3].y;
	regmark_extend_segment(a, b);
	e[1].x = a[0];
	e[1].y = a[1];
	e[3].x = b[0];
	e[3].y = b[1];
	move_clamped_wait(e[0].x, e[0].y, 0);
	move_clamped_wait(e[2].x, e[2].y, 1);
	move_clamped_wait(e[1].x, e[1].y, 0);
	move_clamped_wait(e[3].x, e[3].y, 1);
	move_clamped_wait(e[3].x, e[3].y, 0);
	s.x = s.x - 6000;
	if (s.x < 0)
		s.x = 0;
	cal_move(s.x, 0);
	return 0;
}

/* 0x1fc4c: TB70 / service g15 calibration cross. */
int16_t
regmark_calibrate(void)
{
	if (g.landscape != 0)
		return regmark_find_and_mark();
	else
		return regmark_cut_cross(false);
}

/* 0x1ff2a: landscape variant of the calibration cross. */
static int16_t
regmark_find_and_mark(void)
{
	return regmark_cut_cross(true);
}

/* =====================================================================
 * Service t: sensor tests (only after FPGRFCC1)
 * ===================================================================== */

/*
 * 0x21dfa: trace the raw sensor along one axis. Ramps to speed 8, stores (A/D, distance
 * from start) pairs at 0xffcf00 (in the work buffer); the first sample below
 * baseline*gain/10 is stored negated and followed by a (baseline, 0) marker. Reverses
 * after 800 samples or 6000 units (30 mm) and stops back at the start. Returns the number
 * of ints stored (2 per sample; the marker is not counted, as in the original).
 */
static int16_t
sensor_trace_scan(uint8_t axis)
{
	int16_t v[2] = { 0, 0 };
	int16_t inc[2] = { 0, 0 };
	uint32_t w = 0;	/* index into sensor_trace (ints) */
	int16_t n = 0;
	bool reversed = false;
	bool marked = false;
	pt_t start, p;
	int16_t gain, thr, s, d;

	sensor_on();
	sensor_filter_init();
	start = get_pos();
	if (axis == 0) {
		inc[0] = 1;
		gain = g.sensor_gain_x;
	} else {
		inc[1] = 1;
		gain = g.sensor_gain_y;
	}
	thr = (int16_t)((uint16_t)(g.sensor_baseline * gain) / 10);
	for (;;) {
		idle();
		if (v[0] < 8)
			v[0] = (int16_t)(v[0] + inc[0]);
		if (v[1] < 8)
			v[1] = (int16_t)(v[1] + inc[1]);
		n = (int16_t)(n + 1);
		s = (int16_t)adc_value();
		if (s < thr && !marked) {
			s = (int16_t)-s;
			marked = true;
			trace_put(w, s);
			trace_put(w + 1, g.sensor_baseline);
			trace_put(w + 2, 0);
			w += 2;
		} else
			trace_put(w, s);
		w += 1;
		p = get_pos();
		if (axis == 0)
			d = (int16_t)((int16_t)p.x - (int16_t)start.x);
		else
			d = (int16_t)((int16_t)p.y - (int16_t)start.y);
		trace_put(w, d);
		w += 1;
		if (!reversed && (n > 800 || d > 6000)) {
			inc[0] = (int16_t)-inc[0];
			v[0] = (int16_t)(v[0] + inc[0]);
			inc[1] = (int16_t)-inc[1];
			v[1] = (int16_t)(v[1] + inc[1]);
			reversed = true;
		}
		motor_run_continuous(1, v[0], v[1]);
		if (!(v[0] >= 0 && v[1] >= 0))
			break;
	}
	motor_run_continuous(1, 0, 0);
	sensor_off();
	p = get_pos_wait();
	g.motor_target_x = p.x;
	g.motor_target_y = p.y;
	sync_device_pos();
	return (int16_t)(n * 2);
}

/* 0x21cd6: t3,axis -- replies "    -1" first, then traces. */
void
sensor_trace_start(void)
{
	int32_t axis = read_int();

	rx_flush_masked();
	reply_begin(1);
	reply_number_end(6, -1);
	if ((uint8_t)(axis >> 8) == 0) {
		switch ((uint8_t)axis) {
		case 0:
			g.sensor_trace_len = sensor_trace_scan(0);
			break;
		case 1:
			g.sensor_trace_len = sensor_trace_scan(1);
			break;
		default:
			break;
		}
	}
	g.sensor_trace_rd = 0;
}

/* 0x21d42: t4 -- next pair "%6d,%6d", or "-1,-1" at the end. */
void
sensor_trace_read(void)
{
	uint32_t rd;
	int16_t a, b;

	reply_begin(1);
	if ((uint16_t)g.sensor_trace_rd < (uint16_t)g.sensor_trace_len) {
		rd = (uint32_t)(uint16_t)g.sensor_trace_rd;
		a = trace_get(rd);
		b = trace_get(rd + 1);
		reply_number_comma(6, (int32_t)a);
		reply_number_end(6, (int32_t)b);
		g.sensor_trace_rd = (int16_t)(g.sensor_trace_rd + 2);
	} else {
		reply_number_comma(6, -1);
		reply_number_end(6, -1);
		rx_flush_masked();
	}
}

/* 0x21b96 (service t) */
void
svc_t_sensor(void)
{
	uint8_t fail = 0;
	pt_t e = { 0, 0 };
	uint8_t axis;
	int16_t speed;
	int8_t dir;

	switch (read_int()) {
	case 0:
		sensor_measure_reply();	/* t0: LED on, reply A/D */
		break;
	case 1:
		/* t1,axis,speed: filtered scan */
		axis = (uint8_t)read_int();
		speed = (int16_t)read_int();
		g.cancel_request = 0;
		sensor_scan_axis(axis, 1, speed, &fail, &e, 0);
		break;
	case 2:
		/* t2,dir: locate a bar along X */
		dir = (int8_t)read_int();
		regmark_locate_x(dir, 0, &e);
		break;
	case 3:
		sensor_trace_start();
		break;
	case 4:
		sensor_trace_read();
		break;
	default:
		break;
	}
}
