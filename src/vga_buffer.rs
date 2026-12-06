use core::fmt;
use lazy_static::lazy_static;
use spin::Mutex;
use volatile::Volatile;
use x86_64::instructions::port::Port;

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Color {
    Black = 0,
    Blue = 1,
    Green = 2,
    Cyan = 3,
    Red = 4,
    Magenta = 5,
    Brown = 6,
    LightGray = 7,
    DarkGray = 8,
    LightBlue = 9,
    LightGreen = 10,
    LightCyan = 11,
    LightRed = 12,
    Pink = 13,
    Yellow = 14,
    White = 15,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
struct ColorCode(u8);

impl ColorCode {
    const fn new(foreground: Color, background: Color) -> ColorCode {
        ColorCode((background as u8) << 4 | (foreground as u8))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
struct ScreenChar {
    ascii_character: u8,
    color_code: ColorCode,
}

const BUFFER_HEIGHT: usize = 25;
const BUFFER_WIDTH: usize = 80;

impl ScreenChar {
    /// All-zero cell: marks never-written scrollback (keeps the static in .bss).
    const EMPTY: ScreenChar = ScreenChar { ascii_character: 0, color_code: ColorCode(0) };
}

/// Lines that scrolled off the top of the screen, kept for PageUp/PageDown.
/// 200 lines x 160 bytes = 32 KiB of static memory (not heap).
const SCROLLBACK_LINES: usize = 200;

type Row = [ScreenChar; BUFFER_WIDTH];

struct Scrollback {
    /// Ring buffer of past lines; `next` is the slot written next.
    lines: [Row; SCROLLBACK_LINES],
    next: usize,
    count: usize,
    /// Copy of the live screen, taken when the user starts scrolling back.
    saved_live: [Row; BUFFER_HEIGHT],
    /// Lines scrolled back from the live view (0 = showing the live screen).
    offset: usize,
}

impl Scrollback {
    fn push(&mut self, row: Row) {
        self.lines[self.next] = row;
        self.next = (self.next + 1) % SCROLLBACK_LINES;
        if self.count < SCROLLBACK_LINES {
            self.count += 1;
        }
    }

    /// Line `i` of the virtual screen: scrollback (oldest first) followed by the
    /// saved live screen. Valid for `i < count + BUFFER_HEIGHT`.
    fn virtual_line(&self, i: usize) -> &Row {
        if i < self.count {
            &self.lines[(self.next + SCROLLBACK_LINES - self.count + i) % SCROLLBACK_LINES]
        } else {
            &self.saved_live[i - self.count]
        }
    }
}

/// Only locked while the `WRITER` lock is held (lock order: WRITER -> SCROLLBACK).
static SCROLLBACK: Mutex<Scrollback> = Mutex::new(Scrollback {
    lines: [[ScreenChar::EMPTY; BUFFER_WIDTH]; SCROLLBACK_LINES],
    next: 0,
    count: 0,
    saved_live: [[ScreenChar::EMPTY; BUFFER_WIDTH]; BUFFER_HEIGHT],
    offset: 0,
});

#[repr(transparent)]
struct Buffer {
    chars: [[Volatile<ScreenChar>; BUFFER_WIDTH]; BUFFER_HEIGHT],
}

pub struct Writer {
    column_position: usize,
    row_position: usize,
    color_code: ColorCode,
    buffer: &'static mut Buffer,
    /// RAM copy of what is on screen. Under a hypervisor every VGA memory access is
    /// an expensive emulated exit, so reads come from here and only cells that
    /// actually change are written to VGA memory (see `put`).
    shadow: [Row; BUFFER_HEIGHT],
}

impl Writer {
    #[allow(dead_code)] // public API; internal paths use write_byte_no_cursor
    pub fn write_byte(&mut self, byte: u8) {
        self.return_to_live();
        self.write_byte_no_cursor(byte);
        self.update_cursor();
    }

    /// Write one byte without moving the hardware cursor (4 port writes);
    /// callers update the cursor once when they are done.
    fn write_byte_no_cursor(&mut self, byte: u8) {
        match byte {
            b'\n' => self.new_line(),
            b'\t' => self.write_tab(),
            0x08 => self.backspace(), // Backspace
            byte => {
                if self.column_position >= BUFFER_WIDTH {
                    self.new_line();
                }

                let row = self.row_position;
                let col = self.column_position;

                let color_code = self.color_code;
                self.put(row, col, ScreenChar {
                    ascii_character: byte,
                    color_code,
                });
                self.column_position += 1;
            }
        }
    }

    fn write_tab(&mut self) {
        // Align to next 8-column boundary
        let spaces = 8 - (self.column_position % 8);
        for _ in 0..spaces {
            if self.column_position >= BUFFER_WIDTH {
                self.new_line();
            }
            let row = self.row_position;
            let col = self.column_position;
            let blank = ScreenChar {
                ascii_character: b' ',
                color_code: self.color_code,
            };
            self.put(row, col, blank);
            self.column_position += 1;
        }
    }

    fn backspace(&mut self) {
        if self.column_position == 0 {
            if self.row_position > 0 {
                // Move to end of previous line
                self.row_position -= 1;
                self.column_position = BUFFER_WIDTH - 1;
                // Clear the character at the new position
                let row = self.row_position;
                let col = self.column_position;
                let blank = ScreenChar {
                    ascii_character: b' ',
                    color_code: self.color_code,
                };
                self.put(row, col, blank);
            }
        } else {
            self.column_position -= 1;
            let row = self.row_position;
            let col = self.column_position;
            let blank = ScreenChar {
                ascii_character: b' ',
                color_code: self.color_code,
            };
            self.put(row, col, blank);
        }
    }

    fn update_cursor(&mut self) {
        let position = self.row_position * BUFFER_WIDTH + self.column_position;
        unsafe {
            let mut port = Port::new(0x3D4);
            port.write(0x0F_u8);
            port = Port::new(0x3D5);
            port.write((position & 0xFF) as u8);

            port = Port::new(0x3D4);
            port.write(0x0E_u8);
            port = Port::new(0x3D5);
            port.write(((position >> 8) & 0xFF) as u8);
        }
    }

    pub fn write_string(&mut self, s: &str) {
        // New output always appears on the live screen, never over scrollback.
        self.return_to_live();
        for byte in s.bytes() {
            match byte {
                0x20..=0x7e | b'\n' | b'\t' | 0x08 => self.write_byte_no_cursor(byte),
                _ => self.write_byte_no_cursor(0xfe),
            }
        }
        // One cursor update per string instead of per character (4 port writes each).
        self.update_cursor();
    }

    fn new_line(&mut self) {
        if self.row_position < BUFFER_HEIGHT - 1 {
            self.row_position += 1;
        } else {
            // Keep the line that is about to disappear, then scroll up.
            SCROLLBACK.lock().push(self.shadow[0]);
            for row in 1..BUFFER_HEIGHT {
                for col in 0..BUFFER_WIDTH {
                    let character = self.shadow[row][col];
                    self.put(row - 1, col, character);
                }
            }
            self.clear_row(BUFFER_HEIGHT - 1);
        }
        self.column_position = 0;
    }

    /// Blank the whole screen and move the cursor to the top-left corner.
    pub fn clear_screen(&mut self) {
        self.return_to_live();
        for row in 0..BUFFER_HEIGHT {
            self.clear_row(row);
        }
        self.row_position = 0;
        self.column_position = 0;
        self.update_cursor();
    }

    /// Scroll the view back (`delta > 0`) or forward (`delta < 0`) by whole lines.
    pub fn scroll_view(&mut self, delta: isize) {
        let mut sb = SCROLLBACK.lock();
        if sb.count == 0 {
            return;
        }
        if sb.offset == 0 {
            if delta <= 0 {
                return;
            }
            // Entering scrollback: remember the live screen so it can be restored exactly.
            for row in 0..BUFFER_HEIGHT {
                for col in 0..BUFFER_WIDTH {
                    sb.saved_live[row][col] = self.shadow[row][col];
                }
            }
            set_cursor_visible(false);
        }
        let new_offset = (sb.offset as isize + delta).clamp(0, sb.count as isize) as usize;
        if new_offset == 0 {
            // Leave `offset` non-zero so return_to_live() actually restores the screen.
            drop(sb);
            self.return_to_live();
            return;
        }
        sb.offset = new_offset;

        let top = sb.count - new_offset;
        let blank = ScreenChar { ascii_character: b' ', color_code: self.color_code };
        for row in 0..BUFFER_HEIGHT {
            let line = sb.virtual_line(top + row);
            for col in 0..BUFFER_WIDTH {
                let cell = line[col];
                let cell = if cell == ScreenChar::EMPTY { blank } else { cell };
                self.put(row, col, cell);
            }
        }

        // Indicator in the bottom-right corner (inverted colors), e.g. " -24 lines PgUp/PgDn ".
        let mut text = IndicatorText::new();
        let _ = fmt::write(&mut text, format_args!(" -{} lines PgUp/PgDn ", new_offset));
        let indicator = ColorCode::new(Color::Black, Color::LightGray);
        let start = BUFFER_WIDTH - text.len;
        for (i, &b) in text.buf[..text.len].iter().enumerate() {
            self.put(BUFFER_HEIGHT - 1, start + i, ScreenChar { ascii_character: b, color_code: indicator });
        }
    }

    /// If the user is viewing scrollback, restore the live screen and cursor.
    pub fn return_to_live(&mut self) {
        let mut sb = SCROLLBACK.lock();
        if sb.offset == 0 {
            return;
        }
        for row in 0..BUFFER_HEIGHT {
            for col in 0..BUFFER_WIDTH {
                self.put(row, col, sb.saved_live[row][col]);
            }
        }
        sb.offset = 0;
        set_cursor_visible(true);
        self.update_cursor();
    }

    /// Set one screen cell, touching VGA memory only if the cell actually changes.
    fn put(&mut self, row: usize, col: usize, ch: ScreenChar) {
        if self.shadow[row][col] != ch {
            self.shadow[row][col] = ch;
            self.buffer.chars[row][col].write(ch);
        }
    }

    fn clear_row(&mut self, row: usize) {
        let blank = ScreenChar {
            ascii_character: b' ',
            color_code: self.color_code,
        };
        for col in 0..BUFFER_WIDTH {
            self.put(row, col, blank);
        }
    }
}

/// Small fixed buffer for the scrollback indicator (no heap allocation).
struct IndicatorText {
    buf: [u8; 32],
    len: usize,
}

impl IndicatorText {
    fn new() -> Self {
        IndicatorText { buf: [0; 32], len: 0 }
    }
}

impl fmt::Write for IndicatorText {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let end = self.len.checked_add(bytes.len()).filter(|&e| e <= self.buf.len()).ok_or(fmt::Error)?;
        self.buf[self.len..end].copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
}

/// Show or hide the hardware text cursor (CRTC register 0x0A, bit 5 = cursor disable).
fn set_cursor_visible(visible: bool) {
    let mut index: Port<u8> = Port::new(0x3D4);
    let mut data: Port<u8> = Port::new(0x3D5);
    // SAFETY: standard VGA CRTC index/data ports; only the cursor-disable bit is changed.
    unsafe {
        index.write(0x0A);
        let value = data.read();
        data.write(if visible { value & !0x20 } else { value | 0x20 });
    }
}

impl fmt::Write for Writer {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_string(s);
        Ok(())
    }
}

lazy_static! {
    pub static ref WRITER: Mutex<Writer> = {
        // SAFETY: 0xb8000 is the VGA text buffer, identity-mapped by memory::init and
        // by the bootloader before it; only this Writer accesses it.
        let buffer: &'static mut Buffer = unsafe { &mut *(0xb8000 as *mut Buffer) };
        // Start the shadow as an exact copy of the screen (whatever the bootloader left),
        // so `put` never skips a write that is really needed.
        let mut shadow = [[ScreenChar::EMPTY; BUFFER_WIDTH]; BUFFER_HEIGHT];
        for (row, line) in shadow.iter_mut().enumerate() {
            for (col, cell) in line.iter_mut().enumerate() {
                *cell = buffer.chars[row][col].read();
            }
        }
        Mutex::new(Writer {
            column_position: 0,
            row_position: 0,
            color_code: ColorCode::new(Color::LightGreen, Color::Black),
            buffer,
            shadow,
        })
    };
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => ($crate::vga_buffer::_print(format_args!($($arg)*)));
}

#[macro_export]
macro_rules! println {
    () => ($crate::print!("\n"));
    ($($arg:tt)*) => ($crate::print!("{}\n", format_args!($($arg)*)));
}

/// Clear the VGA console.
pub fn clear_screen() {
    x86_64::instructions::interrupts::without_interrupts(|| {
        WRITER.lock().clear_screen();
    });
}

/// Lines moved per PageUp/PageDown (one screen, keeping one line of context).
const PAGE_LINES: isize = (BUFFER_HEIGHT - 1) as isize;

/// PageUp: show older output.
pub fn scroll_page_up() {
    x86_64::instructions::interrupts::without_interrupts(|| {
        WRITER.lock().scroll_view(PAGE_LINES);
    });
}

/// PageDown: show newer output (returns to the live screen at the bottom).
pub fn scroll_page_down() {
    x86_64::instructions::interrupts::without_interrupts(|| {
        WRITER.lock().scroll_view(-PAGE_LINES);
    });
}

/// Leave scrollback and show the live screen (no-op if already live).
pub fn return_to_live() {
    x86_64::instructions::interrupts::without_interrupts(|| {
        WRITER.lock().return_to_live();
    });
}

#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    use core::fmt::Write;
    use x86_64::instructions::interrupts;

    // Temporarily disable interrupts while holding the VGA lock
    interrupts::without_interrupts(|| {
        WRITER.lock().write_fmt(args).unwrap();
    });
}