//! Desktop skeleton: software-rendered into a back buffer, blitted to the
//! BGA framebuffer. Draggable windows, taskbar with uptime, mouse cursor.
//! Enabled on demand with the `gui` shell command. Taskbar: FILES (navigator),
//! WEB (browser), EXIT; Esc or Q also returns to text (unless the browser's
//! address bar is being edited).

mod browser;
mod font;
mod html;
mod navigator;

use crate::drivers::{framebuffer, ps2, vga};
use crate::{interrupts, process};
use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

// Default mode (fits a normal host window); override with `gui WIDTH HEIGHT`,
// e.g. `gui 1920 1080` when QEMU runs fullscreen on a big monitor. QEMU's std VGA has 16 MiB
// of video memory, so W*H*4 must stay under that (1920x1080 = 8.3 MB). The
// back buffer is the same size and comes from the kernel heap.
const DEFAULT_WIDTH: usize = 1280;
const DEFAULT_HEIGHT: usize = 720;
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
    /// Some for the web browser window (browser.rs).
    browser: Option<browser::Browser>,
}

/// Taskbar buttons: (x, width, label, action).
#[derive(Clone, Copy, PartialEq)]
enum Task {
    Files,
    Web,
    Exit,
}

fn taskButtons(screenW: i32) -> [(i32, i32, &'static str, Task); 3] {
    [(108, 72, "FILES", Task::Files), (188, 56, "WEB", Task::Web), (screenW - 216, 72, "EXIT", Task::Exit)]
}

/// Keeps a window inside the desktop area (above the taskbar): shrinks it if it
/// is bigger than the area and moves it so no edge (title bar, close button) is off screen.
fn fitWindow(win: &mut Window, areaW: i32, areaH: i32) {
    win.w = win.w.min(areaW);
    win.h = win.h.min(areaH);
    win.x = win.x.clamp(0, (areaW - win.w).max(0));
    win.y = win.y.clamp(0, (areaH - win.h).max(0));
}

fn newFilesWindow(width: usize, height: usize) -> Window {
    let (aw, ah) = (width as i32, height as i32 - TASKBAR_H);
    let mut win = Window {
        x: 40,
        y: 30,
        w: (aw - 80).min(760),
        h: (ah - 60).min(520),
        title: "FILES",
        lines: &[],
        nav: Some(navigator::Navigator::create()),
        browser: None,
    };
    fitWindow(&mut win, aw, ah);
    win
}

fn newBrowserWindow(width: usize, height: usize) -> Window {
    let (aw, ah) = (width as i32, height as i32 - TASKBAR_H);
    let mut win = Window { x: 20, y: 10, w: (aw - 40).min(1000), h: (ah - 20).min(760), title: "WEB", lines: &[], nav: None, browser: None };
    fitWindow(&mut win, aw, ah);
    // Text columns depend on the final width, so create the browser last.
    win.browser = Some(browser::Browser::create(browser::columnsFor(win.w)));
    win
}

/// Raises the window of a kind if it exists, otherwise opens a new one.
fn raiseOrOpen(windows: &mut Vec<Window>, isKind: fn(&Window) -> bool, make: fn(usize, usize) -> Window, width: usize, height: usize) {
    match windows.iter().position(|w| isKind(w)) {
        Some(pos) => {
            let w = windows.remove(pos);
            windows.push(w);
        }
        None => windows.push(make(width, height)),
    }
}

fn drawWindow(c: &mut Canvas, win: &Window, active: bool) {
    c.fillRect(win.x + 5, win.y + 5, win.w, win.h, 0x0A1018); // drop shadow
    c.fillRect(win.x, win.y, win.w, win.h, 0xD8D8D8);
    c.fillRect(win.x, win.y, win.w, TITLE_H, if active { 0x2060C0 } else { 0x607090 });
    c.drawText(win.x + 8, win.y + 7, win.title, 0xFFFFFF, 2);
    c.fillRect(win.x + win.w - 24, win.y + 6, 16, 16, 0xC04040); // close button
    if let Some(nav) = &win.nav {
        nav.draw(c, win);
        return;
    }
    if let Some(b) = &win.browser {
        b.draw(c, win);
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
    for (x, w, label, _) in taskButtons(c.w) {
        c.fillRect(x, c.h - TASKBAR_H + 4, w, 20, 0x3070D0);
        c.drawText(x + 8, c.h - TASKBAR_H + 7, label, 0xFFFFFF, 2);
    }
    let uptime = format!("UP {}", process::uptimeSeconds());
    c.drawText(c.w - 130, c.h - TASKBAR_H + 7, &uptime, 0xE0E0E0, 2);
    c.drawCursor(mouse.0, mouse.1);
}

/// Draws the whole desktop into `back` and copies it to the screen.
fn present(back: &mut [u32], width: usize, height: usize, windows: &[Window], mouse: (i32, i32)) {
    let mut canvas = Canvas { buf: &mut *back, w: width as i32, h: height as i32 };
    drawScene(&mut canvas, windows, mouse);
    framebuffer::blit(back);
}

/// Runs the desktop until Esc/Q or the EXIT button. Returns to the text console afterwards.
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
            lines: &["WELCOME TO RUSTOS", "TASKBAR: FILES WEB EXIT", "DRAG TITLE BARS, RED = CLOSE"],
            nav: None,
            browser: None,
        },
        Window {
            x: 300,
            y: 200,
            w: 380,
            h: 150,
            title: "SYSTEM",
            lines: &["KERNEL: RUST NO STD", "SCREEN: 32 BIT COLOR", "INPUT: PS2 MOUSE"],
            nav: None,
            browser: None,
        },
        // File navigator: opens on "/" and is the active window at start.
        newFilesWindow(width, height),
    ];
    let (areaW, areaH) = (width as i32, height as i32 - TASKBAR_H);
    for w in windows.iter_mut() {
        fitWindow(w, areaW, areaH);
    }
    let abs = ps2::enableAbsolute();
    println!("gui: pointer {}", if abs { "absolute (vmmouse): the host cursor is the pointer, no grab needed" } else { "relative PS/2 (click the QEMU window to grab it)" });
    let mut drag: Option<(i32, i32)> = None;
    let mut lastButtons = 0u8;
    let mut lastSeq = u32::MAX;
    let mut lastSecond = u64::MAX;
    let mut dirty = true;
    let mut quit = false;
    loop {
        while let Some(key) = ps2::popKey() {
            // While the browser's address bar has focus, every key (even q/Esc) is typing.
            let typing = windows.last().and_then(|w| w.browser.as_ref()).map_or(false, |b| b.isEditing());
            if !typing && (key == 0x1B || key == b'q' || key == b'Q') {
                quit = true;
                break;
            }
            // Other keys go to the navigator/browser when it is the top window.
            if let Some(top) = windows.last_mut() {
                let h = top.h;
                if let Some(nav) = top.nav.as_mut() {
                    dirty |= nav.handleKey(key, h);
                } else if let Some(b) = top.browser.as_mut() {
                    dirty |= b.handleKey(key, h);
                }
            }
        }
        let (mx, my, buttons, seq) = ps2::mouseSnapshot();
        let left = buttons & 1 != 0;
        let wasLeft = lastButtons & 1 != 0;
        if left && !wasLeft {
            drag = None;
            if my >= height as i32 - TASKBAR_H {
                for (x, w, _, action) in taskButtons(width as i32) {
                    if mx >= x && mx < x + w {
                        match action {
                            Task::Files => raiseOrOpen(&mut windows, |w| w.nav.is_some(), newFilesWindow, width, height),
                            Task::Web => raiseOrOpen(&mut windows, |w| w.browser.is_some(), newBrowserWindow, width, height),
                            Task::Exit => quit = true,
                        }
                        dirty = true;
                    }
                }
            } else {
                for i in (0..windows.len()).rev() {
                    let hit = {
                        let w = &windows[i];
                        mx >= w.x && mx < w.x + w.w && my >= w.y && my < w.y + w.h
                    };
                    if hit {
                        let w = windows.remove(i);
                        let inTitle = my < w.y + TITLE_H;
                        let closeHit = inTitle && mx >= w.x + w.w - 24 && mx < w.x + w.w - 8 && my >= w.y + 6 && my < w.y + 22;
                        dirty = true;
                        if closeHit {
                            break; // the window is dropped
                        }
                        if inTitle {
                            drag = Some((mx - w.x, my - w.y));
                        }
                        windows.push(w); // raise to top
                        if !inTitle {
                            if let Some(mut top) = windows.pop() {
                                if let Some(mut nav) = top.nav.take() {
                                    nav.handleClick(mx, my, &top);
                                    top.nav = Some(nav);
                                } else if let Some(mut b) = top.browser.take() {
                                    b.handleClick(mx, my, &top);
                                    top.browser = Some(b);
                                }
                                windows.push(top);
                            }
                        }
                        break;
                    }
                }
            }
        }
        if quit {
            ps2::releaseAbsolute();
            framebuffer::shutdown();
            vga::restoreState(&savedText);
            return;
        }
        if !left {
            drag = None;
        }
        if let Some((ox, oy)) = drag {
            if let Some(w) = windows.last_mut() {
                w.x = mx - ox;
                w.y = my - oy;
                fitWindow(w, areaW, areaH); // never drag a window off the screen
            }
        }
        // A browser navigation blocks while the network answers: show "LOADING" first.
        if let Some(i) = windows.iter().position(|w| w.browser.as_ref().map_or(false, |b| b.hasPending())) {
            present(&mut back, width, height, &windows, (mx, my));
            if let Some(b) = windows[i].browser.as_mut() {
                b.runPending();
            }
            dirty = true;
        }
        let second = process::uptimeSeconds();
        if dirty || seq != lastSeq || buttons != lastButtons || second != lastSecond {
            dirty = false;
            present(&mut back, width, height, &windows, (mx, my));
            lastSeq = seq;
            lastSecond = second;
        }
        lastButtons = buttons;
        process::yieldNow();
        interrupts::waitForInterrupt();
    }
}
