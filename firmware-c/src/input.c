/*
 * Receive buffer, USB/SCI input ISRs, number parsing, replies, GP-GL main loop, no-op commands,
 * USB device driver (input.c, parts of subsys_E.c).
 *
 * Bytes from the host arrive through two interrupt paths and land in one receive ring buffer
 * (rx_buf_base.., offsets into workbuf):
 *
 * - USB: an external function controller at 0xC00000. usb_isr dispatches on its interrupt
 *   status through the event table at ROM 0x290D2; bulk OUT data is read by usb_bulk_out_rx,
 *   which also handles the immediate `ESC n` sequences.
 * - RS-232: on-chip SCI0, sci0_rxi_isr, with its own small ESC state machine.
 *
 * The parser (gpgl_loop) pulls bytes with rx_peek/rx_getc; replies are built in tx_buf and sent
 * back on the interface the last data came from (reply_send).
 */
#include <string.h>

#include "cc100.h"

/* ---- external USB function controller (0xC00000) ---- */

/* Endpoint configuration block, 0x73 bytes written on bus reset. */
#define USB_EP_CFG		0xc00000UL
/* Control: bit0/bit1 written on reset/resume, bits 2..4 set by usb_tx_idle. */
#define USB_CTRL0		0xc00080UL
#define USB_C00082		0xc00082UL
/*
 * FIFO trigger: 0x01 setup done, 0x02 EP0 IN packet ready, 0x04 EP0 OUT/status ack,
 * 0x10 EP2 IN packet ready, bit 5 (0x20) EP1 OUT FIFO ack / re-arm.
 */
#define USB_TRIG		0xc00084UL
/* EP0 configuration (0x06 on setup, 0x30 on printer SOFT_RESET, 0x36 on suspend/resume). */
#define USB_EP0_CFG		0xc00086UL
#define USB_C00088		0xc00088UL
#define USB_C00089		0xc00089UL
/* EP1 (bulk OUT, host -> plotter) FIFO data and byte count. */
#define USB_EP1_OUT_FIFO	0xc000a4UL
#define USB_EP1_OUT_CNT		0xc000bdUL
/*
 * Interrupt status, 32 bit. Writing a word with a 0 bit clears that flag; byte writes to
 * 0xC000C0 and 0xC000C3 do the same for one byte.
 */
#define USB_ISR			0xc000c0UL
#define USB_ISR_B3		0xc000c3UL
/*
 * Interrupt enable, 32 bit (USB_IER, state.h). Byte 0xC000C4 holds bits 31..24, 0xC000C5
 * bits 23..16, 0xC000C7 bits 7..0 (the firmware uses bset/bclr on single bytes).
 */
#define USB_IER_B1		0xc000c5UL
#define USB_IER_B3		0xc000c7UL
#define USB_C000C8		0xc000c8UL
/* Bit 0 tested by the EP0 IN handler. */
#define USB_C000CC		0xc000ccUL

/* ---- on-chip peripherals ---- */

#define SCI0_SMR		0xffff78UL
#define SCI0_BRR		0xffff79UL
/* SCR: 0x80 TIE, 0x40 RIE, 0x20 TE, 0x10 RE, 0x04 TEIE. */
#define SCI0_SCR		0xffff7aUL
#define SCI0_TDR		0xffff7bUL
/* SSR: 0x80 TDRE, 0x40 RDRF, 0x20 ORER, 0x10 FER, 0x08 PER. */
#define SCI0_SSR		0xffff7cUL
#define SCI0_RDR		0xffff7dUL
#define SCI0_SCMR		0xffff7eUL
/* MSTPCRB (state.h), module stop control B: bit 7 SCI0, bit 0 cleared by usb_tx_idle. */
/* Cleared by sci0_init (SCI0 extended mode / IrDA control). */
#define SCI0_EXT		0xfffdf8UL
/* Port register, bit 6 toggled on USB resume (likely the D+ pull-up). */
#define PORT_FFFF02		0xffff02UL
/* Port read by service command `b` (bit 3). */
#define PORT_FFFFB6		0xffffb6UL
/* LED / power latch (16-bit write). */
#define PORT600010		0x600010UL

/*
 * RAM 0xFFC42A: USB endpoint descriptor block (.data, stride 0x18). Per descriptor:
 * +2 u16 non-zero for non-control endpoints, +4 pointer to the byte count, +8 pointer to the
 * FIFO data register, +0x10 trigger value after a write, +0x11 trigger value after a read,
 * +0x12 EP0 configuration value, +0x16 max packet size. +0x14 of descriptor 0 is usb_ep0_state.
 */
#define USB_EP_DESC		0xffc42aUL
/* RAM 0xFFB000: setup packet, 0xFFB008..0xFFB047: control data buffer (USB_SETUP_LEN). */
#define USB_SETUP_ADDR		0xffb000UL
/* RAM 0xFFC2E2: printer port status byte. */
#define USB_PORT_STATUS_ADDR	0xffc2e2UL
/* RAM 0xFFC4AA: wrap base of the control ring. */
#define USB_CTL_BASE_ADDR	0xffc4aaUL
/* IEEE 1284 device ID (u16 length, text). ROM 0x28C98. */
#define IEEE1284_ADDR		0x28c98UL

/* ROM 0x290D2: USB event table {mask, endpoint, endpoint2, handler}, ended by endpoint 0xFF. */
static const struct usb_event {
	uint32_t mask;
	uint8_t ep;
	uint8_t ep2;
	uint32_t handler;
} usb_events[10] = {
	{ 0x80000000UL, 1, 0, 0x2288cUL },	/* suspend */
	{ 0x01000000UL, 0, 0, 0x0f942UL },	/* EP0 setup */
	{ 0x0e000000UL, 1, 0, 0x0f9f8UL },	/* EP0 IN */
	{ 0x0e000000UL, 2, 0, 0x0fa9cUL },	/* EP0 OUT */
	{ 0x00040000UL, 3, 3, 0x11556UL },	/* EP1 bulk OUT */
	{ 0x00010000UL, 4, 4, 0x0f78aUL },	/* EP2 bulk IN */
	{ 0x00020000UL, 4, 4, 0x0f8eeUL },	/* EP2 IN start */
	{ 0x00000080UL, 0, 0, 0x223f4UL },	/* bus reset */
	{ 0x00000001UL, 0, 0, 0x228c0UL },	/* resume */
	{ 0, 0xff, 0, 0 },
};

/*
 * ROM 0x29136: descriptor table: device {u16 len, ptr}, configuration {u16 len, ptr}, then the
 * string descriptors {u16 len, ptr} x 6 at 0x29142.
 */
#define USB_DESC_TABLE_ADDR	0x29136UL
static const uint8_t usb_desc_table[48] = {
	0x00, 0x12, 0x00, 0x02, 0x91, 0x66,	/* device */
	0x00, 0x20, 0x00, 0x02, 0x91, 0x78,	/* configuration */
	0x00, 0x04, 0x00, 0x02, 0x91, 0x98,	/* string 0 (language) */
	0x00, 0x08, 0x00, 0x02, 0x91, 0x9c,	/* string 1 */
	0x00, 0x05, 0x00, 0x02, 0x91, 0xa4,	/* string 2 */
	0x00, 0x05, 0x00, 0x02, 0x91, 0xa9,	/* string 3 */
	0x00, 0x05, 0x00, 0x02, 0x91, 0xae,	/* string 4 */
	0x00, 0x05, 0x00, 0x02, 0x91, 0xb3,	/* string 5 */
};

/* Bytes written to 0xC00000.. by usb_bus_reset_handler (endpoint configuration). */
static const uint8_t usb_ep_cfg_init[0x73] = {
	0x00, 0x00, 0x40, 0x00, 0x00, 0x34, 0x1c, 0x08, 0x00, 0x01, 0x24, 0x14, 0x40, 0x00, 0x02, 0x14,
	0x10, 0x40, 0x00, 0x03, 0x04, 0x1c, 0x00, 0x00, 0x04, 0x04, 0x08, 0x00, 0x00, 0x05, 0x04, 0x1c,
	0x00, 0x00, 0x06, 0x04, 0x08, 0x00, 0x00, 0x07, 0x04, 0x1c, 0x00, 0x00, 0x08, 0x04, 0x08, 0x00,
	0x00, 0x09, 0x04, 0x1c, 0x00, 0x00, 0x0a, 0x04, 0x08, 0x00, 0x00, 0x0b, 0x04, 0x1c, 0x00, 0x00,
	0x0c, 0x04, 0x08, 0x00, 0x00, 0x0d, 0x04, 0x1c, 0x00, 0x00, 0x0e, 0x04, 0x08, 0x00, 0x00, 0x0f,
	0x04, 0x1c, 0x00, 0x00, 0x10, 0x04, 0x08, 0x00, 0x00, 0x11, 0x04, 0x1c, 0x00, 0x00, 0x12, 0x04,
	0x08, 0x00, 0x00, 0x13, 0x04, 0x14, 0x00, 0x00, 0x14, 0x04, 0x10, 0x00, 0x00, 0x15, 0x04, 0x1c,
	0x00, 0x00, 0x16,
};

/* read_digit results. */
#define D_JUNK	(-1)
#define D_END	(-2)
#define D_POINT	(-3)

struct input_state input;

static void gpgl_two_char(uint8_t c);
static uint32_t rx_end(void);
static int32_t div_l(int32_t a, int32_t b);

static uint8_t
init_u8(uint32_t addr)
{
	return rom_init_data[addr - INIT_DATA_ADDR];
}

void
input_state_default(void)
{
	memset(input.usb_setup, 0, sizeof input.usb_setup);
	input.usb_ctl_base = init_u32(0xffc4aa);
	input.usb_setup_ring[0] = init_u32(0xffc4b2);
	input.usb_setup_ring[1] = init_u32(0xffc4b6);
	input.usb_setup_ring[2] = init_u32(0xffc4ba);
	input.usb_setup_ring[3] = init_u32(0xffc4be);
	input.usb_desc_ring[0] = init_u32(0xffc4c2);
	input.usb_desc_ring[1] = init_u32(0xffc4c6);
	input.ieee1284_len = be16(rom_init_data, 0xffc2dcUL - INIT_DATA_ADDR);
	input.ieee1284_ptr = init_u32(0xffc2de);
	input.usb_port_status = init_u8(USB_PORT_STATUS_ADDR);
	input.rx_b2f0 = 0;
	input.rx_b35d = 0;
	input.sci_alt_input = 0;
	input.sci_error = 0;
	input.gpgl_b358 = 0;
	input.gpgl_b3ae = 0;
	input.svc_p_state = init_u8(0xffc2d8);
}

/* Byte of an endpoint descriptor (.data at 0xFFC42A, never written apart from the EP0 state). */
static uint8_t
ep_u8(uint8_t ep, uint32_t off)
{
	uint32_t o = USB_EP_DESC + (uint32_t)ep * 0x18 + off - INIT_DATA_ADDR;

	return o < ROM_LEN(init_data) ? rom_init_data[o] : 0;
}

static uint16_t
ep_u16(uint8_t ep, uint32_t off)
{
	return (uint16_t)((uint16_t)ep_u8(ep, off) << 8 | ep_u8(ep, off + 1));
}

static uint32_t
ep_u32(uint8_t ep, uint32_t off)
{
	return (uint32_t)ep_u16(ep, off) << 16 | ep_u16(ep, off + 2);
}

/* Byte addr of the block d (len bytes) at ROM address base into *v; false outside it. */
static bool
rom_blk(uint32_t addr, uint32_t base, const uint8_t *d, uint32_t len, uint8_t *v)
{
	if (addr >= base && addr - base < len) {
		*v = d[addr - base];
		return true;
	}
	return false;
}

/* ROM byte, for the ROM data the USB driver points into. */
static uint8_t
rom_byte(uint32_t addr)
{
	uint8_t v;

	if (rom_blk(addr, IEEE1284_ADDR, rom_ieee1284_id, ROM_LEN(ieee1284_id), &v) ||
	    rom_blk(addr, USB_DESC_TABLE_ADDR, usb_desc_table, sizeof usb_desc_table, &v) ||
	    rom_blk(addr, USB_DESCRIPTORS_ADDR, rom_usb_descriptors, ROM_LEN(usb_descriptors), &v) ||
	    rom_blk(addr, DUMP_REPLIES_ADDR, rom_dump_replies, ROM_LEN(dump_replies), &v) ||
	    rom_blk(addr, FONT_ADDR, rom_font, ROM_LEN(font), &v) ||
	    rom_blk(addr, FI_TABLES_ADDR, rom_fi_tables, ROM_LEN(fi_tables), &v) ||
	    rom_blk(addr, LINETYPES_ADDR, rom_linetypes, ROM_LEN(linetypes), &v))
		return v;
	/* TODO: code and other ROM data are not part of the port; they read as 0. */
	return 0;
}

static uint16_t
rom_u16(uint32_t addr)
{
	return (uint16_t)((uint16_t)rom_byte(addr) << 8 | rom_byte(addr + 1));
}

static uint32_t
rom_u32(uint32_t addr)
{
	return (uint32_t)rom_u16(addr) << 16 | rom_u16(addr + 2);
}

/* ---- small hardware helpers ---- */

/* `bset #bit,@addr` (read-modify-write of one byte). */
static void
io_bset8(uint32_t addr, uint8_t bit)
{
	uint8_t v = rd8(addr);

	wr8(addr, (uint8_t)(v | 1U << bit));
}

/* `bclr #bit,@addr`. */
static void
io_bclr8(uint32_t addr, uint8_t bit)
{
	uint8_t v = rd8(addr);

	wr8(addr, (uint8_t)(v & ~(1U << bit)));
}

/* Every change of the USB interrupt enable is followed by `shadow = IER; shadow |= 0xa`. */
static void
usb_ier_sync(void)
{
	g.usb_ier_shadow = rd32(USB_IER) | 0xa;
}

/* Memory the USB driver's pointers can refer to. */
static uint8_t
usb_mem_read(uint32_t addr)
{
	if (addr >= USB_SETUP_ADDR && addr <= 0xffb047UL)
		return input.usb_setup[addr - USB_SETUP_ADDR];
	if (addr == USB_PORT_STATUS_ADDR)
		return input.usb_port_status;
	if (addr >= USB_CTL_BASE_ADDR && addr <= 0xffc4adUL)
		return (uint8_t)(input.usb_ctl_base >> (8 * (3 - (addr - USB_CTL_BASE_ADDR))));
	if (addr == 0xffc4caUL || addr == 0xffc4cbUL)
		return init_u8(addr);	/* constant packet sizes (0x40) */
	if (addr >= 0xc00000UL && addr <= 0xc000ffUL)
		return rd8(addr);
	return rom_byte(addr);
}

static void
usb_mem_write(uint32_t addr, uint8_t v)
{
	if (addr >= USB_SETUP_ADDR && addr <= 0xffb047UL)
		input.usb_setup[addr - USB_SETUP_ADDR] = v;
	else if (addr == USB_PORT_STATUS_ADDR)
		input.usb_port_status = v;
	else if (addr >= 0xc00000UL && addr <= 0xc000ffUL)
		wr8(addr, v);
	/* ROM: the write has no effect */
}

static void
ring_get(enum ring r, uint32_t *v)
{
	switch (r) {
	case RING_CTL:
		v[0] = g.usb_ctl_ptr;
		v[1] = g.usb_ctl_buf;
		v[2] = input.usb_ctl_base;
		v[3] = g.usb_ctl_end;
		break;
	case RING_SETUP:
		memcpy(v, input.usb_setup_ring, sizeof input.usb_setup_ring);
		break;
	}
}

static void
ring_set(enum ring r, const uint32_t *v)
{
	switch (r) {
	case RING_CTL:
		g.usb_ctl_ptr = v[0];
		g.usb_ctl_buf = v[1];
		input.usb_ctl_base = v[2];
		g.usb_ctl_end = v[3];
		break;
	case RING_SETUP:
		memcpy(input.usb_setup_ring, v, sizeof input.usb_setup_ring);
		break;
	}
}

/*
 * 0x221e0: read up to *count bytes from the endpoint FIFO into the ring at ring[0]
 * (stopping at ring[1]). Acknowledges the FIFO when all bytes were taken.
 * Returns (bytes left) << 16 | bytes read.
 */
static uint32_t
usb_ep_read_to_ring(uint8_t ep, enum ring r)
{
	uint16_t cnt = usb_mem_read(ep_u32(ep, 4));
	uint32_t fifo = ep_u32(ep, 8);
	uint32_t ring[4];
	uint32_t p;
	uint16_t left = cnt;
	uint8_t b;

	ring_get(r, ring);
	p = ring[0];
	while (left != 0 && p != ring[1]) {
		b = usb_mem_read(fifo);
		usb_mem_write(p, b);
		if (p < ring[3])
			p = p + 1;
		else
			p = ring[2];
		left--;
	}
	if (left == 0)
		wr8(USB_TRIG, ep_u8(ep, 0x11));
	ring[0] = p;
	ring_set(r, ring);
	return (uint32_t)left << 16 | (uint16_t)(cnt - left);
}

/*
 * 0x222b0: write up to *count bytes from the ring (ring[1] up to ring[0]) into the
 * endpoint FIFO, then trigger the packet. Returns (bytes left) << 16 | bytes written.
 */
static uint32_t
usb_ep_write_from_ring(uint8_t ep, enum ring r)
{
	uint32_t cnt_ptr = ep_u32(ep, 4);
	uint16_t left = usb_mem_read(cnt_ptr);
	uint32_t fifo = ep_u32(ep, 8);
	uint32_t ring[4];
	uint32_t p, last;
	uint16_t cnt;
	uint8_t b;

	ring_get(r, ring);
	p = ring[1];
	last = ring[3];
	while (left != 0 && p != ring[0]) {
		b = usb_mem_read(p);
		usb_mem_write(fifo, b);
		if (p < last)
			p = p + 1;
		else
			p = ring[2];
		left--;
	}
	wr8(USB_TRIG, ep_u8(ep, 0x10));
	ring[1] = p;
	ring_set(r, ring);
	cnt = usb_mem_read(cnt_ptr);
	return (uint32_t)left << 16 | (uint16_t)(cnt - left);
}

/*
 * 0x22386: copy the control ring's data (usb_ctl_buf up to usb_ctl_ptr) to the
 * SET_DESCRIPTOR target {ptr, end}. Always returns 0.
 */
static uint16_t
ring_copy(void)
{
	uint32_t s[4];
	uint32_t d[2];
	uint8_t b;

	ring_get(RING_CTL, s);
	d[0] = input.usb_desc_ring[0];
	d[1] = input.usb_desc_ring[1];
	if (s[1] != s[0]) {
		while (s[1] != s[0] && d[0] != d[1]) {
			b = usb_mem_read(s[1]);
			usb_mem_write(d[0], b);
			d[0] = d[0] + 1;
			s[1] = s[1] + 1;
		}
	}
	input.usb_desc_ring[0] = d[0];
	input.usb_desc_ring[1] = d[1];
	ring_set(RING_CTL, s);
	return 0;
}

/* wLength of the setup packet (`le_bytes_to_ulong(0xffb006, 2)`, 0x22986). */
static uint32_t
usb_wlength(void)
{
	return (uint32_t)input.usb_setup[6] | (uint32_t)input.usb_setup[7] << 8;
}

/* Point the control ring at `len` bytes at `buf`, clipped to wLength. */
static void
usb_ctl_reply(uint32_t buf, uint32_t end)
{
	uint32_t ptr;

	g.usb_ctl_buf = buf;
	ptr = buf + (usb_wlength() & 0xffff);
	g.usb_ctl_end = end;
	if (end < ptr)
		ptr = end;
	g.usb_ctl_ptr = ptr;
}

/* 0x1f6be: empty; called where a request should be stalled. */
static void
usb_stall(void)
{
}

/* 0x1f62c: empty alternative SCI receive path. */
static void
nop_1f62c(void)
{
}

/* 0x1f638: empty alternative SCI transmit path. */
static void
nop_1f638(void)
{
}

/*
 * 0x0f78a: bulk IN (EP2) FIFO empty: send the next packet of the reply in tx_buf.
 * `ep` is the endpoint used for the FIFO, `ep2` the one whose packet size decides the
 * last packet (both 4).
 */
static uint16_t
usb_ep_in_fill(uint8_t ep, uint8_t ep2)
{
	uint32_t fifo;
	uint16_t max, rem, n, off, i, k;

	if ((uint16_t)g.usb_tx_remaining <= (uint16_t)ep_u8(ep2, 0x16)) {
		/* last packet: disable the IN interrupts (bits 17, 16) */
		io_bclr8(USB_IER_B1, 1);
		io_bclr8(USB_IER_B1, 0);
		usb_ier_sync();
	}
	fifo = ep_u32(ep, 8);
	max = ep_u8(ep, 0x16);
	rem = (uint16_t)g.usb_tx_remaining;
	if (rem > max) {
		g.usb_tx_remaining = (int16_t)(uint16_t)(rem - max);
		n = max;
	} else {
		g.usb_tx_remaining = 0;
		g.tx_busy = 0;
		n = rem;
	}
	if (n != 0) {
		off = (uint16_t)g.usb_tx_offset;
		for (i = 0; i < n; i++) {
			k = (uint16_t)(i + off);
			wr8(fifo, k < sizeof g.tx_buf ? g.tx_buf[k] : 0);
		}
		g.usb_tx_offset = (int16_t)(uint16_t)(off + n);
		wr8(USB_TRIG, ep_u8(ep, 0x10));
	}
	return n;
}

/* 0x0f942: setup packet received on EP0. */
static void
usb_ep0_setup(uint32_t status, uint8_t ep)
{
	wr32(USB_ISR, 0xfeffffffUL);
	wr8(USB_EP0_CFG, ep_u8(ep, 0x12));
	g.usb_ep0_state = 0;
	input.usb_setup_ring[0] = USB_SETUP_ADDR;
	input.usb_setup_ring[1] = USB_SETUP_ADDR + 8;
	usb_ep_read_to_ring(ep, RING_SETUP);
	usb_std_request();
	wr8(USB_TRIG, 1);
	if (g.usb_ep0_state == 1) {
		/* IN data stage: send the first packet now (IER bit 25 off) */
		io_bclr8(USB_IER, 1);
		usb_ep_write_from_ring(1, RING_CTL);
	} else {
		io_bset8(USB_IER, 1);
	}
}

/* 0x0f9f8: EP0 IN events (data stage packets, status stage). */
static void
usb_ep0_in(uint32_t status, uint8_t ep)
{
	if ((status & 0x08000000UL) == 0x08000000UL) {
		wr32(USB_ISR, 0xf1ffffffUL);
		g.usb_ep0_state = 0;
		wr8(USB_TRIG, ep_u8(ep, 0x11));
	} else if ((rd8(USB_C000CC) & 1) != 0) {
		if ((status & 0x04000000UL) != 0)
			wr32(USB_ISR, 0xfbffffffUL);
	} else {
		wr32(USB_ISR, 0xfdffffffUL);
		usb_ep_write_from_ring(ep, RING_CTL);
	}
}

/* 0x0fa9c: EP0 OUT events (data stage, status stage). */
static void
usb_ep0_out(uint32_t status, uint8_t ep)
{
	if ((status & 0x08000000UL) == 0x08000000UL) {
		wr32(USB_ISR, 0xf7ffffffUL);
		usb_ep_read_to_ring(ep, RING_CTL);
	} else if ((status & 0x04000000UL) == 0x04000000UL) {
		wr32(USB_ISR, 0xfbffffffUL);
		if (ring_copy() == 1)
			usb_stall();
		else
			wr8(USB_TRIG, ep_u8(ep, 0x10));
	} else {
		wr32(USB_ISR, 0xfdffffffUL);
		g.usb_ep0_state = 0;
	}
}

/* Call the handler of a USB event table entry. */
static void
usb_dispatch(uint32_t handler, uint32_t status, uint8_t ep, uint8_t ep2)
{
	switch (handler) {
	case 0x2288cUL:
		usb_suspend_handler();
		break;
	case 0x0f942UL:
		usb_ep0_setup(status, ep);
		break;
	case 0x0f9f8UL:
		usb_ep0_in(status, ep);
		break;
	case 0x0fa9cUL:
		usb_ep0_out(status, ep);
		break;
	case 0x11556UL:
		usb_bulk_out_rx();
		break;
	case 0x0f78aUL:
		usb_ep_in_fill(ep, ep2);
		break;
	case 0x0f8eeUL:
		usb_ep_in_start();
		break;
	case 0x223f4UL:
		usb_bus_reset_handler();
		break;
	case 0x228c0UL:
		usb_resume_handler();
		break;
	default:
		/*
		 * TODO: the terminator entry has handler address 0; the original would jump to
		 * address 0 (resume after a bus reset or resume event while usb_ep0_state == 2).
		 */
		break;
	}
}

/* Byte at an arbitrary address, for service command `f`. */
static uint8_t
mem_peek(uint32_t addr)
{
	uint32_t a = addr & 0xffffffUL;

	if (a >= WORKBUF_ADDR && a < WORKBUF_ADDR + (uint32_t)WORKBUF_SIZE)
		return workbuf[a - WORKBUF_ADDR];
	if ((a >= USB_SETUP_ADDR && a <= 0xffb047UL) || a == USB_PORT_STATUS_ADDR ||
	    (a >= USB_CTL_BASE_ADDR && a <= 0xffc4adUL))
		return usb_mem_read(a);
	if ((a >= 0x300000UL && a <= 0x3fffffUL) || (a >= 0x600000UL && a <= 0x6fffffUL) ||
	    (a >= 0xc00000UL && a <= 0xcfffffUL))
		return rd8(a);
	if (a >= 0xfffe00UL && a <= 0xffffffUL)
		return rd8(a);
	/*
	 * TODO: other RAM is not byte-addressable in the port; .data reads its
	 * initial value, the rest reads 0.
	 */
	if (a >= 0xffc230UL && a <= 0xffc4cbUL)
		return init_u8(a);
	if (a < 0x30000UL)
		return rom_byte(a);
	return 0;
}

/*
 * Lowercase service commands (enabled by FPGRFCC1). Returns false for letters without
 * a handler, which then go through the normal command path.
 */
static bool
gpgl_service(uint8_t c)
{
	int16_t i;
	int32_t a, x, y;
	uint8_t v;

	switch (c) {
	case 'a':
		svc_a();
		break;
	case 'b':
		reply_begin(1);
		v = rd8(PORT_FFFFB6) & 8;
		reply_number_end(5, v);
		break;
	case 'c':
		svc_c_motion_param();
		break;
	case 'd':
		i = (int16_t)read_int();
		if (i >= 0 && i <= 3) {
			g.steps_per_unit = rom_step_table[i];
			sync_device_pos();
		}
		break;
	case 'e':
		svc_e_calc();
		break;
	case 'f':
		/* peek at a memory byte */
		a = read_int();
		reply_begin(1);
		v = mem_peek((uint32_t)a);
		reply_number_end(5, v);
		break;
	case 'g':
		svc_g_param();
		break;
	case 'h':
		svc_h_speed_profile();
		break;
	case 'i':
		svc_i_feed_test();
		break;
	case 'j':
		svc_j_counters();
		break;
	case 'k':
		hook_nop();
		motion_flush();
		wait_motion_done();
		reply_begin(1);
		x = g.motor_pos_x;
		reply_number_comma(6, x);
		y = g.motor_pos_y;
		reply_number_end(8, y);
		break;
	case 'l':
		g.motion_test_mode = (uint8_t)read_int();
		break;
	case 'm':
		svc_m_burn_in();
		break;
	case 'n':
		svc_n_threshold();
		break;
	case 'o':
		svc_o_dump_mode();
		break;
	case 'p':
		if (input.svc_p_state == 0) {
			input.svc_p_state = 1;
			g.port600010_shadow = 0xf;
			wr16(PORT600010, 0xf);
			solenoid_set(0);
		} else {
			input.svc_p_state = 0;
			g.port600010_shadow = 10;
			wr16(PORT600010, 10);
		}
		break;
	case 'q':
		/* solenoid test, never returns */
		g.motion_test_mode = 1;
		for (;;) {
			tool_set(1);
			delay_ticks(500);
			tool_set(0);
			delay_ticks(500);
		}
	case 't':
		svc_t_sensor();
		break;
	case 'y':
		reply_begin(1);
		reply_number_end(8, (int32_t)g.boot_stack_ptr);
		break;
	case 'z':
		svc_z_port();
		break;
	default:
		return false;
	}
	return true;
}

/* Single-letter commands that need no look-ahead (the first if/switch of gpgl_loop). */
static void
gpgl_command(uint8_t c)
{
	switch (c) {
	case '?':
		hook_nop();
		cmd_read_offset();
		break;
	case '@':
		hook_nop();
		cmd_read_status2();
		break;
	case 'A':
		cmd_nop_A();
		break;
	case 'C':
		hook_sync();
		cmd_call_gin();
		break;
	case 'G':
		hook_sync();
		cmd_gin(0x47);
		break;
	case 'H':
		cmd_H();
		break;
	case 'U':
		cmd_read_upper_right();
		break;
	case 'V':
		break;
	case '!':
		hook_pen_param();
		cmd_speed();
		break;
	case '"':
		hook_nop();
		cmd_error_mask();
		break;
	case '$':
		cmd_nop_dollar();
		break;
	case '%':
		cmd_nop_hatch();
		break;
	case '&':
		cmd_factor();
		break;
	case '\'':
		break;
	case ')':
		cmd_ellipse();
		break;
	case '*':
		hook_pen_param();
		cmd_force();
		break;
	case '/':
		cmd_rotate();
		break;
	case ':':
	case ';':
	case '<':
	case '=':
		/* '=' (terminator) is a no-op, see cmd_term_unused */
		break;
	case '>':
		cmd_clip();
		break;
	case 'I':
		cmd_nop_I();
		break;
	case 'J':
		cmd_J();
		break;
	case 'K':
	case 'P':
		cmd_nop_KP();
		break;
	case 'Q':
		cmd_nop_Q();
		break;
	case 'W':
		cmd_W();
		break;
	case 'X':
		cmd_X();
		break;
	case 'Y':
		cmd_Y();
		break;
	case '[':
		hook_nop();
		cmd_read_lower_left();
		break;
	case '\\':
		cmd_lower_left();
		break;
	case ']':
		cmd_rel_circle();
		break;
	case '_':
		cmd_rel_curve();
		break;
	default:
		gpgl_two_char(c);
		break;
	}
}

/*
 * Two-letter commands: the second letter is peeked and consumed only on a match;
 * otherwise the single-letter fallback runs with it still unread.
 */
static void
gpgl_two_char(uint8_t c)
{
	uint16_t c2 = rx_peek();

	switch ((uint16_t)((uint16_t)c << 8 | c2)) {
	case 0x2850:
		rx_getc();
		cmd_nop_userpat();	/* (P */
		break;
	case 0x4450:
	case 0x4d50:
		rx_getc();
		cmd_nop_DP_MP();
		break;
	case 0x4550:
	case 0x4f50:
		rx_getc();
		cmd_nop_EP_OP();
		break;
	case 0x4c50:
		rx_getc();
		cmd_nop_LP();
		break;
	case 0x5250:
		rx_getc();
		cmd_nop_RP();
		break;
	case 0x5243:
		rx_getc();
		cmd_nop_RC();
		break;
	case 0x5350:
		rx_getc();
		cmd_nop_SP();
		break;
	case 0x5341:
		rx_getc();
		cmd_nop_SA();
		break;
	case 0x5a50:
	case 0x4652:
		/* ZP, FR */
		rx_getc();
		skip_command();
		break;
	case 0x4644:
		rx_getc();
		hook_nop();
		cmd_FD();
		break;
	case 0x4653:
		/* FS: the 'S' is not consumed (it is skipped as a separator) */
		hook_nop();
		cmd_chart_feed();
		break;
	case 0x4643:
		rx_getc();
		hook_nop();
		cmd_FC();
		break;
	case 0x4645:
		rx_getc();
		hook_nop();
		cmd_FE();
		break;
	case 0x4646:
		rx_getc();
		hook_nop();
		cmd_FF();
		break;
	case 0x464b:
		rx_getc();
		hook_nop();
		cmd_FK();
		break;
	case 0x4e50:
	case 0x534f:
		/* NP, SO */
		rx_getc();
		cmd_set_origin();
		break;
	case 0x5442:
		rx_getc();
		cmd_TB();
		break;
	case 0x4647:
		rx_getc();
		cmd_FG_version();
		break;
	case 0x4641:
		rx_getc();
		cmd_FA_get_distance_corr();
		break;
	case 0x4642:
		rx_getc();
		cmd_FB_set_distance_corr();
		break;
	case 0x4648:
		rx_getc();
		cmd_FH_test_cut();
		break;
	case 0x4649:
		rx_getc();
		cmd_FI_test_plot_loop();
		break;
	case 0x464a:
		rx_getc();
		cmd_FJ();
		break;
	case 0x464c:
		rx_getc();
		cmd_FL_get_media_mode();
		break;
	case 0x464d:
		rx_getc();
		cmd_FM_set_media_mode();
		break;
	case 0x464e:
		rx_getc();
		cmd_FN_orientation();
		break;
	case 0x464f:
		rx_getc();
		cmd_FO_page_length();
		break;
	case 0x4650:
		rx_getc();
		cmd_FP();
		break;
	case 0x4658:
		rx_getc();
		cmd_FX_force();
		break;
	case 0x4659:
		rx_getc();
		cmd_FY_track_enhance();
		break;
	case 0x5454:
		rx_getc();
		cmd_TT();
		break;
	case 0x4651:
		rx_getc();
		cmd_FQ_query();
		break;
	case 0x4654:
		rx_getc();
		cmd_FT_origin();
		break;
	case 0x4655:
		rx_getc();
		cmd_FU_track_feed();
		break;
	case 0x4656:
		rx_getc();
		cmd_FV_get_media();
		break;
	case 0x4657:
		rx_getc();
		cmd_FW_set_media();
		break;
	default:
		switch (c) {
		case '(':
			cmd_nop_paren();
			break;
		case 'D':
			cmd_D();
			break;
		case 'E':
			cmd_E();
			break;
		case 'L':
			cmd_L();
			break;
		case 'M':
			cmd_M();
			break;
		case 'O':
			cmd_O();
			break;
		case 'R':
			cmd_nop_R();
			break;
		case 'S':
			cmd_nop_S();
			break;
		case 'T':
			hook_nop();
			cmd_nop_T();
			break;
		case '^':
			cmd_offset();
			break;
		case 'B':
			cmd_B();
			break;
		case 'F':
			hook_nop();
			cmd_chart_feed();
			break;
		case 'N':
			cmd_nop_N();
			break;
		case 'Z':
			cmd_upper_right();
			break;
		default:
			set_error(1);
			break;
		}
		break;
	}
}

/* Store a received byte in the ring buffer (inlined in both receive ISRs). */
static void
rx_put(uint8_t c)
{
	uint32_t wr;

	g.rx_count = g.rx_count + 1;
	wr = g.rx_wr_ptr;
	if (wr < WORKBUF_SIZE)
		workbuf[wr] = c;
	g.rx_wr_ptr = wr + 1;
	if (g.rx_wr_ptr >= rx_end())
		g.rx_wr_ptr = g.rx_buf_base;
}

/*
 * Byte at a read pointer: an offset into the work buffer, or (from demo_run) an
 * absolute ROM address of the demo job.
 */
static uint8_t
rx_byte(uint32_t p)
{
	int16_t c;

	if (p >= WORKBUF_SIZE) {
		c = rx_rom_byte(p);
		return c < 0 ? 0 : (uint8_t)c;
	}
	return workbuf[p];
}

/* `rx_buf_base + rx_buf_size`. */
static uint32_t
rx_end(void)
{
	int64_t e = (int64_t)g.rx_buf_base + g.rx_buf_size;

	return e < 0 ? 0 : (uint32_t)e;
}

/* The immediate replies of `ESC 02` / `ESC 05`. */
static void
usb_immediate_reply(uint8_t c)
{
	g.tx_buf[0] = c;
	g.tx_len = 1;
	reply_putc(g.term1);
	if (g.term1 != g.term2)
		reply_putc(g.term2);
	usb_reply_send();
}

/* ---- stubs ---- */

/* 0x07636: the real GP-GL `=t1,t2` handler. Unreferenced: `=` is a no-op in 2.30. */
void
cmd_term_unused(void)
{
	g.term1 = (uint8_t)rx_getc();
	g.term2 = (uint8_t)rx_getc();
	term_changed_hook(g.term1);
}

/* 0x0766e */
void
cmd_nop_T(void)
{
}

/*
 * 0x0cb3a: 1 if the parameter list ended (terminator, '/', ESC/FS, 0x80 or another
 * command letter is next), 0 if another number follows. Skips ',' and control
 * characters/space. The terminator itself is not consumed.
 */
int16_t
end_of_params(void)
{
	uint16_t c;

	for (;;) {
		c = rx_peek();
		if (is_terminator(c) != 0 || c == 0x80)
			return 1;
		c &= 0x7f;
		if (c > 0x2a && c < 0x3a) {
			/* + , - . / 0-9 */
			if (c == 0x2f)
				return 1;
			if (c != 0x2c)
				return 0;
		} else if (c == ESC || c == FS || c > 0x20) {
			return 1;
		}
		rx_getc();
	}
}

/* 0x0cbf2: the GP-GL command dispatcher. Never returns. */
void
gpgl_loop(void)
{
	uint8_t landscape = eeprom_read_byte(0x300037);	/* stored orientation (FN) */
	uint16_t w;
	uint8_t c;

	if (landscape != 0)
		set_orientation(landscape);
	input.gpgl_b358 = 0;
	input.gpgl_b3ae = 0;
	for (;;) {
		w = rx_getc();
		c = (uint8_t)w;
		if (c == ESC || c == FS) {
			/* escape pair inside the data stream */
			rx_getc();
			continue;
		}
		if (g.service_mode != 0 && c > 0x60 && c < 0x7b && gpgl_service(c))
			continue;
		g.last_cmd = (int16_t)(w & 0xff);
		while (c == 0x80)
			c = (uint8_t)rx_getc();	/* filler */
		if (c > 0x5f)
			set_error(1);
		if (cmd_class(c) < 0 || c == '#')
			continue;
		gpgl_command(c);
	}
}

/* 0x0d412: skip to the next command character. */
void
skip_command(void)
{
	uint16_t c;
	int16_t k;

	for (;;) {
		c = rx_peek();
		k = cmd_class((uint8_t)c);
		if (k >= 0 && k < 0x31)
			break;
		rx_getc();
	}
}

/* 0x0d448 */
void
hook_pen_param(void)
{
	hook_nop();
}

/* 0x0d458: used before `C` and `G`. */
void
hook_sync(void)
{
	hook_nop();
	wait_motion_done();
}

/*
 * 0x0d46c: "FP" + "GRFCC1" unlocks the lowercase service commands. A mismatch stops at
 * the first wrong character, which is consumed.
 */
void
cmd_FP(void)
{
	static const uint8_t key[] = "GRFCC1";
	uint16_t i;

	for (i = 0; i < sizeof key - 1; i++)
		if (rx_getc() != key[i])
			return;
	g.service_mode = 1;
}

/* 0x0f8ee: EP2 IN start event: enable the bulk IN interrupt (bit 16). */
void
usb_ep_in_start(void)
{
	wr32(USB_ISR, 0xfffdffffUL);
	io_bset8(USB_IER_B1, 0);
	usb_ier_sync();
}

/*
 * 0x0fb6c: decode the setup packet at 0xffb000. Returns the new usb_ep0_state
 * (1 = IN data stage, 2 = OUT / no data).
 */
int16_t
usb_std_request(void)
{
	uint8_t rt = input.usb_setup[0];
	uint8_t req = input.usb_setup[1];
	uint32_t len_at, ptr_at, i, buf, end, p;

	switch (rt & 0x60) {
	case 0x00:
		if (req == 6) {
			/* GET_DESCRIPTOR */
			switch (input.usb_setup[3]) {
			case 1:
				len_at = 0x29136;
				ptr_at = 0x29138;
				break;
			case 3:
				i = (uint32_t)input.usb_setup[2] * 6;
				len_at = 0x29142 + i;
				ptr_at = 0x29144 + i;
				break;
			default:
				len_at = 0x2913c;
				ptr_at = 0x2913e;
				break;
			}
			buf = rom_u32(ptr_at);
			end = buf + rom_u16(len_at);
			usb_ctl_reply(buf, end);
		} else if (req == 7) {
			/* SET_DESCRIPTOR: receive into 0xffb008, target the descriptor in ROM */
			g.usb_ctl_ptr = 0xffb008UL;
			g.usb_ctl_buf = 0xffb008UL;
			if (input.usb_setup[3] == 1) {
				len_at = 0x29136;
				ptr_at = 0x29138;
			} else {
				len_at = 0x2913c;
				ptr_at = 0x2913e;
			}
			p = rom_u32(ptr_at);
			input.usb_desc_ring[0] = p;
			input.usb_desc_ring[1] = p + rom_u16(len_at);
		}
		break;
	case 0x20:
		usb_class_request();
		break;
	case 0x40:
		usb_vendor_request();
		break;
	default:
		usb_stall();
		break;
	}
	g.usb_ep0_state = (rt & 0x80) == 0x80 ? 1 : 2;
	return g.usb_ep0_state;
}

/* 0x0fdf6: vendor request 0: `jog_keys = wValue` low byte (remote arrow keys). */
uint8_t
usb_vendor_request(void)
{
	uint8_t req = input.usb_setup[1];
	uint8_t v;

	if (req == 0) {
		v = input.usb_setup[2];
		g.jog_keys = v;
		return v;
	}
	return req;
}

/* 0x0fe12: printer class requests. */
void
usb_class_request(void)
{
	uint32_t p, end;

	switch (input.usb_setup[1]) {
	case 0:
		/* GET_DEVICE_ID: the ID with its 2-byte length prefix */
		p = input.ieee1284_ptr;
		end = p + input.ieee1284_len;
		usb_ctl_reply(p, end);
		break;
	case 1:
		/*
		 * GET_PORT_STATUS: 0x18 = selected, no error. The end bound uses the device
		 * ID (sic), so the reply runs on into whatever the ring wraps to.
		 */
		input.usb_port_status = 0x18;
		end = input.ieee1284_ptr + input.ieee1284_len;
		usb_ctl_reply(USB_PORT_STATUS_ADDR, end);
		break;
	case 2:
		/* SOFT_RESET */
		g.usb_ctl_buf = 0xffb008UL;
		g.usb_ctl_ptr = 0xffb008UL;
		g.usb_tx_remaining = 0;
		wr8(USB_EP0_CFG, 0x30);
		break;
	default:
		usb_stall();
		break;
	}
}

/* 0x0ffbc: empty hook called before many commands. */
void
hook_nop(void)
{
}

/* 0x0ffc8 */
void
hook_B(void)
{
}

/* 0x0ffd4 */
void
cmd_nop_DP_MP(void)
{
}

/* 0x0ffe6 */
void
cmd_nop_EP_OP(void)
{
}

/* 0x0fff8 */
void
cmd_nop_LP(void)
{
}

/* 0x10004 */
void
cmd_nop_RP(void)
{
}

/* 0x10010 */
void
cmd_nop_KP(void)
{
}

/* 0x10022 */
void
cmd_nop_RC(void)
{
}

/* 0x1002e */
void
cmd_nop_userpat(void)
{
}

/* 0x1003a */
void
cmd_nop_I(void)
{
}

/* 0x10046 */
void
cmd_nop_N(void)
{
}

/* 0x10052 */
void
cmd_nop_SA(void)
{
}

/* 0x1005e: follow-up of `F`/`FS`; empty, so a chart feed never moves. */
void
chart_feed_hook(void)
{
}

/* 0x1006a */
void
cmd_nop_hatch(void)
{
}

/* 0x10076 */
void
cmd_nop_A(void)
{
}

/* 0x10082 */
void
cmd_nop_dollar(void)
{
}

/* 0x1008e */
void
cmd_nop_SP(void)
{
}

/* 0x1009a */
void
cmd_nop_Q(void)
{
}

/* 0x100a6 */
void
cmd_nop_S(void)
{
}

/* 0x100b2 */
void
cmd_nop_R(void)
{
}

/* 0x100be */
void
cmd_nop_paren(void)
{
}

/* 0x100ca: empty. */
void
term_changed_hook(uint8_t t)
{
	(void)t;
}

/* 0x102d4: `"m[,a,b]`: error mask (low word of a 32-bit store at 0xffb282). */
void
cmd_error_mask(void)
{
	int32_t v = read_int();

	g.err_mask_long = v;
	g.error_mask = (int16_t)v;
	read_int();
	read_int();
}

/* 0x10308: error_status is never read by any command. */
void
set_error(uint16_t bits)
{
	uint16_t m = bits & (uint16_t)g.error_mask;

	if (m != 0)
		g.error_status |= (uint8_t)m;
}

/*
 * 0x11228: next byte, not consumed. Blocks; while waiting it finishes queued motion,
 * runs the demo if enabled, services the jog keys and eventually lifts the tool.
 */
uint16_t
rx_peek(void)
{
	uint16_t i;

	if (g.rx_count != 0)
		goto have_data;
	g.rx_starved = 1;
	for (i = 0; i < 100; i++) {
		delay_ticks(10);
		if (g.rx_count != 0)
			goto have_data;
	}
	/* idle: finish everything that is queued */
	hook_nop();
	motion_flush();
	pen_return_to_saved();
	motion_drain();
	wait_motion_done();
	g.reply_via_sci = 0;
	if (g.demo_mode != 0)
		demo_run();
	for (i = 0; i < 200; i++) {
		delay_ticks_jog(10);
		if (g.rx_count != 0)
			goto have_data;
	}
	if ((g.config_byte & 0x20) == 0)
		tool_set(0);	/* tool up */
	if (g.jog_keys == 0) {
		g.port600010_shadow = (int16_t)(g.port600010_shadow | 0x0c);
		wr16(PORT600010, (uint16_t)g.port600010_shadow);
	}
	idle_timer_reset();
	g.rx_starved = 1;
	while (g.rx_count == 0) {
		if (g.jog_keys == 0) {
			g.port600010_shadow = (int16_t)(g.port600010_shadow | 0x0c);
			wr16(PORT600010, (uint16_t)g.port600010_shadow);
		}
		delay_ticks_jog(1);
	}
have_data:
	g.rx_starved = 0;
	idle_timer_reset();
	return rx_byte(g.rx_rd_ptr);
}

/* 0x11368 */
uint16_t
rx_getc(void)
{
	uint16_t c = rx_peek();

	g.rx_count = g.rx_count - 1;
	g.rx_rd_ptr = g.rx_rd_ptr + 1;
	/*
	 * A pointer into ROM (the demo job, see demo_run) is an absolute address above
	 * the ring and never compares >= base + size in the original, so it never wraps.
	 */
	if (g.rx_rd_ptr < WORKBUF_SIZE && g.rx_rd_ptr >= rx_end())
		g.rx_rd_ptr = g.rx_buf_base;
	return c;
}

/* 0x113e4: waits for the previous reply to go out; `nfields` is ignored. */
void
reply_begin(int16_t nfields)
{
	(void)nfields;
	while (g.tx_busy != 0)
		delay_ticks(10);
	g.tx_buf[0] = 0;
	g.tx_len = 0;
}

/* 0x1141e: append to tx_buf, keeping it NUL-terminated. */
void
reply_putc(uint8_t c)
{
	uint32_t i = (uint16_t)g.tx_len;

	if (i < sizeof g.tx_buf)
		g.tx_buf[i] = c;
	g.tx_len = (int16_t)(g.tx_len + 1);
	if (i + 1 < sizeof g.tx_buf)
		g.tx_buf[i + 1] = 0;
}

/* 0x1145a: start sending tx_buf on USB bulk IN. */
void
usb_reply_send(void)
{
	g.usb_tx_offset = 0;
	g.usb_tx_remaining = g.tx_len;
	g.tx_busy = g.tx_len != 0;
	io_bset8(USB_IER_B1, 0);
	usb_ier_sync();
}

/* 0x114ba: send on the interface the last data came from. */
void
reply_send(void)
{
	uint8_t v;

	if (g.reply_via_sci == 0) {
		/* (interrupts masked around the enable) */
		g.usb_tx_offset = 0;
		g.usb_tx_remaining = g.tx_len;
		g.tx_busy = g.tx_len != 0;
		io_bset8(USB_IER_B1, 0);
		usb_ier_sync();
	} else {
		g.tx_busy = g.tx_len != 0;
		g.sci_tx_idx = 0;
		v = rd8(SCI0_SCR);
		wr8(SCI0_SCR, v | 0x84);	/* TIE | TEIE */
	}
}

/*
 * 0x11556: USB bulk OUT (EP1) data. Handles the immediate `ESC n` sequences; ESC and
 * its argument must be in the same packet.
 */
void
usb_bulk_out_rx(void)
{
	uint16_t n;
	uint8_t c;

	if ((uint32_t)g.rx_count > (uint32_t)g.rx_buf_size - 100) {
		/* buffer almost full: stop accepting, the host gets NAKed */
		io_bclr8(USB_IER_B1, 2);
		usb_ier_sync();
		return;
	}
	n = rd8(USB_EP1_OUT_CNT);
	while (n != 0) {
		c = rd8(USB_EP1_OUT_FIFO);
		if (c == ESC) {
			c = rd8(USB_EP1_OUT_FIFO);
			switch (c) {
			case 0x00:
				/* ESC 00 n: remote jog keys (active low) */
				idle_timer_reset2();
				g.jog_keys = rd8(USB_EP1_OUT_FIFO);
				n = (uint16_t)(n - 3);
				continue;
			case 0x01:
				/*
				 * enter the boot loader's update protocol (trapa #1, vector 9 is the
				 * loader's; in main.mot it is an empty rte and 0x01 is stored)
				 */
				io_bset8(USB_TRIG, 5);
#ifdef __H8300S__
				__asm__ volatile ("trapa #1");
#endif
				break;
			case 0x02:
				/* "1" = online, "0" = soft power off */
				usb_immediate_reply(g.usb_suspended == 0 ? '1' : '0');
				n = (uint16_t)(n - 2);
				continue;
			case 0x03:
				g.cancel_request = 1;
				n = (uint16_t)(n - 2);
				continue;
			case 0x04:
				n = (uint16_t)(n - 2);
				continue;
			case 0x05:
				/* "1" = busy / holding data, "0" = idle waiting for data */
				usb_immediate_reply(g.rx_starved == 0 ? '1' : '0');
				n = (uint16_t)(n - 2);
				continue;
			default:
				/* ESC x: ESC dropped, x stored. Bug: n is decremented only once. */
				break;
			}
		}
		if (g.usb_suspended == 0)
			rx_put(c);
		n = (uint16_t)(n - 1);
	}
	io_bset8(USB_TRIG, 5);	/* re-arm the OUT FIFO */
}

/* 0x11796: called every timer tick; re-enables bulk OUT once there is room again. */
void
usb_rx_flow_check(void)
{
	if ((g.usb_ier_shadow & 0x40000UL) == 0 &&
	    (uint32_t)g.rx_count < (uint32_t)g.rx_buf_size - 110 &&
	    g.rx_blocked == 0) {
		/* (interrupts masked around the enable) */
		io_bset8(USB_IER_B1, 2);
		usb_ier_sync();
	}
}

/* 0x1181c */
void
rx_flush(void)
{
	g.rx_count = 0;
	g.rx_wr_ptr = g.rx_buf_base;
	g.rx_rd_ptr = g.rx_buf_base;
}

/* 0x11852: rx_flush with interrupts masked (implicit in the cooperative model). */
void
rx_flush_masked(void)
{
	rx_flush();
}

/* 0x11882 */
void
rx_init(void)
{
	g.rx_blocked = 0;
	g.rx_count = 0;
	g.rx_buf_base = g.workbuf_ptrs[0];
	g.rx_buf_size = g.workbuf_sizes[0] - 4;
	g.rx_wr_ptr = g.rx_buf_base;
	g.rx_rd_ptr = g.rx_buf_base;
	g.tx_len = 0;
	g.tx_busy = 0;
	input.rx_b35d = 0;
	input.rx_b2f0 = 0;
}

/* 0x11902 */
int16_t
is_terminator(uint16_t c)
{
	return c == g.term1 || c == g.term2;
}

/* 0x11936: >= 0 for characters that start a command ('!'..'*', '/', ':'..'_'), else -1. */
int16_t
cmd_class(uint8_t c)
{
	int16_t k = c;

	if (k < 0x60) {
		if (k < 0x3a) {
			if (k == 0x2f)
				return 10;
			if (k < 0x2b && k > 0x20)
				return (int16_t)(k - 0x21);
			return -1;
		}
		return (int16_t)(k - 0x2f);
	}
	return -1;
}

/*
 * 0x1199e: 0..9 for a digit (consumed), -3 for '.' (consumed), -2 for a terminator or
 * command character, -1 for anything else (not consumed). NUL bytes are skipped.
 */
int16_t
read_digit(void)
{
	uint16_t c;

	for (;;) {
		c = rx_peek();
		if (c != 0)
			break;
		rx_getc();
	}
	if (c >= 0x30 && c <= 0x39) {
		rx_getc();
		return (int16_t)(c - 0x30);
	}
	if (is_terminator(c) != 0 || cmd_class((uint8_t)c) != -1)
		return D_END;
	if (c == 0x2e) {
		rx_getc();
		return D_POINT;
	}
	return D_JUNK;
}

/*
 * 0x11a36: `[junk/'-']* digits* ['.' d1 [d2 [digits*]]]`. The magnitude is limited to
 * 0x7fffff (+) / 0x800000 (-), overflow raises error 8. The fraction digits are left in
 * num_frac1/num_frac2 (unsigned).
 */
int32_t
read_number(void)
{
	bool neg = false;
	int32_t limit = 0x7fffff;
	int32_t acc;
	int16_t d, f;

	g.num_frac1 = 0;
	g.num_frac2 = 0;
	for (;;) {
		d = read_digit();
		if (d != D_JUNK)
			break;
		if (rx_getc() == 0x2d) {
			neg = true;
			limit = 0x800000;
		}
	}
	if (d < 0) {
		acc = 0;
	} else {
		acc = d;
		for (;;) {
			d = read_digit();
			if (d < 0)
				break;
			if (acc <= limit)
				acc = acc * 10 + d;
		}
	}
	if (d == D_POINT) {
		f = read_digit();
		if (f >= 0) {
			g.num_frac1 = f;
			f = read_digit();
			if (f >= 0) {
				g.num_frac2 = f;
				while (read_digit() >= 0)
					;
			}
		}
	}
	if (acc > limit) {
		set_error(8);
		acc = limit;
	}
	if (neg)
		acc = -acc;
	return acc;
}

/* 0x11b72: rounded half away from zero (note: "-0.5" gives +1). */
int32_t
read_int(void)
{
	int32_t v = read_number();

	if (g.num_frac1 >= 5)
		v = v < 0 ? v - 1 : v + 1;
	return v;
}

/*
 * 0x11bc6: coordinate in internal steps = value * steps_per_unit, the fraction rounded to
 * the step grid (note: "-0.x" loses the sign).
 */
int32_t
read_coord(void)
{
	int32_t v = read_number();
	int32_t fl;
	int16_t f, d, r;

	switch (g.steps_per_unit) {
	case 10:
		v = v * 10;
		f = (int16_t)(g.num_frac1 + (g.num_frac2 >= 5));
		break;
	case 5:
		v = v * 5;
		f = (int16_t)((int16_t)(g.num_frac1 + 1) / 2);
		break;
	case 2:
		v = v * 2;
		g.num_frac2 = g.num_frac1;
		d = g.num_frac2;
		if (d <= 7) {
			if (d <= 2)
				f = 0;
			else
				f = 1;
		} else {
			f = 2;
		}
		break;
	default:
		/* 20 */
		v = v * 20;
		d = g.num_frac2;
		if (d <= 7) {
			if (d > 2)
				r = 1;
			else
				r = 0;
		} else {
			r = 2;
		}
		f = (int16_t)(g.num_frac1 + g.num_frac1 + r);
		break;
	}
	fl = f;
	return v + (v < 0 ? -fl : fl);
}

/* 0x12264: step size from the persistent config bits 3..2. */
uint8_t
load_step_size(void)
{
	uint8_t s = rom_step_table[(g.config_byte >> 2) & 3];

	g.steps_per_unit = s;
	return s;
}

/* 0x131c0: both terminators are ETX; `=` is a no-op, so this is the only setter. */
void
init_terminators(void)
{
	g.term2 = 0x03;
	g.term1 = 0x03;
	term_changed_hook(g.term1);
}

/*
 * 0x13252: right-aligned decimal, at least `width` characters, space padded. Non-zero
 * values carry a sign character (' ' or '-'); zero is "0".
 */
void
reply_number(int16_t width, int32_t value)
{
	/*
	 * b[1..=10] is the original 10-cell buffer; b[0] is the stack cell below it (the loop
	 * counter), which receives the sign of a 10-digit number.
	 */
	int16_t b[11];
	int32_t p = 10;
	int32_t v = value;
	int32_t start, k, lim;
	int16_t sign, n;
	bool done;

	for (k = 0; k < 11; k++)
		b[k] = ' ';
	lim = 11 - (int32_t)width;
	if (v == 0) {
		b[10] = '0';
		start = lim < p ? lim : p;
	} else {
		if (v < 0) {
			v = -v;
			sign = '-';
		} else {
			sign = ' ';
		}
		done = false;
		for (n = 0; n < 10; n++) {
			b[p] = (int16_t)(v % 10 + 0x30);
			p--;
			v /= 10;
			if (v == 0) {
				b[p] = sign;
				done = true;
				break;
			}
		}
		if (done)
			start = lim < p ? lim : p;
		else
			start = 1;
	}
	/* TODO: width > 11 would read stack cells below the buffer in the original; clamped. */
	for (k = start < 0 ? 0 : start; k <= 10; k++)
		reply_putc((uint8_t)b[k]);
}

/* 0x133be */
void
reply_number_comma(int16_t width, int32_t value)
{
	reply_number(width, value);
	reply_putc(',');
}

/* 0x133ee: number, terminator(s), send. */
void
reply_number_end(int16_t width, int32_t value)
{
	reply_number(width, value);
	reply_putc(g.term1);
	if (g.term1 != g.term2)
		reply_putc(g.term2);
	reply_send();
}

/* 0x13ab2 */
void
read_point(int32_t *x, int32_t *y)
{
	*x = read_coord();
	*y = read_coord();
}

/* 0x17648: `x/steps_per_unit,y/steps_per_unit` (width 6, truncating division), ETX. */
void
reply_point(int16_t cmd, int32_t x, int32_t y)
{
	(void)cmd;
	reply_begin(2);
	reply_number_comma(6, div_l(x, g.steps_per_unit));
	reply_number_end(6, div_l(y, g.steps_per_unit));
}

/*
 * 0x1f458: SCI0 async mode (SMR 0x08: 8 bits, no parity, 2 stop bits; BRR 0x33),
 * receive interrupt on.
 */
void
sci0_init(void)
{
	io_bclr8(MSTPCRB, 7);	/* SCI0 module on */
	g.reply_via_sci = 0;
	input.sci_alt_input = 0;
	g.sci_esc_state = 0;
	wr8(SCI0_SCR, 0);
	wr8(SCI0_SMR, 0x08);
	wr8(SCI0_SCMR, 0xf2);
	wr8(SCI0_EXT, 0);
	wr8(SCI0_BRR, 0x33);
	delay_ticks(2);
	wr8(SCI0_SCR, 0x70);	/* RIE | TE | RE */
}

/* 0x1f4a4: SCI0 receive. Only `ESC 00 n` (jog) and `ESC 02` (cancel) are understood. */
void
sci0_rxi_isr(void)
{
	uint8_t c;

	if (input.sci_alt_input != 0) {
		nop_1f62c();
		return;
	}
	c = rd8(SCI0_RDR);
	io_bclr8(SCI0_SSR, 6);	/* clear RDRF */
	switch (g.sci_esc_state) {
	case 0:
		if (c == ESC) {
			g.sci_esc_state = 1;
		} else {
			g.reply_via_sci = 1;
			rx_put(c);
		}
		break;
	case 1:
		if (c == 0x00) {
			g.sci_esc_state++;
		} else if (c == 0x02) {
			/* ESC 02: cancel (USB uses ESC 03) */
			g.cancel_request = 1;
			g.sci_esc_state = 0;
		}
		/* any other byte: swallowed, state stays 1 (firmware bug) */
		break;
	default:
		g.jog_keys = c;
		g.sci_esc_state = 0;
		break;
	}
}

/* 0x1f592: SCI0 receive error: remember and clear ORER/FER/PER. */
void
sci0_eri_isr(void)
{
	uint8_t s = rd8(SCI0_SSR);
	uint8_t v;

	if ((s & 0x38) != 0) {
		input.sci_error = s & 0x38;
		v = rd8(SCI0_SSR);
		wr8(SCI0_SSR, v & 0xc7);
	}
}

/* 0x1f5c6: SCI0 transmit data empty: next byte of tx_buf. */
void
sci0_txi_isr(void)
{
	uint16_t i;

	if (input.sci_alt_input != 0) {
		nop_1f638();
		return;
	}
	i = (uint16_t)g.sci_tx_idx;
	g.sci_tx_idx = (int16_t)(uint16_t)(i + 1);
	wr8(SCI0_TDR, i < sizeof g.tx_buf ? g.tx_buf[i] : 0);
	io_bclr8(SCI0_SSR, 7);	/* clear TDRE */
	if ((uint16_t)g.sci_tx_idx >= (uint16_t)g.tx_len) {
		g.tx_busy = 0;
		io_bclr8(SCI0_SCR, 7);	/* TIE off */
	}
}

/* 0x1f61c: SCI0 transmit end: TEIE off. */
void
sci0_tei_isr(void)
{
	io_bclr8(SCI0_SCR, 2);
}

/* 0x1f66c */
void
usb_tx_idle(void)
{
	uint8_t v;

	g.usb_tx_remaining = 0;
	io_bclr8(USB_IER_B1, 1);
	usb_ier_sync();
	v = rd8(USB_CTRL0);
	wr8(USB_CTRL0, v | 0x1c);
	io_bclr8(MSTPCRB, 0);
}

/*
 * 0x220b2: USB interrupt (vector 104). Dispatches through the event table at ROM 0x290d2
 * on `status & usb_ier_shadow`.
 */
void
usb_isr(void)
{
	uint32_t raw = rd32(USB_ISR);
	uint16_t i = (uint8_t)(raw >> 24) == 0 ? 4 : 0;
	uint32_t st = raw & g.usb_ier_shadow;
	const struct usb_event *e;

	for (;;) {
		if (usb_events[i].ep == 0xff)
			return;
		if ((st & usb_events[i].mask) != 0)
			break;
		i++;
	}
	/* control endpoint in the OUT state: the next entry handles the event */
	if (ep_u16(usb_events[i].ep, 2) == 0 && g.usb_ep0_state == 2)
		i++;
	e = &usb_events[i];
	usb_dispatch(e->handler, st, e->ep, e->ep2);
}

/*
 * 0x223f4: USB bus reset. The first one after power-up only re-enables the interrupt;
 * later ones reprogram the endpoint configuration.
 */
void
usb_bus_reset_handler(void)
{
	uint16_t i;

	if (g.usb_cfg_pending == 1) {
		wr8(USB_ISR_B3, 0x7f);
		g.usb_cfg_pending = 0;
		if ((rd32(USB_ISR) & 2) == 2 && (rd32(USB_ISR) & 1) != 1) {
			wr8(USB_EP0_CFG, 0x36);
			io_bset8(PORT_FFFF02, 6);
			io_bclr8(USB_CTRL0, 0);
		}
		io_bset8(USB_IER_B3, 0);
		usb_ier_sync();
	} else {
		io_bclr8(USB_CTRL0, 1);
		wr8(USB_ISR_B3, 0x7f);
		for (i = 0; i < sizeof usb_ep_cfg_init; i++)
			wr8(USB_EP_CFG + i, usb_ep_cfg_init[i]);
		wr32(USB_IER, 0x8f060081UL);
		wr8(USB_C00082, 0);
		io_bset8(USB_C00089, 7);
		io_bclr8(USB_IER_B1, 1);	/* IER = 0x8f040081 */
		usb_ier_sync();
		wr32(USB_C000C8, 0);
	}
}

/* 0x2288c */
void
usb_suspend_handler(void)
{
	wr8(USB_ISR, 0x7f);
	wr8(USB_EP0_CFG, 0x36);
	wr16(USB_C00088, 0x80);
}

/* 0x228c0: resume; also releases the remote jog keys. */
void
usb_resume_handler(void)
{
	uint32_t s;

	wr8(USB_ISR_B3, 0xfe);
	s = rd32(USB_ISR);
	if ((s & 2) == 2) {
		wr8(USB_EP0_CFG, 0x36);
		io_bset8(PORT_FFFF02, 6);
		io_bclr8(USB_CTRL0, 0);
	} else {
		io_bset8(USB_CTRL0, 0);
		io_bclr8(PORT_FFFF02, 6);
	}
	g.jog_keys = 0;
}

/* Signed long division as `__divmodsi4` (truncating). */
/* TODO: the original's result for a zero divisor is not known; 0 is returned. */
static int32_t
div_l(int32_t a, int32_t b)
{
	if (b == 0)
		return 0;
	if (b == -1)
		return -a;	/* wrapping_div: INT32_MIN / -1 traps on a host */
	return a / b;
}
