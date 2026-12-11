/* Integer/fixed-point maths helpers and work-buffer layout (firmware/src/math.rs). */
#include <math.h>
#include <string.h>

#include "cc100.h"

/* ROM 0x2660a: default region sizes of the work buffer (receive buffer, clip buffer, ...). */
static const int32_t WORKBUF_DEFAULT_SIZES[6] = { 3072, 1024, 0, 0, 0, 0 };
/* ROM 0x28cf6 / 0x28cfe: `angle_to_sincos` scale, millidegrees to radians. */
#define SC_PI	3.14159265358979
#define SC_DIV	180000.0

struct math_state math;

static int16_t atan_entry(int32_t i);

void
math_state_default(void)
{
	memset(&math, 0, sizeof math);
}

/*
 * 0x23052 `__divmodsi4` quotient: signed 32-bit division, truncating.
 * TODO: a zero divisor leaves the H8S `divxu` result undefined; 0 is returned here.
 */
static int32_t
divmodsi4(int32_t a, int32_t b)
{
	if (b == 0)
		return 0;
	if (b == -1)
		return -a;	/* wrapping_div: MIN / -1 = MIN */
	return a / b;
}

/*
 * 0x161ae: signed 64/32 division. When |high word| >= |c| (quotient overflow, or c == 0) it
 * returns -1 (0xFFFFFFFF) without sign correction.
 */
static int32_t
div64_32(int64_t n, int32_t c)
{
	int32_t d = c < 0 ? -c : c;
	uint64_t un = (uint64_t)(n < 0 ? -n : n);
	int32_t hi = (int32_t)(un >> 32);
	int32_t q;

	if ((int32_t)(hi - d) >= 0)
		return -1;
	if ((uint32_t)d == 0)
		return -1;
	q = (int32_t)(uint32_t)(un / (uint64_t)(uint32_t)d);
	if (((int32_t)(n >> 32) ^ c) < 0)
		return -q;
	return q;
}

/* 0x06aac: offsets of the regions; `sizes[4]` is not used. */
void
workbuf_layout(void)
{
	int32_t s[6];
	uint32_t p = 0;

	memcpy(s, g.workbuf_sizes, sizeof s);
	g.workbuf_ptrs[0] = p;
	p += (uint32_t)s[0];
	g.workbuf_ptrs[1] = p;
	p += (uint32_t)s[1];
	g.workbuf_ptrs[2] = p;
	p += (uint32_t)s[2];
	math.workbuf_end4 = p - 4;
	g.workbuf_ptrs[3] = p;
	p += (uint32_t)s[3];
	g.workbuf_ptrs[4] = p;
	g.workbuf_ptrs[5] = p;
	p += (uint32_t)s[5];
	g.workbuf_ptrs[6] = p;
}

/* 0x06ba8: region 0 absorbs what the others leave of the 6 KiB. */
void
workbuf_fix_sizes(void)
{
	int32_t sum = 0;
	uint16_t i;

	for (i = 0; i < 6; i++)
		sum += g.workbuf_sizes[i];
	g.workbuf_sizes[0] += (int32_t)WORKBUF_SIZE - sum;
}

/* 0x06c3c */
void
workbuf_init(void)
{
	memcpy(g.workbuf_sizes, WORKBUF_DEFAULT_SIZES, sizeof g.workbuf_sizes);
	workbuf_fix_sizes();
	workbuf_layout();
	clip_reset();
	rx_flush_masked();
}

/* 0x06c76: octagonal distance approximation (no sqrt), used by `bezier_draw`. */
int32_t
approx_dist(int32_t dx, int32_t dy)
{
	int32_t a = dx < 0 ? -dx : dx;
	int32_t b = dy < 0 ? -dy : dy;

	if (a < b) {
		if (b < a * 4)
			return b + ((a >> 1) - ((b >> 2) >> 1));
		return b;
	} else {
		if (a < b * 4)
			return a + ((b >> 1) - ((a >> 2) >> 1));
		return a;
	}
}

/*
 * 0x0a12a: |a| x |b| / 2^14 with rounding, sign restored. No callers in 2.30.
 *
 * The original splits |a| into 16-bit halves through a big-endian stack long but treats
 * the high partial product as the low one (and vice versa), so it does not compute the
 * intended product; this reproduces it.
 */
int32_t
fx_mul16(int32_t a, int16_t b)
{
	uint32_t ub = (uint32_t)(uint16_t)(b < 0 ? -b : b);
	uint32_t ua = (uint32_t)(a < 0 ? -a : a);
	uint32_t hi = (ua >> 16) * ub;
	uint32_t lo = (ua & 0xffff) * ub;
	int32_t r;

	hi += 0x2000;
	if (hi > 0x10000UL)
		lo += 1;
	lo += hi >> 16;
	lo <<= 1;
	if ((hi & 0x8000) != 0)
		lo |= 1;
	lo <<= 1;
	if ((hi & 0x4000) != 0)
		lo |= 1;
	r = (int32_t)lo;
	if (b < 0) {
		if (a > 0)
			return -r;
	} else if (a < 0)
		return -r;
	return r;
}

/*
 * 0x100e2: sin/cos (single precision) of an angle in 1/1000 degree
 * (float -> double, x pi / 180000, -> float).
 */
void
angle_to_sincos(int32_t centideg, float *sincos)
{
	float f = (float)centideg;
	float r = (float)((double)f * SC_PI / SC_DIV);

	sincos[0] = sinf(r);
	sincos[1] = cosf(r);
}

/* 0x10180: sqrt(dx^2 + dy^2) in single precision, truncated. */
int32_t
hypot_l(int32_t dx, int32_t dy)
{
	float x = (float)dx;
	float y = (float)dy;
	float s = y * y + x * x;

	return (int32_t)sqrtf(s);
}

/* 0x13a28: a x b / c with 32-bit intermediate (`__mulsi3`, `__divmodsi4`). */
int32_t
muldiv_l(int32_t a, int32_t b, int32_t c)
{
	return divmodsi4(a * b, c);
}

/* 0x16130: a x b / c with a 64-bit intermediate, truncating. Overflow and c == 0 give -1. */
int32_t
muldiv(int32_t a, int32_t b, int32_t c)
{
	return div64_32((int64_t)a * (int64_t)b, c);
}

/* 0x164c6: direction of `v` in tenths of a degree from the ROM atan table 0x28DE2. */
int16_t
vector_angle(const int32_t *v)
{
	int32_t ax = v[0] < 0 ? -v[0] : v[0];
	int32_t ay = v[1] < 0 ? -v[1] : v[1];
	int16_t a;

	if (ax > ay)
		a = atan_entry(divmodsi4((int32_t)((uint32_t)ay << 7), ax));
	else
		a = (int16_t)(900 - atan_entry(divmodsi4((int32_t)((uint32_t)ax << 7), ay)));
	if ((v[0] ^ v[1]) < 0)
		a = (int16_t)-a;
	if (v[0] < 0)
		a = (int16_t)(a + 0x708);
	return a;
}

/* 0x165b0: integer square root, bit by bit, rounded. */
uint32_t
isqrt32(uint32_t x)
{
	int32_t root = 0;
	int32_t n, rem, i;
	uint16_t k;

	if (x == 0)
		return 0;
	n = 16;
	while (x < 0x40000000UL) {
		x <<= 2;
		n -= 1;
	}
	rem = 0;
	i = 0;
	while (i < n) {
		for (k = 0; k < 2; k++) {
			rem = (int32_t)((uint32_t)rem << 1);
			if ((int32_t)x < 0)
				rem += 1;
			x <<= 1;
		}
		root = (int32_t)((uint32_t)root << 1) + 1;
		if (root <= rem) {
			rem -= root;
			root += 1;
		} else
			root -= 1;
		i++;
	}
	root >>= 1;
	if (root <= rem)
		root += 1;
	return (uint32_t)root;
}

/* 0x1bb22: fast approximation of sqrt(a^2 + b^2) for a, b >= 0. No callers in 2.30. */
int32_t
hypot_approx(int32_t a, int32_t b)
{
	int32_t hi, lo, t, p, q;

	if (a < b) {
		hi = b;
		lo = a;
	} else {
		hi = a;
		lo = b;
	}
	if (hi == 0)
		return 0;
	t = divmodsi4((int32_t)((uint32_t)lo << 8), hi);
	p = (t * 365 + 0x3b00) * t;
	q = (int32_t)(int16_t)((uint32_t)p >> 16) + 0x400;
	return (q * hi) >> 10;
}

/* 0x1bba6: atan2(dy, dx) in tenths of a degree, -1800..1800, quadratic approximation. */
int16_t
atan_tenths(int32_t dy, int32_t dx)
{
	int32_t x = dx;
	int32_t y = dy;
	uint8_t flags = 0;
	int32_t hi, lo, k, p, r;
	int16_t t, a;

	if (x < 0) {
		x = -x;
		flags = 1;
	}
	if (y < 0) {
		y = -y;
		flags |= 2;
	}
	if (y > x) {
		flags |= 4;
		hi = y;
		lo = x;
	} else {
		hi = x;
		lo = y;
	}
	if (hi == 0)
		return 0;
	/* ratio in 1/1024, rounded */
	t = (int16_t)divmodsi4((hi >> 1) + (int32_t)((uint32_t)lo << 10), hi);
	k = ((int32_t)0x9e64 * (int32_t)t) >> 10;
	p = (int32_t)0x26064 - k;
	r = p * (int32_t)t + (int32_t)0x20000;
	a = (int16_t)((int16_t)((uint32_t)r >> 16) >> 2);
	if ((flags & 4) != 0)
		a = (int16_t)(900 - a);
	if ((flags & 1) != 0) {
		if ((flags & 2) != 0)
			a = (int16_t)(a - 0x708);
		else
			a = (int16_t)(0x708 - a);
	} else if ((flags & 2) != 0)
		a = (int16_t)-a;
	return a;
}

/*
 * Entry `i` of the ROM table atan(i/128) in 0.1 degree (129 entries).
 * TODO: an index outside 0..=128 (only for |v| >= 2^24, where `<< 7` overflows) reads past the
 * table in the original; it is clamped here.
 */
static int16_t
atan_entry(int32_t i)
{
	if (i < 0)
		i = 0;
	if (i > 128)
		i = 128;
	return (int16_t)be16(rom_atan_table, (uint32_t)i * 2);
}
