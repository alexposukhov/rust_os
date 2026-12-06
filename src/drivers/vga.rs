//! VGA text mode (80x25) driver.

use super::port::{inb, outb};
use crate::sync::Global;
use alloc::vec::Vec;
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

/// Direct cell write for full-screen programs such as the editor.
pub fn putCell(row: usize, col: usize, ch: u8, attr: u8) {
    if row < ROWS && col < COLS {
        put(row, col, ch, attr);
    }
}

/// Moves the hardware cursor without touching the console's own position.
pub fn setCursor(row: usize, col: usize) {
    let pos = row * COLS + col;
    outb(0x3D4, 0x0F);
    outb(0x3D5, (pos & 0xFF) as u8);
    outb(0x3D4, 0x0E);
    outb(0x3D5, ((pos >> 8) & 0xFF) as u8);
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

// ---------------------------------------------------------------------------
// Text-mode save/restore around graphics mode.
//
// Design decision: the Bochs linear framebuffer and the VGA text planes are
// the same video RAM, so entering graphics mode destroys the text font (plane
// 2) and the screen contents, and QEMU rewrites VGA registers (e.g. the
// graphics-controller memory map). Before switching we snapshot registers,
// font and screen; after switching back we put everything back.
// ---------------------------------------------------------------------------

const FONT_BYTES: usize = 256 * 32;
const FONT_BASE: usize = 0xA0000;

pub struct SavedState {
    misc: u8,
    seq: [u8; 5],
    gc: [u8; 9],
    cr: [u8; 25],
    ar: [u8; 21],
    font: Vec<u8>,
    text: Vec<u16>,
    row: usize,
    col: usize,
}

fn writeSeq(i: u8, v: u8) {
    outb(0x3C4, i);
    outb(0x3C5, v);
}

fn readSeq(i: u8) -> u8 {
    outb(0x3C4, i);
    inb(0x3C5)
}

fn writeGc(i: u8, v: u8) {
    outb(0x3CE, i);
    outb(0x3CF, v);
}

fn readGc(i: u8) -> u8 {
    outb(0x3CE, i);
    inb(0x3CF)
}

fn writeCr(i: u8, v: u8) {
    outb(0x3D4, i);
    outb(0x3D5, v);
}

fn readCr(i: u8) -> u8 {
    outb(0x3D4, i);
    inb(0x3D5)
}

fn writeAr(i: u8, v: u8) {
    inb(0x3DA); // reset the attribute controller index/data flip-flop
    outb(0x3C0, i);
    outb(0x3C0, v);
}

fn readAr(i: u8) -> u8 {
    inb(0x3DA);
    outb(0x3C0, i);
    inb(0x3C1)
}

/// Programs the registers captured in `s` (colour-mode I/O addresses).
fn writeRegisters(s: &SavedState) {
    outb(0x3C2, s.misc);
    writeSeq(0, 0x01); // synchronous reset while changing clocking/memory modes
    for i in 1..5u8 {
        writeSeq(i, s.seq[i as usize]);
    }
    writeSeq(0, 0x03);
    writeCr(0x11, s.cr[0x11] & 0x7F); // unlock CRTC registers 0-7
    for i in 0..25u8 {
        if i != 0x11 {
            writeCr(i, s.cr[i as usize]);
        }
    }
    writeCr(0x11, s.cr[0x11]);
    for i in 0..9u8 {
        writeGc(i, s.gc[i as usize]);
    }
    for i in 0..21u8 {
        writeAr(i, s.ar[i as usize]);
    }
    inb(0x3DA);
    outb(0x3C0, 0x20); // re-enable video output
}

/// Maps plane 2 (the font plane) linearly at 0xA0000.
fn openFontPlane() {
    writeSeq(2, 0x04); // write only plane 2
    writeSeq(4, 0x07); // sequential access, no odd/even
    writeGc(1, 0x00);
    writeGc(3, 0x00);
    writeGc(4, 0x02); // read plane 2
    writeGc(5, 0x00);
    writeGc(6, 0x04); // 64 KiB window at 0xA0000
    writeGc(8, 0xFF);
}

fn captureRegisters() -> SavedState {
    let mut s = SavedState {
        misc: inb(0x3CC),
        seq: [0; 5],
        gc: [0; 9],
        cr: [0; 25],
        ar: [0; 21],
        font: Vec::new(),
        text: Vec::new(),
        row: 0,
        col: 0,
    };
    for i in 0..5u8 {
        s.seq[i as usize] = readSeq(i);
    }
    for i in 0..9u8 {
        s.gc[i as usize] = readGc(i);
    }
    for i in 0..25u8 {
        s.cr[i as usize] = readCr(i);
    }
    for i in 0..21u8 {
        s.ar[i as usize] = readAr(i);
    }
    inb(0x3DA);
    outb(0x3C0, 0x20);
    s
}

/// Call while still in text mode, before enabling the framebuffer.
pub fn saveState() -> SavedState {
    let mut s = captureRegisters();
    openFontPlane();
    for i in 0..FONT_BYTES {
        // SAFETY: with the font plane mapped, 0xA0000.. is 64 KiB of VGA RAM.
        s.font.push(unsafe { read_volatile((FONT_BASE + i) as *const u8) });
    }
    writeRegisters(&s);
    for r in 0..ROWS {
        for c in 0..COLS {
            // SAFETY: text-mode buffer, indices in range.
            s.text.push(unsafe { read_volatile(cell(r, c)) });
        }
    }
    let v = VGA.get();
    s.row = v.row;
    s.col = v.col;
    s
}

/// Call after leaving graphics mode: restores registers, font and screen.
pub fn restoreState(s: &SavedState) {
    writeRegisters(s);
    openFontPlane();
    for (i, b) in s.font.iter().enumerate() {
        // SAFETY: font plane is mapped at 0xA0000 (see openFontPlane).
        unsafe { write_volatile((FONT_BASE + i) as *mut u8, *b) };
    }
    writeRegisters(s);
    for r in 0..ROWS {
        for c in 0..COLS {
            // SAFETY: text-mode buffer, indices in range.
            unsafe { write_volatile(cell(r, c), s.text[r * COLS + c]) };
        }
    }
    let v = VGA.get();
    v.row = s.row;
    v.col = s.col;
    updateCursor(v);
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
