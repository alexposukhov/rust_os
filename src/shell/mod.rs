//! Interactive ash-like shell. Pipelines run stage by stage with buffered
//! stdout -> stdin hand-over (simple and deterministic on a cooperative kernel).
//! Control flow (if/while/for/functions) lives in `crate::rush`, which is used
//! both for scripts and for lines typed at the prompt.

pub mod commands;
pub mod parser;

use crate::drivers::console;
use crate::{fs, rush};
use alloc::string::String;
use alloc::vec::Vec;
use parser::Stage;

/// Pending control-flow request raised by break/continue/return/exit.
#[derive(Clone, Copy, PartialEq)]
pub enum Flow {
    None,
    Break(u32),
    Continue(u32),
    Return,
    Exit,
}

pub struct Shell {
    pub cwd: usize,
    pub env: Vec<(String, String)>,
    pub status: i32,
    /// Positional parameters ($1, $2, ...).
    pub params: Vec<String>,
    /// $0: script name.
    pub scriptName: String,
    /// Shell functions: (name, body statements).
    pub functions: Vec<(String, Vec<String>)>,
    pub flow: Flow,
    pub scriptDepth: usize,
    pub callDepth: usize,
    pub loopDepth: usize,
    /// One frame per active function call: (variable, previous value) to restore.
    pub locals: Vec<Vec<(String, Option<String>)>>,
    /// When set, command output is collected here instead of printed ($(...)).
    pub capture: Option<Vec<u8>>,
}

/// Per-command I/O: piped/redirected input and buffered output.
pub struct Io {
    pub input: Vec<u8>,
    pub hasInput: bool,
    pub out: Vec<u8>,
    /// True when this stage's output is piped or redirected (not shown directly).
    pub capture: bool,
}

impl Shell {
    pub fn new() -> Self {
        let mut sh = Shell {
            cwd: 0,
            env: Vec::new(),
            status: 0,
            params: Vec::new(),
            scriptName: String::from("sh"),
            functions: Vec::new(),
            flow: Flow::None,
            scriptDepth: 0,
            callDepth: 0,
            loopDepth: 0,
            locals: Vec::new(),
            capture: None,
        };
        sh.setVar("PATH", "/bin");
        sh.setVar("HOME", "/home");
        sh.setVar("USER", "root");
        sh
    }

    pub fn getVar(&self, name: &str) -> Option<&str> {
        self.env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn setVar(&mut self, name: &str, value: &str) {
        match self.env.iter_mut().find(|(k, _)| k == name) {
            Some(entry) => entry.1 = String::from(value),
            None => self.env.push((String::from(name), String::from(value))),
        }
    }

    pub fn unsetVar(&mut self, name: &str) {
        self.env.retain(|(k, _)| k != name);
    }

    /// Value of a variable or special parameter (`?`, `#`, `@`, `*`, `0`..`9`).
    pub fn expandVar(&self, name: &str) -> Option<String> {
        match name {
            "?" => Some(alloc::format!("{}", self.status)),
            "#" => Some(alloc::format!("{}", self.params.len())),
            "@" | "*" => Some(self.params.join(" ")),
            "0" => Some(self.scriptName.clone()),
            _ => {
                if !name.is_empty() && name.chars().all(|c| c.is_ascii_digit()) {
                    let n: usize = name.parse().ok()?;
                    return self.params.get(n.checked_sub(1)?).cloned();
                }
                self.getVar(name).map(String::from)
            }
        }
    }

    pub fn findFunction(&self, name: &str) -> Option<Vec<String>> {
        self.functions.iter().find(|(n, _)| n == name).map(|(_, b)| b.clone())
    }

    /// Runs `line` and returns what it printed (trailing newlines removed).
    pub fn captureRun(&mut self, line: &str) -> String {
        let saved = self.capture.replace(Vec::new());
        rush::runText(self, line);
        let out = core::mem::replace(&mut self.capture, saved).unwrap_or_default();
        let mut text = String::from_utf8_lossy(&out).into_owned();
        while text.ends_with('\n') {
            text.pop();
        }
        text
    }
}

pub fn parseNumber(s: &str) -> Option<usize> {
    if s.is_empty() {
        return None;
    }
    let mut n: usize = 0;
    for c in s.chars() {
        let d = c.to_digit(10)? as usize;
        n = n.checked_mul(10)?.checked_add(d)?;
    }
    Some(n)
}

pub fn readLine() -> String {
    let mut line = String::new();
    loop {
        let b = console::readByte();
        match b {
            b'\n' => {
                console::writeByte(b'\n');
                return line;
            }
            0x08 | 0x7F => {
                if line.pop().is_some() {
                    for x in b"\x08 \x08" {
                        console::writeByte(*x);
                    }
                }
            }
            0x03 => {
                println!("^C");
                return String::new();
            }
            0x0C => {
                console::clear();
                return String::new();
            }
            0x20..=0x7E => {
                line.push(b as char);
                console::writeByte(b);
            }
            _ => {}
        }
    }
}

/// Sends finished output to the active capture buffer, or to the console.
fn emitOutput(sh: &mut Shell, data: Vec<u8>) {
    match sh.capture.as_mut() {
        Some(buf) => buf.extend(data),
        None => {
            for b in data {
                console::writeByte(b);
            }
        }
    }
}

fn runPipeline(sh: &mut Shell, stages: Vec<Stage>) {
    if stages.is_empty() {
        return;
    }
    if stages.len() == 1 && stages[0].args.iter().all(|a| parser::isAssignmentWord(a)) {
        for a in &stages[0].args {
            if let Some(p) = a.find('=') {
                sh.setVar(&a[..p], &a[p + 1..]);
            }
        }
        sh.status = 0;
        return;
    }
    let count = stages.len();
    let mut data: Vec<u8> = Vec::new();
    let mut havePrevious = false;
    let mut redirected = false;
    for (idx, stage) in stages.iter().enumerate() {
        let mut io = Io {
            input: Vec::new(),
            hasInput: false,
            out: Vec::new(),
            capture: idx + 1 < count || stage.stdout.is_some(),
        };
        if let Some(path) = &stage.stdin {
            match fs::instance().readFile(path, sh.cwd) {
                Ok(d) => {
                    io.input = d;
                    io.hasInput = true;
                }
                Err(e) => {
                    println!("sh: {}: {}", path, e);
                    sh.status = 1;
                    return;
                }
            }
        } else if havePrevious {
            io.input = core::mem::take(&mut data);
            io.hasInput = true;
        }
        sh.status = commands::run(sh, &stage.args, &mut io);
        havePrevious = true;
        redirected = false;
        data = Vec::new();
        match &stage.stdout {
            Some((path, append)) => {
                if let Err(e) = fs::instance().writeFile(path, sh.cwd, &io.out, *append) {
                    println!("sh: {}: {}", path, e);
                    sh.status = 1;
                    return;
                }
                redirected = true;
            }
            None => data = io.out,
        }
    }
    if !redirected {
        emitOutput(sh, data);
    }
}

/// Runs one pipeline (optionally negated with a leading `!`).
fn runCommandText(sh: &mut Shell, text: &str) {
    let mut text = text.trim();
    if text.is_empty() {
        return;
    }
    let mut negate = false;
    if let Some(rest) = text.strip_prefix('!') {
        if rest.starts_with(char::is_whitespace) {
            negate = true;
            text = rest.trim_start();
        }
    }
    let toks = match parser::tokenize(text, sh) {
        Ok(t) => t,
        Err(e) => {
            println!("sh: {}", e);
            sh.status = 2;
            return;
        }
    };
    match parser::build(toks) {
        Ok(stages) => runPipeline(sh, stages),
        Err(e) => {
            println!("sh: {}", e);
            sh.status = 2;
            return;
        }
    }
    if negate {
        sh.status = if sh.status == 0 { 1 } else { 0 };
    }
}

/// Runs one simple line: `;` lists, `&&` / `||` lists and pipelines.
/// (Compound statements are handled by `rush`, which calls this.)
pub fn execute(sh: &mut Shell, line: &str) {
    for statement in parser::splitStatements(line) {
        for (op, text) in parser::splitAndOr(&statement) {
            if sh.flow != Flow::None {
                return;
            }
            if (op == 1 && sh.status != 0) || (op == 2 && sh.status == 0) {
                continue;
            }
            runCommandText(sh, &text);
        }
    }
}

pub fn run() -> ! {
    let mut sh = Shell::new();
    if let Ok(motd) = fs::instance().readFile("/etc/motd", 0) {
        for b in motd {
            console::writeByte(b);
        }
    }
    loop {
        print!("{} # ", fs::instance().pathOf(sh.cwd));
        let line = readLine();
        rush::runText(&mut sh, &line);
        sh.flow = Flow::None;
    }
}
