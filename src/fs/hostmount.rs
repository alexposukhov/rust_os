//! Host folder mounts (`mount -t 9p TAG DIR`, QEMU virtio-9p).
//!
//! Design decision: the directory *structure* (names, kinds, modes, sizes) is
//! snapshotted into the arena when the share is mounted, which keeps `list`
//! and `resolve` synchronous and allocation-free. File *contents* are never
//! cached: reads fetch from the host every time, and every change (write,
//! create, mkdir, remove, rename) goes to the host first and is mirrored in the
//! arena only if the host accepted it. Changes made on the host after mounting
//! show up in file contents but new/removed names need a remount.

use super::Fs;
use crate::drivers::ninep;
use alloc::string::String;
use alloc::vec::Vec;

/// Safety limits for the mount-time scan.
const MAX_ENTRIES: usize = 4096;
const MAX_DEPTH: usize = 12;
/// Largest file `cat`/`cp`/`vi` will pull from the host (heap is 32 MiB).
const MAX_FILE: usize = 8 * 1024 * 1024;

fn borrowAll(parts: &[String]) -> Vec<&str> {
    parts.iter().map(|s| s.as_str()).collect()
}

impl Fs {
    /// Scans the host export into the (empty) mount root `root`.
    pub(super) fn scanHost(&mut self, root: usize) -> Result<(), &'static str> {
        let mut budget = MAX_ENTRIES;
        let mut comps: Vec<String> = Vec::new();
        self.scanDir(root, &mut comps, 0, &mut budget, true)?;
        if budget == 0 {
            println!("mount: 9p share truncated after {} entries", MAX_ENTRIES);
        }
        Ok(())
    }

    fn scanDir(&mut self, node: usize, comps: &mut Vec<String>, depth: usize, budget: &mut usize, top: bool) -> Result<(), &'static str> {
        let entries = match ninep::readDir(&borrowAll(comps)) {
            Ok(e) => e,
            Err(e) if top => return Err(e),
            Err(_) => return Ok(()), // unreadable subdirectory: show it empty
        };
        for (name, isDir) in entries {
            if *budget == 0 {
                break;
            }
            *budget -= 1;
            comps.push(name.clone());
            if let Ok(st) = ninep::stat(&borrowAll(comps)) {
                let child = self.newDetached(node, name, isDir, (st.mode & 0o777) as u16);
                self.nodes[child].remote = true;
                self.nodes[child].hostSize = st.size as usize;
                self.nodes[node].children.push(child);
                if isDir && depth < MAX_DEPTH {
                    let _ = self.scanDir(child, comps, depth + 1, budget, false);
                }
            }
            comps.pop();
        }
        Ok(())
    }

    /// Path of node `i` relative to the root of its 9p mount.
    fn hostPath(&self, i: usize) -> Result<Vec<String>, &'static str> {
        let k = self.mountOf(i).ok_or("Input/output error")?;
        let root = self.mounts[k].root;
        let mut parts = Vec::new();
        let mut cur = i;
        while cur != root {
            parts.push(self.nodes[cur].name.clone());
            cur = self.nodes[cur].parent;
            if parts.len() > 256 {
                return Err("File name too long");
            }
        }
        parts.reverse();
        Ok(parts)
    }

    pub(super) fn hostRead(&self, i: usize) -> Result<Vec<u8>, &'static str> {
        ninep::readFile(&borrowAll(&self.hostPath(i)?), MAX_FILE)
    }

    pub(super) fn hostWrite(&mut self, i: usize, data: &[u8], append: bool) -> Result<(), &'static str> {
        let size = ninep::writeFile(&borrowAll(&self.hostPath(i)?), data, append)?;
        self.nodes[i].hostSize = size as usize;
        Ok(())
    }

    /// Creates a child node; inside a 9p mount the host entry is created first.
    pub(super) fn addChild(&mut self, parent: usize, name: String, isDir: bool) -> Result<usize, &'static str> {
        if !self.nodes[parent].remote {
            return Ok(self.addNode(parent, name, isDir));
        }
        let dir = self.hostPath(parent)?;
        if isDir {
            ninep::makeDir(&borrowAll(&dir), &name)?;
        } else {
            ninep::createFile(&borrowAll(&dir), &name)?;
        }
        let idx = self.addNode(parent, name, isDir);
        self.nodes[idx].remote = true;
        Ok(idx)
    }

    /// Removes `i` and everything below it on the host (children first, so
    /// non-empty directories work), dropping local nodes as each one succeeds.
    pub(super) fn hostRemoveTree(&mut self, i: usize) -> Result<(), &'static str> {
        let kids = self.nodes[i].children.clone();
        for c in kids {
            self.hostRemoveTree(c)?;
            self.nodes[i].children.retain(|&x| x != c);
            self.killRecursive(c);
        }
        let mut path = self.hostPath(i)?;
        let name = path.pop().ok_or("Device or resource busy")?;
        ninep::removeEntry(&borrowAll(&path), &name, self.nodes[i].isDir)
    }

    pub(super) fn hostRename(&mut self, i: usize, oldParent: usize, newParent: usize, newName: &str) -> Result<(), &'static str> {
        let same = match (self.mountOf(oldParent), self.mountOf(newParent)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
        if !(self.nodes[oldParent].remote && self.nodes[newParent].remote && same) {
            return Err("Invalid cross-device link");
        }
        let oldDir = self.hostPath(oldParent)?;
        let newDir = self.hostPath(newParent)?;
        let oldName = self.nodes[i].name.clone();
        ninep::renameEntry(&borrowAll(&oldDir), &oldName, &borrowAll(&newDir), newName)
    }
}
