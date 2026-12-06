//! Mounting for the ramfs.
//!
//! Supported filesystem types (RustOS has no block devices yet, so everything
//! lives in RAM):
//!   * `tmpfs` / `ramfs` - a fresh, empty, writable tree.
//!   * `9p`              - a host folder shared by QEMU (virtio-9p), see hostmount.rs.
//!   * `proc`            - read-only virtual files generated on every read:
//!                         uptime, meminfo, version, mounts, tasks.
//!
//! Design decision: a mounted filesystem is a *detached root node* in the same
//! node arena. That node takes the mount point's name and parent (so `..` and
//! `pathOf` work without special cases) but is not listed in its parent's
//! children. Path lookup and directory listing jump from a mount point to the
//! root mounted on it (`followMount`), which hides whatever was in the
//! directory before - exactly like a real mount. Mounts can be stacked;
//! unmounting the top one reveals the one below.

use super::Fs;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub(super) struct Mount {
    /// The directory the filesystem is mounted on (as seen before mounting).
    pub(super) point: usize,
    /// Root node of the mounted filesystem.
    pub(super) root: usize,
    pub(super) fstype: &'static str,
    pub(super) source: String,
    pub(super) readOnly: bool,
}

/// Files of a `proc` mount and their generator ids (see `Fs::generate`).
const PROC_FILES: [(&str, u8); 5] = [("uptime", 1), ("meminfo", 2), ("version", 3), ("mounts", 4), ("tasks", 5)];

impl Fs {
    /// If a filesystem is mounted on `cur`, returns the topmost mounted root.
    pub(super) fn followMount(&self, mut cur: usize) -> usize {
        loop {
            match self.mounts.iter().rev().find(|m| m.point == cur) {
                Some(m) => cur = m.root,
                None => return cur,
            }
        }
    }

    /// True if `x` is `anc` or lies below it.
    fn inside(&self, mut x: usize, anc: usize) -> bool {
        loop {
            if x == anc {
                return true;
            }
            if x == 0 {
                return false;
            }
            x = self.nodes[x].parent;
        }
    }

    pub fn isDescendant(&self, x: usize, anc: usize) -> bool {
        self.inside(x, anc)
    }

    /// True if `i` is the root of a mounted filesystem.
    pub fn isMountRoot(&self, i: usize) -> bool {
        self.mounts.iter().any(|m| m.root == i)
    }

    /// True if a mount root is `i` or lies below it (removing/moving `i` would break it).
    pub(super) fn hasMountWithin(&self, i: usize) -> bool {
        self.mounts.iter().any(|m| self.inside(m.root, i))
    }

    /// The nearest mount containing node `i`, if it is not on the root filesystem.
    pub(super) fn mountOf(&self, i: usize) -> Option<usize> {
        let mut cur = i;
        loop {
            if let Some(k) = self.mounts.iter().position(|m| m.root == cur) {
                return Some(k);
            }
            if cur == 0 {
                return None;
            }
            cur = self.nodes[cur].parent;
        }
    }

    pub(super) fn checkWritable(&self, i: usize) -> Result<(), &'static str> {
        match self.mountOf(i) {
            Some(k) if self.mounts[k].readOnly => Err("Read-only file system"),
            _ => Ok(()),
        }
    }

    /// Mounts a new filesystem of type `fstype` on directory `point`.
    /// Returns the root node of the new filesystem.
    pub fn mount(&mut self, fstype: &str, source: &str, point: usize, readOnly: bool) -> Result<usize, &'static str> {
        let kind: &'static str = match fstype {
            "tmpfs" => "tmpfs",
            "ramfs" => "ramfs",
            "proc" => "proc",
            "9p" => "9p",
            _ => return Err("unknown filesystem type"),
        };
        if point == 0 {
            return Err("cannot mount over the root directory");
        }
        if !self.nodes[point].isDir {
            return Err("mount point is not a directory");
        }
        if kind == "9p" {
            use crate::drivers::ninep;
            ninep::connect()?;
            match ninep::tag() {
                Some(t) if source == "9p" || source == t => {}
                _ => return Err("unknown 9p mount tag"),
            }
        }
        let parent = self.nodes[point].parent;
        let name = self.nodes[point].name.clone();
        let root = self.newDetached(parent, name, true, 0o755);
        if kind == "9p" {
            self.nodes[root].remote = true;
            if let Err(e) = self.scanHost(root) {
                self.killRecursive(root);
                return Err(e);
            }
        }
        if kind == "proc" {
            for (fileName, generator) in PROC_FILES {
                let file = self.newDetached(root, String::from(fileName), false, 0o444);
                self.nodes[file].generator = generator;
                self.nodes[root].children.push(file);
            }
            self.nodes[root].mode = 0o555;
        }
        self.mounts.push(Mount {
            point,
            root,
            fstype: kind,
            source: String::from(source),
            readOnly: readOnly || kind == "proc",
        });
        Ok(root)
    }

    /// Unmounts the filesystem whose root is `root`; its contents are discarded.
    pub fn unmount(&mut self, root: usize) -> Result<(), &'static str> {
        let k = self.mounts.iter().position(|m| m.root == root).ok_or("not mounted")?;
        let busy = self
            .mounts
            .iter()
            .enumerate()
            .any(|(j, m)| j != k && (self.inside(m.root, root) || m.point == root));
        if busy {
            return Err("target is busy");
        }
        let removed = self.mounts.remove(k);
        self.killRecursive(removed.root);
        Ok(())
    }

    /// Switches a mounted filesystem between read-only and read-write.
    pub fn setReadOnly(&mut self, root: usize, readOnly: bool) -> Result<(), &'static str> {
        let k = self.mounts.iter().position(|m| m.root == root).ok_or("not mounted")?;
        if self.mounts[k].fstype == "proc" && !readOnly {
            return Err("proc cannot be remounted read-write");
        }
        self.mounts[k].readOnly = readOnly;
        Ok(())
    }

    /// (source, mount path, type, read-only) for every mount, root filesystem first.
    pub fn mountList(&self) -> Vec<(String, String, &'static str, bool)> {
        let mut out = Vec::new();
        out.push((String::from("rootfs"), String::from("/"), "ramfs", false));
        for m in &self.mounts {
            out.push((m.source.clone(), self.pathOf(m.root), m.fstype, m.readOnly));
        }
        out
    }

    /// Content of a virtual `proc` file, computed at read time.
    pub(super) fn generate(&self, kind: u8) -> Vec<u8> {
        use crate::memory::{heap, pmm};
        let text = match kind {
            1 => {
                let t = crate::interrupts::ticks();
                let hz = crate::interrupts::TICK_HZ;
                format!("{}.{:02} 0.00\n", t / hz, (t % hz) * 100 / hz)
            }
            2 => {
                let kb = pmm::FRAME_SIZE / 1024;
                format!(
                    "MemTotal:  {:>8} kB\nMemFree:   {:>8} kB\nHeapTotal: {:>8} kB\nHeapUsed:  {:>8} kB\n",
                    pmm::totalFrames() * kb,
                    pmm::freeFrames() * kb,
                    heap::totalBytes() / 1024,
                    heap::usedBytes() / 1024
                )
            }
            3 => format!("RustOS version {}\n", crate::VERSION),
            4 => {
                let mut s = String::new();
                for (source, path, fstype, ro) in self.mountList() {
                    s.push_str(&format!("{} {} {} {} 0 0\n", source, path, fstype, if ro { "ro" } else { "rw" }));
                }
                s
            }
            5 => {
                let mut s = String::from("PID STATE    NAME\n");
                for (id, name, state) in crate::process::list() {
                    s.push_str(&format!("{:>3} {:<8} {}\n", id, state, name));
                }
                s
            }
            _ => String::new(),
        };
        text.into_bytes()
    }
}
