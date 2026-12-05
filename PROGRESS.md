# Xscraf-OS — Development Progress

Rust bare-metal x86_64 kernel (`no_std`, nightly, `bootloader` 0.9, custom target
`x86_64-aether_kernel.json`). Working branch: `fix/restore-build` (uncommitted).

## Build / run / test
| Purpose | Command |
|---|---|
| Build boot image | `cargo bootimage` |
| Build + run interactively | `cargo run` — type in the QEMU window; kernel log prints in the terminal |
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
| F4 | Command history (Up/Down) | Up recalls previous command | planned |
| F5 | Serial input (type from `cargo run` terminal) | PowerShell input reaches shell | planned |
| F6 | Remove the 42 compiler warnings | Warning count drops, behavior unchanged | planned |

## Known issues / risks
- Syscall path non-functional: EFER.SCE unset, GS base 0 for `swapgs`, wrong register→arg mapping,
  return value overwritten, no user-memory copy, no capability checks.
- Task address spaces are empty PML4s (kernel not mapped) — must not be loaded into CR3.
- Physical frames are never freed (bump allocator).
- `src/process.rs` is not compiled (no `mod process;`) and references a removed constant.
- Demo / "Stage 4 test" modules print hard-coded ✓ lines; they assert nothing. The demo uses
  parent ID 1 before task 1 exists, so task 1 lists itself as its parent.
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

**Next exact step:** F4 — command history: keep the last N lines in the shell; Up/Down
(`RawKey ArrowUp/ArrowDown`) replace the current input line. Check: type cmd, Enter, Up → cmd reappears.
