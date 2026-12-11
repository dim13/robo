/*
 * Graphtec CC100 (Craft ROBO) firmware 2.30 in C, translated from the Rust port in
 * ../firmware, which was recreated from the decompilation in ../docs/cc100.
 *
 * Every firmware function keeps its original name; its ROM address is in the comment above it.
 * Integer widths follow the original compiler: int is 16 bits on the plotter, so the code uses
 * the fixed-width types throughout.
 */
#ifndef CC100_H
#define CC100_H

#include <stdbool.h>
#include <stdint.h>

#include "hal.h"
#include "rom.h"
#include "state.h"
#include "proto.h"

/* RAM 0xFFC800..0xFFE000: 6 KiB pool split by workbuf_init (receive buffer first). */
extern uint8_t workbuf[WORKBUF_SIZE];

/* Reset state: every subsystem at its default, .data applied (Cc100::new). */
void cc100_init(void);
/* Defaults of each subsystem's state (the Rust Default impls). */
void globals_default(void);
/* Apply .data (init_data.bin, copied to 0xFFC230 by _INITSCT) to the globals. */
void globals_init_data(void);
void control_state_default(void);
void cutoff_state_default(void);
void device_state_default(void);
void dump_state_default(void);
void eeprom_state_default(void);
void font_state_default(void);
void input_state_default(void);
void math_state_default(void);
void motion_state_default(void);
void pipeline_state_default(void);
void plot_state_default(void);
void power_state_default(void);
void regmark_state_default(void);
void service_state_default(void);

/* Round half away from zero to int32_t, as the firmware's double-to-long helper does. */
int32_t dround(double v);

#endif
