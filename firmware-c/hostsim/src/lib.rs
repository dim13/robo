//! The C firmware (`../src`) on the simulated board of the Rust port. The C code reaches the
//! board through `hal_*` (`../include/hal.h`), served here from a thread-local [`Board`].
//!
//! The C firmware keeps its state in globals, so only one run may be active at a time; [`run`]
//! serialises them.
use std::cell::RefCell;
use std::sync::Mutex;

use cc100::sim::{self, Board, Options, Output};
use cc100::{Hal, Irq};

thread_local! {
    static BOARD: RefCell<Option<Board>> = const { RefCell::new(None) };
}

static RUNNING: Mutex<()> = Mutex::new(());

extern "C" {
    fn cc100_init();
    fn fw_main() -> !;
}

fn with<T>(f: impl FnOnce(&mut Board) -> T) -> T {
    BOARD.with(|b| f(b.borrow_mut().as_mut().expect("board")))
}

#[no_mangle]
extern "C" fn hal_read8(addr: u32) -> u8 {
    with(|b| b.read8(addr))
}

#[no_mangle]
extern "C" fn hal_read16(addr: u32) -> u16 {
    with(|b| b.read16(addr))
}

#[no_mangle]
extern "C" fn hal_read32(addr: u32) -> u32 {
    with(|b| b.read32(addr))
}

#[no_mangle]
extern "C" fn hal_write8(addr: u32, v: u8) {
    with(|b| b.write8(addr, v))
}

#[no_mangle]
extern "C" fn hal_write16(addr: u32, v: u16) {
    with(|b| b.write16(addr, v))
}

#[no_mangle]
extern "C" fn hal_write32(addr: u32, v: u32) {
    with(|b| b.write32(addr, v))
}

/// The next pending interrupt as `enum irq` (`hal.h`), or -1.
#[no_mangle]
extern "C" fn hal_poll_irq() -> i32 {
    match with(|b| b.poll_irq()) {
        Some(Irq::TimerX) => 0,
        Some(Irq::TimerY) => 1,
        Some(Irq::Usb) => 2,
        Some(Irq::Key) => 3,
        Some(Irq::Tick) => 4,
        Some(Irq::SciEri) => 5,
        Some(Irq::SciRxi) => 6,
        Some(Irq::SciTxi) => 7,
        Some(Irq::SciTei) => 8,
        None => -1,
    }
}

fn firmware(board: Board) -> ! {
    BOARD.with(|b| *b.borrow_mut() = Some(board));
    unsafe {
        cc100_init();
        fw_main()
    }
}

/// [`cc100::sim::run`] with the C firmware.
pub fn run(input: Vec<u8>, opts: Options) -> Output {
    let _guard = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    sim::run_firmware(input, opts, firmware)
}
