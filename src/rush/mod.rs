//! rush - the "Rust shell" script interpreter (bash-like subset).
//!
//! Scripts are `.rsh` files whose first line is `#!/bin/rsh` (or `#!/bin/rush`).
//!
//! Supported: comments, variables, `$1..$9 $# $@ $* $?`, `${V:-d}`, `${#V}`,
//! `$(cmd)`, `$((expr))`, pipes/redirections, `;` `&&` `||` `!`,
//! `if/elif/else/fi`, `while/until ... do ... done`, `for x in ...; do ... done`,
//! functions (`name() { ... }`), `break continue return exit local shift read
//! test/[ printf source`.  Not supported: `case`, here-documents, arrays,
//! redirection on compound commands, multi-line quoted strings.
//!
//! Design decision: a script is first flattened into a list of *statements*
//! where every keyword (`if`, `then`, `do`, `done`, `{`, ...) is a statement of
//! its own, and `analyze` pairs each opener with its terminator once. Execution
//! then walks that list with plain recursion: no tokenising of control flow at
//! run time, and break/continue/return are simple "flow" flags on the shell
//! that make every block return early.

pub mod arith;

use crate::drivers::console;
use crate::process;
use crate::shell::{self, Flow, Shell};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const FUNC_WORD: &str = "\x01func";
const MAX_CALL_DEPTH: usize = 40;

struct Ctx {
    stmts: Vec<String>,
    /// For every opener (`if`, `while`, `until`, `for`, `{`): index of its terminator.
    end: Vec<usize>,
}

/// Splits `s` into its first whitespace-delimited word and the trimmed rest.
fn firstWord(s: &str) -> (&str, &str) {
    let t = s.trim_start();
    match t.find(char::is_whitespace) {
        Some(p) => (&t[..p], t[p..].trim_start()),
        None => (t, ""),
    }
}

fn isName(w: &str) -> bool {
    !w.is_empty()
        && !w.starts_with(|c: char| c.is_ascii_digit())
        && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Removes a `# comment` (a `#` at the start of a word, outside quotes).
fn stripComment(line: &str) -> String {
    let mut out = String::new();
    let mut quote: Option<char> = None;
    let mut prev = ' ';
    for c in line.chars() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
                out.push(c);
            }
            None => {
                if c == '#' && prev.is_whitespace() {
                    break;
                }
                if c == '\'' || c == '"' {
                    quote = Some(c);
                }
                out.push(c);
            }
        }
        prev = c;
    }
    out
}

/// Makes every keyword a statement of its own and function headers explicit.
fn normalize(stmts: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in stmts {
        let mut rest = s;
        loop {
            let (word, after) = {
                let (w, a) = firstWord(&rest);
                (String::from(w), String::from(a))
            };
            if matches!(word.as_str(), "then" | "else" | "do" | "{" | "if" | "elif" | "while" | "until") {
                out.push(word);
                if after.is_empty() {
                    break;
                }
                rest = after;
                continue;
            }
            if word == "function" {
                let (name, tail) = {
                    let (n, t) = firstWord(&after);
                    (String::from(n.trim_end_matches("()")), String::from(t))
                };
                let tail = match tail.strip_prefix("()") {
                    Some(t) => String::from(t.trim_start()),
                    None => tail,
                };
                out.push(format!("{} {}", FUNC_WORD, name));
                if tail.is_empty() {
                    break;
                }
                rest = tail;
                continue;
            }
            if word.len() > 2 && word.ends_with("()") {
                out.push(format!("{} {}", FUNC_WORD, &word[..word.len() - 2]));
                if after.is_empty() {
                    break;
                }
                rest = after;
                continue;
            }
            if after.starts_with("()") && isName(&word) {
                let tail = String::from(after[2..].trim_start());
                out.push(format!("{} {}", FUNC_WORD, word));
                if tail.is_empty() {
                    break;
                }
                rest = tail;
                continue;
            }
            out.push(rest);
            break;
        }
    }
    out
}

/// Turns script text into normalised statements.
fn splitScript(text: &str) -> Vec<String> {
    let mut logical: Vec<String> = Vec::new();
    let mut acc = String::new();
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if line.ends_with('\\') && !line.ends_with("\\\\") {
            acc.push_str(&line[..line.len() - 1]);
            continue;
        }
        acc.push_str(line);
        logical.push(core::mem::take(&mut acc));
    }
    if !acc.is_empty() {
        logical.push(acc);
    }
    let mut stmts = Vec::new();
    for l in logical {
        let cleaned = stripComment(&l);
        for s in shell::parser::splitStatements(&cleaned) {
            let t = s.trim();
            if !t.is_empty() {
                stmts.push(String::from(t));
            }
        }
    }
    normalize(stmts)
}

/// Pairs openers with terminators; reports unbalanced constructs.
fn makeCtx(stmts: Vec<String>) -> Result<Ctx, String> {
    let mut end = alloc::vec![usize::MAX; stmts.len()];
    let mut stack: Vec<(usize, &'static str)> = Vec::new();
    for (i, s) in stmts.iter().enumerate() {
        let (w, rest) = firstWord(s);
        match w {
            "if" => stack.push((i, "fi")),
            "while" | "until" | "for" => stack.push((i, "done")),
            "{" => stack.push((i, "}")),
            "fi" | "done" | "}" => {
                match stack.pop() {
                    Some((open, term)) if term == w => end[open] = i,
                    _ => return Err(format!("unexpected '{}'", w)),
                }
                if !rest.is_empty() {
                    return Err(format!("'{}' cannot be followed by '{}'", w, rest));
                }
            }
            _ => {}
        }
    }
    if let Some((open, term)) = stack.pop() {
        return Err(format!("missing '{}' for '{}'", term, firstWord(&stmts[open]).0));
    }
    Ok(Ctx { stmts, end })
}

fn word(ctx: &Ctx, p: usize) -> &str {
    match ctx.stmts.get(p) {
        Some(s) => firstWord(s).0,
        None => "",
    }
}

fn syntaxError(sh: &mut Shell, msg: &str) {
    println!("rush: {}: syntax error: {}", sh.scriptName, msg);
    sh.status = 2;
}

fn interrupt(sh: &mut Shell) {
    println!("^C");
    sh.flow = Flow::Exit;
    sh.status = 130;
}

/// Advances to the next statement in `stops`, jumping over whole compound commands.
fn skipUntil(ctx: &Ctx, from: usize, limit: usize, stops: &[&str]) -> usize {
    let mut p = from;
    while p < limit {
        let w = word(ctx, p);
        if stops.contains(&w) {
            return p;
        }
        if matches!(w, "if" | "while" | "until" | "for" | "{") {
            p = ctx.end[p] + 1;
        } else {
            p += 1;
        }
    }
    p
}

/// Runs statements from `start` until one of `stops` (not consumed) or `limit`.
/// Returns the index where it stopped.
fn execBlock(sh: &mut Shell, ctx: &Ctx, start: usize, limit: usize, stops: &[&str]) -> usize {
    let mut pos = start;
    while pos < limit {
        if sh.flow != Flow::None {
            return pos;
        }
        let (w, rest) = firstWord(&ctx.stmts[pos]);
        if stops.contains(&w) {
            return pos;
        }
        match w {
            "if" => pos = execIf(sh, ctx, pos),
            "while" | "until" => pos = execLoop(sh, ctx, pos),
            "for" => pos = execFor(sh, ctx, pos),
            "{" => {
                let close = ctx.end[pos];
                execBlock(sh, ctx, pos + 1, close, &[]);
                pos = close + 1;
            }
            "then" | "elif" | "else" | "fi" | "do" | "done" | "}" => {
                syntaxError(sh, &format!("unexpected '{}'", w));
                pos += 1;
            }
            FUNC_WORD => pos = defineFunction(sh, ctx, pos, rest),
            _ => {
                shell::execute(sh, &ctx.stmts[pos]);
                pos += 1;
            }
        }
    }
    pos
}

fn execIf(sh: &mut Shell, ctx: &Ctx, i: usize) -> usize {
    let end = ctx.end[i];
    let mut p = i + 1;
    let mut taken = false;
    let mut hasElse = false;
    loop {
        if taken {
            p = skipUntil(ctx, p, end, &["then"]);
            p += 1;
            p = skipUntil(ctx, p, end, &["elif", "else"]);
        } else {
            p = execBlock(sh, ctx, p, end, &["then"]);
            if sh.flow != Flow::None {
                return end + 1;
            }
            if p >= end || word(ctx, p) != "then" {
                syntaxError(sh, "missing 'then'");
                return end + 1;
            }
            let ok = sh.status == 0;
            p += 1;
            if ok {
                taken = true;
                p = execBlock(sh, ctx, p, end, &["elif", "else"]);
                if sh.flow != Flow::None {
                    return end + 1;
                }
            } else {
                p = skipUntil(ctx, p, end, &["elif", "else"]);
            }
        }
        if p >= end {
            break;
        }
        match word(ctx, p) {
            "elif" => p += 1,
            "else" => {
                hasElse = true;
                if !taken {
                    execBlock(sh, ctx, p + 1, end, &[]);
                }
                break;
            }
            _ => break,
        }
    }
    if !taken && !hasElse && sh.flow == Flow::None {
        sh.status = 0;
    }
    end + 1
}

/// Handles break/continue after a loop body. Returns true if the loop must stop.
fn loopControl(sh: &mut Shell) -> bool {
    match sh.flow {
        Flow::None => false,
        Flow::Break(n) => {
            sh.flow = if n <= 1 { Flow::None } else { Flow::Break(n - 1) };
            true
        }
        Flow::Continue(n) => {
            if n <= 1 {
                sh.flow = Flow::None;
                false
            } else {
                sh.flow = Flow::Continue(n - 1);
                true
            }
        }
        Flow::Return | Flow::Exit => true,
    }
}

fn execLoop(sh: &mut Shell, ctx: &Ctx, i: usize) -> usize {
    let end = ctx.end[i];
    let until = word(ctx, i) == "until";
    let mut last = 0;
    sh.loopDepth += 1;
    loop {
        if console::interrupted() {
            interrupt(sh);
            break;
        }
        let p = execBlock(sh, ctx, i + 1, end, &["do"]);
        if sh.flow != Flow::None {
            break;
        }
        if p >= end || word(ctx, p) != "do" {
            syntaxError(sh, "missing 'do'");
            break;
        }
        if (sh.status == 0) == until {
            break; // condition no longer holds
        }
        execBlock(sh, ctx, p + 1, end, &[]);
        last = sh.status;
        if loopControl(sh) {
            break;
        }
        process::yieldNow();
    }
    sh.loopDepth -= 1;
    if sh.flow == Flow::None {
        sh.status = last;
    }
    end + 1
}

fn execFor(sh: &mut Shell, ctx: &Ctx, i: usize) -> usize {
    let end = ctx.end[i];
    let (_, header) = firstWord(&ctx.stmts[i]);
    let (var, after) = firstWord(header);
    if !isName(var) {
        syntaxError(sh, "invalid loop variable");
        return end + 1;
    }
    let (kw, list) = firstWord(after);
    let items: Vec<String> = if kw == "in" {
        match shell::parser::tokenize(list, sh) {
            Ok(toks) => toks
                .into_iter()
                .filter_map(|t| match t {
                    shell::parser::Tok::Word(w) => Some(w),
                    _ => None,
                })
                .collect(),
            Err(e) => {
                syntaxError(sh, e);
                return end + 1;
            }
        }
    } else {
        sh.params.clone()
    };
    if word(ctx, i + 1) != "do" {
        syntaxError(sh, "missing 'do'");
        return end + 1;
    }
    let var = String::from(var);
    let mut last = 0;
    sh.loopDepth += 1;
    for item in items {
        if console::interrupted() {
            interrupt(sh);
            break;
        }
        sh.setVar(&var, &item);
        execBlock(sh, ctx, i + 2, end, &[]);
        last = sh.status;
        if loopControl(sh) {
            break;
        }
        process::yieldNow();
    }
    sh.loopDepth -= 1;
    if sh.flow == Flow::None {
        sh.status = last;
    }
    end + 1
}

fn defineFunction(sh: &mut Shell, ctx: &Ctx, pos: usize, name: &str) -> usize {
    if !isName(name) || word(ctx, pos + 1) != "{" {
        syntaxError(sh, "malformed function definition");
        return pos + 1;
    }
    let open = pos + 1;
    let close = ctx.end[open];
    let body: Vec<String> = ctx.stmts[open + 1..close].to_vec();
    match sh.functions.iter_mut().find(|(n, _)| n == name) {
        Some(entry) => entry.1 = body,
        None => sh.functions.push((String::from(name), body)),
    }
    sh.status = 0;
    close + 1
}

/// Calls a shell function with positional parameters `args`.
pub fn callFunction(sh: &mut Shell, body: &[String], args: &[String]) -> i32 {
    if sh.callDepth >= MAX_CALL_DEPTH {
        println!("rush: maximum function nesting exceeded");
        return 1;
    }
    let ctx = match makeCtx(body.to_vec()) {
        Ok(c) => c,
        Err(e) => {
            syntaxError(sh, &e);
            return 2;
        }
    };
    let savedParams = core::mem::replace(&mut sh.params, args.to_vec());
    sh.callDepth += 1;
    sh.locals.push(Vec::new());
    let limit = ctx.stmts.len();
    execBlock(sh, &ctx, 0, limit, &[]);
    if sh.flow == Flow::Return {
        sh.flow = Flow::None;
    }
    sh.callDepth -= 1;
    if let Some(frame) = sh.locals.pop() {
        for (name, old) in frame.into_iter().rev() {
            match old {
                Some(v) => sh.setVar(&name, &v),
                None => sh.unsetVar(&name),
            }
        }
    }
    sh.params = savedParams;
    sh.status
}

/// Runs a block of shell text (a typed line or a whole script) in the current context.
pub fn runText(sh: &mut Shell, text: &str) -> i32 {
    let ctx = match makeCtx(splitScript(text)) {
        Ok(c) => c,
        Err(e) => {
            println!("rush: syntax error: {}", e);
            sh.status = 2;
            return 2;
        }
    };
    let limit = ctx.stmts.len();
    execBlock(sh, &ctx, 0, limit, &[]);
    sh.status
}

/// Runs a script with its own `$0` and positional parameters; `exit` and
/// `return` end only this script.
pub fn runScript(sh: &mut Shell, text: &str, name: &str, args: &[String]) -> i32 {
    let savedParams = core::mem::replace(&mut sh.params, args.to_vec());
    let savedName = core::mem::replace(&mut sh.scriptName, String::from(name));
    sh.scriptDepth += 1;
    let code = runText(sh, text);
    if matches!(sh.flow, Flow::Exit | Flow::Return) {
        sh.flow = Flow::None;
    }
    sh.scriptDepth -= 1;
    sh.params = savedParams;
    sh.scriptName = savedName;
    code
}
