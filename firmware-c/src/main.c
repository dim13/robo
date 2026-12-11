/*
 * Startup, entry table and interrupt dispatch (firmware/src/lib.rs).
 *
 * The boot loader at 0x0000..0x3FFF owns the vectors. Its interrupt wrappers save ER0, ER1 and
 * ER6 and call through the table at 0x4000 with jsr, so every handler here saves the remaining
 * registers itself (saveall) and returns with rts. See ../docs/cc100/notes/update.md.
 */
#include <string.h>

#include "cc100.h"

void
cc100_init(void)
{
	memset(workbuf, 0, sizeof workbuf);
	globals_default();
	globals_init_data();
	control_state_default();
	cutoff_state_default();
	device_state_default();
	dump_state_default();
	eeprom_state_default();
	font_state_default();
	input_state_default();
	math_state_default();
	motion_state_default();
	pipeline_state_default();
	plot_state_default();
	power_state_default();
	regmark_state_default();
	service_state_default();
}

void
interrupt(enum irq irq)
{
	switch (irq) {
	case IRQ_KEY:
		power_key_isr();
		break;
	case IRQ_TIMER_X:
		timer_x_isr();
		break;
	case IRQ_TIMER_Y:
		timer_y_isr();
		break;
	case IRQ_TICK:
		timer_tick_isr();
		break;
	case IRQ_SCI_ERI:
		sci0_eri_isr();
		break;
	case IRQ_SCI_RXI:
		sci0_rxi_isr();
		break;
	case IRQ_SCI_TXI:
		sci0_txi_isr();
		break;
	case IRQ_SCI_TEI:
		sci0_tei_isr();
		break;
	case IRQ_USB:
		usb_isr();
		break;
	default:
		break;
	}
}

int32_t
dround(double v)
{
	if (v < 0.0)
		return (int32_t)(v - 0.5);
	return (int32_t)(v + 0.5);
}

#ifdef __H8300S__

/* Defined by h8s.ld, which sees them with the leading underscore of H8 C symbols. */
extern uint8_t sdata[], edata[], sbss[], ebss[];
extern const uint8_t sidata[];

/* C runtime: the loader neither copies .data nor clears .bss. */
static void
crt_init(void)
{
	memcpy(sdata, sidata, (size_t)(edata - sdata));
	memset(sbss, 0, (size_t)(ebss - sbss));
	cc100_init();
}

/* Entry 0: called by the loader with SP just below 0xFFEFB0 and interrupts masked. */
static void __attribute__((noreturn))
start(void)
{
	crt_init();
	fw_main();
}

/* Entry 10: alternative application entry (see boot_wait_key). */
static void
start_key(void)
{
	crt_init();
	boot_wait_key();
}

#define ENTRY(name, fn) \
	static void __attribute__((saveall)) name(void) { fn(); }
ENTRY(entry_timer_x, timer_x_isr)
ENTRY(entry_timer_y, timer_y_isr)
ENTRY(entry_usb, usb_isr)
ENTRY(entry_key, power_key_isr)
ENTRY(entry_tick, timer_tick_isr)
ENTRY(entry_sci_eri, sci0_eri_isr)
ENTRY(entry_sci_rxi, sci0_rxi_isr)
ENTRY(entry_sci_txi, sci0_txi_isr)
ENTRY(entry_sci_tei, sci0_tei_isr)
#undef ENTRY

/* The table at 0x4000. Entries 0..2 must not read 0xFFFFFFFF, or the loader stays in update mode. */
void (*const entry_table[11])(void) __attribute__((section(".entry"), used)) = {
	start,
	entry_timer_x,
	entry_timer_y,
	entry_usb,
	entry_key,
	entry_tick,
	entry_sci_eri,
	entry_sci_rxi,
	entry_sci_txi,
	entry_sci_tei,
	start_key,
};

#else

static bool in_irq;

void
idle(void)
{
	int irq;

	if (in_irq)
		return;
	while ((irq = hal_poll_irq()) != IRQ_NONE) {
		in_irq = true;
		interrupt((enum irq)irq);
		in_irq = false;
	}
}

void
imask_set(uint8_t level)
{
	in_irq = level >= 2;
}

#endif
