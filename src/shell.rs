//! Minimal interactive kernel shell.
//!
//! Output goes to both the VGA text console and the COM1 serial console, so the
//! shell can be used from the QEMU window or from the terminal running `cargo run`.
//!
//! The shell owns the current input line, so editing keys (Backspace) can only
//! remove characters the user typed on that line — never kernel output or the prompt.

use core::fmt;

/// Write formatted shell output to both consoles (arguments are evaluated once).
fn out_fmt(args: fmt::Arguments) {
    crate::vga_buffer::_print(args);
    crate::serial::_print(args);
}

macro_rules! out {
    ($($arg:tt)*) => (out_fmt(format_args!($($arg)*)));
}

macro_rules! outln {
    () => (out!("\n"));
    ($($arg:tt)*) => (out!("{}\n", format_args!($($arg)*)));
}

const PROMPT: &str = "xscraf> ";
/// Maximum input length. PROMPT + input always fits on one 80-column VGA line,
/// so the line never wraps and Backspace never has to cross a row boundary.
const MAX_LINE: usize = 80 - PROMPT.len() - 1;

/// Number of previous commands remembered for Up/Down recall.
const HISTORY_SIZE: usize = 16;

/// One stored input line.
#[derive(Clone, Copy)]
struct Line {
    bytes: [u8; MAX_LINE],
    len: usize,
}

impl Line {
    const EMPTY: Line = Line { bytes: [0; MAX_LINE], len: 0 };

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

pub struct Shell {
    line: [u8; MAX_LINE],
    len: usize,
    /// Ring buffer of submitted commands; `history_next` is the slot to write next.
    history: [Line; HISTORY_SIZE],
    history_count: usize,
    history_next: usize,
    /// While browsing with Up/Down: how many entries back from the newest (0 = newest).
    browse: Option<usize>,
    /// What the user was typing before starting to browse (restored by Down).
    draft: Line,
}

impl Shell {
    pub const fn new() -> Self {
        Shell {
            line: [0; MAX_LINE],
            len: 0,
            history: [Line::EMPTY; HISTORY_SIZE],
            history_count: 0,
            history_next: 0,
            browse: None,
            draft: Line::EMPTY,
        }
    }

    /// Handle a non-character key (arrows etc.). Unhandled keys are ignored.
    pub fn handle_raw_key(&mut self, key: pc_keyboard::KeyCode) {
        match key {
            pc_keyboard::KeyCode::ArrowUp => self.history_up(),
            pc_keyboard::KeyCode::ArrowDown => self.history_down(),
            pc_keyboard::KeyCode::PageUp => crate::vga_buffer::scroll_page_up(),
            pc_keyboard::KeyCode::PageDown => crate::vga_buffer::scroll_page_down(),
            _ => {}
        }
    }

    /// History entry `back` steps before the newest (0 = newest).
    fn history_entry(&self, back: usize) -> Line {
        let idx = (self.history_next + HISTORY_SIZE - 1 - back) % HISTORY_SIZE;
        self.history[idx]
    }

    fn history_up(&mut self) {
        if self.history_count == 0 {
            return;
        }
        let back = match self.browse {
            None => {
                // Starting to browse: remember the partially typed line.
                self.draft = self.current_line();
                0
            }
            Some(b) if b + 1 < self.history_count => b + 1,
            Some(b) => b, // already at the oldest entry
        };
        self.browse = Some(back);
        let entry = self.history_entry(back);
        self.replace_line(&entry);
    }

    fn history_down(&mut self) {
        match self.browse {
            None => {}
            Some(0) => {
                self.browse = None;
                let draft = self.draft;
                self.replace_line(&draft);
            }
            Some(b) => {
                self.browse = Some(b - 1);
                let entry = self.history_entry(b - 1);
                self.replace_line(&entry);
            }
        }
    }

    fn current_line(&self) -> Line {
        let mut line = Line::EMPTY;
        line.bytes[..self.len].copy_from_slice(&self.line[..self.len]);
        line.len = self.len;
        line
    }

    /// Erase the typed input on screen (never the prompt) and show `new` instead.
    fn replace_line(&mut self, new: &Line) {
        while self.len > 0 {
            self.backspace();
        }
        for &b in new.as_bytes() {
            self.insert(b);
        }
    }

    fn push_history(&mut self, line: &str) {
        if line.is_empty() {
            return;
        }
        // Skip immediate duplicates.
        if self.history_count > 0 && self.history_entry(0).as_bytes() == line.as_bytes() {
            return;
        }
        let slot = &mut self.history[self.history_next];
        slot.bytes[..line.len()].copy_from_slice(line.as_bytes());
        slot.len = line.len();
        self.history_next = (self.history_next + 1) % HISTORY_SIZE;
        self.history_count = (self.history_count + 1).min(HISTORY_SIZE);
    }

    pub fn print_prompt(&self) {
        out!("{}", PROMPT);
    }

    /// Handle one decoded character from the keyboard.
    pub fn handle_char(&mut self, c: char) {
        // Typing always brings the live screen back, even keys that print nothing.
        crate::vga_buffer::return_to_live();
        match c {
            '\n' | '\r' => self.submit(),
            '\u{8}' => self.backspace(),
            // Tab inserts a single space so every buffered byte occupies exactly one cell.
            '\t' => self.insert(b' '),
            // Printable ASCII only; control characters (e.g. Delete, Escape) are ignored.
            c if c.is_ascii() && !c.is_ascii_control() => self.insert(c as u8),
            _ => {}
        }
    }

    fn insert(&mut self, byte: u8) {
        if self.len < MAX_LINE {
            self.line[self.len] = byte;
            self.len += 1;
            out!("{}", byte as char);
        }
    }

    fn backspace(&mut self) {
        // Only erase characters typed on this line; stop at the prompt.
        if self.len > 0 {
            self.len -= 1;
            out!("\u{8}");
        }
    }

    fn submit(&mut self) {
        outln!();
        let entered = self.current_line();
        // The buffer only ever holds printable ASCII, so UTF-8 decoding cannot fail.
        let line = core::str::from_utf8(entered.as_bytes()).unwrap_or("").trim();
        self.push_history(line);
        self.browse = None;
        self.len = 0;
        execute(line);
        self.print_prompt();
    }
}

fn execute(line: &str) {
    let (cmd, args) = match line.split_once(' ') {
        Some((cmd, args)) => (cmd, args.trim_start()),
        None => (line, ""),
    };

    match cmd {
        "" => {}
        "help" => {
            outln!("Available commands:");
            outln!("  help        show this list (Up/Down: previous commands, PgUp/PgDn: scroll)");
            outln!("  clear       clear the screen");
            outln!("  echo TEXT   print TEXT");
            outln!("  date        current date and time from the hardware clock (alias: time)");
            outln!("  uptime      time since boot");
            outln!("  mem         memory usage");
            outln!("  memtest     run the memory subsystem self-test");
            outln!("  usertest    run user-mode (ring 3) programs, incl. blocked attacks");
            outln!("  tasks       list kernel tasks");
            outln!("  shutdown    power off (aliases: exit, quit, poweroff)");
            outln!("  reboot      restart the system (alias: restart)");
        }
        "clear" => crate::vga_buffer::clear_screen(),
        "echo" => outln!("{}", args),
        "date" | "time" => cmd_date(),
        "uptime" => cmd_uptime(),
        "mem" => cmd_mem(),
        "memtest" => cmd_memtest(),
        "usertest" => cmd_usertest(),
        "tasks" => cmd_tasks(),
        "shutdown" | "exit" | "quit" | "poweroff" => crate::power::shutdown(),
        "reboot" | "restart" => crate::power::reboot(),
        other => outln!("unknown command: {} (type 'help')", other),
    }
}

fn cmd_date() {
    match crate::rtc::read() {
        Some(dt) => outln!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} (hardware clock; UTC under QEMU by default)",
            dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
        ),
        None => outln!("date: hardware clock not available or returned invalid values"),
    }
}

fn cmd_uptime() {
    let ms = crate::scheduler::uptime_ms();
    let secs = ms / 1000;
    outln!(
        "up {}h {}m {}.{:02}s ({} timer ticks at ~18.2 Hz)",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60,
        (ms % 1000) / 10,
        crate::scheduler::timer_ticks()
    );
}

fn cmd_mem() {
    let (used, free, total) = crate::memory::heap_stats();
    outln!(
        "Kernel heap: {} KiB used, {} KiB free, {} KiB total",
        used / 1024,
        free / 1024,
        total / 1024
    );
    let f = crate::memory::frame_stats();
    outln!(
        "Physical:    {} KiB used, {} KiB free, {} KiB usable RAM",
        (f.usable - f.free) * 4,
        f.free * 4,
        f.usable * 4
    );
    outln!("             ({} of {} 4 KiB frames free)", f.free, f.usable);
}

fn cmd_memtest() {
    let mut passed = 0;
    let mut failed = 0;
    let all = crate::memtest::run(&mut |name, ok| {
        if ok {
            passed += 1;
        } else {
            failed += 1;
        }
        outln!("  [{}] {}", if ok { "PASS" } else { "FAIL" }, name);
    });
    outln!("memtest: {} ({} passed, {} failed)", if all { "PASS" } else { "FAIL" }, passed, failed);
}

fn cmd_usertest() {
    let mut passed = 0;
    let mut failed = 0;
    let all = crate::usermode::self_test(&mut |what, result, ok| {
        if ok {
            passed += 1;
        } else {
            failed += 1;
        }
        outln!("  [{}] {}", if ok { "PASS" } else { "FAIL" }, what);
        if !result.is_empty() {
            outln!("         -> {}", result);
        }
    });
    outln!("usertest: {} ({} passed, {} failed)", if all { "PASS" } else { "FAIL" }, passed, failed);
}

fn cmd_tasks() {
    let tasks = crate::task::list_tasks();
    outln!("ID   PARENT  STATE    PRIORITY");
    for t in &tasks {
        let state = alloc::format!("{:?}", t.state);
        match t.parent_id {
            Some(p) => outln!("{:<4} {:<7} {:<8} {}", t.id.as_u64(), p.as_u64(), state, t.priority),
            // Root of the task tree (the kernel init task).
            None => outln!("{:<4} {:<7} {:<8} {}", t.id.as_u64(), "-", state, t.priority),
        }
    }
    outln!("{} task(s). Note: task switching is disabled, so tasks are not executed yet.", tasks.len());
}
