//! `vi` / `vim`: a small modal editor for the ramfs.
//!
//! Design decisions:
//! * Renders a full 80x25 frame and diffs it against the previous frame.
//!   Changed cells go straight to VGA; changed rows go to the serial port as
//!   ANSI escapes, so the editor works in the QEMU window and in the terminal.
//! * The buffer is a `Vec<Vec<u8>>` of lines (ASCII). Undo keeps whole-buffer
//!   snapshots, which is simple and plenty for files that live in RAM.
//!
//! Supported (see `help vi` text in README):
//!   Normal: h j k l arrows 0 $ ^ w b gg G  x dd D yy p P  J r  u  o O  i a I A
//!           /text n N  :  ZZ   (numeric prefixes work: 5j, 3dd, 12G)
//!   Insert: typing, Enter, Backspace, Delete, Tab, arrows, Esc
//!   Ex:     :w [file]  :q  :q!  :wq  :x  :NUMBER

use crate::drivers::ps2::{KEY_DELETE, KEY_DOWN, KEY_END, KEY_HOME, KEY_LEFT, KEY_RIGHT, KEY_UP};
use crate::drivers::{console, serial, vga};
use crate::fs;
use crate::shell::parseNumber;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

const ROWS: usize = 25;
const COLS: usize = 80;
const TEXT_ROWS: usize = 23; // row 23 = status bar, row 24 = message / command line
const ATTR_NORMAL: u16 = 0x07;
const ATTR_STATUS: u16 = 0x70;
const ATTR_TILDE: u16 = 0x01;
const BLANK: u16 = 0x0720;

#[derive(Clone, Copy, PartialEq)]
enum Key {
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
    Other,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Normal,
    Insert,
    Command,
    Search,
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
    if b != b'[' && b != b'O' {
        return Key::Esc;
    }
    if !waitSerial() {
        return Key::Esc;
    }
    let code = serial::readByte();
    let mut key = match code {
        b'A' => Key::Up,
        b'B' => Key::Down,
        b'C' => Key::Right,
        b'D' => Key::Left,
        b'H' => Key::Home,
        b'F' => Key::End,
        b'3' => Key::Delete,
        b'1' | b'7' => Key::Home,
        b'4' | b'8' => Key::End,
        _ => Key::Other,
    };
    if code.is_ascii_digit() && waitSerial() {
        serial::readByte(); // trailing '~'
    }
    if code == b'5' || code == b'6' {
        key = Key::Other;
    }
    key
}

fn readKey() -> Key {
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
        0x20..=0x7E => Key::Char(b),
        _ => Key::Other,
    }
}

fn printable(b: u8) -> u16 {
    if (0x20..0x7F).contains(&b) {
        b as u16
    } else {
        b'?' as u16
    }
}

fn putText(frame: &mut [u16], row: usize, col: usize, text: &str, attr: u16) {
    for (i, b) in text.bytes().enumerate() {
        if col + i >= COLS {
            break;
        }
        frame[row * COLS + col + i] = printable(b) | (attr << 8);
    }
}

/// 0 = blank, 1 = word character, 2 = punctuation (for w / b motions).
fn class(b: u8) -> u8 {
    if b == b' ' || b == b'\t' {
        0
    } else if b.is_ascii_alphanumeric() || b == b'_' {
        1
    } else {
        2
    }
}

fn findIn(line: &[u8], term: &[u8], backward: bool) -> Option<usize> {
    if term.is_empty() || line.len() < term.len() {
        return None;
    }
    if backward {
        line.windows(term.len()).rposition(|w| w == term)
    } else {
        line.windows(term.len()).position(|w| w == term)
    }
}

struct Editor {
    lines: Vec<Vec<u8>>,
    row: usize,
    col: usize,
    top: usize,
    left: usize,
    mode: Mode,
    fileName: Option<String>,
    modified: bool,
    message: String,
    cmd: String,
    yank: Vec<Vec<u8>>,
    pending: u8,
    count: usize,
    undo: Vec<(Vec<Vec<u8>>, usize, usize)>,
    search: Vec<u8>,
    quit: bool,
    prev: Vec<u16>,
    cwd: usize,
}

impl Editor {
    fn open(cwd: usize, path: Option<&str>) -> Editor {
        let mut ed = Editor {
            lines: vec![Vec::new()],
            row: 0,
            col: 0,
            top: 0,
            left: 0,
            mode: Mode::Normal,
            fileName: path.map(String::from),
            modified: false,
            message: String::new(),
            cmd: String::new(),
            yank: Vec::new(),
            pending: 0,
            count: 0,
            undo: Vec::new(),
            search: Vec::new(),
            quit: false,
            prev: vec![0xFFFF; ROWS * COLS],
            cwd,
        };
        if let Some(p) = path {
            match fs::instance().readFile(p, cwd) {
                Ok(data) => {
                    let mut lines: Vec<Vec<u8>> = data.split(|&b| b == b'\n').map(|l| l.to_vec()).collect();
                    if lines.len() > 1 && lines.last().map_or(false, |l| l.is_empty()) {
                        lines.pop();
                    }
                    ed.message = format!("\"{}\" {}L, {}B", p, lines.len(), data.len());
                    ed.lines = lines;
                }
                Err("Is a directory") => ed.message = format!("\"{}\" is a directory", p),
                Err(_) => ed.message = format!("\"{}\" [New File]", p),
            }
        }
        ed
    }

    fn lineLen(&self) -> usize {
        self.lines[self.row].len()
    }

    fn clampCursor(&mut self) {
        if self.row >= self.lines.len() {
            self.row = self.lines.len() - 1;
        }
        let len = self.lineLen();
        let maxCol = if self.mode == Mode::Insert { len } else { len.saturating_sub(1) };
        if self.col > maxCol {
            self.col = maxCol;
        }
    }

    fn snapshot(&mut self) {
        if self.undo.len() >= 50 {
            self.undo.remove(0);
        }
        self.undo.push((self.lines.clone(), self.row, self.col));
    }

    // ----------------------------------------------------------------- drawing

    fn scrollIntoView(&mut self) {
        if self.row < self.top {
            self.top = self.row;
        }
        if self.row >= self.top + TEXT_ROWS {
            self.top = self.row + 1 - TEXT_ROWS;
        }
        if self.col < self.left {
            self.left = self.col;
        }
        if self.col >= self.left + COLS {
            self.left = self.col + 1 - COLS;
        }
    }

    fn draw(&mut self) {
        self.scrollIntoView();
        let mut frame = vec![BLANK; ROWS * COLS];
        for r in 0..TEXT_ROWS {
            let li = self.top + r;
            if li < self.lines.len() {
                for c in 0..COLS {
                    if let Some(&b) = self.lines[li].get(self.left + c) {
                        frame[r * COLS + c] = printable(b) | (ATTR_NORMAL << 8);
                    }
                }
            } else {
                frame[r * COLS] = (b'~' as u16) | (ATTR_TILDE << 8);
            }
        }
        for c in 0..COLS {
            frame[TEXT_ROWS * COLS + c] = (b' ' as u16) | (ATTR_STATUS << 8);
        }
        let modeName = match self.mode {
            Mode::Normal => "NORMAL",
            Mode::Insert => "INSERT",
            Mode::Command | Mode::Search => "COMMAND",
        };
        let name = self.fileName.as_deref().unwrap_or("[No Name]");
        let left = format!(" {} {}{}", modeName, name, if self.modified { " [+]" } else { "" });
        let right = format!("{},{} ", self.row + 1, self.col + 1);
        putText(&mut frame, TEXT_ROWS, 0, &left, ATTR_STATUS);
        putText(&mut frame, TEXT_ROWS, COLS - right.len(), &right, ATTR_STATUS);

        let bottom = match self.mode {
            Mode::Command => format!(":{}", self.cmd),
            Mode::Search => format!("/{}", self.cmd),
            Mode::Insert if self.message.is_empty() => String::from("-- INSERT --"),
            _ => self.message.clone(),
        };
        putText(&mut frame, ROWS - 1, 0, &bottom, ATTR_NORMAL);

        let cursor = match self.mode {
            Mode::Command | Mode::Search => (ROWS - 1, (1 + self.cmd.len()).min(COLS - 1)),
            _ => (self.row - self.top, self.col - self.left),
        };
        self.present(&frame, cursor);
    }

    fn present(&mut self, frame: &[u16], cursor: (usize, usize)) {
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

    // ------------------------------------------------------------ key handling

    fn handleKey(&mut self, key: Key) {
        self.message.clear();
        match self.mode {
            Mode::Normal => self.normalKey(key),
            Mode::Insert => self.insertKey(key),
            Mode::Command | Mode::Search => self.commandKey(key),
        }
        self.clampCursor();
    }

    fn moveVertical(&mut self, delta: isize) {
        let target = self.row as isize + delta;
        self.row = target.max(0).min(self.lines.len() as isize - 1) as usize;
    }

    fn firstNonBlank(&self) -> usize {
        self.lines[self.row].iter().position(|&b| class(b) != 0).unwrap_or(0)
    }

    fn at(&self, r: usize, c: usize) -> u8 {
        self.lines[r].get(c).copied().unwrap_or(b' ')
    }

    fn wordForward(&mut self) {
        let (mut r, mut c) = (self.row, self.col);
        let start = class(self.at(r, c));
        if start != 0 {
            while c < self.lines[r].len() && class(self.lines[r][c]) == start {
                c += 1;
            }
        }
        loop {
            while c < self.lines[r].len() && class(self.lines[r][c]) == 0 {
                c += 1;
            }
            if c < self.lines[r].len() {
                break;
            }
            if r + 1 < self.lines.len() {
                r += 1;
                c = 0;
            } else {
                break;
            }
        }
        self.row = r;
        self.col = c;
    }

    fn wordBackward(&mut self) {
        let (mut r, mut c) = (self.row, self.col);
        loop {
            if c == 0 {
                if r == 0 {
                    self.row = 0;
                    self.col = 0;
                    return;
                }
                r -= 1;
                c = self.lines[r].len();
            } else {
                c -= 1;
            }
            if class(self.at(r, c)) != 0 {
                break;
            }
        }
        let cls = class(self.at(r, c));
        while c > 0 && class(self.at(r, c - 1)) == cls {
            c -= 1;
        }
        self.row = r;
        self.col = c;
    }

    fn deleteLines(&mut self, n: usize) {
        self.snapshot();
        let end = (self.row + n).min(self.lines.len());
        self.yank = self.lines.drain(self.row..end).collect();
        if self.lines.is_empty() {
            self.lines.push(Vec::new());
        }
        self.modified = true;
        self.message = format!("{} line(s) deleted", self.yank.len());
        self.col = 0;
        self.clampCursor();
    }

    fn yankLines(&mut self, n: usize) {
        let end = (self.row + n).min(self.lines.len());
        self.yank = self.lines[self.row..end].to_vec();
        self.message = format!("{} line(s) yanked", self.yank.len());
    }

    fn paste(&mut self, after: bool) {
        if self.yank.is_empty() {
            self.message = String::from("Nothing to paste");
            return;
        }
        self.snapshot();
        let at = if after { self.row + 1 } else { self.row };
        for (i, l) in self.yank.clone().into_iter().enumerate() {
            self.lines.insert(at + i, l);
        }
        self.row = at;
        self.col = 0;
        self.modified = true;
    }

    fn deleteChars(&mut self, n: usize) {
        let len = self.lineLen();
        if self.col >= len {
            return;
        }
        self.snapshot();
        let end = (self.col + n).min(len);
        self.lines[self.row].drain(self.col..end);
        self.modified = true;
    }

    fn openLine(&mut self, below: bool) {
        self.snapshot();
        let at = if below { self.row + 1 } else { self.row };
        self.lines.insert(at, Vec::new());
        self.row = at;
        self.col = 0;
        self.mode = Mode::Insert;
        self.modified = true;
    }

    fn joinLines(&mut self) {
        if self.row + 1 >= self.lines.len() {
            return;
        }
        self.snapshot();
        let next = self.lines.remove(self.row + 1);
        let len = self.lines[self.row].len();
        if len > 0 && !next.is_empty() {
            self.lines[self.row].push(b' ');
        }
        self.col = len;
        self.lines[self.row].extend(next);
        self.modified = true;
    }

    fn undoLast(&mut self) {
        match self.undo.pop() {
            Some((lines, row, col)) => {
                self.lines = lines;
                self.row = row;
                self.col = col;
                self.modified = true;
                self.message = String::from("Undone");
            }
            None => self.message = String::from("Already at oldest change"),
        }
    }

    fn replaceChar(&mut self, c: u8, n: usize) {
        if self.col + n > self.lineLen() {
            return;
        }
        self.snapshot();
        for i in 0..n {
            self.lines[self.row][self.col + i] = c;
        }
        self.col += n - 1;
        self.modified = true;
    }

    fn searchNext(&mut self, forward: bool) {
        if self.search.is_empty() {
            self.message = String::from("No previous search");
            return;
        }
        let n = self.lines.len();
        let term = self.search.clone();
        for k in 0..=n {
            let r = if forward { (self.row + k) % n } else { (self.row + n - (k % n)) % n };
            let line = &self.lines[r];
            let found = if forward {
                let from = if k == 0 { self.col + 1 } else { 0 };
                if from > line.len() {
                    None
                } else {
                    findIn(&line[from..], &term, false).map(|p| p + from)
                }
            } else {
                let to = if k == 0 { self.col.min(line.len()) } else { line.len() };
                findIn(&line[..to], &term, true)
            };
            if let Some(p) = found {
                self.row = r;
                self.col = p;
                return;
            }
        }
        self.message = format!("Pattern not found: {}", String::from_utf8_lossy(&term));
    }

    fn normalKey(&mut self, key: Key) {
        let hadCount = self.count > 0;
        let n = self.count.max(1);

        if self.pending != 0 {
            let p = self.pending;
            self.pending = 0;
            self.count = 0;
            match (p, key) {
                (b'd', Key::Char(b'd')) => self.deleteLines(n),
                (b'y', Key::Char(b'y')) => self.yankLines(n),
                (b'g', Key::Char(b'g')) => {
                    self.row = if hadCount { (n - 1).min(self.lines.len() - 1) } else { 0 };
                    self.col = 0;
                }
                (b'Z', Key::Char(b'Z')) => {
                    if self.writeFile("") {
                        self.quit = true;
                    }
                }
                (b'r', Key::Char(c)) => self.replaceChar(c, n),
                _ => {}
            }
            return;
        }

        match key {
            Key::Char(c) => match c {
                b'0'..=b'9' if c != b'0' || self.count > 0 => {
                    self.count = self.count.saturating_mul(10).saturating_add((c - b'0') as usize);
                    return;
                }
                b'g' | b'd' | b'y' | b'Z' | b'r' => {
                    self.pending = c;
                    return;
                }
                b'h' => self.col = self.col.saturating_sub(n),
                b'l' => self.col += n,
                b'j' => self.moveVertical(n as isize),
                b'k' => self.moveVertical(-(n as isize)),
                b'0' => self.col = 0,
                b'$' => self.col = self.lineLen().saturating_sub(1),
                b'^' => self.col = self.firstNonBlank(),
                b'w' => {
                    for _ in 0..n {
                        self.wordForward();
                    }
                }
                b'b' => {
                    for _ in 0..n {
                        self.wordBackward();
                    }
                }
                b'G' => {
                    self.row = if hadCount { (n - 1).min(self.lines.len() - 1) } else { self.lines.len() - 1 };
                    self.col = 0;
                }
                b'x' => self.deleteChars(n),
                b'D' => {
                    if self.col < self.lineLen() {
                        self.snapshot();
                        let col = self.col;
                        self.lines[self.row].truncate(col);
                        self.modified = true;
                    }
                }
                b'i' => {
                    self.snapshot();
                    self.mode = Mode::Insert;
                }
                b'a' => {
                    self.snapshot();
                    self.mode = Mode::Insert;
                    if self.lineLen() > 0 {
                        self.col += 1;
                    }
                }
                b'I' => {
                    self.snapshot();
                    self.mode = Mode::Insert;
                    self.col = self.firstNonBlank();
                }
                b'A' => {
                    self.snapshot();
                    self.mode = Mode::Insert;
                    self.col = self.lineLen();
                }
                b'o' => self.openLine(true),
                b'O' => self.openLine(false),
                b'p' => self.paste(true),
                b'P' => self.paste(false),
                b'u' => self.undoLast(),
                b'J' => self.joinLines(),
                b':' => {
                    self.mode = Mode::Command;
                    self.cmd.clear();
                }
                b'/' => {
                    self.mode = Mode::Search;
                    self.cmd.clear();
                }
                b'n' => self.searchNext(true),
                b'N' => self.searchNext(false),
                _ => {}
            },
            Key::Left => self.col = self.col.saturating_sub(n),
            Key::Right => self.col += n,
            Key::Up => self.moveVertical(-(n as isize)),
            Key::Down | Key::Enter => self.moveVertical(n as isize),
            Key::Home => self.col = 0,
            Key::End => self.col = self.lineLen().saturating_sub(1),
            Key::Delete => self.deleteChars(n),
            Key::Backspace => self.col = self.col.saturating_sub(n),
            _ => {}
        }
        self.count = 0;
    }

    fn insertKey(&mut self, key: Key) {
        match key {
            Key::Char(c) => {
                let col = self.col;
                self.lines[self.row].insert(col, c);
                self.col += 1;
                self.modified = true;
            }
            Key::Tab => {
                for _ in 0..4 {
                    let col = self.col;
                    self.lines[self.row].insert(col, b' ');
                    self.col += 1;
                }
                self.modified = true;
            }
            Key::Enter => {
                let col = self.col;
                let rest = self.lines[self.row].split_off(col);
                self.lines.insert(self.row + 1, rest);
                self.row += 1;
                self.col = 0;
                self.modified = true;
            }
            Key::Backspace => {
                if self.col > 0 {
                    let col = self.col - 1;
                    self.lines[self.row].remove(col);
                    self.col -= 1;
                    self.modified = true;
                } else if self.row > 0 {
                    let cur = self.lines.remove(self.row);
                    self.row -= 1;
                    self.col = self.lines[self.row].len();
                    self.lines[self.row].extend(cur);
                    self.modified = true;
                }
            }
            Key::Delete => {
                if self.col < self.lineLen() {
                    let col = self.col;
                    self.lines[self.row].remove(col);
                    self.modified = true;
                } else if self.row + 1 < self.lines.len() {
                    let next = self.lines.remove(self.row + 1);
                    self.lines[self.row].extend(next);
                    self.modified = true;
                }
            }
            Key::Left => self.col = self.col.saturating_sub(1),
            Key::Right => self.col = (self.col + 1).min(self.lineLen()),
            Key::Up => self.moveVertical(-1),
            Key::Down => self.moveVertical(1),
            Key::Home => self.col = 0,
            Key::End => self.col = self.lineLen(),
            Key::Esc => {
                self.mode = Mode::Normal;
                self.col = self.col.saturating_sub(1);
            }
            Key::Other => {}
        }
    }

    fn commandKey(&mut self, key: Key) {
        match key {
            Key::Esc => self.mode = Mode::Normal,
            Key::Backspace => {
                if self.cmd.pop().is_none() {
                    self.mode = Mode::Normal;
                }
            }
            Key::Char(c) => self.cmd.push(c as char),
            Key::Enter => {
                let text = core::mem::take(&mut self.cmd);
                let wasSearch = self.mode == Mode::Search;
                self.mode = Mode::Normal;
                if wasSearch {
                    self.search = text.into_bytes();
                    self.searchNext(true);
                } else {
                    self.execCommand(&text);
                }
            }
            _ => {}
        }
    }

    fn writeFile(&mut self, arg: &str) -> bool {
        let name = if arg.is_empty() { self.fileName.clone() } else { Some(String::from(arg)) };
        let name = match name {
            Some(n) => n,
            None => {
                self.message = String::from("No file name (use :w NAME)");
                return false;
            }
        };
        let mut data = Vec::new();
        for l in &self.lines {
            data.extend_from_slice(l);
            data.push(b'\n');
        }
        match fs::instance().writeFile(&name, self.cwd, &data, false) {
            Ok(()) => {
                self.message = format!("\"{}\" {}L, {}B written", name, self.lines.len(), data.len());
                self.modified = false;
                if self.fileName.is_none() {
                    self.fileName = Some(name);
                }
                true
            }
            Err(e) => {
                self.message = format!("Cannot write \"{}\": {}", name, e);
                false
            }
        }
    }

    fn execCommand(&mut self, text: &str) {
        let text = text.trim();
        let (name, arg) = match text.find(char::is_whitespace) {
            Some(p) => (&text[..p], text[p..].trim()),
            None => (text, ""),
        };
        match name {
            "" => {}
            "w" | "w!" => {
                self.writeFile(arg);
            }
            "q" => {
                if self.modified {
                    self.message = String::from("No write since last change (add ! to override)");
                } else {
                    self.quit = true;
                }
            }
            "q!" => self.quit = true,
            "wq" | "x" => {
                if self.writeFile(arg) {
                    self.quit = true;
                }
            }
            other => match parseNumber(other) {
                Some(n) => {
                    self.row = n.max(1).min(self.lines.len()) - 1;
                    self.col = 0;
                }
                None => self.message = format!("Not an editor command: {}", other),
            },
        }
    }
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
            out.push_str(match attr {
                0x70 => "\x1b[7m",
                0x01 => "\x1b[0;34m",
                _ => "\x1b[0m",
            });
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

/// Runs the editor until the user quits. `path` is relative to `cwd`.
pub fn run(cwd: usize, path: Option<&str>) {
    let mut ed = Editor::open(cwd, path);
    for b in b"\x1b[2J\x1b[H" {
        serial::writeByte(*b);
    }
    while !ed.quit {
        ed.draw();
        let key = readKey();
        ed.handleKey(key);
    }
    console::clear();
}
