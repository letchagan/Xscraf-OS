# Xscraf-OS — Development Progress

Rust bare-metal x86_64 kernel (`no_std`, nightly, `bootloader` 0.9, custom target
`x86_64-aether_kernel.json`). Working branch: `fix/restore-build` (uncommitted).

## Build / run / test
| Purpose | Command |
|---|---|
| Build boot image | `cargo bootimage` |
| Build + run interactively | `cargo run` — type in the QEMU window or in this terminal (serial console) |
| Run with detailed boot log | `cargo run --features verbose-boot` (memory-init steps, demo/self-test narration) |
| Keyboard regression test | `powershell -ExecutionPolicy Bypass -File .\test_keyboard.ps1` |
| Extended keyboard test | `powershell -ExecutionPolicy Bypass -File .\test_keyboard_extended.ps1` |

Tests print `[TEST] PASS` / `[TEST] FAIL: ...` and set the exit code.

## Current state (verified 2026-12-05)
- Builds; boots to `[READY]` in QEMU on `-cpu qemu64` and `-cpu max`.
- Working: GDT/TSS/IST, IDT (breakpoint, page fault, double fault, timer, keyboard), 8259 PIC,
  PS/2 keyboard via lock-free scancode queue, VGA text + serial log, paging (bootloader
  physical-memory offset, null page unmapped), 1 MiB kernel heap, SMEP/SMAP when CPU supports them.
- Present but inactive: task manager, IPC queues, scheduler (preemptive switching disabled —
  no register save/restore yet), syscall handlers (unreachable — no ring 3).

## Feature roadmap (one at a time)
| # | Feature | Acceptance check | Status |
|---|---|---|---|
| F1 | Shell prompt + line editor (Backspace limited to typed input; `help`, `clear`, `echo`; hide raw key names) | Backspace can't erase output; commands run; keyboard tests pass | ✅ done |
| F1b | `shutdown`/`exit`/`quit`/`poweroff` and `reboot`/`restart` commands | QEMU closes on shutdown; OS reboots | ✅ done |
| F2 | Caps Lock (reported as typing lowercase) | Extended test shows `CAPS` | ✅ done (test bug) |
| F3 | `uptime`, `mem`, `tasks` commands | Correct values printed | ✅ done |
| F4 | Command history (Up/Down) | Up recalls previous command | ✅ done |
| F5 | Serial input (type from `cargo run` terminal) | PowerShell input reaches shell | ✅ done |
| F6 | Remove the 42 compiler warnings | Warning count drops, behavior unchanged | ✅ done (0 warnings) |
| F8 | Quiet boot log (details behind `verbose-boot` feature) | Fewer serial lines before prompt; errors still shown | ✅ done (194 → 21 lines) |
| F7 | `date` / `time` command (CMOS RTC) | Prints current date/time matching host clock | ✅ done |
| F9 | Scrollback (PageUp/PageDown) | Earlier output viewable after it scrolls off | next |
| S1 | Fix syscall entry path | Ring-3 test program can make a syscall and return | planned |

## Known issues / risks
- Syscall path non-functional: EFER.SCE unset, GS base 0 for `swapgs`, wrong register→arg mapping,
  return value overwritten, no user-memory copy, no capability checks.
- Task address spaces are empty PML4s (kernel not mapped) — must not be loaded into CR3.
- Physical frames are never freed (bump allocator).
- `src/process.rs` is not compiled (no `mod process;`) and references a removed constant.
- Demo / "Stage 4 test" modules print hard-coded ✓ lines; they assert nothing (narration now only
  with `--features verbose-boot`).
- `docs/` design documents describe intended design, not all of it is implemented.

## Development log (this branch)
1. **Build fixed** — 5 compile errors (`syscall.rs`, `task.rs`, `context_switch.rs`).
2. **Boot fixed** — physical-memory offset read from `BootInfo` (was hard-coded wrong → triple
   fault); SMEP/SMAP gated on CPUID (hung on `qemu64`); preemptive switching disabled (loaded empty
   PML4 into CR3 → crash; IRQ-context locking/printing).
3. **Test scripts** — repo path from `$PSScriptRoot`; only stop own QEMU; PASS/FAIL verdict.
4. **Memory** — page-table frames from the real frame allocator (previously heap *virtual* address
   used as physical → corrupted a random page); page 0 unmapped.
5. **Page-fault handler** — logs CR2/error/RIP, flags null derefs, panics cleanly (verified with a
   temporary null read, since removed).
6. **`cargo run`** — QEMU with `-serial stdio -accel whpx -accel tcg -m 128M -no-reboot`.
7. **Docs** — removed obsolete stage plans/summaries (`IMPLEMENTATION_SUMMARY`, `QUICK_REFERENCE`,
   `README_STAGE3/4`, `STAGE3_SUMMARY`, `STAGE4_COMPLETE`, `STAGE4_PROGRESS`; recoverable from
   commit `3cab58d`).
8. **F1 shell** — new `src/shell.rs`: `xscraf> ` prompt, fixed 71-byte line buffer (no heap, never
   wraps), Backspace only removes typed characters, Tab → one space, control chars ignored;
   commands `help`, `clear`, `echo`. `vga_buffer.rs`: `clear_screen()`. `main.rs`: keys routed to the
   shell; raw keys (arrows, modifiers) logged to serial only (removed `is_modifier_key`).
   *Verified* by typing via QEMU monitor + dumping VGA memory: `ab` + 6×Backspace + `x` → line
   `xscraf> x` (prompt intact); `help`/`echo hi there`/`clear` output correct; both keyboard tests PASS.
9. **F1b power commands** — new `src/power.rs`. Shutdown writes the emulator ACPI PM ports
   (0x604/0xB004/0x4004) **only when CPUID reports a hypervisor** (those ports aren't standard on
   real hardware), waits briefly, else halts with "safe to turn off". Reboot = i8042 `0xFE` pulse,
   fallback empty-IDT triple fault. `cargo run` no longer passes `-no-reboot` so `reboot` restarts
   instead of closing QEMU (test scripts keep it).
   *Verified*: `shutdown` (whpx), `exit`/`quit` (tcg), `poweroff` (whpx) → QEMU exited by itself;
   `reboot` → second boot banner + `[READY]`; both keyboard tests PASS.
10. **F2 Caps Lock** — kernel was correct; the extended test sent `sendkey capslock`, which QEMU
    rejects (`invalid parameter: capslock`), so the key never arrived and the old "pass" was untested.
    Test now sends `caps_lock` and hard-checks the typed sequence contains `CAPSoff`. *Verified*:
    kernel log `CapsLock, C, A, P, S, CapsLock, o, f, f`; extended test PASS.
11. **F3 info commands** — `uptime` (ticks → ms using the BIOS-default PIT rate 1193182/65536 Hz;
    the PIT is never reprogrammed, so old "10 ms tick" claims were wrong), `mem` (heap used/free/total
    via `memory::heap_stats`, usable RAM from the boot memory map via `memory::usable_memory_bytes`),
    `tasks` (`task::list_tasks`, with a note that switching is disabled).
    *Verified* on screen: uptime 17.41 s / 317 ticks after ≈17 s; RAM 124 MiB of 128 MiB; heap
    2 KiB used / 1024 KiB; 5 tasks listed. Both keyboard tests PASS.

12. **F4 history** — `shell.rs`: fixed 16-entry ring buffer (no heap), skips empty lines and
    immediate duplicates; Up/Down replace only the typed input; Down past newest restores the draft.
    `main.rs` forwards raw keys to `shell.handle_raw_key`. *Verified* on screen: `echo one`,
    `echo two` ×2, Up Up Enter → ran `echo one` (dedupe works); `dr` Up Down → `xscraf> dr`.
    Both keyboard tests PASS.

13. **F5 serial console** — `interrupts.rs`: COM1 IRQ4 handler drains the UART FIFO (direct port
    reads, no lock, bounded 16 iterations) into `input::SERIAL_RX_QUEUE`; PIC mask now unmasks IRQ4.
    `input.rs`: `SerialDecoder` (CR/LF/CRLF → Enter, BS/DEL → Backspace, `ESC [ A/B` → Up/Down,
    other bytes/sequences ignored). `shell.rs`: all output goes to VGA **and** serial (`out!`/`outln!`).
    `main.rs`: removed per-key `[KEYBOARD]` and `[SHELL] exec` debug lines (they cluttered the
    terminal console); idle loop now checks queues with interrupts off then `enable_and_hlt` (fixes
    a lost-wakeup race that could delay input up to one 55 ms tick).
    Tests now check the shell's echoed result (`unknown command: CAPSoff (` etc.) — stronger
    end-to-end checks; a negative run confirmed they fail on wrong input.
    *Verified*: over a TCP-backed serial port, `echo hello serial`, `abc`+3×DEL+`echo bs ok`,
    `ESC[A` history recall and `shutdown` (QEMU exited) all worked; both keyboard tests PASS.
    *Not verified by me*: typing in an interactive Windows console under `cargo run` (needs a human).

14. **F6 warnings 42 → 0** — removed 10 unused imports and 3 dead locals; capabilities that the
    demo/`CreateTask` built but never granted (code had `// TODO: grant_capability`) are now granted
    via new `task::grant_capability()` (small behavior change: they are stored, still never checked);
    unfinished scaffolding kept and marked item-by-item `#[allow(dead_code)] // not wired up yet`
    (`context_switch.rs` module-wide). *Verified*: `cargo build` 0 warnings; all tests PASS.
15. **Security: capability range check overflow** — `CapabilitySet::has_capability` used plain
    `a + s` for Read/Write ranges; in release builds `{addr: 0x1800, size: u64::MAX}` wrapped and was
    granted against a held 0x1000..0x2000 range. New `range_covers()` uses `checked_add` and fails
    closed. *Verified* with a host-compiled test (8 asserts, incl. reproducing the old bypass).
    Not exploitable today (nothing calls the check yet) but it is the core of the capability model.

16. **F8 quiet boot log** — new `serial_debug!` macro (`serial.rs`) prints only with the new
    `verbose-boot` Cargo feature (arguments still type-checked). Demo/self-test narration and the
    step-by-step `[MEM]` lines use it; kept: `[ OK ]` milestones, SMEP/SMAP support, paging summary,
    all errors/exceptions; added a `[MEM] WARNING` if the null page were ever mapped.
    The quiet log exposed a hidden bug: `[DEMO] Send failed: Destination task has no message queue`
    on **every boot** — task IDs start at 1 but nothing created the init task, so Logger/Worker were
    tasks 1/2 while the demo, self-tests and syscall fallbacks all assume init=1, Logger=2, Worker=3.
    Fix: `task::init()` registers task 1 (kernel init, no parent, PML4 = current CR3). This also fixes
    "task 1 lists itself as its parent". `tasks` shows `-` as the root's parent.
    *Measured* (serial log until prompt, same QEMU args): 194 lines / 6735 B → 21 lines / 888 B.
    *Verified*: verbose build shows `From task 2: Hello, Worker!`; `tasks` lists 1 (parent `-`) + 2–6
    (parent 1); `cargo build` and `--features verbose-boot` 0 warnings; both keyboard tests PASS.

17. **F7 `date`/`time`** — new `src/rtc.rs`: reads CMOS 0x70/0x71 with interrupts off, waits for
    update-not-in-progress, re-reads until two reads agree (bounded loops), decodes BCD/binary and
    12/24-hour per status register B, validates ranges (returns `None` instead of garbage).
    Assumes years 2000–2099 (century register needs ACPI FADT, not parsed). No time zone: QEMU's RTC
    is UTC by default. *Verified*: `date` printed `2026-12-05 18:38:07`, host UTC `18:38:12` captured
    ~4 s later by the script; host-compiled decode test 13 asserts PASS (12 AM/PM, binary mode,
    out-of-range, all-0xFF "no RTC"); 0 warnings; both keyboard tests PASS; `shutdown` still works.

**Checkpoint (units 16–17):** boot log 194 → 21 lines; fixed a demo IPC failure present on every
boot (missing init task); new `date`/`time` command. All tests pass, 0 warnings. Nothing committed.

**Next exact step:** F9 — scrollback: keep a ring of lines that scroll off the VGA screen and let
PageUp/PageDown view them (any typing returns to the live view); verify via QEMU sendkey + VGA dump.
