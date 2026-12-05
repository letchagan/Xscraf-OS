//! CMOS real-time clock (RTC) reader.
//!
//! The RTC is read through the index/data port pair 0x70/0x71. Accesses are done
//! with interrupts disabled so an interrupt handler can't change the index between
//! our write to 0x70 and read from 0x71.
//!
//! Limitations (documented, not guessed around):
//! - The century register location is only reliably known from the ACPI FADT,
//!   which this kernel does not parse yet, so years are assumed to be 2000–2099.
//! - The RTC has no time zone. QEMU's RTC defaults to UTC (`-rtc base=utc`);
//!   real PCs running Windows usually keep local time in it.

use x86_64::instructions::interrupts;
use x86_64::instructions::port::Port;

const CMOS_INDEX: u16 = 0x70;
const CMOS_DATA: u16 = 0x71;

const REG_SECONDS: u8 = 0x00;
const REG_MINUTES: u8 = 0x02;
const REG_HOURS: u8 = 0x04;
const REG_DAY: u8 = 0x07;
const REG_MONTH: u8 = 0x08;
const REG_YEAR: u8 = 0x09;
const REG_STATUS_A: u8 = 0x0A;
const REG_STATUS_B: u8 = 0x0B;

const STATUS_A_UPDATE_IN_PROGRESS: u8 = 0x80;
const STATUS_B_24_HOUR: u8 = 0x02;
const STATUS_B_BINARY: u8 = 0x04;
const HOUR_PM_BIT: u8 = 0x80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// Raw register values, compared between two reads to detect an update in between.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Raw {
    second: u8,
    minute: u8,
    hour: u8,
    day: u8,
    month: u8,
    year: u8,
}

fn read_register(reg: u8) -> u8 {
    let mut index: Port<u8> = Port::new(CMOS_INDEX);
    let mut data: Port<u8> = Port::new(CMOS_DATA);
    // SAFETY: 0x70/0x71 are the standard CMOS ports; selecting a register and
    // reading it has no side effects beyond the index latch, and callers hold
    // interrupts off so the index/data sequence isn't interleaved.
    // Bit 7 of the index is left clear (NMI stays enabled, as the firmware set it).
    unsafe {
        index.write(reg & 0x7F);
        data.read()
    }
}

fn update_in_progress() -> bool {
    read_register(REG_STATUS_A) & STATUS_A_UPDATE_IN_PROGRESS != 0
}

fn read_raw() -> Raw {
    Raw {
        second: read_register(REG_SECONDS),
        minute: read_register(REG_MINUTES),
        hour: read_register(REG_HOURS),
        day: read_register(REG_DAY),
        month: read_register(REG_MONTH),
        year: read_register(REG_YEAR),
    }
}

fn bcd_to_binary(v: u8) -> u8 {
    (v & 0x0F) + (v >> 4) * 10
}

/// Read the current date and time from the RTC.
///
/// Returns `None` if the clock never settles or reports out-of-range values
/// (e.g. no RTC present), rather than printing garbage.
pub fn read() -> Option<DateTime> {
    // Bounded loops: an update cycle takes < 2 ms, so these limits are generous
    // but guarantee we never spin forever on broken hardware.
    const MAX_WAIT_SPINS: u32 = 1_000_000;
    const MAX_ATTEMPTS: u32 = 8;

    interrupts::without_interrupts(|| {
        let mut spins = 0;
        while update_in_progress() {
            spins += 1;
            if spins > MAX_WAIT_SPINS {
                return None;
            }
            core::hint::spin_loop();
        }

        // Read until two consecutive reads agree, so we never mix values from
        // before and after a once-per-second update.
        let mut last = read_raw();
        let mut stable = None;
        for _ in 0..MAX_ATTEMPTS {
            while update_in_progress() {
                spins += 1;
                if spins > MAX_WAIT_SPINS {
                    return None;
                }
                core::hint::spin_loop();
            }
            let now = read_raw();
            if now == last {
                stable = Some(now);
                break;
            }
            last = now;
        }
        let raw = stable?;
        let status_b = read_register(REG_STATUS_B);
        decode(raw, status_b)
    })
}

fn decode(raw: Raw, status_b: u8) -> Option<DateTime> {
    let binary = status_b & STATUS_B_BINARY != 0;
    let conv = |v: u8| if binary { v } else { bcd_to_binary(v) };

    let pm = raw.hour & HOUR_PM_BIT != 0;
    let mut hour = conv(raw.hour & !HOUR_PM_BIT);
    if status_b & STATUS_B_24_HOUR == 0 {
        // 12-hour mode: 12 AM -> 0, 1..11 PM -> 13..23, 12 PM -> 12.
        if !(1..=12).contains(&hour) {
            return None;
        }
        hour %= 12;
        if pm {
            hour += 12;
        }
    }

    let dt = DateTime {
        year: 2000 + conv(raw.year) as u16,
        month: conv(raw.month),
        day: conv(raw.day),
        hour,
        minute: conv(raw.minute),
        second: conv(raw.second),
    };

    let valid = dt.year <= 2099
        && (1..=12).contains(&dt.month)
        && (1..=31).contains(&dt.day)
        && dt.hour < 24
        && dt.minute < 60
        && dt.second < 60;
    valid.then_some(dt)
}
