/// Kairos-11 Task Manager
///
/// Implements lightweight, sealed, capability-based tasks with:
/// - Priority-budget scheduling (not traditional priority)
/// - Hierarchical task trees (parent/child relationships)
/// - Sealed address spaces (no shared memory by default)
/// - Message-passing IPC (kernel-copied)

use alloc::vec::Vec;
use spin::Mutex;
use x86_64::structures::paging::PhysFrame;

/// Task ID (unique, never reused)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct TaskId(pub u64);

impl TaskId {
    pub fn as_u64(self) -> u64 {
        self.0
    }
}

/// Task state in the scheduler queue
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // not wired up yet (see PROGRESS.md)
pub enum TaskState {
    /// Runnable, not currently executing
    Ready,
    /// Currently executing on CPU
    Running,
    /// Blocked waiting for event (I/O, message, etc.)
    Blocked,
    /// Terminated, waiting for reaping
    Zombie,
    /// Exited and reaped
    Dead,
}

/// Capability types (what tasks can do)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // not wired up yet (see PROGRESS.md)
pub enum Capability {
    /// Read N bytes at address (sealed: address + size cannot grow)
    Read { addr: u64, size: u64 },
    /// Write N bytes at address
    Write { addr: u64, size: u64 },
    /// Create child task (limited by parent's caps)
    CreateTask,
    /// Send message to specific task (max N bytes)
    SendMessage { dest_task: u64, max_size: u64 },
    /// Receive messages (max N bytes per message)
    ReceiveMessage { max_size: u64 },
    /// Access I/O ports in range [min..max]
    AccessIO { min_port: u16, max_port: u16 },
    /// Allocate N bytes of task memory
    AllocMemory { bytes: u64 },
    /// CPU budget + priority (ms per round, 0-255 priority)
    CPUBudget { milliseconds: u64, priority: u8 },
    /// Receive timer ticks
    TimerInterrupt,
    /// Exit self
    Exit,
    /// Write text to the console (`write` syscall, fd 1)
    ConsoleWrite,
}

/// True if the held range [held_addr, held_addr + held_size) fully contains the
/// requested range [req_addr, req_addr + req_size).
///
/// Uses checked arithmetic: a range whose end overflows u64 is never covered.
/// (Previously plain `+` was used; in release builds an overflowing request such as
/// `{ addr: 0x10, size: u64::MAX }` wrapped to a small end address and was wrongly granted.)
#[allow(dead_code)] // not wired up yet (see PROGRESS.md)
fn range_covers(held_addr: u64, held_size: u64, req_addr: u64, req_size: u64) -> bool {
    match (held_addr.checked_add(held_size), req_addr.checked_add(req_size)) {
        (Some(held_end), Some(req_end)) => held_addr <= req_addr && req_end <= held_end,
        _ => false,
    }
}

/// Does the `held` capability permit the `request`? Fails closed: kinds must match and
/// every bound of the request must be within the held bound.
fn permits(held: &Capability, request: &Capability) -> bool {
    use Capability::*;
    match (held, request) {
        (Read { addr: a1, size: s1 }, Read { addr: a2, size: s2 })
        | (Write { addr: a1, size: s1 }, Write { addr: a2, size: s2 }) => range_covers(*a1, *s1, *a2, *s2),
        (SendMessage { dest_task: d1, max_size: m1 }, SendMessage { dest_task: d2, max_size: m2 }) => {
            d1 == d2 && m2 <= m1
        }
        (ReceiveMessage { max_size: m1 }, ReceiveMessage { max_size: m2 }) => m2 <= m1,
        (AccessIO { min_port: lo1, max_port: hi1 }, AccessIO { min_port: lo2, max_port: hi2 }) => {
            lo2 <= hi2 && lo1 <= lo2 && hi2 <= hi1
        }
        (AllocMemory { bytes: b1 }, AllocMemory { bytes: b2 }) => b2 <= b1,
        (CPUBudget { milliseconds: ms1, priority: p1 }, CPUBudget { milliseconds: ms2, priority: p2 }) => {
            ms2 <= ms1 && p2 <= p1
        }
        (CreateTask, CreateTask) | (TimerInterrupt, TimerInterrupt) | (Exit, Exit) | (ConsoleWrite, ConsoleWrite) => true,
        _ => false,
    }
}

/// Capability set (what a task can do)
#[derive(Debug, Clone)]
pub struct CapabilitySet {
    caps: Vec<Capability>,
}

#[allow(dead_code)] // not wired up yet (see PROGRESS.md)
impl CapabilitySet {
    pub fn new() -> Self {
        CapabilitySet { caps: Vec::new() }
    }

    pub fn grant(&mut self, cap: Capability) {
        self.caps.push(cap);
    }

    /// True if some held capability permits the requested one. Bounded capabilities
    /// permit smaller requests: a held `SendMessage { dest_task: 1, max_size: 64 }` permits
    /// sending 4 bytes to task 1, but not 65 bytes or any byte to task 2.
    pub fn has_capability(&self, request: &Capability) -> bool {
        self.caps.iter().any(|held| permits(held, request))
    }

    pub fn attenuate(&self, cap: Capability) -> Option<CapabilitySet> {
        if self.has_capability(&cap) {
            let mut subset = CapabilitySet::new();
            subset.grant(cap);
            Some(subset)
        } else {
            None
        }
    }
}

/// Task context (CPU registers, flags)
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // not wired up yet (see PROGRESS.md)
pub struct TaskContext {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub rsp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rip: u64,
    pub rflags: u64,
}

impl TaskContext {
    pub fn new(entry_point: u64, stack_ptr: u64) -> Self {
        TaskContext {
            rax: 0,
            rbx: 0,
            rcx: 0,
            rdx: 0,
            rsi: 0,
            rdi: 0,
            rbp: stack_ptr,
            rsp: stack_ptr,
            r8: 0,
            r9: 0,
            r10: 0,
            r11: 0,
            r12: 0,
            r13: 0,
            r14: 0,
            r15: 0,
            rip: entry_point,
            rflags: 0x202, // IF flag set (interrupts enabled)
        }
    }
}

/// A Kairos-11 task
pub struct Task {
    pub id: TaskId,
    pub parent_id: Option<TaskId>,
    pub state: TaskState,
    #[allow(dead_code)] // not wired up yet (see PROGRESS.md)
    pub context: TaskContext,
    pub pml4_frame: PhysFrame<x86_64::structures::paging::Size4KiB>,
    pub capabilities: CapabilitySet,
    /// CPU budget in milliseconds per round
    pub cpu_budget_ms: u64,
    /// Priority (0-255, higher = more CPU time)
    pub priority: u8,
    /// CPU time used this round (ms)
    #[allow(dead_code)] // not wired up yet (see PROGRESS.md)
    pub cpu_used_ms: u64,
}

impl Task {
    pub fn new(
        id: TaskId,
        parent_id: Option<TaskId>,
        entry_point: u64,
        pml4_frame: PhysFrame<x86_64::structures::paging::Size4KiB>,
        stack_ptr: u64,
    ) -> Self {
        Task {
            id,
            parent_id,
            state: TaskState::Ready,
            context: TaskContext::new(entry_point, stack_ptr),
            pml4_frame,
            capabilities: CapabilitySet::new(),
            cpu_budget_ms: 10,
            priority: 128,
            cpu_used_ms: 0,
        }
    }
}

/// Global task manager (Mutex-protected)
pub struct TaskManager {
    tasks: Vec<Task>,
    next_task_id: u64,
    current_task_id: Option<TaskId>,
    ready_queue: Vec<TaskId>,
}

impl TaskManager {
    pub fn new() -> Self {
        TaskManager {
            tasks: Vec::new(),
            next_task_id: 1,
            current_task_id: None,
            ready_queue: Vec::new(),
        }
    }

    pub fn create_task(
        &mut self,
        parent_id: Option<TaskId>,
        entry_point: u64,
        pml4_frame: PhysFrame<x86_64::structures::paging::Size4KiB>,
        stack_ptr: u64,
    ) -> TaskId {
        let id = TaskId(self.next_task_id);
        self.next_task_id += 1;

        let task = Task::new(id, parent_id, entry_point, pml4_frame, stack_ptr);
        self.tasks.push(task);
        self.ready_queue.push(id);

        id
    }

    pub fn get_task(&self, id: TaskId) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    pub fn get_task_mut(&mut self, id: TaskId) -> Option<&mut Task> {
        self.tasks.iter_mut().find(|t| t.id == id)
    }

    pub fn set_task_state(&mut self, id: TaskId, state: TaskState) {
        if let Some(task) = self.get_task_mut(id) {
            task.state = state;
            if state == TaskState::Ready {
                self.ready_queue.push(id);
            }
        }
    }

    /// Priority-budget scheduler: round-robin within priority levels
    pub fn schedule(&mut self) -> Option<TaskId> {
        // Borrow the task list separately from the ready queue (disjoint fields)
        // so the closures below don't conflict with the mutable queue borrow.
        let tasks = &self.tasks;
        let find = |id: TaskId| tasks.iter().find(|t| t.id == id);

        // Remove finished/dead tasks
        self.ready_queue
            .retain(|id| find(*id).map_or(false, |task| task.state == TaskState::Ready));

        if self.ready_queue.is_empty() {
            return None;
        }

        // Group by priority, round-robin within each priority
        self.ready_queue.sort_by_key(|id| {
            find(*id).map(|t| (u8::MAX - t.priority, *id)).unwrap_or((255, *id))
        });

        // Pick first ready task (highest priority, oldest in queue)
        self.ready_queue.remove(0).into()
    }

    pub fn grant_capability(&mut self, task_id: TaskId, cap: Capability) {
        if let Some(task) = self.get_task_mut(task_id) {
            task.capabilities.grant(cap);
        }
    }
}

/// Global task manager instance
static TASK_MANAGER: Mutex<Option<TaskManager>> = Mutex::new(None);

pub fn init() {
    let mut mgr = TaskManager::new();
    // Task 1 is the kernel/init task: the root of the task tree. Other code
    // (demo, self-tests, syscall fallbacks) refers to it as TaskId(1). It runs in
    // the kernel's own address space, so its PML4 is the one currently in CR3.
    let (kernel_pml4, _) = x86_64::registers::control::Cr3::read();
    let init_id = mgr.create_task(None, 0, kernel_pml4, 0);
    debug_assert_eq!(init_id, TaskId(1));
    *TASK_MANAGER.lock() = Some(mgr);
    crate::serial_println!("[TASK] Task manager initialized (task 1 = kernel init)");
}

pub fn create_task(
    parent_id: Option<TaskId>,
    entry_point: u64,
    pml4_frame: PhysFrame<x86_64::structures::paging::Size4KiB>,
    stack_ptr: u64,
) -> TaskId {
    let mut manager = TASK_MANAGER.lock();
    if let Some(mgr) = manager.as_mut() {
        mgr.create_task(parent_id, entry_point, pml4_frame, stack_ptr)
    } else {
        panic!("Task manager not initialized");
    }
}

pub fn current_task() -> Option<TaskId> {
    let manager = TASK_MANAGER.lock();
    manager.as_ref().and_then(|m| m.current_task_id)
}

pub fn schedule() -> Option<TaskId> {
    let mut manager = TASK_MANAGER.lock();
    if let Some(mgr) = manager.as_mut() {
        let next = mgr.schedule();
        if let Some(id) = next {
            mgr.current_task_id = Some(id);
        }
        next
    } else {
        None
    }
}

pub fn get_task_snapshot(id: TaskId) -> Option<TaskSnapshot> {
    let manager = TASK_MANAGER.lock();
    if let Some(mgr) = manager.as_ref() {
        mgr.get_task(id).map(|t| TaskSnapshot {
            priority: t.priority,
            cpu_budget_ms: t.cpu_budget_ms,
            pml4_frame: t.pml4_frame,
            state: t.state,
        })
    } else {
        None
    }
}

pub fn set_task_state(id: TaskId, state: TaskState) {
    let mut manager = TASK_MANAGER.lock();
    if let Some(mgr) = manager.as_mut() {
        mgr.set_task_state(id, state);
    }
}

/// Grant a capability to a task (no-op if the task does not exist).
/// Must not be called from interrupt context (takes the task-manager lock).
pub fn grant_capability(id: TaskId, cap: Capability) {
    let mut manager = TASK_MANAGER.lock();
    if let Some(mgr) = manager.as_mut() {
        mgr.grant_capability(id, cap);
    }
}

/// Remove a task record (e.g. when a user program ends). Returns true if it existed.
/// The task's address space is owned and freed by its creator, not here.
pub fn remove_task(id: TaskId) -> bool {
    let mut manager = TASK_MANAGER.lock();
    let Some(mgr) = manager.as_mut() else { return false };
    let before = mgr.tasks.len();
    mgr.tasks.retain(|t| t.id != id);
    mgr.ready_queue.retain(|&q| q != id);
    if mgr.current_task_id == Some(id) {
        mgr.current_task_id = None;
    }
    mgr.tasks.len() != before
}

/// Does task `id` hold a capability permitting `request`? Unknown tasks hold nothing.
/// Takes the task-manager lock (not for interrupt context).
pub fn task_permits(id: TaskId, request: &Capability) -> bool {
    let manager = TASK_MANAGER.lock();
    manager
        .as_ref()
        .and_then(|mgr| mgr.get_task(id))
        .is_some_and(|t| t.capabilities.has_capability(request))
}

/// Does a task with this ID exist?
pub fn task_exists(id: TaskId) -> bool {
    let manager = TASK_MANAGER.lock();
    manager.as_ref().is_some_and(|mgr| mgr.get_task(id).is_some())
}

/// Display summary of one task (used by the shell's `tasks` command).
pub struct TaskInfo {
    pub id: TaskId,
    pub parent_id: Option<TaskId>,
    pub state: TaskState,
    pub priority: u8,
}

/// List all tasks known to the task manager.
pub fn list_tasks() -> Vec<TaskInfo> {
    let manager = TASK_MANAGER.lock();
    manager.as_ref().map_or_else(Vec::new, |mgr| {
        mgr.tasks
            .iter()
            .map(|t| TaskInfo { id: t.id, parent_id: t.parent_id, state: t.state, priority: t.priority })
            .collect()
    })
}

/// Lightweight snapshot of task info for scheduler
#[derive(Debug, Clone, Copy)]
pub struct TaskSnapshot {
    pub priority: u8,
    pub cpu_budget_ms: u64,
    pub pml4_frame: x86_64::structures::paging::PhysFrame<x86_64::structures::paging::Size4KiB>,
    #[allow(dead_code)] // not wired up yet (see PROGRESS.md)
    pub state: TaskState,
}
