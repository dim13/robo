//! Shared RAM globals of the original firmware (names from `cc100.h`).
//! Pointers into the work buffer are stored as `usize` offsets.

/// RAM at 0xFFB000.. that more than one subsystem touches. Field comments give the original address.
#[derive(Clone)]
pub struct Globals {
    /// 0xffb06a
    pub rm_yx: f64,
    /// 0xffb072
    pub rm_xx: f64,
    /// 0xffb07a
    pub rm_yy: f64,
    /// 0xffb082
    pub rm_xy: f64,
    /// 0xffb092
    pub rm_sx: f64,
    /// 0xffb09a
    pub rm_sy: f64,
    /// 0xffb0aa
    pub regmark_active: u8,
    /// 0xffb0ab
    pub rm_scale_on: u8,
    /// 0xffb0e8 6 KiB pool at 0xffc800
    pub workbuf_ptrs: [usize; 7],
    /// 0xffb104
    pub workbuf_sizes: [i32; 6],
    /// 0xffb120
    pub rot_enabled: i16,
    /// 0xffb122
    pub cut_force: i16,
    /// 0xffb16e
    pub dump_term1: u8,
    /// 0xffb16f
    pub dump_term2: u8,
    /// 0xffb170
    pub dump_x: i32,
    /// 0xffb174
    pub dump_y: i32,
    /// 0xffb178
    pub dump_active: u8,
    /// 0xffb184
    pub font_width: i32,
    /// 0xffb188
    pub font_height: i32,
    /// 0xffb18c
    pub font_line_pitch: i32,
    /// 0xffb190
    pub font_char_pitch: i32,
    /// 0xffb1a0
    pub font_id: i16,
    /// 0xffb22c
    pub last_cmd: i16,
    /// 0xffb22e lowercase commands enabled (FPGRFCC1)
    pub service_mode: u8,
    /// 0xffb24a
    pub distcorr_x: f64,
    /// 0xffb252
    pub distcorr_y: f64,
    /// 0xffb262 20/10/5/2 steps per user unit
    pub steps_per_unit: i16,
    /// 0xffb282
    pub err_mask_long: i32,
    /// 0xffb284 low word of the long stored by '"'
    pub error_mask: i16,
    /// 0xffb286 write-only, never reported
    pub error_status: u8,
    /// 0xffb288
    pub cutoff_radius: i32,
    /// 0xffb28c
    pub cutoff_min_angle: i32,
    /// 0xffb290
    pub cutoff_angle_prev: i32,
    /// 0xffb294
    pub cutoff_angle: i32,
    /// 0xffb2a8
    pub cutoff_tip_x: i32,
    /// 0xffb2ac
    pub cutoff_tip_y: i32,
    /// 0xffb2b2
    pub seg_merge_dist: i32,
    /// 0xffb2ba
    pub overcut_len: i16,
    /// 0xffb2bc
    pub fk_flag: u8,
    /// 0xffb2bd
    pub cutoff_mode: u8,
    /// 0xffb2be
    pub pen_params_dirty: u8,
    /// 0xffb2bf
    pub overcut_pending: u8,
    /// 0xffb2c2
    pub blade_init_active: u8,
    /// 0xffb2d6 = 0xffc800
    pub rx_buf_base: usize,
    /// 0xffb2da
    pub rx_buf_size: i32,
    /// 0xffb2de written by the ISRs
    pub rx_wr_ptr: usize,
    /// 0xffb2e2 parser
    pub rx_rd_ptr: usize,
    /// 0xffb2e6
    pub rx_count: i32,
    /// 0xffb2ea
    pub tx_len: i16,
    /// 0xffb2ec
    pub usb_tx_remaining: i16,
    /// 0xffb2ee
    pub usb_tx_offset: i16,
    /// 0xffb2f3 reply buffer
    pub tx_buf: [u8; 64],
    /// 0xffb357
    pub tx_busy: u8,
    /// 0xffb359 always ETX
    pub term1: u8,
    /// 0xffb35a always ETX
    pub term2: u8,
    /// 0xffb35e 1 while the parser waits for data
    pub rx_starved: u8,
    /// 0xffb360
    pub num_frac1: i16,
    /// 0xffb362
    pub num_frac2: i16,
    /// 0xffb368 persistent config bits
    pub config_byte: u8,
    /// 0xffb36a
    pub distcorr_inv_x: f64,
    /// 0xffb372
    pub distcorr_inv_y: f64,
    /// 0xffb37c decremented by timer_tick_isr
    pub delay_counter: i16,
    /// 0xffb397 really the soft power-off flag
    pub usb_suspended: u8,
    /// 0xffb39c
    pub line_pitch_arg: i32,
    /// 0xffb3a0
    pub line_type_arg: i16,
    /// 0xffb3a2
    pub axis_type: i16,
    /// 0xffb3aa
    pub chart_feed_len: i32,
    /// 0xffb3af
    pub track_enhance_off: u8,
    /// 0xffb3b0
    pub feed_total: i32,
    /// 0xffb3b4
    pub motor_y_bias: i32,
    /// 0xffb3b8
    pub media_mode: u8,
    /// 0xffb3b9
    pub ur_set: u8,
    /// 0xffb400
    pub landscape: u8,
    /// 0xffb414
    pub cur_pen: i16,
    /// 0xffb416
    pub pen_speed: [i16; 8],
    /// 0xffb436
    pub pen_force: [i16; 8],
    /// 0xffb446
    pub pen_cutter_offset: [i16; 8],
    /// 0xffb456
    pub pen_cutter_q: [i16; 8],
    /// 0xffb466
    pub pen_blade_rot: [i32; 8],
    /// 0xffb486
    pub pen_FE: [i16; 8],
    /// 0xffb496
    pub pen_FF_a: [i16; 8],
    /// 0xffb4a6
    pub pen_FF_b: [i16; 8],
    /// 0xffb4c8
    pub media_type: u8,
    /// 0xffb4d4
    pub factor_p: i32,
    /// 0xffb4d8
    pub factor_q: i32,
    /// 0xffb4dc
    pub factor_r: i32,
    /// 0xffb4e0
    pub offset_x: i32,
    /// 0xffb4e4
    pub offset_y: i32,
    /// 0xffb4e8
    pub origin_x: i32,
    /// 0xffb4ec
    pub origin_y: i32,
    /// 0xffb4f0
    pub regmark_off_x: i32,
    /// 0xffb4f4
    pub regmark_off_y: i32,
    /// 0xffb4f8
    pub orient_off_x: i32,
    /// 0xffb4fc
    pub orient_off_y: i32,
    /// 0xffb504
    pub rot_cx: i32,
    /// 0xffb508
    pub rot_cy: i32,
    /// 0xffb50c
    pub page_length: i32,
    /// 0xffb510
    pub page_width: i32,
    /// 0xffb524
    pub mach_xmin: i32,
    /// 0xffb528
    pub mach_ymin: i32,
    /// 0xffb52c
    pub mach_xmax: i32,
    /// 0xffb530
    pub mach_ymax: i32,
    /// 0xffb534
    pub mach_last_x: i32,
    /// 0xffb538
    pub mach_last_y: i32,
    /// 0xffb53c
    pub dev_x: i32,
    /// 0xffb540
    pub dev_y: i32,
    /// 0xffb554
    pub clip_xmin: i32,
    /// 0xffb558
    pub clip_ymin: i32,
    /// 0xffb55c
    pub clip_xmax: i32,
    /// 0xffb560
    pub clip_ymax: i32,
    /// 0xffb564
    pub win_ll_x: i32,
    /// 0xffb568
    pub win_ll_y: i32,
    /// 0xffb56c
    pub win_ur_x: i32,
    /// 0xffb570
    pub win_ur_y: i32,
    /// 0xffb584
    pub cur_x: i32,
    /// 0xffb588
    pub cur_y: i32,
    /// 0xffb5a4
    pub factor_unity: i16,
    /// 0xffb5b2
    pub rot_sin: f32,
    /// 0xffb5b6
    pub rot_cos: f32,
    /// 0xffb5c6
    pub orient_flags: i16,
    /// 0xffb5c8
    pub mach_last_outcode: i16,
    /// 0xffb5ca
    pub cur_outcode: i16,
    /// 0xffb5de
    pub port600010_shadow: i16,
    /// 0xffb5e0
    pub plan_pos_x: i32,
    /// 0xffb5e4
    pub plan_pos_y: i32,
    /// 0xffb5f0
    pub jog_speed_x: i16,
    /// 0xffb5f2
    pub jog_speed_y: i16,
    /// 0xffb600
    pub last_target_x: i32,
    /// 0xffb604
    pub last_target_y: i32,
    /// 0xffb608
    pub last_target_x_bl: i32,
    /// 0xffbbd6
    pub jog_dir_x: u8,
    /// 0xffbbd7
    pub jog_dir_y: u8,
    /// 0xffbc20
    pub rm_area_xmin: i32,
    /// 0xffbc24
    pub rm_area_ymin: i32,
    /// 0xffbc28
    pub rm_area_xmax: i32,
    /// 0xffbc2c
    pub rm_area_ymax: i32,
    /// 0xffbc30
    pub rm_last_x: i32,
    /// 0xffbc34
    pub rm_last_y: i32,
    /// 0xffbc38
    pub rm_last_outcode: i16,
    /// 0xffbc3a
    pub feed_min_x: i32,
    /// 0xffbc3e
    pub motor_target_x: i32,
    /// 0xffbc42
    pub motor_target_y: i32,
    /// 0xffbc46
    pub tool_state: i16,
    /// 0xffbc4a
    pub pending_up_x: i32,
    /// 0xffbc4e
    pub pending_up_y: i32,
    /// 0xffbc54
    pub deferred_x: i32,
    /// 0xffbc58
    pub deferred_y: i32,
    /// 0xffbc64
    pub deferred_pen: i16,
    /// 0xffbc66
    pub tool_force_applied: i16,
    /// 0xffbc68
    pub pending_up: u8,
    /// 0xffbc72
    pub line_pitch: i32,
    /// 0xffbc84
    pub line_type: i16,
    /// 0xffbc86
    pub user_lt_n: i16,
    /// 0xffbc8a
    pub user_lt_a: i32,
    /// 0xffbc8e
    pub user_lt_b: i32,
    /// 0xffbc92
    pub user_lt_c: i32,
    /// 0xffbefa
    pub travel_max_x: i32,
    /// 0xffbefe
    pub travel_max_y: i32,
    /// 0xffbf0c
    pub sci_tx_idx: i16,
    /// 0xffbf0f last data came from RS-232
    pub reply_via_sci: u8,
    /// 0xffbf11
    pub sci_esc_state: u8,
    /// 0xffbf14
    pub motor_busy_x: i16,
    /// 0xffbf26
    pub motor_pos_x: i32,
    /// 0xffbf58
    pub motor_busy_y: i16,
    /// 0xffbf6a
    pub motor_pos_y: i32,
    /// 0xffc100
    pub regmark_cfg: i16,
    /// 0xffc11a
    pub sensor_scan_speed: i16,
    /// 0xffc11c
    pub scan_off_x: i32,
    /// 0xffc120
    pub scan_off_y: i32,
    /// 0xffc124
    pub sensor_gain_x: i16,
    /// 0xffc126
    pub sensor_gain_y: i16,
    /// 0xffc128
    pub sensor_baseline: i16,
    /// 0xffc222
    pub regmark_scan_mode: u8,
    /// 0xffc223
    pub regmark_length: u8,
    /// 0xffc224
    pub regmark_width: u8,
    /// 0xffc225
    pub regmark_result: u8,
    /// 0xffc226 ESC 03 (USB) / ESC 02 (SCI)
    pub cancel_request: u8,
    /// 0xffc228
    pub sensor_trace_len: i16,
    /// 0xffc22a
    pub sensor_trace_rd: i16,
    /// 0xffc22c
    pub sensor_threshold: i16,
    /// 0xffc22e
    pub libc_errno: i16,
    /// 0xffc2da
    pub demo_mode: u8,
    /// 0xffc2ee
    pub usb_cfg_pending: u8,
    /// 0xffc394
    pub home_off_x: i32,
    /// 0xffc398
    pub home_off_y: i32,
    /// 0xffc422
    pub deferred_valid: u8,
    /// 0xffc424 ESC 00 n, active-low arrow bits
    pub jog_keys: u8,
    /// 0xffc426
    pub usb_ier_shadow: u32,
    /// 0xffc43e
    pub usb_ep0_state: i16,
    /// 0xffc4a2
    pub usb_ctl_ptr: usize,
    /// 0xffc4a6
    pub usb_ctl_buf: usize,
    /// 0xffc4ae
    pub usb_ctl_end: usize,
    /// 0xffcf00
    pub sensor_trace: i16,
    /// 0xffb264 last position handed to `queue_segment`
    pub move_last_x: i32,
    /// 0xffb268
    pub move_last_y: i32,
    /// 0xffb26c selects ROM line pattern set B; kana switch of dump mode
    pub kana_enabled: i16,
    /// 0xffb298 cutter lead vector / tool offset (blade tip -> tool axis)
    pub tool_off_x: i32,
    /// 0xffb29c
    pub tool_off_y: i32,
    /// 0xffb2b6 pen of the last segment given to `queue_segment`
    pub last_queued_pen: i16,
    /// 0xffb2c1 1 while a multi-step swivel is queued: motor hold current off
    pub motor_hold_off: u8,
    /// 0xffb2f2 USB receive blocked during a solenoid kick
    pub rx_blocked: u8,
    /// 0xffb38a motor heat integrator X (`thermal_protect`)
    pub heat_x: i32,
    /// 0xffb38e motor heat integrator Y
    pub heat_y: i32,
    /// 0xffb396 motion test mode: suppresses the thermal model (service `l`/`m`/`q`, factory test)
    pub motion_test_mode: u8,
    /// 0xffb3ba set by `FO`: clip x > mach_xmax
    pub page_set: u8,
    /// 0xffb3fc margin between mark 1 and the new feed origin
    pub regmark_feed_origin: i32,
    /// 0xffb426 per-pen table, set to 1 by `pen_tables_init`
    pub pen_tab_b426: [i16; 8],
    /// 0xffb4b8 pen selected by `select_pen`
    pub cur_tool: i16,
    /// 0xffb4ba solenoid D/A value used when lowering the tool
    pub force_da_value: i16,
    /// 0xffb4bc
    pub force_level: i16,
    /// 0xffb54c current position in device logical coordinates
    pub dev_pos_x: i32,
    /// 0xffb550
    pub dev_pos_y: i32,
    /// 0xffb574 orientation mirror extents
    pub hw_max_x: i32,
    /// 0xffb578
    pub hw_max_y: i32,
    /// 0xffb58c copy of `cur_x/y` made by `sync_user_pos`; start of the next clip-polygon segment
    pub clip_prev_x: i32,
    /// 0xffb590
    pub clip_prev_y: i32,
    /// 0xffb5a8 cleared by `plot_state_reset`, read by `plot_linetype`
    pub linetype_hold: i16,
    /// 0xffb5f4 jog step state X
    pub jog_run_x: i16,
    /// 0xffb5f6 jog step state Y
    pub jog_run_y: i16,
    /// 0xffb5f8 remaining jog timer period X
    pub jog_period_left_x: i32,
    /// 0xffb5fc remaining jog timer period Y
    pub jog_period_left_y: i32,
    /// 0xffb622 jog speed-ramp index X
    pub jog_ramp_idx_x: i16,
    /// 0xffb624 jog speed-ramp index Y
    pub jog_ramp_idx_y: i16,
    /// 0xffbf9c SP recorded at start-up, reported by service `y`
    pub boot_stack_ptr: u32,
    /// 0xffc37c solenoid force per level (`.data`, levels 1..3 from EEPROM)
    pub force_table: [i16; 4],
}

impl Default for Globals {
    fn default() -> Self {
        Self {
            rm_yx: Default::default(),
            rm_xx: Default::default(),
            rm_yy: Default::default(),
            rm_xy: Default::default(),
            rm_sx: Default::default(),
            rm_sy: Default::default(),
            regmark_active: Default::default(),
            rm_scale_on: Default::default(),
            workbuf_ptrs: Default::default(),
            workbuf_sizes: Default::default(),
            rot_enabled: Default::default(),
            cut_force: Default::default(),
            dump_term1: Default::default(),
            dump_term2: Default::default(),
            dump_x: Default::default(),
            dump_y: Default::default(),
            dump_active: Default::default(),
            font_width: Default::default(),
            font_height: Default::default(),
            font_line_pitch: Default::default(),
            font_char_pitch: Default::default(),
            font_id: Default::default(),
            last_cmd: Default::default(),
            service_mode: Default::default(),
            distcorr_x: Default::default(),
            distcorr_y: Default::default(),
            steps_per_unit: Default::default(),
            err_mask_long: Default::default(),
            error_mask: Default::default(),
            error_status: Default::default(),
            cutoff_radius: Default::default(),
            cutoff_min_angle: Default::default(),
            cutoff_angle_prev: Default::default(),
            cutoff_angle: Default::default(),
            cutoff_tip_x: Default::default(),
            cutoff_tip_y: Default::default(),
            seg_merge_dist: Default::default(),
            overcut_len: Default::default(),
            fk_flag: Default::default(),
            cutoff_mode: Default::default(),
            pen_params_dirty: Default::default(),
            overcut_pending: Default::default(),
            blade_init_active: Default::default(),
            rx_buf_base: Default::default(),
            rx_buf_size: Default::default(),
            rx_wr_ptr: Default::default(),
            rx_rd_ptr: Default::default(),
            rx_count: Default::default(),
            tx_len: Default::default(),
            usb_tx_remaining: Default::default(),
            usb_tx_offset: Default::default(),
            tx_buf: [Default::default(); 64],
            tx_busy: Default::default(),
            term1: Default::default(),
            term2: Default::default(),
            rx_starved: Default::default(),
            num_frac1: Default::default(),
            num_frac2: Default::default(),
            config_byte: Default::default(),
            distcorr_inv_x: Default::default(),
            distcorr_inv_y: Default::default(),
            delay_counter: Default::default(),
            usb_suspended: Default::default(),
            line_pitch_arg: Default::default(),
            line_type_arg: Default::default(),
            axis_type: Default::default(),
            chart_feed_len: Default::default(),
            track_enhance_off: Default::default(),
            feed_total: Default::default(),
            motor_y_bias: Default::default(),
            media_mode: Default::default(),
            ur_set: Default::default(),
            landscape: Default::default(),
            cur_pen: Default::default(),
            pen_speed: Default::default(),
            pen_force: Default::default(),
            pen_cutter_offset: Default::default(),
            pen_cutter_q: Default::default(),
            pen_blade_rot: Default::default(),
            pen_FE: Default::default(),
            pen_FF_a: Default::default(),
            pen_FF_b: Default::default(),
            media_type: Default::default(),
            factor_p: Default::default(),
            factor_q: Default::default(),
            factor_r: Default::default(),
            offset_x: Default::default(),
            offset_y: Default::default(),
            origin_x: Default::default(),
            origin_y: Default::default(),
            regmark_off_x: Default::default(),
            regmark_off_y: Default::default(),
            orient_off_x: Default::default(),
            orient_off_y: Default::default(),
            rot_cx: Default::default(),
            rot_cy: Default::default(),
            page_length: Default::default(),
            page_width: Default::default(),
            mach_xmin: Default::default(),
            mach_ymin: Default::default(),
            mach_xmax: Default::default(),
            mach_ymax: Default::default(),
            mach_last_x: Default::default(),
            mach_last_y: Default::default(),
            dev_x: Default::default(),
            dev_y: Default::default(),
            clip_xmin: Default::default(),
            clip_ymin: Default::default(),
            clip_xmax: Default::default(),
            clip_ymax: Default::default(),
            win_ll_x: Default::default(),
            win_ll_y: Default::default(),
            win_ur_x: Default::default(),
            win_ur_y: Default::default(),
            cur_x: Default::default(),
            cur_y: Default::default(),
            factor_unity: Default::default(),
            rot_sin: Default::default(),
            rot_cos: Default::default(),
            orient_flags: Default::default(),
            mach_last_outcode: Default::default(),
            cur_outcode: Default::default(),
            port600010_shadow: Default::default(),
            plan_pos_x: Default::default(),
            plan_pos_y: Default::default(),
            jog_speed_x: Default::default(),
            jog_speed_y: Default::default(),
            last_target_x: Default::default(),
            last_target_y: Default::default(),
            last_target_x_bl: Default::default(),
            jog_dir_x: Default::default(),
            jog_dir_y: Default::default(),
            rm_area_xmin: Default::default(),
            rm_area_ymin: Default::default(),
            rm_area_xmax: Default::default(),
            rm_area_ymax: Default::default(),
            rm_last_x: Default::default(),
            rm_last_y: Default::default(),
            rm_last_outcode: Default::default(),
            feed_min_x: Default::default(),
            motor_target_x: Default::default(),
            motor_target_y: Default::default(),
            tool_state: Default::default(),
            pending_up_x: Default::default(),
            pending_up_y: Default::default(),
            deferred_x: Default::default(),
            deferred_y: Default::default(),
            deferred_pen: Default::default(),
            tool_force_applied: Default::default(),
            pending_up: Default::default(),
            line_pitch: Default::default(),
            line_type: Default::default(),
            user_lt_n: Default::default(),
            user_lt_a: Default::default(),
            user_lt_b: Default::default(),
            user_lt_c: Default::default(),
            travel_max_x: Default::default(),
            travel_max_y: Default::default(),
            sci_tx_idx: Default::default(),
            reply_via_sci: Default::default(),
            sci_esc_state: Default::default(),
            motor_busy_x: Default::default(),
            motor_pos_x: Default::default(),
            motor_busy_y: Default::default(),
            motor_pos_y: Default::default(),
            regmark_cfg: Default::default(),
            sensor_scan_speed: Default::default(),
            scan_off_x: Default::default(),
            scan_off_y: Default::default(),
            sensor_gain_x: Default::default(),
            sensor_gain_y: Default::default(),
            sensor_baseline: Default::default(),
            regmark_scan_mode: Default::default(),
            regmark_length: Default::default(),
            regmark_width: Default::default(),
            regmark_result: Default::default(),
            cancel_request: Default::default(),
            sensor_trace_len: Default::default(),
            sensor_trace_rd: Default::default(),
            sensor_threshold: Default::default(),
            libc_errno: Default::default(),
            demo_mode: Default::default(),
            usb_cfg_pending: Default::default(),
            home_off_x: Default::default(),
            home_off_y: Default::default(),
            deferred_valid: Default::default(),
            jog_keys: Default::default(),
            usb_ier_shadow: Default::default(),
            usb_ep0_state: Default::default(),
            usb_ctl_ptr: Default::default(),
            usb_ctl_buf: Default::default(),
            usb_ctl_end: Default::default(),
            sensor_trace: Default::default(),
            move_last_x: Default::default(),
            move_last_y: Default::default(),
            kana_enabled: Default::default(),
            tool_off_x: Default::default(),
            tool_off_y: Default::default(),
            last_queued_pen: Default::default(),
            motor_hold_off: Default::default(),
            rx_blocked: Default::default(),
            heat_x: Default::default(),
            heat_y: Default::default(),
            motion_test_mode: Default::default(),
            page_set: Default::default(),
            regmark_feed_origin: Default::default(),
            pen_tab_b426: Default::default(),
            cur_tool: Default::default(),
            force_da_value: Default::default(),
            force_level: Default::default(),
            dev_pos_x: Default::default(),
            dev_pos_y: Default::default(),
            hw_max_x: Default::default(),
            hw_max_y: Default::default(),
            clip_prev_x: Default::default(),
            clip_prev_y: Default::default(),
            linetype_hold: Default::default(),
            jog_run_x: Default::default(),
            jog_run_y: Default::default(),
            jog_period_left_x: Default::default(),
            jog_period_left_y: Default::default(),
            jog_ramp_idx_x: Default::default(),
            jog_ramp_idx_y: Default::default(),
            boot_stack_ptr: Default::default(),
            force_table: Default::default(),
        }
    }
}

impl Globals {
    /// Apply `.data` (init_data.bin, copied to 0xFFC230 by `_INITSCT`).
    pub fn init_data(&mut self, d: &[u8]) {
        for (i, v) in self.force_table.iter_mut().enumerate() {
            let o = 0xffc37c - 0xffc230 + 2 * i;
            *v = i16::from_be_bytes([d[o], d[o + 1]]);
        }
        let be = |a: u32, n: usize| -> u32 {
            let o = (a - 0xffc230) as usize;
            d[o..o + n].iter().fold(0u32, |v, &b| v << 8 | b as u32)
        };
        self.demo_mode = be(0xffc2da, 1) as u8;
        self.usb_cfg_pending = be(0xffc2ee, 1) as u8;
        self.home_off_x = be(0xffc394, 4) as i32;
        self.home_off_y = be(0xffc398, 4) as i32;
        self.deferred_valid = be(0xffc422, 1) as u8;
        self.jog_keys = be(0xffc424, 1) as u8;
        self.usb_ier_shadow = be(0xffc426, 4);
        self.usb_ep0_state = be(0xffc43e, 2) as i16;
    }
}
