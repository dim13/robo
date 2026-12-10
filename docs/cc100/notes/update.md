# Firmware update over USB

Graphtec updates the CC100 over USB with a Windows program. The update goes through a boot
loader in the first 16 KB of flash. The update file does not contain that loader and the update
never overwrites it. This note covers what the updater, its DLL, the update guide and the
application show about that loader.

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

## Plotter side

### Entry from the application

In the USB receive path (0x115C2), `ESC 01` runs:

```
0001160e  bset #5,@0xC00084    ; re-arm bulk OUT (ack the packet)
00011616  trapa #1             ; vector 9
```

* In `main.mot`, vector 9 points to an `rte` stub (0x522). With that table, `trapa #1` would
  return at once and the updater's step 1 would never get a reply.
* The updater works, so **the vector table in the plotter's flash is not the one in
  `main.mot`**.
* `trapa #1` enters a boot loader that is resident at 0x0000–0x3FFF. It runs inside the USB
  interrupt handler, with the USB controller already configured and enumerated. The loader
  keeps using it:
  1. it answers with its version;
  2. it erases the application;
  3. it receives and decodes the S-records, programs them, and checks their checksums.
* It never returns to the application. The PDF says the plotter must be power-cycled.

### Flash layout on the device

| Range | On the device | In `main.mot` |
|-------|---------------|---------------|
| 0x00000–0x003FF | the loader's vector table | the application's vectors |
| 0x00400–0x03FFF | the loader: reset, USB driver, flash programming | the reset code and wrappers at 0x400–0x719 |
| 0x04000–0x0402B | application entry table | the same |
| 0x04100–0x3FFFF | application | the same |

Consequences:

* **The entry table at 0x4000 is the application's real interface** (see `boot.md` section 2).
  * The loader's reset path calls entry 0 (`main`).
  * The loader's interrupt vectors call entries 1–9 (timers X/Y, USB, the key, the tick, and
    the four SCI0 interrupts).
  * Entry 10 (`boot_wait_key`, the factory demo/test start) is presumably chosen by the loader
    from the key state at reset.
  * This explains why the table exists although nothing in the application reads it.
* **The records below 0x4000 in `main.mot` are presumably not programmed.** They are left over
  from linking the application stand-alone; the loader cannot erase the blocks it runs from.
  In the presumed 2215 block layout (`boot.md` section 1), the loader fills EB0–EB3 and the
  application starts at EB4.
* **Recovery mode** is the loader's reset path: it sees the standby key held and stays in the
  loader instead of calling `main`. The blinking LED is the loader's.
* **A broken application is recoverable** with the recovery procedure, as long as the loader is
  intact. The update never erases the loader's blocks.
* **The calling convention is presumably the Renesas compiler's**: arguments in ER0/ER1, result
  in ER0, and ER2–ER6 preserved by the callee (see `h8s.cspec`). The application's own wrappers
  save only ER0, ER1 and ER6 around a handler; the loader's wrappers presumably do the same.
  An application from another compiler has to keep this contract at every table entry. For
  example, GCC's H8 code also clobbers ER2/ER3.

### Open questions (need the loader code)

* Exactly which address range the loader accepts. Does it skip records below 0x4000, or reject
  them?
* What its interrupt wrappers save before calling entries 1–9.
* How it chooses between `main`, `boot_wait_key` and recovery at reset. The application
  handles its own power-on key gestures, such as the demo after a 12 s hold. So the loader
  probably only decides between recovery and the application.
* What the 9-byte version string contains, and what the step-3 status codes 0 and 1 mean.
* Whether the loader checks anything else: a model ID, the `S0` header, or an image checksum.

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
