//! Power management: shutdown and reboot.
//!
//! There is no ACPI driver yet, so power-off uses the fixed ACPI PM ports that
//! virtual machines expose. Those port numbers are not standardized on real
//! hardware (they may belong to another device), so they are only written when
//! CPUID reports that we are running under a hypervisor.

use crate::{println, serial_println};
use x86_64::instructions::{hlt, interrupts, port::Port};

/// CPUID leaf 1, ECX bit 31: "hypervisor present".
fn running_under_hypervisor() -> bool {
    // SAFETY: CPUID is always available in x86_64 long mode.
    #[allow(unused_unsafe)]
    let ecx = unsafe { core::arch::x86_64::__cpuid(1).ecx };
    ecx & (1 << 31) != 0
}

/// Halt the CPU forever with interrupts disabled.
fn halt_forever() -> ! {
    interrupts::disable();
    loop {
        hlt();
    }
}

/// Power the machine off. Under QEMU this closes the emulator.
pub fn shutdown() -> ! {
    println!("Shutting down...");
    serial_println!("[POWER] Shutdown requested");

    interrupts::disable();
    if running_under_hypervisor() {
        // SAFETY: writes the ACPI PM1a control register (SLP_TYP | SLP_EN) at the
        // fixed addresses used by these emulators; only attempted inside a VM.
        unsafe {
            Port::<u16>::new(0x604).write(0x2000); // QEMU (i440fx / q35)
            Port::<u16>::new(0xB004).write(0x2000); // Bochs, older QEMU
            Port::<u16>::new(0x4004).write(0x3400); // VirtualBox
        }
        // Power-off is asynchronous in some emulators; give it a moment before
        // concluding that it failed.
        for _ in 0..50_000_000u64 {
            core::hint::spin_loop();
        }
    }

    // Still running: power-off is not available without an ACPI driver.
    serial_println!("[POWER] Power-off not supported here; halting");
    println!("It is now safe to turn off your computer.");
    halt_forever()
}

/// Restart the machine.
pub fn reboot() -> ! {
    println!("Rebooting...");
    serial_println!("[POWER] Reboot requested");

    interrupts::disable();
    // SAFETY: standard PS/2 controller (i8042) reset: wait until its input buffer
    // is empty, then send the "pulse reset line" command 0xFE.
    unsafe {
        let mut status = Port::<u8>::new(0x64);
        for _ in 0..100_000 {
            if status.read() & 0x02 == 0 {
                break;
            }
        }
        status.write(0xFE);
    }

    // Fallback: load an empty IDT and raise an exception. With no handlers the CPU
    // triple-faults, which resets the machine.
    serial_println!("[POWER] Keyboard-controller reset failed; forcing triple fault");
    unsafe {
        use x86_64::instructions::tables::{lidt, DescriptorTablePointer};
        let empty = DescriptorTablePointer { limit: 0, base: x86_64::VirtAddr::new(0) };
        lidt(&empty);
        core::arch::asm!("int3", options(noreturn));
    }
}
