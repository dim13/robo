/*
 * 93Cxx serial EEPROM driver and settings (subsys_F.c).
 *
 * The settings live in a Microwire EEPROM, a ROHM BR93LC56 (128 x 16-bit words; 8-bit word
 * address field with bit 7 ignored, the same commands as a 93C66).
 * Only words 0x00..0x1E are used. It is bit-banged on port 0xFFFF00 (bit 5 SK, bit 6 CS, bit 7 DI)
 * with DO read on port 0xFFFFB0 bit 4. All lines are active high (non-inverted); DO high also
 * means "ready" after a write or erase. The firmware addresses EEPROM bytes as
 * 0x300000 + offset; words are big-endian (even byte offset = high byte).
 */
#include <string.h>

#include "cc100.h"

/* Microwire outputs on PORT_UWIRE, input on PORT_UWIRE_DO. */
#define SK	0x20
#define CS	0x40
#define DI	0x80
#define DO	0x10

struct eeprom_state eeprom;

static void config_word_store(uint16_t w);
static void uwire_pin(uint8_t mask, uint8_t level);
static void uwire_wait_ready(void);
static uint16_t eeprom_read_word_raw(uint32_t off);
static uint8_t eeprom_read_byte_raw(uint32_t off);
static void eeprom_write_word_raw(uint16_t value, uint32_t off);
static void eeprom_write_byte_raw(uint8_t value, uint32_t off);
static uint8_t bit_mask(uint8_t bit);

void
eeprom_state_default(void)
{
	memset(&eeprom, 0, sizeof eeprom);
}

/* Config word at 0xFFB368 (high byte config_byte, low byte config_low). */
static uint16_t
config_word(void)
{
	return (uint16_t)((uint16_t)g.config_byte << 8 | eeprom.config_low);
}

/*
 * 0x11dc2: format / upgrade the EEPROM. A fall-through switch in the original:
 * 0 = erase all, device defaults, hook, user defaults, then blink the LED forever (factory
 * test); 10000 = hook + user defaults; 10001 = hook only; 10002..10004 = nothing;
 * -1 = user defaults only.
 */
void
eeprom_format(int16_t version)
{
	int16_t stage;

	switch (version) {
	case 0:
		stage = 0;
		break;
	case 10000:
	case 10001:
		stage = 1;
		break;
	case 10002:
	case 10003:
	case 10004:
		stage = 2;
		break;
	case -1:
		stage = 3;
		break;
	default:
		stage = 4;
		break;
	}
	if (stage == 0) {
		eeprom_erase_all();
		eeprom_load_defaults();
		stage = 1;
	}
	if (stage == 1) {
		eeprom_format_hook();
		stage = 2;
	}
	if (stage == 2)
		stage = version <= 10000 ? 3 : 4;
	if (stage == 3)
		eeprom_factory_reset();
	delay_ticks(10);
	if (version == 0) {
		for (;;) {
			uint8_t v;

			delay_ticks(500);
			v = rd8(PORT_LED);
			wr8(PORT_LED, (uint8_t)(v & ~0x08));
			delay_ticks(500);
			v = rd8(PORT_LED);
			wr8(PORT_LED, (uint8_t)(v | 0x08));
		}
	}
}

/* 0x11e3e: factory defaults of the device-calibration area. */
void
eeprom_load_defaults(void)
{
	uint8_t hi;

	eeprom_write_word(10001, 0x300002);	/* format marker */
	eeprom_write_byte(14, 0x300013);	/* axis tweak X */
	eeprom_write_byte(0, 0x300014);		/* axis tweak Y */
	eeprom_write_word(0, 0x300016);		/* axis tweak diagonal */
	eeprom_write_word(164, 0x300008);	/* force table levels 1..3 */
	eeprom_write_word(177, 0x30000a);
	eeprom_write_word(203, 0x30000c);
	eeprom_write_byte(0, 0x300012);
	eeprom_write_byte('x', 0x300029);	/* reg-mark nibbles 8 / 7 */
	eeprom_write_byte(0, 0x300018);
	eeprom_write_byte(5, 0x300028);		/* reg-mark parameter */
	eeprom_write_word(0, 0x300020);		/* mark sensor offset X */
	eeprom_write_word(0, 0x300022);		/* mark sensor offset Y */
	eeprom_write_word(5, 0x30001a);		/* power-save idle minutes */
	eeprom_write_byte(0, 0x30002a);		/* X backlash */
	eeprom_write_byte(0, 0x300019);		/* sensor calibration result */
	eeprom_write_byte(0, 0x30002c);		/* solenoid press profile */
	eeprom_write_byte(3, 0x300039);		/* track-enhancing passes */
	/*
	 * Default config word, built in an uninitialised stack word: bits 7..4 cleared, step
	 * size index (bits 3..2) = 1, bit 1 set. Bit 0 and the low byte are stack garbage in
	 * the original; 0 here.
	 */
	hi = 0x04 | 0x02;
	config_word_store((uint16_t)((uint16_t)hi << 8 | 0));
}

/* 0x11f7e: factory defaults of the user settings (service g17). */
void
eeprom_factory_reset(void)
{
	eeprom_write_word(0, 0x30001c);	/* distance correction A */
	eeprom_write_word(0, 0x30001e);	/* distance correction B */
	eeprom_write_word(0, 0x300024);	/* registration calibration X */
	eeprom_write_word(0, 0x300026);	/* registration calibration Y */
	eeprom_write_byte(10, 0x300034);	/* speed */
	eeprom_write_byte(3, 0x300035);	/* acceleration */
	eeprom_write_byte(0, 0x300036);
	eeprom_write_byte(0, 0x300037);	/* orientation */
	eeprom_write_byte(0, 0x300038);
	eeprom_write_byte(1, 0x30002b);
	eeprom_write_byte(1, 0x30003a);	/* media type */
	eeprom_write_byte(0, 0x30003b);	/* cutting force */
	eeprom_write_byte(0, 0x30003c);	/* track enhancing disabled */
}

/* 0x12034: empty hook. */
void
eeprom_format_hook(void)
{
}

/* 0x12040: distance correction (EEPROM 0x1c/0x1e, ±200 = ±2 %) and axis tweaks. */
void
load_axis_correction(void)
{
	int32_t a = (int32_t)eeprom_read_word(0x30001c);
	int32_t b = (int32_t)eeprom_read_word(0x30001e);
	int32_t tx, ty, diag;

	g.distcorr_inv_x = 1.0 + (double)a / 10000.0;
	g.distcorr_inv_y = 1.0 + (double)b / 10000.0;
	tx = (int32_t)(int8_t)eeprom_read_byte(0x300013);
	ty = (int32_t)(int8_t)eeprom_read_byte(0x300014);
	diag = (int32_t)eeprom_read_word(0x300016);
	if (tx < -60)
		tx = -60;
	else if (tx > 60)
		tx = 60;
	if (ty < -60)
		ty = -60;
	else if (ty > 60)
		ty = 60;
	/* 0xf096 distcorr_compute(er0 = tx, er1 = ty, stack = diag) */
	distcorr_compute_args(tx, ty, diag);
}

/* 0x121aa */
int32_t
clear_device_offsets(void)
{
	g.origin_y = 0;
	g.origin_x = 0;
	g.offset_y = 0;
	g.offset_x = 0;
	return 0;
}

/* 0x121da: load all persistent settings (boot, TT). */
int32_t
settings_load(void)
{
	int8_t p;

	load_force_table();
	load_config_word();
	apply_force();
	regmark_init();
	load_axis_correction();
	pen_tables_init();
	power.idle_limit = (uint16_t)eeprom_read_word(0x30001a);
	if (power.idle_limit == 0)
		power.idle_limit = 5;
	p = (int8_t)eeprom_read_byte(0x30002c);
	if (p < 0)
		p = 0;
	else if (p > 1)
		p = 1;
	motion.press_profile_sel = p;
	g.media_mode = 1;
	g.motor_y_bias = 0;
	return 0;
}

/* 0x1228e */
void
load_config_word(void)
{
	g.kana_enabled = 0;	/* 0xffb26c */
	eeprom.ffb500 = 1000000L;
	config_word_read();
	load_step_size();
}

/*
 * 0x122c0: read the config word into 0xFFB368. The original reads the long at EEPROM 0x04
 * (low word at 0x04, high word at 0x06) into a stack long and stores its first, i.e. high,
 * word: the config word lives in EEPROM word 0x06.
 */
void
config_word_read(void)
{
	uint32_t l = (uint32_t)eeprom_read_long(0x300004);
	uint16_t w = (uint16_t)(l >> 16);

	g.config_byte = (uint8_t)(w >> 8);
	eeprom.config_low = (uint8_t)w;
}

/*
 * 0x12302: save the config word. Callers push the 16-bit word; the original reads a long
 * at the argument address, so the word becomes the high half (EEPROM 0x06) and the low
 * half (EEPROM 0x04) is two bytes of the caller's stack frame (0 here).
 */
void
config_word_save(void)
{
	uint16_t w = config_word();

	config_word_store(w);
}

/* 0x12302 with an explicit argument (the original takes the word on the stack). */
static void
config_word_store(uint16_t w)
{
	eeprom_write_long((int32_t)((uint32_t)w << 16), 0x300004);
}

/* 0x12332: called at every boot. Word 0x02 is the format marker. */
void
eeprom_check_format(void)
{
	int16_t marker = eeprom_read_word(0x300002);

	if (marker < 1)
		marker = 9999;
	if (marker < 10001) {
		eeprom_format((int16_t)(marker + 1));
		eeprom_write_word(10001, 0x300002);
	}
}

static void
uwire_pin(uint8_t mask, uint8_t level)
{
	uint8_t v = rd8(PORT_UWIRE);

	wr8(PORT_UWIRE, level == 0 ? (uint8_t)(v & ~mask) : (uint8_t)(v | mask));
}

/* 0x12380 */
void
uwire_sk(uint8_t level)
{
	uwire_pin(SK, level);
}

/* 0x123a0 */
void
uwire_cs(uint8_t level)
{
	uwire_pin(CS, level);
}

/* 0x123c0 */
void
uwire_di(uint8_t level)
{
	uwire_pin(DI, level);
}

/*
 * 0x123e0: one dummy clock, then `nbits` bits MSB first (DI set while SK is low, latched
 * by the rising edge); DI is left low.
 */
void
uwire_shift_out(int16_t nbits, uint32_t bits)
{
	uint16_t i = 0;

	uwire_sk(1);
	uwire_sk(0);
	while (i < (uint16_t)nbits) {
		uwire_di((uint8_t)(bits >> 31));
		bits <<= 1;
		uwire_sk(1);
		uwire_sk(0);
		i++;
	}
	uwire_di(0);
}

/* 0x12440: CS high, shift, CS low. */
void
uwire_command(int16_t nbits, uint32_t bits)
{
	uwire_cs(1);
	uwire_shift_out(nbits, bits);
	uwire_cs(0);
}

/* 0x1246a: EWEN, 1 00 11xxxxxx. */
void
eeprom_ewen(void)
{
	uwire_command(11, 0x98000000UL);
}

/* 0x12492: EWDS, 1 00 00xxxxxx. */
void
eeprom_ewds(void)
{
	uwire_command(11, 0x80000000UL);
}

/* Raise CS after a programming command and wait until DO reads high (ready). */
static void
uwire_wait_ready(void)
{
	spin_delay(10);
	uwire_cs(1);
	spin_delay(1);
	while ((rd8(PORT_UWIRE_DO) & DO) == 0)
		spin_delay(1);
	uwire_cs(0);
}

/*
 * 0x124ba "erase all": really WRAL (1 00 01xxxxxx + 16 data bits = 27 bits) with data
 * 0x0000, so every word becomes 0. Waits for ready.
 */
void
eeprom_erase_all(void)
{
	imask_set(2);
	eeprom_ewen();
	uwire_command(27, 0x88000000UL);
	uwire_wait_ready();
	eeprom_ewds();
	imask_set(0);
}

/*
 * 0x12528: READ, 1 10 + 8-bit word address, then 16 data bits (D15 first), each sampled
 * after a SK pulse.
 */
static uint16_t
eeprom_read_word_raw(uint32_t off)
{
	uint32_t cmd;
	uint16_t v = 0;
	uint16_t i;

	imask_set(2);
	cmd = ((off >> 1) & 0xff) << 21 | 0xc0000000UL;
	uwire_cs(1);
	uwire_shift_out(11, cmd);
	for (i = 0; i < 16; i++) {
		uwire_sk(1);
		uwire_sk(0);
		v = (uint16_t)(v << 1 | ((rd8(PORT_UWIRE_DO) >> 4) & 1));
	}
	uwire_cs(0);
	imask_set(0);
	return v;
}

/* 0x125f4: even offset = high byte of the word. */
static uint8_t
eeprom_read_byte_raw(uint32_t off)
{
	uint16_t w = eeprom_read_word_raw(off & 0xfffe);

	if ((off & 1) != 0)
		return (uint8_t)w;
	return (uint8_t)(w >> 8);
}

/* 0x12654: EWEN, WRITE (1 01 + 8-bit address + 16 data bits = 27 bits), wait ready, EWDS. */
static void
eeprom_write_word_raw(uint16_t value, uint32_t off)
{
	uint32_t cmd;

	imask_set(2);
	cmd = ((((off >> 1) & 0xff) << 16) | (uint32_t)value) << 5 | 0xa0000000UL;
	eeprom_ewen();
	uwire_command(27, cmd);
	uwire_wait_ready();
	eeprom_ewds();
	imask_set(0);
}

/* 0x1270c: read-modify-write of the containing word. */
static void
eeprom_write_byte_raw(uint8_t value, uint32_t off)
{
	uint16_t w = eeprom_read_word_raw(off & 0xfffe);

	if ((off & 1) != 0)
		w = (uint16_t)((w & 0xff00) | value);
	else
		w = (uint16_t)((w & 0x00ff) | (uint16_t)value << 8);
	eeprom_write_word_raw(w, off & 0xfffe);
}

/* 0x12786 */
void
eeprom_write_byte(uint8_t value, int32_t addr)
{
	eeprom_write_byte_raw(value, (uint32_t)(addr - EEPROM_BASE));
}

/* 0x127d8 */
uint8_t
eeprom_read_byte(int32_t addr)
{
	return eeprom_read_byte_raw((uint32_t)(addr - EEPROM_BASE));
}

/* 0x12828 */
void
eeprom_write_word(int16_t value, int32_t addr)
{
	eeprom_write_word_raw((uint16_t)value, (uint32_t)(addr - EEPROM_BASE));
}

/* 0x1287a */
int16_t
eeprom_read_word(int32_t addr)
{
	return (int16_t)eeprom_read_word_raw((uint32_t)(addr - EEPROM_BASE));
}

/* 0x128ca: low word at `addr`, high word at `addr + 2`. */
void
eeprom_write_long(int32_t value, int32_t addr)
{
	eeprom_write_word((int16_t)value, addr);
	eeprom_write_word((int16_t)(value >> 16), addr + 2);
}

/* 0x12922 */
int32_t
eeprom_read_long(int32_t addr)
{
	uint32_t hi = (uint16_t)eeprom_read_word(addr + 2);
	uint32_t lo = (uint16_t)eeprom_read_word(addr);

	return (int32_t)(hi << 16 | lo);
}

/* `1 << bit` as the bit helpers compute it (shift loop on a signed char count). */
static uint8_t
bit_mask(uint8_t bit)
{
	int8_t n = (int8_t)bit;

	if (n <= 0)
		return 1;
	if (n >= 16)
		return 0;
	return (uint8_t)(1U << n);
}

/* 0x1298a */
void
eeprom_set_bit(uint8_t bit, int32_t addr)
{
	uint8_t v = eeprom_read_byte(addr);

	eeprom_write_byte((uint8_t)(v | bit_mask(bit)), addr);
}

/* 0x129c0 */
void
eeprom_clear_bit(uint8_t bit, int32_t addr)
{
	uint8_t v = eeprom_read_byte(addr);

	eeprom_write_byte((uint8_t)(v & ~bit_mask(bit)), addr);
}

/* 0x129f8 */
void
eeprom_toggle_bit(uint8_t bit, int32_t addr)
{
	uint8_t v = eeprom_read_byte(addr);

	eeprom_write_byte((uint8_t)(v ^ bit_mask(bit)), addr);
}

/* 0x13436 */
void
settings_apply(void)
{
	settings_load();
	/* 0x18256: empty hook */
	apply_pen_params();
}
