//! Build script: derives the software version from git and exports it to the
//! kernel as the `RUSTOS_VERSION` compile-time variable.
//!
//!   exactly on a tag     -> BRANCH_TAG              e.g. main_v1.2.0
//!   commits above a tag  -> BRANCH_TAG_HASH         e.g. main_v1.2.0_3fa9c1e
//!   no tag at all        -> BRANCH_notag_HASH
//!   git unavailable      -> unknown
//!
//! This is host-side build tooling only (it uses `std` and the `git` binary);
//! the kernel itself still has no dependencies.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?.trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Keeps version strings safe for file names and shell use ("feature/x" -> "feature-x").
fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '-' }).collect()
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/refs");
    println!("cargo:rerun-if-changed=.git/packed-refs");

    let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"]).map(|b| if b == "HEAD" { String::from("detached") } else { b });
    let hash = git(&["rev-parse", "--short", "HEAD"]);
    let tag = git(&["describe", "--tags", "--abbrev=0"]);
    let ahead: Option<u64> = tag
        .as_ref()
        .and_then(|t| git(&["rev-list", "--count", &format!("{}..HEAD", t)]))
        .and_then(|n| n.parse().ok());

    let version = if branch.is_none() && hash.is_none() {
        String::from("unknown")
    } else {
        let branch = sanitize(branch.as_deref().unwrap_or("nobranch"));
        let hash = hash.unwrap_or_else(|| String::from("nohash"));
        match (tag.as_deref().map(sanitize), ahead) {
            (Some(t), Some(0)) => format!("{}_{}", branch, t),
            (Some(t), _) => format!("{}_{}_{}", branch, t, hash),
            (None, _) => format!("{}_notag_{}", branch, hash),
        }
    };
    println!("cargo:rustc-env=RUSTOS_VERSION={}", version);
}
