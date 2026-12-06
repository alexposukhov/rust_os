//! File navigator window for the desktop: browses the ramfs starting at `/`.
//! Mouse: click selects, double-click (or the UP button) navigates.
//! Keyboard (when the window is on top): Up/Down/PgUp/PgDn/Home/End select,
//! Enter opens the selected directory, Backspace goes to the parent.
//!
//! Design decision: the window keeps only node indices and re-reads the
//! filesystem on every navigation, so it never holds stale data.

use super::{Canvas, Window, TITLE_H};
use crate::drivers::ps2;
use crate::{fs, interrupts};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const BAR_H: i32 = 28;
const STATUS_H: i32 = 26;
const ROW_H: i32 = 22;
const CHAR_W: i32 = 12; // 5x7 font at scale 2 advances 12 px
/// Two clicks on the same row within this many ticks (0.5 s) count as a double click.
const DOUBLE_TICKS: u64 = 50;

pub struct Navigator {
    dir: usize,
    /// Row 0 is the virtual ".." entry (None) unless the directory is `/`.
    rows: Vec<Option<usize>>,
    selected: usize,
    scroll: usize,
    status: String,
    lastClickTick: u64,
    lastClickRow: usize,
}

impl Navigator {
    /// Opens the navigator on `/`.
    pub fn create() -> Navigator {
        let mut nav = Navigator {
            dir: 0,
            rows: Vec::new(),
            selected: 0,
            scroll: 0,
            status: String::new(),
            lastClickTick: 0,
            lastClickRow: usize::MAX,
        };
        nav.refresh();
        nav
    }

    fn refresh(&mut self) {
        let f = fs::instance();
        if !f.alive(self.dir) || !f.isDir(self.dir) {
            self.dir = 0;
        }
        self.rows.clear();
        if self.dir != 0 {
            self.rows.push(None);
        }
        let mut kids = f.list(self.dir);
        kids.sort_by_key(|&k| !f.isDir(k)); // directories first (stable: names stay sorted)
        self.rows.extend(kids.into_iter().map(Some));
        self.selected = 0;
        self.scroll = 0;
        self.status = format!("{} ITEMS", self.rows.len() - if self.dir != 0 { 1 } else { 0 });
    }

    fn visibleRows(winH: i32) -> usize {
        (((winH - TITLE_H - BAR_H - STATUS_H) / ROW_H).max(1)) as usize
    }

    fn ensureVisible(&mut self, winH: i32) {
        let vis = Self::visibleRows(winH);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis {
            self.scroll = self.selected + 1 - vis;
        }
    }

    fn goParent(&mut self) {
        if self.dir == 0 {
            return;
        }
        let f = fs::instance();
        let old = self.dir;
        self.dir = f.parent(old);
        self.refresh();
        // Keep the directory we came from highlighted.
        if let Some(pos) = self.rows.iter().position(|r| *r == Some(old)) {
            self.selected = pos;
        }
    }

    fn openRow(&mut self, winH: i32) {
        let f = fs::instance();
        match self.rows.get(self.selected).copied() {
            None => {}
            Some(None) => self.goParent(),
            Some(Some(n)) => {
                if !f.isDir(n) {
                    self.status = format!("{}: {} BYTES", f.name(n), f.size(n));
                } else if f.mode(n) & 0o400 == 0 {
                    self.status = String::from("PERMISSION DENIED");
                } else {
                    self.dir = n;
                    self.refresh();
                }
            }
        }
        self.ensureVisible(winH);
    }

    fn describe(&mut self) {
        let f = fs::instance();
        if let Some(Some(n)) = self.rows.get(self.selected).copied() {
            let kind = if f.isDir(n) { String::from("DIRECTORY") } else { format!("{} BYTES", f.size(n)) };
            self.status = format!("{} {} {}", f.name(n), f.modeString(n), kind);
        }
    }

    /// Returns true when the key changed something that must be redrawn.
    pub fn handleKey(&mut self, key: u8, winH: i32) -> bool {
        let vis = Self::visibleRows(winH);
        let last = self.rows.len().saturating_sub(1);
        match key {
            ps2::KEY_UP => self.selected = self.selected.saturating_sub(1),
            ps2::KEY_DOWN => self.selected = (self.selected + 1).min(last),
            ps2::KEY_PGUP => self.selected = self.selected.saturating_sub(vis),
            ps2::KEY_PGDN => self.selected = (self.selected + vis).min(last),
            ps2::KEY_HOME => self.selected = 0,
            ps2::KEY_END => self.selected = last,
            b'\n' | b'\r' | ps2::KEY_RIGHT => {
                self.openRow(winH);
                return true;
            }
            0x08 | ps2::KEY_LEFT => {
                self.goParent();
                self.ensureVisible(winH);
                return true;
            }
            _ => return false,
        }
        self.ensureVisible(winH);
        self.describe();
        true
    }

    /// Handles a left click inside the window (title bar excluded).
    pub fn handleClick(&mut self, mx: i32, my: i32, win: &Window) {
        let barTop = win.y + TITLE_H;
        if my >= barTop && my < barTop + BAR_H {
            if mx >= win.x + 8 && mx < win.x + 64 {
                self.goParent();
            }
            return;
        }
        let rowsTop = barTop + BAR_H;
        if my < rowsTop || my >= win.y + win.h - STATUS_H {
            return;
        }
        let row = self.scroll + ((my - rowsTop) / ROW_H) as usize;
        if row >= self.rows.len() {
            return;
        }
        let now = interrupts::ticks();
        let double = row == self.lastClickRow && now.wrapping_sub(self.lastClickTick) <= DOUBLE_TICKS;
        self.selected = row;
        self.lastClickRow = row;
        self.lastClickTick = now;
        if double {
            self.lastClickRow = usize::MAX;
            self.openRow(win.h);
        } else {
            self.describe();
        }
    }

    pub fn draw(&self, c: &mut Canvas, win: &Window) {
        let f = fs::instance();
        let barTop = win.y + TITLE_H;
        // Toolbar: UP button and the current path.
        c.fillRect(win.x, barTop, win.w, BAR_H, 0xC0C8D4);
        c.fillRect(win.x + 8, barTop + 4, 56, 20, if self.dir == 0 { 0x8090A8 } else { 0x3070D0 });
        c.drawText(win.x + 20, barTop + 7, "UP", 0xFFFFFF, 2);
        c.fillRect(win.x + 72, barTop + 4, win.w - 80, 20, 0xFFFFFF);
        let path = f.pathOf(self.dir);
        let maxPath = ((win.w - 96) / CHAR_W).max(1) as usize;
        let skip = path.chars().count().saturating_sub(maxPath);
        let shown: String = path.chars().skip(skip).collect();
        c.drawText(win.x + 78, barTop + 7, &shown, 0x202020, 2);
        // File list.
        let rowsTop = barTop + BAR_H;
        let listH = win.h - TITLE_H - BAR_H - STATUS_H;
        c.fillRect(win.x, rowsTop, win.w, listH, 0xF4F4F4);
        let vis = Self::visibleRows(win.h);
        let maxName = ((win.w - 24) / CHAR_W - 11).max(4) as usize;
        for (slot, row) in self.rows.iter().skip(self.scroll).take(vis).enumerate() {
            let y = rowsTop + slot as i32 * ROW_H;
            let isSel = self.scroll + slot == self.selected;
            if isSel {
                c.fillRect(win.x + 2, y, win.w - 4, ROW_H, 0x2060C0);
            }
            let (label, isDir, size) = match row {
                None => (String::from("/.."), true, None),
                Some(n) => {
                    let dir = f.isDir(*n);
                    let mut s = String::from(f.name(*n));
                    if dir {
                        s.push('/');
                    }
                    (s, dir, if dir { None } else { Some(f.size(*n)) })
                }
            };
            let text: String = label.chars().take(maxName).collect();
            let color = if isSel { 0xFFFFFF } else if isDir { 0x1040A0 } else { 0x202020 };
            c.drawText(win.x + 12, y + 4, &text, color, 2);
            if let Some(sz) = size {
                let s = format!("{}", sz);
                let sx = win.x + win.w - 12 - s.len() as i32 * CHAR_W;
                c.drawText(sx, y + 4, &s, color, 2);
            }
        }
        // Status bar.
        let sy = win.y + win.h - STATUS_H;
        c.fillRect(win.x, sy, win.w, STATUS_H, 0xB0B8C8);
        let maxStatus = ((win.w - 24) / CHAR_W).max(1) as usize;
        let status: String = self.status.chars().take(maxStatus).collect();
        c.drawText(win.x + 12, sy + 6, &status, 0x202020, 2);
    }
}
