# Firmware update over USB

Graphtec updates the CC100 over USB with a Windows program. The update goes through a boot
loader in the first 16 KB of flash. The update file does not contain that loader and the update
never overwrites it. This note covers the updater, its DLL, the update guide, and the loader
itself, which was read off a plotter with `cmd/memdump`.

## Sources

The update package 2.30 (`fw_update/`, not tracked: Graphtec's own files):

| File | Date in zip | SHA-256 |
|------|-------------|---------|
| `VerupEnglish.exe` | 2004-03-12 | `3e3dc9ab…837185` |
| `GITKUSBP.dll` | 2004-08-11 | `8ae179f4…5a7971` |
| `main.mot` | 2005-09-27 | `adabb6a1…ecbf01` |
| `CC100 firmware update.pdf` | 2004-12-28 | `8b74366e…4be0b6` |

* `main.mot` is byte-identical to `docs/cc100ver230.mot`.
* The two zips (`CC10V230.ZIP`, `CC100v230.zip`) hold the same three program files. Only the
  second has the PDF.

The package stays out of the repository: `fw_update/` is listed in `.gitignore`. Everything
needed to update a plotter without it is described under "Updating without the Windows
updater" below.

The two Windows binaries are 32-bit x86 PE files built with MSVC/MFC 4.2. They were decompiled
with Ghidra's stock x86 analysis and the `Dump.java` script from `ghidra/scripts`:

```
analyzeHeadless /tmp/proj p -import VerupEnglish.exe \
    -scriptPath ghidra/scripts -postScript Dump.java verup.c -deleteProject
```

## Update procedure (from the PDF)

1. Put the three files into one folder.
2. Connect USB and power, and switch the plotter on with the standby key.
3. Run `VerupEnglish.exe` and click through to "Version Upgrade".
4. When the update finishes, the standby LED blinks. Then disconnect power.

**Recovery after a failed update:**
1. Connect power **while holding the standby key for more than 5 s**. The standby LED blinks.
2. Disconnect power.
3. Run the update again.

## Host side

### `GITKUSBP.dll`

It exports one function, `GITK_OpenUsb(?, pipe, flags)`. It returns a `CreateFile` handle, or
`INVALID_HANDLE_VALUE`.

1. **OS check.** It needs Windows 98 or later, or NT 5 (Windows 2000) or later.
2. **Find the plotter.** It enumerates device interfaces with `SetupDiGetClassDevs`:
   * on NT: class {A5DCBF10-6530-11D2-901F-00C04FB951ED} (`GUID_DEVINTERFACE_USB_DEVICE`);
   * on Windows 9x: Graphtec's {4801E3B2-66A1-4785-8D5C-DEDC47D54049}.
3. **Check the manufacturer** (NT only). It opens each interface and reads the IEEE 1284
   device ID with `DeviceIoControl` 0x16000C. It accepts the first interface whose
   `MANUFACTURER:` field is `Granite Peak`, `Graphtec` or `Wishblade Inc.` (case-insensitive).
   The CC100's own ID is `MANUFACTURER:Graphtec;MODEL:CC100-20;CLASS:PRINTER;...`.
4. **Open a pipe.** It opens `<interface path>\.%02d` with the pipe number:
   * pipe 00 is bulk OUT (endpoint 1);
   * pipe 01 is bulk IN (endpoint 2).

   These are the endpoints the application uses for GP-GL. Graphtec's printer driver must be
   installed; no other driver is needed.

### `VerupEnglish.exe`

It opens pipe 00 for writing and pipe 01 for reading, then runs this exchange:

| Step | Host → plotter | Plotter → host | Updater's reaction |
|------|----------------|----------------|--------------------|
| 1 | `1B 01` (`ESC 01`) | up to 9 bytes, a text string | shows "Boot Version: …" |
| 2 | `43 43 31 56 45 52 55 50` (`CC1VERUP`) | 1 byte | 0: continue. Anything else: "Flash Erase Error". No reply: "Error: ReadFile()". |
| 3 | `main.mot`, in 1024-byte writes | 1 byte | 2: "Flash Write Error". 3: "Check Sum Error". Anything else, or no reply: "Upgrade completed". |

* **What step 3 sends.**
  * The `.mot` goes out verbatim, CR/LF line ends included, as a C string. A NUL byte would
    truncate it.
  * The host does not parse or check the records. Address filtering, decoding and checksums
    are all done on the plotter.
* **Step 2 erases the flash before any data has been sent.** An update interrupted after step 2
  leaves no application. The recovery procedure covers this case.
* **No handshake between chunks.** The host relies on USB flow control: the plotter NAKs bulk
  OUT while it programs.
* The file name `main.mot` is fixed.
* The program's internal name is `CC1VERUP`, the same as the step-2 command.

### Where things are in the binaries

For re-analysis. The addresses are the binaries' default image bases.

| Binary | Address | What |
|--------|---------|------|
| `VerupEnglish.exe` | 0x401830 | "Version Upgrade" button handler: the whole exchange above |
| | 0x401F00, 0x401F60 | number-to-string helpers for the progress display |
| | 0x404234 | `"Boot Version:"` |
| | 0x404244 | `"CC1VERUP"` |
| | 0x404214 | `"main.mot"` |
| `GITKUSBP.dll` | 0x10001140 | `GITK_OpenUsb`, export ordinal 1 |
| | 0x1000F378, 0x1000F388 | device interface class GUIDs (NT, 9x) |
| | 0x100130A0 | pipe suffix format `"\.%02d"` |
| | 0x100130A8–0x100130D8 | accepted manufacturers and the `"MANUFACTURER:"` key |

`VerupEnglish.exe` calls `GITK_OpenUsb(0)` for the OUT handle and `GITK_OpenUsb(0, 1, 0)` for
the IN handle. All transfers are plain `WriteFile`/`ReadFile`, with no overlapped I/O and no
time-outs of its own.

### Updating without the Windows updater

The protocol needs nothing Windows-specific. Any USB host library can drive it; `usb.Open` in
this repository already opens the right endpoints.

**The loader looks like the application on USB.** Both images carry the same descriptors:
* device 0B4D:110A, bcdDevice 1.00, 64-byte endpoint 0;
* one configuration, self-powered, 32 mA;
* interface class 07 (printer), subclass 01, protocol 02 (bidirectional);
* bulk OUT endpoint 0x01 and bulk IN endpoint 0x82, 64 bytes each.

The only difference is the string descriptors: the loader has none (iProduct 0, while the
application's is 1). A host can use that to tell which mode the plotter is in.

**Sequence:**

1. Open the device and claim interface 0.
2. Write `1B 01` as one 2-byte transfer.
   * The running application acts on `ESC 01` only when both bytes arrive in the same packet.
   * In update mode (key recovery), the loader waits for exactly these two bytes.
3. Read the reply: 9 bytes, `V1.00    `.
   * In application mode the plotter first has to switch to the loader. A time-out of a few
     seconds is enough.
4. Write `CC1VERUP` (8 bytes, no terminator).
   * **From here on, the application is gone.** Any byte that differs makes the loader hang
     silently; only a power cycle helps.
5. Read 1 byte, the erase result.
   * 0 means continue; 1 means the erase failed.
   * The erase covers 8 blocks with verify and retries. Its duration was not measured, so
     allow a generous time-out.
6. Write the S-record file, in chunks of any size.
   * The loader blocks bulk OUT while it programs, so writes simply stall.
   * Use long time-outs or retry on time-out. Do not abort: a partial image leaves the plotter
     in update mode.
7. Read 1 byte, the result: 0 = done, 2 = flash write error, 3 = checksum error.
   * The loader only answers after it has seen the terminating record (`S7`/`S8`/`S9`).
   * After an error, it first drains the rest of the input.
8. Ask the user to power-cycle the plotter. On success the standby LED blinks.

**Check the file before step 4**, because the loader does not:
* it has a terminating record;
* the hex is upper case;
* every record checksum is right;
* data records are in ascending address order;
* no data at or above 0x4000 starts right after a gap on an address ending in 0x7F or 0xFF;
* the entry table at 0x4000–0x4008 is not all 0xFF.

Data below 0x4000 is ignored, so it does no harm.

**Recovery** works with the same sequence:
1. Power on with the standby key held for more than 5 s.
2. Release it. The LED blinks.
3. Start at step 1.

Pressing the key while the loader waits for `ESC 01` starts the factory demo/test instead.

## Boot loader

The loader was read from a CC100 with `cmd/memdump`.
* Size and version: 16 384 bytes, SHA-256 `b85067d5…b8b540e0`, version string `V1.00    `.
* Files in `../boot/`:
  * the dump, `boot.bin`;
  * its symbols and raw decompilation (`ghidra/build_boot.sh`);
  * hand-cleaned C, `src/loader.c`.
* The Ghidra project `../../CC100.gpr` contains it as `boot.bin`. The flash routines that run
  from RAM are mapped at their run address, 0xFFB050.

**Most of the loader is shared with the application.** About half of the code is
instruction-for-instruction the same as the application's, only at other addresses: the USB
driver (`usb_isr`, endpoint 0, standard/class/vendor requests, bus reset), the SCI0 driver,
`hw_init_bus_ports`, the reply buffer, `_INITSCT` and the division routines. `loader.c` lists
the pairs. The loader-specific parts are:
* reset;
* the wrappers;
* the update protocol;
* the S-record receiver;
* the flash routines;
* a few unused hex-dump helpers for SCI0.

### Layout

| Range | Content |
|-------|---------|
| 0x0000–0x01FF | Vector table: the loader's own. |
| 0x0400–0x04F7 | `reset` |
| 0x04F8–0x057B | vector 9 (`trapa #1`): update entry from the application |
| 0x058C–0x090D | interrupt wrappers and empty `rte` stubs |
| 0x1000–~0x33C0 | S-record receiver, update protocol, USB driver, key and LED handling, `_INITSCT` (0x3336) |
| ~0x33C0–0x35DF | constants: IEEE 1284 ID (0x33CF, the same as the application's), version reply `V1.00    ` (0x3422), section tables |
| 0x35E0–0x3C35 | flash erase, program and delay routines. They are copied to RAM 0xFFB050 before use, because the flash cannot be read while it is being programmed. |

The code style matches the application: the same Renesas compiler, with no optimization.

### Reset (0x400)

1. Sets SP to 0xFFEFB0, masks interrupts, and writes SCKCR (0xFFFDE6) = 0 and LPWRCR
   (0xFFFDEC) = 3.
2. **The key is pressed** (port 0xFFFFBE bit 0 = 0): `key_held_long` (0x2540) polls the key
   5000 times with a software delay between polls. The PDF calls this "more than 5 seconds".
   * Held throughout: it waits for the release and enters **update mode**.
   * Let go earlier: it continues with step 3.
3. **Application check:** if any of the first three table entries (0x4000, 0x4004, 0x4008)
   reads 0xFFFFFFFF, the application is missing, so the loader enters **update mode**. There
   is no other check: no checksum and no version.
4. Otherwise it calls `@0x4000` (the application's `main`) with SP = 0xFFEFB0 (minus the
   pushed ER6) and interrupts masked. If `main` returns, the loader falls through into update
   mode.

**Update mode** sets the mode flag 0xFFFFC0 = 1, initialises its own USB stack and runs the
protocol below with "wait for `ESC 01`" first.

### Interrupt wrappers

Vectors 18 (IRQ2, key), 40 and 44 (TPU X/Y), 64 (TMR tick), 80–83 (SCI0) and 104 (USB) have
wrappers of this form:

```
push.l er6; mov.l sp,er6; stm.l (er0-er1),@-sp
mov.b @0xFFFFC0,r0l        ; update mode?
beq app
jsr <loader handler>       ; USB and SCI: the loader's own; X, Y, key and tick: hang
ba out
app: mov.l @(0x4000+4n),er0; jsr @er0
out: ldm.l @sp+,(er0-er1); pop.l er6; rte
```

* In application mode, every handler is called through the table at 0x4000 (entries 1–9).
* **Only ER0, ER1 and ER6 are saved.** An application handler must preserve ER2–ER5 itself,
  like a Renesas C function.
* All other vectors are bare `rte` stubs in the loader as well.

### Vector 9: update entry from the application

The application's `ESC 01` handler re-arms bulk OUT and executes `trapa #1`. The loader's
vector 9 (0x4F8) then:

1. stops modules: MSTPCRA |= 0x3F and MSTPCRB bit 7 is set;
2. disables IRQs (IER 0xFFFE14 = 0);
3. sets the mode flag;
4. re-runs its C section init (`_INITSCT`) and takes over the configured USB controller
   without re-enumerating it. The reset path instead does a full USB init (0x2996);
5. enables interrupts and runs the protocol, skipping the wait for `ESC 01` because the host
   has just sent it.

It never returns.

### Update protocol (0x22CA)

1. Copies the flash routines to RAM and resets the 256-byte receive ring (0xFFC01B).
   * Bulk OUT data is read by the loader's USB handler only. The SCI0 handlers in update mode
     only track an escape sequence, **so there is no serial update path**.
   * Flow control: bulk OUT interrupts are disabled while the ring holds more than 0xC0 bytes.
2. **Update mode only:** waits for `ESC 01`.
   * While it waits, the standby LED blinks (port 0xFFFF09 bit 3, toggled every 30 000 polls).
   * **Pressing the key in this state** turns USB off, clears the mode flag and calls entry 10
     (`boot_wait_key`), the factory demo and test start.
3. Replies with the 9 bytes `V1.00    `.
4. Reads `CC1VERUP` byte by byte. **Any wrong byte:** the loader drains its input and hangs
   without replying; the updater shows "Error: ReadFile()". A power cycle restarts in
   application mode if an application is present, otherwise in update mode.
5. Erases blocks EB4–EB11 (0x4000–0x3FFFF):
   * with the standard H8S/2215 sequence: FLMCR1 0xFFFFA8 SWE/ESU/E/EV, EBR1/EBR2
     0xFFFFAA/AB, and the watchdog as a time-out guard;
   * erase-verifying each block and retrying up to 100 times. Each erase pulse is
     `spin_delay(50)`. `spin_delay(n)` is n × `spin_nop(1000)`, and `spin_nop(n)` is n loops of
     ten `inc`/`dec`, so roughly n µs.
   * Port 0xFFFF09 bit 2 is pulsed and 0xFFFDB4 bit 3 is held while flash is being written.
     Their purpose is unknown.

   Blocks EB0–EB3 (the loader) are never erased. Reply: 0 = success, 1 = erase failed (then
   hang).
6. Receives S-records (0x103C):
   * Bytes below 0x0E are skipped, so CR/LF do not matter.
   * `S0`–`S3` are parsed and their data is checksummed. `S0` data is ignored, so there is no
     header or model check.
   * A checksum mismatch returns −3, reply **3**.
   * Data goes into a 128-byte page buffer (0xFFC1F6, pre-filled with 0xFF). When an address
     reaches the next page, the full page is programmed, but **only if the page address is
     ≥ 0x4000**: everything below is dropped silently.
   * Programming uses the standard program/program-verify algorithm:
     * pulses of 30 for the first 6 tries, then 200;
     * an additional-programming pulse of 10 during the first 6 tries;
     * at most 1000 tries per page.
   * A programming failure returns −2, reply **2**.
   * The `S0` data is read and checksummed but not stored.
   * Hex digits must be upper case: `hex_digit` maps anything that is not `0`–`9` as `c − 55`.
   * After an error the loader drains the rest of the file before replying.
   * Any other record type (`S7`/`S8`/`S9`) programs the last page and ends with reply **0**.
7. **After success** the standby LED blinks at 500 ms for ever (the PDF's step 12). After an
   error the loader hangs.

### Chip-level fallback: USB boot mode

The MCU is the **USB boot version** of the H8S/2215, HD64F2215**U**. Its mask-ROM boot mode,
selected by the mode pins at reset, receives a programming routine over USB instead of SCI.
This works without the Graphtec loader:
* a plotter whose loader at 0x0000–0x3FFF is damaged can still be reflashed;
* the loader itself can be replaced.

Requirements:
* access to the MD pins. SW1 has two positions that the software never reads; they are the
  obvious candidates. Otherwise it needs a board modification;
* a host that speaks the boot-mode protocol, for example Renesas FDT or a re-implementation
  following the hardware manual.

Not tried. Restore `boot.bin` together with the application to get back to the factory state.

### Constraints on an application image

* **Records must be in ascending address order.** The page buffer only moves forward: a record
  for an earlier page writes outside the buffer. A later visit to an already programmed page
  would program it twice.
* **Gaps are fine,** with one quirk. Unwritten bytes in a page stay 0xFF. But the new page
  base is computed from `addr + 1`. When a jump over a gap lands on the **last byte of a page**
  (`addr % 128 == 127`), the base becomes the next page and that byte is written before the
  buffer, so it is lost. Contiguous data never triggers this. A section should not start at an
  address ending in 0x7F or 0xFF after a gap.
* **Upper-case hex only.**
* **Only 0x4000–0x3FFFF counts.** Vectors and reset code in the image are ignored.
* **The entry table at 0x4000:**
  * entries 0–2 must not be 0xFFFFFFFF;
  * `main` (entry 0) is called once. If it returns, the loader enters update mode.
* **Handlers (entries 1–9) are called with `jsr`** from the wrappers above. They return with
  `rts` and must preserve ER2–ER5.
* **Entry 10** is called from update mode with USB off and interrupts enabled.
* **To be updatable without the key procedure**, the application must execute `trapa #1` on
  `ESC 01`.

## Reading the loader

The application's service command `f` replies with any memory byte, flash included (`device.md`,
lowercase service commands). `cmd/memdump` unlocks service mode with `FPGRFCC1` and reads
0x0000–0x3FFF into `boot.bin`:

```
go run ./cmd/memdump -o boot.bin                 # loader
go run ./cmd/memdump -from 0x4000 -n 0x3c000     # application, to compare with main.mot
```

* It only reads, one command per byte.
* Service mode ends with `TT` or a power cycle.
* The Rust port's `mem_peek` does not map flash, so the simulator answers 0 for these
  addresses. The real firmware reads them directly.
