//! Web browser window for the desktop: address bar, links, scrolling, history.
//!
//! Design decisions:
//!   * Page loads are blocking (the desktop freezes until the response
//!     arrives; the mouse cursor stops moving meanwhile). `navigate` only
//!     records the request; the desktop loop draws a "LOADING" frame and then
//!     calls `runPending`.
//!   * HTML is laid out once per load into fixed-width lines (html.rs), so the
//!     window cannot be resized.
//!   * Plain HTTP only. Redirects (301/302/303/307/308) are followed up to 6
//!     times; a redirect or URL to https:// shows an explanation page because
//!     RustOS has no TLS.
//!   * Keys: with the address bar focused (click it, or press `g`) typing edits
//!     the URL, Enter loads, Esc cancels. Otherwise Up/Down/PgUp/PgDn/Home/End
//!     scroll and Backspace goes back.

use super::{html, Canvas, Window, TITLE_H};
use crate::drivers::ps2;
use crate::net::http;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const TOOL_H: i32 = 34;
const STATUS_H: i32 = 24;
const LINE_H: i32 = 22;
const CHAR_W: i32 = 12;
const SCROLL_W: i32 = 14;
const PAD: i32 = 8;
const MAX_REDIRECTS: usize = 6;

const HOME_PAGE: &str = "<h1>RustOS Browser</h1>\
<p>A tiny browser written from scratch: HTML text, links, scrolling, history.</p>\
<p>Click the address bar (or press g), type a URL, press Enter.</p>\
<h2>Try</h2>\
<ul>\
<li><a href=\"http://example.com/\">example.com</a></li>\
<li><a href=\"http://neverssl.com/\">neverssl.com</a></li>\
<li><a href=\"http://10.0.2.2:8000/\">http://10.0.2.2:8000/</a> - a server on the host (python3 -m http.server 8000)</li>\
</ul>\
<h2>Limits</h2>\
<ul>\
<li>No HTTPS (no TLS yet): most big sites, e.g. google.com, redirect to https and cannot be opened.</li>\
<li>No CSS, images or JavaScript. Forms are shown but cannot be submitted.</li>\
</ul>";

pub struct Browser {
    url: String,
    input: String,
    editing: bool,
    lines: Vec<Vec<html::Span>>,
    links: Vec<String>,
    scroll: usize,
    history: Vec<String>,
    status: String,
    /// (url, push the current page to history first)
    pending: Option<(String, bool)>,
    cols: usize,
}

/// Text columns that fit in a browser window of width `winW`.
pub fn columnsFor(winW: i32) -> usize {
    (((winW - 2 * PAD - SCROLL_W) / CHAR_W).max(8)) as usize
}

/// Value of header `name` (case-insensitive) in a response head.
fn headerValue(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        if k.trim().eq_ignore_ascii_case(name) {
            Some(String::from(v.trim()))
        } else {
            None
        }
    })
}

impl Browser {
    pub fn create(cols: usize) -> Browser {
        let mut b = Browser {
            url: String::new(),
            input: String::new(),
            editing: false,
            lines: Vec::new(),
            links: Vec::new(),
            scroll: 0,
            history: Vec::new(),
            status: String::new(),
            pending: None,
            cols,
        };
        b.showHome();
        b
    }

    pub fn isEditing(&self) -> bool {
        self.editing
    }

    pub fn hasPending(&self) -> bool {
        self.pending.is_some()
    }

    fn setPage(&mut self, url: &str, page: html::Page, status: String) {
        self.url = String::from(url);
        self.input = String::from(url);
        self.lines = page.lines;
        self.links = page.links;
        self.scroll = 0;
        self.status = if page.title.is_empty() { status } else { format!("{}  {}", status, page.title) };
    }

    fn showHome(&mut self) {
        let page = html::renderHtml(HOME_PAGE, "about:home", self.cols);
        self.setPage("about:home", page, String::from("HOME"));
    }

    fn showError(&mut self, url: &str, message: &str) {
        let page = html::renderText(&format!("COULD NOT LOAD\n{}\n\n{}", url, message), self.cols);
        self.setPage(url, page, String::from("ERROR"));
    }

    fn showResponse(&mut self, url: &str, resp: &http::Response) {
        let kind = headerValue(&resp.head, "content-type").unwrap_or_default().to_ascii_lowercase();
        let text = String::from_utf8_lossy(&resp.body).into_owned();
        let looksHtml = {
            let t = text.trim_start();
            let head = t.as_bytes();
            head.len() >= 5 && (head[..5].eq_ignore_ascii_case(b"<!doc") || head[..5].eq_ignore_ascii_case(b"<html"))
        };
        let page = if kind.contains("html") || (kind.is_empty() && looksHtml) {
            html::renderHtml(&text, url, self.cols)
        } else if kind.is_empty() || kind.starts_with("text/") || kind.contains("json") || kind.contains("xml") || kind.contains("javascript") {
            html::renderText(&text, self.cols)
        } else {
            html::renderText(&format!("BINARY CONTENT ({}), {} BYTES - NOT DISPLAYED", kind, resp.body.len()), self.cols)
        };
        let status = format!("{} {} BYTES", resp.status, resp.body.len());
        self.setPage(url, page, status);
    }

    /// Fetches `url` now (blocking), following redirects.
    fn load(&mut self, url: &str) {
        if url == "about:home" {
            self.showHome();
            return;
        }
        let mut cur = String::from(url);
        for _ in 0..MAX_REDIRECTS {
            let resp = match http::request("GET", &cur, &[], &[]) {
                Ok(r) => r,
                Err(e) => {
                    self.showError(&cur, &e);
                    return;
                }
            };
            if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
                if let Some(loc) = headerValue(&resp.head, "location") {
                    cur = html::resolveUrl(&cur, &loc);
                    if cur.starts_with("https://") {
                        self.showError(&cur, "THIS SITE REDIRECTS TO HTTPS. RUSTOS HAS NO TLS YET, SO ENCRYPTED SITES CANNOT BE OPENED. TRY AN HTTP SITE LIKE http://example.com/");
                        return;
                    }
                    continue;
                }
            }
            self.showResponse(&cur, &resp);
            return;
        }
        self.showError(&cur, "TOO MANY REDIRECTS");
    }

    /// Performs the navigation requested by `navigate`/`goBack`, if any.
    pub fn runPending(&mut self) {
        if let Some((url, push)) = self.pending.take() {
            if push && !self.url.is_empty() {
                self.history.push(self.url.clone());
            }
            self.load(&url);
        }
    }

    fn navigate(&mut self, url: String) {
        self.status = format!("LOADING {}", url);
        self.pending = Some((url, true));
        self.editing = false;
    }

    fn goBack(&mut self) {
        if let Some(u) = self.history.pop() {
            self.status = format!("LOADING {}", u);
            self.pending = Some((u, false));
        }
    }

    /// Loads what is typed in the address bar (http:// is assumed when missing).
    fn submit(&mut self) {
        let t = self.input.trim();
        if t.is_empty() {
            self.editing = false;
            return;
        }
        let url = if t.starts_with("http://") || t.starts_with("https://") || t.starts_with("about:") {
            String::from(t)
        } else {
            format!("http://{}", t)
        };
        self.navigate(url);
    }

    fn pageRows(winH: i32) -> usize {
        (((winH - TITLE_H - TOOL_H - STATUS_H) / LINE_H).max(1)) as usize
    }

    fn maxScroll(&self, winH: i32) -> usize {
        self.lines.len().saturating_sub(Self::pageRows(winH))
    }

    /// Returns true when something changed and a redraw is needed.
    pub fn handleKey(&mut self, key: u8, winH: i32) -> bool {
        if self.editing {
            match key {
                0x1B => {
                    self.editing = false;
                    self.input = self.url.clone();
                }
                b'\n' | b'\r' => self.submit(),
                0x08 => {
                    self.input.pop();
                }
                0x20..=0x7E => {
                    if self.input.len() < 200 {
                        self.input.push(key as char);
                    }
                }
                _ => return false,
            }
            return true;
        }
        let vis = Self::pageRows(winH);
        let max = self.maxScroll(winH);
        match key {
            ps2::KEY_UP => self.scroll = self.scroll.saturating_sub(1),
            ps2::KEY_DOWN => self.scroll = (self.scroll + 1).min(max),
            ps2::KEY_PGUP => self.scroll = self.scroll.saturating_sub(vis),
            ps2::KEY_PGDN => self.scroll = (self.scroll + vis).min(max),
            ps2::KEY_HOME => self.scroll = 0,
            ps2::KEY_END => self.scroll = max,
            0x08 => self.goBack(),
            b'g' | b'/' => {
                self.editing = true;
                self.input.clear();
            }
            _ => return false,
        }
        true
    }

    fn boxGeometry(win: &Window) -> (i32, i32) {
        (win.x + 76, win.w - 76 - 72)
    }

    pub fn handleClick(&mut self, mx: i32, my: i32, win: &Window) {
        let top = win.y + TITLE_H;
        if my >= top && my < top + TOOL_H {
            let (boxX, boxW) = Self::boxGeometry(win);
            if mx >= win.x + 8 && mx < win.x + 68 {
                self.editing = false;
                self.goBack();
            } else if mx >= boxX && mx < boxX + boxW {
                if !self.editing {
                    self.editing = true;
                    self.input = self.url.clone();
                }
            } else if mx >= win.x + win.w - 64 {
                if !self.editing {
                    self.input = self.url.clone();
                }
                self.submit(); // GO (reloads the current page when the bar is untouched)
            } else {
                self.editing = false;
            }
            return;
        }
        self.editing = false;
        let pageTop = top + TOOL_H;
        let pageH = win.h - TITLE_H - TOOL_H - STATUS_H;
        if my < pageTop || my >= pageTop + pageH {
            return;
        }
        if mx >= win.x + win.w - SCROLL_W {
            // Scrollbar: upper half pages up, lower half pages down.
            let vis = Self::pageRows(win.h);
            let max = self.maxScroll(win.h);
            self.scroll = if my < pageTop + pageH / 2 { self.scroll.saturating_sub(vis) } else { (self.scroll + vis).min(max) };
            return;
        }
        let row = self.scroll + ((my - pageTop - 4).max(0) / LINE_H) as usize;
        let mut hit: Option<String> = None;
        if let Some(line) = self.lines.get(row) {
            let mut x = win.x + PAD;
            for span in line {
                let w = span.text.chars().count() as i32 * CHAR_W;
                if mx >= x && mx < x + w {
                    hit = span.link.and_then(|id| self.links.get(id)).cloned();
                    break;
                }
                x += w;
            }
        }
        if let Some(url) = hit {
            self.navigate(url);
        }
    }

    pub fn draw(&self, c: &mut Canvas, win: &Window) {
        let top = win.y + TITLE_H;
        // Toolbar: BACK, address bar, GO.
        c.fillRect(win.x, top, win.w, TOOL_H, 0xC0C8D4);
        c.fillRect(win.x + 8, top + 6, 60, 22, if self.history.is_empty() { 0x8090A8 } else { 0x3070D0 });
        c.drawText(win.x + 16, top + 10, "BACK", 0xFFFFFF, 2);
        let (boxX, boxW) = Self::boxGeometry(win);
        c.fillRect(boxX - 2, top + 4, boxW + 4, 26, if self.editing { 0x2060C0 } else { 0x8090A8 });
        c.fillRect(boxX, top + 6, boxW, 22, 0xFFFFFF);
        let mut shown = if self.editing { format!("{}|", self.input) } else { self.url.clone() };
        let maxChars = ((boxW - 8) / CHAR_W).max(1) as usize;
        let skip = shown.chars().count().saturating_sub(maxChars);
        shown = shown.chars().skip(skip).collect();
        c.drawText(boxX + 4, top + 10, &shown, 0x202020, 2);
        c.fillRect(win.x + win.w - 64, top + 6, 56, 22, 0x3070D0);
        c.drawText(win.x + win.w - 50, top + 10, "GO", 0xFFFFFF, 2);
        // Page.
        let pageTop = top + TOOL_H;
        let pageH = win.h - TITLE_H - TOOL_H - STATUS_H;
        c.fillRect(win.x, pageTop, win.w, pageH, 0xFFFFFF);
        let vis = Self::pageRows(win.h);
        for (row, line) in self.lines.iter().skip(self.scroll).take(vis).enumerate() {
            let y = pageTop + row as i32 * LINE_H + 4;
            let mut x = win.x + PAD;
            for span in line {
                c.drawText(x, y, &span.text, span.color, 2);
                let w = span.text.chars().count() as i32 * CHAR_W;
                if span.link.is_some() {
                    c.fillRect(x, y + 15, w, 1, span.color); // underline
                }
                x += w;
            }
        }
        // Scrollbar.
        let trackX = win.x + win.w - SCROLL_W;
        c.fillRect(trackX, pageTop, SCROLL_W, pageH, 0xE0E0E0);
        let total = self.lines.len();
        if total > vis {
            let thumbH = (pageH * vis as i32 / total as i32).max(16);
            let thumbY = pageTop + (pageH - thumbH) * self.scroll as i32 / (total - vis) as i32;
            c.fillRect(trackX + 2, thumbY, SCROLL_W - 4, thumbH, 0x6080B0);
        }
        // Status bar.
        let sy = win.y + win.h - STATUS_H;
        c.fillRect(win.x, sy, win.w, STATUS_H, 0xB0B8C8);
        let maxStatus = ((win.w - 2 * PAD) / CHAR_W).max(1) as usize;
        let status: String = self.status.chars().take(maxStatus).collect();
        c.drawText(win.x + PAD, sy + 5, &status, 0x202020, 2);
    }
}
