/* ROM data blocks, taken verbatim from ../firmware/assets (see rom.h). */
#ifdef __H8300S__
	.h8300s
#endif
#if defined(__H8300S__) || defined(__APPLE__)
#define SYM(x) _##x
#else
#define SYM(x) x
#endif
#ifdef __APPLE__
	.const
#else
	.section .rodata
#endif

	.macro blob name, file
	.globl \name
	.globl \name\()_end
	.p2align 1
\name:
	.incbin "\file"
\name\()_end:
	.endm

	blob SYM(rom_demo_job), ../firmware/assets/demo_job.plt
	blob SYM(rom_dump_replies), ../firmware/assets/dump_replies.bin
	blob SYM(rom_font), ../firmware/assets/font.bin
	blob SYM(rom_ieee1284_id), ../firmware/assets/ieee1284_id.bin
	blob SYM(rom_fi_tables), ../firmware/assets/fi_tables.bin
	blob SYM(rom_atan_table), ../firmware/assets/atan_table.bin
	blob SYM(rom_axis_pattern), ../firmware/assets/axis_pattern.bin
	blob SYM(rom_motion_table), ../firmware/assets/motion_table.bin
	blob SYM(rom_linetypes), ../firmware/assets/linetypes.bin
	blob SYM(rom_usb_descriptors), ../firmware/assets/usb_descriptors.bin
	blob SYM(rom_init_data), ../firmware/assets/init_data.bin
