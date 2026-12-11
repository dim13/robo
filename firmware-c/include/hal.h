/*
 * Register bus, interrupt mask and idle hook (firmware/src/hal.rs, lib.rs).
 *
 * The firmware reaches its peripherals at their original addresses. On the plotter that is a
 * volatile access, interrupts are real, and idle() is only a compiler barrier: every busy-wait
 * calls it, so variables that interrupt handlers change are read again. On a host the bus is
 * provided by a simulator (hal_* below) and interrupts are delivered cooperatively by idle(),
 * as in the Rust port.
 */
#ifndef CC100_HAL_H
#define CC100_HAL_H

#include <stdint.h>

/* Interrupt sources, in the order of the entry table at 0x4000 (see main.c). */
enum irq {
	IRQ_TIMER_X,	/* vec 40, TPU channel X TGIA (timer_x_isr) */
	IRQ_TIMER_Y,	/* vec 44, TPU channel Y TGIA (timer_y_isr) */
	IRQ_USB,	/* vec 104, USB function controller (usb_isr) */
	IRQ_KEY,	/* vec 18, IRQ2: power / panel key (power_key_isr) */
	IRQ_TICK,	/* vec 64, TMR0 CMIA0, 1 ms system tick (timer_tick_isr) */
	IRQ_SCI_ERI,	/* vec 80, SCI0 receive error (sci0_eri_isr) */
	IRQ_SCI_RXI,	/* vec 81, SCI0 receive data full (sci0_rxi_isr) */
	IRQ_SCI_TXI,	/* vec 82, SCI0 transmit data empty (sci0_txi_isr) */
	IRQ_SCI_TEI,	/* vec 83, SCI0 transmit end (sci0_tei_isr) */
	IRQ_NONE = -1,
};

#ifdef __H8300S__

static inline uint8_t rd8(uint32_t a) { return *(volatile uint8_t *)a; }
static inline uint16_t rd16(uint32_t a) { return *(volatile uint16_t *)a; }
static inline uint32_t rd32(uint32_t a) { return *(volatile uint32_t *)a; }
static inline void wr8(uint32_t a, uint8_t v) { *(volatile uint8_t *)a = v; }
static inline void wr16(uint32_t a, uint16_t v) { *(volatile uint16_t *)a = v; }
static inline void wr32(uint32_t a, uint32_t v) { *(volatile uint32_t *)a = v; }

#define idle()		__asm__ volatile ("" ::: "memory")
/* ldc #n,exr: interrupt mask level n (interrupt control mode 2). n must be a literal. */
#define imask_set(n)	__asm__ volatile ("ldc #" #n ",exr" ::: "memory")

#else

/* Provided by the host simulator. Multi-byte accesses are big-endian. */
uint8_t hal_read8(uint32_t addr);
uint16_t hal_read16(uint32_t addr);
uint32_t hal_read32(uint32_t addr);
void hal_write8(uint32_t addr, uint8_t v);
void hal_write16(uint32_t addr, uint16_t v);
void hal_write32(uint32_t addr, uint32_t v);
/* The next pending interrupt, or IRQ_NONE. */
int hal_poll_irq(void);

#define rd8	hal_read8
#define rd16	hal_read16
#define rd32	hal_read32
#define wr8	hal_write8
#define wr16	hal_write16
#define wr32	hal_write32

/* Deliver pending interrupts; handlers run with further interrupts masked. */
void idle(void);
/* Level 2 and above masks everything that matters, see power.rs imask_set. */
void imask_set(uint8_t level);

#endif

/* Run one interrupt handler. */
void interrupt(enum irq irq);

#endif
