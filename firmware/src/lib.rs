//! Graphtec CC100 (Craft ROBO) firmware 2.30, recreated in Rust from the decompilation in
//! `docs/cc100`.
//!
//! The original runs on a Renesas H8S (advanced mode). Every firmware function is a method of
//! [`Cc100`] carrying its original name and ROM address; its RAM globals live in [`Globals`]
//! (shared) or in the `State` of the subsystem module that owns them. Hardware is reached through
//! [`Hal`] by register address, and interrupts are delivered cooperatively through
//! [`Cc100::idle`].
//!
//! Integer widths follow the H8S C compiler: `int` is `i16`, `long` is `i32`.
#![cfg_attr(not(feature = "std"), no_std)]
#![allow(non_snake_case, clippy::needless_return)]

pub mod fmath;
pub mod globals;
pub mod hal;
pub mod rom;

pub mod control;
pub mod cutoff;
pub mod device;
pub mod dump;
pub mod eeprom;
pub mod font;
pub mod input;
pub mod math;
pub mod motion;
pub mod pipeline;
pub mod plot;
pub mod power;
pub mod regmark;
pub mod service;
#[cfg(feature = "std")]
pub mod sim;

pub use globals::Globals;
pub use hal::{Hal, Irq};

pub const ETX: u8 = 0x03;
pub const ESC: u8 = 0x1b;
pub const FS: u8 = 0x1c;

/// RAM 0xFFC800: 6 KiB pool split by `workbuf_init` (receive buffer first).
pub const WORKBUF_ADDR: u32 = 0xffc800;
pub const WORKBUF_SIZE: usize = 0x1800;

/// A point in internal units (`pt_t`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pt {
    pub x: i32,
    pub y: i32,
}

/// The plotter: firmware state plus the board it runs on.
pub struct Cc100<H: Hal> {
    pub hal: H,
    pub g: Globals,
    /// RAM 0xFFC800..0xFFE000, see [`WORKBUF_ADDR`].
    pub workbuf: [u8; WORKBUF_SIZE],
    pub control: control::State,
    pub cutoff: cutoff::State,
    pub device: device::State,
    pub dump: dump::State,
    pub eeprom: eeprom::State,
    pub font: font::State,
    pub input: input::State,
    pub math: math::State,
    pub motion: motion::State,
    pub pipeline: pipeline::State,
    pub plot: plot::State,
    pub power: power::State,
    pub regmark: regmark::State,
    pub service: service::State,
    in_irq: bool,
}

impl<H: Hal> Cc100<H> {
    /// Reset state: BSS zeroed and `.data` copied (`_INITSCT`, 0x238EC).
    pub fn new(hal: H) -> Self {
        let mut s = Cc100 {
            hal,
            g: Globals::default(),
            workbuf: [0; WORKBUF_SIZE],
            control: Default::default(),
            cutoff: Default::default(),
            device: Default::default(),
            dump: Default::default(),
            eeprom: Default::default(),
            font: Default::default(),
            input: Default::default(),
            math: Default::default(),
            motion: Default::default(),
            pipeline: Default::default(),
            plot: Default::default(),
            power: Default::default(),
            regmark: Default::default(),
            service: Default::default(),
            in_irq: false,
        };
        s.g.init_data(rom::INIT_DATA);
        s
    }

    /// Run the firmware from reset (`reset` 0x400 → `main` 0x13940). Never returns.
    pub fn run(&mut self) -> ! {
        self.fw_main()
    }

    /// Deliver pending interrupts. Call from every busy-wait loop. Handlers run with further
    /// interrupts masked, as on the H8S, so a wait inside a handler does not nest.
    pub fn idle(&mut self) {
        if self.in_irq {
            return;
        }
        while let Some(irq) = self.hal.poll_irq() {
            self.in_irq = true;
            self.interrupt(irq);
            self.in_irq = false;
        }
    }

    /// Run one interrupt handler (the 0x4000 entry table, see `notes/boot.md`).
    pub fn interrupt(&mut self, irq: Irq) {
        match irq {
            Irq::Key => self.power_key_isr(),
            Irq::TimerX => self.timer_x_isr(),
            Irq::TimerY => self.timer_y_isr(),
            Irq::Tick => self.timer_tick_isr(),
            Irq::SciEri => self.sci0_eri_isr(),
            Irq::SciRxi => self.sci0_rxi_isr(),
            Irq::SciTxi => self.sci0_txi_isr(),
            Irq::SciTei => self.sci0_tei_isr(),
            Irq::Usb => self.usb_isr(),
        }
    }

    /// Whether an interrupt handler is running.
    pub fn in_interrupt(&self) -> bool {
        self.in_irq
    }
}
