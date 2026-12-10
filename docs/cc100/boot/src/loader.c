/*
 * CC100 boot loader V1.00 (boot.bin, flash 0x0000-0x3fff): reset, interrupt
 * wrappers, the USB update protocol, S-record receiver and flash programming.
 * See ../../notes/update.md. Comments give the original ROM/RAM addresses.
 *
 * Shared code: the USB driver, SCI0 driver, bus init, reply buffer and the
 * runtime library are instruction-for-instruction the same as the
 * application's functions of the same name (../../src/subsys_E.c,
 * subsys_F.c, input.c, boot.c); only their addresses and RAM differ:
 *
 *   loader  application  function
 *   0x19aa  0x0739c      hw_init_bus_ports
 *   0x1aca  0x0f78a      usb_ep_in_fill
 *   0x1c2e  0x0f8ee      usb_ep_in_start
 *   0x1c82  0x0f942      usb_ep0_setup
 *   0x1d38  0x0f9f8      usb_ep0_in
 *   0x1ddc  0x0fa9c      usb_ep0_out
 *   0x1eac  0x0fb6c      usb_std_request (8 instructions shorter)
 *   0x2118  0x0fdf6      usb_vendor_request
 *   0x2134  0x0fe12      usb_class_request
 *   0x26c6  0x1f458      sci0_init
 *   0x2772  0x1f592      sci0_eri_isr
 *   0x27a6  0x1f5c6      sci0_txi_isr
 *   0x27f0  0x1f61c      sci0_tei_isr
 *   0x18ec  0x1141e      reply_putc
 *   0x296e  0x1f644      save_return_addr
 *   0x2980  0x1f656      record_stack_ptr
 *   0x2996  0x1f66c      usb_init (usb_tx_idle)
 *   0x29f6  0x220b2      usb_isr
 *   0x2b24  0x221e0      usb_ep_read_to_ring
 *   0x2bf4  0x222b0      usb_ep_write_from_ring
 *   0x2cca  0x22386      ring_copy
 *   0x2d38  0x223f4      usb_bus_reset_handler
 *   0x31d0  0x2288c      usb_suspend_handler
 *   0x3204  0x228c0      usb_resume_handler
 *   0x3272  0x2292e      be_bytes_to_ulong
 *   0x32ca  0x22986      le_bytes_to_ulong
 *   0x3310  0x23052      __divmodsi4
 *   0x3336  0x238ec      _INITSCT
 *   0x3392  0x23078      __udivmodsi4
 *
 * Compiled like the application: Renesas H8S C compiler, no optimization.
 */

#define REG8(a)  (*(volatile unsigned char *)(a))
#define REG16(a) (*(volatile unsigned short *)(a))
#define REG32(a) (*(volatile unsigned long *)(a))

#define SCKCR    REG8(0xfffde6)
#define LPWRCR   REG8(0xfffdec)
#define MSTPCRA  REG8(0xfffde8)
#define MSTPCRB  REG8(0xfffde9)
#define PORT_DB4 REG8(0xfffdb4)     /* bit 3 set while flash is erased/programmed */
#define IER      REG8(0xfffe14)     /* IRQ enable */
#define PORT_LED REG8(0xffff09)     /* bit 3: standby LED; bit 2: pulsed around flash work */
#define PORT_F0E REG8(0xffff0e)     /* output port, bit 2 set by update_main */
#define PORT_KEY REG8(0xffffbe)     /* bit 0 = standby key, 0 while pressed */
#define LATCH_MOTOR REG16(0x600010) /* 0x0f: all motor windings off */
#define USB_TRIG REG8(0xc00084)
#define USB_EP1_OUT REG8(0xc000a4)  /* bulk OUT FIFO */
#define USB_EP1_CNT REG8(0xc000bd)  /* bytes in bulk OUT FIFO */
#define USB_IER  REG32(0xc000c4)

/* flash memory controller */
#define FLMCR1   REG8(0xffffa8)     /* SWE 0x40, ESU 0x20, PSU 0x10, EV 0x08, PV 0x04, E 0x02, P 0x01 */
#define EBR1     REG8(0xffffaa)     /* erase block select EB0..EB7 */
#define EBR2     REG8(0xffffab)     /* erase block select EB8..EB11 */
#define WDT_TCSR REG16(0xffff74)    /* written as 0xa5xx */
#define WDT_TCNT REG16(0xffff76)    /* written as 0x5axx */

#define APP_TABLE ((void (**)(void))0x4000)
#define PAGE      128

typedef void (*fn)(void);

/* RAM. The loader runs with the application dead, so these overlap
 * application variables at the same addresses. */
unsigned char boot_mode;                /* 0xffffc0: 1 = update mode, interrupts go to the loader */
unsigned char *rx_wr;                   /* 0xffc000 */
unsigned char *rx_rd;                   /* 0xffc004 */
unsigned long rx_count;                 /* 0xffc008 */
long page_base;                         /* 0xffc00c: address of the page in page_buf */
unsigned char rx_ring[256];             /* 0xffc01b..0xffc11a */
unsigned long *app_check_ptr;           /* 0xffc122 */
unsigned short tx_len;                  /* 0xffc128 */
unsigned char reply_buf[64];            /* 0xffc12d */
unsigned long usb_ier_shadow;           /* 0xffc150 */
unsigned char page_buf[PAGE];           /* 0xffc1f6: data to program, pre-filled with 0xff */
unsigned char page_reprog[PAGE];        /* 0xffc276: bits still to program */
unsigned char page_addprog[PAGE];       /* 0xffc2f6: additional-programming data */

extern const char boot_version[9];      /* 0x3422: "V1.00    " */
extern const unsigned char ramcode_image[]; /* 0x35e0..0x3c35, runs at 0xffb050 */

/* shared code, see the table above */
void hw_init_bus_ports(int keep_port);
void sci0_init(void);
void usb_init(void);
void usb_isr(void);
void sci0_eri_isr(void);
void sci0_rxi_isr(void);                /* 0x2712: the loader's own, see below */
void sci0_txi_isr(void);
void sci0_tei_isr(void);
void reply_putc(char c);
void save_return_addr(void);
void record_stack_ptr(void);
void _INITSCT(void);
long __divmodsi4(long a, long b);

/* RAM-resident flash routines (run at 0xffb050..0xffb6c5) */
long flash_block_addr(int block);
int flash_erase_app(void);
int flash_program_page(unsigned char *dst);
void flash_program_pulse(int t);
void spin_delay(int n);
void spin_nop(int n);

int key_held_long(void);
void update_main(int from_app);

/* ===================================================================== */
/* Reset and interrupt entry                                             */
/* ===================================================================== */

/* 0x400: reset vector. SP = 0xffefb0, push er6, mask interrupts. */
void reset(void)
{
	int i;

	SCKCR = 0;
	LPWRCR = 3;
	if (!(PORT_KEY & 1)) {                  /* key pressed at power-on */
		save_return_addr();
		if (key_held_long())
			goto update;
	}
	/* the application is present if entries 0..2 are not erased */
	app_check_ptr = (unsigned long *)0x4000;
	boot_mode = 0;
	for (i = 0; i < 3; i++)
		if (*app_check_ptr++ + 1 == 0)
			boot_mode = 1;
	if (!boot_mode)
		APP_TABLE[0]();                 /* main; falls through to update mode if it returns */
update:
	boot_mode = 1;
	save_return_addr();
	hw_init_bus_ports(1);
	PORT_LED = 0;
	_INITSCT();
	/* nop_298a */
	record_stack_ptr();
	usb_init();                             /* full USB init: the host enumerates the loader */
	/* ccr.I = 0, exr mask = 0 */
	update_main(0);
	/* sleep */
}

/* 0x4f8: vector 9, trapa #1. The application executes it on USB `ESC 01`,
 * from inside its USB interrupt handler. Never returns. */
void trap1_update_entry(void)
{
	MSTPCRA |= 0x3f;
	MSTPCRB |= 0x80;
	IER = 0;
	boot_mode = 1;
	save_return_addr();
	PORT_LED = 0;
	_INITSCT();
	boot_mode = 1;
	/* nop_298a */
	record_stack_ptr();
	/* keep the configured USB controller: no bus reset, no re-enumeration */
	usb_ier_shadow = USB_IER;
	usb_ier_shadow |= 0x0a;
	/* ccr.I = 0, exr mask = 0 */
	update_main(1);
}

/* 0x57c */
void hang(void)
{
	for (;;)
		;
}

/*
 * 0x58c..0x6f9: wrappers for the vectors the application uses. Each one is
 *	push.l er6; mov.l sp,er6; stm.l (er0-er1),@-sp
 *	... body ...
 *	ldm.l @sp+,(er0-er1); pop.l er6; rte
 * so an application handler must preserve er2-er5 itself. All other
 * vectors are bare `rte` stubs (0x6fa..0x90d).
 */
#define WRAP(name, n, loader_handler) \
	void name(void) { if (boot_mode) loader_handler(); else APP_TABLE[n](); }

WRAP(wrap_timer_x,  1, hang)            /* vec 40, TPU X */
WRAP(wrap_timer_y,  2, hang)            /* vec 44, TPU Y */
WRAP(wrap_usb,      3, usb_isr)         /* vec 104 */
WRAP(wrap_key,      4, hang)            /* vec 18, IRQ2 */
WRAP(wrap_tick,     5, hang)            /* vec 64, TMR0 */
WRAP(wrap_sci0_eri, 6, sci0_eri_isr)    /* vec 80 */
WRAP(wrap_sci0_rxi, 7, sci0_rxi_isr)    /* vec 81 */
WRAP(wrap_sci0_txi, 8, sci0_txi_isr)    /* vec 82 */
WRAP(wrap_sci0_tei, 9, sci0_tei_isr)    /* vec 83 */

/* 0x2540: 1 if the key stays pressed for 5000 polls (the manual's "more than
 * 5 seconds"); then wait until it has been released for 300 polls in a row. */
int key_held_long(void)
{
	int i, n, d, pressed;

	for (n = 0; n < 5000; n++) {
		for (d = 300; d; d--)
			;
		if (PORT_KEY & 1)
			return 0;               /* released early: normal boot */
	}
	do {
		pressed = 0;
		for (i = 0; i < 300; i++) {
			for (d = 100; d; d--)
				;
			if (!(PORT_KEY & 1))
				pressed = 1;
		}
	} while (pressed);
	return 1;
}

/* ===================================================================== */
/* USB receive ring and reply                                            */
/* ===================================================================== */

/* 0x1652 */
void rx_init(void)
{
	rx_rd = rx_ring;
	rx_wr = rx_ring;
	rx_count = 0;
}

/* 0x1788: bulk OUT interrupt. Copies the FIFO into the ring, or blocks
 * further bulk OUT interrupts while the ring holds 0xc0 bytes or more. */
void usb_bulk_out_rx(void)
{
	unsigned n;

	if (rx_count < 0xc0) {
		n = USB_EP1_CNT;
		rx_count += n;
		for (; n; n--) {
			*rx_wr++ = USB_EP1_OUT;
			if (rx_wr == rx_ring + 256)
				rx_wr = rx_ring;
		}
		USB_TRIG |= 0x20;               /* re-arm bulk OUT */
	} else {
		USB_IER &= ~0x40000UL;
		usb_ier_shadow = USB_IER;
		usb_ier_shadow |= 0x0a;
	}
}

/* 0x1862: re-enable bulk OUT interrupts once the ring has room again */
void usb_rx_flow_check(void)
{
	if (!(usb_ier_shadow & 0x40000UL) && rx_count < 0x7e) {
		USB_IER |= 0x40000UL;
		usb_ier_shadow = USB_IER;
		usb_ier_shadow |= 0x0a;
	}
}

/* 0x167e: wait for a byte. The standby LED blinks while waiting. With
 * key_exits, a key press leaves the loader: USB off, interrupts back to the
 * application, and application entry 10 (boot_wait_key, the factory start). */
char rx_getc(int key_exits)
{
	unsigned n = 0;
	char c;

	while (rx_count == 0) {
		if (++n > 30000) {
			n = 0;
			PORT_LED ^= 8;
		}
		if (key_exits == 1 && !(PORT_KEY & 1)) {
			REG8(0xc00080) |= 1;
			REG8(0xffff02) &= ~0x40;
			MSTPCRB |= 1;
			boot_mode = 0;
			APP_TABLE[10]();
		}
	}
	c = *rx_rd++;
	if (rx_rd == rx_ring + 256)
		rx_rd = rx_ring;
	rx_count--;
	usb_rx_flow_check();
	PORT_LED &= ~8;
	return c;
}

/* 0x1760: next byte of S-record text; control characters (CR, LF) are skipped */
char rx_getc_text(void)
{
	char c;

	do
		c = rx_getc(0);
	while ((unsigned char)c < 0x0e);
	return c;
}

/* 0x18c4 */
void reply_begin(int unused)
{
	reply_buf[0] = 0;
	tx_len = 0;
}

/* 0x1928: start the bulk IN transfer of reply_buf and wait until it is sent */
void reply_send(void);

/* ===================================================================== */
/* Update protocol                                                       */
/* ===================================================================== */

/* 0x227c: wrong command byte -- drain the input and hang without a reply */
void update_fail_hang(void)
{
	do {
		while (rx_count)
			rx_getc(0);
		spin_delay(100);
	} while (rx_count);
	for (;;)
		;
}

int srec_receive(void);

/* 0x22ca: from_app = 0 in update mode (wait for ESC 01 first), 1 from trapa #1 */
void update_main(int from_app)
{
	static const char cmd[] = "CC1VERUP";
	const unsigned char *s;
	unsigned char *d;
	int i, r;

	for (s = ramcode_image, d = (unsigned char *)0xffb050; s < ramcode_image + 0x656; )
		*d++ = *s++;
	rx_init();
	sci0_init();
	LATCH_MOTOR = 0x0f;
	PORT_F0E |= 4;
	if (!from_app) {
		while (rx_getc(1) != 0x1b)
			;
		while (rx_getc(0) != 0x01)
			;
	}
	reply_begin(1);
	for (i = 0; i < 9; i++)
		reply_putc(boot_version[i]);
	reply_send();
	for (i = 0; i < 8; i++)                 /* unrolled in the original */
		if (rx_getc(0) != cmd[i])
			update_fail_hang();

	PORT_LED &= ~4;
	spin_delay(1);
	PORT_LED |= 4;
	spin_delay(100);
	PORT_DB4 |= 8;
	if (flash_erase_app()) {
		PORT_DB4 &= ~8;
		reply_begin(1);
		reply_putc(1);                  /* "Flash Erase Error" */
		reply_send();
		PORT_LED |= 8;
		for (;;)
			;
	}
	reply_begin(1);
	reply_putc(0);
	reply_send();

	r = srec_receive();
	if (r)                                  /* drop the rest of the file */
		do {
			while (rx_count)
				rx_getc(0);
			spin_delay(100);
		} while (rx_count);
	reply_begin(1);
	reply_putc(r == -2 ? 2 : r == -3 ? 3 : 0); /* write error, checksum error, done */
	reply_send();

	PORT_DB4 &= ~8;
	PORT_LED &= ~4;
	spin_delay(1);
	PORT_LED |= 4;
	spin_delay(1);
	PORT_LED &= ~4;
	if (r) {
		PORT_LED |= 8;                  /* LED on: failed */
		for (;;)
			;
	}
	for (;;) {                              /* LED blinks: done, power-cycle */
		PORT_LED |= 8;
		spin_delay(500);
		PORT_LED &= ~8;
		spin_delay(500);
	}
}

/* ===================================================================== */
/* S-records and page buffer                                             */
/* ===================================================================== */

/* 0x1000 */
void page_clear(void)
{
	int i;

	for (i = 0; i < PAGE; i++)
		page_buf[i] = 0xff;
}

/* 0x1554: no validation; lower case is not accepted */
int hex_digit(char c)
{
	return c >= '0' && c <= '9' ? c - '0' : c - ('A' - 10);
}

/* 0x1582: program the last page */
int page_flush(void)
{
	int r = 0;

	if (page_base >= 0x4000)
		r = flash_program_page((unsigned char *)page_base);
	page_clear();
	return r;
}

/*
 * 0x15c2: store one byte. Reaching the next page programs the current one,
 * but only at 0x4000 and above: anything for the loader's own blocks is
 * dropped. The buffer only moves forward; an address below page_base writes
 * before page_buf, so records must be in ascending order.
 *
 * Quirk: the new base is (addr + 1) rounded down, not addr. When a jump over
 * a gap lands on the last byte of a page (addr % 128 == 127), the base
 * becomes the next page and that byte goes to page_buf[-1], i.e. it is lost.
 * Contiguous data never triggers this.
 */
int page_put(long addr, char b)
{
	int r = 0;

	if (addr >= page_base + PAGE) {
		if (page_base >= 0x4000)
			r = flash_program_page((unsigned char *)page_base);
		page_clear();
		page_base = __divmodsi4(addr + 1, PAGE) << 7;
	}
	page_buf[addr - page_base] = b;
	return r;
}

static int hex_byte(unsigned char *sum)
{
	int h = hex_digit(rx_getc_text());
	int v = h * 16 + hex_digit(rx_getc_text());

	*sum += v;
	return v;
}

/*
 * 0x103c: receive S-records until a record other than S0..S3.
 * Returns 0, -2 (programming failed) or -3 (checksum error).
 * Written out four times in the original, once per record type.
 */
int srec_receive(void)
{
	unsigned char sum;
	int type, n, alen, i;
	long addr;

	page_base = 0;
	page_clear();
	for (;;) {
		while (rx_getc_text() != 'S')
			;
		type = rx_getc_text();
		switch (type) {
		case '0': alen = 2; break;      /* header: data is ignored */
		case '1': alen = 2; break;
		case '2': alen = 3; break;
		case '3': alen = 4; break;
		default:                        /* S7/S8/S9: end */
			return page_flush() ? -2 : 0;
		}
		sum = 0;
		n = hex_byte(&sum) - alen - 1;
		for (addr = 0, i = 0; i < alen; i++)
			addr = addr << 8 | hex_byte(&sum);
		for (; n; n--, addr++) {
			char b = hex_byte(&sum);

			if (type != '0' && page_put(addr, b))
				return -2;
		}
		i = hex_digit(rx_getc_text()) * 16;
		i += hex_digit(rx_getc_text());
		if ((unsigned char)i != (unsigned char)~sum)
			return -3;
	}
}

/* ===================================================================== */
/* Flash programming (run from RAM at 0xffb050)                          */
/* ===================================================================== */

/* 0xffb050: start address of erase block n (EB0..EB7 4 KB, EB8 32 KB,
 * EB9..EB11 64 KB); 0x40000 past the end */
long flash_block_addr(int block)
{
	if (block < 9)
		return (long)block << 12;
	switch (block) {
	case 9:  return 0x10000;
	case 10: return 0x20000;
	case 11: return 0x30000;
	default: return 0x40000;
	}
}

/*
 * 0xffb0ec: erase EB4..EB11 (0x4000..0x3ffff) with erase-verify, up to 100
 * erase pulses per block. The loader's own blocks EB0..EB3 are never
 * selected. Returns 0 or -1.
 */
int flash_erase_app(void)
{
	int block, tries;
	unsigned long *p, *end;

	FLMCR1 |= 0x40;                         /* SWE */
	spin_nop(1);
	for (block = 4; block < 12; block++) {
		if (block < 8) {
			EBR2 = 0;
			EBR1 = 1 << block;
		} else {
			EBR1 = 0;
			EBR2 = 1 << (block - 8);
		}
		for (tries = 1; ; tries++) {
			WDT_TCNT = 0x5a5f;
			WDT_TCSR = 0xa57d;      /* watchdog as erase time-out guard */
			FLMCR1 |= 0x20;         /* ESU */
			spin_nop(100);
			FLMCR1 |= 0x02;         /* E */
			spin_delay(50);
			FLMCR1 &= ~0x02;
			spin_nop(10);
			FLMCR1 &= ~0x20;
			spin_nop(10);
			WDT_TCSR = 0xa55d;
			FLMCR1 |= 0x08;         /* EV */
			spin_nop(20);
			end = (unsigned long *)flash_block_addr(block + 1);
			for (p = (unsigned long *)flash_block_addr(block); p < end; p++) {
				*(volatile unsigned char *)p = 0xff; /* dummy write, then verify */
				spin_nop(2);
				if (*p != 0xffffffff)
					break;
			}
			FLMCR1 &= ~0x08;
			spin_nop(4);
			if (p >= end)
				break;          /* block erased */
			if (tries >= 100) {
				FLMCR1 &= ~0x40;
				spin_nop(100);
				return -1;
			}
		}
	}
	FLMCR1 &= ~0x40;
	spin_nop(100);
	return 0;
}

/* 0xffb5ee: one program pulse of length t */
void flash_program_pulse(int t)
{
	WDT_TCNT = 0x5a5f;
	WDT_TCSR = 0xa579;
	FLMCR1 |= 0x10;                         /* PSU */
	spin_nop(50);
	FLMCR1 |= 0x01;                         /* P */
	spin_nop(t - 3);
	FLMCR1 &= ~0x01;
	spin_nop(5);
	FLMCR1 &= ~0x10;
	spin_nop(5);
	WDT_TCSR = 0xa559;
}

/*
 * 0xffb29e: program one 128-byte page from page_buf with the standard
 * H8S/2215 algorithm: write the reprogram data, pulse (30 for the first 6
 * tries, then 200), program-verify word by word, compute the bits still to
 * program and, during the first 6 tries, apply an additional-programming
 * pulse. At most 1000 tries. Returns 0 or -1.
 */
int flash_program_page(unsigned char *dst)
{
	int i, j, tries, fail;
	unsigned short *p;
	unsigned char got[2];

	FLMCR1 |= 0x40;                         /* SWE */
	spin_nop(1);
	for (i = 0; i < PAGE; i++)
		page_reprog[i] = page_buf[i];
	for (tries = 1; ; tries++) {
		fail = 0;
		for (i = 0; i < PAGE; i++)
			dst[i] = page_reprog[i];
		flash_program_pulse(tries < 7 ? 30 : 200);
		FLMCR1 |= 0x04;                 /* PV */
		spin_nop(4);
		for (i = 0, p = (unsigned short *)dst; i < PAGE; i += 2, p++) {
			*(volatile unsigned char *)((unsigned long)p & ~3UL) = 0xff; /* dummy write */
			spin_nop(2);
			got[0] = *p >> 8;
			got[1] = *p;
			if (got[0] != page_buf[i] || got[1] != page_buf[i + 1])
				fail = 1;
			if (tries < 7)
				for (j = 0; j < 2; j++)
					page_addprog[i + j] = page_reprog[i + j] |
					    (page_reprog[i + j] ^ got[j]);
			for (j = 0; j < 2; j++)
				page_reprog[i + j] = page_buf[i + j] |
				    ~(page_buf[i + j] ^ got[j]);
		}
		FLMCR1 &= ~0x04;
		spin_nop(2);
		if (tries < 7) {
			for (i = 0; i < PAGE; i++)
				dst[i] = page_addprog[i];
			flash_program_pulse(10);
		}
		if (!fail)
			break;
		if (tries >= 1000) {
			FLMCR1 &= ~0x40;
			spin_nop(100);
			return -1;
		}
	}
	FLMCR1 &= ~0x40;
	spin_nop(100);
	return 0;
}

/* 0xffb64a: n x spin_nop(1000), about n ms */
void spin_delay(int n)
{
	while (n--)
		spin_nop(1000);
}

/* 0xffb670: n x 10 inc/dec, about n us */
void spin_nop(int n)
{
	while (n--)
		;
}

/* ===================================================================== */
/* SCI0 and debug output                                                 */
/* ===================================================================== */

/* 0x2712: the loader's sci0_rxi_isr: follows ESC x n and keeps n in
 * jog_keys (0xffc120), which nothing reads. Serial data never reaches the
 * update protocol. */

/*
 * 0x2800..0x2958: hex dump helpers that format into reply_buf and send it
 * over SCI0 (SCR |= TIE|TE). Not called anywhere; left over from bring-up.
 *   dbg_begin, dbg_nibble, dbg_hex8, dbg_hex32, dbg_putc, dbg_send_line
 *   (appends CR LF), dbg_wait
 */
