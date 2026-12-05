use x86_64::{
    structures::paging::{
        FrameAllocator, Mapper, OffsetPageTable, Page, PageTable, PageTableFlags, PhysFrame, Size4KiB,
        mapper::MapToError,
    },
    PhysAddr, VirtAddr,
};

use crate::{serial_println, ALLOCATOR};
use bootloader::bootinfo::{BootInfo, MemoryRegionType};
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;
use x86_64::instructions::tlb;

/// Virtual offset at which the bootloader maps all physical memory.
/// The bootloader chooses this at boot, so it must be read from `BootInfo`
/// (recorded in `init`) rather than hard-coded.
static PHYSICAL_MEMORY_OFFSET: AtomicU64 = AtomicU64::new(0);

/// Returns the physical-memory mapping offset recorded by `init`.
/// Panics if called before `init` (a zero offset would alias low virtual memory).
pub fn physical_memory_offset() -> u64 {
    let offset = PHYSICAL_MEMORY_OFFSET.load(Ordering::Acquire);
    assert!(offset != 0, "memory::init has not recorded the physical memory offset");
    offset
}

/// Kernel heap size: 1 MiB (256 pages)
pub const HEAP_SIZE: usize = 1024 * 1024;
/// Heap start: 1 GiB (chosen to avoid low memory and kernel image)
pub const HEAP_START: usize = 0x4000_0000;

/// A frame allocator that uses the bootloader's memory map to find usable frames.
struct BootInfoFrameAllocator {
    memory_map: &'static bootloader::bootinfo::MemoryMap,
    next_region: usize,
    next_frame: u64,
}

impl BootInfoFrameAllocator {
    fn new(memory_map: &'static bootloader::bootinfo::MemoryMap) -> Self {
        let mut allocator = Self {
            memory_map,
            next_region: 0,
            next_frame: 0,
        };
        allocator.advance_to_usable();
        allocator
    }

    fn advance_to_usable(&mut self) {
        while self.next_region < self.memory_map.len() {
            let region = &self.memory_map[self.next_region];
            if region.region_type == MemoryRegionType::Usable {
                self.next_frame = region.range.start_frame_number;
                return;
            }
            self.next_region += 1;
        }
        // No more usable regions
        self.next_frame = 0;
    }
}

unsafe impl FrameAllocator<Size4KiB> for BootInfoFrameAllocator {
    fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        loop {
            if self.next_region >= self.memory_map.len() {
                return None;
            }
            let region = &self.memory_map[self.next_region];
            if self.next_frame < region.range.end_frame_number {
                let frame = PhysFrame::containing_address(PhysAddr::new(self.next_frame * 4096));
                self.next_frame += 1;
                return Some(frame);
            }
            // Move to next region
            self.next_region += 1;
            self.advance_to_usable();
        }
    }
}

/// Physical frame allocator, available after `init`. Not used from interrupt context.
static FRAME_ALLOCATOR: Mutex<Option<BootInfoFrameAllocator>> = Mutex::new(None);

/// Initialize paging: identity map low 4 MiB (except page 0), map heap region, enable NXE.
pub fn init(boot_info: &'static BootInfo) {
    use x86_64::registers::control::{Cr0, Cr0Flags, Cr4, Cr4Flags, Efer, EferFlags};

    crate::serial_debug!("[MEM] Starting paging init...");

    // Get the bootloader-provided physical memory offset.
    let physical_memory_offset = VirtAddr::new(boot_info.physical_memory_offset);
    crate::serial_debug!("[MEM] Physical memory offset: {:#x}", physical_memory_offset.as_u64());
    PHYSICAL_MEMORY_OFFSET.store(physical_memory_offset.as_u64(), Ordering::Release);

    // SAFETY: We're in early boot, single-threaded, and the page tables are valid.
    let mut mapper = unsafe { OffsetPageTable::new(active_level_4_table(), physical_memory_offset) };
    crate::serial_debug!("[MEM] Mapper created");

    // Create a frame allocator that uses the bootloader's memory map.
    let mut frame_allocator = BootInfoFrameAllocator::new(&boot_info.memory_map);
    crate::serial_debug!("[MEM] Frame allocator created");

    // Identity map the first 4 MiB (low memory), EXCEPT page 0.
    // This covers the VGA buffer (0xB8000) and early structures; already-mapped
    // pages (e.g. the kernel image) are skipped.
    // Page 0 is deliberately left unmapped so null-pointer dereferences fault
    // instead of silently reading/writing physical memory at address 0.
    crate::serial_debug!("[MEM] Identity mapping first 4 MiB (excluding null page)...");
    let mut mapped_count = 0;
    for frame_idx in 1..(4 * 1024 * 1024 / 4096) {
        let frame: PhysFrame<Size4KiB> = PhysFrame::containing_address(PhysAddr::new((frame_idx * 4096) as u64));
        let page = Page::containing_address(VirtAddr::new((frame_idx * 4096) as u64));
        let flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::NO_EXECUTE;
        unsafe {
            match mapper.map_to(page, frame, flags, &mut frame_allocator) {
                Ok(_) => {
                    tlb::flush(page.start_address());
                    mapped_count += 1;
                }
                Err(MapToError::PageAlreadyMapped(_)) => {
                    // Page already mapped, skip
                }
                Err(e) => {
                    panic!("identity map failed: {:?}", e);
                }
            }
        }
    }
    crate::serial_debug!("[MEM] Identity mapped {} new pages", mapped_count);
    {
        use x86_64::structures::paging::Translate;
        let null_mapped = mapper.translate_addr(VirtAddr::new(0)).is_some();
        if null_mapped {
            serial_println!("[MEM] WARNING: null page is mapped; null dereferences will not fault");
        }
    }

    // Map the heap region (1 MiB at HEAP_START) with WRITABLE but NO_EXECUTE.
    // Allocate frames from our frame allocator.
    crate::serial_debug!("[MEM] Mapping heap region at {:#x}...", HEAP_START);
    let heap_start_page = Page::containing_address(VirtAddr::new(HEAP_START as u64));
    let heap_pages = HEAP_SIZE / 4096;
    crate::serial_debug!("[MEM] Heap pages to map: {}", heap_pages);
    for i in 0..heap_pages {
        if i % 64 == 0 {
            crate::serial_debug!("[MEM] Mapping heap page {}/{}", i, heap_pages);
        }
        let page = heap_start_page + u64::try_from(i).unwrap();
        let frame = frame_allocator.allocate_frame().expect("out of frames for heap");
        let flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::NO_EXECUTE;
        unsafe {
            mapper.map_to(page, frame, flags, &mut frame_allocator)
                .expect("heap map failed")
                .flush();
        }
    }
    crate::serial_debug!("[MEM] Heap mapped ({} pages)", heap_pages);

    // Enable NXE (No-Execute Enable) in EFER
    crate::serial_debug!("[MEM] Enabling NXE...");
    unsafe {
        let mut efer = Efer::read();
        efer.insert(EferFlags::NO_EXECUTE_ENABLE);
        Efer::write(efer);
    }

    // Enable WP (Write Protect) in CR0 to enforce read-only for supervisor
    crate::serial_debug!("[MEM] Enabling WP...");
    unsafe {
        let mut cr0 = Cr0::read();
        cr0.insert(Cr0Flags::WRITE_PROTECT);
        Cr0::write(cr0);
    }

    // Enable SMEP (Supervisor Mode Execution Protection) and SMAP in CR4, but only
    // if the CPU supports them: setting an unsupported CR4 bit raises #GP.
    let (has_smep, has_smap) = cpu_smep_smap_support();
    serial_println!("[MEM] CPU support: SMEP={} SMAP={}", has_smep, has_smap);
    unsafe {
        let mut cr4 = Cr4::read();
        if has_smep {
            cr4.insert(Cr4Flags::SUPERVISOR_MODE_EXECUTION_PROTECTION);
        }
        if has_smap {
            cr4.insert(Cr4Flags::SUPERVISOR_MODE_ACCESS_PREVENTION);
        }
        Cr4::write(cr4);
    }

    // Initialize the global heap allocator.
    // SAFETY: Heap region is mapped and exclusive to kernel.
    crate::serial_debug!("[MEM] Initializing heap allocator...");
    unsafe {
        ALLOCATOR.lock().init(HEAP_START as *mut u8, HEAP_SIZE);
    }

    // Keep the boot frame allocator for later physical-frame allocations
    // (e.g. new page tables). It continues after the frames used above.
    *FRAME_ALLOCATOR.lock() = Some(frame_allocator);

    serial_println!("[MEM] Paging enabled: identity map 4KiB..4MiB, heap at {:#x}..{:#x}", HEAP_START, HEAP_START + HEAP_SIZE);
}

/// Kernel heap statistics in bytes: (used, free, total).
pub fn heap_stats() -> (usize, usize, usize) {
    let heap = ALLOCATOR.lock();
    (heap.used(), heap.free(), heap.size())
}

/// Total usable RAM reported by the bootloader memory map, in bytes (0 before `init`).
pub fn usable_memory_bytes() -> u64 {
    FRAME_ALLOCATOR.lock().as_ref().map_or(0, |fa| {
        fa.memory_map
            .iter()
            .filter(|r| r.region_type == MemoryRegionType::Usable)
            .map(|r| (r.range.end_frame_number - r.range.start_frame_number) * 4096)
            .sum()
    })
}

/// Queries CPUID leaf 7 (structured extended features) for SMEP (EBX bit 7)
/// and SMAP (EBX bit 20). Returns (false, false) if leaf 7 is unavailable.
fn cpu_smep_smap_support() -> (bool, bool) {
    use core::arch::x86_64::{__cpuid, __cpuid_count};
    // SAFETY: CPUID is always available in x86_64 long mode.
    #[allow(unused_unsafe)]
    let ebx = unsafe {
        if __cpuid(0).eax >= 7 { __cpuid_count(7, 0).ebx } else { 0 }
    };
    (ebx & (1 << 7) != 0, ebx & (1 << 20) != 0)
}

/// Returns a mutable reference to the active level 4 page table.
/// SAFETY: Caller must ensure the physical memory offset is correct and the page table is valid.
pub unsafe fn active_level_4_table() -> &'static mut PageTable {
    use x86_64::registers::control::Cr3;

    let (level_4_table_frame, _) = Cr3::read();
    let phys = level_4_table_frame.start_address();
    let virt = physical_memory_offset() + phys.as_u64();
    &mut *VirtAddr::new(virt).as_mut_ptr()
}

/// Allocate a zeroed physical frame for use as a page table (post-init).
///
/// Frames come from the bootloader memory map (`FRAME_ALLOCATOR`), so the returned
/// address is a genuine physical address. (Previously a kernel-heap *virtual*
/// address was reinterpreted as physical, so callers zeroed an unrelated page.)
/// Returns `None` if `init` has not run or physical memory is exhausted.
#[allow(dead_code)]
pub fn alloc_page_table_frame() -> Option<PhysFrame<Size4KiB>> {
    let frame = FRAME_ALLOCATOR.lock().as_mut()?.allocate_frame()?;
    let virt = VirtAddr::new(physical_memory_offset() + frame.start_address().as_u64());
    // SAFETY: the frame was just handed out by the frame allocator, so nothing else
    // owns it, and it is reachable through the bootloader's physical-memory mapping.
    unsafe {
        core::ptr::write_bytes(virt.as_mut_ptr::<PageTable>(), 0, 1);
    }
    Some(frame)
}

/// A frame allocator that uses the global heap allocator.
#[allow(dead_code)]
pub struct GlobalFrameAllocator;

unsafe impl FrameAllocator<Size4KiB> for GlobalFrameAllocator {
    fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        alloc_page_table_frame()
    }
}

/// Create a new address space for a user process.
/// Returns the physical frame of the new PML4 table.
#[allow(dead_code)]
///
/// NOTE: the new PML4 is empty — it does not yet map the kernel, so it must not be
/// loaded into CR3 (see `scheduler::PREEMPTIVE_SWITCHING_ENABLED`).
pub fn create_address_space() -> PhysFrame<Size4KiB> {
    // alloc_page_table_frame returns an already-zeroed frame.
    let frame = alloc_page_table_frame().expect("failed to allocate PML4 frame");
    crate::serial_debug!("[MEM] New address space: PML4 at phys {:#x}", frame.start_address().as_u64());
    frame
}

/// Map a page in a given address space (for process memory management).
#[allow(dead_code)]
pub fn map_page(
    mapper: &mut OffsetPageTable,
    page: Page<Size4KiB>,
    frame: PhysFrame<Size4KiB>,
    flags: PageTableFlags,
) {
    let mut frame_allocator = GlobalFrameAllocator;
    unsafe {
        mapper.map_to(page, frame, flags, &mut frame_allocator)
            .expect("map_page failed")
            .flush();
    }
}

/// Unmap a page in a given address space.
#[allow(dead_code)]
pub fn unmap_page(mapper: &mut OffsetPageTable, page: Page<Size4KiB>) {
    mapper.unmap(page).expect("unmap_page failed").1.flush();
}