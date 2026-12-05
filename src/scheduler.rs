/// Stage 4: Xscraf-OS Scheduler
///
/// Integrates with timer interrupt (IRQ0) to switch between tasks.
/// Implements priority-budget scheduling with fairness guarantees.

use crate::task::{TaskId, TaskState};
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;
use x86_64::registers::control::Cr3;

/// Per-CPU scheduler state
pub struct Scheduler {
    #[allow(dead_code)] // not wired up yet (see PROGRESS.md)
    current_task: Option<TaskId>,
    scheduler_ready: bool,
}

static SCHEDULER: Mutex<Scheduler> = Mutex::new(Scheduler {
    current_task: None,
    scheduler_ready: false,
});

pub fn init_scheduler() {
    let mut sched = SCHEDULER.lock();
    sched.scheduler_ready = true;
    if PREEMPTIVE_SWITCHING_ENABLED {
        crate::serial_println!("[SCHEDULER] Initialized (preemptive switching on timer)");
    } else {
        crate::serial_println!("[SCHEDULER] Initialized (preemptive switching DISABLED: no context save/restore yet)");
    }
}

/// Preemptive task switching is disabled until the kernel has:
///   1. a naked timer-interrupt entry stub that saves/restores all registers, and
///   2. task address spaces that also map the kernel (currently each task gets an
///      empty PML4, so loading it into CR3 triple-faults the CPU — observed in QEMU).
/// Also, the switch path below takes spin locks and prints to serial, which can
/// deadlock against code holding those locks when the timer interrupt fires.
const PREEMPTIVE_SWITCHING_ENABLED: bool = false;

/// Number of timer interrupts observed (lock-free; safe to update from IRQ context).
static TIMER_TICKS: AtomicU64 = AtomicU64::new(0);

/// The PIT is not reprogrammed, so it runs at the BIOS default rate:
/// 1_193_182 Hz input clock / 65_536 divisor ≈ 18.2 Hz (≈ 54.9 ms per tick).
pub const PIT_INPUT_HZ: u64 = 1_193_182;
pub const PIT_DIVISOR: u64 = 65_536;

/// Milliseconds since interrupts were enabled (derived from timer ticks).
pub fn uptime_ms() -> u64 {
    timer_ticks() * PIT_DIVISOR * 1000 / PIT_INPUT_HZ
}

/// Timer ticks since interrupts were enabled.
pub fn timer_ticks() -> u64 {
    TIMER_TICKS.load(Ordering::Relaxed)
}

/// Called from timer interrupt handler (IRQ0)
/// Saves current task state and schedules next task
///
/// SAFETY: Must be called from interrupt context with interrupts disabled
pub unsafe fn on_timer_tick() {
    TIMER_TICKS.fetch_add(1, Ordering::Relaxed);

    if !PREEMPTIVE_SWITCHING_ENABLED {
        return;
    }

    if !SCHEDULER.lock().scheduler_ready {
        return;  // Scheduler not ready yet
    }

    // Get current task
    let current = crate::task::current_task();

    // Switch to next task
    if let Some(next_id) = crate::task::schedule() {
        if Some(next_id) != current {
            // Task switch needed
            perform_task_switch(current, Some(next_id));
        }
    }
}

/// Perform actual task switch
///
/// SAFETY: Must be called with interrupts disabled
/// After this call, CPU is running in next task's context
unsafe fn perform_task_switch(current: Option<TaskId>, next: Option<TaskId>) {
    if let Some(curr_id) = current {
        // Save current task's page table context
        if crate::task::get_task_snapshot(curr_id).is_some() {
            crate::serial_println!("[SCHED] Saving task {} context", curr_id.as_u64());
        }
    }

    if let Some(next_id) = next {
        // Load next task's page table
        if let Some(next_task) = crate::task::get_task_snapshot(next_id) {
            crate::serial_println!("[SCHED] Loading task {} (priority={}, budget={}ms)",
                next_id.as_u64(),
                next_task.priority,
                next_task.cpu_budget_ms
            );

            // Switch page tables (address space)
            let pml4_flags = Cr3::read().1;
            Cr3::write(next_task.pml4_frame, pml4_flags);

            // Mark task as running
            crate::task::set_task_state(next_id, TaskState::Running);
        }
    }
}

/// Get current running task
#[allow(dead_code)] // not wired up yet (see PROGRESS.md)
pub fn get_current_task() -> Option<TaskId> {
    SCHEDULER.lock().current_task
}

/// Yield CPU to scheduler
#[allow(dead_code)] // not wired up yet (see PROGRESS.md)
pub fn yield_task() {
    unsafe {
        // Let scheduler pick next task
        on_timer_tick();
    }
}

/// Statistics (for debugging)
#[allow(dead_code)] // not wired up yet (see PROGRESS.md)
pub struct SchedulerStats {
    pub total_switches: u64,
    pub current_task: Option<TaskId>,
}

#[allow(dead_code)] // not wired up yet (see PROGRESS.md)
pub fn get_stats() -> SchedulerStats {
    let sched = SCHEDULER.lock();
    SchedulerStats {
        total_switches: 0,  // TODO: track this
        current_task: sched.current_task,
    }
}
