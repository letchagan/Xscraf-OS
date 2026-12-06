#![no_std]
#![no_main]
#![feature(abi_x86_interrupt)]
#![feature(alloc_error_handler)]

extern crate alloc;

use bootloader::bootinfo::BootInfo;
use bootloader::entry_point;

mod address_space;
mod context_switch;
mod demo;
mod frame_alloc;
mod gdt;
mod input;
mod interrupts;
mod ipc;
mod memory;
mod memtest;
mod power;
mod rtc;
mod scheduler;
mod serial;
mod shell;
mod stage4_test;
mod syscall;
mod task;
mod usermode;
mod vga_buffer;

use core::alloc::Layout;
use core::panic::PanicInfo;

entry_point!(kernel_main);

fn enable_sse() {
    use x86_64::registers::control::{Cr0, Cr0Flags, Cr4, Cr4Flags};
    unsafe {
        // Clear EM (bit 2) and set MP (bit 1) in CR0
        let mut cr0 = Cr0::read();
        cr0.remove(Cr0Flags::EMULATE_COPROCESSOR);
        cr0.insert(Cr0Flags::MONITOR_COPROCESSOR);
        Cr0::write(cr0);

        // Set OSFXSR (bit 9) and OSXMMEXCPT_ENABLE (bit 10) in CR4
        let mut cr4 = Cr4::read();
        cr4.insert(Cr4Flags::OSFXSR);
        cr4.insert(Cr4Flags::OSXMMEXCPT_ENABLE);
        Cr4::write(cr4);
    }
}

#[global_allocator]
static ALLOCATOR: memory::KernelHeap = memory::KernelHeap::empty();

#[alloc_error_handler]
fn alloc_error_handler(layout: Layout) -> ! {
    serial_println!("[ALLOC ERROR] layout={:?}", layout);
    panic!("Allocation failed: {:?}", layout);
}

fn kernel_main(boot_info: &'static BootInfo) -> ! {
    serial_println!("========================================");
    serial_println!("       Welcome to Xscraf-OS Kernel      ");
    serial_println!("========================================");

    println!("========================================");
    println!("       Welcome to Xscraf-OS Kernel      ");
    println!("========================================");
    println!();

    enable_sse();
    serial_println!("[ OK ] SSE enabled in CR0/CR4.");

    // Paging, frame allocator and heap first: the GDT's TSS needs guarded kernel
    // stacks mapped through the frame allocator. (The bootloader's GDT is valid until then.)
    memory::init(boot_info);
    serial_println!("[ OK ] Paging & heap initialized.");
    println!("[ OK ] Paging & heap initialized.");

    gdt::init();
    serial_println!("[ OK ] GDT initialized.");
    println!("[ OK ] GDT initialized.");

    syscall::init_syscall();
    serial_println!("[ OK ] Syscall initialized.");
    println!("[ OK ] Syscall initialized.");

    interrupts::init_idt();
    serial_println!("[ OK ] IDT initialized.");
    println!("[ OK ] IDT initialized.");

    interrupts::init_pics();
    println!("[ OK ] 8259 PIC initialized.");

    interrupts::init_keyboard_controller();
    println!("[ OK ] PS/2 Keyboard initialized.");

    task::init();
    println!("[ OK ] Task manager initialized.");

    ipc::init();
    println!("[ OK ] Message-passing IPC initialized.");

    scheduler::init_scheduler();
    println!("[ OK ] Scheduler initialized.");

    serial_println!("[ OK ] Enabling CPU interrupts.");
    x86_64::instructions::interrupts::enable();

    // Demonstrate Xscraf-OS unique features (Stage 3)
    demo::demo_task_creation();
    demo::demo_message_passing();

    // Run Stage 4 tests (actual scheduling & syscalls)
    stage4_test::run_stage4_tests();
    stage4_test::test_syscall_handlers();
    stage4_test::test_context_switching();

    println!();
    println!("========================================");
    println!("     Xscraf-OS Ready                    ");
    println!("========================================");
    println!("Type 'help' for a list of commands.");
    println!();

    serial_println!("[READY] Xscraf-OS awaiting keyboard interrupts");
    serial_println!("Type 'help' for a list of commands (here or in the QEMU window).");

    let mut shell = shell::Shell::new();
    let mut serial_decoder = input::SerialDecoder::new();
    shell.print_prompt();

    loop {
        // PS/2 keyboard (QEMU window)
        while let Some(scancode) = input::SCANCODE_QUEUE.try_pop() {
            if let Some(key) = input::KEYBOARD_PROCESSOR.process_scancode(scancode) {
                match key {
                    pc_keyboard::DecodedKey::Unicode(character) => shell.handle_char(character),
                    // Non-character keys: the shell uses Up/Down for history;
                    // everything else (modifiers, F-keys) is ignored.
                    pc_keyboard::DecodedKey::RawKey(key) => shell.handle_raw_key(key),
                }
            }
        }

        // COM1 serial console (terminal running `cargo run`)
        while let Some(byte) = input::SERIAL_RX_QUEUE.try_pop() {
            match serial_decoder.feed(byte) {
                Some(input::SerialInput::Char(c)) => shell.handle_char(c),
                Some(input::SerialInput::Up) => shell.handle_raw_key(pc_keyboard::KeyCode::ArrowUp),
                Some(input::SerialInput::Down) => shell.handle_raw_key(pc_keyboard::KeyCode::ArrowDown),
                None => {}
            }
        }

        // Sleep until the next interrupt. Check the queues with interrupts disabled,
        // then re-enable and halt atomically (`sti; hlt`), so input arriving between
        // the check and the halt can't be left waiting for the next timer tick.
        x86_64::instructions::interrupts::disable();
        if input::SCANCODE_QUEUE.is_empty() && input::SERIAL_RX_QUEUE.is_empty() {
            x86_64::instructions::interrupts::enable_and_hlt();
        } else {
            x86_64::instructions::interrupts::enable();
        }
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    serial_println!("[PANIC] {}", info);
    println!();
    println!("KERNEL PANIC!");
    println!("{}", info);

    loop {
        x86_64::instructions::hlt();
    }
}
