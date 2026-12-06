//! Per-task virtual address spaces.
//!
//! Layout (one PML4 slot = 512 GiB):
//! - slots 128..256 (`USER_START..USER_END`, 64 TiB..128 TiB): private to each address
//!   space; the only place user pages may be mapped.
//! - every other slot: shared kernel mappings, copied from the kernel's PML4 with the
//!   USER bit cleared, so ring 3 can never reach kernel memory but the kernel keeps
//!   running after a CR3 switch.
//!
//! Frames this module allocates for user pages are tagged with `OWNED` (an OS-available
//! page-table bit). Destroying an address space frees exactly those frames plus its page
//! tables; anything mapped without the tag (e.g. a future shared or device frame) is left alone.

use crate::memory::{self, GlobalFrameAllocator};
use x86_64::registers::control::Cr3;
use x86_64::structures::paging::mapper::{MapToError, TranslateResult, UnmapError};
use x86_64::structures::paging::{
    Mapper, OffsetPageTable, Page, PageTable, PageTableFlags, PhysFrame, Size4KiB, Translate,
};
use x86_64::{PhysAddr, VirtAddr};

pub const USER_PML4_FIRST: usize = 128;
pub const USER_PML4_END: usize = 256;
/// First user virtual address (inclusive).
pub const USER_START: u64 = (USER_PML4_FIRST as u64) << 39;
/// End of user virtual addresses (exclusive).
pub const USER_END: u64 = (USER_PML4_END as u64) << 39;

/// Marks leaf frames allocated (and therefore owned) by the address space.
const OWNED: PageTableFlags = PageTableFlags::BIT_9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmError {
    /// Address is outside `USER_START..USER_END`.
    NotUserAddress,
    /// Address is not 4 KiB aligned.
    Unaligned,
    /// Writable and executable at once (W^X violation).
    WriteAndExecute,
    AlreadyMapped,
    NotMapped,
    OutOfMemory,
}

pub struct AddressSpace {
    pml4: PhysFrame<Size4KiB>,
}

/// SAFETY: `frame` must hold a page table owned by the caller for the returned lifetime.
unsafe fn table_mut(frame: PhysFrame<Size4KiB>) -> &'static mut PageTable {
    &mut *((memory::physical_memory_offset() + frame.start_address().as_u64()) as *mut PageTable)
}

fn is_user_slot(i: usize) -> bool {
    (USER_PML4_FIRST..USER_PML4_END).contains(&i)
}

fn user_page(addr: VirtAddr) -> Result<Page<Size4KiB>, VmError> {
    if !addr.is_aligned(4096u64) {
        return Err(VmError::Unaligned);
    }
    if !(USER_START..USER_END).contains(&addr.as_u64()) {
        return Err(VmError::NotUserAddress);
    }
    Ok(Page::containing_address(addr))
}

impl AddressSpace {
    /// Create an address space containing the kernel mappings and no user pages.
    pub fn new() -> Result<Self, VmError> {
        let frame = memory::alloc_frame().ok_or(VmError::OutOfMemory)?; // zeroed
        // SAFETY: `frame` is freshly allocated and owned here; the kernel PML4 is valid.
        let (new, kernel) = unsafe { (table_mut(frame), table_mut(memory::kernel_pml4())) };
        for i in (0..512).filter(|&i| !is_user_slot(i)) {
            let entry = &kernel[i];
            if !entry.is_unused() {
                new[i].set_addr(entry.addr(), entry.flags() & !PageTableFlags::USER_ACCESSIBLE);
            }
        }
        Ok(AddressSpace { pml4: frame })
    }

    /// Physical frame of this address space's PML4 (for task records; ownership stays here).
    pub fn pml4_frame(&self) -> PhysFrame<Size4KiB> {
        self.pml4
    }

    /// Give up ownership without freeing (for code that stores raw PML4 frames).
    pub fn into_raw(self) -> PhysFrame<Size4KiB> {
        let frame = self.pml4;
        core::mem::forget(self);
        frame
    }

    /// True if no shared kernel slot is reachable from ring 3 (USER bit clear at the top level).
    pub fn kernel_slots_supervisor_only(&self) -> bool {
        // SAFETY: we own this PML4; reading entries has no side effects.
        let pml4 = unsafe { table_mut(self.pml4) };
        (0..512)
            .filter(|&i| !is_user_slot(i))
            .all(|i| !pml4[i].flags().contains(PageTableFlags::USER_ACCESSIBLE))
    }

    pub fn is_active(&self) -> bool {
        Cr3::read().0 == self.pml4
    }

    fn mapper(&mut self) -> OffsetPageTable<'static> {
        // SAFETY: we own the PML4; the offset maps all physical memory.
        unsafe {
            OffsetPageTable::new(table_mut(self.pml4), VirtAddr::new(memory::physical_memory_offset()))
        }
    }

    /// Map a fresh zeroed frame at user address `addr`. Pages are never executable
    /// unless asked, and never writable+executable at the same time (W^X).
    pub fn map_user_page(
        &mut self,
        addr: VirtAddr,
        writable: bool,
        executable: bool,
    ) -> Result<PhysFrame<Size4KiB>, VmError> {
        let page = user_page(addr)?;
        if writable && executable {
            return Err(VmError::WriteAndExecute);
        }
        let frame = memory::alloc_frame().ok_or(VmError::OutOfMemory)?;
        let mut flags = PageTableFlags::PRESENT | PageTableFlags::USER_ACCESSIBLE | OWNED;
        if writable {
            flags |= PageTableFlags::WRITABLE;
        }
        if !executable {
            flags |= PageTableFlags::NO_EXECUTE;
        }
        let parent = PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::USER_ACCESSIBLE;
        let active = self.is_active();
        // SAFETY: `frame` is unused and the page lies in this address space's private user slots.
        let result = unsafe {
            self.mapper()
                .map_to_with_table_flags(page, frame, flags, parent, &mut GlobalFrameAllocator)
        };
        match result {
            Ok(flush) => {
                if active {
                    flush.flush();
                } else {
                    flush.ignore(); // not loaded in CR3, so no stale TLB entry can exist
                }
                Ok(frame)
            }
            Err(e) => {
                memory::free_frame(frame).expect("freeing an unused frame failed");
                Err(match e {
                    MapToError::FrameAllocationFailed => VmError::OutOfMemory,
                    MapToError::PageAlreadyMapped(_) | MapToError::ParentEntryHugePage => VmError::AlreadyMapped,
                })
            }
        }
    }

    /// Unmap the user page at `addr`, freeing its frame if this address space owns it.
    pub fn unmap_user_page(&mut self, addr: VirtAddr) -> Result<(), VmError> {
        let page = user_page(addr)?;
        let owned = self.translate(addr).ok_or(VmError::NotMapped)?.1.contains(OWNED);
        let active = self.is_active();
        let (frame, flush) = self.mapper().unmap(page).map_err(|e| match e {
            UnmapError::PageNotMapped => VmError::NotMapped,
            UnmapError::ParentEntryHugePage | UnmapError::InvalidFrameAddress(_) => VmError::NotMapped,
        })?;
        if active {
            flush.flush();
        } else {
            flush.ignore();
        }
        if owned {
            memory::free_frame(frame).expect("freeing an owned user frame failed");
        }
        Ok(())
    }

    /// Physical address and flags for a user virtual address, if mapped.
    pub fn translate(&mut self, addr: VirtAddr) -> Option<(PhysAddr, PageTableFlags)> {
        match self.mapper().translate(addr) {
            TranslateResult::Mapped { frame, offset, flags } => Some((frame.start_address() + offset, flags)),
            _ => None,
        }
    }

    /// Load this address space into CR3; returns the previous PML4 to restore later.
    ///
    /// SAFETY: the caller must restore a valid address space before this one is dropped.
    pub unsafe fn activate(&self) -> PhysFrame<Size4KiB> {
        let (previous, flags) = Cr3::read();
        Cr3::write(self.pml4, flags);
        previous
    }
}

/// Physical address behind user virtual address `addr` in the **active** address space,
/// if it is a mapped, user-accessible page. Kernel addresses always give `None`, so a
/// syscall can never be tricked into touching kernel memory through this.
pub fn active_user_phys(addr: u64) -> Option<PhysAddr> {
    active_user_page(addr).map(|(phys, _)| phys)
}

/// Like `active_user_phys`, but also returns the page's flags (e.g. to require WRITABLE).
pub fn active_user_page(addr: u64) -> Option<(PhysAddr, PageTableFlags)> {
    if !(USER_START..USER_END).contains(&addr) {
        return None;
    }
    let (pml4, _) = Cr3::read();
    // SAFETY: CR3 holds a valid PML4; translation only reads page tables.
    let mapper = unsafe {
        OffsetPageTable::new(table_mut(pml4), VirtAddr::new(memory::physical_memory_offset()))
    };
    match mapper.translate(VirtAddr::new(addr)) {
        TranslateResult::Mapped { frame, offset, flags }
            if flags.contains(PageTableFlags::PRESENT | PageTableFlags::USER_ACCESSIBLE) =>
        {
            Some((frame.start_address() + offset, flags))
        }
        _ => None,
    }
}

/// Free every frame of a page-table subtree. `level` is 3 for a PDPT, down to 1 for a PT.
///
/// SAFETY: `frame` must be a page table in the user half that nothing else references.
unsafe fn free_table(frame: PhysFrame<Size4KiB>, level: u8) {
    let table = table_mut(frame);
    for entry in table.iter() {
        if entry.is_unused() || !entry.flags().contains(PageTableFlags::PRESENT) {
            continue;
        }
        let child = PhysFrame::containing_address(entry.addr());
        if level == 1 {
            if entry.flags().contains(OWNED) {
                memory::free_frame(child).expect("freeing an owned user frame failed");
            }
        } else if !entry.flags().contains(PageTableFlags::HUGE_PAGE) {
            free_table(child, level - 1);
        }
    }
    memory::free_frame(frame).expect("freeing a user page table failed");
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        assert!(!self.is_active(), "dropping the active address space");
        // SAFETY: we own this PML4; only the user slots hold tables private to it.
        unsafe {
            let pml4 = table_mut(self.pml4);
            for i in USER_PML4_FIRST..USER_PML4_END {
                let entry = &pml4[i];
                if !entry.is_unused() {
                    free_table(PhysFrame::containing_address(entry.addr()), 3);
                }
            }
        }
        memory::free_frame(self.pml4).expect("freeing a PML4 failed");
    }
}
