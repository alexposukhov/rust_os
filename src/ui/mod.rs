//! Desktop skeleton: software-rendered into a back buffer, blitted to the
//! BGA framebuffer. Draggable windows, taskbar with uptime, mouse cursor.
//! Enabled on demand with the `gui` shell command (Esc or Q returns to text).

mod font;
mod navigator;

use crate::drivers::{framebuffer, ps2, vga};
use crate::{interrupts, process};
use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

// Default mode; override with `gui WIDTH HEIGHT`. QEMU's std VGA has 16 MiB
// of video memory, so W*H*4 must stay under that (1920x1080 = 8.3 MB). The
// back buffer is the same size and comes from the kernel heap.
const DEFAULT_WIDTH: usize = 1920;
const DEFAULT_HEIGHT: usize = 1080;
const MAX_PIXELS: usize = 16 * 1024 * 1024 / 4;
const TITLE_H: i32 = 28;
const TASKBAR_H: i32 = 28;

struct Canvas<'a> {
    buf: &'a mut [u32],
    w: i32,
    h: i32,
}

impl<'a> Canvas<'a> {
    fn fillRect(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for row in y0..y1 {
            let start = (row * self.w + x0) as usize;
            let end = (row * self.w + x1) as usize;
            self.buf[start..end].fill(color);
        }
    }

    fn drawText(&mut self, x: i32, y: i32, text: &str, color: u32, scale: i32) {
        let mut cx = x;
        for c in text.chars() {
            if let Some(g) = font::glyph(c) {
                for (ry, rowBits) in g.iter().enumerate() {
                    for rx in 0..5 {
                        if *rowBits & (0x10u8 >> rx) != 0 {
                            self.fillRect(cx + rx * scale, y + ry as i32 * scale, scale, scale, color);
                        }
                    }
                }
            }
            cx += 6 * scale;
        }
    }

    fn drawCursor(&mut self, x: i32, y: i32) {
        for r in 0..16i32 {
            let width = (r / 2 + 1).min(9);
            for c in 0..width {
                let edge = c == 0 || c == width - 1 || r == 15;
                self.fillRect(x + c, y + r, 1, 1, if edge { 0x000000 } else { 0xFFFFFF });
            }
        }
    }
}

struct Window {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    title: &'static str,
    lines: &'static [&'static str],
    /// Some for the file navigator window (its content is drawn by navigator.rs).
    nav: Option<navigator::Navigator>,
}

fn drawWindow(c: &mut Canvas, win: &Window, active: bool) {
    c.fillRect(win.x + 5, win.y + 5, win.w, win.h, 0x0A1018); // drop shadow
    c.fillRect(win.x, win.y, win.w, win.h, 0xD8D8D8);
    c.fillRect(win.x, win.y, win.w, TITLE_H, if active { 0x2060C0 } else { 0x607090 });
    c.drawText(win.x + 8, win.y + 7, win.title, 0xFFFFFF, 2);
    c.fillRect(win.x + win.w - 24, win.y + 6, 16, 16, 0xC04040);
    if let Some(nav) = &win.nav {
        nav.draw(c, win);
        return;
    }
    for (i, line) in win.lines.iter().enumerate() {
        c.drawText(win.x + 12, win.y + TITLE_H + 14 + i as i32 * 24, line, 0x202020, 2);
    }
}

fn drawScene(c: &mut Canvas, windows: &[Window], mouse: (i32, i32)) {
    for row in 0..c.h {
        let shade = (row * 0x50 / c.h) as u32;
        c.fillRect(0, row, c.w, 1, (0x10 << 16) | ((0x30 + shade) << 8) | (0x70 + shade));
    }
    for (i, win) in windows.iter().enumerate() {
        drawWindow(c, win, i + 1 == windows.len());
    }
    c.fillRect(0, c.h - TASKBAR_H, c.w, TASKBAR_H, 0x1C2430);
    c.fillRect(4, c.h - TASKBAR_H + 4, 96, 20, 0x3070D0);
    c.drawText(12, c.h - TASKBAR_H + 7, "RUSTOS", 0xFFFFFF, 2);
    let uptime = format!("UP {}", process::uptimeSeconds());
    c.drawText(c.w - 130, c.h - TASKBAR_H + 7, &uptime, 0xE0E0E0, 2);
    c.drawCursor(mouse.0, mouse.1);
}

/// Runs the desktop until Esc/Q. Returns to the text console afterwards.
pub fn run(requested: Option<(usize, usize)>) {
    let (reqW, reqH) = requested.unwrap_or((DEFAULT_WIDTH, DEFAULT_HEIGHT));
    if reqW < 640 || reqH < 480 || reqW > 2560 || reqH > 1600 || reqW * reqH > MAX_PIXELS {
        println!("gui: unsupported size {}x{} (min 640x480, max 16 MiB of pixels)", reqW, reqH);
        return;
    }
    // Graphics mode clobbers the text font/screen/registers; keep a copy.
    let savedText = vga::saveState();
    let (width, height) = match framebuffer::init(reqW, reqH) {
        Some(mode) => mode,
        None => {
            println!("gui: no Bochs VGA framebuffer found (start QEMU with -vga std)");
            return;
        }
    };
    println!("gui: requested {}x{}, card reports {}x{}", reqW, reqH, width, height);
    ps2::setMouseBounds(width as i32, height as i32);
    let mut back = vec![0u32; width * height];
    let mut windows: Vec<Window> = vec![
        Window {
            x: 60,
            y: 60,
            w: 380,
            h: 150,
            title: "WELCOME",
            lines: &["WELCOME TO RUSTOS", "DRAG ME BY MY TITLE BAR", "ESC OR Q: BACK TO SHELL"],
            nav: None,
        },
        Window {
            x: 300,
            y: 200,
            w: 380,
            h: 150,
            title: "SYSTEM",
            lines: &["KERNEL: RUST NO STD", "SCREEN: 32 BIT COLOR", "INPUT: PS2 MOUSE"],
            nav: None,
        },
        // File navigator: opens on "/" and is the active window at start.
        Window {
            x: 90,
            y: 40,
            w: (width as i32 - 130).clamp(300, 760),
            h: (height as i32 - TASKBAR_H - 70).clamp(240, 520),
            title: "FILES",
            lines: &[],
            nav: Some(navigator::Navigator::create()),
        },
    ];
    let mut drag: Option<(i32, i32)> = None;
    let mut lastButtons = 0u8;
    let mut lastSeq = u32::MAX;
    let mut lastSecond = u64::MAX;
    let mut dirty = true;
    loop {
        while let Some(key) = ps2::popKey() {
            if key == 0x1B || key == b'q' || key == b'Q' {
                framebuffer::shutdown();
                vga::restoreState(&savedText);
                return;
            }
            // Other keys go to the navigator when it is the top window.
            if let Some(top) = windows.last_mut() {
                let h = top.h;
                if let Some(nav) = top.nav.as_mut() {
                    dirty |= nav.handleKey(key, h);
                }
            }
        }
        let (mx, my, buttons, seq) = ps2::mouseSnapshot();
        let left = buttons & 1 != 0;
        let wasLeft = lastButtons & 1 != 0;
        if left && !wasLeft {
            drag = None;
            for i in (0..windows.len()).rev() {
                let hit = {
                    let w = &windows[i];
                    mx >= w.x && mx < w.x + w.w && my >= w.y && my < w.y + w.h
                };
                if hit {
                    let w = windows.remove(i);
                    let inTitle = my < w.y + TITLE_H;
                    if inTitle {
                        drag = Some((mx - w.x, my - w.y));
                    }
                    windows.push(w); // raise to top
                    if !inTitle {
                        if let Some(mut top) = windows.pop() {
                            if let Some(mut nav) = top.nav.take() {
                                nav.handleClick(mx, my, &top);
                                top.nav = Some(nav);
                            }
                            windows.push(top);
                        }
                    }
                    break;
                }
            }
        }
        if !left {
            drag = None;
        }
        if let Some((ox, oy)) = drag {
            if let Some(w) = windows.last_mut() {
                w.x = mx - ox;
                w.y = my - oy;
            }
        }
        let second = process::uptimeSeconds();
        if dirty || seq != lastSeq || buttons != lastButtons || second != lastSecond {
            dirty = false;
            let mut canvas = Canvas { buf: &mut back, w: width as i32, h: height as i32 };
            drawScene(&mut canvas, &windows, (mx, my));
            framebuffer::blit(&back);
            lastSeq = seq;
            lastSecond = second;
        }
        lastButtons = buttons;
        process::yieldNow();
        interrupts::waitForInterrupt();
    }
}
