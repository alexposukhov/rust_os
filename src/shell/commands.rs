//! BusyBox-style builtin utilities, all implemented from scratch.
//! Signature: they read `io.input` when piped, append to `io.out`, and
//! report errors directly on the console (like stderr).

use super::{parseNumber, Flow, Io, Shell};
use crate::drivers::{console, port};
use crate::fs;
use crate::{commander, editor, interrupts, memory, process, rush, ui};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Dispatches one command. `args` is never empty (the parser guarantees it).
pub fn run(sh: &mut Shell, args: &[String], io: &mut Io) -> i32 {
    // Shell functions take precedence over builtins, as in bash.
    if let Some(body) = sh.findFunction(args[0].as_str()) {
        let params = args[1..].to_vec();
        return withOutput(sh, io, |sh| rush::callFunction(sh, &body, &params));
    }
    match args[0].as_str() {
        ":" => 0,
        "rush" | "rsh" | "/bin/rush" | "/bin/rsh" => cmdRush(sh, args, io),
        "test" | "[" => cmdTest(sh, args),
        "read" => cmdRead(sh, args, io),
        "shift" => cmdShift(sh, args),
        "local" => cmdLocal(sh, args),
        "unset" => {
            for a in &args[1..] {
                sh.unsetVar(a);
            }
            0
        }
        "break" | "continue" => cmdBreak(sh, args),
        "return" => cmdReturn(sh, args),
        "exit" => cmdExit(sh, args),
        "source" | "." => cmdSource(sh, args),
        "printf" => cmdPrintf(args, io),
        "help" => cmdHelp(io),
        "echo" => cmdEcho(args, io),
        "pwd" => {
            emit(io, &format!("{}\n", fs::instance().pathOf(sh.cwd)));
            0
        }
        "cd" => cmdCd(sh, args),
        "ls" => cmdLs(sh, args, io),
        "cat" => cmdCat(sh, args, io),
        "mkdir" => cmdMkdir(sh, args),
        "rmdir" => cmdRmdir(sh, args),
        "rm" => cmdRm(sh, args),
        "touch" => cmdTouch(sh, args),
        "chmod" => cmdChmod(sh, args),
        "tree" => cmdTree(sh, args, io),
        "ifconfig" => cmdIfconfig(args, io),
        "ping" => cmdPing(args),
        "curl" => cmdCurl(sh, args, io),
        "mount" => cmdMount(sh, args, io),
        "umount" => cmdUmount(sh, args),
        "cp" => cmdCp(sh, args),
        "mv" => cmdMv(sh, args),
        "head" => cmdHeadTail(sh, args, io, true),
        "tail" => cmdHeadTail(sh, args, io, false),
        "wc" => cmdWc(sh, args, io),
        "grep" => cmdGrep(sh, args, io),
        "sort" => cmdSort(sh, args, io),
        "seq" => cmdSeq(args, io),
        "ps" => cmdPs(io),
        "spawn" => cmdSpawn(args, io),
        "kill" => cmdKill(args),
        "sleep" => cmdSleep(args),
        "free" => cmdFree(io),
        "uptime" => {
            emit(io, &format!("up {} seconds\n", process::uptimeSeconds()));
            0
        }
        "uname" => {
            emit(io, &format!("RustOS rustos {} x86_64\n", crate::VERSION));
            0
        }
        "env" => {
            for (k, v) in &sh.env {
                emit(io, &format!("{}={}\n", k, v));
            }
            0
        }
        "export" => {
            for a in &args[1..] {
                if let Some(p) = a.find('=') {
                    sh.setVar(&a[..p], &a[p + 1..]);
                }
            }
            0
        }
        "clear" => {
            console::clear();
            0
        }
        "mc" | "commander" => {
            commander::run(sh.cwd);
            0
        }
        "vi" | "vim" | "edit" => {
            editor::run(sh.cwd, args.get(1).map(|s| s.as_str()));
            0
        }
        "gui" => {
            let size = match (args.get(1), args.get(2)) {
                (Some(w), Some(h)) => match (parseNumber(w), parseNumber(h)) {
                    (Some(w), Some(h)) => Some((w, h)),
                    _ => {
                        println!("gui: usage: gui [WIDTH HEIGHT]");
                        return 1;
                    }
                },
                _ => None,
            };
            ui::run(size);
            0
        }
        "true" => 0,
        "false" => 1,
        "shutdown" | "halt" | "poweroff" => {
            // `shutdown -r` behaves like reboot, as in BusyBox.
            if args[1..].iter().any(|a| a.as_str() == "-r") {
                reboot()
            } else {
                powerOff()
            }
        }
        "reboot" => reboot(),
        other => match tryExecuteFile(sh, args, io) {
            Some(code) => code,
            None => {
                println!("sh: {}: not found", other);
                127
            }
        },
    }
}

/// Powers the machine off. Tries the ACPI/PM ports of the common emulators in
/// turn; with `-no-reboot` or a plain QEMU run, the first one exits QEMU. If
/// none works (real hardware), the CPU is parked with interrupts off.
fn powerOff() -> ! {
    println!("Shutting down...");
    port::outw(0x604, 0x2000); // QEMU (i440fx/q35 ACPI PM)
    port::outw(0xB004, 0x2000); // older QEMU / Bochs
    port::outw(0x4004, 0x3400); // VirtualBox
    port::outw(0x600, 0x34); // Cloud Hypervisor / some firmwares
    println!("It is now safe to turn off the computer.");
    interrupts::halt()
}

fn reboot() -> ! {
    println!("Rebooting...");
    port::outb(0x64, 0xFE); // pulse the CPU reset line via the keyboard controller
    interrupts::halt()
}

fn emit(io: &mut Io, s: &str) {
    io.out.extend_from_slice(s.as_bytes());
}

/// Separates `-abc` style flags from operands (`--` ends flag parsing).
fn splitFlags(args: &[String]) -> (Vec<char>, Vec<String>) {
    let mut flags = Vec::new();
    let mut rest = Vec::new();
    let mut done = false;
    for a in &args[1..] {
        if !done && a.as_str() == "--" {
            done = true;
        } else if !done && a.len() > 1 && a.starts_with('-') {
            flags.extend(a[1..].chars());
        } else {
            rest.push(a.clone());
        }
    }
    (flags, rest)
}

/// Collects (name, bytes) for each file operand, or stdin when none given.
fn gather(sh: &Shell, files: &[String], io: &Io, cmd: &str) -> (Vec<(String, Vec<u8>)>, i32) {
    let mut v = Vec::new();
    let mut status = 0;
    if files.is_empty() {
        if io.hasInput {
            v.push((String::from("-"), io.input.clone()));
        }
    } else {
        for f in files {
            match fs::instance().readFile(f, sh.cwd) {
                Ok(d) => v.push((f.clone(), d)),
                Err(e) => {
                    println!("{}: {}: {}", cmd, f, e);
                    status = 1;
                }
            }
        }
    }
    (v, status)
}

fn splitLines(data: &[u8]) -> Vec<&[u8]> {
    let mut lines: Vec<&[u8]> = data.split(|&b| b == b'\n').collect();
    if let Some(last) = lines.last() {
        if last.is_empty() {
            lines.pop();
        }
    }
    lines
}

fn cmdHelp(io: &mut Io) -> i32 {
    emit(
        io,
        "Commands: help echo pwd cd ls cat mkdir rmdir rm touch chmod mount umount tree ifconfig ping curl cp mv head tail wc grep\n\
         \x20         sort seq ps spawn kill sleep free uptime uname env export clear\n\
         \x20         vi (vim) mc (commander) gui true false shutdown (halt, poweroff) reboot\n\
         Scripting: rush/rsh FILE, ./script.rsh (needs +x, .rsh and #!/bin/rsh), source, test/[ ],\n\
         \x20         read printf shift local unset break continue return exit\n\
         \x20         if/elif/else/fi  while/until/for ... do ... done  name() { ...; }  $((1+2))  $(cmd)  && || !\n\
         Syntax:   cmd1 | cmd2   cmd > file   cmd >> file   cmd < file   a; b   VAR=x   $VAR   $?\n\
         Quoting:  'literal'  \"with $VAR\"   Line editing: Backspace, Ctrl-C, Ctrl-L\n",
    );
    0
}

/// Expands \n \t \r \\ \" in `echo -e` text.
fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn cmdEcho(args: &[String], io: &mut Io) -> i32 {
    let mut start = 1;
    let mut newline = true;
    let mut escapes = false;
    while start < args.len() {
        let a = args[start].as_str();
        if a.len() > 1 && a.starts_with('-') && a[1..].chars().all(|c| matches!(c, 'n' | 'e' | 'E')) {
            for c in a[1..].chars() {
                match c {
                    'n' => newline = false,
                    'e' => escapes = true,
                    _ => escapes = false,
                }
            }
            start += 1;
        } else {
            break;
        }
    }
    let text = args[start..].join(" ");
    if escapes {
        emit(io, &unescape(&text));
    } else {
        emit(io, &text);
    }
    if newline {
        emit(io, "\n");
    }
    0
}

// ---------------------------------------------------------------------------
// Scripting builtins (used by rush scripts and the interactive prompt)
// ---------------------------------------------------------------------------

/// Runs `f`; when this stage's output is piped/redirected its output is
/// collected into `io.out`, otherwise it streams straight to the console.
fn withOutput(sh: &mut Shell, io: &mut Io, f: impl FnOnce(&mut Shell) -> i32) -> i32 {
    if !io.capture {
        return f(sh);
    }
    let saved = sh.capture.replace(Vec::new());
    let code = f(sh);
    let out = core::mem::replace(&mut sh.capture, saved).unwrap_or_default();
    io.out.extend(out);
    code
}

fn parseInt(s: &str) -> Option<i64> {
    let t = s.trim();
    let (neg, digits) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if digits.is_empty() {
        return None;
    }
    let mut n: i64 = 0;
    for c in digits.chars() {
        n = n.checked_mul(10)?.checked_add(c.to_digit(10)? as i64)?;
    }
    Some(if neg { -n } else { n })
}

fn testUnary(sh: &Shell, op: &str, s: &str) -> Result<bool, &'static str> {
    match op {
        "-z" => Ok(s.is_empty()),
        "-n" => Ok(!s.is_empty()),
        "-e" | "-f" | "-d" | "-r" | "-w" | "-x" | "-s" => {
            if s.is_empty() {
                return Ok(false);
            }
            let f = fs::instance();
            Ok(match f.resolve(s, sh.cwd) {
                None => false,
                Some(i) => match op {
                    "-e" => true,
                    "-f" => !f.isDir(i),
                    "-d" => f.isDir(i),
                    "-r" => f.mode(i) & 0o400 != 0,
                    "-w" => f.mode(i) & 0o200 != 0,
                    "-x" => f.mode(i) & 0o100 != 0,
                    _ => f.size(i) > 0,
                },
            })
        }
        _ => Err("unknown unary operator"),
    }
}

fn testBinary(l: &str, op: &str, r: &str) -> Result<bool, &'static str> {
    match op {
        "=" | "==" => Ok(l == r),
        "!=" => Ok(l != r),
        "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
            let a = parseInt(l).ok_or("integer expression expected")?;
            let b = parseInt(r).ok_or("integer expression expected")?;
            Ok(match op {
                "-eq" => a == b,
                "-ne" => a != b,
                "-lt" => a < b,
                "-le" => a <= b,
                "-gt" => a > b,
                _ => a >= b,
            })
        }
        _ => Err("unknown binary operator"),
    }
}

fn evalTest(sh: &Shell, a: &[&str]) -> Result<bool, &'static str> {
    match a.len() {
        0 => Ok(false),
        1 => Ok(!a[0].is_empty()),
        2 => {
            if a[0] == "!" {
                Ok(a[1].is_empty())
            } else {
                testUnary(sh, a[0], a[1])
            }
        }
        3 => {
            if a[0] == "!" {
                evalTest(sh, &a[1..]).map(|b| !b)
            } else {
                testBinary(a[0], a[1], a[2])
            }
        }
        _ => {
            if a[0] == "!" {
                evalTest(sh, &a[1..]).map(|b| !b)
            } else {
                Err("too many arguments")
            }
        }
    }
}

/// `test EXPR` / `[ EXPR ]`: -e -f -d -r -w -x -s -z -n, = == !=, -eq -ne -lt -le -gt -ge, `!`.
fn cmdTest(sh: &Shell, args: &[String]) -> i32 {
    let mut a: Vec<&str> = args[1..].iter().map(|s| s.as_str()).collect();
    if args[0].as_str() == "[" {
        if a.last() != Some(&"]") {
            println!("[: missing ']'");
            return 2;
        }
        a.pop();
    }
    match evalTest(sh, &a) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => {
            println!("test: {}", e);
            2
        }
    }
}

fn cmdRead(sh: &mut Shell, args: &[String], io: &mut Io) -> i32 {
    let mut i = 1;
    let mut prompt = String::new();
    if args.get(1).map(|s| s.as_str()) == Some("-p") {
        prompt = args.get(2).cloned().unwrap_or_default();
        i = 3;
    }
    let names: Vec<&str> = if i < args.len() { args[i..].iter().map(|s| s.as_str()).collect() } else { alloc::vec!["REPLY"] };
    let line = if io.hasInput {
        if io.input.is_empty() {
            return 1;
        }
        let end = io.input.iter().position(|&b| b == b'\n').unwrap_or(io.input.len());
        let text = String::from_utf8_lossy(&io.input[..end]).into_owned();
        let skip = (end + 1).min(io.input.len());
        io.input.drain(..skip);
        text
    } else {
        print!("{}", prompt);
        super::readLine()
    };
    let mut rest = line.as_str();
    for (n, name) in names.iter().enumerate() {
        if n + 1 == names.len() {
            sh.setVar(name, rest.trim());
        } else {
            let t = rest.trim_start();
            let end = t.find(char::is_whitespace).unwrap_or(t.len());
            sh.setVar(name, &t[..end]);
            rest = &t[end..];
        }
    }
    0
}

fn cmdShift(sh: &mut Shell, args: &[String]) -> i32 {
    let n = args.get(1).and_then(|a| parseNumber(a)).unwrap_or(1);
    if n > sh.params.len() {
        return 1;
    }
    sh.params.drain(..n);
    0
}

fn cmdLocal(sh: &mut Shell, args: &[String]) -> i32 {
    if sh.callDepth == 0 {
        println!("local: can only be used in a function");
        return 1;
    }
    for a in &args[1..] {
        let (name, value) = match a.find('=') {
            Some(p) => (&a[..p], Some(&a[p + 1..])),
            None => (a.as_str(), None),
        };
        let old = sh.getVar(name).map(String::from);
        if let Some(frame) = sh.locals.last_mut() {
            frame.push((String::from(name), old));
        }
        sh.setVar(name, value.unwrap_or(""));
    }
    0
}

fn cmdBreak(sh: &mut Shell, args: &[String]) -> i32 {
    if sh.loopDepth == 0 {
        println!("{}: only meaningful in a loop", args[0]);
        return 1;
    }
    let n = args.get(1).and_then(|a| parseNumber(a)).unwrap_or(1).max(1) as u32;
    sh.flow = if args[0].as_str() == "break" { Flow::Break(n) } else { Flow::Continue(n) };
    0
}

fn cmdReturn(sh: &mut Shell, args: &[String]) -> i32 {
    if sh.callDepth == 0 && sh.scriptDepth == 0 {
        println!("return: can only return from a function or script");
        return 2;
    }
    sh.flow = Flow::Return;
    args.get(1).and_then(|a| parseNumber(a)).map(|n| n as i32).unwrap_or(sh.status)
}

fn cmdExit(sh: &mut Shell, args: &[String]) -> i32 {
    if sh.scriptDepth == 0 {
        println!("exit: this is the only shell; use 'shutdown' to power off");
        return 1;
    }
    sh.flow = Flow::Exit;
    args.get(1).and_then(|a| parseNumber(a)).map(|n| n as i32).unwrap_or(sh.status)
}

fn cmdSource(sh: &mut Shell, args: &[String]) -> i32 {
    let path = match args.get(1) {
        Some(p) => p,
        None => {
            println!("source: usage: source FILE [ARGS...]");
            return 2;
        }
    };
    match fs::instance().readFile(path, sh.cwd) {
        Ok(data) => {
            let text = String::from_utf8_lossy(&data).into_owned();
            rush::runScript(sh, &text, path, &args[2..])
        }
        Err(e) => {
            println!("source: {}: {}", path, e);
            1
        }
    }
}

/// `rush SCRIPT [ARGS...]` or `rush -c 'COMMANDS' [NAME [ARGS...]]`.
fn cmdRush(sh: &mut Shell, args: &[String], io: &mut Io) -> i32 {
    if args.len() < 2 {
        println!("usage: rush SCRIPT [ARGS...]   |   rush -c 'COMMANDS' [NAME [ARGS...]]");
        return 2;
    }
    if args[1].as_str() == "-c" {
        let text = match args.get(2) {
            Some(t) => t.clone(),
            None => {
                println!("rush: -c needs an argument");
                return 2;
            }
        };
        let name = args.get(3).cloned().unwrap_or_else(|| String::from("rush"));
        let rest: Vec<String> = if args.len() > 4 { args[4..].to_vec() } else { Vec::new() };
        return withOutput(sh, io, |sh| rush::runScript(sh, &text, &name, &rest));
    }
    let path = args[1].clone();
    let data = match fs::instance().readFile(&path, sh.cwd) {
        Ok(d) => d,
        Err(e) => {
            println!("rush: {}: {}", path, e);
            return 127;
        }
    };
    let text = String::from_utf8_lossy(&data).into_owned();
    let rest = args[2..].to_vec();
    withOutput(sh, io, |sh| rush::runScript(sh, &text, &path, &rest))
}

/// Direct execution (`./x.rsh`, `x.rsh`, or a name found in $PATH): the file must be
/// executable, end in `.rsh` and start with `#!/bin/rsh` (or `#!/bin/rush`).
/// Returns None when no such file exists.
fn tryExecuteFile(sh: &mut Shell, args: &[String], io: &mut Io) -> Option<i32> {
    let name = args[0].as_str();
    let f = fs::instance();
    let mut candidates: Vec<String> = Vec::new();
    if name.contains('/') {
        candidates.push(String::from(name));
    } else {
        for dir in sh.getVar("PATH").unwrap_or("/bin").split(':') {
            candidates.push(alloc::format!("{}/{}", dir.trim_end_matches('/'), name));
        }
        if name.ends_with(".rsh") {
            candidates.push(String::from(name));
        }
    }
    let path = candidates
        .into_iter()
        .find(|c| matches!(f.resolve(c, sh.cwd), Some(i) if !f.isDir(i)))?;
    let node = f.resolve(&path, sh.cwd)?;
    if f.mode(node) & 0o100 == 0 {
        println!("sh: {}: Permission denied (chmod +x to make it executable)", name);
        return Some(126);
    }
    let data = match f.readFile(&path, sh.cwd) {
        Ok(d) => d,
        Err(e) => {
            println!("sh: {}: {}", name, e);
            return Some(126);
        }
    };
    let text = String::from_utf8_lossy(&data).into_owned();
    let first = text.lines().next().unwrap_or("").trim_end();
    let shebangOk = first == "#!/bin/rsh"
        || first == "#!/bin/rush"
        || first.starts_with("#!/bin/rsh ")
        || first.starts_with("#!/bin/rush ");
    if !path.ends_with(".rsh") || !shebangOk {
        println!("sh: {}: cannot execute: needs a .rsh extension and a '#!/bin/rsh' first line", name);
        return Some(126);
    }
    let rest = args[1..].to_vec();
    Some(withOutput(sh, io, |sh| rush::runScript(sh, &text, name, &rest)))
}

/// printf FORMAT [ARGS...]: %s %d %i %x %X %o %c %% with width/-/0 flags and
/// \n \t \r \\ escapes. The format is reused while arguments remain.
fn cmdPrintf(args: &[String], io: &mut Io) -> i32 {
    if args.len() < 2 {
        println!("printf: usage: printf FORMAT [ARGS...]");
        return 1;
    }
    let fmt: Vec<char> = args[1].chars().collect();
    let vals = &args[2..];
    let mut vi = 0;
    let mut out = String::new();
    loop {
        let startVi = vi;
        let mut i = 0;
        while i < fmt.len() {
            let c = fmt[i];
            if c == '\\' && i + 1 < fmt.len() {
                i += 1;
                match fmt[i] {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
                i += 1;
                continue;
            }
            if c != '%' || i + 1 >= fmt.len() {
                out.push(c);
                i += 1;
                continue;
            }
            i += 1;
            let mut left = false;
            let mut zero = false;
            while i < fmt.len() && (fmt[i] == '-' || fmt[i] == '0') {
                if fmt[i] == '-' {
                    left = true;
                } else {
                    zero = true;
                }
                i += 1;
            }
            let mut width = 0usize;
            while i < fmt.len() && fmt[i].is_ascii_digit() {
                width = width * 10 + fmt[i].to_digit(10).unwrap_or(0) as usize;
                i += 1;
            }
            if i >= fmt.len() {
                break;
            }
            let conv = fmt[i];
            i += 1;
            if conv == '%' {
                out.push('%');
                continue;
            }
            let arg = vals.get(vi).map(|s| s.as_str()).unwrap_or("");
            vi += 1;
            let num = parseInt(arg).unwrap_or(0);
            let text = match conv {
                's' => String::from(arg),
                'd' | 'i' => alloc::format!("{}", num),
                'x' => alloc::format!("{:x}", num),
                'X' => alloc::format!("{:X}", num),
                'o' => alloc::format!("{:o}", num),
                'c' => arg.chars().next().map(String::from).unwrap_or_default(),
                _ => String::new(),
            };
            let padLen = width.saturating_sub(text.chars().count());
            if left {
                out.push_str(&text);
                out.extend(core::iter::repeat(' ').take(padLen));
            } else {
                let padChar = if zero && conv != 's' { '0' } else { ' ' };
                out.extend(core::iter::repeat(padChar).take(padLen));
                out.push_str(&text);
            }
        }
        if vi >= vals.len() || vi == startVi {
            break;
        }
    }
    emit(io, &out);
    0
}

fn cmdCd(sh: &mut Shell, args: &[String]) -> i32 {
    let target = args.get(1).map(|s| s.as_str()).unwrap_or("/");
    let f = fs::instance();
    match f.resolve(target, sh.cwd) {
        None => {
            println!("cd: {}: No such file or directory", target);
            1
        }
        Some(i) if !f.isDir(i) => {
            println!("cd: {}: Not a directory", target);
            1
        }
        Some(i) if f.mode(i) & 0o100 == 0 => {
            println!("cd: {}: Permission denied", target);
            1
        }
        Some(i) => {
            sh.cwd = i;
            0
        }
    }
}

fn lsLine(io: &mut Io, i: usize, long: bool) {
    let f = fs::instance();
    if long {
        emit(io, &format!("{} {:>8} {}\n", f.modeString(i), f.size(i), f.name(i)));
    } else {
        emit(io, &format!("{}\n", f.name(i)));
    }
}

fn cmdLs(sh: &Shell, args: &[String], io: &mut Io) -> i32 {
    let (flags, mut paths) = splitFlags(args);
    let long = flags.contains(&'l');
    if paths.is_empty() {
        paths.push(String::from("."));
    }
    let f = fs::instance();
    let mut status = 0;
    for p in &paths {
        match f.resolve(p, sh.cwd) {
            None => {
                println!("ls: {}: No such file or directory", p);
                status = 1;
            }
            Some(i) if f.isDir(i) && f.mode(i) & 0o400 == 0 => {
                println!("ls: {}: Permission denied", p);
                status = 1;
            }
            Some(i) if f.isDir(i) => {
                for c in f.list(i) {
                    lsLine(io, c, long);
                }
            }
            Some(i) => lsLine(io, i, long),
        }
    }
    status
}

fn cmdCat(sh: &Shell, args: &[String], io: &mut Io) -> i32 {
    let (_, files) = splitFlags(args);
    let (inputs, status) = gather(sh, &files, io, "cat");
    for (_, data) in inputs {
        io.out.extend_from_slice(&data);
    }
    status
}

fn cmdMkdir(sh: &Shell, args: &[String]) -> i32 {
    let (flags, paths) = splitFlags(args);
    if paths.is_empty() {
        println!("mkdir: missing operand");
        return 1;
    }
    let parents = flags.contains(&'p');
    let f = fs::instance();
    let mut status = 0;
    for p in &paths {
        if !parents {
            if let Err(e) = f.makeDir(p, sh.cwd) {
                println!("mkdir: {}: {}", p, e);
                status = 1;
            }
            continue;
        }
        let mut acc = String::new();
        if p.starts_with('/') {
            acc.push('/');
        }
        for comp in p.split('/').filter(|c| !c.is_empty()) {
            if !acc.is_empty() && !acc.ends_with('/') {
                acc.push('/');
            }
            acc.push_str(comp);
            if f.resolve(&acc, sh.cwd).is_none() {
                if let Err(e) = f.makeDir(&acc, sh.cwd) {
                    println!("mkdir: {}: {}", acc, e);
                    status = 1;
                    break;
                }
            }
        }
    }
    status
}

fn cmdRmdir(sh: &Shell, args: &[String]) -> i32 {
    let (_, paths) = splitFlags(args);
    let f = fs::instance();
    let mut status = 0;
    for p in &paths {
        match f.resolve(p, sh.cwd) {
            None => {
                println!("rmdir: {}: No such file or directory", p);
                status = 1;
            }
            Some(i) if !f.isDir(i) => {
                println!("rmdir: {}: Not a directory", p);
                status = 1;
            }
            Some(i) if !f.list(i).is_empty() => {
                println!("rmdir: {}: Directory not empty", p);
                status = 1;
            }
            Some(i) => {
                if let Err(e) = f.removeNode(i) {
                    println!("rmdir: {}: {}", p, e);
                    status = 1;
                }
            }
        }
    }
    status
}

fn cmdRm(sh: &mut Shell, args: &[String]) -> i32 {
    let (flags, paths) = splitFlags(args);
    let recursive = flags.contains(&'r') || flags.contains(&'R');
    let force = flags.contains(&'f');
    if paths.is_empty() && !force {
        println!("rm: missing operand");
        return 1;
    }
    let f = fs::instance();
    let mut status = 0;
    for p in &paths {
        match f.resolve(p, sh.cwd) {
            None => {
                if !force {
                    println!("rm: {}: No such file or directory", p);
                    status = 1;
                }
            }
            Some(i) if f.isDir(i) && !recursive => {
                println!("rm: {}: Is a directory (use -r)", p);
                status = 1;
            }
            Some(i) => {
                if let Err(e) = f.removeNode(i) {
                    println!("rm: {}: {}", p, e);
                    status = 1;
                }
            }
        }
    }
    if !f.alive(sh.cwd) {
        sh.cwd = 0;
    }
    status
}

fn cmdTouch(sh: &Shell, args: &[String]) -> i32 {
    let (_, paths) = splitFlags(args);
    let mut status = 0;
    for p in &paths {
        if let Err(e) = fs::instance().makeFile(p, sh.cwd) {
            println!("touch: {}: {}", p, e);
            status = 1;
        }
    }
    status
}

/// Computes a new mode from a chmod spec: octal ("755", "0644") or symbolic
/// ("u+x", "go-w", "a=rx", "+x", "u=rw,g=r"). Returns None if malformed.
fn applyMode(spec: &str, old: u16, isDir: bool) -> Option<u16> {
    if spec.is_empty() {
        return None;
    }
    if spec.chars().all(|c| c.is_digit(8)) {
        if spec.len() > 4 {
            return None;
        }
        let mut value: u16 = 0;
        for c in spec.chars() {
            value = (value << 3) | c.to_digit(8)? as u16;
        }
        return Some(value & 0o777);
    }
    let mut mode = old;
    for clause in spec.split(',') {
        let chars: Vec<char> = clause.chars().collect();
        let mut i = 0;
        let (mut u, mut g, mut o) = (false, false, false);
        while i < chars.len() && matches!(chars[i], 'u' | 'g' | 'o' | 'a') {
            match chars[i] {
                'u' => u = true,
                'g' => g = true,
                'o' => o = true,
                _ => {
                    u = true;
                    g = true;
                    o = true;
                }
            }
            i += 1;
        }
        if !u && !g && !o {
            u = true;
            g = true;
            o = true; // no "who" means all
        }
        let op = *chars.get(i)?;
        if !matches!(op, '+' | '-' | '=') {
            return None;
        }
        i += 1;
        let mut perm: u16 = 0;
        for &c in &chars[i..] {
            perm |= match c {
                'r' => 4,
                'w' => 2,
                'x' => 1,
                'X' => {
                    if isDir || old & 0o111 != 0 {
                        1
                    } else {
                        0
                    }
                }
                _ => return None,
            };
        }
        let mut who: u16 = 0;
        let mut bits: u16 = 0;
        if u {
            who |= 0o700;
            bits |= perm << 6;
        }
        if g {
            who |= 0o070;
            bits |= perm << 3;
        }
        if o {
            who |= 0o007;
            bits |= perm;
        }
        mode = match op {
            '+' => mode | bits,
            '-' => mode & !bits,
            _ => (mode & !who) | bits,
        };
    }
    Some(mode & 0o777)
}

fn cmdChmod(sh: &Shell, args: &[String]) -> i32 {
    // Flags are only taken before the mode so that "-w" style symbolic modes work.
    let recursive = args.get(1).map_or(false, |a| a.as_str() == "-R");
    let rest = &args[if recursive { 2 } else { 1 }..];
    if rest.len() < 2 {
        println!("chmod: usage: chmod [-R] MODE FILE...   (e.g. 755, u+x, go-w)");
        return 1;
    }
    let spec = rest[0].as_str();
    let f = fs::instance();
    let mut status = 0;
    for path in &rest[1..] {
        let root = match f.resolve(path, sh.cwd) {
            Some(i) => i,
            None => {
                println!("chmod: {}: No such file or directory", path);
                status = 1;
                continue;
            }
        };
        let targets = if recursive { f.subtree(root) } else { alloc::vec![root] };
        for i in targets {
            match applyMode(spec, f.mode(i), f.isDir(i)) {
                Some(m) => {
                    if let Err(e) = f.changeMode(i, m) {
                        println!("chmod: {}: {}", path, e);
                        return 1;
                    }
                }
                None => {
                    println!("chmod: invalid mode: '{}'", spec);
                    return 1;
                }
            }
        }
    }
    status
}

/// `mount` lists mounts; `mount -t TYPE [-o ro,rw] SOURCE DIR` mounts a filesystem;
/// `mount -o remount,ro|rw DIR` changes a mount. Types: tmpfs, ramfs, proc.
fn cmdMount(sh: &Shell, args: &[String], io: &mut Io) -> i32 {
    let mut fstype: Option<String> = None;
    let mut readOnly: Option<bool> = None;
    let mut remount = false;
    let mut ops: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-t" => {
                match args.get(i + 1) {
                    Some(t) => fstype = Some(t.clone()),
                    None => {
                        println!("mount: -t needs a filesystem type");
                        return 1;
                    }
                }
                i += 2;
            }
            "-o" => {
                let list = match args.get(i + 1) {
                    Some(l) => l,
                    None => {
                        println!("mount: -o needs a list of options");
                        return 1;
                    }
                };
                for o in list.split(',') {
                    match o {
                        "ro" => readOnly = Some(true),
                        "rw" => readOnly = Some(false),
                        "remount" => remount = true,
                        "defaults" | "" => {}
                        other => {
                            println!("mount: unknown option '{}' (supported: ro, rw, remount)", other);
                            return 1;
                        }
                    }
                }
                i += 2;
            }
            "-r" => {
                readOnly = Some(true);
                i += 1;
            }
            "-w" => {
                readOnly = Some(false);
                i += 1;
            }
            a if a.starts_with('-') && a.len() > 1 => {
                println!("mount: unknown flag '{}'", a);
                return 1;
            }
            _ => {
                ops.push(args[i].clone());
                i += 1;
            }
        }
    }
    let f = fs::instance();
    if ops.is_empty() && !remount {
        for (source, path, ty, ro) in f.mountList() {
            if fstype.as_deref().map_or(true, |t| t == ty) {
                emit(io, &format!("{} on {} type {} ({})\n", source, path, ty, if ro { "ro" } else { "rw" }));
            }
        }
        return 0;
    }
    if remount {
        let dir = match ops.last() {
            Some(d) => d,
            None => {
                println!("mount: usage: mount -o remount,ro|rw DIR");
                return 1;
            }
        };
        return match f.resolve(dir, sh.cwd) {
            None => {
                println!("mount: {}: mount point does not exist", dir);
                1
            }
            Some(root) => match f.setReadOnly(root, readOnly.unwrap_or(false)) {
                Ok(()) => 0,
                Err(e) => {
                    println!("mount: {}: {}", dir, e);
                    1
                }
            },
        };
    }
    let ty = match fstype {
        Some(t) => t,
        None => {
            println!("mount: filesystem type required: mount -t tmpfs|ramfs|proc|9p [SOURCE] DIR");
            return 1;
        }
    };
    let (source, dir) = match ops.len() {
        1 => (ty.clone(), ops[0].clone()),
        2 => (ops[0].clone(), ops[1].clone()),
        _ => {
            println!("mount: usage: mount -t TYPE [-o ro,rw] [SOURCE] DIR");
            return 1;
        }
    };
    let point = match f.resolve(&dir, sh.cwd) {
        Some(p) => p,
        None => {
            println!("mount: {}: mount point does not exist", dir);
            return 1;
        }
    };
    match f.mount(&ty, &source, point, readOnly.unwrap_or(false)) {
        Ok(_) => 0,
        Err(e) => {
            println!("mount: {}: {}", dir, e);
            if ty == "9p" {
                if let Some(t) = crate::drivers::ninep::tag() {
                    println!("mount: this machine exports the 9p tag '{}'", t);
                }
            }
            1
        }
    }
}

/// `tree [-d] [-L LEVELS] [DIR...]` draws a directory tree with box-style ASCII branches.
fn cmdTree(sh: &Shell, args: &[String], io: &mut Io) -> i32 {
    let mut dirsOnly = false;
    let mut maxDepth = usize::MAX;
    let mut targets: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-d" => dirsOnly = true,
            "-L" => {
                match args.get(i + 1).and_then(|v| v.parse::<usize>().ok()) {
                    Some(n) if n > 0 => maxDepth = n,
                    _ => {
                        println!("tree: -L needs a positive number");
                        return 1;
                    }
                }
                i += 1;
            }
            a if a.len() > 1 && a.starts_with('-') => {
                println!("tree: unknown option '{}' (supported: -d, -L N)", a);
                return 1;
            }
            _ => targets.push(args[i].clone()),
        }
        i += 1;
    }
    if targets.is_empty() {
        targets.push(String::from("."));
    }
    let f = fs::instance();
    let (mut dirs, mut files, mut status) = (0usize, 0usize, 0);
    for t in &targets {
        match f.resolve(t, sh.cwd) {
            None => {
                emit(io, &format!("{} [error opening dir]\n", t));
                status = 1;
            }
            Some(n) => {
                emit(io, &format!("{}\n", t));
                if f.isDir(n) {
                    treeWalk(f, n, "", 1, maxDepth, dirsOnly, io, &mut dirs, &mut files);
                }
            }
        }
    }
    let summary = if dirsOnly {
        format!("\n{} directories\n", dirs)
    } else {
        format!("\n{} directories, {} files\n", dirs, files)
    };
    emit(io, &summary);
    status
}

fn treeWalk(f: &fs::Fs, node: usize, prefix: &str, depth: usize, maxDepth: usize, dirsOnly: bool, io: &mut Io, dirs: &mut usize, files: &mut usize) {
    // Unreadable directories are shown but not entered (owner r bit, like ls).
    if depth > maxDepth || f.mode(node) & 0o400 == 0 {
        return;
    }
    let kids: Vec<usize> = f.list(node).into_iter().filter(|&c| !dirsOnly || f.isDir(c)).collect();
    for (k, &c) in kids.iter().enumerate() {
        let last = k + 1 == kids.len();
        emit(io, &format!("{}{}{}\n", prefix, if last { "`-- " } else { "|-- " }, f.name(c)));
        if f.isDir(c) {
            *dirs += 1;
            let next = format!("{}{}", prefix, if last { "    " } else { "|   " });
            treeWalk(f, c, &next, depth + 1, maxDepth, dirsOnly, io, dirs, files);
        } else {
            *files += 1;
        }
    }
}

/// `ifconfig` shows the interface; `ifconfig [eth0] IP [NETMASK [GATEWAY]]` changes it.
fn cmdIfconfig(args: &[String], io: &mut Io) -> i32 {
    use crate::net;
    let mut ops: Vec<&String> = args[1..].iter().collect();
    if ops.first().map_or(false, |a| a.as_str() == "eth0") {
        ops.remove(0);
    }
    if !ops.is_empty() {
        let cur = match net::info() {
            Some(i) => i,
            None => {
                println!("ifconfig: no network interface");
                return 1;
            }
        };
        let ip = net::parseIp(ops[0]);
        let mask = ops.get(1).map_or(Some(cur.mask), |m| net::parseIp(m));
        let gw = ops.get(2).map_or(Some(cur.gateway), |g| net::parseIp(g));
        return match (ip, mask, gw) {
            (Some(ip), Some(mask), Some(gw)) => match net::configure(ip, mask, gw) {
                Ok(()) => 0,
                Err(e) => {
                    println!("ifconfig: {}", e);
                    1
                }
            },
            _ => {
                println!("ifconfig: usage: ifconfig [eth0] A.B.C.D [NETMASK [GATEWAY]]");
                1
            }
        };
    }
    match net::info() {
        Some(i) => {
            emit(
                io,
                &format!(
                    "eth0: UP\n  inet {}  netmask {}  gateway {}\n  ether {}\n",
                    net::ipString(&i.ip),
                    net::ipString(&i.mask),
                    net::ipString(&i.gateway),
                    net::macString(&i.mac)
                ),
            );
            0
        }
        None => {
            println!("ifconfig: no network interface (start QEMU with a virtio-net device, see run.sh)");
            1
        }
    }
}

/// `ping [-c COUNT] A.B.C.D` - ICMP echo; Ctrl-C stops it. Host names need DNS (not implemented).
fn cmdPing(args: &[String]) -> i32 {
    use crate::net;
    let mut count = 4u16;
    let mut target: Option<&String> = None;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "-c" {
            match args.get(i + 1).and_then(|v| v.parse::<u16>().ok()) {
                Some(n) if n > 0 => count = n,
                _ => {
                    println!("ping: -c needs a positive number");
                    return 1;
                }
            }
            i += 2;
        } else {
            target = Some(&args[i]);
            i += 1;
        }
    }
    let dst = match target.and_then(|t| net::parseIp(t)) {
        Some(d) => d,
        None => {
            println!("ping: usage: ping [-c COUNT] A.B.C.D (host names are not supported: no DNS yet)");
            return 1;
        }
    };
    println!("PING {}: 32 data bytes", net::ipString(&dst));
    let (mut sent, mut got) = (0u32, 0u32);
    for seq in 1..=count {
        if console::interrupted() {
            break;
        }
        sent += 1;
        match net::ping(dst, seq) {
            Ok(Some((ttl, ms))) => {
                got += 1;
                println!("40 bytes from {}: icmp_seq={} ttl={} time={} ms", net::ipString(&dst), seq, ttl, ms);
            }
            Ok(None) => println!("request timeout for icmp_seq={}", seq),
            Err(e) => {
                println!("ping: {}", e);
                break;
            }
        }
        if seq < count {
            let until = interrupts::ticks() + interrupts::TICK_HZ;
            while interrupts::ticks() < until && !console::interrupted() {
                interrupts::waitForInterrupt();
            }
        }
    }
    println!("{} packets transmitted, {} received", sent, got);
    if got > 0 { 0 } else { 1 }
}

/// `curl [-X METHOD] [-d DATA|@FILE] [-H "Name: value"] [-i] [-o FILE] http://host[:port]/path`
/// GET by default, POST when -d is given. https:// uses TLS 1.2 (certificates not verified).
fn cmdCurl(sh: &Shell, args: &[String], io: &mut Io) -> i32 {
    use crate::net;
    let mut method: Option<String> = None;
    let mut data: Option<String> = None;
    let mut headers: Vec<String> = Vec::new();
    let mut include = false;
    let mut outFile: Option<String> = None;
    let mut url: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        let needsValue = matches!(a, "-X" | "-d" | "--data" | "-H" | "-o");
        if needsValue && i + 1 >= args.len() {
            println!("curl: option {} needs a value", a);
            return 1;
        }
        match a {
            "-X" => method = Some(args[i + 1].to_ascii_uppercase()),
            "-d" | "--data" => data = Some(args[i + 1].clone()),
            "-H" => headers.push(args[i + 1].clone()),
            "-o" => outFile = Some(args[i + 1].clone()),
            "-i" => include = true,
            _ if a.starts_with('-') && a.len() > 1 => {
                println!("curl: unknown option '{}' (supported: -X -d -H -i -o)", a);
                return 1;
            }
            _ => url = Some(args[i].clone()),
        }
        i += if needsValue { 2 } else { 1 };
    }
    let url = match url {
        Some(u) => u,
        None => {
            println!("curl: usage: curl [-X METHOD] [-d DATA|@FILE] [-H 'Name: value'] [-i] [-o FILE] http[s]://host[:port]/path");
            return 1;
        }
    };
    let body: Vec<u8> = match &data {
        Some(d) if d.starts_with('@') => match fs::instance().readFile(&d[1..], sh.cwd) {
            Ok(b) => b,
            Err(e) => {
                println!("curl: {}: {}", &d[1..], e);
                return 1;
            }
        },
        Some(d) => d.clone().into_bytes(),
        None => Vec::new(),
    };
    let method = method.unwrap_or_else(|| String::from(if data.is_some() { "POST" } else { "GET" }));
    let resp = match net::http::request(&method, &url, &headers, &body) {
        Ok(r) => r,
        Err(e) => {
            println!("curl: {}", e);
            return 1;
        }
    };
    if include {
        io.out.extend_from_slice(resp.head.replace("\r\n", "\n").as_bytes());
        io.out.extend_from_slice(b"\n\n");
    }
    match outFile {
        Some(f) => {
            if let Err(e) = fs::instance().writeFile(&f, sh.cwd, &resp.body, false) {
                println!("curl: {}: {}", f, e);
                return 1;
            }
            println!("HTTP {}: saved {} bytes to {}", resp.status, resp.body.len(), f);
        }
        None => io.out.extend_from_slice(&resp.body),
    }
    0
}

fn cmdUmount(sh: &mut Shell, args: &[String]) -> i32 {
    let (_, dirs) = splitFlags(args);
    if dirs.is_empty() {
        println!("umount: usage: umount DIR...");
        return 1;
    }
    let f = fs::instance();
    let mut status = 0;
    for d in &dirs {
        match f.resolve(d, sh.cwd) {
            None => {
                println!("umount: {}: no such directory", d);
                status = 1;
            }
            Some(i) if !f.isMountRoot(i) => {
                println!("umount: {}: not mounted", d);
                status = 1;
            }
            Some(i) if f.isDescendant(sh.cwd, i) => {
                println!("umount: {}: target is busy (the shell is inside it)", d);
                status = 1;
            }
            Some(i) => {
                if let Err(e) = f.unmount(i) {
                    println!("umount: {}: {}", d, e);
                    status = 1;
                }
            }
        }
    }
    if !f.alive(sh.cwd) {
        sh.cwd = 0;
    }
    status
}

fn baseName(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

fn cmdCp(sh: &Shell, args: &[String]) -> i32 {
    let (_, ops) = splitFlags(args);
    if ops.len() != 2 {
        println!("cp: usage: cp SRC DST");
        return 1;
    }
    let f = fs::instance();
    let data = match f.readFile(&ops[0], sh.cwd) {
        Ok(d) => d,
        Err(e) => {
            println!("cp: {}: {}", ops[0], e);
            return 1;
        }
    };
    let dst = match f.resolve(&ops[1], sh.cwd) {
        Some(i) if f.isDir(i) => format!("{}/{}", f.pathOf(i).trim_end_matches('/'), baseName(&ops[0])),
        _ => ops[1].clone(),
    };
    match f.writeFile(&dst, sh.cwd, &data, false) {
        Ok(()) => 0,
        Err(e) => {
            println!("cp: {}: {}", dst, e);
            1
        }
    }
}

fn cmdMv(sh: &Shell, args: &[String]) -> i32 {
    let (_, ops) = splitFlags(args);
    if ops.len() != 2 {
        println!("mv: usage: mv SRC DST");
        return 1;
    }
    let f = fs::instance();
    let src = match f.resolve(&ops[0], sh.cwd) {
        Some(i) => i,
        None => {
            println!("mv: {}: No such file or directory", ops[0]);
            return 1;
        }
    };
    let target = match f.resolve(&ops[1], sh.cwd) {
        Some(d) if f.isDir(d) => Ok((d, String::from(f.name(src)))),
        _ => f.splitParent(&ops[1], sh.cwd),
    };
    let result = match target {
        Ok((parent, name)) => f.moveNode(src, parent, name),
        Err(e) => Err(e),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            println!("mv: {}", e);
            1
        }
    }
}

fn cmdHeadTail(sh: &Shell, args: &[String], io: &mut Io, head: bool) -> i32 {
    let mut count = 10;
    let mut files = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-n" && i + 1 < args.len() {
            count = parseNumber(&args[i + 1]).unwrap_or(10);
            i += 2;
            continue;
        }
        match a.strip_prefix('-').and_then(parseNumber) {
            Some(n) => count = n,
            None => files.push(args[i].clone()),
        }
        i += 1;
    }
    let (inputs, status) = gather(sh, &files, io, if head { "head" } else { "tail" });
    for (_, data) in &inputs {
        let lines = splitLines(data);
        let slice = if head {
            &lines[..count.min(lines.len())]
        } else {
            &lines[lines.len().saturating_sub(count)..]
        };
        for l in slice {
            io.out.extend_from_slice(l);
            io.out.push(b'\n');
        }
    }
    status
}

fn cmdWc(sh: &Shell, args: &[String], io: &mut Io) -> i32 {
    let (flags, files) = splitFlags(args);
    let all = !flags.contains(&'l') && !flags.contains(&'w') && !flags.contains(&'c');
    let (inputs, status) = gather(sh, &files, io, "wc");
    for (name, data) in &inputs {
        let lines = data.iter().filter(|&&b| b == b'\n').count();
        let words = data.split(|b| b.is_ascii_whitespace()).filter(|w| !w.is_empty()).count();
        let mut line = String::new();
        if all || flags.contains(&'l') {
            line.push_str(&format!("{:>7} ", lines));
        }
        if all || flags.contains(&'w') {
            line.push_str(&format!("{:>7} ", words));
        }
        if all || flags.contains(&'c') {
            line.push_str(&format!("{:>7} ", data.len()));
        }
        if name.as_str() != "-" {
            line.push_str(name);
        }
        emit(io, line.trim_end());
        emit(io, "\n");
    }
    status
}

fn lowerBytes(s: &[u8]) -> Vec<u8> {
    s.iter().map(|b| b.to_ascii_lowercase()).collect()
}

fn containsBytes(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

fn cmdGrep(sh: &Shell, args: &[String], io: &mut Io) -> i32 {
    let (flags, ops) = splitFlags(args);
    if ops.is_empty() {
        println!("grep: usage: grep [-ivc] PATTERN [FILE...]");
        return 2;
    }
    let ignoreCase = flags.contains(&'i');
    let invert = flags.contains(&'v');
    let countOnly = flags.contains(&'c');
    let pattern = if ignoreCase { lowerBytes(ops[0].as_bytes()) } else { ops[0].as_bytes().to_vec() };
    let files: Vec<String> = ops[1..].to_vec();
    let (inputs, mut status) = gather(sh, &files, io, "grep");
    let prefix = files.len() > 1;
    let mut matched = 0usize;
    for (name, data) in &inputs {
        let mut count = 0usize;
        for line in splitLines(data) {
            let hay = if ignoreCase { lowerBytes(line) } else { line.to_vec() };
            if containsBytes(&hay, &pattern) != invert {
                count += 1;
                if !countOnly {
                    if prefix {
                        emit(io, &format!("{}:", name));
                    }
                    io.out.extend_from_slice(line);
                    io.out.push(b'\n');
                }
            }
        }
        if countOnly {
            emit(io, &format!("{}\n", count));
        }
        matched += count;
    }
    if status == 0 && matched == 0 {
        status = 1;
    }
    status
}

fn cmdSort(sh: &Shell, args: &[String], io: &mut Io) -> i32 {
    let (flags, files) = splitFlags(args);
    let (inputs, status) = gather(sh, &files, io, "sort");
    let mut all: Vec<Vec<u8>> = Vec::new();
    for (_, data) in &inputs {
        for l in splitLines(data) {
            all.push(l.to_vec());
        }
    }
    all.sort();
    if flags.contains(&'r') {
        all.reverse();
    }
    for l in all {
        io.out.extend_from_slice(&l);
        io.out.push(b'\n');
    }
    status
}

fn cmdSeq(args: &[String], io: &mut Io) -> i32 {
    let nums: Vec<usize> = args[1..].iter().filter_map(|a| parseNumber(a)).collect();
    let (from, to) = match nums.as_slice() {
        [n] => (1, *n),
        [a, b] => (*a, *b),
        _ => {
            println!("seq: usage: seq LAST | seq FIRST LAST");
            return 1;
        }
    };
    for i in from..=to {
        emit(io, &format!("{}\n", i));
    }
    0
}

fn cmdPs(io: &mut Io) -> i32 {
    emit(io, "  PID STATE    NAME\n");
    for (id, name, state) in process::list() {
        emit(io, &format!("{:>5} {:<8} {}\n", id, state, name));
    }
    0
}

fn workerTask(count: usize) {
    for i in 0..count {
        process::sleepTicks(interrupts::TICK_HZ);
        println!("[worker] tick {}/{}", i + 1, count);
    }
}

fn cmdSpawn(args: &[String], io: &mut Io) -> i32 {
    let count = args.get(1).and_then(|a| parseNumber(a)).unwrap_or(5);
    let id = process::spawn("worker", workerTask, count);
    emit(io, &format!("spawned worker pid {} ({} ticks)\n", id, count));
    0
}

fn cmdKill(args: &[String]) -> i32 {
    match args.get(1).and_then(|a| parseNumber(a)) {
        Some(id) if process::kill(id) => 0,
        Some(id) => {
            println!("kill: ({}) - cannot kill (no such task, shell, or self)", id);
            1
        }
        None => {
            println!("kill: usage: kill PID");
            1
        }
    }
}

fn cmdSleep(args: &[String]) -> i32 {
    match args.get(1).and_then(|a| parseNumber(a)) {
        Some(s) => {
            process::sleepTicks(s as u64 * interrupts::TICK_HZ);
            0
        }
        None => {
            println!("sleep: usage: sleep SECONDS");
            1
        }
    }
}

fn cmdFree(io: &mut Io) -> i32 {
    let frame = memory::pmm::FRAME_SIZE;
    let total = memory::pmm::totalFrames() * frame / 1024;
    let free = memory::pmm::freeFrames() * frame / 1024;
    emit(
        io,
        &format!(
            "Physical KiB: total {} used {} free {}\nHeap     KiB: total {} used {}\n",
            total,
            total - free,
            free,
            memory::heap::totalBytes() / 1024,
            memory::heap::usedBytes() / 1024
        ),
    );
    0
}
