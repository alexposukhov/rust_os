//! BusyBox-style builtin utilities, all implemented from scratch.
//! Signature: they read `io.input` when piped, append to `io.out`, and
//! report errors directly on the console (like stderr).

use super::{parseNumber, Io, Shell};
use crate::drivers::{console, port};
use crate::fs;
use crate::{editor, interrupts, memory, process, ui};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Dispatches one command. `args` is never empty (the parser guarantees it).
pub fn run(sh: &mut Shell, args: &[String], io: &mut Io) -> i32 {
    match args[0].as_str() {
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
            emit(io, "RustOS rustos 0.1.0 x86_64\n");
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
        "exit" => {
            println!("exit: this is the only shell; use 'shutdown' to power off");
            1
        }
        "shutdown" | "halt" | "poweroff" => {
            // `shutdown -r` behaves like reboot, as in BusyBox.
            if args[1..].iter().any(|a| a.as_str() == "-r") {
                reboot()
            } else {
                powerOff()
            }
        }
        "reboot" => reboot(),
        other => {
            println!("sh: {}: not found", other);
            127
        }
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
        "Commands: help echo pwd cd ls cat mkdir rmdir rm touch chmod cp mv head tail wc grep\n\
         \x20         sort seq ps spawn kill sleep free uptime uname env export clear\n\
         \x20         vi (vim) gui true false shutdown (halt, poweroff) reboot\n\
         Syntax:   cmd1 | cmd2   cmd > file   cmd >> file   cmd < file   a; b   VAR=x   $VAR   $?\n\
         Quoting:  'literal'  \"with $VAR\"   Line editing: Backspace, Ctrl-C, Ctrl-L\n",
    );
    0
}

fn cmdEcho(args: &[String], io: &mut Io) -> i32 {
    let mut start = 1;
    let mut newline = true;
    if args.len() > 1 && args[1].as_str() == "-n" {
        newline = false;
        start = 2;
    }
    emit(io, &args[start..].join(" "));
    if newline {
        emit(io, "\n");
    }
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
                Some(m) => f.setMode(i, m),
                None => {
                    println!("chmod: invalid mode: '{}'", spec);
                    return 1;
                }
            }
        }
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
