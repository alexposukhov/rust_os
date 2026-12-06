//! Interactive ash-like shell. Pipelines run stage by stage with buffered
//! stdout -> stdin hand-over (simple and deterministic on a cooperative kernel).

pub mod commands;
pub mod parser;

use crate::drivers::console;
use crate::fs;
use alloc::string::String;
use alloc::vec::Vec;
use parser::Stage;

pub struct Shell {
    pub cwd: usize,
    pub env: Vec<(String, String)>,
    pub status: i32,
}

/// Per-command I/O: piped/redirected input and buffered output.
pub struct Io {
    pub input: Vec<u8>,
    pub hasInput: bool,
    pub out: Vec<u8>,
}

impl Shell {
    pub fn new() -> Self {
        let mut sh = Shell { cwd: 0, env: Vec::new(), status: 0 };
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

fn readLine() -> String {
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

fn isAssignment(word: &str) -> bool {
    match word.find('=') {
        Some(p) if p > 0 => {
            let name = &word[..p];
            !name.starts_with(|c: char| c.is_ascii_digit())
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        _ => false,
    }
}

fn runPipeline(sh: &mut Shell, stages: Vec<Stage>) {
    if stages.is_empty() {
        return;
    }
    if stages.len() == 1 && stages[0].args.iter().all(|a| isAssignment(a)) {
        for a in &stages[0].args {
            if let Some(p) = a.find('=') {
                sh.setVar(&a[..p], &a[p + 1..]);
            }
        }
        sh.status = 0;
        return;
    }
    let mut data: Vec<u8> = Vec::new();
    let mut havePrevious = false;
    let mut redirected = false;
    for stage in stages.iter() {
        let mut io = Io { input: Vec::new(), hasInput: false, out: Vec::new() };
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
        for b in data {
            console::writeByte(b);
        }
    }
}

fn execute(sh: &mut Shell, line: &str) {
    for statement in parser::splitStatements(line) {
        let toks = match parser::tokenize(&statement, sh) {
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
        execute(&mut sh, &line);
    }
}
