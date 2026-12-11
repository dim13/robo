/* Data blocks of the original ROM (firmware/src/rom.rs). Multi-byte values are big-endian. */
#ifndef CC100_ROM_H
#define CC100_ROM_H

#include <stdint.h>

/* Blocks are in blobs.S. Each runs from rom_X to rom_X_end; ROM_X_LEN is its size. */
#define ROM_BLOCK(x) extern const uint8_t rom_##x[], rom_##x##_end[]
ROM_BLOCK(demo_job);		/* GP-GL job played by demo_run. ROM 0x0DB9A. */
ROM_BLOCK(dump_replies);	/* 12 NUL-terminated canned replies for dump mode. ROM 0x266BA. */
ROM_BLOCK(font);		/* Stroke font. ROM 0x26794. */
ROM_BLOCK(ieee1284_id);		/* IEEE 1284 device ID (u16 length, text, NUL). ROM 0x28C98. */
ROM_BLOCK(fi_tables);		/* FI test plot polylines (s16 pairs). ROM 0x28D6C. */
ROM_BLOCK(atan_table);		/* atan(i/128) in 0.1 degree, 129 u16. ROM 0x28DE2. */
ROM_BLOCK(axis_pattern);	/* Axis-correction test pattern. ROM 0x28F28. */
ROM_BLOCK(motion_table);	/* Motion initialisation table, copied to RAM 0xFFBBD8. ROM 0x28FD2. */
ROM_BLOCK(linetypes);		/* Line type patterns, set A then set B. ROM 0x2901A. */
ROM_BLOCK(usb_descriptors);	/* USB descriptors. ROM 0x29166. */
ROM_BLOCK(init_data);		/* .data image, copied to RAM 0xFFC230 at reset. */
#undef ROM_BLOCK
#define ROM_LEN(x) ((uint32_t)(rom_##x##_end - rom_##x))

#define DUMP_REPLIES_ADDR	0x266baUL
#define FONT_ADDR		0x26794UL
#define FI_TABLES_ADDR		0x28d6cUL
#define LINETYPES_ADDR		0x2901aUL
#define USB_DESCRIPTORS_ADDR	0x29166UL
#define INIT_DATA_ADDR		0xffc230UL

/* FG reply. ROM 0x28CEC. */
extern const uint8_t rom_version[9];
/* Steps (0.005 mm) per user unit. ROM 0x28D28. */
extern const uint8_t rom_step_table[4];

/* Big-endian u16/u32 at byte offset o of b. */
uint16_t be16(const uint8_t *b, uint32_t o);
uint32_t be32(const uint8_t *b, uint32_t o);
/* The u32 the .data image places at RAM address addr (0xFFC230..0xFFC4CC). */
uint32_t init_u32(uint32_t addr);

#endif
