# CC100 firmware 2.30 reverse engineering

Decompilation of `../cc100ver230.bin`, the firmware of the Graphtec CC100 (Craft ROBO) cutting
plotter.

The CPU is a Renesas **HD64F2215UTE16V**, board position U1:
* H8S/2215, flash version, **USB boot version** ("U");
* 120-pin TQFP, 16 MHz, date code 0503;
* runs in advanced mode (24-bit addresses);
* 256 KB flash at 0x000000 and 16 KB RAM at 0xFFB000..0xFFEFBF.

![CC100 main board: U1 H8S/2215, U13 BR93LC56, SW1](board.jpg)

Other parts and addresses:

* USB controller: 0xC00000
* stepper and LED latches: 0x600000..0x600010
* serial EEPROM: 0x300000+n, a bit-banged Microwire **ROHM BR93LC56** (U13; 2 Kbit, 128 ×
  16-bit words). The firmware uses words 0x00..0x1E.
* **SW1, a 6-position DIP switch** next to the MCU. All positions are off on a production
  board.
  * The firmware reads only port 0xFFFFB2 bits 2..5 (mask 0x3C), the factory-test selector
    (`notes/subsys_F.md`, `factory_test_select`). Bits 0/1 of that port are SCI0 TxD/RxD.
  * So four positions are presumably the selector. The other two go somewhere the software
    never reads; the MCU mode pins are a candidate (`notes/update.md`).
  * Not traced yet.
  * **Leave the selector off**: setting 1 erases the EEPROM, including the calibration.

| Path | Content |
|------|---------|
| `GP-GL.md` | GP-GL specification as implemented by this firmware. |
| `gpgl.ebnf` | The same dialect as a Go EBNF grammar (start: `Stream`). |
| `symbols.txt` | ~800 names and prototypes (functions and RAM globals), applied by the Ghidra scripts. |
| `decompiled.c` | Full raw Ghidra output with `symbols.txt` applied (683 functions). |
| `functions.txt` | Function list: address, size, callers, callees, name. |
| `src/*.c`, `src/cc100.h` | Hand-cleaned, readable C. Each function carries its original address. |
| `notes/*.md` | Analysis notes per subsystem. `notes/dispatch.txt` is the command dispatch table. |
| `notes/update.md` | The USB update path: Graphtec's updater protocol and the resident boot loader. |
| `ghidra/H8S` | Ghidra processor module for H8S (see below). |
| `ghidra/scripts` | Headless scripts: `Setup` (memory map, vectors), `Names` (apply symbols), `Dump` (decompile all), `Funcs`, `Stats`, `Dis`. |
| `ghidra/build.sh` | Regenerates `decompiled.c` and `functions.txt`. |
| `ghidra/build_boot.sh` | Regenerates `boot/decompiled.c` and `boot/functions.txt`. |
| `ghidra/project.sh` | Re-imports the firmware and the boot loader, analysed and named, into the Ghidra project `../CC100.gpr`. |
| `boot/boot.bin` | The boot loader V1.00 (flash 0x0000–0x3FFF), read off a CC100 with `cmd/memdump`. |
| `boot/symbols.txt`, `boot/decompiled.c`, `boot/functions.txt` | The same three files for the loader. |
| `boot/src/loader.c` | Hand-cleaned C of the loader: reset, wrappers, update protocol, S-records, flash programming. |
| `assets/` | ROM data cut into files (demo GP-GL job, stroke font, line types, USB descriptors, ...) by `assets/extract.py`. `assets/render_font.py` renders the stroke font to `assets/font/*.svg`. |

Readable sources by area:

| File | Area |
|------|------|
| `src/input.c` | Receive buffer, USB/serial input, escape sequences, number parsing, main command loop. |
| `src/control.c` | Query, interface, pen and tool commands; reply formatting. |
| `src/plot.c` | Drawing commands, line types, curves, factor, rotation, window, clipping, `plot_to` pipeline. |
| `src/device.c` | `F*`, `TT`, `TB` (registration marks), service commands, built-in demo. |
| `src/subsys_E.c` | Vectors, startup, cutter-offset compensation, registration geometry, stroke font, USB descriptors and requests. |
| `src/subsys_F.c` | Power, thermal model, EEPROM driver, panel, init helpers. |
| `src/subsys_G.c` | Device transform pipeline; runtime library map (soft-float, math). |
| `src/boot.c` | Reset, `main`, startup sequence, factory start `boot_wait_key`, the 0x4000 entry table, orphan routines. |
| `src/motion.c` | Motion planner, acceleration profiles, stepper interrupts, solenoid force and kick, jog. |
| `src/regmark.c` | Registration marks end to end: sensor driver, edge search, `TB` commands, calibration, geometry. |

## Firmware update and boot loader

Graphtec's Windows updater writes `cc100ver230.mot` over USB. The file has the S0 header
`main    mot`; the updater ships it as `main.mot`.

* **Handover.** The updater sends `ESC 01`. The application executes `trapa #1`, which enters a
  boot loader in flash at 0x0000–0x3FFF.
* **The loader is not in the image.** The `.mot` does not contain it and the update never
  overwrites it. The vectors and reset code at 0x0000–0x3FFF in the `.mot` are the
  stand-alone linker output, not what runs on the device.
* **The application's real interface** is the 11-pointer table at 0x4000.
* **Recovery.** Holding the standby key for more than 5 s while connecting power starts the
  loader without the application.

Details are in [`notes/update.md`](notes/update.md). The loader itself is in `boot/`: it was
read off a running plotter with `cmd/memdump`. Its USB driver, SCI0 driver and runtime library are
the same code as the application's.

## Ghidra processor module

Ghidra has no H8 support. `ghidra/H8S` starts from the H8/300H module by Shiz
(<https://codeberg.org/shiz/ghidra-h8-300>, WTFPL), with these changes:

* **H8S instructions added** in `h8s.sinc`:
  * `STM`/`LDM`
  * `STC`/`LDC`/`ANDC`/`ORC`/`XORC` on `EXR`
  * shifts and rotates by 2
  * bit operations on `@aa:16` and `@aa:32`
* **Compiler idioms modelled** so stack tracking works: `sub.w`/`add.w #imm,r7` adjusts the
  full SP, and `add.w #-n,rN` is treated as forming `&local`.
* **Upstream bugs fixed:**
  * the inverted mask in the `setb` macro
  * `rotr.w`/`rotr.l` mislabelled as `rotl`
  * the register field in `mov.l ERs,@(d:24,ERd)`
  * the function-start pattern, which matched `pop` instead of `push.l er6`
* **Branch conditions rewritten** so the decompiler can fold signed compares.
* **New compiler spec** (`h8s.cspec`) for the Renesas H8S C compiler: arguments in ER0 and ER1,
  then on the stack; result in ER0; ER2..ER6 preserved.

To rebuild:

```
ln -s "$PWD/ghidra/H8S" ~/Library/ghidra/ghidra_<version>_PUBLIC/Extensions/H8S
ghidra/build.sh            # GHIDRA=/path/to/ghidra if not Homebrew
ghidra/build_boot.sh
ghidra/project.sh          # refresh ../CC100.gpr
```

**The Ghidra project `../CC100.gpr`** holds two programs, both with the symbols applied:
* `cc100ver230.bin`, the application;
* `boot.bin`, the loader. The loader's RAM-resident flash routines are mapped at their run
  address, 0xFFB050.

Opening the project needs the H8S module installed.

## Caveats

* Nothing here has been checked on hardware.
* Statements marked TODO in the notes or sources are inferences.
* The default user unit (0.05 mm) is a factory setting in EEPROM, inferred from consistent use.
  The firmware itself supports 0.1 / 0.05 / 0.025 / 0.01 mm.
