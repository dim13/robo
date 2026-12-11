/* Generated from the Rust port (firmware/src); maintained by hand from here on. */
#ifndef CC100_STATE_H
#define CC100_STATE_H

#include <stdbool.h>
#include <stdint.h>

typedef struct { int32_t x, y; } pt_t;

#define WORKBUF_SIZE (0x1800)
#define WORKBUF_ADDR (0xffc800)
#define FS (0x1c)
#define ESC (0x1b)
#define ETX (0x03)
#define DEMO_JOB_ADDR (0xdb9a)
#define DEMO_JOB_END (0xf096)
#define DUMP_REPLY_N (18)
#define PORT_UWIRE (0xffff00)
#define PORT_UWIRE_DO (0xffffb0)
#define EEPROM_BASE (0x300000)
#define USB_SETUP_LEN (0x48)
#define SPEED_RAMP_LONGS (96)
#define PATTERN_WORDS (21)
#define PORT_KEY (0xffffbe)
#define PORT_LED (0xffff09)
#define PORT_JUMPERS (0xffffb2)
#define PORT_FF06 (0xffff06)
#define PORT_FF0E (0xffff0e)
#define PORT_FF02 (0xffff02)
#define IER (0xfffe14)
#define ISR (0xfffe15)
#define MSTPCRA (0xfffde8)
#define MSTPCRB (0xfffde9)
#define TMR0_TCR (0xffff68)
#define TMR0_TCSR (0xffff6a)
#define TMR0_TCORA (0xffff6c)
#define DA_SOLENOID (0xfffdac)
#define LATCH_CURRENT (0x600010)
#define USB_CTRL (0xc00080)
#define USB_IER (0xc000c4)
#define USB_REG86 (0xc00086)
#define TPU_X_FF24 (0xffff24)
#define TPU_X_TCNT (0xffff26)
#define TPU_Y_FF34 (0xffff34)
#define TPU_Y_TCNT (0xffff36)
#define TPU_TSTR (0xfffeb0)
#define RING_LEN (110)

/* input.rs: the rings the USB driver copies through. */
enum ring { RING_CTL, RING_SETUP };

/* pipeline.rs: a transform stage of the double-precision chain. */
typedef void (*xform_fn)(double *x, double *y);

/* Shared RAM (Globals). */
struct globals {
	double rm_yx; /* 0xffb06a */
	double rm_xx; /* 0xffb072 */
	double rm_yy; /* 0xffb07a */
	double rm_xy; /* 0xffb082 */
	double rm_sx; /* 0xffb092 */
	double rm_sy; /* 0xffb09a */
	uint8_t regmark_active; /* 0xffb0aa */
	uint8_t rm_scale_on; /* 0xffb0ab */
	uint32_t workbuf_ptrs[7]; /* 0xffb0e8 6 KiB pool at 0xffc800 */
	int32_t workbuf_sizes[6]; /* 0xffb104 */
	int16_t rot_enabled; /* 0xffb120 */
	int16_t cut_force; /* 0xffb122 */
	uint8_t dump_term1; /* 0xffb16e */
	uint8_t dump_term2; /* 0xffb16f */
	int32_t dump_x; /* 0xffb170 */
	int32_t dump_y; /* 0xffb174 */
	uint8_t dump_active; /* 0xffb178 */
	int32_t font_width; /* 0xffb184 */
	int32_t font_height; /* 0xffb188 */
	int32_t font_line_pitch; /* 0xffb18c */
	int32_t font_char_pitch; /* 0xffb190 */
	int16_t font_id; /* 0xffb1a0 */
	int16_t last_cmd; /* 0xffb22c */
	uint8_t service_mode; /* 0xffb22e lowercase commands enabled (FPGRFCC1) */
	double distcorr_x; /* 0xffb24a */
	double distcorr_y; /* 0xffb252 */
	int16_t steps_per_unit; /* 0xffb262 20/10/5/2 steps per user unit */
	int32_t err_mask_long; /* 0xffb282 */
	int16_t error_mask; /* 0xffb284 low word of the long stored by '"' */
	uint8_t error_status; /* 0xffb286 write-only, never reported */
	int32_t cutoff_radius; /* 0xffb288 */
	int32_t cutoff_min_angle; /* 0xffb28c */
	int32_t cutoff_angle_prev; /* 0xffb290 */
	int32_t cutoff_angle; /* 0xffb294 */
	int32_t cutoff_tip_x; /* 0xffb2a8 */
	int32_t cutoff_tip_y; /* 0xffb2ac */
	int32_t seg_merge_dist; /* 0xffb2b2 */
	int16_t overcut_len; /* 0xffb2ba */
	uint8_t fk_flag; /* 0xffb2bc */
	uint8_t cutoff_mode; /* 0xffb2bd */
	uint8_t pen_params_dirty; /* 0xffb2be */
	uint8_t overcut_pending; /* 0xffb2bf */
	uint8_t blade_init_active; /* 0xffb2c2 */
	uint32_t rx_buf_base; /* 0xffb2d6 = 0xffc800 */
	int32_t rx_buf_size; /* 0xffb2da */
	uint32_t rx_wr_ptr; /* 0xffb2de written by the ISRs */
	uint32_t rx_rd_ptr; /* 0xffb2e2 parser */
	int32_t rx_count; /* 0xffb2e6 */
	int16_t tx_len; /* 0xffb2ea */
	int16_t usb_tx_remaining; /* 0xffb2ec */
	int16_t usb_tx_offset; /* 0xffb2ee */
	uint8_t tx_buf[64]; /* 0xffb2f3 reply buffer */
	uint8_t tx_busy; /* 0xffb357 */
	uint8_t term1; /* 0xffb359 always ETX */
	uint8_t term2; /* 0xffb35a always ETX */
	uint8_t rx_starved; /* 0xffb35e 1 while the parser waits for data */
	int16_t num_frac1; /* 0xffb360 */
	int16_t num_frac2; /* 0xffb362 */
	uint8_t config_byte; /* 0xffb368 persistent config bits */
	double distcorr_inv_x; /* 0xffb36a */
	double distcorr_inv_y; /* 0xffb372 */
	int16_t delay_counter; /* 0xffb37c decremented by timer_tick_isr */
	uint8_t usb_suspended; /* 0xffb397 really the soft power-off flag */
	int32_t line_pitch_arg; /* 0xffb39c */
	int16_t line_type_arg; /* 0xffb3a0 */
	int16_t axis_type; /* 0xffb3a2 */
	int32_t chart_feed_len; /* 0xffb3aa */
	uint8_t track_enhance_off; /* 0xffb3af */
	int32_t feed_total; /* 0xffb3b0 */
	int32_t motor_y_bias; /* 0xffb3b4 */
	uint8_t media_mode; /* 0xffb3b8 */
	uint8_t ur_set; /* 0xffb3b9 */
	uint8_t landscape; /* 0xffb400 */
	int16_t cur_pen; /* 0xffb414 */
	int16_t pen_speed[8]; /* 0xffb416 */
	int16_t pen_force[8]; /* 0xffb436 */
	int16_t pen_cutter_offset[8]; /* 0xffb446 */
	int16_t pen_cutter_q[8]; /* 0xffb456 */
	int32_t pen_blade_rot[8]; /* 0xffb466 */
	int16_t pen_FE[8]; /* 0xffb486 */
	int16_t pen_FF_a[8]; /* 0xffb496 */
	int16_t pen_FF_b[8]; /* 0xffb4a6 */
	uint8_t media_type; /* 0xffb4c8 */
	int32_t factor_p; /* 0xffb4d4 */
	int32_t factor_q; /* 0xffb4d8 */
	int32_t factor_r; /* 0xffb4dc */
	int32_t offset_x; /* 0xffb4e0 */
	int32_t offset_y; /* 0xffb4e4 */
	int32_t origin_x; /* 0xffb4e8 */
	int32_t origin_y; /* 0xffb4ec */
	int32_t regmark_off_x; /* 0xffb4f0 */
	int32_t regmark_off_y; /* 0xffb4f4 */
	int32_t orient_off_x; /* 0xffb4f8 */
	int32_t orient_off_y; /* 0xffb4fc */
	int32_t rot_cx; /* 0xffb504 */
	int32_t rot_cy; /* 0xffb508 */
	int32_t page_length; /* 0xffb50c */
	int32_t page_width; /* 0xffb510 */
	int32_t mach_xmin; /* 0xffb524 */
	int32_t mach_ymin; /* 0xffb528 */
	int32_t mach_xmax; /* 0xffb52c */
	int32_t mach_ymax; /* 0xffb530 */
	int32_t mach_last_x; /* 0xffb534 */
	int32_t mach_last_y; /* 0xffb538 */
	int32_t dev_x; /* 0xffb53c */
	int32_t dev_y; /* 0xffb540 */
	int32_t clip_xmin; /* 0xffb554 */
	int32_t clip_ymin; /* 0xffb558 */
	int32_t clip_xmax; /* 0xffb55c */
	int32_t clip_ymax; /* 0xffb560 */
	int32_t win_ll_x; /* 0xffb564 */
	int32_t win_ll_y; /* 0xffb568 */
	int32_t win_ur_x; /* 0xffb56c */
	int32_t win_ur_y; /* 0xffb570 */
	int32_t cur_x; /* 0xffb584 */
	int32_t cur_y; /* 0xffb588 */
	int16_t factor_unity; /* 0xffb5a4 */
	float rot_sin; /* 0xffb5b2 */
	float rot_cos; /* 0xffb5b6 */
	int16_t orient_flags; /* 0xffb5c6 */
	int16_t mach_last_outcode; /* 0xffb5c8 */
	int16_t cur_outcode; /* 0xffb5ca */
	int16_t port600010_shadow; /* 0xffb5de */
	int32_t plan_pos_x; /* 0xffb5e0 */
	int32_t plan_pos_y; /* 0xffb5e4 */
	int16_t jog_speed_x; /* 0xffb5f0 */
	int16_t jog_speed_y; /* 0xffb5f2 */
	int32_t last_target_x; /* 0xffb600 */
	int32_t last_target_y; /* 0xffb604 */
	int32_t last_target_x_bl; /* 0xffb608 */
	uint8_t jog_dir_x; /* 0xffbbd6 */
	uint8_t jog_dir_y; /* 0xffbbd7 */
	int32_t rm_area_xmin; /* 0xffbc20 */
	int32_t rm_area_ymin; /* 0xffbc24 */
	int32_t rm_area_xmax; /* 0xffbc28 */
	int32_t rm_area_ymax; /* 0xffbc2c */
	int32_t rm_last_x; /* 0xffbc30 */
	int32_t rm_last_y; /* 0xffbc34 */
	int16_t rm_last_outcode; /* 0xffbc38 */
	int32_t feed_min_x; /* 0xffbc3a */
	int32_t motor_target_x; /* 0xffbc3e */
	int32_t motor_target_y; /* 0xffbc42 */
	int16_t tool_state; /* 0xffbc46 */
	int32_t pending_up_x; /* 0xffbc4a */
	int32_t pending_up_y; /* 0xffbc4e */
	int32_t deferred_x; /* 0xffbc54 */
	int32_t deferred_y; /* 0xffbc58 */
	int16_t deferred_pen; /* 0xffbc64 */
	int16_t tool_force_applied; /* 0xffbc66 */
	uint8_t pending_up; /* 0xffbc68 */
	int32_t line_pitch; /* 0xffbc72 */
	int16_t line_type; /* 0xffbc84 */
	int16_t user_lt_n; /* 0xffbc86 */
	int32_t user_lt_a; /* 0xffbc8a */
	int32_t user_lt_b; /* 0xffbc8e */
	int32_t user_lt_c; /* 0xffbc92 */
	int32_t travel_max_x; /* 0xffbefa */
	int32_t travel_max_y; /* 0xffbefe */
	int16_t sci_tx_idx; /* 0xffbf0c */
	uint8_t reply_via_sci; /* 0xffbf0f last data came from RS-232 */
	uint8_t sci_esc_state; /* 0xffbf11 */
	int16_t motor_busy_x; /* 0xffbf14 */
	int32_t motor_pos_x; /* 0xffbf26 */
	int16_t motor_busy_y; /* 0xffbf58 */
	int32_t motor_pos_y; /* 0xffbf6a */
	int16_t regmark_cfg; /* 0xffc100 */
	int16_t sensor_scan_speed; /* 0xffc11a */
	int32_t scan_off_x; /* 0xffc11c */
	int32_t scan_off_y; /* 0xffc120 */
	int16_t sensor_gain_x; /* 0xffc124 */
	int16_t sensor_gain_y; /* 0xffc126 */
	int16_t sensor_baseline; /* 0xffc128 */
	uint8_t regmark_scan_mode; /* 0xffc222 */
	uint8_t regmark_length; /* 0xffc223 */
	uint8_t regmark_width; /* 0xffc224 */
	uint8_t regmark_result; /* 0xffc225 */
	uint8_t cancel_request; /* 0xffc226 ESC 03 (USB) / ESC 02 (SCI) */
	int16_t sensor_trace_len; /* 0xffc228 */
	int16_t sensor_trace_rd; /* 0xffc22a */
	int16_t sensor_threshold; /* 0xffc22c */
	int16_t libc_errno; /* 0xffc22e */
	uint8_t demo_mode; /* 0xffc2da */
	uint8_t usb_cfg_pending; /* 0xffc2ee */
	int32_t home_off_x; /* 0xffc394 */
	int32_t home_off_y; /* 0xffc398 */
	uint8_t deferred_valid; /* 0xffc422 */
	uint8_t jog_keys; /* 0xffc424 ESC 00 n, active-low arrow bits */
	uint32_t usb_ier_shadow; /* 0xffc426 */
	int16_t usb_ep0_state; /* 0xffc43e */
	uint32_t usb_ctl_ptr; /* 0xffc4a2 */
	uint32_t usb_ctl_buf; /* 0xffc4a6 */
	uint32_t usb_ctl_end; /* 0xffc4ae */
	int16_t sensor_trace; /* 0xffcf00 */
	int32_t move_last_x; /* 0xffb264 last position handed to `queue_segment` */
	int32_t move_last_y; /* 0xffb268 */
	int16_t kana_enabled; /* 0xffb26c selects ROM line pattern set B; kana switch of dump mode */
	int32_t tool_off_x; /* 0xffb298 cutter lead vector / tool offset (blade tip -> tool axis) */
	int32_t tool_off_y; /* 0xffb29c */
	int16_t last_queued_pen; /* 0xffb2b6 pen of the last segment given to `queue_segment` */
	uint8_t motor_hold_off; /* 0xffb2c1 1 while a multi-step swivel is queued: motor hold current off */
	uint8_t rx_blocked; /* 0xffb2f2 USB receive blocked during a solenoid kick */
	int32_t heat_x; /* 0xffb38a motor heat integrator X (`thermal_protect`) */
	int32_t heat_y; /* 0xffb38e motor heat integrator Y */
	uint8_t motion_test_mode; /* 0xffb396 motion test mode: suppresses the thermal model (service `l`/`m`/`q`, factory test) */
	uint8_t page_set; /* 0xffb3ba set by `FO`: clip x > mach_xmax */
	int32_t regmark_feed_origin; /* 0xffb3fc margin between mark 1 and the new feed origin */
	int16_t pen_tab_b426[8]; /* 0xffb426 per-pen table, set to 1 by `pen_tables_init` */
	int16_t cur_tool; /* 0xffb4b8 pen selected by `select_pen` */
	int16_t force_da_value; /* 0xffb4ba solenoid D/A value used when lowering the tool */
	int16_t force_level; /* 0xffb4bc */
	int32_t dev_pos_x; /* 0xffb54c current position in device logical coordinates */
	int32_t dev_pos_y; /* 0xffb550 */
	int32_t hw_max_x; /* 0xffb574 orientation mirror extents */
	int32_t hw_max_y; /* 0xffb578 */
	int32_t clip_prev_x; /* 0xffb58c copy of `cur_x/y` made by `sync_user_pos`; start of the next clip-polygon segment */
	int32_t clip_prev_y; /* 0xffb590 */
	int16_t linetype_hold; /* 0xffb5a8 cleared by `plot_state_reset`, read by `plot_linetype` */
	int16_t jog_run_x; /* 0xffb5f4 jog step state X */
	int16_t jog_run_y; /* 0xffb5f6 jog step state Y */
	int32_t jog_period_left_x; /* 0xffb5f8 remaining jog timer period X */
	int32_t jog_period_left_y; /* 0xffb5fc remaining jog timer period Y */
	int16_t jog_ramp_idx_x; /* 0xffb622 jog speed-ramp index X */
	int16_t jog_ramp_idx_y; /* 0xffb624 jog speed-ramp index Y */
	uint32_t boot_stack_ptr; /* 0xffbf9c SP recorded at start-up, reported by service `y` */
	int16_t force_table[4]; /* 0xffc37c solenoid force per level (`.data`, levels 1..3 from EEPROM) */
};
extern struct globals g;

/* control.rs State */
struct control_state {
	char unused;
};
extern struct control_state control;

/* cutoff.rs State */
struct cutoff_state {
	int32_t vec_x; /* 0xffb2a0 / 0xffb2a4: working vector of the swivel (back-off point, then rotated lead). */
	int32_t vec_y;
	int16_t cut_force_da; /* 0xffb2b0: D/A force used while cutting (force_level_value of the pen's `cutter_q`). */
	int16_t backoff_len; /* 0xffb2b8: back-off distance before a lifted swivel (FF a × 20). */
	uint8_t swivel_in_place; /* 0xffb2c0: 1 when the blade swivels in place (FE mode 2 with the tool down). */
};
extern struct cutoff_state cutoff;

/* device.rs State */
struct device_state {
	char unused;
};
extern struct device_state device;

/* dump.rs State */
struct dump_state {
	uint8_t dump_text[4]; /* 0xffb179 text of the byte being printed (NUL-terminated) */
	uint32_t dump_reply_tab[DUMP_REPLY_N]; /* 0xffc230 canned reply pointers (ROM addresses, from `.data`) */
};
extern struct dump_state dump;

/* eeprom.rs State */
struct eeprom_state {
	uint8_t config_low; /* 0xffb369: low byte of the 16-bit config word at 0xFFB368 (the high byte is `Globals::config_byte`). */
	int32_t ffb500; /* 0xffb500: set to 1000000 by `load_config_word`, not read anywhere in 2.30. */
};
extern struct eeprom_state eeprom;

struct font_params {
	int16_t id; /* +0 font id */
	int32_t sx; /* +2 x unit (width/14, or width/8 for ids < 1000) */
	int32_t sy; /* +6 y unit (height/14) */
	int16_t slant; /* +10 slant (1/256) */
	int16_t cos; /* +12 rotation cosine (2.14) */
	int16_t sin; /* +14 rotation sine (2.14) */
};

struct font_ctx {
	int16_t x; /* +0 current point x (1/256 cell) */
	int16_t y; /* +2 current point y */
	int16_t step; /* +4 minimum arc step */
	int16_t r; /* +6 radius; non-zero while an arc is in progress */
	int16_t a; /* +8 current angle (128 = full turn) */
	int16_t end; /* +10 final angle */
	int16_t cx; /* +12 arc centre x */
	int16_t cy; /* +14 arc centre y */
	int16_t da; /* +16 signed angle step */
	int16_t mag; /* +18 step magnitude */
};

/* font.rs State */
struct font_state {
	int32_t char_offset; /* 0xffb194 offset perpendicular to the advance (used by `font_setup_matrix`) */
	int16_t rot_cos; /* 0xffb198 rotation cosine, 2.14 */
	int16_t rot_sin; /* 0xffb19a rotation sine, 2.14 */
	int16_t arc_step; /* 0xffb19c default arc step */
	int16_t slant; /* 0xffb19e slant (1/256) */
	uint16_t mode; /* 0xffb1a2 font mode word (`font_map_code`) */
	int16_t metrics[4]; /* 0xffb1a4 metrics of the current glyph (4 signed bytes widened) */
	int16_t metrics_flag; /* 0xffb1ac metrics selector flag (`font_metrics_a`/`_b`) */
	int32_t org_x; /* 0xffb1ae character origin x (cur_x at `font_begin`) */
	int32_t org_y; /* 0xffb1b2 character origin y */
	int32_t adv_x; /* 0xffb1b6 advance vector x (`font_setup_matrix`) */
	int32_t adv_y; /* 0xffb1ba advance vector y */
	int16_t pen; /* 0xffb1be pen flag: 0 = next point is a move, 0xffff = draw */
	int16_t glyph_org; /* 0xffb1c0 glyph origin subtracted from every point (0 or 0x400) */
	int32_t base_x; /* 0xffb1c2 base x of the glyph being interpreted */
	int32_t base_y; /* 0xffb1c6 base y */
	int16_t w1ca; /* 0xffb1ca cleared by `font_begin` */
	int16_t w1cc; /* 0xffb1cc cleared by `font_begin`, accumulates metric widths (c2b8 fonts) */
	int16_t step; /* 0xffb1ce current minimum arc step */
	int16_t step_default; /* 0xffb1d0 arc step for codes other than '0' */
	int16_t code_or; /* 0xffb1d2 OR-ed into every character code (never set in 2.30) */
	int16_t sp; /* 0xffb1d4 call stack depth */
	uint32_t stack[5]; /* 0xffb1d6 call stack (FONT offsets), 5 slots up to 0xffb1ea */
	double m_xy; /* 0xffb1ea glyph x → plot y */
	double m_xx; /* 0xffb1f2 glyph x → plot x */
	double m_yy; /* 0xffb1fa glyph y → plot y */
	double m_yx; /* 0xffb202 glyph y → plot x */
	struct font_params base; /* 0xffb20a parameters set by `font_begin` */
	struct font_params cur; /* 0xffb21a working parameters (scaled by EF, restored by FF) */
	uint32_t tab_c278[8]; /* 0xffc278 glyph table, font id ≥ 1000 (ROM addresses, from `.data`) */
	uint32_t tab_c298[8]; /* 0xffc298 glyph table, font id 1120 */
	uint32_t tab_c2b8[8]; /* 0xffc2b8 glyph table, font id < 1000 */
	struct font_ctx ctx; /* `font_interp` locals (stack frame, not RAM globals) */
	int16_t slot; /* `font_interp` local: index of the current stack slot (plStack_26) */
	uint8_t op; /* register operand: the opcode byte (r1l) for `font_op_arc` */
	int16_t arc_start; /* register operands of `font_arc_step`: start angle (r0) and span byte (e0) */
	int16_t arc_span;
	int16_t pt[2]; /* out-parameter of `font_read_xy` / `font_op_helper3` */
};
extern struct font_state font;

/* input.rs State */
struct input_state {
	uint8_t usb_setup[USB_SETUP_LEN]; /* 0xffb000: USB setup packet (8 bytes) and control data buffer (0xffb008..0xffb047). */
	uint32_t usb_ctl_base; /* 0xffc4aa: wrap base of the control ring {usb_ctl_ptr, usb_ctl_buf, this, usb_ctl_end}. */
	uint32_t usb_setup_ring[4]; /* 0xffc4b2: setup packet ring {write, limit, base, last}. */
	uint32_t usb_desc_ring[2]; /* 0xffc4c2: SET_DESCRIPTOR target {ptr, end} (points into ROM; writes are lost). */
	uint16_t ieee1284_len; /* 0xffc2dc: length of the IEEE 1284 device ID reply. */
	uint32_t ieee1284_ptr; /* 0xffc2de: address of the IEEE 1284 device ID (length prefix included). */
	uint8_t usb_port_status; /* 0xffc2e2: GET_PORT_STATUS reply byte. */
	int16_t rx_b2f0; /* 0xffb2f0: cleared by `rx_init`, otherwise unused. */
	uint8_t rx_b35d; /* 0xffb35d: cleared by `rx_init`, otherwise unused. */
	uint8_t sci_alt_input; /* 0xffbf0e: SCI0 alternative input path selected (never set). */
	uint8_t sci_error; /* 0xffbf10: last SCI0 receive error bits (ORER/FER/PER). */
	uint8_t gpgl_b358; /* 0xffb358: cleared on entry to `gpgl_loop`. */
	uint8_t gpgl_b3ae; /* 0xffb3ae: cleared on entry to `gpgl_loop`. */
	uint8_t svc_p_state; /* 0xffc2d8: service command `p` toggle. */
};
extern struct input_state input;

/* math.rs State */
struct math_state {
	uint32_t workbuf_end4; /* 0xffb11c `workbuf_end4`: end of region 2 minus 4 (offset into `workbuf`). Shared with the users of region 2. */
};
extern struct math_state math;

struct da_step {
	int16_t ticks;
	uint8_t pad;
	uint8_t da;
};

struct seg_axis {
	int16_t state; /* +0x00: 0 none, 1 ramped, 4 constant speed */
	int16_t dir; /* +0x02: +1 / -1 */
	int16_t reserved; /* +0x04 */
	int16_t ramp_steps; /* +0x06: axis ramp counts */
	int32_t start_period; /* +0x18: first period */
	int32_t ramp_rate; /* +0x1c: path ramp index per axis count, 10-bit fraction */
	int32_t cruise_steps; /* +0x20 */
	int32_t time; /* +0x24: total cruise time */
	int32_t top; /* +0x28: ramp time at the top of the axis ramp */
};

struct segment {
	struct seg_axis ax[2];
	int16_t junction_idx; /* +0x10: ramp index kept at the start junction */
	int16_t ramp_idx; /* +0x12 */
	int32_t duration; /* +0x14: timer counts */
	uint8_t force; /* +0x40: D/A value for the segment, 0 = unchanged */
};

struct blend {
	int16_t state[2]; /* +0x00 / +0x06: axis state for the shortened start */
	int16_t accel[2]; /* +0x02 / +0x08: remaining acceleration counts */
	int16_t prev_decel[2]; /* +0x04 / +0x0a: remaining deceleration counts of the previous segment */
	int32_t steps[2]; /* +0x0c / +0x1c */
	int32_t period[2]; /* +0x10 / +0x20 */
	int32_t time[2]; /* +0x14 / +0x24 */
	int32_t prev_time[2]; /* +0x18 / +0x28 */
	int32_t t_cur; /* +0x2c */
	int32_t t_prev; /* +0x30 */
};

struct axis {
	int16_t dir; /* +0x04 */
	uint32_t tgra; /* +0x06: TGRA address */
	uint32_t tsr; /* +0x0a: TSR address */
	uint32_t tier; /* +0x0e: TIER address */
	int16_t reserved; /* +0x12 */
	int32_t period_left; /* +0x18: timer counts still to wait */
	int32_t t_prev; /* +0x1c: ramp time at the previous count */
	int32_t accel_left; /* +0x20 */
	int32_t ramp_pos; /* +0x24: path ramp index, 10-bit fraction */
	int32_t ramp_rate; /* +0x28 */
	int32_t decel_left; /* +0x2c */
	int32_t cruise_left; /* +0x30 */
	int32_t cruise_frac; /* +0x34: fractional period, 16-bit */
	int32_t cruise_period; /* +0x38 */
	int32_t frac_acc; /* +0x3c: starts at 0x8000 */
	uint32_t latch; /* +0x40: phase latch address */
};

struct jog_axis {
	int16_t v;
	int16_t last_dir;
	int32_t pos;
	int32_t min;
	int32_t max;
};

/* motion.rs State */
struct motion_state {
	int16_t da_last_force; /* 0xffb124 last segment D/A value (read by service `z`) */
	int16_t da_last_level; /* 0xffb126 force level at the last segment (read by service `z`) */
	int16_t flush_inhibit; /* 0xffb26e never written by the firmware: pen helpers flush the deferred segment while 0 */
	int16_t solenoid_press_settle; /* 0xffb408 */
	int16_t solenoid_prelift_delay; /* 0xffb40a */
	int16_t solenoid_lift_settle; /* 0xffb40c */
	int16_t solenoid_level; /* 0xffb40e */
	uint8_t solenoid_down; /* 0xffb410 */
	uint8_t solenoid_ffb411; /* 0xffb411 set to 100 by solenoid_init, otherwise unused */
	int8_t press_profile_sel; /* 0xffb412 press profile, EEPROM 0x2c (service g7) */
	int32_t ffb5e8; /* 0xffb5e8 cleared by motion_init, otherwise unused */
	int32_t ffb5ec; /* 0xffb5ec cleared by motion_init, otherwise unused */
	int32_t ramp_steps; /* 0xffb60c */
	int32_t ramp_time; /* 0xffb610 */
	int32_t max_subseg_len; /* 0xffb614 */
	int16_t last_dir_tenths; /* 0xffb61c */
	int16_t backlash_cur; /* 0xffb61e */
	int16_t backlash_x; /* 0xffb620 X backlash, EEPROM 0x2a */
	int16_t start_speed; /* 0xffb626 */
	int32_t ramp_steps_down; /* 0xffb628 */
	int32_t ramp_time_down; /* 0xffb62c */
	int32_t max_subseg_down; /* 0xffb630 */
	int32_t ramp_steps_up; /* 0xffb634 */
	int32_t ramp_time_up; /* 0xffb638 */
	int32_t max_subseg_up; /* 0xffb63c */
	int32_t speed_ramp[SPEED_RAMP_LONGS]; /* 0xffb640 pairs (time, period×256), flat as in the firmware */
	int32_t seg_head; /* 0xffb7d0 */
	int32_t seg_tail; /* 0xffb7d4 */
	int16_t speed_down; /* 0xffb7d8 */
	int16_t speed_up; /* 0xffb7da */
	int16_t accel; /* 0xffb7dc */
	int16_t speed_cur; /* 0xffb7de */
	int16_t speed_start; /* 0xffb7e0 */
	struct segment seg_ring[8]; /* 0xffb7e2 */
	struct blend seg_blend[8]; /* 0xffb9f2 */
	int16_t corner_ramp_idx[32]; /* 0xffbb92 */
	int16_t motion_loading; /* 0xffbbd2 */
	int16_t motion_pen_state; /* 0xffbbd4 */
	int8_t dir_force_trim[72]; /* 0xffbbd8 from ROM 0x28fd2 */
	int16_t jog_v; /* 0xffbf02 jog_axis_ramp: signed speed */
	int16_t jog_a; /* 0xffbf04 jog_axis_ramp: |speed| */
	int16_t jog_q; /* 0xffbf06 jog_axis_ramp: |speed| / 5 */
	int32_t jog_pred; /* 0xffbf08 jog_axis_ramp: predicted position */
	struct axis axis[2]; /* 0xffbf12 / 0xffbf56 */
	int16_t ffbf9a; /* 0xffbf9a cleared by motion_init, otherwise unused */
	struct da_step press_profiles[2][3][5]; /* 0xffc2f0 [profile][level][step], .data */
	struct da_step lift_profile[5]; /* 0xffc368 .data */
	int8_t media_force_pct[14]; /* 0xffc385 per media type, .data */
	int32_t ramp_steps_max; /* 0xffc39e .data */
	uint16_t step_phase_table[32]; /* 0xffc3a2 half-step phase patterns, .data */
	int16_t corner_speed_tab[32]; /* 0xffc3e2 corner speed per 1.6° of turn, .data */
};
extern struct motion_state motion;

/* pipeline.rs State */
struct pipeline_state {
	double distcorr_skew; /* 0xffb25a: distance-correction skew factor (cosine of the axis angle error). */
	int32_t move_last2_x; /* 0xffb270 / 0xffb274: second copy of the same position (write-only here). */
	int32_t move_last2_y;
	int32_t pre_offset_x; /* 0xffb27a / 0xffb27e: position after origin offsets, before the device transform. */
	int32_t pre_offset_y;
	int32_t page_ext_x; /* 0xffb514 / 0xffb518: page extent (page_length/width, swapped in landscape). *Shared* with `cmd_FJ` (device). */
	int32_t page_ext_y;
	int32_t area_ext_x; /* 0xffb51c / 0xffb520: plotting area extent. *Shared* with `cmd_FJ` (device). */
	int32_t area_ext_y;
	int32_t orient_pos_x; /* 0xffb544 / 0xffb548: device position after the orientation offset, before the landscape swap. *Shared* with `cmd_FJ` (device). */
	int32_t orient_pos_y;
	int32_t win_origin_x; /* 0xffb57c / 0xffb580: window origin. */
	int32_t win_origin_y;
	int32_t origin_reset_a; /* 0xffb5cc / 0xffb5d0: cleared by `origin_reset`. */
	int32_t origin_reset_b;
	int32_t saved_area_x; /* 0xffb5d4 / 0xffb5d8: area extent saved by `origin_reset`. */
	int32_t saved_area_y;
	uint8_t neg_pen; /* 0xffbc52: 1 when the last queued segment had a negative pen value. */
	int32_t merge_ref_x; /* 0xffbc5c / 0xffbc60: reference point for short-move merging. */
	int32_t merge_ref_y;
	int32_t origin2_x; /* 0xffc2e4 / 0xffc2e8: second origin term (only ever its `.data` value). */
	int32_t origin2_y;
};
extern struct pipeline_state pipeline;

struct arc {
	int32_t x0; /* +0x00 centre */
	int32_t y0; /* +0x04 */
	int32_t r1; /* +0x08 start radius (x semi-axis for ellipses) */
	int32_t r2; /* +0x0c end radius (y semi-axis for ellipses) */
	double th1; /* +0x10 start angle (unit of `angle_to_sincos`) */
	double th2; /* +0x18 end angle */
	double pad; /* +0x20 unused by arcs (zeroed); axis rotation θ3 for ellipses */
	double d; /* +0x28 step angle: 0 = automatic, < 0 = -(segment count)·100 */
	int16_t pen; /* +0x30 pen for the first point (then -1) */
	int16_t flag; /* +0x32 ellipse/float arc: pen after the first point is -1 if non-zero, else 0 */
};

/* plot.rs State */
struct plot_state {
	int32_t lt_target_x; /* 0xffbc6a / 0xffbc6e: last `plot_linetype` target (write-only) */
	int32_t lt_target_y;
	int16_t dashing; /* 0xffb278: 1 while a segment is being split into dashes (write-only) */
	uint16_t dash_pat; /* 0xffbc7c: dash pattern pointer as (pattern number, word index); pattern 10 = `pattern10` */
	uint32_t dash_idx;
	uint32_t user_dash_idx; /* 0xffbc80: user pattern pointer (index into `user_lt`) */
	int16_t user_dash_count; /* 0xffbc88: user pattern elements left */
	uint32_t user_lt[6]; /* 0xffbc96: user pattern (`L100`), bit 31 = pen down */
	uint16_t pattern10[17]; /* 0xffbcae: pattern of line type ±10 (never written by the firmware) */
	int32_t pattern10_period; /* 0xffbcd0: its period */
	int32_t dash_period_left; /* 0xffbcd4: pattern units left in the current period */
	uint16_t dash_elem; /* 0xffbcdc: current dash element, bit 15 = pen down */
	int32_t dash_pitch_left; /* 0xffbcde: pitch (device units) left in the current period */
	int32_t dash_len; /* 0xffbce2: length left of the current dash element */
	int32_t seg_dx; /* 0xffbce6 / 0xffbcea / 0xffbcee: last segment vector and length (`seg_length`) */
	int32_t seg_dy;
	int32_t seg_len;
	uint16_t line_patterns[8][PATTERN_WORDS]; /* 0xffbfa0 + k·0x2a: RAM line patterns for types 1..8 */
	int16_t line_periods[8]; /* 0xffc0f0 + 2k: their periods (sum of lengths) */
	uint32_t clip_sp; /* 0xffb2c4: clip polygon stack pointer (work-buffer offset, grows down) */
	uint32_t clip_top; /* 0xffb2c8: stack top after `clip_reset` (write-only) */
	uint32_t clip_limit; /* 0xffbc78: lower bound of the clip polygon stack */
	int32_t clip_hits[64]; /* 0xffbdf2: crossings of the current segment (x,y pairs) plus its end point */
	int32_t clip_end_x; /* 0xffbef2 / 0xffbef6: end of the segment being clipped */
	int32_t clip_end_y;
	int32_t clip_org_x; /* 0xffb0c6 / 0xffb0ca: segment origin for `clip_segment_hits` */
	int32_t clip_org_y;
	int32_t clip_ax; /* 0xffb0ce..0xffb0da: current polygon edge relative to the origin (A, B) */
	int32_t clip_ay;
	int32_t clip_bx;
	int32_t clip_by;
	uint32_t clip_pa; /* 0xffb0de / 0xffb0e2: vertex pointers of the current edge (work-buffer offsets) */
	uint32_t clip_pb;
	int16_t clip_swapped; /* 0xffb0e6: 1 when x and y are swapped (steep segment) */
	int32_t spline_x[4]; /* 0xffb130: spline window x (p0..p3) */
	int32_t spline_y[4]; /* 0xffb140: spline window y */
	int32_t spline_first_x[3]; /* 0xffb150: first three x of a closed spline */
	int32_t spline_first_y[3]; /* 0xffb15c: first three y of a closed spline */
	int16_t spline_closed; /* 0xffb168: closed curve */
	int16_t spline_n; /* 0xffb16a: window fill index */
	int16_t spline_pen; /* 0xffb16c: pen for the next segment (-1 = continue) */
};
extern struct plot_state plot;

/* power.rs State */
struct power_state {
	int16_t jog_delay; /* 0xffb37e: countdown of `delay_ticks_jog`, decremented by the tick ISR */
	uint16_t idle_ticks; /* 0xffb380: ms since the last activity (wraps into `idle_minutes` every 60001 ticks) */
	uint16_t idle_minutes; /* 0xffb382: idle minutes */
	uint16_t thermal_ticks; /* 0xffb384: tick prescaler for `thermal_protect` (every 101 ticks) */
	uint16_t blink_ticks; /* 0xffb386: tick prescaler for the LED blink (every 501 ticks) */
	uint16_t idle_limit; /* 0xffb388: power-save idle minutes (EEPROM word 0x1a, service `g10`) */
	int32_t heat_solenoid; /* 0xffb392: solenoid heat integrator */
	int16_t boot_key_ticks; /* 0xffb398 */
	int16_t boot_key_seen; /* 0xffb39a */
	uint32_t boot_caller_ret; /* 0xffefba: return address of the caller of `main`, never read */
};
extern struct power_state power;

/* regmark.rs State */
struct regmark_state {
	int16_t rm_yx_fx; /* 0xffb08a 2.14 fixed copy of `rm_yx` */
	int16_t rm_xx_fx; /* 0xffb08c */
	int16_t rm_yy_fx; /* 0xffb08e */
	int16_t rm_xy_fx; /* 0xffb090 */
	int16_t rm_sx_fx; /* 0xffb0a2 2.14 fixed scale, 0x4000 = 1.0 */
	int16_t rm_sy_fx; /* 0xffb0a4 */
	int32_t rm_unk_a6; /* 0xffb0a6 cleared with the transform, otherwise unused */
	uint8_t rm_flag_ac; /* 0xffb0ac cleared with the transform, never set */
	int32_t regmark_marks[6]; /* 0xffb0ae corners: mark1 x,y; mark2 x,y; mark3 x,y */
	pt_t regmark_samples[6]; /* 0xffb3bc bar-centre samples P0..P5, see `regmark_find_type1/2` */
	int32_t span_x1; /* 0xffb3ec type-1 start offset to mark 2 */
	int32_t span_y1; /* 0xffb3f0 type-1 start offset to mark 3 */
	int32_t span_x2; /* 0xffb3f4 type-2 start offset to mark 2 */
	int32_t span_y2; /* 0xffb3f8 type-2 start offset to mark 3 */
	int32_t regmark_offset_x; /* 0xffc102 TB54 x */
	int32_t regmark_offset_y; /* 0xffc106 TB54 y */
	int32_t regmark_dist_x; /* 0xffc112 nominal mark1->mark2 distance (TB2x/12x x) */
	int32_t regmark_dist_y; /* 0xffc116 nominal mark1->mark3 distance (TB2x/12x y) */
	int32_t sensor_filter_sum; /* 0xffc12a */
	int16_t sensor_ring[RING_LEN]; /* 0xffc12e..0xffc209 */
	uint32_t sensor_ring_tail; /* 0xffc20a (index into `sensor_ring`) */
	uint32_t sensor_ring_head; /* 0xffc20e */
	uint32_t sensor_ring_mid; /* 0xffc212 */
	int32_t scan_limit_xmax; /* 0xffc21a feed origin + 1100 mm */
	int32_t scan_start; /* 0xffc21e position where the current scan started */
};
extern struct regmark_state regmark;

/* service.rs State */
struct service_state {
	char unused;
};
extern struct service_state service;

#endif
