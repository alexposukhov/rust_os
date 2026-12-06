//! VGA text mode (80x25) driver.

use super::port::outb;
use crate::sync::Global;
use core::ptr::{read_volatile, write_volatile};

const BUFFER: usize = 0xB8000;
const COLS: usize = 80;
const ROWS: usize = 25;

struct Vga {
    row: usize,
    col: usize,
    color: u8,
}

static VGA: Global<Vga> = Global::new(Vga { row: 0, col: 0, color: 0x07 });

fn cell(row: usize, col: usize) -> *mut u16 {
    (BUFFER + (row * COLS + col) * 2) as *mut u16
}

fn put(row: usize, col: usize, ch: u8, color: u8) {
    let value = ((color as u16) << 8) | (ch as u16);
    // SAFETY: row/col are always within the 80x25 text buffer.
    unsafe { write_volatile(cell(row, col), value) }
}

fn updateCursor(v: &Vga) {
    let pos = v.row * COLS + v.col;
    outb(0x3D4, 0x0F);
    outb(0x3D5, (pos & 0xFF) as u8);
    outb(0x3D4, 0x0E);
    outb(0x3D5, ((pos >> 8) & 0xFF) as u8);
}

pub fn init() {
    clear();
}

pub fn clear() {
    let v = VGA.get();
    for r in 0..ROWS {
        for c in 0..COLS {
            put(r, c, b' ', v.color);
        }
    }
    v.row = 0;
    v.col = 0;
    updateCursor(v);
}

fn scroll(v: &Vga) {
    for r in 1..ROWS {
        for c in 0..COLS {
            // SAFETY: indices are inside the text buffer.
            let value = unsafe { read_volatile(cell(r, c)) };
            unsafe { write_volatile(cell(r - 1, c), value) };
        }
    }
    for c in 0..COLS {
        put(ROWS - 1, c, b' ', v.color);
    }
}

fn newline(v: &mut Vga) {
    v.col = 0;
    if v.row + 1 >= ROWS {
        scroll(v);
    } else {
        v.row += 1;
    }
}

pub fn putByte(byte: u8) {
    let v = VGA.get();
    match byte {
        b'\n' => newline(v),
        b'\r' => v.col = 0,
        0x08 => {
            if v.col > 0 {
                v.col -= 1;
            }
        }
        b'\t' => {
            v.col = (v.col + 8) & !7;
            if v.col >= COLS {
                newline(v);
            }
        }
        _ => {
            let ch = if (0x20..0x7F).contains(&byte) { byte } else { b'?' };
            put(v.row, v.col, ch, v.color);
            v.col += 1;
            if v.col >= COLS {
                newline(v);
            }
        }
    }
    updateCursor(v);
}
