//! Tiny HTML-to-text layout for the browser window.
//!
//! Design decision: no DOM, no CSS, no JavaScript. The page is streamed
//! through a tolerant tag scanner that emits word-wrapped lines of colored
//! spans (links carry an id into a per-page link table). Unknown tags are
//! ignored, <script>/<style> contents are skipped, entities are decoded and any
//! non-ASCII character becomes '?' (the built-in font is ASCII only).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub const TEXT_COLOR: u32 = 0x202020;
pub const LINK_COLOR: u32 = 0x0000C8;
pub const HEAD_COLOR: u32 = 0x8A2000;
/// Pages larger than this are cut before layout.
const MAX_HTML: usize = 1024 * 1024;
const MAX_LINES: usize = 20000;

pub struct Span {
    pub text: String,
    pub color: u32,
    pub link: Option<usize>,
}

pub struct Page {
    pub title: String,
    pub lines: Vec<Vec<Span>>,
    /// Absolute URLs referenced by `Span::link`.
    pub links: Vec<String>,
}

/// Collapses "." and ".." segments of an absolute path (a query string is kept as is).
fn normalizePath(path: &str) -> String {
    let (p, query) = match path.find('?') {
        Some(i) => (&path[..i], &path[i..]),
        None => (path, ""),
    };
    let mut segs: Vec<&str> = Vec::new();
    for s in p.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            other => segs.push(other),
        }
    }
    let mut out = String::from("/");
    out.push_str(&segs.join("/"));
    if (p.ends_with('/') || p.ends_with("/.") || p.ends_with("/..")) && out.len() > 1 {
        out.push('/');
    }
    out.push_str(query);
    out
}

/// Resolves `href` against the page URL `base`; the fragment is dropped.
pub fn resolveUrl(base: &str, href: &str) -> String {
    let h = href.trim().split('#').next().unwrap_or("");
    if h.starts_with("http://") || h.starts_with("https://") {
        return String::from(h);
    }
    let (scheme, rest) = match base.strip_prefix("https://") {
        Some(r) => ("https", r),
        None => ("http", base.strip_prefix("http://").unwrap_or(base)),
    };
    let (hostPort, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let path = path.split('#').next().unwrap_or("/");
    if h.starts_with("//") {
        return format!("{}:{}", scheme, h);
    }
    if h.is_empty() {
        return format!("{}://{}{}", scheme, hostPort, path);
    }
    if h.starts_with('/') {
        return format!("{}://{}{}", scheme, hostPort, normalizePath(h));
    }
    let pathOnly = path.split('?').next().unwrap_or("/");
    if h.starts_with('?') {
        return format!("{}://{}{}{}", scheme, hostPort, pathOnly, h);
    }
    let dir = &pathOnly[..pathOnly.rfind('/').map_or(0, |i| i + 1)];
    format!("{}://{}{}", scheme, hostPort, normalizePath(&format!("{}{}", dir, h)))
}

fn decodeEntities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.find(';').filter(|&e| e <= 10);
        let decoded: Option<String> = end.and_then(|e| {
            let name = &rest[1..e];
            let text = match name {
                "amp" => String::from("&"),
                "lt" => String::from("<"),
                "gt" => String::from(">"),
                "quot" => String::from("\""),
                "apos" => String::from("'"),
                "nbsp" => String::from(" "),
                "copy" => String::from("(C)"),
                "mdash" | "ndash" => String::from("-"),
                "hellip" => String::from("..."),
                _ => {
                    let code = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16).ok()?
                    } else {
                        name.strip_prefix('#')?.parse::<u32>().ok()?
                    };
                    match code {
                        160 => String::from(" "),
                        0x20..=0x7E => String::from(code as u8 as char),
                        _ => String::from("?"),
                    }
                }
            };
            Some(text)
        });
        match (decoded, end) {
            (Some(t), Some(e)) => {
                out.push_str(&t);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out.chars().map(|c| if c == '\n' || c == '\t' || (' '..='~').contains(&c) { c } else if c.is_whitespace() { ' ' } else { '?' }).collect()
}

/// (name, value) pairs of a tag's attribute text; names are lower-cased.
fn parseAttrs(s: &str) -> Vec<(String, String)> {
    let b: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_whitespace() || b[i] == '/') {
            i += 1;
        }
        let start = i;
        while i < b.len() && !b[i].is_whitespace() && b[i] != '=' && b[i] != '/' {
            i += 1;
        }
        if start == i {
            break;
        }
        let key: String = b[start..i].iter().collect::<String>().to_ascii_lowercase();
        let mut value = String::new();
        if i < b.len() && b[i] == '=' {
            i += 1;
            if i < b.len() && (b[i] == '"' || b[i] == '\'') {
                let q = b[i];
                i += 1;
                while i < b.len() && b[i] != q {
                    value.push(b[i]);
                    i += 1;
                }
                i += 1;
            } else {
                while i < b.len() && !b[i].is_whitespace() {
                    value.push(b[i]);
                    i += 1;
                }
            }
        }
        out.push((key, value));
    }
    out
}

fn attr(attrs: &[(String, String)], name: &str) -> Option<String> {
    attrs.iter().find(|(k, _)| k == name).map(|(_, v)| decodeEntities(v))
}

struct Layout {
    cols: usize,
    lines: Vec<Vec<Span>>,
    cur: Vec<Span>,
    curLen: usize,
    /// Whitespace seen since the last word.
    space: bool,
    base: u32,
    link: Option<usize>,
    pre: bool,
}

impl Layout {
    fn endLine(&mut self) {
        if self.lines.len() < MAX_LINES {
            let l = core::mem::take(&mut self.cur);
            self.lines.push(l);
        } else {
            self.cur.clear();
        }
        self.curLen = 0;
        self.space = false;
    }

    /// Ends the current line if it has content.
    fn flushLine(&mut self) {
        if self.curLen > 0 {
            self.endLine();
        }
        self.space = false;
    }

    /// Ends the line and leaves one empty line (never two in a row).
    fn blank(&mut self) {
        self.flushLine();
        if self.lines.last().map_or(false, |l| !l.is_empty()) {
            self.endLine();
        }
    }

    fn put(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let color = if self.link.is_some() { LINK_COLOR } else { self.base };
        let n = text.chars().count();
        if let Some(last) = self.cur.last_mut() {
            if last.color == color && last.link == self.link {
                last.text.push_str(text);
                self.curLen += n;
                return;
            }
        }
        self.cur.push(Span { text: String::from(text), color, link: self.link });
        self.curLen += n;
    }

    fn word(&mut self, w: &str) {
        let mut rest = w;
        loop {
            let n = rest.chars().count();
            let gap = if self.space && self.curLen > 0 { 1 } else { 0 };
            if self.curLen > 0 && self.curLen + gap + n > self.cols {
                self.endLine();
                continue;
            }
            if n > self.cols {
                let cut = rest.char_indices().nth(self.cols).map_or(rest.len(), |(i, _)| i);
                self.put(&rest[..cut]);
                self.endLine();
                rest = &rest[cut..];
                continue;
            }
            if gap == 1 {
                self.put(" ");
            }
            self.put(rest);
            self.space = false;
            return;
        }
    }

    fn text(&mut self, s: &str) {
        if self.pre {
            for (k, line) in s.split('\n').enumerate() {
                if k > 0 {
                    self.endLine();
                }
                for ch in line.chars() {
                    if self.curLen >= self.cols {
                        self.endLine();
                    }
                    let mut buf = [0u8; 4];
                    self.put(if ch == '\t' { " " } else { &*ch.encode_utf8(&mut buf) });
                }
            }
            return;
        }
        let words: Vec<&str> = s.split_whitespace().collect();
        if words.is_empty() {
            if !s.is_empty() {
                self.space = true;
            }
            return;
        }
        if s.starts_with(char::is_whitespace) {
            self.space = true;
        }
        for (k, w) in words.iter().enumerate() {
            if k > 0 {
                self.space = true;
            }
            self.word(w);
        }
        if s.ends_with(char::is_whitespace) {
            self.space = true;
        }
    }
}

/// Position of `pat` in `hay` ignoring ASCII case.
fn findNoCase(hay: &[u8], pat: &[u8]) -> Option<usize> {
    hay.windows(pat.len()).position(|w| w.eq_ignore_ascii_case(pat))
}

/// Index of the '>' ending the tag that starts at `start` (quotes are respected).
fn tagEnd(b: &[u8], start: usize) -> Option<usize> {
    let mut quote: Option<u8> = None;
    let mut i = start + 1;
    while i < b.len() {
        match (quote, b[i]) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, b'"') | (None, b'\'') => quote = Some(b[i]),
            (None, b'>') => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

pub fn renderHtml(htmlText: &str, base: &str, cols: usize) -> Page {
    let mut end = htmlText.len().min(MAX_HTML);
    while !htmlText.is_char_boundary(end) {
        end -= 1;
    }
    let src = &htmlText[..end];
    let b = src.as_bytes();
    let mut lay = Layout { cols: cols.max(8), lines: Vec::new(), cur: Vec::new(), curLen: 0, space: false, base: TEXT_COLOR, link: None, pre: false };
    let mut links: Vec<String> = Vec::new();
    let mut title = String::new();
    let mut inTitle = false;
    let mut i = 0;
    let mut textStart = 0;
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        let next = b.get(i + 1).copied().unwrap_or(0);
        if !(next.is_ascii_alphabetic() || next == b'/' || next == b'!' || next == b'?') {
            i += 1; // a lone '<' is text
            continue;
        }
        let text = decodeEntities(&src[textStart..i]);
        if inTitle {
            title.push_str(&text);
        } else {
            lay.text(&text);
        }
        if src[i..].starts_with("<!--") {
            i = src[i + 4..].find("-->").map_or(b.len(), |p| i + 4 + p + 3);
            textStart = i;
            continue;
        }
        let close = match tagEnd(b, i) {
            Some(e) => e,
            None => {
                textStart = b.len();
                break;
            }
        };
        let inner = &src[i + 1..close];
        i = close + 1;
        textStart = i;
        if inner.starts_with('!') || inner.starts_with('?') {
            continue;
        }
        let closing = inner.starts_with('/');
        let body = inner.trim_start_matches('/');
        let nameEnd = body.find(|c: char| c.is_whitespace() || c == '/').unwrap_or(body.len());
        let name = body[..nameEnd].to_ascii_lowercase();
        let attrs = parseAttrs(&body[nameEnd..]);
        match name.as_str() {
            "script" | "style" | "noscript" | "template" if !closing => {
                // Skip everything up to the matching close tag.
                let pat = format!("</{}", name);
                i = findNoCase(&b[i..], pat.as_bytes()).map_or(b.len(), |p| i + p);
                textStart = i;
            }
            "title" => inTitle = !closing,
            "br" => lay.endLine(),
            "p" | "ul" | "ol" | "table" | "blockquote" | "form" | "dl" => lay.blank(),
            "div" | "tr" | "section" | "article" | "header" | "footer" | "nav" | "main" | "center" | "fieldset" | "dt" | "dd" => lay.flushLine(),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                lay.blank();
                lay.base = if closing { TEXT_COLOR } else { HEAD_COLOR };
            }
            "pre" => {
                lay.blank();
                lay.pre = !closing;
            }
            "li" if !closing => {
                lay.flushLine();
                lay.put("* ");
            }
            "hr" => {
                lay.blank();
                let rule: String = core::iter::repeat('-').take(lay.cols).collect();
                lay.put(&rule);
                lay.endLine();
            }
            "td" | "th" if !closing => {
                if lay.curLen > 0 {
                    lay.put(" | ");
                }
            }
            "a" => {
                if closing {
                    lay.link = None;
                } else {
                    lay.link = attr(&attrs, "href").and_then(|h| {
                        let t = h.trim();
                        let skip = t.is_empty() || t.starts_with('#') || ["javascript:", "mailto:", "tel:", "data:"].iter().any(|p| t.starts_with(p));
                        if skip {
                            None
                        } else {
                            links.push(resolveUrl(base, t));
                            Some(links.len() - 1)
                        }
                    });
                }
            }
            "img" => {
                if let Some(alt) = attr(&attrs, "alt").filter(|a| !a.trim().is_empty()) {
                    lay.word(&format!("[{}]", alt.trim()));
                }
            }
            "input" => {
                let kind = attr(&attrs, "type").unwrap_or_default().to_ascii_lowercase();
                match kind.as_str() {
                    "hidden" => {}
                    "submit" | "button" => {
                        let label = attr(&attrs, "value").unwrap_or_else(|| String::from("OK"));
                        lay.word(&format!("[{}]", label));
                    }
                    _ => lay.word("[_____]"),
                }
            }
            "button" if !closing => lay.word("[BUTTON]"),
            _ => {}
        }
    }
    if textStart < b.len() {
        let text = decodeEntities(&src[textStart..]);
        if inTitle {
            title.push_str(&text);
        } else {
            lay.text(&text);
        }
    }
    lay.flushLine();
    let title: String = title.split_whitespace().collect::<Vec<&str>>().join(" ");
    Page { title, lines: lay.lines, links }
}

/// Plain text page (non-HTML content, error messages): wrapped, no links.
pub fn renderText(text: &str, cols: usize) -> Page {
    let cols = cols.max(8);
    let mut lines: Vec<Vec<Span>> = Vec::new();
    for raw in decodeEntitiesPlain(text).lines() {
        if raw.is_empty() {
            lines.push(Vec::new());
            continue;
        }
        let chars: Vec<char> = raw.chars().collect();
        for chunk in chars.chunks(cols) {
            if lines.len() >= MAX_LINES {
                break;
            }
            lines.push(alloc::vec![Span { text: chunk.iter().collect(), color: TEXT_COLOR, link: None }]);
        }
    }
    Page { title: String::new(), lines, links: Vec::new() }
}

/// Like `decodeEntities` but without touching '&' (plain text keeps it literally).
fn decodeEntitiesPlain(s: &str) -> String {
    s.chars().map(|c| if c == '\n' || (' '..='~').contains(&c) { c } else if c == '\t' { ' ' } else if c == '\r' { '\u{0}' } else { '?' }).filter(|&c| c != '\u{0}').collect()
}
