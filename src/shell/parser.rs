//! Shell line parsing: statements (`;`), pipelines (`|`), redirections
//! (`<`, `>`, `>>`), quoting (' and "), `$VAR`, `${VAR}`, `$?`.
//! Variable expansion happens per statement just before it runs, so
//! `X=1; echo $X` behaves as in ash.

use super::Shell;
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

/// Splits a line at top-level `;` (outside quotes).
pub fn splitStatements(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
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
                } else if c == ';' {
                    out.push(core::mem::take(&mut cur));
                } else {
                    cur.push(c);
                }
            }
        }
    }
    out.push(cur);
    out
}

fn flushWord(toks: &mut Vec<Tok>, cur: &mut String, inWord: &mut bool) {
    if *inWord {
        toks.push(Tok::Word(core::mem::take(cur)));
        *inWord = false;
    }
}

/// Expands the variable reference starting at chars[i] == '$'; returns the next index.
fn expand(chars: &[char], i: usize, sh: &Shell, cur: &mut String) -> usize {
    let len = chars.len();
    let mut j = i + 1;
    if j >= len {
        cur.push('$');
        return j;
    }
    if chars[j] == '?' {
        cur.push_str(&format!("{}", sh.status));
        return j + 1;
    }
    let mut name = String::new();
    if chars[j] == '{' {
        j += 1;
        while j < len && chars[j] != '}' {
            name.push(chars[j]);
            j += 1;
        }
        if j < len {
            j += 1;
        }
    } else {
        while j < len && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
            name.push(chars[j]);
            j += 1;
        }
        if name.is_empty() {
            cur.push('$');
            return i + 1;
        }
    }
    if let Some(v) = sh.getVar(&name) {
        cur.push_str(v);
    }
    j
}

pub fn tokenize(line: &str, sh: &Shell) -> Result<Vec<Tok>, &'static str> {
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    let mut toks = Vec::new();
    let mut cur = String::new();
    let mut inWord = false;
    let mut i = 0;
    while i < len {
        let c = chars[i];
        match c {
            ' ' | '\t' => flushWord(&mut toks, &mut cur, &mut inWord),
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
                        i = expand(&chars, i, sh, &mut cur);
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
                inWord = true;
                i = expand(&chars, i, sh, &mut cur);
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
