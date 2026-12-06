//! Midterm Commander (`mc`): a two-panel file manager in the spirit of
//! Midnight Commander. Left and right panels each show a directory of the
//! ramfs; the active panel is where the cursor is, the other one is the target
//! of copy/move.
//!
//! Keys:  Up/Down/PgUp/PgDn/Home/End move, Enter opens a directory (or views a
//! file), Backspace goes up, Tab or Left/Right switch panel,
//! F3 or v = view, F5 or c = copy, F6 or m = move, F10 or q = quit.
//! (Editing is intentionally left out for now.)
//!
//! Design decisions: panels hold node indices into the ramfs; all file
//! operations go through the same `fs` API as the shell, so permissions
//! (`chmod`) are honoured. Drawing uses the shared `tui` frame/diff code.

use crate::fs;
use crate::tui::{blankFrame, fillRect, printable, putText, readKey, Key, Screen, COLS};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const PANEL_W: usize = 40;
const LIST_ROWS: usize = 21; // entries per panel: screen rows 1..=21
const PANEL_ROWS: usize = 23; // rows 0..=22; row 23 = message line, row 24 = key bar

const ATTR_PANEL: u16 = 0x17; // grey on blue
const ATTR_DIR: u16 = 0x1F; // bright white on blue
const ATTR_BORDER: u16 = 0x1B; // bright cyan on blue
const ATTR_TITLE: u16 = 0x70; // black on grey (active panel title)
const ATTR_SELECT: u16 = 0x30; // black on cyan (cursor)
const ATTR_KEY_NUM: u16 = 0x07;
const ATTR_KEY_LABEL: u16 = 0x30;
const ATTR_DIALOG: u16 = 0x70;
const ATTR_ERROR: u16 = 0x4F; // bright white on red
const ATTR_VIEW_BAR: u16 = 0x30;

#[derive(Clone, Copy, PartialEq)]
enum Entry {
    Parent,
    Node(usize),
}

struct Panel {
    dir: usize,
    entries: Vec<Entry>,
    cursor: usize,
    top: usize,
}

impl Panel {
    fn new(dir: usize) -> Panel {
        let mut p = Panel { dir, entries: Vec::new(), cursor: 0, top: 0 };
        p.reload();
        p
    }

    /// Rebuilds the entry list: "..", then directories, then files (each sorted).
    fn reload(&mut self) {
        let f = fs::instance();
        if !f.alive(self.dir) {
            self.dir = 0;
        }
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for c in f.list(self.dir) {
            if f.isDir(c) {
                dirs.push(Entry::Node(c));
            } else {
                files.push(Entry::Node(c));
            }
        }
        self.entries.clear();
        if self.dir != 0 {
            self.entries.push(Entry::Parent);
        }
        self.entries.extend(dirs);
        self.entries.extend(files);
        if self.cursor >= self.entries.len() {
            self.cursor = self.entries.len().saturating_sub(1);
        }
    }

    fn current(&self) -> Option<Entry> {
        self.entries.get(self.cursor).copied()
    }

    fn goParent(&mut self) {
        if self.dir == 0 {
            return;
        }
        let old = self.dir;
        self.dir = fs::instance().parent(old);
        self.top = 0;
        self.cursor = 0;
        self.reload();
        if let Some(pos) = self.entries.iter().position(|e| *e == Entry::Node(old)) {
            self.cursor = pos; // leave the cursor on the directory we came from
        }
    }
}

/// Shortens `s` to `n` characters, marking the cut with '~'.
fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return String::from(s);
    }
    let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
    out.push('~');
    out
}

fn drawPanel(frame: &mut [u16], panel: &mut Panel, x0: usize, active: bool) {
    let f = fs::instance();
    fillRect(frame, 0, x0, PANEL_ROWS, PANEL_W, ATTR_PANEL);
    if panel.cursor < panel.top {
        panel.top = panel.cursor;
    }
    if panel.cursor >= panel.top + LIST_ROWS {
        panel.top = panel.cursor + 1 - LIST_ROWS;
    }

    let mut horizontal = String::from("+");
    for _ in 0..PANEL_W - 2 {
        horizontal.push('-');
    }
    horizontal.push('+');
    putText(frame, 0, x0, &horizontal, ATTR_BORDER);
    putText(frame, PANEL_ROWS - 1, x0, &horizontal, ATTR_BORDER);
    for r in 1..=LIST_ROWS {
        putText(frame, r, x0, "|", ATTR_BORDER);
        putText(frame, r, x0 + PANEL_W - 1, "|", ATTR_BORDER);
    }

    // Title: the path, keeping its tail when it is too long.
    let path = f.pathOf(panel.dir);
    let maxLen = PANEL_W - 6;
    let shown = if path.len() > maxLen { format!("~{}", &path[path.len() - (maxLen - 1)..]) } else { path };
    let titleAttr = if active { ATTR_TITLE } else { ATTR_BORDER };
    putText(frame, 0, x0 + 2, &format!(" {} ", shown), titleAttr);

    for row in 0..LIST_ROWS {
        let idx = panel.top + row;
        if idx >= panel.entries.len() {
            break;
        }
        let (label, size, isDir) = match panel.entries[idx] {
            Entry::Parent => (String::from("/.."), String::from("UP--DIR"), true),
            Entry::Node(i) => {
                let dir = f.isDir(i);
                let label = if dir { format!("/{}", f.name(i)) } else { String::from(f.name(i)) };
                let size = if dir { String::from("<DIR>") } else { format!("{}", f.size(i)) };
                (label, size, dir)
            }
        };
        let line = format!("{:<28} {:>9}", clip(&label, 28), clip(&size, 9));
        let selected = active && idx == panel.cursor;
        let attr = if selected {
            ATTR_SELECT
        } else if isDir {
            ATTR_DIR
        } else {
            ATTR_PANEL
        };
        if selected {
            fillRect(frame, 1 + row, x0 + 1, 1, PANEL_W - 2, ATTR_SELECT);
        }
        putText(frame, 1 + row, x0 + 1, &line, attr);
    }

    // Details of the item under the cursor, shown in the bottom border.
    let info = match panel.current() {
        Some(Entry::Node(i)) => {
            if f.isDir(i) {
                format!(" {} <DIR> ", f.modeString(i))
            } else {
                format!(" {} {} bytes ", f.modeString(i), f.size(i))
            }
        }
        Some(Entry::Parent) => String::from(" UP--DIR "),
        None => String::from(" empty "),
    };
    putText(frame, PANEL_ROWS - 1, x0 + 2, &clip(&info, PANEL_W - 4), ATTR_BORDER);
}

fn drawDialog(frame: &mut [u16], lines: &[String]) {
    let inner = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0).max(30).min(COLS - 6);
    let w = inner + 4;
    let h = lines.len() + 2;
    let top = PANEL_ROWS.saturating_sub(h) / 2;
    let left = (COLS - w) / 2;
    fillRect(frame, top, left, h, w, ATTR_DIALOG);
    let mut bar = String::from("+");
    for _ in 0..w - 2 {
        bar.push('-');
    }
    bar.push('+');
    putText(frame, top, left, &bar, ATTR_DIALOG);
    putText(frame, top + h - 1, left, &bar, ATTR_DIALOG);
    for r in 1..h - 1 {
        putText(frame, top + r, left, "|", ATTR_DIALOG);
        putText(frame, top + r, left + w - 1, "|", ATTR_DIALOG);
    }
    for (i, l) in lines.iter().enumerate() {
        putText(frame, top + 1 + i, left + 2, &clip(l, inner), ATTR_DIALOG);
    }
}

fn isInside(dir: usize, ancestor: usize) -> bool {
    let f = fs::instance();
    let mut cur = dir;
    loop {
        if cur == ancestor {
            return true;
        }
        if cur == 0 {
            return false;
        }
        cur = f.parent(cur);
    }
}

/// Copies `src` (file or whole directory tree) to the absolute path `dstPath`.
fn copyNode(src: usize, dstPath: &str) -> Result<(), String> {
    let f = fs::instance();
    if f.isDir(src) {
        match f.resolve(dstPath, 0) {
            Some(d) if f.isDir(d) => {}
            Some(_) => return Err(format!("{}: exists and is not a directory", dstPath)),
            None => {
                f.makeDir(dstPath, 0).map_err(|e| format!("{}: {}", dstPath, e))?;
            }
        }
        for child in f.list(src) {
            let childPath = format!("{}/{}", dstPath.trim_end_matches('/'), f.name(child));
            copyNode(child, &childPath)?;
        }
        Ok(())
    } else {
        let srcPath = f.pathOf(src);
        let data = f.readFile(&srcPath, 0).map_err(|e| format!("{}: {}", srcPath, e))?;
        f.writeFile(dstPath, 0, &data, false).map_err(|e| format!("{}: {}", dstPath, e))?;
        if let Some(d) = f.resolve(dstPath, 0) {
            let mode = f.mode(src);
            f.setMode(d, mode);
        }
        Ok(())
    }
}

struct Commander {
    panels: [Panel; 2],
    active: usize,
    message: String,
    isError: bool,
    quit: bool,
    screen: Screen,
}

impl Commander {
    fn new(cwd: usize) -> Commander {
        let f = fs::instance();
        let right = f.resolve("/tmp", 0).filter(|&i| f.isDir(i)).unwrap_or(0);
        Commander {
            panels: [Panel::new(cwd), Panel::new(right)],
            active: 0,
            message: String::new(),
            isError: false,
            quit: false,
            screen: Screen::new(),
        }
    }

    fn info(&mut self, text: String) {
        self.message = text;
        self.isError = false;
    }

    fn error(&mut self, text: String) {
        self.message = text;
        self.isError = true;
    }

    fn draw(&mut self, dialog: Option<&[String]>) {
        let mut frame = blankFrame();
        for p in 0..2 {
            let active = p == self.active;
            drawPanel(&mut frame, &mut self.panels[p], p * PANEL_W, active);
        }
        if !self.message.is_empty() {
            let attr = if self.isError { ATTR_ERROR } else { 0x07 };
            fillRect(&mut frame, PANEL_ROWS, 0, 1, COLS, attr);
            putText(&mut frame, PANEL_ROWS, 1, &self.message, attr);
        }
        // Key bar.
        let mut col = 0;
        for (num, label) in [("3", "View"), ("5", "Copy"), ("6", "Move"), ("10", "Quit")] {
            putText(&mut frame, 24, col, num, ATTR_KEY_NUM);
            col += num.len();
            putText(&mut frame, 24, col, &format!("{:<8}", label), ATTR_KEY_LABEL);
            col += 8;
        }
        putText(&mut frame, 24, col + 1, "Tab: switch panel   keys v c m q also work", ATTR_KEY_NUM);
        if let Some(lines) = dialog {
            drawDialog(&mut frame, lines);
        }
        let p = &self.panels[self.active];
        let cursorRow = 1 + p.cursor.saturating_sub(p.top);
        self.screen.present(&frame, (cursorRow, self.active * PANEL_W + 1));
    }

    fn moveCursor(&mut self, delta: isize) {
        let p = &mut self.panels[self.active];
        let n = p.entries.len() as isize;
        if n == 0 {
            return;
        }
        p.cursor = (p.cursor as isize + delta).max(0).min(n - 1) as usize;
    }

    fn handleKey(&mut self, key: Key) {
        self.message.clear();
        match key {
            Key::Up => self.moveCursor(-1),
            Key::Down => self.moveCursor(1),
            Key::PageUp => self.moveCursor(-(LIST_ROWS as isize - 1)),
            Key::PageDown => self.moveCursor(LIST_ROWS as isize - 1),
            Key::Home => self.moveCursor(-1_000_000),
            Key::End => self.moveCursor(1_000_000),
            Key::Tab => self.active = 1 - self.active,
            Key::Left => self.active = 0,
            Key::Right => self.active = 1,
            Key::Enter => self.openCurrent(),
            Key::Backspace => {
                let a = self.active;
                self.panels[a].goParent();
            }
            Key::F(3) | Key::Char(b'v') | Key::Char(b'V') => self.viewCurrent(),
            Key::F(5) | Key::Char(b'c') | Key::Char(b'C') => self.transfer(false),
            Key::F(6) | Key::Char(b'm') | Key::Char(b'M') => self.transfer(true),
            Key::F(10) | Key::Char(b'q') | Key::Char(b'Q') => self.quit = true,
            _ => {}
        }
    }

    fn openCurrent(&mut self) {
        let a = self.active;
        match self.panels[a].current() {
            None => {}
            Some(Entry::Parent) => self.panels[a].goParent(),
            Some(Entry::Node(i)) => {
                let f = fs::instance();
                if !f.isDir(i) {
                    self.viewNode(i);
                } else if f.mode(i) & 0o500 != 0o500 {
                    self.error(format!("{}: Permission denied", f.name(i)));
                } else {
                    let p = &mut self.panels[a];
                    p.dir = i;
                    p.cursor = 0;
                    p.top = 0;
                    p.reload();
                }
            }
        }
    }

    fn viewCurrent(&mut self) {
        match self.panels[self.active].current() {
            Some(Entry::Node(i)) => {
                if fs::instance().isDir(i) {
                    self.error(String::from("Cannot view a directory (press Enter to open it)"));
                } else {
                    self.viewNode(i);
                }
            }
            _ => self.error(String::from("Nothing to view")),
        }
    }

    fn viewNode(&mut self, i: usize) {
        let f = fs::instance();
        let name = String::from(f.name(i));
        match f.readFile(&f.pathOf(i), 0) {
            Ok(data) => self.view(&name, &data),
            Err(e) => self.error(format!("Cannot view {}: {}", name, e)),
        }
    }

    /// Full-screen read-only viewer.
    fn view(&mut self, name: &str, data: &[u8]) {
        const TEXT_ROWS: usize = 23;
        let mut lines: Vec<Vec<u8>> = Vec::new();
        for raw in data.split(|&b| b == b'\n') {
            let mut line = Vec::new();
            for &b in raw {
                match b {
                    b'\r' => {}
                    b'\t' => line.extend_from_slice(b"    "),
                    _ => line.push(b),
                }
            }
            lines.push(line);
        }
        if lines.len() > 1 && lines.last().map_or(false, |l| l.is_empty()) {
            lines.pop();
        }
        let maxTop = lines.len().saturating_sub(TEXT_ROWS);
        let maxWidth = lines.iter().map(|l| l.len()).max().unwrap_or(0);
        let mut top = 0usize;
        let mut left = 0usize;
        loop {
            let mut frame = blankFrame();
            fillRect(&mut frame, 0, 0, 1, COLS, ATTR_VIEW_BAR);
            let percent = if lines.len() <= TEXT_ROWS { 100 } else { (top * 100) / maxTop.max(1) };
            let header = format!(" View: {}   line {}/{}   {}%", name, (top + 1).min(lines.len()), lines.len(), percent);
            putText(&mut frame, 0, 0, &header, ATTR_VIEW_BAR);
            if data.is_empty() {
                putText(&mut frame, 1, 1, "(empty file)", 0x07);
            }
            for r in 0..TEXT_ROWS {
                if let Some(line) = lines.get(top + r) {
                    for c in 0..COLS {
                        if let Some(&b) = line.get(left + c) {
                            frame[(r + 1) * COLS + c] = printable(b) | (0x07 << 8);
                        }
                    }
                }
            }
            fillRect(&mut frame, 24, 0, 1, COLS, ATTR_VIEW_BAR);
            putText(
                &mut frame,
                24,
                0,
                " Up/Down PgUp/PgDn Home/End Left/Right scroll      q, Esc, F3 or F10: close",
                ATTR_VIEW_BAR,
            );
            self.screen.present(&frame, (24, COLS - 1));
            match readKey() {
                Key::Up => top = top.saturating_sub(1),
                Key::Down => top = (top + 1).min(maxTop),
                Key::PageUp => top = top.saturating_sub(TEXT_ROWS - 1),
                Key::PageDown => top = (top + TEXT_ROWS - 1).min(maxTop),
                Key::Home => {
                    top = 0;
                    left = 0;
                }
                Key::End => top = maxTop,
                Key::Left => left = left.saturating_sub(8),
                Key::Right => left = (left + 8).min(maxWidth.saturating_sub(COLS)),
                Key::Esc | Key::F(3) | Key::F(10) | Key::Char(b'q') | Key::Char(b'Q') | Key::Char(b'v') => return,
                _ => {}
            }
        }
    }

    /// Asks a yes/no question in a dialog box.
    fn confirm(&mut self, lines: &[String]) -> bool {
        loop {
            self.draw(Some(lines));
            match readKey() {
                Key::Enter | Key::Char(b'y') | Key::Char(b'Y') => return true,
                Key::Esc | Key::F(10) | Key::Char(b'n') | Key::Char(b'N') => return false,
                _ => {}
            }
        }
    }

    /// F5 / F6: copy or move the item under the cursor into the other panel's directory.
    fn transfer(&mut self, isMove: bool) {
        let from = self.active;
        let to = 1 - from;
        let src = match self.panels[from].current() {
            Some(Entry::Node(i)) => i,
            _ => {
                self.error(String::from("Select a file or directory first"));
                return;
            }
        };
        let dstDir = self.panels[to].dir;
        if dstDir == self.panels[from].dir {
            self.error(String::from("Both panels show the same directory - pick another target"));
            return;
        }
        let f = fs::instance();
        let name = String::from(f.name(src));
        let verb = if isMove { "Move" } else { "Copy" };
        if f.isDir(src) && isInside(dstDir, src) {
            self.error(format!("Cannot {} a directory into itself", verb.to_ascii_lowercase()));
            return;
        }
        let dstPath = format!("{}/{}", f.pathOf(dstDir).trim_end_matches('/'), name);
        let mut lines = Vec::new();
        lines.push(format!("{} \"{}\"", verb, name));
        lines.push(format!("to {}", f.pathOf(dstDir)));
        lines.push(String::new());
        if f.resolve(&dstPath, 0).is_some() {
            lines.push(String::from("Target exists: file contents will be replaced"));
            lines.push(String::new());
        }
        lines.push(String::from("Enter / y = yes        Esc / n = no"));
        if !self.confirm(&lines) {
            self.info(String::from("Cancelled"));
            return;
        }
        let result = if isMove {
            f.moveNode(src, dstDir, name.clone()).map_err(|e| format!("{}: {}", name, e))
        } else {
            copyNode(src, &dstPath)
        };
        match result {
            Ok(()) => {
                let past = if isMove { "Moved" } else { "Copied" };
                self.info(format!("{} \"{}\" to {}", past, name, f.pathOf(dstDir)));
            }
            Err(e) => self.error(format!("{} failed: {}", verb, e)),
        }
        for p in self.panels.iter_mut() {
            p.reload();
        }
    }
}

/// Runs the commander until the user quits. The left panel starts in `cwd`,
/// the right one in /tmp.
pub fn run(cwd: usize) {
    let mut mc = Commander::new(cwd);
    mc.screen.begin();
    while !mc.quit {
        mc.draw(None);
        let key = readKey();
        mc.handleKey(key);
    }
    mc.screen.finish();
}
