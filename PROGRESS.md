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

Tests print `[TEST] PASS` / `[TEST] FAIL: ...` and set the exit code (0 = pass).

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
| F9 | Scrollback (PageUp/PageDown) | Earlier output viewable after it scrolls off | ✅ done |
| P1 | Faster screen scrolling (measure first) | Measured time for `help` output drops | ✅ done (800 → 301 ms) |
| M1 | Reusable physical frame allocator (free, double-free detection, zero on alloc) | Alloc/free returns to baseline; bad frees rejected | ✅ done |
| M2 | Address spaces: kernel mapped supervisor-only, private user slots, map/unmap/destroy | CR3 switch works; destroy frees all frames | ✅ done |
| M3 | Growable kernel heap (1 MiB → up to 64 MiB) | 4 MiB allocation succeeds | ✅ done |
| M4 | `memtest` automation + docs roadmap update | Script PASS on qemu64 and max | ✅ done |
| U1 | Syscall plumbing: EFER.SCE, per-CPU GS area, guarded kernel stack (TSS.rsp0), correct entry stub, RIP/RFLAGS validation | Boots; tests pass | ✅ done |
| U2 | Run a built-in program in ring 3 and return to the shell (`usertest`) | Syscall result + exit code correct | ✅ done |
| U3 | User faults terminate the program, not the kernel | Kernel-memory access, privileged instr, NX jump all contained | ✅ done |
| U4 | Safe `write` syscall (validated user pointers) | Ring-3 hello prints; kernel pointer refused | ✅ done |
| U5 | `test_usermode.ps1` | PASS on both CPU setups | ✅ done |

## Known issues / risks
- Capabilities are enforced for syscalls; `CreateTask` stays disabled (no program loader) and
  `Read`/`Alloc`/`Free` return -NotImplemented.
- User programs are built-in test programs only (no program loader / ELF, no filesystem).
- One program at a time; no task switching (programs are tasks, but run to completion).
- Tasks store raw PML4 frames (`create_address_space` leaks them by design until tasks own an `AddressSpace`).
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

18. **F9 scrollback** — `vga_buffer.rs`: 200-line ring (`static`, zero-initialized → .bss, 32 KiB,
    no heap) receives each line scrolled off the top. PageUp/PageDown move one screen (24 lines);
    on entry the live screen is saved and the hardware cursor hidden; an inverted
    `-N lines PgUp/PgDn` indicator shows in the bottom-right. Any output or typed key restores the
    live screen first (output is never drawn into the history view). Lock order WRITER → SCROLLBACK.
    Bug found by the test and fixed before completion: PageDown back to offset 0 cleared the offset
    before calling `return_to_live()`, which then did nothing.
    *Verified* via QEMU monitor sendkey + VGA dumps: live → PgUp (-24) → PgUp (-41, clamped at the
    boot banner) → PgDn (-17) → PgDn → live screen **byte-identical** to before (chars + colors);
    PgUp then typing `echo after` → live screen with correct output. 0 warnings; both tests PASS.
    *Observed*: screen output is slow under WHPX — each scroll reads+writes all 2000 VGA cells
    (each an emulated MMIO exit), so 4×`help` took > 300 ms to draw. Candidate for P1.

19. **P1 faster screen output** — *Baseline*: host-timed `help` (11 lines, each scrolling the
    screen) from send to next prompt over COM1, 20 runs after warm-up: WHPX median **799 / 797 ms**
    (two runs), TCG 46.8 ms. Cause: every VGA-memory access is an emulated exit under WHPX; each
    scrolled line did ~2000 VGA reads + 2000 writes + 80 reads (scrollback) + a 4-port cursor update
    per character. Change (`vga_buffer.rs`): `Writer.shadow` RAM copy of the screen (initialised
    from the real screen); all reads come from it; `put()` writes a VGA cell only if it changed;
    hardware cursor updated once per printed string instead of per character.
    *After*: WHPX median **301.1 / 301.6 ms** (2.65× faster), TCG 31.4 ms. Cost: +4000 B in the
    `WRITER` static. Script: scratchpad `bench_print.ps1` (not in repo).
    *Verified*: VGA dumps after 3×`help` correct (no stray cells, one color), PgUp/PgDn restore
    byte-identical, `clear` correct, `abc`+4×Backspace+`x` → `xscraf> x`; 0 warnings; tests PASS.
    Remaining per-line cost is mostly the full-screen rewrite on scroll and polled serial output;
    VGA hardware scrolling (CRTC start address) could cut it further — not done (bigger change).

**Checkpoint (units 18–19):** scrollback (PgUp/PgDn) and 2.65× faster screen output. All tests
pass, 0 warnings. Nothing committed.

20. **M1 physical frame allocator** — measured layout first (verbose diagnostic now in
    `memory::init`): PML4[0] kernel code/identity/heap, [2] boot stack, [3] physical map, [31]
    bootloader data. New `src/frame_alloc.rs` (pure logic, host-tested): bitmap, 1 bit per frame,
    `alloc`/`free` with errors `DoubleFree` / `NotFreeable` / `OutOfRange`; lowest freed frame is
    reused first. `memory.rs`: `PhysFrameAllocator` puts the bitmap in usable RAM, reserves frame 0
    and the bitmap, zeroes every frame on allocation (no data leaks between owners), only frees
    frames inside Usable regions; API `alloc_frame` / `free_frame` / `frame_stats`. Replaces the
    bump allocator. `mem` shows physical used/free. *Verified*: host test (incl. no duplicates,
    reserved never returned, baseline restored); `mem` 264 frames used = 256 heap + bitmap + 5 task
    PML4s + 2 heap tables.
21. **M2 address spaces** — new `src/address_space.rs`: `AddressSpace::new` copies kernel PML4
    slots with USER cleared; user pages only in slots 128..256 (64–128 TiB; `memory::init` asserts the
    kernel uses none of them); `map_user_page` (zeroed frame, USER, NX unless executable, refuses W+X,
    unaligned, kernel/out-of-range, double map), `unmap_user_page`, `translate`, `activate`; `Drop`
    frees all owned leaf frames (tagged with page-table BIT_9) and tables. `create_address_space`
    now returns a loadable PML4. New `memtest` shell command (`src/memtest.rs`, 23 checks).
    *Verified*: `memtest` PASS 23/23 twice in a row (whpx default CPU), on `-cpu qemu64`, and on
    `-cpu max` under TCG with **SMEP=true SMAP=true** (stac/clac path). Includes CR3 switch with
    timer IRQs serviced inside the new space, isolation between two spaces, exact frame-count
    restore. Note: WHPX cannot run `-cpu max` (QEMU: `WHPX: Unexpected VP exit code 4`, before
    kernel output) — QEMU limitation, so `-cpu max` is tested under TCG.

**Checkpoint (units 20–21):** frames are reusable and zeroed; address spaces are loadable,
isolated and fully freed. 0 warnings. Nothing committed.

22. **M3 growable heap** — `memory::KernelHeap` (replaces `LockedHeap`; same
    `linked_list_allocator`, no new dependency): on allocation failure maps more zeroed frames after
    the heap top in kernel PML4 slot 0 (shared by all address spaces) and `extend`s; ≥256 KiB steps,
    max 64 MiB. **Bug found by watching `mem` (test passed but was too weak) and fixed**: a request
    larger than the remaining room first grew the heap to the full 64 MiB, then failed — one bad
    request permanently consumed 64 MiB of RAM. Now requests that cannot fit fail without growing;
    test tightened to require an unchanged heap size. *Verified*: 4 MiB alloc grows heap
    1024 → 5128 KiB (physical +4112 KiB = 1026 pages + 2 tables), every page written/read, memory
    returned on free, second run reuses it (no growth); >64 MiB request → null, heap unchanged.
23. **M4 automation + docs** — `test_memory.ps1` (boots QEMU, runs `memtest` over COM1/TCP,
    PASS only if `memtest: PASS` and no `[FAIL]`; `-Accel`/`-Cpu` options). `docs/ARCHITECTURE.md`
    rewritten where stale (memory layout table with measured PML4 slots, heap, security boundaries,
    limitations, commands, file index; roadmap: Memory ✅, Shell ✅, Security next).
    *Verified*: `test_memory.ps1` PASS 26/26 on WHPX default CPU, `-Cpu qemu64`, `-Accel tcg -Cpu max`
    (SMEP/SMAP on); negative run (WHPX `-cpu max`, kernel never boots) → FAIL, exit 1. Keyboard
    tests PASS. 0 warnings in normal and `verbose-boot` builds.

**Checkpoint (units 22–23): Stage 4 (memory) complete.** Remaining memory hardening, not
required for user mode: guard page for the double-fault IST stack; heap never shrinks.

24. **U1 syscall plumbing** — audit found: EFER.SCE never set (#UD), `KernelGsBase` = 0 so the
    entry stub wrote to address 0, syscall number not passed and args in wrong registers, result
    overwritten by `pop rax`, misaligned stack at `call`, TSS.rsp0 unset (first ring-3 interrupt would
    triple-fault), no RIP check before `sysretq` (SYSRET flaw), AC not cleared on entry (user could
    disable SMAP for the kernel). Changes: `memory::alloc_kernel_stack` (region 0x5000_0000, shared
    slot 0, unmapped guard page below each stack); `gdt.rs` TSS uses guarded stacks for the
    double-fault IST (fixes the unguarded-IST limitation) and RSP0 (64 KiB); boot order now
    memory → GDT → syscall; `syscall.rs` rewritten entry: `swapgs`, per-CPU `CpuLocal`
    {user_rsp, kernel_rsp}, `SyscallFrame` passed by pointer, result written to frame, 16-byte
    alignment, `sysretq`; dispatch requires RCX in `USER_START..USER_END` (panics for now →
    U3 will kill the program), sanitizes RFLAGS (clears IOPL/NT/RF/AC/VM, forces IF); SFMASK adds
    AC; Linux register ABI; errors returned as negative values.
    *Verified*: boots (stack tops 0x5000_6000 DF, 0x5001_7000 RSP0); temporary forced kernel stack
    overflow → page fault → **double fault reported on the new guarded IST stack** (no reboot),
    then the test command was removed; 0 warnings; keyboard tests PASS; `test_memory.ps1` PASS on
    whpx, qemu64, tcg+max. *Not yet exercised*: the entry stub itself (needs ring-3 code → U2).

25. **U2 first ring-3 program** — new `src/usermode.rs`: built-in position-independent test
    program (`global_asm!`, copied into user memory, never executed from the kernel image);
    `run_program` builds an `AddressSpace` (code page R-X at USER_START+4 MiB filled via the physical
    map; 16 KiB stack RW-NX with guard page), switches CR3, `enter_user` saves a resume point
    (callee-saved regs + RFLAGS + RSP), zeroes all GPRs, `iretq` to ring 3 with IF=1. `exit` syscall
    → `exit_from_syscall` → `resume_kernel` (undoes `swapgs`, restores resume point) → returns the
    code; CR3 restored, address space dropped. Timer handler counts ticks whose saved CS has RPL 3
    (`USER_TIMER_TICKS`) = direct proof that TSS.rsp0 works. New shell command `usertest`.
    The program checks: getpid = 1, invalid syscall 99 = -1, RBX preserved across syscalls; exits 42.
    *Verified*: `usertest` PASS 3× in a row (whpx, 4 ring-3 timer interrupts each, frame count
    unchanged after each run), on `-cpu qemu64` and on `-accel tcg -cpu max` (SMEP+SMAP, 24 ticks);
    shell keeps working afterwards. First run had a too-short spin (0 ticks on a later run) →
    switched to counting real ring-3 ticks and lengthened the spin. 0 warnings; all tests PASS.

**Checkpoint (units 24–25):** syscall path fixed and exercised from real ring-3 code; programs
start, make syscalls, take interrupts, exit and are fully freed. Nothing committed.

26. **U3 user faults contained** — `interrupts.rs`: handlers for #DE, #OF, #BR, #UD, #NM, #TS,
    #NP, #SS, #GP, #MF, #AC, #XM (previously unhandled → double fault → panic) and #PF; if the saved
    CS has RPL 3 → `usermode::kill_from_exception` records vector/RIP/error/CR2 in atomics and
    jumps to the resume point; ring 0 → panic as before. `syscall_dispatch` invalid-RCX now
    `kill_from_syscall` (no kernel panic). `usermode.rs`: `Outcome::{Exited, Killed(Fault)}`,
    8 attack programs + `self_test`; `usertest` now runs the suite.
    *Verified*: `usertest` PASS 10/10 — basic (exit 42, ring-3 ticks), readkernel → #PF at
    0x40000000, kernelexec → #PF at 0x210000, writecode → #PF on own code page, nxjump → #PF on stack,
    cli → #GP, `in al,0x60` → #GP, ud2 → #UD, syscall at USER_END-2 → killed (invalid return
    address, SYSRET flaw blocked), all memory freed; same on `-cpu qemu64`, `-accel tcg -cpu max`
    (SMEP+SMAP) and twice in a row. Temporary kernel `ud2` command → still panics ("invalid opcode
    in kernel"), command removed. 0 warnings; all other tests PASS.

27. **U4 safe `write` + fail-closed syscalls** — `syscall.rs`: `write(1, buf, len)` (≤ 4096 B):
    `check_user_range` (no overflow, inside USER_START..USER_END, every page present + USER in the
    *active* address space via new `address_space::active_user_phys`) for the whole buffer first,
    then `copy_from_user` copies through the physical map (kernel never dereferences user pointers;
    IF=0 + one CPU, so no check/use race); output sanitized to printable ASCII + `
` (no terminal
    escape injection into the host console). New error `BadAddress` (-6). **Security decision**:
    `CreateTask` (unbounded frame + task-record allocation per call, no permission check → memory
    exhaustion from ring 3), `SendMessage`/`ReceiveMessage` (no capability checks, no data copy) now
    return -NotImplemented to user programs until capabilities are enforced; `Read`/`Alloc`/`Free`
    (pretended success) return -NotImplemented. Programs `hello`, `badptr` added.
    *Verified*: `Hello from ring 3! ?[2J` printed (ESC → '?'), write returned 24; kernel pointer,
    wraparound, crossing USER_END, unmapped page, running off the stack top → -6; fd 2 → -2;
    CreateTask → -5. `usertest` 12/12.
28. **U5 `test_usermode.ps1`** — runs `usertest` over COM1/TCP; PASS needs `usertest: PASS`, no
    `[FAIL]`, the sanitized hello line, **no raw ESC byte** in serial output, and the shell still
    answering afterwards. *Mutation test*: kernel temporarily let ESC through → script FAILED with
    both "not sanitized" and "raw ESC" (file restored byte-identical with `cmp`).
    *Verified (final code)*: 0 warnings (normal + verbose-boot); keyboard tests PASS; memory test
    PASS on whpx and tcg+max; user-mode test PASS on whpx, qemu64, tcg+max (SMEP+SMAP).

**Checkpoint (units 26–28): user mode works and is contained.** Ring-3 programs run with their
own address space, make validated syscalls, take interrupts, and every tested escape attempt is
stopped without affecting the kernel. Nothing committed.

29. **S1 capability enforcement + IPC syscalls re-enabled** — `task.rs`: `permits(held, request)`
    replaces exact-equality matching (bounded caps permit smaller requests: send size + exact
    destination, receive size, I/O port subrange, alloc bytes, CPU budget; read/write ranges keep
    the overflow-safe `range_covers`); new `ConsoleWrite` cap; `remove_task`, `task_permits`,
    `task_exists`. `ipc.rs`: `destroy_queue`, `has_queue`, `receive_fitting` (an oversized message
    stays queued). `usermode.rs`: every program runs as a real task (child of task 1) with an
    explicit least-privilege capability list; task record + queue removed when it ends.
    `syscall.rs`: `require(cap)` → -3 PermissionDenied (checked before touching arguments);
    `write` needs `ConsoleWrite`; `getpid` returns the real task ID; `send(dest, buf, len)` and
    `receive(buf, size, sender_out)` implemented with kernel copies (`copy_to_user` requires
    present + USER + WRITABLE pages; destinations validated before dequeuing). `CreateTask` stays
    disabled (no loader, so a child could never run). New programs `ipc`, `nocaps`, `capbounds`.
    *Host test*: 21 asserts on `permits` (incl. overflow bypass, inverted port range) PASS.
    *Mutation test*: `require()` forced to allow → nocaps, capbounds, ipc-check FAIL (restored).
    *Verified*: 0 warnings (normal + verbose); keyboard PASS; memory 26/26 (whpx, tcg+max);
    user-mode 17/17 on whpx, qemu64, tcg+max.

**Next exact step:** pick the next batch with the user. Candidates: user programs as real tasks + preemptive switching (register
save/restore on timer), a program loader (ELF) + simple read-only filesystem.
