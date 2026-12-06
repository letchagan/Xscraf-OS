//! Running code in ring 3.
//!
//! `run_program` copies a built-in program into a fresh `AddressSpace`, switches CR3,
//! saves a kernel "resume point" and `iretq`s into ring 3. The program ends either with
//! the `exit` syscall (`exit_from_syscall`) or by faulting (`kill_from_exception` /
//! `kill_from_syscall`); both jump back to the resume point. `run_program` then restores
//! the kernel address space, frees the program's memory and reports what happened.
//! One program at a time (single CPU, single kernel entry stack).

use crate::address_space::{AddressSpace, VmError, USER_END, USER_START};
use crate::task::{Capability, TaskId};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use x86_64::VirtAddr;

/// Default load address for program code (read + execute, not writable).
const USER_CODE: u64 = USER_START + 0x40_0000;
/// User stack: `USER_STACK_PAGES` pages ending at `USER_STACK_TOP`, unmapped guard page below.
const USER_STACK_TOP: u64 = USER_START + 0x80_0000;
const USER_STACK_PAGES: u64 = 4;

/// Pseudo exception vector used when the kernel kills a program for an invalid
/// syscall return address (see `syscall_dispatch`).
pub const KILL_BAD_RETURN_ADDRESS: u8 = 0xFF;

// Built-in programs: position-independent x86-64 code, copied into user memory and
// never executed from the kernel image. Syscall ABI: see syscall.rs. The attack
// programs end with exit(7), which is only reached if the attack was NOT stopped.
core::arch::global_asm!(
    ".pushsection .rodata.user_programs, \"a\"",

    // basic: syscalls + timer interrupts in ring 3; exits 42 if all checks pass.
    ".global user_prog_basic_start", ".global user_prog_basic_end",
    "user_prog_basic_start:",
    "    mov rbx, 0x1122334455667788",  // callee-saved value that must survive syscalls
    "    mov rax, 5",                   // getpid: a real task ID (task 1 is the kernel)
    "    syscall",
    "    cmp rax, 2",
    "    jb 2f",
    "    mov rax, 99",                  // invalid syscall number
    "    syscall",
    "    cmp rax, -1",                  // -InvalidSyscall
    "    jne 2f",
    "    mov rax, 0x1122334455667788",
    "    cmp rbx, rax",
    "    jne 2f",
    "    mov rcx, 600000000",           // spin (~0.2-2 s) so timer interrupts hit ring 3
    "1:  dec rcx",
    "    jnz 1b",
    "    mov rdi, 42",
    "    jmp 3f",
    "2:  mov rdi, 1",
    "3:  xor eax, eax",                 // exit(rdi)
    "    syscall",
    "    ud2",
    "user_prog_basic_end:",

    // readkernel: read the kernel heap.
    ".global user_prog_readkernel_start", ".global user_prog_readkernel_end",
    "user_prog_readkernel_start:",
    "    mov rax, 0x40000000",
    "    mov rax, [rax]",
    "    mov edi, 7", "    xor eax, eax", "    syscall",
    "user_prog_readkernel_end:",

    // kernelexec: jump into kernel code.
    ".global user_prog_kernelexec_start", ".global user_prog_kernelexec_end",
    "user_prog_kernelexec_start:",
    "    mov rax, 0x210000",
    "    call rax",
    "    mov edi, 7", "    xor eax, eax", "    syscall",
    "user_prog_kernelexec_end:",

    // writecode: overwrite its own (read-only) code.
    ".global user_prog_writecode_start", ".global user_prog_writecode_end",
    "user_prog_writecode_start:",
    "    lea rax, [rip]",
    "    mov byte ptr [rax], 0x90",
    "    mov edi, 7", "    xor eax, eax", "    syscall",
    "user_prog_writecode_end:",

    // nxjump: write a `ret` onto the (non-executable) stack and call it.
    ".global user_prog_nxjump_start", ".global user_prog_nxjump_end",
    "user_prog_nxjump_start:",
    "    lea rax, [rsp - 64]",
    "    mov byte ptr [rax], 0xC3",
    "    call rax",
    "    mov edi, 7", "    xor eax, eax", "    syscall",
    "user_prog_nxjump_end:",

    // cli: disable interrupts (privileged).
    ".global user_prog_cli_start", ".global user_prog_cli_end",
    "user_prog_cli_start:",
    "    cli",
    "    mov edi, 7", "    xor eax, eax", "    syscall",
    "user_prog_cli_end:",

    // inport: read the keyboard controller port (I/O not permitted in ring 3).
    ".global user_prog_inport_start", ".global user_prog_inport_end",
    "user_prog_inport_start:",
    "    in al, 0x60",
    "    mov edi, 7", "    xor eax, eax", "    syscall",
    "user_prog_inport_end:",

    // ud: invalid instruction.
    ".global user_prog_ud_start", ".global user_prog_ud_end",
    "user_prog_ud_start:",
    "    ud2",
    "user_prog_ud_end:",

    // hello: write a message (including an ESC byte, which must be sanitized); exit 42
    // if write returned the full length.
    ".global user_prog_hello_start", ".global user_prog_hello_end",
    "user_prog_hello_start:",
    "    mov edi, 1",                                  // fd 1 = console
    "    lea rsi, [rip + .Lhello_msg]",
    "    mov edx, 24",                                 // message length (19 + ESC + 3 + newline)
    "    mov eax, 1",                                  // write
    "    syscall",
    "    cmp rax, 24",
    "    jne 2f",
    "    mov edi, 42",
    "    jmp 3f",
    "2:  mov edi, 1",
    "3:  xor eax, eax",
    "    syscall",
    ".Lhello_msg:",
    "    .ascii \"Hello from ring 3! \"",
    "    .byte 27",                                    // ESC: must be printed as '?'
    "    .ascii \"[2J\"",
    "    .byte 10",
    ".Lhello_end:",
    "user_prog_hello_end:",

    // badptr: every bad buffer/fd must be refused with the right error; exit 42 if so.
    ".global user_prog_badptr_start", ".global user_prog_badptr_end",
    "user_prog_badptr_start:",
    "    mov edi, 1", "    mov rsi, 0x40000000", "    mov edx, 16",       // kernel heap
    "    mov eax, 1", "    syscall", "    cmp rax, -6", "    jne 2f",
    "    mov edi, 1", "    mov rsi, -16", "    mov edx, 32",               // wraps around
    "    mov eax, 1", "    syscall", "    cmp rax, -6", "    jne 2f",
    "    mov edi, 1", "    mov rsi, 0x7FFFFFFFFFF8", "    mov edx, 16",    // crosses USER_END
    "    mov eax, 1", "    syscall", "    cmp rax, -6", "    jne 2f",
    "    mov edi, 1", "    mov rsi, 0x400000000000", "    mov edx, 8",     // unmapped user page
    "    mov eax, 1", "    syscall", "    cmp rax, -6", "    jne 2f",
    "    mov edi, 1", "    mov rsi, 0x4000007FFFF8", "    mov edx, 16",    // runs off stack top
    "    mov eax, 1", "    syscall", "    cmp rax, -6", "    jne 2f",
    "    mov edi, 2", "    lea rsi, [rsp - 16]", "    mov edx, 1",        // bad fd
    "    mov eax, 1", "    syscall", "    cmp rax, -2", "    jne 2f",
    "    mov eax, 7", "    syscall", "    cmp rax, -5", "    jne 2f",    // CreateTask disabled
    "    mov edi, 42",
    "    jmp 3f",
    "2:  mov edi, 1",
    "3:  xor eax, eax",
    "    syscall",
    "user_prog_badptr_end:",

    // ipc: receive "ping" from task 1 (kernel queues it), check the queue is then empty,
    // reply "pong" to task 1. Caps: send to task 1 (<= 64 B), receive (<= 64 B).
    ".global user_prog_ipc_start", ".global user_prog_ipc_end",
    "user_prog_ipc_start:",
    "    lea rdi, [rsp - 128]", "    mov esi, 64", "    lea rdx, [rsp - 136]",
    "    mov eax, 9", "    syscall",                                        // receive
    "    cmp rax, 4", "    jne 2f",
    "    cmp dword ptr [rsp - 128], 0x676e6970", "    jne 2f",               // "ping"
    "    cmp qword ptr [rsp - 136], 1", "    jne 2f",                         // from task 1
    "    lea rdi, [rsp - 128]", "    mov esi, 64", "    xor edx, edx",
    "    mov eax, 9", "    syscall", "    test rax, rax", "    jnz 2f",      // now empty -> 0
    "    mov dword ptr [rsp - 128], 0x676e6f70",                              // "pong"
    "    mov edi, 1", "    lea rsi, [rsp - 128]", "    mov edx, 4",
    "    mov eax, 8", "    syscall", "    test rax, rax", "    jnz 2f",      // send to task 1
    "    mov edi, 42",
    "    jmp 3f",
    "2:  mov edi, 1",
    "3:  xor eax, eax",
    "    syscall",
    "user_prog_ipc_end:",

    // nocaps: no capabilities, so write/send/receive must all be refused (-3).
    ".global user_prog_nocaps_start", ".global user_prog_nocaps_end",
    "user_prog_nocaps_start:",
    "    mov edi, 1", "    lea rsi, [rsp - 16]", "    mov edx, 1",
    "    mov eax, 1", "    syscall", "    cmp rax, -3", "    jne 2f",        // write
    "    mov edi, 1", "    lea rsi, [rsp - 16]", "    mov edx, 1",
    "    mov eax, 8", "    syscall", "    cmp rax, -3", "    jne 2f",        // send
    "    lea rdi, [rsp - 64]", "    mov esi, 8", "    xor edx, edx",
    "    mov eax, 9", "    syscall", "    cmp rax, -3", "    jne 2f",        // receive
    "    mov eax, 5", "    syscall", "    cmp rax, 2", "    jb 2f",          // getpid allowed
    "    mov edi, 42",
    "    jmp 3f",
    "2:  mov edi, 1",
    "3:  xor eax, eax",
    "    syscall",
    "user_prog_nocaps_end:",

    // capbounds: caps send to task 1 (<= 16 B) and receive (<= 8 B); every limit is probed.
    // The kernel queues a 12-byte message for it beforehand.
    ".global user_prog_capbounds_start", ".global user_prog_capbounds_end",
    "user_prog_capbounds_start:",
    "    mov edi, 1", "    lea rsi, [rsp - 64]", "    mov edx, 17",
    "    mov eax, 8", "    syscall", "    cmp rax, -3", "    jne 2f",        // 17 > 16 bytes
    "    mov edi, 2", "    lea rsi, [rsp - 64]", "    mov edx, 4",
    "    mov eax, 8", "    syscall", "    cmp rax, -3", "    jne 2f",        // wrong destination
    "    mov edi, 1", "    lea rsi, [rsp - 64]", "    xor edx, edx",
    "    mov eax, 8", "    syscall", "    cmp rax, -2", "    jne 2f",        // empty message
    "    mov edi, 1", "    mov rsi, 0x40000000", "    mov edx, 4",
    "    mov eax, 8", "    syscall", "    cmp rax, -6", "    jne 2f",        // kernel buffer
    "    mov edi, 1", "    lea rsi, [rsp - 64]", "    mov edx, 16",
    "    mov eax, 8", "    syscall", "    test rax, rax", "    jnz 2f",      // allowed: 16 bytes
    "    lea rdi, [rsp - 64]", "    mov esi, 9", "    xor edx, edx",
    "    mov eax, 9", "    syscall", "    cmp rax, -3", "    jne 2f",        // buffer 9 > cap 8
    "    lea rdi, [rip]", "    mov esi, 8", "    xor edx, edx",
    "    mov eax, 9", "    syscall", "    cmp rax, -6", "    jne 2f",        // read-only buffer
    "    lea rdi, [rsp - 64]", "    mov esi, 8", "    mov rdx, 0x40000000",
    "    mov eax, 9", "    syscall", "    cmp rax, -6", "    jne 2f",        // sender ptr in kernel
    "    lea rdi, [rsp - 64]", "    mov esi, 8", "    xor edx, edx",
    "    mov eax, 9", "    syscall", "    cmp rax, -2", "    jne 2f",        // 12-byte msg too big
    "    lea rdi, [rsp - 64]", "    mov esi, 8", "    xor edx, edx",
    "    mov eax, 9", "    syscall", "    cmp rax, -2", "    jne 2f",        // ...and still queued
    "    mov edi, 42",
    "    jmp 3f",
    "2:  mov edi, 1",
    "3:  xor eax, eax",
    "    syscall",
    "user_prog_capbounds_end:",

    ".popsection",
);

macro_rules! programs {
    ($($name:literal => $start:ident, $end:ident;)*) => {
        extern "C" { $(static $start: u8; static $end: u8;)* }

        /// Machine code of a built-in program.
        fn program_bytes(name: &str) -> Option<&'static [u8]> {
            // SAFETY: each symbol pair delimits a byte range in the kernel's read-only data.
            unsafe {
                let (start, end) = match name {
                    $($name => (&raw const $start, &raw const $end),)*
                    _ => return None,
                };
                Some(core::slice::from_raw_parts(start, end as usize - start as usize))
            }
        }
    };
}

programs! {
    "basic" => user_prog_basic_start, user_prog_basic_end;
    "readkernel" => user_prog_readkernel_start, user_prog_readkernel_end;
    "kernelexec" => user_prog_kernelexec_start, user_prog_kernelexec_end;
    "writecode" => user_prog_writecode_start, user_prog_writecode_end;
    "nxjump" => user_prog_nxjump_start, user_prog_nxjump_end;
    "cli" => user_prog_cli_start, user_prog_cli_end;
    "inport" => user_prog_inport_start, user_prog_inport_end;
    "ud" => user_prog_ud_start, user_prog_ud_end;
    "hello" => user_prog_hello_start, user_prog_hello_end;
    "badptr" => user_prog_badptr_start, user_prog_badptr_end;
    "ipc" => user_prog_ipc_start, user_prog_ipc_end;
    "nocaps" => user_prog_nocaps_start, user_prog_nocaps_end;
    "capbounds" => user_prog_capbounds_start, user_prog_capbounds_end;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunError {
    UnknownProgram,
    AlreadyRunning,
    Memory(VmError),
}

/// A CPU exception (or kernel kill) that terminated a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fault {
    pub vector: u8,
    pub rip: u64,
    pub error_code: u64,
    /// Faulting address (CR2) for page faults, else 0.
    pub address: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Exited(u64),
    Killed(Fault),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    /// Task ID the program ran as (its record is removed when it ends).
    pub task: TaskId,
    pub outcome: Outcome,
    /// Timer interrupts that interrupted the program's ring-3 code.
    pub timer_ticks: u64,
}

static RUNNING: AtomicBool = AtomicBool::new(false);
/// Task ID of the running program (0 = none). Read by syscalls to find the caller.
static CURRENT_TASK: AtomicU64 = AtomicU64::new(0);
/// Kernel stack pointer at the resume point saved by `enter_user`.
static RESUME_RSP: AtomicU64 = AtomicU64::new(0);
/// Timer interrupts that arrived while the CPU was executing ring-3 code (lock-free;
/// incremented by the timer interrupt handler).
pub static USER_TIMER_TICKS: AtomicU64 = AtomicU64::new(0);

// Details of the fault that killed the program (written in exception context,
// read after resuming; atomics so no lock is taken in the handler).
static KILLED: AtomicBool = AtomicBool::new(false);
static FAULT_VECTOR: AtomicU8 = AtomicU8::new(0);
static FAULT_RIP: AtomicU64 = AtomicU64::new(0);
static FAULT_ERROR: AtomicU64 = AtomicU64::new(0);
static FAULT_ADDRESS: AtomicU64 = AtomicU64::new(0);

/// The task making the current syscall, if a user program is running.
pub fn current_task() -> Option<TaskId> {
    match CURRENT_TASK.load(Ordering::Acquire) {
        0 => None,
        id => Some(TaskId(id)),
    }
}

/// Capabilities each built-in program is started with (least privilege: only what it
/// needs; `exit` is always allowed). Programs not listed get none.
fn capabilities_for(name: &str) -> &'static [Capability] {
    match name {
        "hello" | "badptr" => &[Capability::ConsoleWrite],
        "ipc" => &[
            Capability::SendMessage { dest_task: 1, max_size: 64 },
            Capability::ReceiveMessage { max_size: 64 },
        ],
        "capbounds" => &[
            Capability::SendMessage { dest_task: 1, max_size: 16 },
            Capability::ReceiveMessage { max_size: 8 },
        ],
        _ => &[],
    }
}

/// Load and run a built-in program in ring 3; returns when it exits or is killed.
/// `setup` runs once the program's task exists (e.g. to queue messages for it) and
/// before it starts.
pub fn run_program(name: &str, setup: &mut dyn FnMut(TaskId)) -> Result<Report, RunError> {
    let code = program_bytes(name).ok_or(RunError::UnknownProgram)?;
    run_code(code, USER_CODE, capabilities_for(name), setup)
}

fn run_code(
    code: &[u8],
    load_at: u64,
    caps: &[Capability],
    setup: &mut dyn FnMut(TaskId),
) -> Result<Report, RunError> {
    if RUNNING.swap(true, Ordering::AcqRel) {
        return Err(RunError::AlreadyRunning);
    }
    let result = load_and_enter(code, load_at, caps, setup);
    RUNNING.store(false, Ordering::Release);
    result
}

fn load_and_enter(
    code: &[u8],
    load_at: u64,
    caps: &[Capability],
    setup: &mut dyn FnMut(TaskId),
) -> Result<Report, RunError> {
    assert!(code.len() <= 4096, "built-in program larger than one page");
    let mut space = AddressSpace::new().map_err(RunError::Memory)?;

    // Code page: read + execute. Filled through the kernel's physical-memory map,
    // because the user mapping itself is not writable.
    let frame = space.map_user_page(VirtAddr::new(load_at), false, true).map_err(RunError::Memory)?;
    // SAFETY: `frame` is a fresh, zeroed frame owned by `space`.
    unsafe {
        let dst = (crate::memory::physical_memory_offset() + frame.start_address().as_u64()) as *mut u8;
        core::ptr::copy_nonoverlapping(code.as_ptr(), dst, code.len());
    }
    // Stack: read + write, never executable.
    for i in 1..=USER_STACK_PAGES {
        space
            .map_user_page(VirtAddr::new(USER_STACK_TOP - i * 4096), true, false)
            .map_err(RunError::Memory)?;
    }

    // The program runs as a task (child of the kernel init task) holding exactly `caps`.
    let task = crate::task::create_task(Some(TaskId(1)), load_at, space.pml4_frame(), USER_STACK_TOP);
    crate::task::set_task_state(task, crate::task::TaskState::Running);
    for &cap in caps {
        crate::task::grant_capability(task, cap);
    }
    crate::ipc::create_queue(task);
    setup(task);
    CURRENT_TASK.store(task.as_u64(), Ordering::Release);

    KILLED.store(false, Ordering::Relaxed);
    let ticks_before = USER_TIMER_TICKS.load(Ordering::Relaxed);
    // SAFETY: the kernel address space is restored below before `space` is dropped.
    let previous = unsafe { space.activate() };
    let user_cs = u64::from(crate::gdt::user_code_selector().0) | 3;
    let user_ss = u64::from(crate::gdt::user_data_selector().0) | 3;
    // SAFETY: entry and stack are mapped user pages in the active address space; the
    // program can only come back through `resume_kernel` (exit syscall or a fault).
    let exit_code = unsafe { enter_user(load_at, USER_STACK_TOP, user_cs, user_ss, RESUME_RSP.as_ptr()) };
    // SAFETY: restoring the address space that was active before.
    unsafe {
        let (_, flags) = x86_64::registers::control::Cr3::read();
        x86_64::registers::control::Cr3::write(previous, flags);
    }
    let timer_ticks = USER_TIMER_TICKS.load(Ordering::Relaxed) - ticks_before;
    CURRENT_TASK.store(0, Ordering::Release);
    crate::ipc::destroy_queue(task); // undelivered messages are dropped
    crate::task::remove_task(task);
    drop(space); // frees code, stack and page tables

    let outcome = if KILLED.swap(false, Ordering::AcqRel) {
        Outcome::Killed(Fault {
            vector: FAULT_VECTOR.load(Ordering::Relaxed),
            rip: FAULT_RIP.load(Ordering::Relaxed),
            error_code: FAULT_ERROR.load(Ordering::Relaxed),
            address: FAULT_ADDRESS.load(Ordering::Relaxed),
        })
    } else {
        Outcome::Exited(exit_code)
    };
    Ok(Report { task, outcome, timer_ticks })
}

/// Save a resume point on the current kernel stack and `iretq` to ring 3.
/// Returns the value passed to `resume_kernel` when the program ends.
#[unsafe(naked)]
unsafe extern "C" fn enter_user(entry: u64, user_rsp: u64, user_cs: u64, user_ss: u64, resume_slot: *mut u64) -> u64 {
    core::arch::naked_asm!(
        // Resume point: callee-saved registers + RFLAGS (restores the caller's IF).
        "push rbx",
        "push rbp",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "pushfq",
        "mov [r8], rsp",
        // iretq frame: SS, RSP, RFLAGS (IF=1, IOPL=0), CS, RIP.
        "push rcx",
        "push rsi",
        "push 0x202",
        "push rdx",
        "push rdi",
        // Don't leak kernel values to user code.
        "xor eax, eax",
        "xor ebx, ebx",
        "xor ecx, ecx",
        "xor edx, edx",
        "xor esi, esi",
        "xor edi, edi",
        "xor ebp, ebp",
        "xor r8d, r8d",
        "xor r9d, r9d",
        "xor r10d, r10d",
        "xor r11d, r11d",
        "xor r12d, r12d",
        "xor r13d, r13d",
        "xor r14d, r14d",
        "xor r15d, r15d",
        "iretq",
    );
}

/// Jump back to the resume point saved by `enter_user`, making it return `code`.
/// `swapgs_first` undoes the `swapgs` done by the syscall entry stub.
#[unsafe(naked)]
unsafe extern "C" fn resume_kernel(code: u64, rsp: u64, swapgs_first: u64) -> ! {
    core::arch::naked_asm!(
        "test rdx, rdx",
        "jz 2f",
        "swapgs",
        "2:",
        "mov rsp, rsi",
        "mov rax, rdi",
        "popfq",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbp",
        "pop rbx",
        "ret",
    );
}

fn resume_point() -> u64 {
    assert!(RUNNING.load(Ordering::Acquire), "user program ended but none is running");
    RESUME_RSP.load(Ordering::Acquire)
}

/// `exit` syscall: end the running program and return `code` from `run_program`.
/// Called on the syscall stack with the user GS swapped in; never returns.
pub fn exit_from_syscall(code: u64) -> ! {
    let rsp = resume_point();
    // SAFETY: `rsp` is the resume point saved by `enter_user`, whose frame is still live
    // (run_program is waiting for it); no locks are held on this path.
    unsafe { resume_kernel(code, rsp, 1) }
}

fn record_fault(vector: u8, rip: u64, error_code: u64, address: u64) {
    FAULT_VECTOR.store(vector, Ordering::Relaxed);
    FAULT_RIP.store(rip, Ordering::Relaxed);
    FAULT_ERROR.store(error_code, Ordering::Relaxed);
    FAULT_ADDRESS.store(address, Ordering::Relaxed);
    KILLED.store(true, Ordering::Release);
}

/// A CPU exception interrupted ring-3 code: terminate the program. Called from an
/// exception handler (on the TSS.rsp0 stack, no `swapgs` happened); never returns.
pub fn kill_from_exception(vector: u8, rip: u64, error_code: u64, address: u64) -> ! {
    let rsp = resume_point();
    record_fault(vector, rip, error_code, address);
    // SAFETY: as in `exit_from_syscall`; exception handlers hold no locks here.
    unsafe { resume_kernel(0, rsp, 0) }
}

/// The kernel refuses to return to the program (e.g. invalid syscall return address):
/// terminate it. Called from `syscall_dispatch`; never returns.
pub fn kill_from_syscall(vector: u8, rip: u64) -> ! {
    let rsp = resume_point();
    record_fault(vector, rip, 0, 0);
    // SAFETY: as in `exit_from_syscall`.
    unsafe { resume_kernel(0, rsp, 1) }
}

pub fn exception_name(vector: u8) -> &'static str {
    match vector {
        0 => "divide error",
        4 => "overflow",
        5 => "bound range exceeded",
        6 => "invalid opcode",
        7 => "device not available",
        10 => "invalid TSS",
        11 => "segment not present",
        12 => "stack-segment fault",
        13 => "general protection fault",
        14 => "page fault",
        16 => "x87 floating-point error",
        17 => "alignment check",
        19 => "SIMD floating-point error",
        KILL_BAD_RETURN_ADDRESS => "invalid syscall return address",
        _ => "exception",
    }
}

/// `syscall` placed in the last two bytes of user space: the CPU's return address is
/// then USER_END, which is non-canonical (the SYSRET flaw). The kernel must kill the
/// program instead of executing `sysretq`.
fn run_badrip() -> Result<Report, RunError> {
    let mut page = [0u8; 4096];
    // jmp rel32 to offset 4094
    page[0] = 0xE9;
    page[1..5].copy_from_slice(&(4094i32 - 5).to_le_bytes());
    page[4094] = 0x0F; // syscall
    page[4095] = 0x05;
    run_code(&page, USER_END - 4096, &[], &mut |_| {})
}

/// What a self-test program must do.
#[derive(Clone, Copy)]
enum Expect {
    Exit(u64),
    Killed(u8),
}

/// Runs the user-mode self-test. `report(description, passed)` is called per program.
pub fn self_test(report: &mut dyn FnMut(&str, &str, bool)) -> bool {
    const TESTS: [(&str, &str, Expect); 14] = [
        ("basic", "syscalls + ring-3 interrupts, exit 42", Expect::Exit(42)),
        ("hello", "write() to console", Expect::Exit(42)),
        ("badptr", "bad buffers/fd refused, CreateTask off", Expect::Exit(42)),
        ("ipc", "receive ping from kernel, send pong", Expect::Exit(42)),
        ("nocaps", "no capabilities: write/send/receive refused", Expect::Exit(42)),
        ("capbounds", "capability size/destination limits", Expect::Exit(42)),
        ("readkernel", "read kernel memory", Expect::Killed(14)),
        ("kernelexec", "execute kernel code", Expect::Killed(14)),
        ("writecode", "write own read-only code", Expect::Killed(14)),
        ("nxjump", "execute non-executable stack", Expect::Killed(14)),
        ("cli", "disable interrupts", Expect::Killed(13)),
        ("inport", "access I/O port", Expect::Killed(13)),
        ("ud", "invalid instruction", Expect::Killed(6)),
        ("badrip", "syscall at end of user space", Expect::Killed(KILL_BAD_RETURN_ADDRESS)),
    ];
    let mut all = true;
    let frames_before = crate::memory::frame_stats().free;
    let kernel = TaskId(1);
    let mut task_ids = alloc::vec::Vec::new();
    // Task 1 (kernel) needs a queue to receive replies; drop anything left from earlier runs.
    crate::ipc::destroy_queue(kernel);
    crate::ipc::create_queue(kernel);
    for (name, what, expect) in TESTS {
        // Kernel-side setup: queue the messages the program expects to find.
        let mut setup = |task: TaskId| {
            let data: &[u8] = match name {
                "ipc" => b"ping",
                "capbounds" => b"twelve bytes",
                _ => return,
            };
            let msg = crate::ipc::Message::new(kernel, task, data.to_vec()).expect("small message");
            crate::ipc::send_message(msg).expect("fresh queue");
        };
        let result = if name == "badrip" { run_badrip() } else { run_program(name, &mut setup) };
        if let Ok(r) = &result {
            task_ids.push(r.task);
        }
        let mut line = alloc::string::String::new();
        let ok = match (result, expect) {
            (Ok(r), Expect::Exit(code)) => {
                use core::fmt::Write;
                let _ = write!(line, "{:?}, {} ring-3 timer interrupts", r.outcome, r.timer_ticks);
                // Only `basic` spins long enough to be sure of a ring-3 timer interrupt.
                r.outcome == Outcome::Exited(code) && (name != "basic" || r.timer_ticks > 0)
            }
            (Ok(r), Expect::Killed(vector)) => {
                use core::fmt::Write;
                match r.outcome {
                    Outcome::Killed(f) => {
                        let _ = write!(line, "stopped: {}", exception_name(f.vector));
                        if f.vector == 14 {
                            let _ = write!(line, " at {:#x}", f.address);
                        }
                    }
                    Outcome::Exited(c) => {
                        let _ = write!(line, "NOT stopped (exited with {})", c);
                    }
                }
                matches!(r.outcome, Outcome::Killed(f) if f.vector == vector)
            }
            (Err(e), _) => {
                use core::fmt::Write;
                let _ = write!(line, "could not run: {:?}", e);
                false
            }
        };
        all &= ok;
        report(&alloc::format!("{:<10} {}", name, what), &line, ok);
    }
    // What the programs sent to task 1: exactly "pong" from `ipc` and 16 bytes from
    // `capbounds`; nothing from the refused attempts.
    let mut got = alloc::vec::Vec::new();
    while let Some(m) = crate::ipc::receive_message(kernel) {
        got.push(m);
    }
    let ipc_ok = got.len() == 2 && got[0].data == b"pong" && got[1].data.len() == 16;
    let detail = alloc::format!("{} messages received by kernel", got.len());
    report("ipc-check  kernel got only the permitted messages", &detail, ipc_ok);
    crate::ipc::destroy_queue(kernel);

    let cleaned = task_ids.iter().all(|&t| !crate::task::task_exists(t) && !crate::ipc::has_queue(t));
    let detail = alloc::format!("{} program tasks", task_ids.len());
    report("tasks      program task records and queues removed", &detail, cleaned);

    let freed = crate::memory::frame_stats().free == frames_before;
    report("memory", "all program memory freed", freed);
    all && ipc_ok && cleaned && freed
}
