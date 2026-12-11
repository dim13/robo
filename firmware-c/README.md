# CC100 firmware in C

Graphtec CC100 (Craft ROBO) firmware 2.30 in C, for the plotter itself. It is a translation of
the Rust port in [`../firmware`](../firmware), which was recreated from the decompilation in
[`../docs/cc100`](../docs/cc100). The Rust port is the reference: it runs in a simulator and is
tested there. This tree is what can be compiled for the H8S and flashed.

## Layout

* `toolchain.sh`: builds the `h8300-elf` cross toolchain (binutils, GCC, newlib), patched for a
  64-bit `double`.
* `Makefile`: `make` builds `main.mot` for the plotter; `make host` builds
  `build/host/libcc100.a` for a host simulator.
* `h8s.ld`: the image layout (flash from 0x4000, RAM from 0xFFB000).
* `include/`
  * `cc100.h`: the umbrella header every source includes;
  * `hal.h`: register access, interrupt mask, `idle()`;
  * `state.h`: shared globals (`g`) and each subsystem's state;
  * `proto.h`: every function used across subsystems;
  * `rom.h`: the ROM data blocks.
* `hostsim/`: a Rust crate that runs the C firmware on the Rust port's simulated board and
  compares the two (see Tests).
* `src/`: one file per Rust module (`motion.rs` → `motion.c`), plus:
  * `main.c`: startup, the entry table at 0x4000, interrupt dispatch;
  * `globals.c`, `rom.c`, `blobs.S`: globals, ROM accessors, the ROM data (from
    `../firmware/assets`).

## Toolchain

```
./toolchain.sh                       # installs into ~/opt/h8300-elf; PREFIX= to change
export PATH=$HOME/opt/h8300-elf/bin:$PATH
make
```

It needs a host C compiler, GMP, MPFR, MPC and ISL (`brew install gmp mpfr libmpc isl`),
`curl` and `gpgv`. The GNU tarballs are checked against the GNU keyring, newlib against its
SHA-512.

Stock `h8300-elf` GCC has a 32-bit `double`. The original firmware uses 64-bit doubles
(regmark transforms, distance correction, arcs). The script patches three things:
* GCC's `DOUBLE_TYPE_MODE` to DFmode, as `h8300-linux` already does;
* libgcc to use its soft-fp routines for float and double, compiled with `-mint32` because
  soft-fp assumes a 32-bit `int` (their interface uses fixed-width modes only);
* newlib's `ieeefp.h` to assume a 32-bit `double` only when the compiler says so.

## Conventions

The C follows the Rust port line by line, so the two can be compared function by function.

* **Names.** Every Rust method of `Cc100` becomes a C function of the same name. Its doc
  comment, with the original ROM address, becomes the comment above it. Functions used by
  other subsystems are declared in `proto.h`; module-private ones are `static`.
* **State.**
  * `self.g.x` → `g.x`;
  * `self.<module>.x` → `<module>.x` (e.g. `motion.seg_ring`);
  * `self.workbuf` → `workbuf`. Pointers into the work buffer stay offsets, as in Rust.
  * Each module has `<module>_state_default()`, the Rust `Default` impl.
* **Hardware.**
  * `self.hal.read8(a)` → `rd8(a)` (also `rd16`, `rd32`, `wr8`, `wr16`, `wr32`);
  * `self.idle()` → `idle()`;
  * `self.imask_set(n)` → `imask_set(n)`. On the plotter this is `ldc #n,exr`, so `n` must be
    a literal.
* **Integer widths.** `int` is 16 bits on the plotter and 32 on a host. Use the fixed-width
  types everywhere and never rely on `int`:
  * i16 → `int16_t`, u32 → `uint32_t`, usize → `uint32_t`, f64 → `double`, f32 → `float`.
  * An operation Rust does in 32 bits needs a 32-bit operand in C, e.g. `(int32_t)a * b`.
    Otherwise the plotter computes it in 16 bits.
  * A result Rust keeps in 8 or 16 bits must be cast back to that type before it is compared
    or used further, e.g. `(int16_t)(a + b)`. A host would otherwise keep 32 bits.
  * The code is built with `-fwrapv`, so the wrapping operations (`wrapping_add` and friends)
    are plain operators on operands of the right width.
* **Floating point.**
  * `fmath::f` → `f` from `<math.h>` (`sqrt`, `sinf`, …);
  * `fmath::dround` → `dround`;
  * `x as i32` from a double → `(int32_t)x`.
* **Control flow.**
  * `match` → `switch` or `if` chains;
  * `loop` → `for (;;)`;
  * an `Option` → a sentinel or an out-parameter, documented at the function;
  * a returned tuple → out-parameters.
* **Style.** style(9): tabs, the return type on its own line, the opening brace of a function
  on its own line, `/* */` comments.

## On the plotter

* The boot loader owns the vectors. Its interrupt wrappers call through the entry table at
  0x4000 (`main.c`).
* Each entry is a `saveall` wrapper, because the loader saves only ER0, ER1 and ER6.
* Interrupts are real.
  * `idle()` is a compiler barrier. Every busy-wait calls it, so state that a handler changes
    is read again.
  * `imask_set` writes EXR.
  * The power key handler runs `gpgl_loop` from interrupt context, as the original does.
* `spin_nop` is the original's calibrated loop (~2 ms), in inline assembly.
* For the image constraints and the update procedure, see
  [`../firmware/README.md`](../firmware/README.md#building-for-the-plotter) and
  [`../docs/cc100/notes/update.md`](../docs/cc100/notes/update.md).

## On a host

`make host` builds the same sources with the host compiler. The simulator supplies `hal_read8`
and the rest (`hal.h`). `idle()` then delivers interrupts cooperatively, exactly as in the Rust
port.

## Tests

```
cd hostsim && cargo test --release
```

`hostsim` links `build/host/libcc100.a` (built by its `build.rs`) and serves the C firmware's
register accesses from the simulator's `Board`. Each test runs a GP-GL job on both firmwares
and requires the same replies, the same pen-down paths step for step, the same number of motor
half-steps and the same simulated time. The jobs cover moves, replies, line types, circles,
arcs, curves, ellipses, clipping, scaling, settings, serial input, service mode, the ROM demo
job, the key-held demo and the `FI` test plot (about 30 simulated minutes).

All pass. As a check of the harness itself, changing the version string or the rounding in
`dround` makes the affected tests fail.

## Status and limits

* **Not yet run on the plotter.** It builds, links and has the right shape:
  * an entry table at 0x4000 in the loader's order;
  * ascending S-records from 0x4000 without gaps;
  * 164 KB of 240 KB flash;
  * 11 KB of RAM below 0xFFE000, leaving the original 4 KB of stack.

  On real hardware, interrupts preempt the main loop. On the host they run only inside
  `idle()`, so the tests cannot show timing or reentrancy problems.
* **Double-to-integer casts.** Rust's `as i32` saturates out-of-range values and maps NaN to 0.
  * `plot.c` reproduces that (`dtol`, `ftol`). Elsewhere a plain C cast is used.
  * A plain cast saturates the same way on arm64 hosts. On the plotter libgcc's soft-fp also
    saturates, but maps NaN to the maximum instead of 0. That only matters for degenerate
    registration-mark geometry (`regmark_extend_segment` with coincident points).
* **Inherited from the Rust port:** its TODOs (unknown values, ROM code read as 0) and its
  limits ([`../firmware/README.md`](../firmware/README.md#limits)).
