# CC100 firmware 2.30 in Rust

A recreation of the Graphtec CC100 (Craft ROBO) firmware 2.30 in Rust, ported from the
decompilation in [`../docs/cc100`](../docs/cc100). Bit tests, register arguments and the
arithmetic were checked against a Ghidra disassembly of the ROM, not only the decompiled C.

The library is `#![no_std]` without the default `std` feature, needs no allocator and builds for
bare-metal targets (`cargo build --lib --no-default-features --target thumbv7em-none-eabihf`).
With `std` it also contains a simulator of the board, which runs GP-GL jobs on a PC.

## Layout

| File | Area | Original |
|------|------|----------|
| `src/lib.rs` | `Cc100`, interrupt dispatch | vectors, `reset` |
| `src/hal.rs` | register bus and interrupt sources | |
| `src/globals.rs` | RAM shared between subsystems | `cc100.h` |
| `src/rom.rs` | ROM data: font, line types, tables, demo job, USB descriptors, `.data` | `assets/` |
| `src/input.rs` | receive ring, USB and SCI0 drivers, number parsing, replies, `gpgl_loop` | `input.c`, USB part of `subsys_E.c` |
| `src/control.rs` | queries, pen and tool commands | `control.c` |
| `src/plot.rs` | drawing commands, line types, curves, factor, rotation, window, clipping | `plot.c` |
| `src/pipeline.rs` | device transform, machine clipping, segment queue, origins, homing | `subsys_G.c` |
| `src/cutoff.rs` | pen tables, cutter-offset compensation | `subsys_E.c` |
| `src/motion.rs` | planner, speed profiles, stepper interrupts, solenoid, jog | `motion.c` |
| `src/regmark.rs` | registration-mark sensor, search, `TB` commands, transform | `regmark.c` |
| `src/device.rs` | `F*` commands, `TT`, test cut, demo | `device.c` |
| `src/font.rs`, `src/dump.rs` | stroke font, data-dump mode | `subsys_E.c` |
| `src/eeprom.rs` | EEPROM driver (BR93LC56), settings | `subsys_F.c` |
| `src/power.rs` | `main`, startup, tick, delays, thermal model, power key | `boot.c`, `subsys_F.c` |
| `src/service.rs` | lowercase service commands, factory tests, burn-in | `device.c`, `subsys_F.c` |
| `src/math.rs` | integer and fixed-point helpers, work-buffer layout | |
| `src/sim.rs`, `src/bin/sim.rs` | board simulator (`std` only) | |

## Design

* **One method per firmware function.** Every function is a method of `Cc100<H: Hal>`, keeps
  its original name, and has its ROM address in its doc comment, so it can be compared with
  `decompiled.c` and the notes. The soft-float and long-arithmetic runtime is not ported; native
  Rust arithmetic replaces it.
* **RAM.**
  * RAM that several subsystems use is in `Globals` (`self.g`).
  * RAM private to one subsystem is in that module's `State`.
  * Field comments give the original addresses.
  * `.data` initial values come from the ROM image.
* **Integer widths follow the H8S compiler:** `int` is `i16` and `long` is `i32`, with wrapping
  arithmetic where the original could overflow.
* **Hardware.**
  * The firmware drives its peripherals through memory-mapped registers, and the port keeps that.
  * Every access goes through `Hal::read8/write8/...` with the original address: TPU 0xFFFF20,
    latches 0x600000, USB 0xC00000, SCI0 0xFFFF78 and so on.
  * A board support package decides what an address does.
* **Interrupts are cooperative.**
  * Wherever the firmware busy-waits, it calls `Cc100::idle()`.
  * `idle()` drains `Hal::poll_irq()` and runs the handler of each pending interrupt.
  * Handlers do not nest.

## Simulator

```
cargo run --release --bin cc100-sim -- -o out.svg job.plt     # job over USB
cargo run --release --bin cc100-sim -- -serial job.plt        # over RS-232
cargo run --release --bin cc100-sim -- -demo -o demo.svg      # ROM demo (12 s key press)
CC100_TRACE=1 cargo run --bin cc100-sim -- job.plt            # pen, timer and position log
```

**What the simulator models:**
* TPU timers at 16 MHz.
* Phase latches, decoded into positions (0.05 mm per half-step).
* Solenoid D/A (any non-zero value means pen down).
* The 1 ms tick.
* The Microwire EEPROM, factory-formatted by the firmware's own routines. The board's
  BR93LC56 is modelled as a 93C66, which is a superset of it.
* The power key and the Y home switch.
* A white-paper registration sensor.
* USB bulk OUT/IN and SCI0.

**How a run goes:**
1. The firmware boots and the simulator presses the power key.
2. The firmware homes the carriage.
3. The simulator sends the job, then waits until the plotter has been idle for 5 s.
4. The pen-down paths are written as SVG, in millimetres. Replies go to stderr.

`cc100::sim::run` provides the same thing as a library call; `tests/jobs.rs` uses it.

Things that behave as on the real machine:
* **A command needs a terminator.** The last command of a job needs one (ETX or the next
  command). Otherwise the parser waits for more digits until its idle timeout lifts the tool.
* **RS-232 has no flow control.** Over serial, a long job overruns the receive buffer while the
  plotter is busy. For example, the demo job's `FU` rolls the media back and forth for 16 s.
  USB NAKs the host instead.
* **Distance correction is applied.** The factory EEPROM sets X to +0.7 % (`FA`/`FB`), so a
  100 mm line in X measures 100.7 mm.

## Tests

`cargo test` runs these GP-GL jobs end to end:
* a square
* pen-up moves
* a user dash pattern
* the `FG` reply
* input over RS-232
* the ROM's demo job: 180 paths, 244 × 156 mm

## Findings that differ from the notes

The disassembly showed these points. `docs/cc100` has not been updated for them.

* **Ghidra inverts `btst`.** H8 sets Z to the inverse of the tested bit, and the decompiler
  reads it backwards. Several bit tests in `decompiled.c` and the cleaned C are therefore
  inverted, including `tool_set`, `xform_orientation`, the homing loops and the EEPROM lines.
* **Panel key:** port 0xFFFFBE bit 0 reads 0 while the key is pressed.
* **`jog_keys` (ESC 00 n) bits are active high.**
* **EEPROM.**
  * "Erase all" is really WRAL with 0x0000.
  * The config word lives in EEPROM word 0x06.
  * `eeprom_format` is a fall-through switch.
* **`xform_*` is the inverse chain** (device to user).
* **`L` accepts −8..9.**
* **Angle units do not agree inside the ROM.**
  * `read_angle` yields hundredths of a degree.
  * `angle_to_sincos` divides by 180000.0 (ROM 0x28CFE), so it expects thousandths. The
    cutter-offset code does pass thousandths.
  * `W`, `]`, `)`, `WP` and `/` pass `read_angle` straight through. A `W` from 0 to 360 therefore
    draws 36°.
  * The port reproduces this. It has not been checked on a real plotter.

## Building for the plotter

Rust cannot target the H8S today, so the firmware is also translated to C in
[`../firmware-c`](../firmware-c). That tree has a patched `h8300-elf` toolchain, a linker script
for this image layout, and a test harness that checks the C against this port in the simulator.
It builds a `main.mot` but has not been flashed yet. The findings below apply to it as well.

### Compiler

Rust has no H8 target, and LLVM, which rustc uses, has no H8 backend. The options are:

1. **`rustc_codegen_gcc`.** rustc with GCC (libgccjit) generating the machine code. GCC still
   has an `h8300` backend; use `-ms` for H8S advanced mode. This route needs:
   * a cross GCC for `h8300-elf` built with `--enable-languages=c,jit --enable-host-shared`,
     plus binutils;
   * a custom target spec that borrows a 32-bit big-endian architecture rustc knows, with
     `h8300-elf-gcc` as the linker;
   * `-Zbuild-std=core` and `panic = "abort"`.

   rustc_codegen_gcc documents this way of working for m68k; nobody seems to have tried it for
   H8.
2. **mrustc.** It translates Rust to C, which `h8300-elf-gcc` then compiles. mrustc trails
   current Rust, so the code may need small changes.

### Size

Measured on a 32-bit ARM stand-in, with `opt-level = "s"`, LTO and soft-float:
* about **108–120 KB of code and constants**, out of the 240 KB of application flash
  (0x4000–0x3FFFF);
* about **11 KB of RAM**, out of 16 KB: 1 KB of globals, 6 KB of work buffer and 4 KB of
  subsystem state.

H8 code from GCC is probably larger than ARM code, but should still fit.

### What the image must look like

These requirements come from the update path; see
[`../docs/cc100/notes/update.md`](../docs/cc100/notes/update.md). A resident boot loader at
0x0000–0x3FFF owns the vectors, so:

* **Format.** An S-record file (`h8300-elf-objcopy -O srec`) with valid checksums and no NUL
  bytes, named `main.mot`.
* **Placement.** Everything from 0x4000 on; the loader drops records below 0x4000.
* **Record order.** Records must be in ascending address order. The loader programs 128-byte
  pages and only moves forward. `objcopy` output is already sorted.
* **Section starts.** After a gap, no section may start on the last byte of a 128-byte page
  (an address ending in 0x7F or 0xFF): the loader loses that byte. Hex digits must be upper
  case, which `objcopy` already produces.
* **Entry table at 0x4000.** Eleven 32-bit pointers in this order:
  * `main`;
  * the X timer, Y timer and USB handlers;
  * the key (IRQ2) and tick handlers;
  * the four SCI0 handlers (ERI, RXI, TXI, TEI);
  * `boot_wait_key`.
* **Entry table checks.** Entries 0–2 must not be 0xFFFFFFFF, or the loader stays in update
  mode.
* **Entry stubs.** The loader's wrappers save only ER0, ER1 and ER6, then call the handler with
  `jsr`. A handler must return with `rts` and preserve ER2–ER5. GCC also clobbers ER2/ER3, so
  each handler needs a stub that saves them; the C tree uses `saveall` wrappers.
* **Startup.** The loader calls entry 0 with SP just below 0xFFEFB0 and interrupts masked.
  If `main` returns, the loader enters update mode. `main` then does what the original does:
  1. programs the bus and port registers;
  2. copies the `.data` image to 0xFFC230 and clears 0xFFB048–0xFFC230;
  3. runs `fw_main`.

  The original stores its return address in 0xFFEFBA, above the stack. That is harmless to
  keep.
* **Real interrupts.**
  * The board needs a `Hal` that does volatile accesses at the original addresses.
  * Handlers must preempt the main loop. In the simulator they only run inside `idle()`, which
    the stepper timing cannot afford on the real board.
  * That means one global `Cc100` shared with the handlers, with interrupt masking where both
    sides touch the same state, as the original does.
* **Keep the `ESC 01` → `trapa #1` path.** The port already has it, so Graphtec's updater can
  install 2.30 again without the recovery procedure.

### Flashing

1. Put the image as `main.mot` next to Graphtec's `VerupEnglish.exe` and `GITKUSBP.dll`, and
   run the updater.
2. If the new image does not boot or does not answer `ESC 01`, recover:
   1. connect power while holding the standby key for more than 5 s (the LED blinks);
   2. run the updater again with the original `main.mot`.

The loader has been read and checked: it never erases its own blocks, and the key-held
recovery path does not depend on the application. Keep a copy of `cc100ver230.mot`.

## Limits

* Nothing has been run on real hardware.
* **Signatures that drop a register argument:**
  * `motion_build_profile` loses the acceleration the firmware passes in ER1; it is always 3000.
  * `jog_read_keys` loses its 4-element array; `jog_read_keys4` is the full version.
  * `distcorr_compute` loses its three arguments; `distcorr_compute_args` is the full version.
* **Edge cases marked `TODO:` in the sources.** The original would divide by zero or read past
  a table in these cases. The port returns 0 or clamps instead.
* **Simulator gaps.**
  * It does not run USB control transfers: no enumeration requests.
  * `mem_peek` (service command `f`) does not map flash, so it reads 0 there.
  * Its sensor never sees a mark, so registration-mark searches fail.
