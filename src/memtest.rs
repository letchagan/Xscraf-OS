//! `memtest` shell command: live self-test of the memory subsystem.
//!
//! Every check reports PASS/FAIL; the test also verifies that all physical frames it
//! used are returned (no leaks). Safe to run repeatedly.

use crate::address_space::{AddressSpace, VmError, USER_END, USER_START};
use crate::frame_alloc::FrameError;
use crate::memory;
use x86_64::structures::paging::{PageTableFlags, PhysFrame};
use x86_64::{PhysAddr, VirtAddr};

/// Runs all checks, calling `report(name, passed)` for each. Returns true if all passed.
pub fn run(report: &mut dyn FnMut(&str, bool)) -> bool {
    let mut all = true;
    let mut check = |name: &str, ok: bool| {
        all &= ok;
        report(name, ok);
    };
    // Heap growth keeps its frames (the heap never shrinks), so take the leak
    // baseline after the heap checks.
    heap_checks(&mut check);
    let baseline = memory::frame_stats().free;

    frame_checks(&mut check);
    address_space_checks(&mut check);

    check("no frames leaked", memory::frame_stats().free == baseline);
    all
}

fn heap_checks(check: &mut dyn FnMut(&str, bool)) {
    use alloc::alloc::{alloc, dealloc, Layout};
    const BIG: usize = 4 * 1024 * 1024;

    let (used_before, _, _) = memory::heap_stats();
    // 4 MiB is larger than the initial 1 MiB heap, so this forces growth.
    let layout = Layout::from_size_align(BIG, 4096).unwrap();
    // SAFETY: non-zero size; freed below with the same layout.
    let p = unsafe { alloc(layout) };
    let (_, _, total) = memory::heap_stats();
    let mut ok = !p.is_null() && total >= BIG;
    if !p.is_null() {
        // Touch every page and read back (the grown memory is really mapped and writable).
        for off in (0..BIG).step_by(4096) {
            // SAFETY: `p..p+BIG` is our allocation.
            unsafe { p.add(off).cast::<u32>().write_volatile(off as u32) };
        }
        ok &= (0..BIG).step_by(4096).all(|off| unsafe { p.add(off).cast::<u32>().read_volatile() } == off as u32);
        // SAFETY: allocated above with this layout.
        unsafe { dealloc(p, layout) };
    }
    check("heap: 4 MiB allocation grows the heap", ok);
    check("heap: memory returned to the heap after free", memory::heap_stats().0 == used_before);

    // More than the 64 MiB maximum must fail cleanly (null), not crash or grow past the limit.
    let total_before_huge = memory::heap_stats().2;
    let huge = Layout::from_size_align(memory::HEAP_MAX + 4096, 8).unwrap();
    // SAFETY: non-zero size; only freed if it (wrongly) succeeds.
    let q = unsafe { alloc(huge) };
    if !q.is_null() {
        unsafe { dealloc(q, huge) };
    }
    check(
        "heap: allocation above 64 MiB limit fails without growing the heap",
        q.is_null() && memory::heap_stats().2 == total_before_huge,
    );
}

fn phys_ptr(addr: PhysAddr) -> *mut u8 {
    (memory::physical_memory_offset() + addr.as_u64()) as *mut u8
}

fn frame_checks(check: &mut dyn FnMut(&str, bool)) {
    // A freed frame is reused (lowest first) and comes back zeroed.
    let a = memory::alloc_frame().expect("out of memory");
    // SAFETY: we own frame `a`.
    unsafe { core::ptr::write_bytes(phys_ptr(a.start_address()), 0xAA, 4096) };
    let freed = memory::free_frame(a).is_ok();
    let b = memory::alloc_frame().expect("out of memory");
    // SAFETY: we own frame `b`.
    let zeroed = unsafe { core::slice::from_raw_parts(phys_ptr(b.start_address()), 4096) }
        .iter()
        .all(|&x| x == 0);
    check("frame: freed frame reused and zeroed", freed && a == b && zeroed);

    check("frame: free works", memory::free_frame(b).is_ok());
    check("frame: double free rejected", memory::free_frame(b) == Err(FrameError::DoubleFree));
    check(
        "frame: kernel page table cannot be freed",
        memory::free_frame(memory::kernel_pml4()) == Err(FrameError::NotFreeable),
    );
    let zero = PhysFrame::containing_address(PhysAddr::new(0));
    check("frame: frame 0 cannot be freed", memory::free_frame(zero) == Err(FrameError::NotFreeable));
    let beyond = PhysFrame::containing_address(PhysAddr::new(1 << 45));
    check("frame: out-of-range free rejected", memory::free_frame(beyond) == Err(FrameError::OutOfRange));
}

/// Run `f` with supervisor access to user pages allowed (SMAP `stac`/`clac`), if SMAP is on.
fn with_user_access<R>(f: impl FnOnce() -> R) -> R {
    use x86_64::registers::control::{Cr4, Cr4Flags};
    let smap = Cr4::read().contains(Cr4Flags::SUPERVISOR_MODE_ACCESS_PREVENTION);
    // SAFETY: stac/clac only toggle RFLAGS.AC; they exist whenever CR4.SMAP could be set.
    if smap {
        unsafe { core::arch::asm!("stac", options(nomem, nostack)) };
    }
    let r = f();
    if smap {
        unsafe { core::arch::asm!("clac", options(nomem, nostack)) };
    }
    r
}

fn address_space_checks(check: &mut dyn FnMut(&str, bool)) {
    let before = memory::frame_stats().free;
    let mut space = AddressSpace::new().expect("out of memory");
    let mut other = AddressSpace::new().expect("out of memory");

    // Pages spread so that every page-table level gets new tables, plus the last user page.
    let addrs = [
        USER_START,
        USER_START + 0x1000,
        USER_START + 0x20_0000,    // new page table
        USER_START + 0x4000_0000,  // new page directory
        USER_END - 0x1000,         // last user page, last user PML4 slot
    ];
    let mapped = addrs
        .iter()
        .all(|&a| space.map_user_page(VirtAddr::new(a), true, false).is_ok());
    check("vm: map 5 user pages", mapped);

    let flags_ok = addrs.iter().all(|&a| {
        space.translate(VirtAddr::new(a)).is_some_and(|(_, f)| {
            f.contains(PageTableFlags::USER_ACCESSIBLE | PageTableFlags::WRITABLE | PageTableFlags::NO_EXECUTE)
        })
    });
    check("vm: user pages are user, writable, no-execute", flags_ok);

    // Refusals.
    let kernel_heap = VirtAddr::new(memory::HEAP_START as u64);
    check("vm: kernel address refused", space.map_user_page(kernel_heap, true, false) == Err(VmError::NotUserAddress));
    check("vm: address past user range refused", space.map_user_page(VirtAddr::new(USER_END), true, false) == Err(VmError::NotUserAddress));
    check("vm: unaligned address refused", space.map_user_page(VirtAddr::new(USER_START + 1), true, false) == Err(VmError::Unaligned));
    check("vm: double map refused", space.map_user_page(VirtAddr::new(USER_START), true, false) == Err(VmError::AlreadyMapped));
    check(
        "vm: writable+executable refused (W^X)",
        space.map_user_page(VirtAddr::new(USER_START + 0x5000), true, true) == Err(VmError::WriteAndExecute),
    );
    check("vm: kernel mappings are supervisor-only", space.kernel_slots_supervisor_only());

    // Switch CR3 to the new address space, use the user pages, switch back.
    // The kernel keeps running (code, stack, VGA, interrupts) because its mappings are shared.
    let ticks_before = crate::scheduler::timer_ticks();
    // SAFETY: CR3 is restored below, before either address space is dropped.
    let previous = unsafe { space.activate() };
    let active = space.is_active();
    let wrote_and_read = with_user_access(|| {
        for (i, &a) in addrs.iter().enumerate() {
            // SAFETY: `a` is mapped writable in the active address space.
            unsafe { core::ptr::write_volatile(a as *mut u64, 0x5EED_0000 + i as u64) };
        }
        addrs
            .iter()
            .enumerate()
            .all(|(i, &a)| unsafe { core::ptr::read_volatile(a as *const u64) } == 0x5EED_0000 + i as u64)
    });
    // Wait for a timer interrupt while the new CR3 is loaded (proves IRQ handling works there).
    let deadline = ticks_before + 2;
    let mut spins = 0u64;
    while crate::scheduler::timer_ticks() < deadline && spins < 500_000_000 {
        core::hint::spin_loop();
        spins += 1;
    }
    let irq_ok = crate::scheduler::timer_ticks() >= deadline;
    // SAFETY: restoring the address space that was active before.
    unsafe {
        let (_, flags) = x86_64::registers::control::Cr3::read();
        x86_64::registers::control::Cr3::write(previous, flags);
    }
    check("vm: CR3 switch to new address space and back", active && !space.is_active());
    check("vm: user pages readable/writable after switch", wrote_and_read);
    check("vm: timer interrupts work in new address space", irq_ok);

    // The data landed in the right physical frames.
    let data_ok = addrs.iter().enumerate().all(|(i, &a)| {
        space.translate(VirtAddr::new(a)).is_some_and(|(p, _)| {
            // SAFETY: `p` is a frame owned by `space`, read through the physical map.
            let value = unsafe { core::ptr::read_volatile(phys_ptr(p) as *const u64) };
            value == 0x5EED_0000 + i as u64
        })
    });
    check("vm: data stored in the mapped frames", data_ok);

    // Isolation: the other address space sees none of it.
    check(
        "vm: other address space is isolated",
        addrs.iter().all(|&a| other.translate(VirtAddr::new(a)).is_none()),
    );

    // Unmap.
    let unmapped = space.unmap_user_page(VirtAddr::new(USER_START + 0x1000)).is_ok()
        && space.translate(VirtAddr::new(USER_START + 0x1000)).is_none();
    check("vm: unmap removes the page", unmapped);
    check(
        "vm: unmapping twice refused",
        space.unmap_user_page(VirtAddr::new(USER_START + 0x1000)) == Err(VmError::NotMapped),
    );

    drop(space);
    drop(other);
    check("vm: destroying address spaces frees all their frames", memory::frame_stats().free == before);
}
