//! Shell line parsing: statements (`;`), `&&`/`||` lists, pipelines (`|`),
//! redirections (`<`, `>`, `>>`), quoting (' and "), and expansions:
//! `$VAR`, `${VAR}`, `${VAR:-default}`, `${#VAR}`, `$?`, `$#`, `$@`, `$*`,
//! `$1`..`$9`, `$(command)` and `$((arithmetic))`.
//! Expansion happens per statement just before it runs, so `X=1; echo $X`
//! behaves as in ash. Unquoted expansion results are split into words.

use super::Shell;
use crate::rush::arith;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub enum Tok {
    Word(String),
    Pipe,
    In,
    Out,
    Append,
}

#[derive(Default)]
pub struct Stage {
    pub args: Vec<String>,
    pub stdin: Option<String>,
    pub stdout: Option<(String, bool)>, // (path, append)
}

/// Splits a line at top-level `;` (outside quotes and `$( )`).
pub fn splitStatements(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut depth = 0i32;
    let mut prev = ' ';
    for c in line.chars() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
                cur.push(c);
            }
            None => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                    cur.push(c);
                } else if c == '(' && (prev == '$' || depth > 0) {
                    depth += 1;
                    cur.push(c);
                } else if c == ')' && depth > 0 {
                    depth -= 1;
                    cur.push(c);
                } else if c == ';' && depth == 0 {
                    out.push(core::mem::take(&mut cur));
                } else {
                    cur.push(c);
                }
            }
        }
        prev = c;
    }
    out.push(cur);
    out
}

/// Splits one statement at top-level `&&` / `||`.
/// Each piece carries the operator that precedes it: 0 = none, 1 = `&&`, 2 = `||`.
pub fn splitAndOr(text: &str) -> Vec<(u8, String)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut op = 0u8;
    let mut quote: Option<char> = None;
    let mut depth = 0i32;
    let mut prev = ' ';
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
                cur.push(c);
            }
            None => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                    cur.push(c);
                } else if c == '(' && (prev == '$' || depth > 0) {
                    depth += 1;
                    cur.push(c);
                } else if c == ')' && depth > 0 {
                    depth -= 1;
                    cur.push(c);
                } else if depth == 0
                    && i + 1 < chars.len()
                    && ((c == '&' && chars[i + 1] == '&') || (c == '|' && chars[i + 1] == '|'))
                {
                    out.push((op, core::mem::take(&mut cur)));
                    op = if c == '&' { 1 } else { 2 };
                    i += 2;
                    prev = c;
                    continue;
                } else {
                    cur.push(c);
                }
            }
        }
        prev = c;
        i += 1;
    }
    out.push((op, cur));
    out
}

fn flushWord(toks: &mut Vec<Tok>, cur: &mut String, inWord: &mut bool) {
    if *inWord {
        toks.push(Tok::Word(core::mem::take(cur)));
        *inWord = false;
    }
}

/// True for `NAME=value` words (also a bare `NAME=` prefix while it is being built).
pub fn isAssignmentWord(word: &str) -> bool {
    match word.find('=') {
        Some(p) if p > 0 => {
            let name = &word[..p];
            !name.starts_with(|c: char| c.is_ascii_digit())
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        _ => false,
    }
}

/// chars[start] == '('. Returns the text inside the matching parentheses and
/// the index just after the closing one.
fn matchParen(chars: &[char], start: usize) -> (String, usize) {
    let mut depth = 0;
    let mut inner = String::new();
    let mut quote: Option<char> = None;
    let mut j = start;
    while j < chars.len() {
        let c = chars[j];
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
                inner.push(c);
            }
            None => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                    inner.push(c);
                } else if c == '(' {
                    depth += 1;
                    if depth > 1 {
                        inner.push(c);
                    }
                } else if c == ')' {
                    depth -= 1;
                    if depth == 0 {
                        return (inner, j + 1);
                    }
                    inner.push(c);
                } else {
                    inner.push(c);
                }
            }
        }
        j += 1;
    }
    (inner, j)
}

/// Expands the reference starting at chars[i] == '$'. Returns (text, next index).
fn expandDollar(chars: &[char], i: usize, sh: &mut Shell) -> (String, usize) {
    let len = chars.len();
    let j = i + 1;
    if j >= len {
        return (String::from("$"), j);
    }
    let c = chars[j];
    if c == '(' {
        let (inner, next) = matchParen(chars, j);
        if j + 1 < len && chars[j + 1] == '(' && inner.starts_with('(') && inner.ends_with(')') {
            let expr = &inner[1..inner.len() - 1];
            return match arith::evaluate(expr, sh) {
                Ok(v) => (format!("{}", v), next),
                Err(e) => {
                    println!("rush: arithmetic: {}", e);
                    sh.status = 1;
                    (String::from("0"), next)
                }
            };
        }
        return (sh.captureRun(&inner), next);
    }
    if c == '{' {
        let mut k = j + 1;
        let mut body = String::new();
        while k < len && chars[k] != '}' {
            body.push(chars[k]);
            k += 1;
        }
        if k < len {
            k += 1;
        }
        if let Some(name) = body.strip_prefix('#') {
            if !name.is_empty() {
                let v = sh.expandVar(name).unwrap_or_default();
                return (format!("{}", v.chars().count()), k);
            }
        }
        if let Some(p) = body.find(":-") {
            let value = sh.expandVar(&body[..p]).unwrap_or_default();
            return if value.is_empty() { (String::from(&body[p + 2..]), k) } else { (value, k) };
        }
        return (sh.expandVar(&body).unwrap_or_default(), k);
    }
    if matches!(c, '?' | '#' | '@' | '*') {
        let mut name = String::new();
        name.push(c);
        return (sh.expandVar(&name).unwrap_or_default(), j + 1);
    }
    if c.is_ascii_digit() {
        let mut name = String::new();
        name.push(c);
        return (sh.expandVar(&name).unwrap_or_default(), j + 1);
    }
    let mut name = String::new();
    let mut k = j;
    while k < len && (chars[k].is_ascii_alphanumeric() || chars[k] == '_') {
        name.push(chars[k]);
        k += 1;
    }
    if name.is_empty() {
        return (String::from("$"), j);
    }
    (sh.expandVar(&name).unwrap_or_default(), k)
}

pub fn tokenize(line: &str, sh: &mut Shell) -> Result<Vec<Tok>, &'static str> {
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    let mut toks = Vec::new();
    let mut cur = String::new();
    let mut inWord = false;
    let mut i = 0;
    while i < len {
        let c = chars[i];
        match c {
            ' ' | '\t' | '\n' => flushWord(&mut toks, &mut cur, &mut inWord),
            '#' if !inWord => break,
            '|' => {
                flushWord(&mut toks, &mut cur, &mut inWord);
                toks.push(Tok::Pipe);
            }
            '<' => {
                flushWord(&mut toks, &mut cur, &mut inWord);
                toks.push(Tok::In);
            }
            '>' => {
                flushWord(&mut toks, &mut cur, &mut inWord);
                if i + 1 < len && chars[i + 1] == '>' {
                    i += 1;
                    toks.push(Tok::Append);
                } else {
                    toks.push(Tok::Out);
                }
            }
            '\'' => {
                inWord = true;
                i += 1;
                while i < len && chars[i] != '\'' {
                    cur.push(chars[i]);
                    i += 1;
                }
                if i >= len {
                    return Err("unterminated quote");
                }
            }
            '"' => {
                inWord = true;
                i += 1;
                while i < len && chars[i] != '"' {
                    if chars[i] == '$' {
                        let (value, next) = expandDollar(&chars, i, sh);
                        cur.push_str(&value);
                        i = next;
                        continue;
                    }
                    if chars[i] == '\\' && i + 1 < len && matches!(chars[i + 1], '"' | '\\' | '$') {
                        cur.push(chars[i + 1]);
                        i += 2;
                        continue;
                    }
                    cur.push(chars[i]);
                    i += 1;
                }
                if i >= len {
                    return Err("unterminated quote");
                }
            }
            '\\' => {
                if i + 1 < len {
                    inWord = true;
                    cur.push(chars[i + 1]);
                    i += 1;
                }
            }
            '$' => {
                let (value, next) = expandDollar(&chars, i, sh);
                i = next;
                if isAssignmentWord(&cur) {
                    // NAME=$(...) must not be word-split.
                    cur.push_str(&value);
                    inWord = true;
                } else {
                    for ch in value.chars() {
                        if ch == ' ' || ch == '\t' || ch == '\n' {
                            flushWord(&mut toks, &mut cur, &mut inWord);
                        } else {
                            cur.push(ch);
                            inWord = true;
                        }
                    }
                }
                continue;
            }
            _ => {
                inWord = true;
                cur.push(c);
            }
        }
        i += 1;
    }
    flushWord(&mut toks, &mut cur, &mut inWord);
    Ok(toks)
}

pub fn build(toks: Vec<Tok>) -> Result<Vec<Stage>, &'static str> {
    let mut stages = Vec::new();
    let mut cur = Stage::default();
    let mut it = toks.into_iter();
    while let Some(t) = it.next() {
        match t {
            Tok::Word(w) => cur.args.push(w),
            Tok::Pipe => {
                if cur.args.is_empty() {
                    return Err("syntax error near '|'");
                }
                stages.push(core::mem::take(&mut cur));
            }
            Tok::In | Tok::Out | Tok::Append => {
                let target = match it.next() {
                    Some(Tok::Word(w)) => w,
                    _ => return Err("syntax error: missing redirection target"),
                };
                match t {
                    Tok::In => cur.stdin = Some(target),
                    Tok::Out => cur.stdout = Some((target, false)),
                    _ => cur.stdout = Some((target, true)),
                }
            }
        }
    }
    if cur.args.is_empty() {
        if stages.is_empty() && cur.stdin.is_none() && cur.stdout.is_none() {
            return Ok(stages);
        }
        return Err("syntax error: missing command");
    }
    stages.push(cur);
    Ok(stages)
}
