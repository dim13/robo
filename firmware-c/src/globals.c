/* Shared RAM globals (firmware/src/globals.rs). */
#include <string.h>

#include "cc100.h"

struct globals g;
uint8_t workbuf[WORKBUF_SIZE];

void
globals_default(void)
{
	memset(&g, 0, sizeof g);
}

/* Big-endian value of n bytes at RAM address a of the .data image. */
static uint32_t
init_be(uint32_t a, uint16_t n)
{
	const uint8_t *d = rom_init_data + (a - INIT_DATA_ADDR);
	uint32_t v = 0;

	while (n-- > 0)
		v = v << 8 | *d++;
	return v;
}

void
globals_init_data(void)
{
	uint16_t i;

	for (i = 0; i < sizeof g.force_table / sizeof g.force_table[0]; i++)
		g.force_table[i] = (int16_t)init_be(0xffc37c + 2 * i, 2);
	g.demo_mode = (uint8_t)init_be(0xffc2da, 1);
	g.usb_cfg_pending = (uint8_t)init_be(0xffc2ee, 1);
	g.home_off_x = (int32_t)init_be(0xffc394, 4);
	g.home_off_y = (int32_t)init_be(0xffc398, 4);
	g.deferred_valid = (uint8_t)init_be(0xffc422, 1);
	g.jog_keys = (uint8_t)init_be(0xffc424, 1);
	g.usb_ier_shadow = init_be(0xffc426, 4);
	g.usb_ep0_state = (int16_t)init_be(0xffc43e, 2);
}
