/*
 * Startup, main, tick timer, delays, thermal model, power key, power off (boot.c, subsys_F.c).
 *
 * Interrupt model. The firmware runs the H8S in interrupt control mode 2 (SYSCR = 0x21): the
 * mask is EXR I2..I0, and the priorities programmed by hw_init_bus_ports (IPRx at
 * 0xFFFEC0..0xFFFECC) are: TPU X/Y timers 7, USB 6, SCI0 3, TMR0 tick 2, power key (IRQ2) 1.
 * The code sets EXR explicitly (ldc rN,exr) around critical sections and, importantly, sets it
 * to 0 inside handlers that never return (the power key ISR runs gpgl_loop from interrupt
 * context). imask_set (hal.h) is that write.
 */
#include <string.h>

#include "cc100.h"

/* Return address of `jsr main` in reset (0x400), recorded by save_return_addr. */
#define RESET_RET_ADDR	0x412UL
/*
 * SP seen by record_stack_ptr when called from main (reset SP 0xFFEFB0, push er6,
 * jsr main, push er6, jsr).
 */
#define MAIN_STACK_PTR	0xffefa0UL

struct power_state power;

void
power_state_default(void)
{
	memset(&power, 0, sizeof power);
}

static void
port_bset(uint32_t addr, uint8_t mask)
{
	uint8_t v = rd8(addr);

	wr8(addr, (uint8_t)(v | mask));
}

static void
port_bclr(uint32_t addr, uint8_t mask)
{
	uint8_t v = rd8(addr);

	wr8(addr, (uint8_t)(v & ~mask));
}

/*
 * 0x238ec _INITSCT: clear BSS 0xFFB048..0xFFC230 and copy .data to 0xFFC230.
 * The 6 KiB work buffer at 0xFFC800 is outside both and is kept.
 */
static void
initsct(void)
{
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

/*
 * 0x13940 main: hardware init, startup sequence, then gpgl_loop forever.
 *
 * main itself ends in power_off(0): the plotter boots into the soft-off state and spins
 * there. The power key interrupt (power_key_isr) powers up and enters gpgl_loop through
 * warm_restart / enter_gpgl, from interrupt context.
 */
_Noreturn void
fw_main(void)
{
	/* orc #0x80,ccr: no effect on masking in interrupt control mode 2 */
	power.boot_caller_ret = RESET_RET_ADDR;	/* 0x1f644 save_return_addr */
	hw_init_bus_ports(0);
	initsct();				/* 0x238ec _INITSCT */
	/* 0x1f660: empty */
	g.boot_stack_ptr = MAIN_STACK_PTR;	/* 0x1f656 record_stack_ptr */
	tick_timer_init();
	eeprom_check_format();
	workbuf_init();
	rx_init();
	usb_tx_idle();
	sci0_init();
	g.usb_suspended = 0;	/* really: soft power-off flag */
	g.motion_test_mode = 0;
	/* andc #0x7f,ccr; EXR = 0: all interrupts enabled */
	imask_set(0);
	g.cur_pen = 1;
	motion_init();
	settings_apply();
	solenoid_init();
	pen_reset();
	select_pen_params();
	sensor_init();
	if ((rd8(PORT_JUMPERS) & 0x3c) != 0)
		factory_test_select();
	power_off(0);	/* boot into soft-off; the power key starts gpgl_loop */
	/* main returned: reset executes `sleep` */
	for (;;)
		idle();
}

/* 0x0739c: system, bus, interrupt-priority and port set-up. */
void
hw_init_bus_ports(int16_t keep_port)
{
	wr8(0xfffde6, 0x00);	/* SCKCR */
	wr8(0xfffdec, 0x03);	/* LPWRCR */
	wr8(0xfffde5, 0x21);	/* SYSCR: interrupt control mode 2, RAM enabled */
	wr8(0xfffde4, 0xd8);	/* SBYCR */
	wr8(0xfffde8, 0xff);	/* MSTPCRA..C: all modules stopped */
	wr8(0xfffde9, 0xff);
	wr8(0xfffdea, 0xff);
	wr8(0xfffed0, 0x40);	/* bus width / wait state control */
	wr8(0xfffed1, 0x41);
	wr8(0xfffed2, 0x00);
	wr8(0xfffed3, 0x00);
	wr8(0xfffed4, 0x00);
	wr8(0xfffed5, 0x08);
	wr8(0xfffdeb, 0x0a);	/* PFCR */
	wr8(0xfffe30, 0xee);	/* port data direction registers */
	wr8(0xfffe32, 0x41);
	wr8(0xfffe46, 0x00);
	wr8(0xfffe36, 0x14);
	wr8(0xfffe39, 0x0c);
	wr8(0xfffe47, 0x00);
	wr8(0xfffe3b, 0xff);
	wr8(0xfffe3e, 0x06);
	wr8(0xfffe3f, 0x1e);
	/* IPRA..IPRM interrupt priorities: IRQ2 (key) 1, TPU X/Y 7, TMR0 2, SCI0 3, USB 6 */
	wr8(0xfffec0, 0x00);
	wr8(0xfffec1, 0x10);
	wr8(0xfffec2, 0x00);
	wr8(0xfffec3, 0x00);
	wr8(0xfffec4, 0x00);
	wr8(0xfffec5, 0x07);
	wr8(0xfffec6, 0x70);
	wr8(0xfffec8, 0x20);
	wr8(0xfffec9, 0x03);
	wr8(0xfffeca, 0x00);
	wr8(0xfffecc, 0x60);
	wr8(0xfffe12, 0x10);	/* ISCRH/ISCRL: IRQ sense control */
	wr8(0xfffe13, 0x00);
	wr8(ISR, 0x00);
	/* IER: IRQ2 (power key) enabled, unless an external loader keeps it off */
	wr8(IER, keep_port == 0 ? 4 : 0);
	port_bclr(PORT_FF02, 0x40);
}

/* 0x12a2e: TMR0 = phi/64, clear on compare A, CMIA interrupt, TCORA = 250 -> 1 kHz. */
void
tick_timer_init(void)
{
	power.idle_ticks = 0;
	power.idle_minutes = 0;
	power.thermal_ticks = 0;
	power.blink_ticks = 0;
	g.heat_y = 0;
	g.heat_x = 0;
	power.heat_solenoid = 0;
	port_bclr(MSTPCRA, 0x10);	/* start TMR0/1 */
	wr8(TMR0_TCORA, 0xfa);
	wr8(TMR0_TCR, 0x4a);
	wr8(TMR0_TCSR, 0);
}

/* 0x12a88 */
void
idle_timer_reset(void)
{
	imask_set(2);
	power.idle_ticks = 0;
	power.idle_minutes = 0;
	imask_set(0);
}

/* 0x12ab4 */
void
idle_timer_reset2(void)
{
	power.idle_ticks = 0;
	power.idle_minutes = 0;
}

/* One heat integrator step for a motor current selector (0 = full current .. 3 = standby). */
static int32_t
heat_step(int32_t acc, uint16_t sel)
{
	switch (sel) {
	case 0:
		acc = acc + 4;
		break;
	case 1:
		acc = acc + 2;
		break;
	case 2:
		if (acc < 0x93a9L)
			acc = acc + 2;
		else
			acc = acc - 2;
		break;
	default:
		if (acc < 0x93a9L)
			acc = acc - 4;
		else
			acc = acc - 6;
		break;
	}
	if (acc < 0)
		return 0;
	return acc;
}

/* 0x12b18: thermal model, run every 101 ticks from the tick ISR. */
void
thermal_protect(void)
{
	uint16_t shadow;
	int16_t delta;

	if (g.motion_test_mode != 0)
		return;
	shadow = (uint16_t)g.port600010_shadow;
	g.heat_x = heat_step(g.heat_x, (uint16_t)((shadow >> 2) & 3));
	if (g.heat_x > 54000L)
		power_off(1);
	shadow = (uint16_t)g.port600010_shadow;
	g.heat_y = heat_step(g.heat_y, (uint16_t)(shadow & 3));
	if (g.heat_y > 54000L)
		power_off(1);
	/* solenoid: (D/A - 180) / 10 per step, at least -2 */
	delta = (int16_t)(((int16_t)rd8(DA_SOLENOID) - 0xb4) / 10);
	if (delta < -2)
		delta = -2;
	power.heat_solenoid = power.heat_solenoid + (int32_t)delta;
	if (power.heat_solenoid < 0)
		power.heat_solenoid = 0;
	if (power.heat_solenoid > 0xa8c0L)
		power_off(1);
}

/* 0x12d7a: TMR0 compare-match A interrupt (vector 64), 1 ms. */
void
timer_tick_isr(void)
{
	uint16_t t;

	port_bclr(TMR0_TCSR, 0x40);	/* clear CMFA */
	if (g.delay_counter != 0)
		g.delay_counter = (int16_t)(g.delay_counter - 1);
	if (power.jog_delay != 0)
		power.jog_delay = (int16_t)(power.jog_delay - 1);
	t = power.idle_ticks;
	power.idle_ticks = (uint16_t)(t + 1);
	if (t > 60000U) {
		power.idle_ticks = 0;
		power.idle_minutes = (uint16_t)(power.idle_minutes + 1);
		if (power.idle_minutes >= power.idle_limit) {
			/* power save: all motor windings off */
			g.port600010_shadow = 0xf;
			wr16(LATCH_CURRENT, (uint16_t)g.port600010_shadow);
		}
	}
	power.thermal_ticks = (uint16_t)(power.thermal_ticks + 1);
	if (power.thermal_ticks > 100) {
		power.thermal_ticks = 0;
		thermal_protect();
	}
	power.blink_ticks = (uint16_t)(power.blink_ticks + 1);
	if (power.blink_ticks > 500) {
		power.blink_ticks = 0;
		if (g.usb_suspended == 0) {
			if (g.rx_count == 0) {
				port_bclr(PORT_LED, 0x08);	/* steady on */
			} else {
				uint8_t v = rd8(PORT_LED);

				/* blink while data is pending */
				wr8(PORT_LED, (uint8_t)(v ^ 0x08));
			}
		}
	}
	usb_rx_flow_check();
}

/* 0x12e66: wait `ticks` ms; the tick ISR counts delay_counter down. */
void
delay_ticks(int16_t ticks)
{
	g.delay_counter = ticks;
	while (g.delay_counter != 0)
		idle();
}

/* 0x12e88: like delay_ticks, but serves remote jog requests meanwhile. */
void
delay_ticks_jog(int16_t ticks)
{
	power.jog_delay = ticks;
	while (power.jog_delay != 0) {
		if (g.jog_keys != 0) {
			jog_with_keys();
			power.jog_delay = 5;
		}
		idle();
	}
}

/*
 * 0x12ec0: enter the soft-off state; `error != 0` is the overheat shutdown (LED double
 * flash forever). Returns only if already off; otherwise spins until the power key ISR
 * takes over.
 */
void
power_off(int16_t error)
{
	if (g.usb_suspended != 0)
		return;
	imask_set(7);
	g.usb_suspended = 1;
	g.pending_up = 0;
	g.deferred_valid = 0;
	g.overcut_pending = 0;
	power_down_hw();
	port_bset(USB_CTRL, 0x01);	/* soft-disconnect from the bus */
	port_bclr(PORT_FF02, 0x40);
	port_bset(MSTPCRB, 0x80);
	port_bset(MSTPCRB, 0x01);	/* USB block stopped */
	imask_set(0);	/* the power key (IRQ2) can now interrupt */
	if (error != 0) {
		for (;;) {
			port_bclr(PORT_LED, 0x08);
			spin_delay(100);
			port_bset(PORT_LED, 0x08);
			spin_delay(100);
			port_bclr(PORT_LED, 0x08);
			spin_delay(100);
			port_bset(PORT_LED, 0x08);
			spin_delay(1000);
		}
	}
	for (;;)
		idle();	/* wait for power_key_isr */
}

/* 0x12f64 */
void
power_down_hw(void)
{
	g.port600010_shadow = 0xf;
	wr16(LATCH_CURRENT, (uint16_t)g.port600010_shadow);
	wr8(DA_SOLENOID, 0);
	port_bset(PORT_FF0E, 0x04);
	port_bset(PORT_LED, 0x08);	/* LED off */
	port_bclr(PORT_FF06, 0x10);
	wr8(TPU_X_FF24, 0x40);
	wr8(TPU_Y_FF34, 0x40);
	port_bclr(TPU_TSTR, 0x06);	/* stop both axis timers */
	wr16(TPU_X_TCNT, 0);
	wr16(TPU_Y_TCNT, 0);
}

/* 0x12fb8 */
int16_t
power_up_hw(void)
{
	g.port600010_shadow = 10;	/* both motors at standby current */
	wr16(LATCH_CURRENT, (uint16_t)g.port600010_shadow);
	port_bclr(PORT_FF0E, 0x04);
	port_bclr(PORT_LED, 0x08);	/* LED on */
	power.idle_ticks = 0;
	power.idle_minutes = 0;
	return 0;
}

/*
 * Sample the key 100 times, one spin_delay(1) apart. True if it read pressed (bit 0 low)
 * at least once.
 */
static bool
key_chunk_held(void)
{
	bool held = false;
	uint16_t i;

	for (i = 0; i < 100; i++) {
		if ((rd8(PORT_KEY) & 1) == 0)
			held = true;
		spin_delay(1);
	}
	return held;
}

/*
 * 0x12ff2: power key interrupt (IRQ2, vector 18). Never returns: it either powers off
 * (spinning in power_off) or powers up and enters gpgl_loop via warm_restart.
 */
void
power_key_isr(void)
{
	int16_t chunks = 0;

	/* Accepted at EXR level 1 (IRQ2 priority 1): every other source still preempts it. */
	imask_set(1);
	port_bclr(ISR, 0x04);	/* clear the IRQ2 request flag */
	if (g.usb_suspended == 0) {
		/* on -> off: wait until the key has been released for a whole chunk */
		spin_delay(100);
		wr8(IER, 0);
		while (key_chunk_held())
			;
		wr8(IER, 4);
		power_off(0);
	} else {
		/* off -> on: count how long the key is held (chunks of 100 samples, max 51) */
		wr8(IER, 0);
		for (;;) {
			bool held = key_chunk_held();

			chunks = (int16_t)(chunks + 1);
			if (chunks > 0x33)
				chunks = 0x33;
			if (!held)
				break;
		}
		wr8(IER, 4);
		workbuf_init();
		g.usb_tx_remaining = 0;
		power_up_hw();
		g.usb_suspended = 0;
		/* USB power-up, the same sequence as in boot_wait_key */
		port_bclr(USB_IER + 3, 0x01);
		g.usb_ier_shadow = rd32(USB_IER) | 10;
		g.usb_cfg_pending = 1;
		imask_set(6);
		port_bclr(MSTPCRB, 0x01);	/* USB block running */
		wr8(USB_REG86, 0x36);
		imask_set(1);
		if (chunks > 0x32) {
			/* long press: home and run the ROM demo */
			home_carriage();
			demo_run();
		}
		warm_restart();
	}
}

/*
 * 0x13164: busy delay of `n` x ~2 ms (spin_nop runs 1000 iterations of ~32 states at
 * 16 MHz).
 */
void
spin_delay(int16_t n)
{
	for (;;) {
		int16_t c = n;

		n = (int16_t)(n - 1);
		if (c == 0)
			break;
		spin_nop();
	}
}

/*
 * 0x1318a: calibrated busy loop. The original takes the iteration count (always 1000 from
 * spin_delay) and spins on inc/dec pairs, about 2 ms. On a host it is one idle.
 */
void
spin_nop(void)
{
#ifdef __H8300S__
	/* 0x1318a, called with 1000: five inc/dec pairs per iteration */
	uint16_t n = 1000, t;

	__asm__ volatile (
		"bra	2f\n"
		"1:\tinc.w	#1,%0\n\tdec.w	#1,%0\n\tinc.w	#1,%0\n\tdec.w	#1,%0\n"
		"\tinc.w	#1,%0\n\tdec.w	#1,%0\n\tinc.w	#1,%0\n\tdec.w	#1,%0\n"
		"\tinc.w	#1,%0\n\tdec.w	#1,%0\n\tinc.w	#1,%1\n"
		"2:\tmov.w	%0,%1\n\tdec.w	#1,%0\n\tmov.w	%1,%1\n\tbne	1b"
		: "+r" (n), "=&r" (t));
	idle();
#else
	idle();
#endif
}

/* 0x137c4 */
void
enter_gpgl(void)
{
	g.service_mode = 0;
	g.rx_starved = 0;
	home_carriage();
	load_cutter_offset();
	gpgl_loop();	/* never returns */
}

/*
 * 0x137ec: alternative application entry (only via the entry table at 0x4000, entry 10).
 * Waits for the key, does the full init, homes, then runs the demo (key pressed during the
 * second second) or the endless motion test.
 */
void
boot_wait_key(void)
{
	power.boot_caller_ret = RESET_RET_ADDR;	/* TODO: caller unknown (a boot loader) */
	hw_init_bus_ports(1);
	wr8(PORT_LED, 0);
	initsct();
	g.boot_stack_ptr = MAIN_STACK_PTR;	/* TODO: SP depends on the unknown caller */
	tick_timer_init();
	eeprom_check_format();

	/* wait until the key has read released for 100 consecutive ticks */
	power.boot_key_ticks = 0;
	while (power.boot_key_ticks < 100) {
		delay_ticks(1);
		if ((rd8(PORT_KEY) & 1) == 0)
			power.boot_key_ticks = 0;	/* pressed: restart the count */
		else
			power.boot_key_ticks = (int16_t)(power.boot_key_ticks + 1);
	}
	/* then watch it for 1 s */
	power.boot_key_seen = 0;
	power.boot_key_ticks = 0;
	while (power.boot_key_ticks < 1000) {
		delay_ticks(1);
		if ((rd8(PORT_KEY) & 1) == 0)
			power.boot_key_seen = 1;
		power.boot_key_ticks = (int16_t)(power.boot_key_ticks + 1);
	}

	wr8(IER, 4);
	workbuf_init();
	rx_init();
	g.usb_tx_remaining = 0;
	port_bclr(USB_IER + 3, 0x01);
	g.usb_ier_shadow = rd32(USB_IER) | 10;
	g.usb_cfg_pending = 1;
	port_bclr(MSTPCRB, 0x01);
	wr8(USB_REG86, 0x36);
	sci0_init();
	g.usb_suspended = 0;
	g.motion_test_mode = 0;
	imask_set(0);
	motion_init();
	settings_apply();
	solenoid_init();
	pen_reset();
	select_pen_params();
	sensor_init();
	home_carriage();
	if (power.boot_key_seen != 0)
		demo_run();	/* self test + ROM GP-GL job */
	else
		test_motion_loop();	/* endless */
}

/* 0x139ce: software part of init, then enter_gpgl. */
void
warm_restart(void)
{
	/*
	 * 0x1f644 save_return_addr / 0x1f656 record_stack_ptr: the real values depend on the
	 * interrupt nesting (SP is not modelled); the values recorded by main are kept.
	 */
	sci0_init();
	g.reply_via_sci = 0;
	/*
	 * andc #0x7f,ccr; EXR = 0 (twice): from here on everything preempts, even when called
	 * from the power key ISR, which never returns.
	 */
	imask_set(0);
	imask_set(0);
	imask_set(6);
	rx_init();
	imask_set(0);
	motion_init();
	settings_apply();
	solenoid_init();
	pen_reset();
	select_pen_params();
	sensor_init();
	enter_gpgl();
}
