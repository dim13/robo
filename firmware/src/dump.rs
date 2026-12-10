//! Data-dump mode, service command o (subsys_E.c, notes/subsys_E.md "Data-dump mode").
//!
//! Every byte received is plotted with the stroke font (control and high bytes as two hex
//! digits at 2/3 size), while the most common host queries get canned replies so that a
//! driver keeps talking to the plotter.

use crate::{rom, Cc100, Hal};

/// RAM 0xFFC230: `dump_reply_tab`, 18 pointers into `rom::DUMP_REPLIES`.
const DUMP_REPLY_TAB: u32 = 0xffc230;
const DUMP_REPLY_N: usize = 18;

/// RAM private to this subsystem (globals not in `Globals`).
pub struct State {
    /// 0xffb179 text of the byte being printed (NUL-terminated)
    pub dump_text: [u8; 4],
    /// 0xffc230 canned reply pointers (ROM addresses, from `.data`)
    pub dump_reply_tab: [u32; DUMP_REPLY_N],
}

impl Default for State {
    fn default() -> Self {
        let mut t = [0u32; DUMP_REPLY_N];
        for (i, v) in t.iter_mut().enumerate() {
            *v = rom::init_u32(DUMP_REPLY_TAB + 4 * i as u32);
        }
        State {
            dump_text: [0; 4],
            dump_reply_tab: t,
        }
    }
}

/// Byte of a canned reply string at ROM address `addr` (0 outside the block).
fn reply_byte(addr: u32) -> u8 {
    addr.checked_sub(rom::DUMP_REPLIES_ADDR)
        .and_then(|o| rom::DUMP_REPLIES.get(o as usize).copied())
        .unwrap_or(0)
}

impl<H: Hal> Cc100<H> {
    /// 0x0a5b8: every byte the dump loop reads is also printed.
    pub fn dump_getc(&mut self) -> u16 {
        let c = self.rx_getc();
        self.dump_print_char(c as u8);
        c & 0xff
    }

    /// 0x0a5de: canned reply; the first character of the table string is a dummy.
    pub fn dump_reply(&mut self, idx: i16) {
        let mut a = self.dump.dump_reply_tab[idx as usize];
        if reply_byte(a) == 0 {
            return;
        }
        self.reply_begin(1);
        loop {
            a += 1;
            let c = reply_byte(a);
            if c == 0 {
                break;
            }
            self.reply_putc(c);
        }
        self.reply_putc(self.g.dump_term1);
        if self.g.dump_term1 != self.g.dump_term2 {
            self.reply_putc(self.g.dump_term2);
        }
        self.reply_send();
    }

    /// 0x0a676: '=' sets the two terminators.
    pub fn dump_set_term(&mut self) {
        self.g.dump_term1 = self.dump_getc() as u8;
        self.g.dump_term2 = self.dump_getc() as u8;
    }

    /// 0x0a696: skip label text up to a terminator.
    pub fn dump_skip_label(&mut self) {
        loop {
            let c = self.dump_getc() as u8;
            if c == self.g.dump_term1 || c == self.g.dump_term2 {
                return;
            }
        }
    }

    /// 0x0a6d2: `c` is the byte before '('. 0x80 starts a framed block up to the next 0x80.
    pub fn dump_skip_frame(&mut self, c: u8) {
        if c != 0x80 {
            return;
        }
        while self.dump_getc() as u8 != 0x80 {
            self.dump_getc();
        }
        self.dump_getc();
    }

    /// 0x0a6fc: TB98 / TB71 / TB22 / TB23.
    pub fn dump_cmd_T(&mut self) {
        if self.dump_getc() as u8 != b'B' {
            return;
        }
        let mut c;
        loop {
            c = self.dump_getc() as u8;
            if c != b' ' {
                break;
            }
        }
        match c {
            b'9' => {
                if self.dump_getc() as u8 == b'8' {
                    self.dump_reply(8);
                }
            }
            b'7' => {
                if self.dump_getc() as u8 == b'1' {
                    self.dump_reply(10);
                }
            }
            b'2' => {
                let c = self.dump_getc() as u8;
                if c == b'2' || c == b'3' {
                    self.dump_reply(9);
                }
            }
            _ => {}
        }
    }

    /// 0x0a792: FA / FG / FL / FQ0..5.
    pub fn dump_cmd_F(&mut self) {
        let c = self.dump_getc() as u8;
        match c {
            b'A' => self.dump_reply(7),
            b'G' => {
                self.reply_begin(1);
                for &ch in rom::VERSION.iter() {
                    self.reply_putc(ch);
                }
                self.reply_putc(self.g.dump_term1);
                if self.g.dump_term1 != self.g.dump_term2 {
                    self.reply_putc(self.g.dump_term2);
                }
                self.reply_send();
            }
            b'L' => self.dump_reply(0xb),
            b'Q' => {
                let c = self.dump_getc() as u8;
                if (b'0'..=b'5').contains(&c) {
                    self.dump_reply(0xc + (c - b'0') as i16);
                }
            }
            _ => {}
        }
    }

    /// 0x0a8a6: never returns.
    pub fn dump_loop(&mut self) {
        self.g.dump_term1 = 3;
        self.g.dump_term2 = 3;
        let mut c: u8 = 0;
        loop {
            let prev = c;
            c = self.dump_getc() as u8;
            if c <= 0x20 || (0x2b..=0x2e).contains(&c) || (0x30..=0x39).contains(&c) || c >= 0x60 {
                continue;
            }
            match c {
                b'G' => self.dump_reply(0),
                b'C' => self.dump_reply(1),
                b'?' => self.dump_reply(2),
                b'[' => self.dump_reply(3),
                b'U' => self.dump_reply(4),
                b'@' => self.dump_reply(5),
                b'=' => self.dump_set_term(),
                b'P' | b'K' => self.dump_skip_label(),
                b'(' => self.dump_skip_frame(prev),
                b'T' => self.dump_cmd_T(),
                b'F' => self.dump_cmd_F(),
                b'B' if self.rx_peek() == 0x53 => {
                    self.dump_getc();
                    self.dump_reply(6);
                }
                _ => {}
            }
        }
    }

    /// 0x0a9d2: start at 10 mm, 10 mm.
    pub fn dump_home(&mut self) {
        self.g.dump_x = 2000;
        self.g.dump_y = 2000;
        self.plot_to(self.g.dump_x, self.g.dump_y, 0);
    }

    /// 0x0aa14: print the version, then go to the start of the next line.
    pub fn dump_banner(&mut self) {
        self.plot_to(self.g.dump_x, self.g.dump_y, 0);
        self.font_print(rom::VERSION);
        self.g.dump_y = 0;
        self.g.dump_x = self.g.dump_x.wrapping_add(self.g.font_line_pitch);
        self.tool_set(0);
        self.plot_to(self.g.dump_x, self.g.dump_y, 0);
        self.pen_return_to_saved();
    }

    /// 0x0aa9a
    pub fn dump_start(&mut self) {
        self.font_defaults();
        self.dump_home();
        self.dump_banner();
    }

    /// 0x0aab2: service command 'o'. Never returns.
    pub fn svc_o_dump_mode(&mut self) {
        self.g.dump_active = 1;
        self.font_defaults();
        self.dump_start();
        self.pen_restore();
        self.dump_loop();
    }

    /// 0x0aad4: advance the print head along the line, wrap after 180 mm.
    pub fn dump_advance(&mut self, wide: i16) {
        self.g.dump_y = self.g.dump_y.wrapping_add(self.g.font_char_pitch);
        if wide != 0 {
            self.g.dump_y = self.g.dump_y.wrapping_add(self.g.font_char_pitch);
        }
        if self.g.dump_y > 36000 {
            self.g.dump_y = 0;
            self.g.dump_x = self.g.dump_x.wrapping_add(self.g.font_line_pitch);
        }
        self.plot_to(self.g.dump_x, self.g.dump_y, 0);
        self.pen_return_to_saved();
        self.hook_nop();
    }

    /// 0x0ab7a: two hex digits and a space.
    pub fn dump_hex_byte(&mut self, c: u8) {
        let hex = |n: u8| if n < 10 { n + 0x30 } else { n + 0x37 };
        self.dump.dump_text = [hex(c >> 4), hex(c & 0xf), b' ', 0];
    }

    /// 0x0ac58: returns 1 when the byte is shown as hex.
    pub fn dump_format_char(&mut self, c: u8) -> i16 {
        let kana = self.g.kana_enabled != 0;
        if (c & 0x7f) < 0x20 || c == 0x7f || (kana && c >= 0xa0) || (!kana && c > 0xdf) {
            self.dump_hex_byte(c);
            return 1;
        }
        self.dump.dump_text[0] = c;
        self.dump.dump_text[1] = 0;
        0
    }

    /// 0x0acd6: print one received byte; hex bytes at 2/3 size and half pitch.
    pub fn dump_print_char(&mut self, c: u8) {
        let w = self.g.font_width;
        let h = self.g.font_height;
        let pitch = self.g.font_char_pitch;
        let wide = self.dump_format_char(c);
        if wide != 0 {
            self.g.font_width = w.wrapping_shl(1) / 3;
            self.g.font_height = h.wrapping_shl(1) / 3;
            self.g.font_char_pitch = pitch / 2;
        }
        let text = self.dump.dump_text;
        self.font_print(&text);
        self.g.font_width = w;
        self.g.font_height = h;
        self.g.font_char_pitch = pitch;
        self.dump_advance(wide);
    }
}
