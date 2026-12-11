/* ROM data and accessors (firmware/src/rom.rs); the blocks themselves are in blobs.S. */
#include "cc100.h"

const uint8_t rom_version[9] = { 'V', '2', '.', '3', '0', ' ', ' ', ' ', ' ' };
const uint8_t rom_step_table[4] = { 20, 10, 5, 2 };

uint16_t
be16(const uint8_t *b, uint32_t o)
{
	return (uint16_t)(b[o] << 8 | b[o + 1]);
}

uint32_t
be32(const uint8_t *b, uint32_t o)
{
	return (uint32_t)be16(b, o) << 16 | be16(b, o + 2);
}

uint32_t
init_u32(uint32_t addr)
{
	return be32(rom_init_data, addr - INIT_DATA_ADDR);
}
