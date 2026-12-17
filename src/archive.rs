//! Read-only archive protocol. Member names never become filesystem paths.
use serde::{Deserialize, Serialize};

pub const FORMATS: &[&str] = &[
    "zip", "jar", "cbz", "crx", "nupkg", "snupkg", "vsix", "whl", "egg", "pyz", "tar", "cbt",
    "tgz", "gz", "bz2", "xz", "7z", "cb7", "rar", "cbr", "cfb", "asar", "pak", "zip.001", "7z.001",
    "z01", "r00",
];
pub const COUNT: usize = 20_000;
pub const DEPTH: usize = 24;
pub const NAMES: usize = 768 * 1024;
pub const REPLY: usize = 2 * 1024 * 1024;
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Kind {
    File,
    Folder,
    Locked,
    Link,
    Nested,
}
#[derive(Serialize, Deserialize, Default)]
pub struct Listing {
    pub items: Vec<(String, u64, Kind)>,
    pub limited: bool,
    pub skipped: usize,
    pub locked: bool,
    pub split: bool,
}

pub fn path_parts(path: &str) -> Option<Vec<&str>> {
    if path.len() > 2048
        || path.starts_with(['/', '\\'])
        || path.chars().any(|c| c.is_control() || c == '\u{202e}')
    {
        return None;
    }
    let parts: Vec<_> = path
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
        .take(DEPTH + 1)
        .collect();
    if parts.is_empty()
        || parts.len() > DEPTH
        || parts.iter().any(|s| *s == ".." || s.contains(':'))
    {
        None
    } else {
        Some(parts)
    }
}
