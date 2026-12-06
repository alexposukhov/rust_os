//! 9P2000.L client over virtio (one device, one outstanding request).
//! Only what a mounted host folder needs: walk, getattr, readdir, read, write,
//! create, mkdir, unlink, rename. Paths are passed as component lists
//! relative to the exported directory; every call walks from the root fid and
//! clunks the fids it created, so no fid outlives a call (except the root).

use super::virtio;
use crate::sync::Global;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

const PROTO: &str = "9p protocol error";
const VIRTIO_9P_DEVICE: u16 = 0x1009;
const NOFID: u32 = 0xFFFF_FFFF;
const NOTAG: u16 = 0xFFFF;
const TAG: u16 = 1;
const ROOT_FID: u32 = 1;
const WANT_MSIZE: u32 = 32768;
const CHUNK_MAX: usize = 16384;
const MAX_WALK: usize = 16;

const T_LOPEN: u8 = 12;
const T_LCREATE: u8 = 14;
const T_GETATTR: u8 = 24;
const T_READDIR: u8 = 40;
const T_MKDIR: u8 = 72;
const T_RENAMEAT: u8 = 74;
const T_UNLINKAT: u8 = 76;
const T_VERSION: u8 = 100;
const T_ATTACH: u8 = 104;
const T_WALK: u8 = 110;
const T_READ: u8 = 116;
const T_WRITE: u8 = 118;
const T_CLUNK: u8 = 120;
const R_LERROR: u8 = 7;

/// Linux open flags used by Tlopen/Tlcreate.
const O_WRONLY: u32 = 1;
const O_RDWR: u32 = 2;
const O_CREAT: u32 = 0x40;
const O_EXCL: u32 = 0x80;
const O_TRUNC: u32 = 0x200;
const AT_REMOVEDIR: u32 = 0x200;

pub struct Stat {
    pub mode: u32,
    pub size: u64,
}

struct Client {
    dev: virtio::Device,
    tag: String,
    msize: usize,
    nextFid: u32,
    inBuf: Vec<u8>,
}

static CLIENT: Global<Option<Client>> = Global::new(None);

/// Message builder: size[4] type[1] tag[2] body (little endian).
struct Msg {
    buf: Vec<u8>,
}

impl Msg {
    fn new(kind: u8, tag: u16) -> Msg {
        let mut buf = Vec::new();
        buf.extend_from_slice(&[0, 0, 0, 0]);
        buf.push(kind);
        buf.extend_from_slice(&tag.to_le_bytes());
        Msg { buf }
    }
    fn putShort(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn putInt(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn putLong(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn putStr(&mut self, s: &str) {
        self.putShort(s.len() as u16);
        self.buf.extend_from_slice(s.as_bytes());
    }
    fn putBytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }
    fn finish(mut self) -> Vec<u8> {
        let n = self.buf.len() as u32;
        self.buf[0..4].copy_from_slice(&n.to_le_bytes());
        self.buf
    }
}

/// Bounds-checked reader for reply bodies.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data, pos: 0 }
    }
    fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        if n > self.remaining() {
            return Err(PROTO);
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn getByte(&mut self) -> Result<u8, &'static str> {
        Ok(self.take(1)?[0])
    }
    fn getShort(&mut self) -> Result<u16, &'static str> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn getInt(&mut self) -> Result<u32, &'static str> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn getLong(&mut self) -> Result<u64, &'static str> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }
    fn getStr(&mut self) -> Result<String, &'static str> {
        let n = self.getShort()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
}

fn errnoText(code: u32) -> &'static str {
    match code {
        1 => "Operation not permitted",
        2 => "No such file or directory",
        5 => "Input/output error",
        13 => "Permission denied",
        17 => "File exists",
        18 => "Invalid cross-device link",
        20 => "Not a directory",
        21 => "Is a directory",
        22 => "Invalid argument",
        28 => "No space left on device",
        30 => "Read-only file system",
        36 => "File name too long",
        39 => "Directory not empty",
        _ => "Host filesystem error",
    }
}

impl Client {
    fn chunk(&self) -> usize {
        (self.msize - 32).min(CHUNK_MAX)
    }

    /// Sends a request and returns the reply body (after size/type/tag).
    fn call(&mut self, msg: Msg, expect: u8) -> Result<Vec<u8>, &'static str> {
        let out = msg.finish();
        if out.len() > self.msize {
            return Err("File name too long");
        }
        self.dev.request(&out, &mut self.inBuf)?;
        let size = u32::from_le_bytes([self.inBuf[0], self.inBuf[1], self.inBuf[2], self.inBuf[3]]) as usize;
        if size < 7 || size > self.inBuf.len() {
            return Err(PROTO);
        }
        let kind = self.inBuf[4];
        if kind == R_LERROR {
            let mut r = Reader::new(&self.inBuf[7..size]);
            return Err(errnoText(r.getInt()?));
        }
        if kind != expect {
            return Err(PROTO);
        }
        Ok(self.inBuf[7..size].to_vec())
    }

    fn newFid(&mut self) -> u32 {
        self.nextFid = self.nextFid.wrapping_add(1);
        if self.nextFid < 2 || self.nextFid == NOFID {
            self.nextFid = 2;
        }
        self.nextFid
    }

    fn clunk(&mut self, fid: u32) {
        let mut m = Msg::new(T_CLUNK, TAG);
        m.putInt(fid);
        let _ = self.call(m, T_CLUNK + 1);
    }

    /// Walks `comps` from the root; returns a new fid the caller must clunk.
    fn walk(&mut self, comps: &[&str]) -> Result<u32, &'static str> {
        let newFid = self.newFid();
        let mut from = ROOT_FID;
        let mut idx = 0;
        loop {
            let end = (idx + MAX_WALK).min(comps.len());
            let chunk = &comps[idx..end];
            let mut m = Msg::new(T_WALK, TAG);
            m.putInt(from);
            m.putInt(newFid);
            m.putShort(chunk.len() as u16);
            for name in chunk {
                m.putStr(name);
            }
            let body = match self.call(m, T_WALK + 1) {
                Ok(b) => b,
                Err(e) => {
                    if idx > 0 {
                        self.clunk(newFid);
                    }
                    return Err(e);
                }
            };
            let walked = Reader::new(&body).getShort()? as usize;
            if walked < chunk.len() {
                if idx > 0 {
                    self.clunk(newFid);
                }
                return Err("No such file or directory");
            }
            from = newFid;
            idx = end;
            if end >= comps.len() {
                return Ok(newFid);
            }
        }
    }

    fn lopen(&mut self, fid: u32, flags: u32) -> Result<(), &'static str> {
        let mut m = Msg::new(T_LOPEN, TAG);
        m.putInt(fid);
        m.putInt(flags);
        self.call(m, T_LOPEN + 1).map(|_| ())
    }

    fn getAttr(&mut self, fid: u32) -> Result<Stat, &'static str> {
        let mut m = Msg::new(T_GETATTR, TAG);
        m.putInt(fid);
        m.putLong(0x7FF); // P9_GETATTR_BASIC
        let body = self.call(m, T_GETATTR + 1)?;
        let mut r = Reader::new(&body);
        r.take(8 + 13)?; // valid mask + qid
        let mode = r.getInt()?;
        r.take(4 + 4 + 8 + 8)?; // uid gid nlink rdev
        let size = r.getLong()?;
        Ok(Stat { mode, size })
    }

    fn readAll(&mut self, fid: u32, max: usize) -> Result<Vec<u8>, &'static str> {
        self.lopen(fid, 0)?;
        let chunk = self.chunk();
        let mut out: Vec<u8> = Vec::new();
        loop {
            let mut m = Msg::new(T_READ, TAG);
            m.putInt(fid);
            m.putLong(out.len() as u64);
            m.putInt(chunk as u32);
            let body = self.call(m, T_READ + 1)?;
            let mut r = Reader::new(&body);
            let n = r.getInt()? as usize;
            if n == 0 {
                return Ok(out);
            }
            out.extend_from_slice(r.take(n)?);
            if out.len() > max {
                return Err("File too large");
            }
        }
    }

    fn writeAll(&mut self, fid: u32, data: &[u8], append: bool) -> Result<u64, &'static str> {
        self.lopen(fid, if append { O_WRONLY } else { O_WRONLY | O_TRUNC })?;
        let mut offset = if append { self.getAttr(fid)?.size } else { 0 };
        let chunk = self.chunk();
        for piece in data.chunks(chunk) {
            let mut m = Msg::new(T_WRITE, TAG);
            m.putInt(fid);
            m.putLong(offset);
            m.putInt(piece.len() as u32);
            m.putBytes(piece);
            let body = self.call(m, T_WRITE + 1)?;
            if Reader::new(&body).getInt()? as usize != piece.len() {
                return Err("Input/output error");
            }
            offset += piece.len() as u64;
        }
        Ok(offset)
    }

    fn listDir(&mut self, fid: u32) -> Result<Vec<(String, bool)>, &'static str> {
        self.lopen(fid, 0)?;
        let chunk = self.chunk();
        let mut offset = 0u64;
        let mut out = Vec::new();
        loop {
            let mut m = Msg::new(T_READDIR, TAG);
            m.putInt(fid);
            m.putLong(offset);
            m.putInt(chunk as u32);
            let body = self.call(m, T_READDIR + 1)?;
            let mut r = Reader::new(&body);
            let count = r.getInt()? as usize;
            if count == 0 {
                return Ok(out);
            }
            let mut entries = Reader::new(r.take(count)?);
            while entries.remaining() > 0 {
                let qidType = entries.take(13)?[0]; // qid: type[1] version[4] path[8]
                offset = entries.getLong()?;
                let _dirent = entries.getByte()?;
                let name = entries.getStr()?;
                if name == "." || name == ".." {
                    continue;
                }
                // Only regular files (0x00) and directories (0x80); symlinks and
                // special files are skipped on purpose (they could escape the share).
                match qidType {
                    0x80 => out.push((name, true)),
                    0x00 => out.push((name, false)),
                    _ => {}
                }
            }
        }
    }
}

fn client() -> Result<&'static mut Client, &'static str> {
    CLIENT.get().as_mut().ok_or("9p is not connected")
}

/// Opens the virtio-9p device, negotiates the protocol and attaches to the export.
pub fn connect() -> Result<(), &'static str> {
    if CLIENT.get().is_some() {
        return Ok(());
    }
    let dev = virtio::Device::open(VIRTIO_9P_DEVICE)?;
    let tagLen = {
        let b = dev.readConfig(0, 2);
        u16::from_le_bytes([b[0], b[1]]) as usize
    };
    let tag = String::from_utf8_lossy(&dev.readConfig(2, tagLen.min(64))).into_owned();
    let mut c = Client { dev, tag, msize: WANT_MSIZE as usize, nextFid: ROOT_FID, inBuf: vec![0u8; WANT_MSIZE as usize] };

    let mut m = Msg::new(T_VERSION, NOTAG);
    m.putInt(WANT_MSIZE);
    m.putStr("9P2000.L");
    let body = c.call(m, T_VERSION + 1)?;
    let mut r = Reader::new(&body);
    let msize = r.getInt()?;
    if r.getStr()? != "9P2000.L" || msize < 512 {
        return Err("host does not speak 9P2000.L");
    }
    c.msize = (msize as usize).min(WANT_MSIZE as usize);

    let mut m = Msg::new(T_ATTACH, TAG);
    m.putInt(ROOT_FID);
    m.putInt(NOFID);
    m.putStr("root");
    m.putStr("");
    // n_uname / gid of 0xFFFFFFFF mean "unspecified": the server then does not
    // chown new files to root (which fails when QEMU runs as a normal user).
    m.putInt(NOFID);
    c.call(m, T_ATTACH + 1)?;
    *CLIENT.get() = Some(c);
    Ok(())
}

/// Mount tag of the connected device (what to pass to `mount -t 9p`).
pub fn tag() -> Option<String> {
    CLIENT.get().as_ref().map(|c| c.tag.clone())
}

pub fn stat(comps: &[&str]) -> Result<Stat, &'static str> {
    let c = client()?;
    let fid = c.walk(comps)?;
    let r = c.getAttr(fid);
    c.clunk(fid);
    r
}

/// Entries of a host directory as (name, isDirectory).
pub fn readDir(comps: &[&str]) -> Result<Vec<(String, bool)>, &'static str> {
    let c = client()?;
    let fid = c.walk(comps)?;
    let r = c.listDir(fid);
    c.clunk(fid);
    r
}

pub fn readFile(comps: &[&str], maxBytes: usize) -> Result<Vec<u8>, &'static str> {
    let c = client()?;
    let fid = c.walk(comps)?;
    let r = c.readAll(fid, maxBytes);
    c.clunk(fid);
    r
}

/// Writes `data` (truncating first unless `append`). Returns the new file size.
pub fn writeFile(comps: &[&str], data: &[u8], append: bool) -> Result<u64, &'static str> {
    let c = client()?;
    let fid = c.walk(comps)?;
    let r = c.writeAll(fid, data, append);
    c.clunk(fid);
    r
}

pub fn createFile(parent: &[&str], name: &str) -> Result<(), &'static str> {
    let c = client()?;
    let fid = c.walk(parent)?;
    let mut m = Msg::new(T_LCREATE, TAG);
    m.putInt(fid);
    m.putStr(name);
    m.putInt(O_RDWR | O_CREAT | O_EXCL);
    m.putInt(0o644);
    m.putInt(NOFID);
    let r = c.call(m, T_LCREATE + 1).map(|_| ());
    c.clunk(fid); // after Tlcreate the fid is the new open file
    r
}

pub fn makeDir(parent: &[&str], name: &str) -> Result<(), &'static str> {
    let c = client()?;
    let fid = c.walk(parent)?;
    let mut m = Msg::new(T_MKDIR, TAG);
    m.putInt(fid);
    m.putStr(name);
    m.putInt(0o755);
    m.putInt(NOFID);
    let r = c.call(m, T_MKDIR + 1).map(|_| ());
    c.clunk(fid);
    r
}

pub fn removeEntry(parent: &[&str], name: &str, isDir: bool) -> Result<(), &'static str> {
    let c = client()?;
    let fid = c.walk(parent)?;
    let mut m = Msg::new(T_UNLINKAT, TAG);
    m.putInt(fid);
    m.putStr(name);
    m.putInt(if isDir { AT_REMOVEDIR } else { 0 });
    let r = c.call(m, T_UNLINKAT + 1).map(|_| ());
    c.clunk(fid);
    r
}

pub fn renameEntry(oldParent: &[&str], oldName: &str, newParent: &[&str], newName: &str) -> Result<(), &'static str> {
    let c = client()?;
    let a = c.walk(oldParent)?;
    let b = match c.walk(newParent) {
        Ok(b) => b,
        Err(e) => {
            c.clunk(a);
            return Err(e);
        }
    };
    let mut m = Msg::new(T_RENAMEAT, TAG);
    m.putInt(a);
    m.putStr(oldName);
    m.putInt(b);
    m.putStr(newName);
    let r = c.call(m, T_RENAMEAT + 1).map(|_| ());
    c.clunk(a);
    c.clunk(b);
    r
}
