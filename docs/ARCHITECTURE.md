# AetherOS Architecture Documentation

## Overview

AetherOS is a Rust-based, bare-metal x86_64 operating system kernel. It follows a minimal, security-focused design with no_std/no_main, targeting the `x86_64-unknown-none` platform via a custom target specification.

## System Components

### 1. Boot Process
- **Bootloader**: `bootloader` crate v0.9.35 (BIOS/UEFI compatible)
- **Entry Point**: `_start` in `src/main.rs`
- **Target Spec**: `x86_64-aether_kernel.json` (no OS, no redzone, panic=abort)
- **Build Tool**: `cargo bootimage` creates bootable disk image

### 2. CPU Initialization (`src/main.rs`)
- SSE enable (CR0: clear EM, set MP; CR4: set OSFXSR, OSXMMEXCPT_ENABLE)
- GDT initialization with TSS and double-fault IST
- IDT initialization (exceptions + hardware IRQs)
- PIC initialization (8259, IRQ0/IRQ1 unmasked)
- PS/2 keyboard controller (i8042) initialization
- Enable CPU interrupts (`sti`)
- Main loop: process input queue + `hlt`

### 3. Global Descriptor Table (`src/gdt.rs`)
- Kernel code segment (64-bit)
- Task State Segment (TSS) with IST[0] for double-fault handling
- IST stack: 20 KiB static allocation (5 × 4 KiB pages)
- **Limitation**: No guard page for IST stack (requires paging)

### 4. Interrupt Descriptor Table (`src/interrupts.rs`)
- **Exceptions**: Breakpoint (int3), Double Fault (with IST)
- **Hardware IRQs**: Timer (IRQ0), Keyboard (IRQ1)
- **PIC**: Chained 8259, offsets 32/40
- **Keyboard Handler**: Reads scancode from port 0x60, enqueues to lock-free ring buffer, sends EOI immediately
- **Timer Handler**: Sends EOI only (no VGA/serial output)

### 5. Input Subsystem (`src/input.rs`)
- **ScancodeQueue**: Lock-free SPSC ring buffer (256 entries, power-of-2)
  - Producer: keyboard interrupt handler (single IRQ)
  - Consumer: main loop (single thread)
  - Atomic head/tail indices with Acquire/Release ordering
  - `UnsafeCell` for buffer + manual `Sync` impl (safe: single producer/consumer)
- **KeyboardProcessor**: `pc_keyboard` state machine (US 104-key, Scancode Set 1)
  - Runs in main loop, protected by `spin::Mutex`
  - Produces `DecodedKey::Unicode` or `DecodedKey::RawKey`

### 6. VGA Text Output (`src/vga_buffer.rs`)
- 80×25 text buffer at 0xB8000 (volatile writes)
- Colors: LightGreen on Black (configurable)
- **Features**:
  - Printable ASCII (0x20–0x7E)
  - Newline (`\n`) with scrolling
  - Tab (`\t`) → 8-column alignment
  - Backspace (0x08) → move left, clear, wrap to previous line
  - Hardware cursor via CRTC ports 0x3D4/0x3D5
- **Thread Safety**: `spin::Mutex<Writer>` + `interrupts::without_interrupts` in `_print`

### 7. Serial Output (`src/serial.rs`)
- UART 16550 at COM1 (0x3F8)
- `spin::Mutex<SerialPort>` + `interrupts::without_interrupts`
- Used for early boot logs and keyboard diagnostics

## Memory Layout (Current)

Paging is set up by the bootloader (`bootloader` 0.9, `map_physical_memory`) and extended by
`memory::init`. Each PML4 slot covers 512 GiB. Measured layout (`cargo run --features verbose-boot`):

| PML4 slot | Virtual range | Contents |
|-----------|---------------|----------|
| 0 | 0 – 512 GiB | Kernel image (~0x200000), identity map of 4 KiB–4 MiB (page 0 unmapped, so null derefs fault), VGA 0xB8000, kernel heap 0x4000_0000 (1 MiB initial, grows to 64 MiB) |
| 2 | 1 – 1.5 TiB | Boot/kernel stack (bootloader) |
| 3 | 1.5 – 2 TiB | All physical memory (offset 0x180_0000_0000, read from `BootInfo`) |
| 31 | ~15.5 TiB | Bootloader data (boot info) |
| 128–255 | 64 – 128 TiB | **User space** — private per address space; kernel asserts at boot it uses none of these |

- **Physical frames** (`frame_alloc.rs`, `memory.rs`): bitmap allocator over the bootloader's
  Usable regions; frames are zeroed on allocation, can be freed, and bad frees (double free,
  non-RAM frame, frame 0) are rejected.
- **Address spaces** (`address_space.rs`): new PML4 = kernel slots copied with the USER bit
  cleared + empty user slots; user pages are user/NX by default and never writable+executable;
  dropping an address space frees every frame it owns.
- **Kernel heap** (`memory::KernelHeap`): `linked_list_allocator` that maps more frames on
  demand up to 64 MiB; requests that cannot fit fail with null without growing the heap.
- Protections: NXE, CR0.WP, SMEP/SMAP when the CPU supports them.

## Concurrency Model

- **No preemption**: Single-threaded main loop + interrupt handlers
- **Interrupt Safety**:
  - Scancode queue: lock-free atomics (SPSC)
  - VGA/Serial: `Mutex` + `without_interrupts` (disables IRQs during critical section)
  - Keyboard processor: `Mutex` (main loop only)
  - PIC: `Mutex` (interrupt handlers + init)
- **Heap**: global allocator (spin lock); not used from interrupt handlers. Lock order heap → frame allocator.

## Security Boundaries (Current)

| Boundary | Status |
|----------|--------|
| Kernel/User mode | ✅ Ring-3 programs run (`usertest`); kernel mappings supervisor-only; SMEP/SMAP when available |
| Memory isolation | ✅ Per-program address space (user slots 128..256), W^X, NX stack, guard pages |
| Fault containment | ✅ Any exception from ring 3 terminates only the program; ring-0 faults panic |
| Syscall interface | ✅ `syscall`/`sysretq` with validated return address + RFLAGS, AC cleared on entry; user pointers range-checked and copied via the physical map; output sanitized |
| Device access control | ✅ for ring 3 (no I/O ports: `in`/`out` → #GP); kernel still uses direct port I/O |
| Capability system | ✅ Enforced on syscalls (least-privilege set per program; bounded caps for message size/destination); `CreateTask` disabled until a loader exists |

### Syscall ABI
Number in RAX; args in RDI, RSI, RDX, R10, R8, R9; result in RAX; errors negative
(-1 invalid syscall, -2 invalid argument, -3 permission, -4 out of memory, -5 not implemented,
-6 bad address). Implemented (capability needed):
`exit`(0), `write`(1, fd 1 only, ≤ 4096 B; `ConsoleWrite`), `getpid`(5), `yield`(6),
`send`(8: dest, buf, len 1..=4096; `SendMessage{dest, max_size ≥ len}`),
`receive`(9: buf, size, sender_out → length or 0; `ReceiveMessage{max_size ≥ size}`).

## Known Limitations

1. **Built-in user programs only** — no program loader (ELF) or filesystem yet; one program at a time
2. **No task switching** — tasks are records only; no register save/restore
3. **No filesystem** — storage stack not started
4. **No USB HID** — PS/2 only (laptop keyboards may not work on real hardware)
5. **Single kernel stack for ring-3 entry** — one CPU, one user program at a time
6. **No ACPI parsing** — RTC century assumed 20xx; power-off uses emulator ports
7. **Heap never shrinks** — grown heap pages stay mapped

## Build & Test Commands

```bash
cargo build                      # compile (0 warnings expected)
cargo bootimage                  # build bootable image
cargo run                        # boot in QEMU; type in the window or this terminal
cargo run --features verbose-boot  # same, with detailed boot diagnostics

powershell -ExecutionPolicy Bypass -File test_keyboard.ps1           # keyboard → shell
powershell -ExecutionPolicy Bypass -File test_keyboard_extended.ps1  # shift, caps, backspace, tab
powershell -ExecutionPolicy Bypass -File test_memory.ps1             # memtest (26 checks)
powershell -ExecutionPolicy Bypass -File test_memory.ps1 -Accel tcg -Cpu max   # with SMEP/SMAP
powershell -ExecutionPolicy Bypass -File test_usermode.ps1           # ring-3 programs, attacks, capabilities (17 checks)
```

## QEMU Configuration (Test Scripts)

- Memory: 128 MiB
- Accelerator: WHPX (Windows Hypervisor Platform)
- Serial: file output (`qemu_serial.log`, keyboard tests) or TCP localhost:5556 / 5557 (memory / user-mode tests)
- Display: None (headless)
- Monitor: TCP localhost:5555 for `sendkey` injection (keyboard tests)
- No reboot on panic (`-no-reboot`)

## Development Roadmap (High-Level)

| Stage | Focus | Status |
|-------|-------|--------|
| 1 | Baseline: boot, interrupts, input, VGA, serial | ✅ Done |
| 2 | Kernel correctness: exception handling, input buffering | ✅ Done |
| 3 | Security: threat model, capability design, user/kernel split | ✅ User/kernel split + capability enforcement |
| 4 | Memory: paging, heap, allocator, diagnostics | ✅ Done (`memtest`) |
| 5 | Storage: drivers, filesystem, validation | 📋 Planned |
| 6 | Terminal/Shell: line editor, commands | ✅ Done |
| 7 | Graphics: framebuffer, compositor, desktop | 📋 Planned |
| 8 | Usability: services, packages, recovery | 📋 Planned |
| 9 | Testing/Hardening: automated tests, stress, fuzzing | 📋 Planned |

## File Index

```
src/
├── main.rs           # Entry point, init sequence, main loop (keyboard + serial → shell)
├── gdt.rs            # GDT, TSS, double-fault IST
├── interrupts.rs     # IDT, PIC, exception/IRQ handlers (timer, keyboard, COM1)
├── input.rs          # Lock-free scancode/serial queues, serial escape decoder
├── vga_buffer.rs     # VGA text writer, RAM shadow, scrollback (PgUp/PgDn)
├── serial.rs         # UART 16550 output, serial_debug! (verbose-boot)
├── shell.rs          # Line editor, history, commands
├── power.rs          # shutdown / reboot
├── rtc.rs            # CMOS real-time clock (date/time)
├── memory.rs         # Paging init, frame allocator, growable kernel heap
├── frame_alloc.rs    # Frame bitmap (pure logic, host-testable)
├── address_space.rs  # Per-task address spaces (user slots 128..256)
├── memtest.rs        # `memtest` self-test
├── usermode.rs       # ring-3 entry/exit, fault containment, built-in programs, `usertest`
├── syscall.rs        # syscall entry stub, dispatch, user-pointer validation
├── task.rs, ipc.rs, scheduler.rs, context_switch.rs  # partly implemented (see PROGRESS.md)
└── demo.rs, stage4_test.rs  # boot-time demos (narration only with verbose-boot)
```

## References

- [Rust OSDev: Bare Bones](https://os.phil-opp.com/bare-bones/)
- [x86_64 crate docs](https://docs.rs/x86_64/)
- [pc-keyboard crate docs](https://docs.rs/pc-keyboard/)
- [Intel SDM Vol. 3A](https://www.intel.com/content/www/us/en/developer/articles/technical/intel-sdm.html)