//! In-memory filesystem (ramfs): an arena of nodes addressed by index.
//! Design decision: indices instead of pointers keep it safe Rust and make
//! deletion trivial (slots are recycled). Node 0 is always the root.

mod hostmount;
mod mount;

use crate::sync::Global;
use alloc::string::String;
use alloc::vec::Vec;

/// Default permissions for new nodes (like umask 022).
const DEFAULT_DIR_MODE: u16 = 0o755;
const DEFAULT_FILE_MODE: u16 = 0o644;

struct Node {
    /// True for nodes of a `9p` mount: content and changes go to the host folder.
    remote: bool,
    /// Size reported by the host for remote files (`data` stays empty).
    hostSize: usize,
    /// Non-zero for virtual files of a `proc` mount: the content is generated
    /// on every read (see `Fs::generate` in mount.rs) instead of stored.
    generator: u8,
    /// rwx bits for user/group/owner (0o777). Design decision: there is a
    /// single user, who owns everything, so only the *owner* bits (0o700) are
    /// enforced; group/other bits are stored and shown for compatibility.
    mode: u16,
    name: String,
    parent: usize,
    isDir: bool,
    children: Vec<usize>,
    data: Vec<u8>,
    alive: bool,
}

pub struct Fs {
    nodes: Vec<Node>,
    /// Active mounts in mount order (later entries shadow earlier ones).
    mounts: Vec<mount::Mount>,
}

static FS: Global<Fs> = Global::new(Fs { nodes: Vec::new(), mounts: Vec::new() });

/// Demo script installed as /home/demo.rsh (shows the rush features).
const DEMO_SCRIPT: &str = r#"#!/bin/rsh
# rush demo. Try:  cd /home ; ./demo.rsh Alice
name=${1:-world}

greet() {
    local who=$1
    echo "Hello, $who! (function got $# argument)"
}
greet "$name"

total=0
for word in alpha beta gamma; do
    total=$((total + 1))
    echo "$total: $word"
done

i=3
while [ $i -gt 0 ]; do
    echo "countdown $i"
    i=$((i - 1))
done

if [ -d /tmp ] && [ ! -f /tmp/nothing ]; then
    echo "/tmp exists"
else
    echo "no /tmp"
fi

lines=$(seq 5 | wc -l)
echo "seq printed $lines lines, status of last command: $?"
"#;

pub fn instance() -> &'static mut Fs {
    FS.get()
}

pub fn init() {
    let fs = instance();
    fs.nodes.push(Node {
        remote: false,
        hostSize: 0,
        generator: 0,
        mode: DEFAULT_DIR_MODE,
        name: String::new(),
        parent: 0,
        isDir: true,
        children: Vec::new(),
        data: Vec::new(),
        alive: true,
    });
    for dir in ["/bin", "/etc", "/tmp", "/home", "/proc", "/mnt"] {
        let _ = fs.makeDir(dir, 0);
    }
    let _ = fs.writeFile("/etc/hostname", 0, b"rustos\n", false);
    let osRelease = alloc::format!(
        "NAME=\"RustOS\"\nID=rustos\nVERSION_ID=\"{v}\"\nVERSION=\"{v}\"\nPRETTY_NAME=\"RustOS {v}\"\n",
        v = crate::VERSION
    );
    let _ = fs.writeFile("/etc/os-release", 0, osRelease.as_bytes(), false);
    let _ = fs.writeFile("/etc/motd", 0, b"Welcome to RustOS. Type 'help' for commands.\n", false);
    let _ = fs.writeFile(
        "/home/readme.txt",
        0,
        b"This is an in-memory filesystem.\nTry: echo hi > /tmp/a; cat /tmp/a | grep h\n",
        false,
    );
    // /bin/rush and /bin/rsh stand for the built-in script interpreter (the
    // shell maps these names to it); demo.rsh is a runnable example script.
    let _ = fs.writeFile("/bin/rush", 0, b"#!rustos-builtin rush\n", false);
    let _ = fs.writeFile("/bin/rsh", 0, b"#!rustos-builtin rush\n", false);
    let _ = fs.writeFile("/home/demo.rsh", 0, DEMO_SCRIPT.as_bytes(), false);
    for path in ["/bin/rush", "/bin/rsh", "/home/demo.rsh"] {
        if let Some(i) = fs.resolve(path, 0) {
            fs.setMode(i, 0o755);
        }
    }
    // Like a Linux init: /proc is a virtual filesystem mounted at boot.
    // /mnt is an empty directory for `mount -t tmpfs ...` experiments.
    if let Some(p) = fs.resolve("/proc", 0) {
        let _ = fs.mount("proc", "proc", p, true);
    }
}

impl Fs {
    pub fn resolve(&self, path: &str, cwd: usize) -> Option<usize> {
        let mut cur = if path.starts_with('/') { 0 } else { cwd };
        for comp in path.split('/') {
            match comp {
                "" | "." => {}
                ".." => cur = self.nodes[cur].parent,
                name => {
                    if !self.nodes[cur].isDir {
                        return None;
                    }
                    let child = *self.nodes[cur].children.iter().find(|&&c| self.nodes[c].name == name)?;
                    // Crossing a mount point lands on the mounted filesystem's root.
                    cur = self.followMount(child);
                }
            }
        }
        Some(cur)
    }

    /// Parent directory index (the root is its own parent).
    pub fn parent(&self, i: usize) -> usize {
        self.nodes[i].parent
    }

    pub fn alive(&self, i: usize) -> bool {
        i < self.nodes.len() && self.nodes[i].alive
    }

    pub fn isDir(&self, i: usize) -> bool {
        self.nodes[i].isDir
    }

    pub fn mode(&self, i: usize) -> u16 {
        self.nodes[i].mode
    }

    pub fn setMode(&mut self, i: usize, mode: u16) {
        self.nodes[i].mode = mode & 0o777;
    }

    /// chmod for users: refuses on a read-only mount.
    pub fn changeMode(&mut self, i: usize, mode: u16) -> Result<(), &'static str> {
        self.checkWritable(i)?;
        self.setMode(i, mode);
        Ok(())
    }

    /// ls -l style string, e.g. "drwxr-xr-x".
    pub fn modeString(&self, i: usize) -> String {
        let n = &self.nodes[i];
        let mut s = String::new();
        s.push(if n.isDir { 'd' } else { '-' });
        for shift in [6u16, 3, 0] {
            let bits = (n.mode >> shift) & 7;
            s.push(if bits & 4 != 0 { 'r' } else { '-' });
            s.push(if bits & 2 != 0 { 'w' } else { '-' });
            s.push(if bits & 1 != 0 { 'x' } else { '-' });
        }
        s
    }

    /// The node and everything below it (for chmod -R).
    pub fn subtree(&self, i: usize) -> Vec<usize> {
        let mut out = Vec::new();
        out.push(i);
        for &c in &self.nodes[i].children {
            out.extend(self.subtree(c));
        }
        out
    }

    pub fn name(&self, i: usize) -> &str {
        &self.nodes[i].name
    }

    pub fn size(&self, i: usize) -> usize {
        if self.nodes[i].remote && !self.nodes[i].isDir {
            return self.nodes[i].hostSize;
        }
        self.nodes[i].data.len()
    }

    /// Children of a directory; mount points show up as the mounted filesystem's root.
    pub fn list(&self, i: usize) -> Vec<usize> {
        let mut v: Vec<usize> = self.nodes[i].children.iter().map(|&c| self.followMount(c)).collect();
        v.sort_by(|a, b| self.nodes[*a].name.cmp(&self.nodes[*b].name));
        v
    }

    pub fn pathOf(&self, i: usize) -> String {
        if i == 0 {
            return String::from("/");
        }
        let mut parts: Vec<&str> = Vec::new();
        let mut cur = i;
        while cur != 0 {
            parts.push(&self.nodes[cur].name);
            cur = self.nodes[cur].parent;
        }
        let mut out = String::new();
        for p in parts.iter().rev() {
            out.push('/');
            out.push_str(p);
        }
        out
    }

    /// Splits a path into (existing parent directory index, final name).
    pub fn splitParent(&self, path: &str, cwd: usize) -> Result<(usize, String), &'static str> {
        let trimmed = path.trim_end_matches('/');
        let (parentPath, name) = match trimmed.rfind('/') {
            Some(0) => ("/", &trimmed[1..]),
            Some(p) => (&trimmed[..p], &trimmed[p + 1..]),
            None => (".", trimmed),
        };
        if name.is_empty() || name == "." || name == ".." {
            return Err("Invalid argument");
        }
        let parent = self.resolve(parentPath, cwd).ok_or("No such file or directory")?;
        if !self.nodes[parent].isDir {
            return Err("Not a directory");
        }
        Ok((parent, String::from(name)))
    }

    /// Allocates a node slot without linking it into any directory.
    fn newDetached(&mut self, parent: usize, name: String, isDir: bool, mode: u16) -> usize {
        let node = Node { remote: false, hostSize: 0, generator: 0, mode, name, parent, isDir, children: Vec::new(), data: Vec::new(), alive: true };
        match self.nodes.iter().position(|n| !n.alive) {
            Some(slot) => {
                self.nodes[slot] = node;
                slot
            }
            None => {
                self.nodes.push(node);
                self.nodes.len() - 1
            }
        }
    }

    fn addNode(&mut self, parent: usize, name: String, isDir: bool) -> usize {
        let mode = if isDir { DEFAULT_DIR_MODE } else { DEFAULT_FILE_MODE };
        let idx = self.newDetached(parent, name, isDir, mode);
        self.nodes[parent].children.push(idx);
        idx
    }

    fn findChild(&self, parent: usize, name: &str) -> Option<usize> {
        self.nodes[parent].children.iter().copied().find(|&c| self.nodes[c].name == name)
    }

    pub fn makeDir(&mut self, path: &str, cwd: usize) -> Result<usize, &'static str> {
        let (parent, name) = self.splitParent(path, cwd)?;
        if self.findChild(parent, &name).is_some() {
            return Err("File exists");
        }
        if self.nodes[parent].mode & 0o200 == 0 {
            return Err("Permission denied");
        }
        self.checkWritable(parent)?;
        self.addChild(parent, name, true)
    }

    /// Creates an empty file, or returns the existing file's index.
    pub fn makeFile(&mut self, path: &str, cwd: usize) -> Result<usize, &'static str> {
        let (parent, name) = self.splitParent(path, cwd)?;
        match self.findChild(parent, &name) {
            Some(i) if self.nodes[i].isDir => Err("Is a directory"),
            Some(i) => Ok(i),
            None => {
                if self.nodes[parent].mode & 0o200 == 0 {
                    return Err("Permission denied");
                }
                self.checkWritable(parent)?;
                self.addChild(parent, name, false)
            }
        }
    }

    pub fn writeFile(&mut self, path: &str, cwd: usize, data: &[u8], append: bool) -> Result<(), &'static str> {
        let i = self.makeFile(path, cwd)?;
        if self.nodes[i].mode & 0o200 == 0 {
            return Err("Permission denied");
        }
        self.checkWritable(i)?;
        if self.nodes[i].remote {
            return self.hostWrite(i, data, append);
        }
        if !append {
            self.nodes[i].data.clear();
        }
        self.nodes[i].data.extend_from_slice(data);
        Ok(())
    }

    pub fn readFile(&self, path: &str, cwd: usize) -> Result<Vec<u8>, &'static str> {
        let i = self.resolve(path, cwd).ok_or("No such file or directory")?;
        if self.nodes[i].isDir {
            return Err("Is a directory");
        }
        if self.nodes[i].mode & 0o400 == 0 {
            return Err("Permission denied");
        }
        if self.nodes[i].remote {
            return self.hostRead(i);
        }
        if self.nodes[i].generator != 0 {
            return Ok(self.generate(self.nodes[i].generator));
        }
        Ok(self.nodes[i].data.clone())
    }

    fn killRecursive(&mut self, i: usize) {
        let kids = core::mem::take(&mut self.nodes[i].children);
        for c in kids {
            self.killRecursive(c);
        }
        let n = &mut self.nodes[i];
        n.alive = false;
        n.name = String::new();
        n.data = Vec::new();
    }

    /// Removes a file or a whole subtree. The root cannot be removed.
    pub fn removeNode(&mut self, i: usize) -> Result<(), &'static str> {
        if i == 0 {
            return Err("Permission denied");
        }
        let parent = self.nodes[i].parent;
        if self.nodes[parent].mode & 0o200 == 0 {
            return Err("Permission denied");
        }
        self.checkWritable(parent)?;
        if self.hasMountWithin(i) {
            return Err("Device or resource busy"); // a mount point or mount root is in the way
        }
        if self.nodes[i].remote {
            self.hostRemoveTree(i)?; // host first; local children are dropped as they go
        }
        self.nodes[parent].children.retain(|&c| c != i);
        self.killRecursive(i);
        Ok(())
    }

    pub fn moveNode(&mut self, i: usize, newParent: usize, newName: String) -> Result<(), &'static str> {
        if i == 0 {
            return Err("Permission denied");
        }
        // Refuse to move a directory into itself or its own descendants.
        let mut cur = newParent;
        loop {
            if cur == i {
                return Err("Invalid argument");
            }
            if cur == 0 {
                break;
            }
            cur = self.nodes[cur].parent;
        }
        if let Some(existing) = self.findChild(newParent, &newName) {
            if existing == i {
                return Ok(());
            }
            return Err("File exists");
        }
        let oldParent = self.nodes[i].parent;
        if self.nodes[oldParent].mode & 0o200 == 0 || self.nodes[newParent].mode & 0o200 == 0 {
            return Err("Permission denied");
        }
        self.checkWritable(oldParent)?;
        self.checkWritable(newParent)?;
        if self.hasMountWithin(i) {
            return Err("Device or resource busy");
        }
        if self.nodes[i].remote || self.nodes[newParent].remote {
            self.hostRename(i, oldParent, newParent, &newName)?;
        }
        self.nodes[oldParent].children.retain(|&c| c != i);
        self.nodes[i].parent = newParent;
        self.nodes[i].name = newName;
        self.nodes[newParent].children.push(i);
        Ok(())
    }
}
