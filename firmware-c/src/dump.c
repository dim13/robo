/*
 * Data-dump mode, service command o (subsys_E.c, notes/subsys_E.md "Data-dump mode").
 *
 * Every byte received is plotted with the stroke font (control and high bytes as two hex
 * digits at 2/3 size), while the most common host queries get canned replies so that a
 * driver keeps talking to the plotter.
 */
#include <string.h>

#include "cc100.h"

/* RAM 0xFFC230: dump_reply_tab, 18 pointers into rom_dump_replies. */
#define DUMP_REPLY_TAB	0xffc230UL

struct dump_state dump;

void
dump_state_default(void)
{
	uint16_t i;

	memset(&dump, 0, sizeof dump);
	for (i = 0; i < DUMP_REPLY_N; i++)
		dump.dump_reply_tab[i] = init_u32(DUMP_REPLY_TAB + 4 * (uint32_t)i);
}

/* Byte of a canned reply string at ROM address addr (0 outside the block). */
static uint8_t
reply_byte(uint32_t addr)
{
	uint32_t o;

	if (addr < DUMP_REPLIES_ADDR)
		return 0;
	o = addr - DUMP_REPLIES_ADDR;
	if (o >= ROM_LEN(dump_replies))
		return 0;
	return rom_dump_replies[o];
}

/* 0x0a5b8: every byte the dump loop reads is also printed. */
uint16_t
dump_getc(void)
{
	uint16_t c = rx_getc();

	dump_print_char((uint8_t)c);
	return c & 0xff;
}

/* 0x0a5de: canned reply; the first character of the table string is a dummy. */
void
dump_reply(int16_t idx)
{
	uint32_t a = dump.dump_reply_tab[idx];
	uint8_t c;

	if (reply_byte(a) == 0)
		return;
	reply_begin(1);
	for (;;) {
		a += 1;
		c = reply_byte(a);
		if (c == 0)
			break;
		reply_putc(c);
	}
	reply_putc(g.dump_term1);
	if (g.dump_term1 != g.dump_term2)
		reply_putc(g.dump_term2);
	reply_send();
}

/* 0x0a676: '=' sets the two terminators. */
void
dump_set_term(void)
{
	g.dump_term1 = (uint8_t)dump_getc();
	g.dump_term2 = (uint8_t)dump_getc();
}

/* 0x0a696: skip label text up to a terminator. */
void
dump_skip_label(void)
{
	uint8_t c;

	for (;;) {
		c = (uint8_t)dump_getc();
		if (c == g.dump_term1 || c == g.dump_term2)
			return;
	}
}

/* 0x0a6d2: c is the byte before '('. 0x80 starts a framed block up to the next 0x80. */
void
dump_skip_frame(uint8_t c)
{
	if (c != 0x80)
		return;
	while ((uint8_t)dump_getc() != 0x80)
		(void)dump_getc();
	(void)dump_getc();
}

/* 0x0a6fc: TB98 / TB71 / TB22 / TB23. */
void
dump_cmd_T(void)
{
	uint8_t c;

	if ((uint8_t)dump_getc() != 'B')
		return;
	for (;;) {
		c = (uint8_t)dump_getc();
		if (c != ' ')
			break;
	}
	switch (c) {
	case '9':
		if ((uint8_t)dump_getc() == '8')
			dump_reply(8);
		break;
	case '7':
		if ((uint8_t)dump_getc() == '1')
			dump_reply(10);
		break;
	case '2':
		c = (uint8_t)dump_getc();
		if (c == '2' || c == '3')
			dump_reply(9);
		break;
	default:
		break;
	}
}

/* 0x0a792: FA / FG / FL / FQ0..5. */
void
dump_cmd_F(void)
{
	uint8_t c = (uint8_t)dump_getc();
	uint16_t i;

	switch (c) {
	case 'A':
		dump_reply(7);
		break;
	case 'G':
		reply_begin(1);
		for (i = 0; i < sizeof rom_version; i++)
			reply_putc(rom_version[i]);
		reply_putc(g.dump_term1);
		if (g.dump_term1 != g.dump_term2)
			reply_putc(g.dump_term2);
		reply_send();
		break;
	case 'L':
		dump_reply(0xb);
		break;
	case 'Q':
		c = (uint8_t)dump_getc();
		if (c >= '0' && c <= '5')
			dump_reply((int16_t)(0xc + (c - '0')));
		break;
	default:
		break;
	}
}

/* 0x0a8a6: never returns. */
void
dump_loop(void)
{
	uint8_t c, prev;

	g.dump_term1 = 3;
	g.dump_term2 = 3;
	c = 0;
	for (;;) {
		prev = c;
		c = (uint8_t)dump_getc();
		if (c <= 0x20 || (c >= 0x2b && c <= 0x2e) || (c >= 0x30 && c <= 0x39) ||
		    c >= 0x60)
			continue;
		switch (c) {
		case 'G':
			dump_reply(0);
			break;
		case 'C':
			dump_reply(1);
			break;
		case '?':
			dump_reply(2);
			break;
		case '[':
			dump_reply(3);
			break;
		case 'U':
			dump_reply(4);
			break;
		case '@':
			dump_reply(5);
			break;
		case '=':
			dump_set_term();
			break;
		case 'P':
		case 'K':
			dump_skip_label();
			break;
		case '(':
			dump_skip_frame(prev);
			break;
		case 'T':
			dump_cmd_T();
			break;
		case 'F':
			dump_cmd_F();
			break;
		case 'B':
			if (rx_peek() == 0x53) {
				(void)dump_getc();
				dump_reply(6);
			}
			break;
		default:
			break;
		}
	}
}

/* 0x0a9d2: start at 10 mm, 10 mm. */
void
dump_home(void)
{
	g.dump_x = 2000;
	g.dump_y = 2000;
	plot_to(g.dump_x, g.dump_y, 0);
}

/* 0x0aa14: print the version, then go to the start of the next line. */
void
dump_banner(void)
{
	plot_to(g.dump_x, g.dump_y, 0);
	font_print(rom_version, sizeof rom_version);
	g.dump_y = 0;
	g.dump_x = g.dump_x + g.font_line_pitch;
	tool_set(0);
	plot_to(g.dump_x, g.dump_y, 0);
	pen_return_to_saved();
}

/* 0x0aa9a */
void
dump_start(void)
{
	font_defaults();
	dump_home();
	dump_banner();
}

/* 0x0aab2: service command 'o'. Never returns. */
void
svc_o_dump_mode(void)
{
	g.dump_active = 1;
	font_defaults();
	dump_start();
	pen_restore();
	dump_loop();
}

/* 0x0aad4: advance the print head along the line, wrap after 180 mm. */
void
dump_advance(int16_t wide)
{
	g.dump_y = g.dump_y + g.font_char_pitch;
	if (wide != 0)
		g.dump_y = g.dump_y + g.font_char_pitch;
	if (g.dump_y > 36000) {
		g.dump_y = 0;
		g.dump_x = g.dump_x + g.font_line_pitch;
	}
	plot_to(g.dump_x, g.dump_y, 0);
	pen_return_to_saved();
	hook_nop();
}

static uint8_t
hex(uint8_t n)
{
	return (uint8_t)(n < 10 ? n + 0x30 : n + 0x37);
}

/* 0x0ab7a: two hex digits and a space. */
void
dump_hex_byte(uint8_t c)
{
	dump.dump_text[0] = hex(c >> 4);
	dump.dump_text[1] = hex(c & 0xf);
	dump.dump_text[2] = ' ';
	dump.dump_text[3] = 0;
}

/* 0x0ac58: returns 1 when the byte is shown as hex. */
int16_t
dump_format_char(uint8_t c)
{
	bool kana = g.kana_enabled != 0;

	if ((c & 0x7f) < 0x20 || c == 0x7f || (kana && c >= 0xa0) || (!kana && c > 0xdf)) {
		dump_hex_byte(c);
		return 1;
	}
	dump.dump_text[0] = c;
	dump.dump_text[1] = 0;
	return 0;
}

/* 0x0acd6: print one received byte; hex bytes at 2/3 size and half pitch. */
void
dump_print_char(uint8_t c)
{
	int32_t w = g.font_width;
	int32_t h = g.font_height;
	int32_t pitch = g.font_char_pitch;
	int16_t wide = dump_format_char(c);
	uint8_t text[4];

	if (wide != 0) {
		g.font_width = (int32_t)((uint32_t)w << 1) / 3;
		g.font_height = (int32_t)((uint32_t)h << 1) / 3;
		g.font_char_pitch = pitch / 2;
	}
	memcpy(text, dump.dump_text, sizeof text);
	font_print(text, sizeof text);
	g.font_width = w;
	g.font_height = h;
	g.font_char_pitch = pitch;
	dump_advance(wide);
}
