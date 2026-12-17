//! Build the directory index off the UI thread from the bounded worker reply.
use super::design;
use rusty_quicklook::archive::{COUNT, FORMATS, Kind, Listing, NAMES, REPLY, path_parts};
use std::{
    collections::HashMap,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub(super) fn extension(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?;
    if name.eq_ignore_ascii_case("Thumbs.db") {
        return Some("cfb");
    }
    FORMATS.iter().copied().find(|s| {
        name.len().checked_sub(s.len()).is_some_and(|i| {
            i > 0 && name.as_bytes()[i - 1] == b'.' && name[i..].eq_ignore_ascii_case(s)
        })
    })
}

pub(super) struct Node {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub parent: usize,
    pub children: Vec<usize>,
}
impl Node {
    pub fn folder(&self) -> bool {
        matches!(self.kind, Kind::Folder | Kind::Nested)
    }
}
pub(super) struct Tree {
    pub summary: String,
    pub nodes: Vec<Node>,
}

pub(super) fn load(path: &Path, size: u64, cancel: &AtomicBool) -> Result<Tree, &'static str> {
    if size > crate::thumbnail::INPUT_LIMIT as u64 {
        return Err("Archive exceeds the 32 MiB preview limit.");
    }
    let ext = extension(path).ok_or("Unsupported archive.")?;
    let data = design::request(path, size, cancel, ext)
        .ok_or("Archive reader unavailable or timed out.")?;
    if data.len() > REPLY {
        return Err("Archive listing exceeds the preview limit.");
    }
    let listing = serde_json::from_slice(&data)
        .map_err(|_| "Archive is incomplete, damaged or unsupported.")?;
    Tree::build(listing, cancel).ok_or("Archive listing is invalid or exceeds preview limits.")
}

impl Tree {
    pub fn is_empty(&self) -> bool {
        self.nodes.len() == 1
    }
    pub(super) fn build(list: Listing, cancel: &AtomicBool) -> Option<Self> {
        let mut nodes = vec![Node {
            name: String::new(),
            kind: Kind::Folder,
            size: 0,
            parent: 0,
            children: vec![],
        }];
        if list.items.len() > COUNT {
            return None;
        }
        let mut directories = HashMap::new();
        let mut names = 0;
        let mut files = 0;
        let mut limited = list.limited;
        'entries: for (path, size, kind) in &list.items {
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            names += path.len();
            if names > NAMES {
                return None;
            }
            let parts = path_parts(path)?;
            let mut parent = 0;
            for (i, name) in parts.iter().enumerate() {
                let last = i + 1 == parts.len();
                let ty = if last { *kind } else { Kind::Folder };
                let key = (parent, *name);
                if ty == Kind::Folder
                    && let Some(&id) = directories.get(&key)
                {
                    parent = id;
                    continue;
                }
                if nodes.len() > COUNT * 2 {
                    limited = true;
                    break 'entries;
                }
                let index = nodes.len();
                if matches!(ty, Kind::Folder | Kind::Nested) {
                    directories.insert(key, index);
                }
                if ty != Kind::Folder {
                    files += 1
                }
                nodes[parent].children.push(index);
                nodes.push(Node {
                    name: name.to_string(),
                    kind: ty,
                    size: if last { *size } else { 0 },
                    parent,
                    children: Vec::new(),
                });
                parent = index;
            }
        }
        for i in 0..nodes.len() {
            let mut rows = std::mem::take(&mut nodes[i].children);
            rows.sort_by(|&a, &b| {
                nodes[b]
                    .folder()
                    .cmp(&nodes[a].folder())
                    .then_with(|| nodes[a].name.cmp(&nodes[b].name))
            });
            nodes[i].children = rows;
        }
        let mut notes = Vec::new();
        if list.split {
            notes.push("Multi-volume archive · Additional volumes required".into())
        }
        if list.locked {
            notes.push("Password protected · Contents may be hidden".into())
        }
        if limited {
            notes.push("Partial listing".into())
        }
        if list.skipped != 0 {
            notes.push(format!("{} unsafe or overlong paths skipped", list.skipped))
        }
        if nodes.len() > 1 {
            notes.push(format!("{files} files"))
        }
        if notes.is_empty() {
            notes.push("Empty archive".into())
        }
        Some(Self {
            nodes,
            summary: notes.join(" · "),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_members_survive_and_cancelled_work_is_discarded() {
        let make = || Listing {
            items: vec![
                ("Résumé/a".into(), 2, Kind::File),
                ("Résumé/a".into(), 3, Kind::File),
                ("Résumé/".into(), 0, Kind::Folder),
            ],
            ..Default::default()
        };
        let tree = Tree::build(make(), &AtomicBool::new(false)).unwrap();
        assert_eq!(tree.nodes[0].children, [1]);
        assert_eq!(tree.nodes[1].children, [2, 3]);
        assert_eq!(tree.nodes[3].size, 3);
        assert!(Tree::build(make(), &AtomicBool::new(true)).is_none());
        assert_eq!(extension(Path::new("雪.7Z.001")), Some("7z.001"));
    }
}
