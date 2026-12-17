//! Runtime registration runs on a content worker on first use of a settings snapshot.
//! A request holds that snapshot until its one-shot renderer has released its resources.

use super::{
    sandbox,
    work::{MAX_TEXT, break_long_words, decode_text, read_prefix, windows_lines},
};
use rusty_quicklook::{
    cache::{CacheKey, RenderCache, Source},
    controller::RequestId,
    sdk::{self, Action, Document, Manifest},
    settings::Settings,
    viewer::{
        Format, ItemKind, OpenOptions, Probe, Registry, Route, SessionContext, Viewer, ViewerClass,
        ViewerError, ViewerInput, ViewerOverride, ViewerSession, ViewerSpec,
    },
};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::{Arc, Mutex, OnceLock, atomic::AtomicBool},
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};

const INFO: &str = "builtin.info";
const TEXT_CACHE_BYTES: usize = 2 * 1024 * 1024;
const TEXT: &str = "builtin.text";
const MEDIA: &str = "builtin.media";
const TAGS: &str = "builtin.mediainfo";
const PDF: &str = "builtin.pdf";
const WEB: &str = "builtin.web";
const TABLE: &str = "builtin.table";
const ARCHIVE: &str = "builtin.archive";
const IMAGE: &str = "builtin.image";
const THUMBNAIL: &str = "builtin.thumbnail";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Display {
    Text,
    Document,
    Information,
    Thumbnail,
    Image,
    Media,
    Tags,
    Pdf,
    Web,
    Table,
    Archive,
}

pub(super) struct Rendered {
    pub body: String,
    pub actions: Vec<MenuAction>,
    pub display: Display,
}

#[derive(Clone, Debug)]
pub struct MenuAction {
    pub label: String,
    pub action: Action,
}

pub struct Catalog {
    registry: OnceLock<Result<Registry, ViewerError>>,
    overrides: BTreeMap<String, ViewerOverride>,
    approvals: BTreeMap<String, String>,
    directory: PathBuf,
}

impl Catalog {
    pub fn new(settings: &Settings, directory: &Path) -> Self {
        Self {
            registry: OnceLock::new(),
            overrides: settings.viewers.clone(),
            approvals: settings.trusted_manifests.clone(),
            directory: directory.to_owned(),
        }
    }

    fn discover(&self) -> Result<Registry, ViewerError> {
        let mut registry = Registry::new(Arc::new(Builtin::new(INFO, "File information")))?;
        registry.register(Arc::new(Builtin::new(TEXT, "Text")))?;
        registry.register(Arc::new(Builtin::new(MEDIA, "Media player")))?;
        registry.register(Arc::new(Builtin::new(TAGS, "Media information")))?;
        registry.register(Arc::new(Builtin::new(PDF, "PDF")))?;
        registry.register(Arc::new(Builtin::new(WEB, "Document")))?;
        registry.register(Arc::new(Builtin::new(TABLE, "Table")))?;
        registry.register(Arc::new(Builtin::new(ARCHIVE, "Archive")))?;
        registry.register(Arc::new(Builtin::new(IMAGE, "Image")))?;
        registry.register(Arc::new(Builtin::new(THUMBNAIL, "Thumbnail")))?;
        if !self.approvals.is_empty() {
            let bundled = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_owned));
            for (id, digest) in &self.approvals {
                if !Manifest::valid_id(id) {
                    continue;
                }
                for root in std::iter::once(&self.directory).chain(bundled.iter()) {
                    let path = root.join("Plugins").join(id);
                    if let Some(plugin) = Plugin::discover(&path, id, digest) {
                        // A rejected manifest must not disable the internal registry.
                        if registry.register(Arc::new(plugin)).is_ok() {
                            break;
                        }
                    }
                }
            }
        }
        Ok(registry)
    }

    pub fn render(
        &self,
        request: RequestId,
        input: ViewerInput<'_>,
        requested: Option<&str>,
        cancel: Arc<AtomicBool>,
    ) -> Rendered {
        let Ok(registry) = self.registry.get_or_init(|| self.discover()) else {
            return Rendered {
                body: info(&input),
                actions: vec![],
                display: Display::Information,
            };
        };
        let options = OpenOptions {
            overrides: &self.overrides,
            ..OpenOptions::default()
        };
        let route = requested.map_or(Route::Automatic, Route::Named);
        let file = input.kind == ItemKind::File;
        let Ok(opened) = registry.open(request, input, route, &options, cancel) else {
            return Rendered {
                body: "This viewer is unavailable. Press F5 to select automatically.".into(),
                actions: vec![],
                display: Display::Document,
            };
        };
        let mut actions = Vec::new();
        if file {
            for choice in &opened.eligible {
                if choice.id != opened.choice.id
                    && (!matches!(choice.id.as_str(), MEDIA | TAGS)
                        || super::media::mime(input.path, input.prefix).is_some())
                    && (choice.id != PDF
                        || super::document::matches(input.path, &["pdf"])
                        || input.prefix.starts_with(b"%PDF"))
                    && (choice.id != WEB
                        || super::document::matches(input.path, super::document::EXT))
                    && (choice.id != TABLE
                        || input
                            .path
                            .extension()
                            .and_then(|v| v.to_str())
                            .is_some_and(|v| {
                                ["csv", "tsv", "psv"]
                                    .iter()
                                    .any(|e| v.eq_ignore_ascii_case(e))
                            }))
                    && (choice.id != ARCHIVE || super::archive::extension(input.path).is_some())
                    && (choice.id != IMAGE || super::design::image_ext(input.path).is_some())
                    && (choice.id != THUMBNAIL || super::design::extension(input.path).is_some())
                {
                    actions.push(MenuAction {
                        label: format!("Reopen as {}", choice.title),
                        action: Action::Reopen {
                            viewer: choice.id.clone(),
                        },
                    });
                }
            }
        }
        for action in &opened.document.actions {
            // Reopen commands always originate from the enabled registry. A worker
            // cannot choose a different file or invent an executable target.
            if !matches!(
                action,
                Action::Navigate {
                    target: sdk::NavigationTarget::Line { .. }
                } | Action::Reload
            ) || actions.iter().any(|entry| &entry.action == action)
            {
                continue;
            }
            actions.push(MenuAction {
                label: action.label(),
                action: action.clone(),
            });
        }
        // The built-in limit applies to source bytes, before UTF-16 decoding,
        // CRLF expansion and the truncation notice. Preserve the whole result.
        let body = match opened.document.content {
            sdk::Content::Text { text, .. } if opened.choice.id == TEXT => text,
            _ => windows_lines(&break_long_words(&opened.document.display_text())),
        };
        let display = match opened.choice.id.as_str() {
            TEXT => Display::Text,
            INFO => Display::Information,
            THUMBNAIL => Display::Thumbnail,
            IMAGE => Display::Image,
            MEDIA => Display::Media,
            TAGS => Display::Tags,
            PDF => Display::Pdf,
            WEB => Display::Web,
            TABLE => Display::Table,
            ARCHIVE => Display::Archive,
            _ => Display::Document,
        };
        Rendered {
            body,
            actions,
            display,
        }
    }
}

fn info(input: &ViewerInput<'_>) -> String {
    match input.kind {
        ItemKind::File => format!(
            "File\r\n\r\nSize: {} bytes\r\nOpen with an installed application.",
            input.size.unwrap_or_default(),
        ),
        ItemKind::Directory => "Folder\r\n\r\nOpen in Explorer to browse its contents.".into(),
        ItemKind::Virtual => "Windows shell item\r\nOpen the item in Explorer.".into(),
        ItemKind::Unknown => "The item could not be read.".into(),
    }
}

struct Builtin {
    spec: ViewerSpec,
    cache: Arc<Mutex<RenderCache>>,
}

impl Builtin {
    fn new(id: &str, title: &str) -> Self {
        Self {
            spec: ViewerSpec {
                id: id.into(),
                title: title.into(),
                priority: if id == MEDIA {
                    -3
                } else if id == TAGS {
                    i32::MIN
                } else if id == PDF {
                    -1
                } else if matches!(id, THUMBNAIL | IMAGE | TABLE | WEB) {
                    0
                } else {
                    -5
                },
                class: ViewerClass::Builtin,
                dependencies: vec![],
                formats: match id {
                    TABLE => ["csv", "tsv", "psv"]
                        .into_iter()
                        .map(|s| Format::Extension(s.into()))
                        .collect(),
                    WEB => super::document::EXT
                        .iter()
                        .map(|s| Format::Extension((*s).into()))
                        .collect(),
                    MEDIA | TAGS | PDF | TEXT => vec![Format::File],
                    ARCHIVE => rusty_quicklook::archive::FORMATS
                        .iter()
                        .map(|s| Format::Extension((*s).into()))
                        .chain([Format::FileName("Thumbs.db".into())])
                        .collect(),
                    IMAGE => crate::thumbnail::IMAGES
                        .iter()
                        .map(|ext| Format::Extension((*ext).into()))
                        .collect(),
                    THUMBNAIL => crate::thumbnail::FORMATS
                        .iter()
                        .map(|ext| Format::Extension((*ext).into()))
                        .collect(),
                    _ => vec![Format::Any],
                },
            },
            cache: Arc::new(Mutex::new(RenderCache::new(TEXT_CACHE_BYTES))),
        }
    }
}

impl Viewer for Builtin {
    fn spec(&self) -> &ViewerSpec {
        &self.spec
    }

    fn probe(&self, probe: &Probe<'_>) -> Result<bool, ViewerError> {
        if self.spec.id == TAGS {
            return Ok(false);
        }
        if self.spec.id == MEDIA {
            return Ok(super::media::mime(
                Path::new(probe.name()),
                probe
                    .bytes(0, probe.available_bytes().min(32))
                    .unwrap_or_default(),
            )
            .is_some());
        }
        if self.spec.id == PDF {
            return Ok(probe.bytes(0, 4) == Some(b"%PDF")
                || super::document::matches(Path::new(probe.name()), &["pdf"]));
        }
        if self.spec.id == ARCHIVE {
            let name = Path::new(probe.name());
            return Ok(probe.kind() == ItemKind::File
                && match super::archive::extension(name) {
                    Some("cfb") if probe.name().eq_ignore_ascii_case("Thumbs.db") => {
                        probe.bytes(0, 8) == Some(&[208, 207, 17, 224, 161, 177, 26, 225])
                    }
                    Some("pak") => probe.bytes(0, 4) == Some(&[5, 0, 0, 0]),
                    Some(_) => true,
                    None => false,
                });
        }
        if self.spec.id != TEXT {
            return Ok(true);
        }
        if probe.kind() != ItemKind::File || probe.size() == Some(0) {
            return Ok(false);
        }
        let Some(bytes) = probe.bytes(0, probe.available_bytes().min(16 * 1024)) else {
            return Ok(false);
        };
        Ok(decode_text(bytes, true).is_some())
    }

    fn create(&self, _: &SessionContext) -> Result<Box<dyn ViewerSession>, ViewerError> {
        if self.spec.id == TEXT {
            Ok(Box::new(TextSession(Arc::clone(&self.cache))))
        } else {
            Ok(Box::new(InfoSession))
        }
    }
}

struct InfoSession;

impl ViewerSession for InfoSession {
    fn render(
        &mut self,
        input: &ViewerInput<'_>,
        _: &SessionContext,
    ) -> Result<Document, ViewerError> {
        Ok(Document::metadata(info(input)))
    }
}

struct TextSession(Arc<Mutex<RenderCache>>);

/// Only the selected viewer may read past the shared probe budget.
fn render_bytes<'a>(
    input: &ViewerInput<'a>,
    limit: u64,
    ctx: &SessionContext,
) -> Result<Cow<'a, [u8]>, ViewerError> {
    let count = input.size.unwrap_or_default().min(limit) as usize;
    if let Some(bytes) = input.prefix.get(..count) {
        return Ok(Cow::Borrowed(bytes));
    }
    let bytes = read_prefix(input.path, count as u64, ctx.cancellation())?;
    ctx.check_cancelled()?;
    if bytes.len() != count || !bytes.starts_with(input.prefix) {
        return Err(ViewerError::Fault("The file changed during preview".into()));
    }
    Ok(Cow::Owned(bytes))
}

impl ViewerSession for TextSession {
    fn render(
        &mut self,
        input: &ViewerInput<'_>,
        ctx: &SessionContext,
    ) -> Result<Document, ViewerError> {
        ctx.check_cancelled()?;
        let size = input.size.unwrap_or_default();
        let bytes = render_bytes(input, MAX_TEXT, ctx)?;
        // The plain-text renderer only consumes this prefix and size. A settings
        // reload installs a fresh catalog, so no old cache can cross that boundary.
        let key = if bytes.len() > TEXT_CACHE_BYTES {
            None
        } else {
            CacheKey::for_render(
                Source {
                    path: input.path,
                    size,
                    consumed: &bytes,
                    companions: Some(&[]),
                },
                TEXT,
                env!("CARGO_PKG_VERSION"),
                &MAX_TEXT.to_le_bytes(),
            )
        };
        if let Some(hit) = key.and_then(|k| self.0.lock().ok()?.get(k)) {
            return Ok(Document::text(hit.to_string()));
        }
        let mut text = decode_text(&bytes, size > MAX_TEXT)
            .ok_or_else(|| ViewerError::Fault("Unsupported text encoding".into()))?;
        if size > MAX_TEXT {
            text.push_str("\r\n\r\n[Preview limited to the first 5 MiB]");
        }
        let rendered = if text.contains('\r') {
            text.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            text
        };
        ctx.check_cancelled()?;
        if rendered.len() <= TEXT_CACHE_BYTES
            && let Some(key) = key
            && let Ok(mut cache) = self.0.lock()
        {
            cache.store(key, Arc::from(rendered.as_str()));
        }
        Ok(Document::text(rendered))
    }
}

fn verified(path: &Path, limit: u64, digest: &str) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(io::Error::other("Invalid plugin file"));
    }
    let mut data = Vec::with_capacity(metadata.len() as usize);
    file.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit || format!("{:x}", Sha256::digest(&data)) != digest {
        return Err(io::Error::other("Invalid plugin digest"));
    }
    Ok(data)
}

struct Plugin {
    spec: ViewerSpec,
    manifest: Arc<Manifest>,
    executable: PathBuf,
}

impl Plugin {
    fn discover(directory: &Path, id: &str, digest: &str) -> Option<Self> {
        let bytes = verified(
            &directory.join("manifest.json"),
            sdk::MAX_MANIFEST_BYTES as u64,
            digest,
        )
        .ok()?;
        let manifest = Manifest::parse(&bytes).ok()?;
        if manifest.id != id {
            return None;
        }
        let entry = manifest.entry_point()?;
        let root = fs::canonicalize(directory).ok()?;
        let executable = fs::canonicalize(root.join(&entry.path)).ok()?;
        if !executable.starts_with(root) || !executable.is_file() {
            return None;
        }
        let spec = ViewerSpec {
            id: id.into(),
            title: id.into(),
            priority: manifest.priority,
            class: ViewerClass::External,
            dependencies: Vec::new(),
            formats: manifest
                .formats
                .iter()
                .cloned()
                .map(Format::Extension)
                .collect(),
        };
        Some(Self {
            spec,
            manifest: Arc::new(manifest),
            executable,
        })
    }
}

impl Viewer for Plugin {
    fn spec(&self) -> &ViewerSpec {
        &self.spec
    }

    fn create(&self, _: &SessionContext) -> Result<Box<dyn ViewerSession>, ViewerError> {
        Ok(Box::new(WorkerSession {
            manifest: Arc::clone(&self.manifest),
            executable: self.executable.clone(),
        }))
    }
}

struct WorkerSession {
    manifest: Arc<Manifest>,
    executable: PathBuf,
}

impl ViewerSession for WorkerSession {
    fn render(
        &mut self,
        input: &ViewerInput<'_>,
        ctx: &SessionContext,
    ) -> Result<Document, ViewerError> {
        ctx.check_cancelled()?;
        if input.kind != ItemKind::File {
            return Err(ViewerError::Unavailable("Not a file".into()));
        }
        let entry = self
            .manifest
            .entry_point()
            .ok_or_else(|| ViewerError::Unavailable("Unsupported platform".into()))?;
        let exe = verified(
            &self.executable,
            sandbox::MAX_EXECUTABLE_BYTES as u64,
            &entry.sha256,
        )?;
        ctx.check_cancelled()?;
        let mut nonce = [0; 16];
        // SAFETY: the system RNG writes only the specified number of bytes to nonce.
        if unsafe {
            BCryptGenRandom(
                null_mut(),
                nonce.as_mut_ptr(),
                nonce.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        } < 0
        {
            return Err(ViewerError::Fault(
                "Cannot initialize worker session".into(),
            ));
        }
        let message = sdk::Input {
            name: input
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            extension: input
                .path
                .extension()
                .and_then(|s| s.to_str())
                .and_then(Manifest::input_extension),
            size: input.size,
            prefix: render_bytes(input, sdk::MAX_INPUT_PREFIX as u64, ctx)?.into_owned(),
            assets: vec![],
        };
        let request = sdk::encode_request(&self.manifest, ctx.request(), nonce, &message)
            .map_err(|e| ViewerError::Fault(e.to_string()))?;
        let response = sandbox::run(&exe, &request, ctx.cancellation())?;
        ctx.check_cancelled()?;
        let reply = sdk::decode_response(&self.manifest, ctx.request(), nonce, &response)
            .map_err(|e| ViewerError::Fault(e.to_string()))?;
        Ok(reply.document)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_routes() {
        let catalog = Catalog::new(&Settings::default(), Path::new("."));
        for (name, bytes, expected) in [
            ("table.CSV", "id,name", Display::Table),
            ("a.psv", "a|b", Display::Table),
            ("a.tsv", "a\tb", Display::Table),
            ("a.html", "<b>Hi", Display::Web),
            ("a.md", "# doc", Display::Web),
            ("unknown", "%PDF-1.7", Display::Pdf),
            ("bad.pdf", "bad", Display::Pdf),
            ("movie.mp4", "demo", Display::Media),
            ("unknown", "RIFFxxxxWAVE", Display::Media),
        ] {
            let input = ViewerInput {
                path: Path::new(name),
                kind: ItemKind::File,
                size: Some(bytes.len() as u64),
                prefix: bytes.as_bytes(),
            };
            let rendered = catalog.render(
                RequestId {
                    window: 1,
                    generation: 1,
                },
                input,
                None,
                Arc::new(AtomicBool::new(false)),
            );
            assert_eq!(rendered.display, expected, "{name}");
            if expected == Display::Media {
                assert!(
                    rendered
                        .actions
                        .iter()
                        .any(|a| a.label == "Reopen as Media information")
                );
                let named = catalog.render(
                    RequestId {
                        window: 1,
                        generation: 2,
                    },
                    input,
                    Some(TAGS),
                    Arc::new(AtomicBool::new(false)),
                );
                assert_eq!(named.display, Display::Tags);
            }
            if expected == Display::Table {
                assert!(rendered.actions.iter().any(|a| a.label == "Reopen as Text"));
            }
        }
    }
    fn display(catalog: &Catalog, body: &[u8], route: Option<&str>) -> (String, Vec<MenuAction>) {
        let rendered = catalog.render(
            RequestId {
                window: 1,
                generation: 1,
            },
            ViewerInput {
                path: Path::new("example.log"),
                kind: ItemKind::File,
                size: Some(body.len() as u64),
                prefix: body,
            },
            route,
            Arc::new(AtomicBool::new(false)),
        );
        (rendered.body, rendered.actions)
    }

    #[test]
    fn automatic_selection_resumes_after_named_reopen_and_source_replacement() {
        let catalog = Catalog::new(&Settings::default(), Path::new("."));
        let (text, menu) = display(&catalog, b"first", None);
        assert_eq!(text, "first");
        assert_eq!(menu.len(), 1);
        assert_eq!(
            menu[0].action,
            Action::Reopen {
                viewer: INFO.into()
            }
        );
        let (metadata, menu) = display(&catalog, b"first", Some(INFO));
        assert!(metadata.contains("Size: 5 bytes"));
        assert_eq!(
            menu[0].action,
            Action::Reopen {
                viewer: TEXT.into()
            }
        );
        assert_eq!(display(&catalog, b"first", None).0, "first");
        assert_eq!(display(&catalog, b"other", None).0, "other");
        assert!(
            display(&catalog, &[0, 1, 2], Some(TEXT))
                .0
                .contains("Size: 3 bytes")
        );
    }

    #[test]
    fn settings_control_both_automatic_selection_and_available_commands() {
        let mut settings = Settings::default();
        settings.viewers.insert(
            TEXT.into(),
            ViewerOverride {
                formats: Some(vec![Format::Extension("txt".into())]),
                ..Default::default()
            },
        );
        let catalog = Catalog::new(&settings, Path::new("."));
        assert!(display(&catalog, b"log", None).0.contains("Size: 3 bytes"));
        assert_eq!(display(&catalog, b"log", Some(TEXT)).0, "log");
        settings.viewers.get_mut(TEXT).unwrap().enabled = Some(false);
        let disabled = Catalog::new(&settings, Path::new("."));
        assert!(display(&disabled, b"log", None).1.is_empty());
        assert_ne!(display(&disabled, b"log", Some(TEXT)).0, "log");
    }

    #[test]
    fn normalizes_line_endings_without_splitting_long_tokens() {
        let catalog = Catalog::new(&Settings::default(), Path::new("."));
        let long = "a".repeat(32000);
        let body = format!("a\rb\r\nc\n{long}");
        assert_eq!(
            display(&catalog, body.as_bytes(), None).0,
            format!("a\nb\nc\n{long}")
        );
        assert!(
            display(&catalog, b"PK\x03\x04\0\0", None)
                .0
                .contains("Size:")
        );
    }

    #[test]
    fn preserves_the_entire_bounded_native_text_including_its_notice() {
        let catalog = Catalog::new(&Settings::default(), Path::new("."));
        let input = "line\n".repeat(1_050_000);
        let (rendered, _) = display(&catalog, input.as_bytes(), None);
        assert!(rendered.ends_with("[Preview limited to the first 5 MiB]"));
        assert!(rendered.len() > MAX_TEXT as usize);
    }
}
