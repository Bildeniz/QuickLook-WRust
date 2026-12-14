//! A process-local byte budget for immutable, host-rendered text.
//! A provider must identify every input it consumed before opting into reuse.

use sha2::{Digest, Sha256};
use std::{collections::VecDeque, path::Path, sync::Arc};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CacheKey([u8; 32]);

/// A dependency is the same snapshot the renderer consumed. Absence is a
/// distinct version (e.g. a newly created lyrics file or database sidecar).
pub struct Companion<'a> {
    pub path: &'a Path,
    pub contents: Option<&'a [u8]>,
}

pub struct Source<'a> {
    pub path: &'a Path,
    pub size: u64,
    pub consumed: &'a [u8],
    /// None for unknown or incomplete dependency sets. Some(&[]) means self-contained.
    pub companions: Option<&'a [Companion<'a>]>,
}

impl CacheKey {
    pub fn for_render(
        source: Source<'_>,
        viewer: &str,
        version: &str,
        settings: &[u8],
    ) -> Option<Self> {
        let companions = source.companions?;
        let mut digest = Sha256::new();
        let mut append = |value: &[u8]| {
            digest.update((value.len() as u64).to_le_bytes());
            digest.update(value);
        };
        append(viewer.as_bytes());
        append(version.as_bytes());
        append(settings);
        append(source.path.as_os_str().as_encoded_bytes());
        append(&source.size.to_le_bytes());
        append(source.consumed);
        for asset in companions {
            append(asset.path.as_os_str().as_encoded_bytes());
            append(&[u8::from(asset.contents.is_some())]);
            if let Some(bytes) = asset.contents {
                append(bytes);
            }
        }
        Some(Self(digest.finalize().into()))
    }
}

struct Entry {
    key: CacheKey,
    rendered: Arc<str>,
}

impl Entry {
    fn charge(&self) -> usize {
        size_of::<Self>() + 2 * size_of::<usize>() + self.rendered.len()
    }
}

/// Recency and memory are scoped to one registry. No file or UI handles are retained.
pub struct RenderCache {
    entries: VecDeque<Entry>,
    used: usize,
    quota: usize,
}

impl RenderCache {
    pub fn new(quota: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            used: 0,
            quota,
        }
    }

    pub fn get(&mut self, key: CacheKey) -> Option<Arc<str>> {
        let index = self.entries.iter().position(|entry| entry.key == key)?;
        let hit = self.entries.remove(index)?;
        let value = Arc::clone(&hit.rendered);
        self.entries.push_front(hit);
        Some(value)
    }

    pub fn store(&mut self, key: CacheKey, rendered: Arc<str>) {
        const MAX_ENTRIES: usize = 64;
        let entry = Entry { key, rendered };
        if entry.charge() > self.quota {
            return;
        }
        if let Some(index) = self.entries.iter().position(|old| old.key == key)
            && let Some(old) = self.entries.remove(index)
        {
            self.used -= old.charge();
        }
        while self.entries.len() >= MAX_ENTRIES || self.used > self.quota - entry.charge() {
            let Some(old) = self.entries.pop_back() else {
                break;
            };
            self.used -= old.charge();
        }
        self.used += entry.charge();
        self.entries.push_front(entry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(body: &[u8], companion: Option<&[u8]>, settings: &[u8], version: &str) -> CacheKey {
        let lyrics = Companion {
            path: Path::new("song.lrc"),
            contents: companion,
        };
        CacheKey::for_render(
            Source {
                path: Path::new("song.mp3"),
                size: 10,
                consumed: body,
                companions: Some(&[lyrics]),
            },
            "media",
            version,
            settings,
        )
        .unwrap()
    }

    #[test]
    fn every_consumed_snapshot_participates_in_reuse() {
        let original = key(b"a", Some(b"verse"), b"x", "1");
        let mut cache = RenderCache::new(1024);
        cache.store(original, "first".into());
        assert_eq!(cache.get(original).as_deref(), Some("first"));
        for changed in [
            key(b"b", Some(b"verse"), b"x", "1"),
            key(b"a", Some(b"chorus"), b"x", "1"),
            key(b"a", None, b"x", "1"),
            key(b"a", Some(b"verse"), b"y", "1"),
            key(b"a", Some(b"verse"), b"x", "2"),
        ] {
            assert!(cache.get(changed).is_none());
        }
        assert!(
            CacheKey::for_render(
                Source {
                    path: Path::new("page.html"),
                    size: 1,
                    consumed: b"x",
                    companions: None,
                },
                "web",
                "1",
                b""
            )
            .is_none()
        );
    }

    #[test]
    fn evicts_least_recent_snapshot_and_accounts_for_replacement() {
        let [a, b, c] = [1, 2, 3].map(|n| CacheKey([n; 32]));
        let charge = Entry {
            key: a,
            rendered: "A".into(),
        }
        .charge();
        let mut cache = RenderCache::new(charge * 2);
        cache.store(a, "A".into());
        cache.store(b, "B".into());
        let pinned = cache.get(a).unwrap();
        cache.store(c, "C".into());
        assert!(cache.get(b).is_none());
        cache.store(c, "D".into());
        assert_eq!(cache.used, charge * 2);
        cache.store(b, "x".repeat(charge * 3).into());
        assert_eq!(cache.get(c).as_deref(), Some("D"));
        cache.store(b, "B".into());
        assert!(cache.get(a).is_none());
        assert_eq!(&*pinned, "A");
    }
}
