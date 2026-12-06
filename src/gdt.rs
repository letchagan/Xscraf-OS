use lazy_static::lazy_static;
use x86_64::structures::gdt::{Descriptor, GlobalDescriptorTable, SegmentSelector};
use x86_64::structures::tss::TaskStateSegment;
use x86_64::VirtAddr;

pub const DOUBLE_FAULT_IST_INDEX: u16 = 0;

/// Kernel stack sizes in 4 KiB pages (each also gets an unmapped guard page below it).
const DOUBLE_FAULT_STACK_PAGES: u64 = 5;
const KERNEL_STACK_PAGES: u64 = 16;

lazy_static! {
    /// Requires `memory::init` (stacks are mapped through the frame allocator).
    static ref TSS: TaskStateSegment = {
        let mut tss = TaskStateSegment::new();
        // Separate stack for double faults, so a kernel stack overflow can still be reported.
        tss.interrupt_stack_table[DOUBLE_FAULT_IST_INDEX as usize] =
            crate::memory::alloc_kernel_stack(DOUBLE_FAULT_STACK_PAGES).expect("no memory for double-fault stack");
        // RSP0: the stack the CPU switches to when an interrupt or exception arrives while
        // ring-3 code runs. Also used as the syscall stack (see syscall.rs).
        tss.privilege_stack_table[0] =
            crate::memory::alloc_kernel_stack(KERNEL_STACK_PAGES).expect("no memory for kernel stack");
        tss
    };
}

/// Top of the ring-0 stack used on entry from ring 3 (interrupts and syscalls).
pub fn kernel_stack_top() -> VirtAddr {
    TSS.privilege_stack_table[0]
}

lazy_static! {
    static ref GDT: (GlobalDescriptorTable, Selectors) = {
        let mut gdt = GlobalDescriptorTable::new();
        let kernel_code_selector = gdt.add_entry(Descriptor::kernel_code_segment());
        let kernel_data_selector = gdt.add_entry(Descriptor::kernel_data_segment());
        let user_data_selector = gdt.add_entry(Descriptor::user_data_segment());
        let user_code_selector = gdt.add_entry(Descriptor::user_code_segment());
        let tss_selector = gdt.add_entry(Descriptor::tss_segment(&TSS));
        (
            gdt,
            Selectors {
                kernel_code_selector,
                kernel_data_selector,
                user_code_selector,
                user_data_selector,
                tss_selector,
            },
        )
    };
}

struct Selectors {
    kernel_code_selector: SegmentSelector,
    kernel_data_selector: SegmentSelector,
    user_code_selector: SegmentSelector,
    user_data_selector: SegmentSelector,
    tss_selector: SegmentSelector,
}

/// Get the kernel code segment selector (Ring 0)
pub fn kernel_code_selector() -> SegmentSelector {
    GDT.1.kernel_code_selector
}

/// Get the kernel data segment selector (Ring 0)
pub fn kernel_data_selector() -> SegmentSelector {
    GDT.1.kernel_data_selector
}

/// Get the user code segment selector (Ring 3)
pub fn user_code_selector() -> SegmentSelector {
    GDT.1.user_code_selector
}

/// Get the user data segment selector (Ring 3)
pub fn user_data_selector() -> SegmentSelector {
    GDT.1.user_data_selector
}

pub fn init() {
    use x86_64::instructions::segmentation::{CS, DS, ES, FS, GS, SS, Segment};
    use x86_64::instructions::tables::load_tss;

    GDT.0.load();
    unsafe {
        CS::set_reg(GDT.1.kernel_code_selector);
        DS::set_reg(GDT.1.kernel_data_selector);
        ES::set_reg(GDT.1.kernel_data_selector);
        FS::set_reg(GDT.1.kernel_data_selector);
        GS::set_reg(GDT.1.kernel_data_selector);
        SS::set_reg(GDT.1.kernel_data_selector);
        load_tss(GDT.1.tss_selector);
    }
}