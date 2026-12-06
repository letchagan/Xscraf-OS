use x86_64::{
    structures::paging::{
        FrameAllocator, Mapper, OffsetPageTable, Page, PageTable, PageTableFlags, PhysFrame, Size4KiB,
        mapper::MapToError,
    },
    PhysAddr, VirtAddr,
};

use crate::frame_alloc::{FrameBitmap, FrameError};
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

/// Initial kernel heap size: 1 MiB (256 pages). The heap grows on demand.
pub const HEAP_SIZE: usize = 1024 * 1024;
/// Maximum kernel heap size (virtual reservation 0x4000_0000..0x4400_0000).
pub const HEAP_MAX: usize = 64 * 1024 * 1024;
/// Minimum growth step, so small allocations don't trigger a mapping each time.
const HEAP_GROW_MIN: usize = 256 * 1024;
/// Heap start: 1 GiB (chosen to avoid low memory and kernel image)
pub const HEAP_START: usize = 0x4000_0000;

/// Physical frame allocator over all usable RAM in the bootloader memory map.
///
/// Frames can be freed and reused. Every frame is zeroed when handed out, so a new
/// owner (e.g. a user program) never sees a previous owner's data. Frees are checked:
/// double frees and frees of non-RAM frames (kernel image, bootloader data, the
/// bitmap itself, frame 0) are rejected instead of corrupting the pool.
pub struct PhysFrameAllocator {
    bitmap: FrameBitmap<'static>,
    memory_map: &'static bootloader::bootinfo::MemoryMap,
    /// Frames holding the bitmap itself: [bitmap_start, bitmap_start + bitmap_frames).
    bitmap_start: u64,
    bitmap_frames: u64,
    usable_frames: u64,
}

impl PhysFrameAllocator {
    /// SAFETY: `phys_offset` must be the virtual offset at which all physical memory is
    /// mapped, and the memory map's Usable regions must really be unused.
    unsafe fn new(memory_map: &'static bootloader::bootinfo::MemoryMap, phys_offset: u64) -> Self {
        let usable = || memory_map.iter().filter(|r| r.region_type == MemoryRegionType::Usable);
        let max_frame = usable().map(|r| r.range.end_frame_number).max().expect("no usable RAM");
        let usable_frames: u64 = usable().map(|r| r.range.end_frame_number - r.range.start_frame_number).sum();

        // Place the bitmap at the start of the first usable region (above frame 0) big enough.
        let bitmap_bytes = max_frame.div_ceil(8);
        let bitmap_frames = bitmap_bytes.div_ceil(4096);
        let bitmap_start = usable()
            .map(|r| (r.range.start_frame_number.max(1), r.range.end_frame_number))
            .find(|(start, end)| end - start >= bitmap_frames)
            .expect("no room for the frame bitmap")
            .0;
        let bits = core::slice::from_raw_parts_mut(
            (phys_offset + bitmap_start * 4096) as *mut u8,
            bitmap_bytes as usize,
        );

        let mut bitmap = FrameBitmap::new(bits, max_frame);
        for r in usable() {
            bitmap.release_range(r.range.start_frame_number, r.range.end_frame_number);
        }
        bitmap.reserve(0); // never hand out physical page 0
        for n in bitmap_start..bitmap_start + bitmap_frames {
            bitmap.reserve(n);
        }
        PhysFrameAllocator { bitmap, memory_map, bitmap_start, bitmap_frames, usable_frames }
    }

    /// Can frame `n` ever be in the free pool? (General-purpose RAM only.)
    fn is_freeable(&self, n: u64) -> bool {
        n != 0
            && !(self.bitmap_start..self.bitmap_start + self.bitmap_frames).contains(&n)
            && self.memory_map.iter().any(|r| {
                r.region_type == MemoryRegionType::Usable
                    && (r.range.start_frame_number..r.range.end_frame_number).contains(&n)
            })
    }

    /// Allocate a zeroed frame.
    fn allocate_zeroed(&mut self) -> Option<PhysFrame<Size4KiB>> {
        let n = self.bitmap.alloc()?;
        let frame = PhysFrame::containing_address(PhysAddr::new(n * 4096));
        // SAFETY: the frame was free, so nothing else uses it; it is reachable through
        // the physical-memory mapping.
        unsafe {
            core::ptr::write_bytes((physical_memory_offset() + n * 4096) as *mut u8, 0, 4096);
        }
        Some(frame)
    }

    fn deallocate(&mut self, frame: PhysFrame<Size4KiB>) -> Result<(), FrameError> {
        let n = frame.start_address().as_u64() / 4096;
        // Decide freeability first (immutable borrow), then update the bitmap.
        let freeable = self.is_freeable(n);
        self.bitmap.free(n, |_| freeable)
    }
}

unsafe impl FrameAllocator<Size4KiB> for PhysFrameAllocator {
    fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        self.allocate_zeroed()
    }
}

/// Physical frame allocator, available after `init`. Not used from interrupt context.
/// Never hold this lock while calling code that allocates frames (e.g. `map_to` with
/// `GlobalFrameAllocator`), or it deadlocks.
static FRAME_ALLOCATOR: Mutex<Option<PhysFrameAllocator>> = Mutex::new(None);

/// Physical memory statistics, in 4 KiB frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameStats {
    /// Usable RAM in the bootloader memory map.
    pub usable: u64,
    /// Frames currently free.
    pub free: u64,
}

pub fn frame_stats() -> FrameStats {
    FRAME_ALLOCATOR.lock().as_ref().map_or(FrameStats { usable: 0, free: 0 }, |fa| FrameStats {
        usable: fa.usable_frames,
        free: fa.bitmap.free_count(),
    })
}

/// Allocate one zeroed physical frame (`None` if out of memory or before `init`).
pub fn alloc_frame() -> Option<PhysFrame<Size4KiB>> {
    FRAME_ALLOCATOR.lock().as_mut()?.allocate_zeroed()
}

/// Return a frame to the pool. Errors (double free, non-RAM frame) leave the pool unchanged.
pub fn free_frame(frame: PhysFrame<Size4KiB>) -> Result<(), FrameError> {
    match FRAME_ALLOCATOR.lock().as_mut() {
        Some(fa) => fa.deallocate(frame),
        None => Err(FrameError::OutOfRange),
    }
}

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
    // SAFETY: the offset comes from the bootloader, which maps all physical memory there,
    // and Usable regions are not in use by the bootloader or kernel image.
    let mut frame_allocator =
        unsafe { PhysFrameAllocator::new(&boot_info.memory_map, physical_memory_offset.as_u64()) };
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

    // Keep the frame allocator for later physical-frame allocations (page tables,
    // address spaces, heap growth).
    *FRAME_ALLOCATOR.lock() = Some(frame_allocator);

    // Record the kernel's PML4: new address spaces copy their kernel mappings from it.
    let (kernel_pml4, _) = x86_64::registers::control::Cr3::read();
    KERNEL_PML4.store(kernel_pml4.start_address().as_u64(), Ordering::Release);
    // The user slots must be empty in the kernel PML4, otherwise user and kernel
    // mappings would overlap. Fail closed at boot rather than run with that.
    // SAFETY: the active PML4 is valid and reachable through the physical-memory offset.
    let pml4 = unsafe { active_level_4_table() };
    for i in crate::address_space::USER_PML4_FIRST..crate::address_space::USER_PML4_END {
        assert!(pml4[i].is_unused(), "kernel uses PML4 slot {} reserved for user space", i);
    }

    serial_println!("[MEM] Paging enabled: identity map 4KiB..4MiB, heap at {:#x}..{:#x}", HEAP_START, HEAP_START + HEAP_SIZE);

    // Diagnostic: which top-level (PML4) slots the kernel uses (each covers 512 GiB).
    for (i, entry) in pml4.iter().enumerate() {
        if !entry.is_unused() {
            crate::serial_debug!("[MEM] PML4[{}] -> {:#x} {:?}", i, entry.addr().as_u64(), entry.flags());
        }
    }
    let stack_probe = 0u8;
    crate::serial_debug!(
        "[MEM] kernel code ~{:#x}, boot stack ~{:#x}",
        init as *const () as usize,
        &stack_probe as *const u8 as usize
    );
}

/// Kernel heap: `linked_list_allocator::Heap` that grows on demand.
///
/// When an allocation does not fit, more zeroed frames are mapped directly after the
/// heap top (in kernel PML4 slot 0, which every address space shares) and the heap is
/// extended, up to `HEAP_MAX`. Beyond that, or if physical memory runs out, allocation
/// returns null (the normal out-of-memory path).
///
/// Lock order: heap -> FRAME_ALLOCATOR. The frame allocator never uses the heap.
/// Must not be used from interrupt handlers (spin lock; handlers don't allocate).
pub struct KernelHeap {
    inner: Mutex<linked_list_allocator::Heap>,
}

impl KernelHeap {
    pub const fn empty() -> Self {
        KernelHeap { inner: Mutex::new(linked_list_allocator::Heap::empty()) }
    }

    pub fn lock(&self) -> spin::MutexGuard<'_, linked_list_allocator::Heap> {
        self.inner.lock()
    }
}

/// Map `bytes` (page multiple) more heap after the current top. Returns bytes mapped.
fn grow_heap(heap: &mut linked_list_allocator::Heap, bytes: usize) -> usize {
    let top = heap.top() as u64;
    let limit = (HEAP_START + HEAP_MAX) as u64;
    let bytes = (bytes as u64).min(limit.saturating_sub(top));
    let mut mapper = kernel_mapper();
    let mut mapped = 0u64;
    while mapped < bytes {
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(top + mapped));
        let Some(frame) = alloc_frame() else { break };
        let flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::NO_EXECUTE;
        // SAFETY: the page is inside the heap reservation above the current top, so unused.
        match unsafe { mapper.map_to(page, frame, flags, &mut GlobalFrameAllocator) } {
            Ok(flush) => flush.flush(),
            Err(_) => {
                free_frame(frame).expect("freeing an unused frame failed");
                break;
            }
        }
        mapped += 4096;
    }
    if mapped > 0 {
        // SAFETY: the bytes directly after the old top are now mapped and owned by the heap.
        unsafe { heap.extend(mapped as usize) };
    }
    mapped as usize
}

unsafe impl core::alloc::GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        let mut heap = self.inner.lock();
        if let Ok(p) = heap.allocate_first_fit(layout) {
            return p.as_ptr();
        }
        // Grow enough for this request including alignment slack and allocator overhead.
        let need = layout.size().saturating_add(layout.align()).saturating_add(64);
        let room = (HEAP_START + HEAP_MAX).saturating_sub(heap.top() as usize);
        if need > room {
            // Can never fit: fail without growing, so an oversized request cannot
            // permanently consume physical memory.
            return core::ptr::null_mut();
        }
        let want = (need.max(HEAP_GROW_MIN).div_ceil(4096) * 4096).min(room);
        grow_heap(&mut heap, want);
        heap.allocate_first_fit(layout).map_or(core::ptr::null_mut(), |p| p.as_ptr())
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: core::alloc::Layout) {
        self.inner.lock().deallocate(core::ptr::NonNull::new_unchecked(ptr), layout);
    }
}

/// Mapper for the kernel's PML4. Kernel slots are shared by every address space, so
/// mappings added here (in an existing slot) are visible everywhere.
fn kernel_mapper() -> OffsetPageTable<'static> {
    // SAFETY: the kernel PML4 is valid and reachable through the physical-memory offset.
    unsafe {
        OffsetPageTable::new(
            &mut *((physical_memory_offset() + kernel_pml4().start_address().as_u64()) as *mut PageTable),
            VirtAddr::new(physical_memory_offset()),
        )
    }
}

/// Virtual region for kernel stacks (PML4 slot 0, shared by all address spaces).
const KERNEL_STACKS_START: u64 = 0x5000_0000;
const KERNEL_STACKS_END: u64 = 0x5800_0000;
static NEXT_KERNEL_STACK: AtomicU64 = AtomicU64::new(KERNEL_STACKS_START);

/// Map a kernel stack of `pages` 4 KiB pages with an unmapped guard page below it, so
/// an overflow page-faults instead of silently overwriting other memory.
/// Returns the (16-byte aligned) top of the stack. Requires `init`.
pub fn alloc_kernel_stack(pages: u64) -> Option<VirtAddr> {
    let size = (pages + 1) * 4096; // + guard page
    let base = NEXT_KERNEL_STACK.fetch_add(size, Ordering::Relaxed);
    if base.checked_add(size)? > KERNEL_STACKS_END {
        return None;
    }
    let mut mapper = kernel_mapper();
    let flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::NO_EXECUTE;
    for i in 1..=pages {
        // Page 0 of the block (the guard) is deliberately left unmapped.
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(base + i * 4096));
        let frame = alloc_frame()?;
        // SAFETY: the page is in the reserved kernel-stack region and not yet mapped.
        unsafe { mapper.map_to(page, frame, flags, &mut GlobalFrameAllocator).ok()?.flush() };
    }
    Some(VirtAddr::new(base + size))
}

/// Physical address of the kernel's own PML4 (recorded by `init`).
static KERNEL_PML4: AtomicU64 = AtomicU64::new(0);

/// The kernel's PML4 frame. Panics before `init`.
pub fn kernel_pml4() -> PhysFrame<Size4KiB> {
    let addr = KERNEL_PML4.load(Ordering::Acquire);
    assert!(addr != 0, "memory::init has not recorded the kernel PML4");
    PhysFrame::containing_address(PhysAddr::new(addr))
}

/// Kernel heap statistics in bytes: (used, free, total).
pub fn heap_stats() -> (usize, usize, usize) {
    let heap = ALLOCATOR.lock();
    (heap.used(), heap.free(), heap.size())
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

/// `FrameAllocator` adapter over the global physical frame allocator (post-init).
pub struct GlobalFrameAllocator;

unsafe impl FrameAllocator<Size4KiB> for GlobalFrameAllocator {
    fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        alloc_frame()
    }
}

/// Create a new address space (kernel mapped, no user pages) and return its PML4 frame.
///
/// The caller takes ownership of the raw frame; it is safe to load into CR3.
/// Prefer `address_space::AddressSpace` directly, which also frees its memory on drop.
pub fn create_address_space() -> PhysFrame<Size4KiB> {
    let space = crate::address_space::AddressSpace::new().expect("failed to allocate PML4 frame");
    let frame = space.into_raw();
    crate::serial_debug!("[MEM] New address space: PML4 at phys {:#x}", frame.start_address().as_u64());
    frame
}
