use crate::{gdt, serial_println};
use alloc::vec;
use x86_64::{
    registers::model_specific::{Star, LStar, SFMask, KernelGsBase},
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

/// Syscall return value
#[allow(dead_code)]
pub type SyscallResult = Result<u64, SyscallError>;

/// Syscall errors
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u64)]
pub enum SyscallError {
    InvalidSyscall = 1,
    InvalidArgument = 2,
    PermissionDenied = 3,
    OutOfMemory = 4,
    NotImplemented = 5,
}

/// Initialize syscall MSRs
pub fn init_syscall() {
    // Set up LSTAR (syscall entry point)
    LStar::write(VirtAddr::new(syscall_entry as *const () as u64));

    // Set up STAR (segment selectors)
    // Star::write(cs_sysret, ss_sysret, cs_syscall, ss_syscall)
    let kernel_cs = gdt::kernel_code_selector();
    let kernel_ds = gdt::kernel_data_selector();
    let user_cs = gdt::user_code_selector();
    let user_ds = gdt::user_data_selector();

    Star::write(user_cs, user_ds, kernel_cs, kernel_ds).expect("Failed to write STAR");

    // Set up SFMASK (RFLAGS mask) - clear IF, TF, DF, NT, RF
    let fmask = RFlags::INTERRUPT_FLAG | RFlags::TRAP_FLAG | RFlags::DIRECTION_FLAG | RFlags::NESTED_TASK | RFlags::RESUME_FLAG;
    SFMask::write(fmask);

    // Set up KernelGsBase (kernel GS base for swapgs)
    // We'll set this per-CPU when we have multiple CPUs
    KernelGsBase::write(VirtAddr::new(0));

    serial_println!("[SYSCALL] Syscall MSRs initialized");
}

/// Syscall entry point (called via syscall instruction)
/// This is a naked function that preserves registers and calls the Rust handler
#[unsafe(naked)]
unsafe extern "C" fn syscall_entry() {
    core::arch::naked_asm!(
        // Save user registers
        "swapgs",
        "mov gs:[0x00], rsp",  // Save user RSP
        "mov rsp, gs:[0x08]",  // Load kernel RSP
        "push r11",            // Save RFLAGS (in R11 per syscall ABI)
        "push rcx",            // Save RIP (in RCX per syscall ABI)
        "push rax",            // Syscall number
        "push rdi",            // Arg 1
        "push rsi",            // Arg 2
        "push rdx",            // Arg 3
        "push r10",            // Arg 4 (was RCX, but clobbered)
        "push r8",             // Arg 5
        "push r9",             // Arg 6
        // Call Rust handler
        "call {syscall_handler}",
        // Restore registers
        "pop r9",
        "pop r8",
        "pop r10",
        "pop rdx",
        "pop rsi",
        "pop rdi",
        "pop rax",             // Return value
        "pop rcx",             // Restore RIP
        "pop r11",             // Restore RFLAGS
        "mov gs:[0x08], rsp",  // Save kernel RSP
        "mov rsp, gs:[0x00]",  // Restore user RSP
        "swapgs",
        "sysretq",
        syscall_handler = sym syscall_handler
    );
}

/// Rust syscall handler
extern "C" fn syscall_handler(
    syscall_num: u64,
    arg1: u64,
    arg2: u64,
    arg3: u64,
    _arg4: u64,
    _arg5: u64,
    _arg6: u64,
) -> u64 {
    let syscall = match SyscallNumber::try_from(syscall_num) {
        Ok(s) => s,
        Err(_) => return SyscallError::InvalidSyscall as u64,
    };

    let result: Result<u64, SyscallError> = match syscall {
        SyscallNumber::Exit => {
            // TODO: Implement process exit
            serial_println!("[SYSCALL] Exit called");
            Ok(0)
        }
        SyscallNumber::Write => {
            // arg1 = fd, arg2 = buf, arg3 = len
            // TODO: Implement write
            serial_println!("[SYSCALL] Write(fd={}, buf={:#x}, len={})", arg1, arg2, arg3);
            Ok(0)
        }
        SyscallNumber::Read => {
            // arg1 = fd, arg2 = buf, arg3 = len
            // TODO: Implement read
            serial_println!("[SYSCALL] Read(fd={}, buf={:#x}, len={})", arg1, arg2, arg3);
            Ok(0)
        }
        SyscallNumber::Alloc => {
            // arg1 = size, arg2 = align
            // TODO: Implement alloc
            serial_println!("[SYSCALL] Alloc(size={}, align={})", arg1, arg2);
            Ok(0)
        }
        SyscallNumber::Free => {
            // arg1 = ptr, arg2 = size
            // TODO: Implement free
            serial_println!("[SYSCALL] Free(ptr={:#x}, size={})", arg1, arg2);
            Ok(0)
        }
        SyscallNumber::GetPid => {
            // TODO: Return current process ID
            serial_println!("[SYSCALL] GetPid");
            Ok(1)
        }
        SyscallNumber::Yield => {
            // TODO: Yield CPU
            serial_println!("[SYSCALL] Yield");
            Ok(0)
        }
        SyscallNumber::CreateTask => {
            // arg1 = entry_point, arg2 = stack_size, arg3 = priority
            // Returns: new task ID (as u64)
            serial_println!("[SYSCALL] CreateTask(entry={:#x}, stack_size={}, priority={})", arg1, arg2, arg3);

            // Validate priority
            if arg3 > 255 {
                return SyscallError::InvalidArgument as u64;
            }

            // Get current task ID (caller)
            let caller_id = crate::task::current_task()
                .unwrap_or(crate::task::TaskId(1));

            // Allocate new address space for child
            let pml4_frame = crate::memory::create_address_space();

            // Allocate stack (user will manage heap)
            let stack_ptr = 0x7000_0000u64;  // High user space

            // Create child task
            let child_id = crate::task::create_task(
                Some(caller_id),
                arg1,
                pml4_frame,
                stack_ptr
            );

            // Grant child basic capabilities
            let send_cap = crate::task::Capability::SendMessage {
                dest_task: caller_id.as_u64(),
                max_size: 4096,
            };
            let exit_cap = crate::task::Capability::Exit;

            // TODO: crate::task::grant_capability(child_id, send_cap);
            // TODO: crate::task::grant_capability(child_id, exit_cap);

            crate::serial_println!("[SYSCALL] CreateTask -> child task ID = {}", child_id.as_u64());
            Ok(child_id.as_u64())
        }
        SyscallNumber::SendMessage => {
            // arg1 = dest_task_id, arg2 = msg_ptr, arg3 = msg_size
            // Returns: 0 on success
            serial_println!("[SYSCALL] SendMessage(dest={}, msg_ptr={:#x}, size={})", arg1, arg2, arg3);

            // Validate message size
            if arg3 > 4096 {
                return SyscallError::InvalidArgument as u64;
            }

            // Get sender (current task)
            let sender_id = crate::task::current_task()
                .unwrap_or(crate::task::TaskId(1));

            // Create message (TODO: copy data from user space at arg2)
            let data = alloc::vec![0u8; arg3 as usize];

            if let Ok(msg) = crate::ipc::Message::new(
                sender_id,
                crate::task::TaskId(arg1),
                data
            ) {
                match crate::ipc::send_message(msg) {
                    Ok(()) => {
                        crate::serial_println!("[SYSCALL] Message sent to task {}", arg1);
                        Ok(0)
                    }
                    Err(e) => {
                        crate::serial_println!("[SYSCALL] Send failed: {}", e);
                        SyscallError::PermissionDenied as u64
                    }
                }
            } else {
                SyscallError::InvalidArgument as u64
            }
        }
        SyscallNumber::ReceiveMessage => {
            // arg1 = buf_ptr, arg2 = buf_size
            // Returns: message size received (or 0 if no message)
            serial_println!("[SYSCALL] ReceiveMessage(buf_ptr={:#x}, size={})", arg1, arg2);

            let receiver_id = crate::task::current_task()
                .unwrap_or(crate::task::TaskId(1));

            if let Some(msg) = crate::ipc::receive_message(receiver_id) {
                let size = msg.data.len();
                // TODO: copy msg.data to user space at arg1
                crate::serial_println!("[SYSCALL] Received message from task {}, size={}",
                    msg.sender_id.as_u64(), size);
                Ok(size as u64)
            } else {
                crate::serial_println!("[SYSCALL] No message waiting");
                Ok(0)  // No message
            }
        }
    };

    match result {
        Ok(val) => val,
        Err(e) => e as u64,
    }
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