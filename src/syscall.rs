//! System call entry (`syscall` / `sysretq`).
//!
//! Entry path: user code executes `syscall` -> CPU loads CS/SS from STAR, RIP from LSTAR,
//! saves RIP in RCX and RFLAGS in R11, and clears the RFLAGS bits in SFMASK (IF, TF, DF,
//! NT, RF and AC — clearing AC keeps SMAP enforced in the kernel). `syscall_entry` then
//! switches to the kernel stack, saves the user registers in a `SyscallFrame` and calls
//! `syscall_dispatch`, which validates the return state and stores the result in RAX.
//!
//! ABI (same registers as Linux): number in RAX; arguments in RDI, RSI, RDX, R10, R8, R9;
//! result in RAX; errors are returned as negative values (-1 .. -6, see `SyscallError`).
//! RCX and R11 are clobbered; all other registers are preserved.

use crate::task::{Capability, TaskId};
use crate::{gdt, serial_println};
use x86_64::{
    registers::control::{Efer, EferFlags},
    registers::model_specific::{KernelGsBase, LStar, SFMask, Star},
    registers::rflags::RFlags,
    VirtAddr,
};

/// Syscall numbers
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u64)]
pub enum SyscallNumber {
    /// Exit the current task
    Exit = 0,
    /// Write to a file descriptor
    Write = 1,
    /// Read from a file descriptor
    Read = 2,
    /// Allocate memory
    Alloc = 3,
    /// Free memory
    Free = 4,
    /// Get task ID
    GetPid = 5,
    /// Yield CPU
    Yield = 6,
    /// Create a child task (Xscraf-OS unique)
    CreateTask = 7,
    /// Send message to another task (message-passing IPC)
    SendMessage = 8,
    /// Receive message from queue (message-passing IPC)
    ReceiveMessage = 9,
}

/// Syscall errors (returned to user code as the negative of these values).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u64)]
pub enum SyscallError {
    InvalidSyscall = 1,
    InvalidArgument = 2,
    PermissionDenied = 3,
    OutOfMemory = 4,
    NotImplemented = 5,
    /// A user pointer is outside user space, wraps around, or is not mapped.
    BadAddress = 6,
}

impl SyscallError {
    /// Encoding returned in RAX: -(code) as u64.
    pub fn encode(self) -> u64 {
        (-(self as i64)) as u64
    }
}

/// Per-CPU data reached through GS after `swapgs` on syscall entry.
/// Offsets are used by `syscall_entry`: 0 = user_rsp, 8 = kernel_rsp.
#[repr(C)]
struct CpuLocal {
    /// Scratch slot: user RSP while the kernel stack is loaded.
    user_rsp: u64,
    /// Top of the kernel stack to switch to on entry.
    kernel_rsp: u64,
}

/// Single CPU for now. Written only by `init_syscall` (before any user code runs) and
/// by `syscall_entry` (interrupts disabled, one CPU), so there is no concurrent access.
static mut CPU_LOCAL: CpuLocal = CpuLocal { user_rsp: 0, kernel_rsp: 0 };

/// User registers saved by `syscall_entry`, lowest address first (reverse push order).
#[repr(C)]
#[derive(Debug)]
pub struct SyscallFrame {
    pub r9: u64,
    pub r8: u64,
    pub r10: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    /// Syscall number on entry; result on return.
    pub rax: u64,
    /// User return address (RIP after the `syscall` instruction).
    pub rcx: u64,
    /// User RFLAGS.
    pub r11: u64,
    pub user_rsp: u64,
}

/// Initialize syscall MSRs and enable the `syscall` instruction.
pub fn init_syscall() {
    // SAFETY: called once at boot, before any user code exists.
    unsafe {
        let cpu = &raw mut CPU_LOCAL;
        (*cpu).kernel_rsp = gdt::kernel_stack_top().as_u64();
        // While in the kernel, IA32_GS_BASE is 0 and KERNEL_GS_BASE points at CPU_LOCAL;
        // `swapgs` on entry/exit exchanges them.
        KernelGsBase::write(VirtAddr::new(cpu as u64));
    }

    LStar::write(VirtAddr::new(syscall_entry as *const () as u64));

    // STAR: syscall loads kernel CS/SS; sysret loads user CS/SS (+3 RPL). The x86_64 crate
    // checks the required GDT ordering (kernel data = kernel code + 8,
    // user data = sysret base + 8, user code = sysret base + 16).
    Star::write(
        gdt::user_code_selector(),
        gdt::user_data_selector(),
        gdt::kernel_code_selector(),
        gdt::kernel_data_selector(),
    )
    .expect("GDT layout incompatible with syscall/sysret");

    // RFLAGS bits cleared on entry. AC is cleared so user code cannot disable SMAP
    // checks for the kernel by setting it before `syscall`.
    SFMask::write(
        RFlags::INTERRUPT_FLAG
            | RFlags::TRAP_FLAG
            | RFlags::DIRECTION_FLAG
            | RFlags::NESTED_TASK
            | RFlags::RESUME_FLAG
            | RFlags::ALIGNMENT_CHECK,
    );

    // Without EFER.SCE the `syscall` instruction raises #UD.
    // SAFETY: enabling SCE only makes syscall/sysret available; MSRs above are set first.
    unsafe { Efer::update(|f| f.insert(EferFlags::SYSTEM_CALL_EXTENSIONS)) };

    serial_println!("[SYSCALL] syscall/sysret enabled (kernel stack top {:#x})", gdt::kernel_stack_top().as_u64());
}

/// Syscall entry point (LSTAR). Runs with interrupts disabled (SFMASK clears IF).
#[unsafe(naked)]
unsafe extern "C" fn syscall_entry() {
    core::arch::naked_asm!(
        "swapgs",                  // GS -> CPU_LOCAL
        "mov gs:[0], rsp",         // save user RSP
        "mov rsp, gs:[8]",         // kernel stack (16-byte aligned top)
        "push qword ptr gs:[0]",   // SyscallFrame.user_rsp
        "push r11",                // .r11 (user RFLAGS)
        "push rcx",                // .rcx (user RIP)
        "push rax",                // .rax (number / result)
        "push rdi",
        "push rsi",
        "push rdx",
        "push r10",
        "push r8",
        "push r9",                 // 10 pushes = 80 bytes: RSP stays 16-byte aligned
        "mov rdi, rsp",            // arg: &mut SyscallFrame
        "call {dispatch}",         // callee-saved registers are preserved by the Rust ABI
        "pop r9",
        "pop r8",
        "pop r10",
        "pop rdx",
        "pop rsi",
        "pop rdi",
        "pop rax",                 // result
        "pop rcx",                 // validated user RIP
        "pop r11",                 // sanitized user RFLAGS
        "mov rsp, [rsp]",          // user RSP
        "swapgs",                  // GS back to the user value
        "sysretq",
        dispatch = sym syscall_dispatch,
    );
}

/// RFLAGS bits user code may keep across a syscall (CF, PF, AF, ZF, SF, TF, DF, OF and ID);
/// IOPL, NT, RF, VM, AC, VIF and VIP are cleared, IF and the reserved bit 1 are forced on.
const USER_RFLAGS_KEEP: u64 = 0x0000_0000_0020_0DD5;
const USER_RFLAGS_FORCE: u64 = 0x202;

extern "C" fn syscall_dispatch(frame: &mut SyscallFrame) {
    // sysretq to a non-canonical RCX faults in ring 0 *on the user stack* (the
    // Intel SYSRET flaw). A `syscall` in the last bytes of user space makes RCX =
    // USER_END, which is non-canonical, so require RCX to be inside user space.
    if !(crate::address_space::USER_START..crate::address_space::USER_END).contains(&frame.rcx) {
        crate::usermode::kill_from_syscall(crate::usermode::KILL_BAD_RETURN_ADDRESS, frame.rcx);
    }
    frame.r11 = (frame.r11 & USER_RFLAGS_KEEP) | USER_RFLAGS_FORCE;

    frame.rax = match syscall_handler(frame.rax, frame.rdi, frame.rsi, frame.rdx, frame.r10, frame.r8, frame.r9) {
        Ok(value) => value,
        Err(e) => e.encode(),
    };
}

/// Largest `write` accepted in one call (bytes).
const MAX_WRITE: u64 = 4096;

/// Syscall implementations. All arguments are untrusted user values.
fn syscall_handler(
    syscall_num: u64,
    arg1: u64,
    arg2: u64,
    arg3: u64,
    _arg4: u64,
    _arg5: u64,
    _arg6: u64,
) -> Result<u64, SyscallError> {
    let syscall = SyscallNumber::try_from(syscall_num).map_err(|_| SyscallError::InvalidSyscall)?;

    match syscall {
        // arg1 = exit code. Ends the program and resumes the kernel; never returns.
        SyscallNumber::Exit => crate::usermode::exit_from_syscall(arg1),

        // arg1 = fd (only 1 = console), arg2 = buffer, arg3 = length. Returns bytes written.
        SyscallNumber::Write => {
            require(&Capability::ConsoleWrite)?;
            if arg1 != 1 {
                return Err(SyscallError::InvalidArgument);
            }
            if arg3 > MAX_WRITE {
                return Err(SyscallError::InvalidArgument);
            }
            // Validate the whole buffer first, so a bad buffer prints nothing.
            check_user_range(arg2, arg3)?;
            let mut chunk = [0u8; 256];
            let mut done = 0;
            while done < arg3 {
                let n = (arg3 - done).min(chunk.len() as u64) as usize;
                copy_from_user(arg2 + done, &mut chunk[..n])?;
                console_write_sanitized(&chunk[..n]);
                done += n as u64;
            }
            Ok(arg3)
        }

        SyscallNumber::GetPid => Ok(current_task()?.as_u64()),

        // Nothing to yield to yet (no task switching).
        SyscallNumber::Yield => Ok(0),

        // Not implemented: previously these pretended to succeed without doing anything.
        SyscallNumber::Read | SyscallNumber::Alloc | SyscallNumber::Free => Err(SyscallError::NotImplemented),

        // Disabled for user programs: without a program loader a child task could never
        // run, so this would only let a program consume memory (it previously allocated a
        // page + task record per call with no limit or permission check).
        SyscallNumber::CreateTask => Err(SyscallError::NotImplemented),

        // arg1 = destination task, arg2 = buffer, arg3 = length (1..=4096). Returns 0.
        SyscallNumber::SendMessage => {
            let sender = current_task()?;
            if arg3 == 0 || arg3 > crate::ipc::MAX_MESSAGE_SIZE as u64 {
                return Err(SyscallError::InvalidArgument);
            }
            // Capability first: a refused task learns nothing about its arguments.
            require(&Capability::SendMessage { dest_task: arg1, max_size: arg3 })?;
            let dest = TaskId(arg1);
            if !crate::ipc::has_queue(dest) {
                return Err(SyscallError::InvalidArgument);
            }
            let mut data = alloc::vec![0u8; arg3 as usize];
            copy_from_user(arg2, &mut data)?;
            let msg = crate::ipc::Message::new(sender, dest, data).map_err(|_| SyscallError::InvalidArgument)?;
            crate::ipc::send_message(msg).map_err(|_| SyscallError::OutOfMemory)?; // queue full
            Ok(0)
        }

        // arg1 = buffer, arg2 = buffer size, arg3 = where to store the sender's task ID
        // (0 = don't). Returns the message length, or 0 if no message is waiting.
        // A message larger than the buffer stays queued and -InvalidArgument is returned.
        SyscallNumber::ReceiveMessage => {
            let me = current_task()?;
            require(&Capability::ReceiveMessage { max_size: arg2 })?;
            // Validate destinations before dequeuing, so a bad buffer loses no message.
            check_user_range_writable(arg1, arg2)?;
            if arg3 != 0 {
                check_user_range_writable(arg3, 8)?;
            }
            match crate::ipc::receive_fitting(me, arg2 as usize) {
                Ok(None) => Ok(0),
                Err(crate::ipc::ReceiveError::TooLarge) => Err(SyscallError::InvalidArgument),
                Ok(Some(msg)) => {
                    copy_to_user(arg1, &msg.data)?;
                    if arg3 != 0 {
                        copy_to_user(arg3, &msg.sender_id.as_u64().to_le_bytes())?;
                    }
                    Ok(msg.data.len() as u64)
                }
            }
        }
    }
}

/// The task making the current syscall (the running user program).
fn current_task() -> Result<TaskId, SyscallError> {
    crate::usermode::current_task().ok_or(SyscallError::PermissionDenied)
}

/// Fail with -PermissionDenied unless the calling task holds a capability permitting `cap`.
fn require(cap: &Capability) -> Result<(), SyscallError> {
    if crate::task::task_permits(current_task()?, cap) {
        Ok(())
    } else {
        Err(SyscallError::PermissionDenied)
    }
}

/// Fail unless every byte of `addr..addr+len` is in user space and mapped user-accessible
/// in the active address space.
fn check_user_range(addr: u64, len: u64) -> Result<(), SyscallError> {
    check_user_pages(addr, len, false)
}

/// Like `check_user_range`, but every page must also be writable.
fn check_user_range_writable(addr: u64, len: u64) -> Result<(), SyscallError> {
    check_user_pages(addr, len, true)
}

fn check_user_pages(addr: u64, len: u64, writable: bool) -> Result<(), SyscallError> {
    use crate::address_space::{active_user_page, USER_END, USER_START};
    use x86_64::structures::paging::PageTableFlags;
    if len == 0 {
        return Ok(());
    }
    let end = addr.checked_add(len).ok_or(SyscallError::BadAddress)?;
    if addr < USER_START || end > USER_END {
        return Err(SyscallError::BadAddress);
    }
    let mut page = addr & !0xFFF;
    while page < end {
        let (_, flags) = active_user_page(page.max(addr)).ok_or(SyscallError::BadAddress)?;
        if writable && !flags.contains(PageTableFlags::WRITABLE) {
            return Err(SyscallError::BadAddress);
        }
        page += 4096;
    }
    Ok(())
}

/// Copy `data` into user memory at `dst` through the physical map, after checking that
/// the whole destination is mapped, user-accessible and writable.
fn copy_to_user(dst: u64, data: &[u8]) -> Result<(), SyscallError> {
    check_user_range_writable(dst, data.len() as u64)?;
    let mut done = 0usize;
    while done < data.len() {
        let addr = dst + done as u64;
        let phys = crate::address_space::active_user_phys(addr).ok_or(SyscallError::BadAddress)?;
        let in_page = ((4096 - (addr & 0xFFF)) as usize).min(data.len() - done);
        // SAFETY: `phys..phys+in_page` lies in one mapped, writable user frame.
        unsafe {
            core::ptr::copy_nonoverlapping(
                data[done..].as_ptr(),
                (crate::memory::physical_memory_offset() + phys.as_u64()) as *mut u8,
                in_page,
            );
        }
        done += in_page;
    }
    Ok(())
}

/// Copy user memory into `buf` through the kernel's physical-memory map (the kernel never
/// dereferences the user pointer itself). Interrupts are off during syscalls and there is
/// one CPU, so the mapping cannot change between check and copy.
fn copy_from_user(src: u64, buf: &mut [u8]) -> Result<(), SyscallError> {
    check_user_range(src, buf.len() as u64)?;
    let mut done = 0usize;
    while done < buf.len() {
        let addr = src + done as u64;
        let phys = crate::address_space::active_user_phys(addr).ok_or(SyscallError::BadAddress)?;
        let in_page = ((4096 - (addr & 0xFFF)) as usize).min(buf.len() - done);
        // SAFETY: `phys..phys+in_page` lies in one mapped user frame, read via the physical map.
        unsafe {
            core::ptr::copy_nonoverlapping(
                (crate::memory::physical_memory_offset() + phys.as_u64()) as *const u8,
                buf[done..].as_mut_ptr(),
                in_page,
            );
        }
        done += in_page;
    }
    Ok(())
}

/// Print program output to the screen and serial console. Only printable ASCII and
/// newline pass; anything else becomes '?', so programs cannot send terminal escape
/// sequences to the host terminal.
fn console_write_sanitized(bytes: &[u8]) {
    let mut clean = [0u8; 256];
    let n = bytes.len().min(clean.len());
    for (dst, &b) in clean[..n].iter_mut().zip(bytes) {
        *dst = if b == b'\n' || (0x20..0x7F).contains(&b) { b } else { b'?' };
    }
    let text = core::str::from_utf8(&clean[..n]).unwrap_or("");
    crate::print!("{}", text);
    crate::serial_print!("{}", text);
}

impl TryFrom<u64> for SyscallNumber {
    type Error = ();

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(SyscallNumber::Exit),
            1 => Ok(SyscallNumber::Write),
            2 => Ok(SyscallNumber::Read),
            3 => Ok(SyscallNumber::Alloc),
            4 => Ok(SyscallNumber::Free),
            5 => Ok(SyscallNumber::GetPid),
            6 => Ok(SyscallNumber::Yield),
            7 => Ok(SyscallNumber::CreateTask),
            8 => Ok(SyscallNumber::SendMessage),
            9 => Ok(SyscallNumber::ReceiveMessage),
            _ => Err(()),
        }
    }
}