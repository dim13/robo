/*
 * Application image for the CC100 (H8S/2215, advanced mode). The boot loader occupies flash
 * 0x0000..0x3FFF and calls through the entry table at 0x4000. The original firmware keeps its
 * stack at 0xFFE000..0xFFEFA0 (the loader sets SP just below 0xFFEFB0); RAM below is ours.
 */
OUTPUT_FORMAT("elf32-h8300")
OUTPUT_ARCH(h8300s)
ENTRY(_entry_table)

MEMORY
{
	flash (rx)  : ORIGIN = 0x004000, LENGTH = 0x03C000
	ram   (rwx) : ORIGIN = 0xFFB000, LENGTH = 0x003000
}

SECTIONS
{
	.entry 0x4000 : { KEEP(*(.entry)) } > flash
	.text : {
		*(.text .text.*)
		*(.rodata .rodata.*)
		. = ALIGN(2);
	} > flash
	.data : {
		_sdata = .;
		*(.data .data.*)
		. = ALIGN(2);
		_edata = .;
	} > ram AT > flash
	_sidata = LOADADDR(.data);
	.bss (NOLOAD) : {
		_sbss = .;
		*(.bss .bss.* COMMON)
		. = ALIGN(2);
		_ebss = .;
	} > ram
	/DISCARD/ : { *(.comment) *(.note*) }
}
