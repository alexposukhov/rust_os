//! Shared text-UI plumbing for full-screen programs (editor, commander).
//!
//! A program builds an 80x25 frame of cells (`u16` = attribute << 8 | char)
//! and hands it to `Screen::present`, which diffs it against the previous
//! frame. Changed cells go straight to VGA; changed rows go to the serial port
//! as ANSI escapes, so programs work in the QEMU window and over serial.
//! `readKey` turns PS/2 scancodes and serial escape sequences into `Key`s.

use crate::drivers::ps2::{
    KEY_DELETE, KEY_DOWN, KEY_END, KEY_F1, KEY_HOME, KEY_LEFT, KEY_PGDN, KEY_PGUP, KEY_RIGHT, KEY_UP,
};
use crate::drivers::{console, serial, vga};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

pub const ROWS: usize = 25;
pub const COLS: usize = 80;
/// Default cell: light grey on black, space.
pub const BLANK: u16 = 0x0720;

#[derive(Clone, Copy, PartialEq)]
pub enum Key {
    Char(u8),
    Esc,
    Enter,
    Backspace,
    Tab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Delete,
    PageUp,
    PageDown,
    /// Function key F1..F10 (the number is 1-based).
    F(u8),
    Other,
}

/// Waits briefly for a serial byte (used to tell ESC from an ESC [ A sequence).
fn waitSerial() -> bool {
    for _ in 0..20_000 {
        if serial::hasData() {
            return true;
        }
    }
    false
}

fn parseEscape() -> Key {
    if !waitSerial() {
        return Key::Esc;
    }
    let b = serial::readByte();
    if b == b'O' {
        if !waitSerial() {
            return Key::Esc;
        }
        return match serial::readByte() {
            b'P' => Key::F(1),
            b'Q' => Key::F(2),
            b'R' => Key::F(3),
            b'S' => Key::F(4),
            b'A' => Key::Up,
            b'B' => Key::Down,
            b'C' => Key::Right,
            b'D' => Key::Left,
            b'H' => Key::Home,
            b'F' => Key::End,
            _ => Key::Other,
        };
    }
    if b != b'[' {
        return Key::Esc;
    }
    let mut number = 0u32;
    loop {
        if !waitSerial() {
            return Key::Other;
        }
        let c = serial::readByte();
        if c.is_ascii_digit() {
            number = number * 10 + (c - b'0') as u32;
            continue;
        }
        if c == b';' {
            number = 0; // modifier parameters are ignored
            continue;
        }
        return match c {
            b'A' => Key::Up,
            b'B' => Key::Down,
            b'C' => Key::Right,
            b'D' => Key::Left,
            b'H' => Key::Home,
            b'F' => Key::End,
            b'~' => match number {
                1 | 7 => Key::Home,
                4 | 8 => Key::End,
                3 => Key::Delete,
                5 => Key::PageUp,
                6 => Key::PageDown,
                11..=15 => Key::F((number - 10) as u8),
                17..=21 => Key::F((number - 11) as u8),
                _ => Key::Other,
            },
            _ => Key::Other,
        };
    }
}

/// Blocks for the next key from the keyboard or serial port.
pub fn readKey() -> Key {
    let b = console::readByte();
    match b {
        0x1B => parseEscape(),
        b'\n' => Key::Enter,
        0x08 | 0x7F => Key::Backspace,
        b'\t' => Key::Tab,
        KEY_UP => Key::Up,
        KEY_DOWN => Key::Down,
        KEY_LEFT => Key::Left,
        KEY_RIGHT => Key::Right,
        KEY_HOME => Key::Home,
        KEY_END => Key::End,
        KEY_DELETE => Key::Delete,
        KEY_PGUP => Key::PageUp,
        KEY_PGDN => Key::PageDown,
        KEY_F1..=0x99 => Key::F(b - KEY_F1 + 1),
        0x20..=0x7E => Key::Char(b),
        _ => Key::Other,
    }
}

pub fn printable(b: u8) -> u16 {
    if (0x20..0x7F).contains(&b) {
        b as u16
    } else {
        b'?' as u16
    }
}

/// A frame filled with default blank cells.
pub fn blankFrame() -> Vec<u16> {
    vec![BLANK; ROWS * COLS]
}

/// Writes `text` at (row, col), clipped to the screen width.
pub fn putText(frame: &mut [u16], row: usize, col: usize, text: &str, attr: u16) {
    for (i, b) in text.bytes().enumerate() {
        if col + i >= COLS {
            break;
        }
        frame[row * COLS + col + i] = printable(b) | (attr << 8);
    }
}

/// Fills a rectangle with spaces of the given attribute.
pub fn fillRect(frame: &mut [u16], row: usize, col: usize, height: usize, width: usize, attr: u16) {
    for r in row..(row + height).min(ROWS) {
        for c in col..(col + width).min(COLS) {
            frame[r * COLS + c] = (b' ' as u16) | (attr << 8);
        }
    }
}

/// ANSI colour escape for a VGA attribute byte.
fn sgr(attr: u16) -> String {
    if attr == 0x07 {
        return String::from("\x1b[0m"); // keep the terminal's own defaults
    }
    // VGA colour index -> ANSI colour index.
    const MAP: [u16; 8] = [0, 4, 2, 6, 1, 5, 3, 7];
    let fg = MAP[(attr & 7) as usize];
    let bg = MAP[((attr >> 4) & 7) as usize];
    let bold = if attr & 8 != 0 { ";1" } else { "" };
    format!("\x1b[0;{};{}{}m", 30 + fg, 40 + bg, bold)
}

/// Sends one screen row to the serial terminal as ANSI.
fn serialRow(r: usize, cells: &[u16]) {
    let mut out = format!("\x1b[{};1H", r + 1);
    let mut last = cells.len();
    while last > 0 && cells[last - 1] == BLANK {
        last -= 1;
    }
    let mut current = 0xFFFFu16;
    for &v in &cells[..last] {
        let attr = v >> 8;
        if attr != current {
            out.push_str(&sgr(attr));
            current = attr;
        }
        out.push((v as u8) as char);
    }
    out.push_str("\x1b[0m");
    if last < cells.len() {
        out.push_str("\x1b[K");
    }
    for b in out.bytes() {
        serial::writeByte(b);
    }
}

/// Remembers what is on screen so only differences are redrawn.
pub struct Screen {
    prev: Vec<u16>,
}

impl Screen {
    pub fn new() -> Screen {
        Screen { prev: vec![0xFFFF; ROWS * COLS] }
    }

    /// Clears the serial terminal and forces the next frame to draw everything.
    pub fn begin(&mut self) {
        for b in b"\x1b[2J\x1b[H" {
            serial::writeByte(*b);
        }
        self.prev.fill(0xFFFF);
    }

    pub fn present(&mut self, frame: &[u16], cursor: (usize, usize)) {
        for r in 0..ROWS {
            let range = r * COLS..(r + 1) * COLS;
            if frame[range.clone()] == self.prev[range.clone()] {
                continue;
            }
            for c in 0..COLS {
                let v = frame[r * COLS + c];
                if v != self.prev[r * COLS + c] {
                    vga::putCell(r, c, v as u8, (v >> 8) as u8);
                }
            }
            serialRow(r, &frame[range.clone()]);
            self.prev[range.clone()].copy_from_slice(&frame[range]);
        }
        vga::setCursor(cursor.0, cursor.1);
        for b in format!("\x1b[{};{}H", cursor.0 + 1, cursor.1 + 1).bytes() {
            serial::writeByte(b);
        }
    }

    /// Restores the plain text console.
    pub fn finish(&mut self) {
        console::clear();
    }
}
