//! i8042 PS/2 controller: keyboard (scancode set 1, US layout) and mouse.
//! Both devices share port 0x60, so a single IRQ routine drains the buffer and
//! uses status bit 5 to tell mouse bytes from keyboard bytes.

use super::port::{inb, outb};
use crate::interrupts;
use crate::sync::Global;

const QUEUE_SIZE: usize = 128;

// Special key codes pushed into the input queue (not valid ASCII).
pub const KEY_UP: u8 = 0x80;
pub const KEY_DOWN: u8 = 0x81;
pub const KEY_LEFT: u8 = 0x82;
pub const KEY_RIGHT: u8 = 0x83;
pub const KEY_HOME: u8 = 0x84;
pub const KEY_END: u8 = 0x85;
pub const KEY_DELETE: u8 = 0x86;
pub const KEY_PGUP: u8 = 0x87;
pub const KEY_PGDN: u8 = 0x88;
/// F1..F10 are KEY_F1 .. KEY_F1 + 9.
pub const KEY_F1: u8 = 0x90;

struct State {
    queue: [u8; QUEUE_SIZE],
    head: usize,
    tail: usize,
    shift: bool,
    ctrl: bool,
    caps: bool,
    ext: bool,
    mouseBuf: [u8; 3],
    mouseIdx: usize,
    mouseX: i32,
    mouseY: i32,
    mouseButtons: u8,
    mouseSeq: u32,
    boundW: i32,
    boundH: i32,
    /// True while the VMware-style absolute pointer (QEMU vmmouse) is active.
    absolute: bool,
}

static STATE: Global<State> = Global::new(State {
    queue: [0; QUEUE_SIZE],
    head: 0,
    tail: 0,
    shift: false,
    ctrl: false,
    caps: false,
    ext: false,
    mouseBuf: [0; 3],
    mouseIdx: 0,
    mouseX: 512,
    mouseY: 384,
    mouseButtons: 0,
    mouseSeq: 0,
    boundW: 1024,
    boundH: 768,
    absolute: false,
});

const NORMAL: &[u8] = b"\0\x1b1234567890-=\x08\tqwertyuiop[]\n\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
const SHIFTED: &[u8] = b"\0\x1b!@#$%^&*()_+\x08\tQWERTYUIOP{}\n\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";

fn waitWrite() {
    for _ in 0..100_000 {
        if inb(0x64) & 0x02 == 0 {
            return;
        }
    }
}

fn waitRead() -> bool {
    for _ in 0..100_000 {
        if inb(0x64) & 0x01 != 0 {
            return true;
        }
    }
    false
}

fn writeCommand(cmd: u8) {
    waitWrite();
    outb(0x64, cmd);
}

fn writeData(data: u8) {
    waitWrite();
    outb(0x60, data);
}

fn mouseWrite(data: u8) {
    writeCommand(0xD4);
    writeData(data);
    if waitRead() {
        inb(0x60); // ACK (0xFA)
    }
}

pub fn init() {
    // Drain stale bytes.
    for _ in 0..32 {
        if inb(0x64) & 0x01 == 0 {
            break;
        }
        inb(0x60);
    }
    writeCommand(0xA8); // enable auxiliary (mouse) port
    writeCommand(0x20); // read config byte
    let mut config = if waitRead() { inb(0x60) } else { 0x45 };
    config |= 0x03; // IRQ1 + IRQ12 enabled
    config &= !0x30; // clocks enabled for both ports
    writeCommand(0x60);
    writeData(config);
    mouseWrite(0xF6); // defaults
    mouseWrite(0xF4); // enable streaming
}

fn pushKey(st: &mut State, c: u8) {
    let next = (st.tail + 1) % QUEUE_SIZE;
    if next != st.head {
        st.queue[st.tail] = c;
        st.tail = next;
    }
}

fn keyByte(st: &mut State, sc: u8) {
    if sc == 0xE0 {
        st.ext = true;
        return;
    }
    let ext = st.ext;
    st.ext = false;
    let release = sc & 0x80 != 0;
    let code = (sc & 0x7F) as usize;
    if ext {
        // Navigation keys are delivered as bytes >= 0x80 (the shell ignores
        // them; the editor understands them).
        if !release {
            let special = match code {
                0x48 => KEY_UP,
                0x50 => KEY_DOWN,
                0x4B => KEY_LEFT,
                0x4D => KEY_RIGHT,
                0x47 => KEY_HOME,
                0x4F => KEY_END,
                0x53 => KEY_DELETE,
                0x49 => KEY_PGUP,
                0x51 => KEY_PGDN,
                _ => 0,
            };
            if special != 0 {
                pushKey(st, special);
            }
        }
        return;
    }
    match code {
        0x2A | 0x36 => {
            st.shift = !release;
            return;
        }
        0x1D => {
            st.ctrl = !release;
            return;
        }
        0x3A => {
            if !release {
                st.caps = !st.caps;
            }
            return;
        }
        _ => {}
    }
    if (0x3B..=0x44).contains(&code) {
        // F1..F10
        if !release {
            pushKey(st, KEY_F1 + (code - 0x3B) as u8);
        }
        return;
    }
    if release || code >= NORMAL.len() {
        return;
    }
    let mut c = if st.shift { SHIFTED[code] } else { NORMAL[code] };
    if c == 0 {
        return;
    }
    if st.caps && c.is_ascii_alphabetic() {
        c = if c.is_ascii_lowercase() { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() };
    }
    if st.ctrl && c.is_ascii_alphabetic() {
        c = c.to_ascii_lowercase() - b'a' + 1;
    }
    pushKey(st, c);
}

// --- Absolute pointer (VMware backdoor, QEMU's `vmmouse`) -------------------
// Design decision: with plain PS/2 the guest only sees relative motion, so a
// host window that grabs/scales the cursor drifts away from the on-screen
// pointer and edges (e.g. a window's close button) cannot be reached. When
// QEMU offers the vmmouse we switch it to absolute mode: the host cursor
// position over the display *is* the pointer position, no grab needed.
// The backdoor is an `in eax, dx` with a magic value; results come back in
// eax/ebx/ecx/edx. rbx cannot be named in Rust inline asm, so it is swapped.
const VM_MAGIC: u32 = 0x564D_5868;
const VM_PORT: u32 = 0x5658;
const VM_CMD_GETVERSION: u32 = 10;
const VM_CMD_DATA: u32 = 39;
const VM_CMD_STATUS: u32 = 40;
const VM_CMD_COMMAND: u32 = 41;
const VM_ENABLE: u32 = 0x4541_4552;
const VM_DISABLE: u32 = 0x0000_00F5;
const VM_REQUEST_RELATIVE: u32 = 0x4C45_5252;
const VM_REQUEST_ABSOLUTE: u32 = 0x5342_4152;
const VM_VERSION_ID: u32 = 0x3442_554A;
const VM_ERROR: u32 = 0xFFFF_0000;
const VM_RELATIVE_PACKET: u32 = 0x0001_0000;

/// Returns (eax, ebx, ecx, edx) after the backdoor call.
fn backdoor(cmd: u32, arg: u32) -> (u32, u32, u32, u32) {
    let a: u32;
    let b: u64;
    let c: u32;
    let d: u32;
    // SAFETY: the backdoor port is handled by the hypervisor (QEMU) and only
    // changes the listed registers; callers check the magic in the reply before
    // trusting it. rbx is saved/restored around the instruction via `xchg`.
    unsafe {
        core::arch::asm!(
            "xchg {t}, rbx",
            "in eax, dx",
            "xchg {t}, rbx",
            t = inout(reg) arg as u64 => b,
            inout("eax") VM_MAGIC => a,
            inout("ecx") cmd => c,
            inout("edx") VM_PORT => d,
            options(nostack)
        );
    }
    (a, b as u32, c, d)
}

/// Switches to absolute pointer mode if QEMU's vmmouse is present.
pub fn enableAbsolute() -> bool {
    let was = interrupts::disable();
    let ok = (|| {
        let (_, magic, _, _) = backdoor(VM_CMD_GETVERSION, 0);
        if magic != VM_MAGIC {
            return false;
        }
        backdoor(VM_CMD_COMMAND, VM_ENABLE);
        let (status, _, _, _) = backdoor(VM_CMD_STATUS, 0);
        if status & VM_ERROR == VM_ERROR {
            return false;
        }
        let (version, _, _, _) = backdoor(VM_CMD_DATA, 1);
        if version != VM_VERSION_ID {
            return false;
        }
        backdoor(VM_CMD_COMMAND, VM_REQUEST_ABSOLUTE);
        true
    })();
    STATE.get().absolute = ok;
    interrupts::restore(was);
    ok
}

/// Returns the pointer to plain relative PS/2 mode (used when the GUI closes).
pub fn releaseAbsolute() {
    let was = interrupts::disable();
    let st = STATE.get();
    if st.absolute {
        backdoor(VM_CMD_COMMAND, VM_REQUEST_RELATIVE);
        backdoor(VM_CMD_COMMAND, VM_DISABLE);
        st.absolute = false;
    }
    interrupts::restore(was);
}

pub fn absoluteActive() -> bool {
    STATE.get().absolute
}

/// Drains the vmmouse event queue (called from the mouse IRQ).
fn pollAbsolute(st: &mut State) {
    for _ in 0..16 {
        let (status, _, _, _) = backdoor(VM_CMD_STATUS, 0);
        if status & VM_ERROR == VM_ERROR || status & 0xFFFF < 4 {
            return;
        }
        let (flags, x, y, _wheel) = backdoor(VM_CMD_DATA, 4);
        st.mouseButtons = (((flags & 0x20) != 0) as u8) | ((((flags & 0x10) != 0) as u8) << 1) | ((((flags & 0x08) != 0) as u8) << 2);
        if flags & VM_RELATIVE_PACKET != 0 {
            st.mouseX = (st.mouseX + x as i32).max(0).min(st.boundW - 1);
            st.mouseY = (st.mouseY + y as i32).max(0).min(st.boundH - 1);
        } else {
            // Absolute coordinates span 0..0xFFFF over the whole display.
            st.mouseX = ((x as i64 * st.boundW as i64) >> 16).max(0).min(st.boundW as i64 - 1) as i32;
            st.mouseY = ((y as i64 * st.boundH as i64) >> 16).max(0).min(st.boundH as i64 - 1) as i32;
        }
        st.mouseSeq = st.mouseSeq.wrapping_add(1);
    }
}

fn mouseByte(st: &mut State, b: u8) {
    if st.mouseIdx == 0 && b & 0x08 == 0 {
        return; // out of sync, wait for a first packet byte
    }
    st.mouseBuf[st.mouseIdx] = b;
    st.mouseIdx += 1;
    if st.mouseIdx < 3 {
        return;
    }
    st.mouseIdx = 0;
    let flags = st.mouseBuf[0];
    if flags & 0xC0 != 0 {
        return; // overflow, drop packet
    }
    let dx = st.mouseBuf[1] as i32 - (((flags as i32) << 4) & 0x100);
    let dy = st.mouseBuf[2] as i32 - (((flags as i32) << 3) & 0x100);
    st.mouseX = (st.mouseX + dx).max(0).min(st.boundW - 1);
    st.mouseY = (st.mouseY - dy).max(0).min(st.boundH - 1);
    st.mouseButtons = flags & 0x07;
    st.mouseSeq = st.mouseSeq.wrapping_add(1);
}

/// Called from IRQ1 and IRQ12.
pub fn handleIrq() {
    let st = STATE.get();
    for _ in 0..16 {
        let status = inb(0x64);
        if status & 0x01 == 0 {
            break;
        }
        let byte = inb(0x60);
        if status & 0x20 != 0 {
            if st.absolute {
                pollAbsolute(st); // the byte itself is only a wake-up marker
            } else {
                mouseByte(st, byte);
            }
        } else {
            keyByte(st, byte);
        }
    }
}

pub fn popKey() -> Option<u8> {
    let was = interrupts::disable();
    let st = STATE.get();
    let result = if st.head != st.tail {
        let c = st.queue[st.head];
        st.head = (st.head + 1) % QUEUE_SIZE;
        Some(c)
    } else {
        None
    };
    interrupts::restore(was);
    result
}

/// Removes a pending Ctrl-C (0x03) from the key queue; true if there was one.
pub fn takeInterrupt() -> bool {
    let was = interrupts::disable();
    let st = STATE.get();
    let mut kept = [0u8; QUEUE_SIZE];
    let mut n = 0;
    let mut found = false;
    let mut i = st.head;
    while i != st.tail {
        let c = st.queue[i];
        if c == 0x03 && !found {
            found = true;
        } else {
            kept[n] = c;
            n += 1;
        }
        i = (i + 1) % QUEUE_SIZE;
    }
    if found {
        st.queue = kept;
        st.head = 0;
        st.tail = n;
    }
    interrupts::restore(was);
    found
}

pub fn setMouseBounds(w: i32, h: i32) {
    let was = interrupts::disable();
    let st = STATE.get();
    st.boundW = w;
    st.boundH = h;
    st.mouseX = w / 2;
    st.mouseY = h / 2;
    interrupts::restore(was);
}

/// Returns (x, y, buttons, sequence number that changes on every packet).
pub fn mouseSnapshot() -> (i32, i32, u8, u32) {
    let was = interrupts::disable();
    let st = STATE.get();
    let r = (st.mouseX, st.mouseY, st.mouseButtons, st.mouseSeq);
    interrupts::restore(was);
    r
}
