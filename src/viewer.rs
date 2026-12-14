//! Viewer policy and per-preview ownership, independent of the Windows UI.
//!
//! Registration starts a provider once. Workers create a fresh session for
//! each request, and the owner drops that session on replacement or close.

use crate::{controller::RequestId, sdk::Document};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    error::Error,
    ffi::OsStr,
    fmt, io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ItemKind {
    File,
    Directory,
    Virtual,
    Unknown,
}

#[derive(Clone, Copy, Debug)]
pub struct ViewerInput<'a> {
    pub path: &'a Path,
    pub kind: ItemKind,
    pub size: Option<u64>,
    /// Caller-owned content prefix. Probes see only their bounded view of it.
    pub prefix: &'a [u8],
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ViewerClass {
    Builtin,
    External,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "value")]
pub enum Format {
    Any,
    File,
    Directory,
    Virtual,
    Extension(String),
    FileName(String),
    Signature { offset: usize, bytes: Vec<u8> },
}

impl Format {
    fn matches(&self, probe: &Probe<'_>) -> bool {
        match self {
            Self::Any => true,
            Self::File => probe.kind == ItemKind::File,
            Self::Directory => probe.kind == ItemKind::Directory,
            Self::Virtual => probe.kind == ItemKind::Virtual,
            Self::Extension(extension) => {
                let extension = extension.strip_prefix('.').unwrap_or(extension);
                !extension.is_empty()
                    && probe.kind == ItemKind::File
                    && probe.name.to_str().is_some_and(|name| {
                        name.len()
                            .checked_sub(extension.len())
                            .filter(|&start| start > 0 && name.as_bytes()[start - 1] == b'.')
                            .and_then(|start| name.get(start..))
                            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(extension))
                    })
            }
            Self::FileName(expected) => probe
                .name
                .to_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(expected)),
            Self::Signature { offset, bytes } => {
                probe.kind == ItemKind::File
                    && !bytes.is_empty()
                    && probe.bytes(*offset, bytes.len()) == Some(bytes.as_slice())
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct ViewerSpec {
    pub id: String,
    pub title: String,
    pub priority: i32,
    pub class: ViewerClass,
    pub dependencies: Vec<String>,
    /// Alternative matchers. An empty list makes a viewer available by name.
    pub formats: Vec<Format>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ViewerOverride {
    pub enabled: Option<bool>,
    pub priority: Option<i32>,
    pub formats: Option<Vec<Format>>,
}

#[derive(Clone, Copy, Debug)]
pub struct ProbeLimits {
    /// Maximum shared prefix length and total bytes requested by probes.
    pub max_bytes: usize,
    pub max_time: Duration,
}

impl Default for ProbeLimits {
    fn default() -> Self {
        Self {
            max_bytes: 16 * 1024,
            max_time: Duration::from_millis(10),
        }
    }
}

pub struct OpenOptions<'a> {
    pub overrides: &'a BTreeMap<String, ViewerOverride>,
    pub available_dependencies: &'a BTreeSet<String>,
    pub limits: ProbeLimits,
}

impl Default for OpenOptions<'_> {
    fn default() -> Self {
        static OVERRIDES: BTreeMap<String, ViewerOverride> = BTreeMap::new();
        static DEPENDENCIES: BTreeSet<String> = BTreeSet::new();
        Self {
            overrides: &OVERRIDES,
            available_dependencies: &DEPENDENCIES,
            limits: ProbeLimits::default(),
        }
    }
}

/// Read-only eligibility input. Each read draws down a budget shared with
/// declarative signature matching and every other candidate.
pub struct Probe<'a> {
    name: &'a OsStr,
    kind: ItemKind,
    size: Option<u64>,
    prefix: &'a [u8],
    remaining_bytes: Cell<usize>,
    started: Instant,
    max_time: Duration,
    cancel: &'a AtomicBool,
}

impl Probe<'_> {
    pub fn name(&self) -> &OsStr {
        self.name
    }

    pub fn kind(&self) -> ItemKind {
        self.kind
    }

    pub fn size(&self) -> Option<u64> {
        self.size
    }

    pub fn available_bytes(&self) -> usize {
        self.prefix.len().min(self.remaining_bytes.get())
    }

    pub fn bytes(&self, offset: usize, length: usize) -> Option<&[u8]> {
        if length > self.remaining_bytes.get()
            || self.remaining_time().is_zero()
            || self.is_cancelled()
        {
            return None;
        }
        let bytes = self.prefix.get(offset..offset.checked_add(length)?)?;
        self.remaining_bytes
            .set(self.remaining_bytes.get() - length);
        Some(bytes)
    }

    pub fn remaining_time(&self) -> Duration {
        self.max_time.saturating_sub(self.started.elapsed())
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}

#[derive(Clone)]
pub struct SessionContext {
    request: RequestId,
    cancel: Arc<AtomicBool>,
}

impl SessionContext {
    pub fn request(&self) -> RequestId {
        self.request
    }

    pub fn cancellation(&self) -> &AtomicBool {
        &self.cancel
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    pub fn check_cancelled(&self) -> Result<(), ViewerError> {
        if self.is_cancelled() {
            Err(ViewerError::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ViewerError {
    Cancelled,
    Unavailable(String),
    InvalidSpec(String),
    Fault(String),
}

impl fmt::Display for ViewerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("preview cancelled"),
            Self::Unavailable(message) | Self::InvalidSpec(message) | Self::Fault(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl Error for ViewerError {}

impl From<io::Error> for ViewerError {
    fn from(error: io::Error) -> Self {
        Self::Fault(error.to_string())
    }
}

pub trait Viewer: Send + Sync {
    fn spec(&self) -> &ViewerSpec;

    /// Runs once on registration, before the provider is eligible.
    fn initialize(&self) -> Result<(), ViewerError> {
        Ok(())
    }

    /// In-process probes are trusted, bounded and cooperative. External
    /// providers should use declared formats and leave this method at default.
    /// A synchronous probe cannot be preempted by its caller.
    fn probe(&self, _probe: &Probe<'_>) -> Result<bool, ViewerError> {
        Ok(true)
    }

    fn create(&self, context: &SessionContext) -> Result<Box<dyn ViewerSession>, ViewerError>;
}

pub trait ViewerSession: Send {
    fn prepare(
        &mut self,
        _input: &ViewerInput<'_>,
        _context: &SessionContext,
    ) -> Result<(), ViewerError> {
        Ok(())
    }

    fn render(
        &mut self,
        input: &ViewerInput<'_>,
        context: &SessionContext,
    ) -> Result<Document, ViewerError>;

    fn update(
        &mut self,
        _input: &ViewerInput<'_>,
        _context: &SessionContext,
    ) -> Result<Option<Document>, ViewerError> {
        Ok(None)
    }

    /// Called once for every created session, even when preparation failed.
    fn cleanup(&mut self, _context: &SessionContext) {}
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route<'a> {
    Automatic,
    Named(&'a str),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ViewerChoice {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ViewerStage {
    Create,
    Prepare,
    Render,
    Update,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ViewerFailure {
    pub viewer: String,
    pub stage: ViewerStage,
    pub error: ViewerError,
}

impl ViewerFailure {
    fn into_error(self) -> ViewerError {
        if self.error == ViewerError::Cancelled {
            self.error
        } else {
            ViewerError::Fault(format!(
                "viewer '{}' {:?}: {}",
                self.viewer, self.stage, self.error
            ))
        }
    }
}

#[derive(Clone)]
struct RegisteredViewer {
    implementation: Arc<dyn Viewer>,
    spec: ViewerSpec,
}

impl RegisteredViewer {
    fn new(implementation: Arc<dyn Viewer>) -> Result<Self, ViewerError> {
        let spec = guarded("specification", || Ok(implementation.spec().clone()))?;
        if spec.id.is_empty()
            || !spec
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        {
            return Err(ViewerError::InvalidSpec("invalid viewer ID".into()));
        }
        Ok(Self {
            implementation,
            spec,
        })
    }

    fn choice(&self) -> ViewerChoice {
        ViewerChoice {
            id: self.spec.id.clone(),
            title: self.spec.title.clone(),
        }
    }

    fn configuration<'a>(&self, options: &'a OpenOptions<'_>) -> Option<&'a ViewerOverride> {
        options.overrides.get(&self.spec.id)
    }

    fn available(&self, options: &OpenOptions<'_>) -> bool {
        self.configuration(options)
            .and_then(|settings| settings.enabled)
            .unwrap_or(true)
            && self
                .spec
                .dependencies
                .iter()
                .all(|id| options.available_dependencies.contains(id))
    }

    fn priority(&self, options: &OpenOptions<'_>) -> i32 {
        self.configuration(options)
            .and_then(|settings| settings.priority)
            .unwrap_or(self.spec.priority)
    }

    fn formats<'a>(&'a self, options: &'a OpenOptions<'_>) -> &'a [Format] {
        self.configuration(options)
            .and_then(|settings| settings.formats.as_deref())
            .unwrap_or(&self.spec.formats)
    }

    fn failure(&self, stage: ViewerStage, error: ViewerError) -> ViewerFailure {
        ViewerFailure {
            viewer: self.spec.id.clone(),
            stage,
            error,
        }
    }
}

pub struct Registry {
    fallback: RegisteredViewer,
    viewers: BTreeMap<String, RegisteredViewer>,
}

impl Registry {
    /// The fallback is a dependency-free built-in and stays available for
    /// recovery even when user preferences disable ordinary viewers.
    pub fn new(fallback: Arc<dyn Viewer>) -> Result<Self, ViewerError> {
        let fallback = RegisteredViewer::new(fallback)?;
        if fallback.spec.class != ViewerClass::Builtin || !fallback.spec.dependencies.is_empty() {
            return Err(ViewerError::InvalidSpec(
                "fallback must be a dependency-free built-in".into(),
            ));
        }
        guarded("initialization", || fallback.implementation.initialize())?;
        Ok(Self {
            fallback,
            viewers: BTreeMap::new(),
        })
    }

    pub fn register(&mut self, implementation: Arc<dyn Viewer>) -> Result<(), ViewerError> {
        let viewer = RegisteredViewer::new(implementation)?;
        let id = &viewer.spec.id;
        if id == &self.fallback.spec.id {
            return Err(ViewerError::InvalidSpec(format!(
                "viewer ID '{id}' is reserved for fallback"
            )));
        }
        if let Some(previous) = self.viewers.get(id) {
            match viewer.spec.class.cmp(&previous.spec.class) {
                std::cmp::Ordering::Less => return Ok(()),
                std::cmp::Ordering::Equal => {
                    return Err(ViewerError::InvalidSpec(format!(
                        "duplicate viewer ID '{id}'"
                    )));
                }
                std::cmp::Ordering::Greater => {}
            }
        }
        guarded("initialization", || viewer.implementation.initialize())?;
        self.viewers.insert(id.clone(), viewer);
        Ok(())
    }

    pub fn open(
        &self,
        request: RequestId,
        input: ViewerInput<'_>,
        route: Route<'_>,
        options: &OpenOptions<'_>,
        cancel: Arc<AtomicBool>,
    ) -> Result<OpenedViewer, ViewerError> {
        let context = SessionContext { request, cancel };
        context.check_cancelled()?;
        let mut available: Vec<_> = self
            .viewers
            .values()
            .filter(|viewer| viewer.available(options))
            .collect();
        available.sort_unstable_by(|left, right| {
            right
                .priority(options)
                .cmp(&left.priority(options))
                .then_with(|| right.spec.class.cmp(&left.spec.class))
                .then_with(|| left.spec.id.cmp(&right.spec.id))
        });
        let selected = match route {
            Route::Automatic => {
                select(&available, &input, options, &context)?.unwrap_or(&self.fallback)
            }
            Route::Named(id) if id == self.fallback.spec.id => &self.fallback,
            Route::Named(id) => available
                .iter()
                .copied()
                .find(|viewer| viewer.spec.id == id)
                .ok_or_else(|| ViewerError::Unavailable(format!("viewer '{id}' is unavailable")))?,
        };
        let (active, live, document, fallback_from) = match start(selected, &input, context.clone())
        {
            Ok((live, document)) => (selected, live, document, None),
            Err(failure)
                if failure.error != ViewerError::Cancelled
                    && selected.spec.id != self.fallback.spec.id =>
            {
                let (live, document) =
                    start(&self.fallback, &input, context).map_err(ViewerFailure::into_error)?;
                (&self.fallback, live, document, Some(failure))
            }
            Err(failure) => return Err(failure.into_error()),
        };
        Ok(OpenedViewer {
            choice: active.choice(),
            eligible: available
                .into_iter()
                .chain([&self.fallback])
                .map(RegisteredViewer::choice)
                .collect(),
            document,
            fallback_from,
            live,
            fallback: self.fallback.clone(),
        })
    }
}

fn select<'a>(
    available: &[&'a RegisteredViewer],
    input: &ViewerInput<'_>,
    options: &OpenOptions<'_>,
    context: &SessionContext,
) -> Result<Option<&'a RegisteredViewer>, ViewerError> {
    let probe = Probe {
        name: input.path.file_name().unwrap_or(input.path.as_os_str()),
        kind: input.kind,
        size: input.size,
        prefix: &input.prefix[..input.prefix.len().min(options.limits.max_bytes)],
        remaining_bytes: Cell::new(options.limits.max_bytes),
        started: Instant::now(),
        max_time: options.limits.max_time,
        cancel: context.cancellation(),
    };
    for &viewer in available {
        context.check_cancelled()?;
        if probe.remaining_time().is_zero() {
            break;
        }
        if !viewer
            .formats(options)
            .iter()
            .take_while(|_| !probe.remaining_time().is_zero() && !probe.is_cancelled())
            .any(|format| format.matches(&probe))
        {
            continue;
        }
        let verdict = if viewer.spec.class == ViewerClass::External {
            // Eligibility never starts an external process.
            Ok(true)
        } else if probe.remaining_time().is_zero() || probe.is_cancelled() {
            break;
        } else {
            guarded("probe", || viewer.implementation.probe(&probe))
        };
        context.check_cancelled()?;
        if probe.remaining_time().is_zero() {
            break;
        }
        if matches!(verdict, Ok(true)) {
            return Ok(Some(viewer));
        }
    }
    context.check_cancelled()?;
    Ok(None)
}

pub struct OpenedViewer {
    pub choice: ViewerChoice,
    /// Enabled, available named reopens in deterministic menu order. Named
    /// reopens keep disabled and dependency checks and bypass format probes.
    pub eligible: Vec<ViewerChoice>,
    pub document: Document,
    pub fallback_from: Option<ViewerFailure>,
    live: LiveSession,
    fallback: RegisteredViewer,
}

impl OpenedViewer {
    pub fn update(&mut self, input: &ViewerInput<'_>) -> Result<Option<Document>, ViewerError> {
        let context = self.live.context.clone();
        let result = context.check_cancelled().and_then(|()| {
            let session = self
                .live
                .session
                .as_mut()
                .ok_or_else(|| ViewerError::Unavailable("preview session is closed".into()))?;
            guarded("update", || session.update(input, &context))
        });
        let result = context.check_cancelled().and(result);
        match result {
            Ok(Some(document)) => {
                self.document = document.clone();
                Ok(Some(document))
            }
            Ok(None) => Ok(None),
            Err(error) => {
                if self.live.session.is_none() {
                    return Err(error);
                }
                self.live.close();
                if error == ViewerError::Cancelled || self.choice.id == self.fallback.spec.id {
                    return Err(error);
                }
                let (live, document) =
                    start(&self.fallback, input, context).map_err(ViewerFailure::into_error)?;
                self.fallback_from = Some(ViewerFailure {
                    viewer: self.choice.id.clone(),
                    stage: ViewerStage::Update,
                    error,
                });
                self.choice = self.fallback.choice();
                self.live = live;
                self.document = document.clone();
                Ok(Some(document))
            }
        }
    }

    pub fn cancel(&mut self) {
        self.live.context.cancel.store(true, Ordering::Release);
        self.live.close();
    }
}

struct LiveSession {
    session: Option<Box<dyn ViewerSession>>,
    context: SessionContext,
}

impl LiveSession {
    fn close(&mut self) {
        if let Some(mut session) = self.session.take() {
            let _ = guarded("cleanup", || {
                session.cleanup(&self.context);
                Ok(())
            });
            let _ = guarded("session release", || {
                drop(session);
                Ok(())
            });
        }
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.close();
    }
}

fn start(
    viewer: &RegisteredViewer,
    input: &ViewerInput<'_>,
    context: SessionContext,
) -> Result<(LiveSession, Document), ViewerFailure> {
    let session = context
        .check_cancelled()
        .and_then(|()| guarded("create", || viewer.implementation.create(&context)))
        .map_err(|error| viewer.failure(ViewerStage::Create, error))?;
    let mut live = LiveSession {
        session: Some(session),
        context,
    };
    let session = live.session.as_mut().expect("session was just created");
    live.context
        .check_cancelled()
        .and_then(|()| guarded("prepare", || session.prepare(input, &live.context)))
        .map_err(|error| viewer.failure(ViewerStage::Prepare, error))?;
    let document = live
        .context
        .check_cancelled()
        .and_then(|()| guarded("render", || session.render(input, &live.context)))
        .map_err(|error| viewer.failure(ViewerStage::Render, error))?;
    live.context
        .check_cancelled()
        .map_err(|error| viewer.failure(ViewerStage::Render, error))?;
    Ok((live, document))
}

fn guarded<T>(
    operation: &str,
    run: impl FnOnce() -> Result<T, ViewerError>,
) -> Result<T, ViewerError> {
    catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|_| {
        Err(ViewerError::Fault(format!(
            "panic during viewer {operation}"
        )))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Clone, Copy, Default)]
    enum Behavior {
        #[default]
        Accept,
        Decline,
        ProbeError,
        InitError,
        CreateError,
        PrepareError,
        PanicRender,
        PanicCleanup,
        UpdateError,
        CancelPrepare,
    }

    type Calls = Arc<Mutex<Vec<(String, &'static str, Option<RequestId>)>>>;

    #[derive(Clone)]
    struct Fake {
        spec: ViewerSpec,
        behavior: Behavior,
        calls: Calls,
    }

    impl Fake {
        fn new(calls: &Calls, id: &str, priority: i32, formats: Vec<Format>) -> Self {
            Self {
                spec: ViewerSpec {
                    id: id.into(),
                    title: id.into(),
                    priority,
                    class: ViewerClass::Builtin,
                    dependencies: vec![],
                    formats,
                },
                behavior: Behavior::default(),
                calls: Arc::clone(calls),
            }
        }

        fn note(&self, call: &'static str, request: Option<RequestId>) {
            self.calls
                .lock()
                .unwrap()
                .push((self.spec.id.clone(), call, request));
        }

        fn fail() -> ViewerError {
            ViewerError::Fault("synthetic failure".into())
        }
    }

    impl Viewer for Fake {
        fn spec(&self) -> &ViewerSpec {
            &self.spec
        }

        fn initialize(&self) -> Result<(), ViewerError> {
            self.note("initialize", None);
            match self.behavior {
                Behavior::InitError => Err(Self::fail()),
                _ => Ok(()),
            }
        }

        fn probe(&self, _probe: &Probe<'_>) -> Result<bool, ViewerError> {
            self.note("probe", None);
            match self.behavior {
                Behavior::Decline => Ok(false),
                Behavior::ProbeError => Err(Self::fail()),
                _ => Ok(true),
            }
        }

        fn create(&self, context: &SessionContext) -> Result<Box<dyn ViewerSession>, ViewerError> {
            self.note("create", Some(context.request()));
            if matches!(self.behavior, Behavior::CreateError) {
                return Err(Self::fail());
            }
            Ok(Box::new(self.clone()))
        }
    }

    impl ViewerSession for Fake {
        fn prepare(
            &mut self,
            _input: &ViewerInput<'_>,
            context: &SessionContext,
        ) -> Result<(), ViewerError> {
            self.note("prepare", Some(context.request()));
            match self.behavior {
                Behavior::PrepareError => Err(Self::fail()),
                Behavior::CancelPrepare => {
                    context.cancellation().store(true, Ordering::Release);
                    Ok(())
                }
                _ => Ok(()),
            }
        }

        fn render(
            &mut self,
            input: &ViewerInput<'_>,
            context: &SessionContext,
        ) -> Result<Document, ViewerError> {
            self.note("render", Some(context.request()));
            assert!(!matches!(self.behavior, Behavior::PanicRender));
            Ok(Document::text(format!(
                "{} {}",
                self.spec.id,
                input.prefix.len()
            )))
        }

        fn update(
            &mut self,
            _input: &ViewerInput<'_>,
            context: &SessionContext,
        ) -> Result<Option<Document>, ViewerError> {
            self.note("update", Some(context.request()));
            match self.behavior {
                Behavior::UpdateError => Err(Self::fail()),
                _ => Ok(Some(Document::text("updated".into()))),
            }
        }

        fn cleanup(&mut self, context: &SessionContext) {
            self.note("cleanup", Some(context.request()));
            assert!(!matches!(self.behavior, Behavior::PanicCleanup));
        }
    }

    fn registry(calls: &Calls) -> Registry {
        Registry::new(Arc::new(Fake::new(calls, "info", i32::MIN, vec![]))).unwrap()
    }

    fn options<'a>() -> OpenOptions<'a> {
        OpenOptions {
            limits: ProbeLimits {
                max_time: Duration::from_secs(5),
                ..ProbeLimits::default()
            },
            ..OpenOptions::default()
        }
    }

    fn input<'a>(path: &'a str, prefix: &'a [u8]) -> ViewerInput<'a> {
        ViewerInput {
            path: Path::new(path),
            kind: ItemKind::File,
            size: Some(prefix.len() as u64),
            prefix,
        }
    }

    fn request(generation: u64) -> RequestId {
        RequestId {
            window: 1,
            generation,
        }
    }

    fn cancel_token() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    fn recorded(calls: &Calls, viewer: &str, operation: &str) -> Vec<Option<RequestId>> {
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, call, _)| id == viewer && *call == operation)
            .map(|(_, _, request)| *request)
            .collect()
    }

    #[test]
    fn sessions_are_prepared_updated_and_released_by_generation() {
        let calls = Arc::default();
        let mut registry = registry(&calls);
        registry
            .register(Arc::new(Fake::new(&calls, "text", 8, vec![Format::File])))
            .unwrap();
        let input = input("example.txt", b"text");
        let mut first = registry
            .open(
                request(1),
                input,
                Route::Automatic,
                &options(),
                cancel_token(),
            )
            .unwrap();
        let second = registry
            .open(
                request(2),
                input,
                Route::Automatic,
                &options(),
                cancel_token(),
            )
            .unwrap();
        assert_eq!(first.document, Document::text("text 4".into()));
        assert_eq!(
            first.update(&input).unwrap(),
            Some(Document::text("updated".into()))
        );
        first.cancel();
        assert!(matches!(first.update(&input), Err(ViewerError::Cancelled)));
        drop(first);
        drop(second);
        assert_eq!(recorded(&calls, "text", "initialize"), [None]);
        for operation in ["create", "prepare", "render", "cleanup"] {
            assert_eq!(
                recorded(&calls, "text", operation),
                [Some(request(1)), Some(request(2))]
            );
        }
        assert_eq!(recorded(&calls, "text", "update"), [Some(request(1))]);
    }

    #[test]
    fn priority_sources_and_ids_determine_order_and_probe_faults_skip() {
        let calls = Arc::default();
        let mut registry = registry(&calls);
        for (id, priority, class, behavior) in [
            ("zzz", 15, ViewerClass::Builtin, Behavior::Decline),
            ("fault", 14, ViewerClass::Builtin, Behavior::ProbeError),
            ("aaa", 10, ViewerClass::Builtin, Behavior::Accept),
            (
                "provider-b",
                10,
                ViewerClass::External,
                Behavior::PanicRender,
            ),
            (
                "provider-a",
                10,
                ViewerClass::External,
                Behavior::ProbeError,
            ),
        ] {
            let mut viewer = Fake::new(&calls, id, priority, vec![Format::File]);
            viewer.spec.class = class;
            viewer.behavior = behavior;
            registry.register(Arc::new(viewer)).unwrap();
        }
        let opened = registry
            .open(
                request(1),
                input("a.txt", b"text"),
                Route::Automatic,
                &options(),
                cancel_token(),
            )
            .unwrap();
        assert_eq!(opened.choice.id, "provider-a");
        assert!(recorded(&calls, "provider-a", "probe").is_empty());
        assert_eq!(recorded(&calls, "zzz", "probe"), [None]);
        assert_eq!(recorded(&calls, "fault", "probe"), [None]);
        let menu: Vec<_> = opened
            .eligible
            .iter()
            .map(|choice| choice.id.as_str())
            .collect();
        assert_eq!(
            menu,
            ["zzz", "fault", "provider-a", "provider-b", "aaa", "info"]
        );
    }

    #[test]
    fn format_and_priority_overrides_preserve_named_availability() {
        let calls = Arc::default();
        let mut registry = registry(&calls);
        registry
            .register(Arc::new(Fake::new(
                &calls,
                "archive",
                1,
                vec![Format::Extension(".tar.gz".into())],
            )))
            .unwrap();
        let mut unavailable = Fake::new(&calls, "media", 15, vec![Format::File]);
        unavailable.spec.dependencies = vec!["codec".into()];
        registry.register(Arc::new(unavailable)).unwrap();
        registry
            .register(Arc::new(Fake::new(&calls, "forced", 20, vec![])))
            .unwrap();
        registry
            .register(Arc::new(Fake::new(&calls, "text", 5, vec![Format::File])))
            .unwrap();
        let file = input("Sample.TAR.GZ", b"archive");
        let overrides = BTreeMap::from([
            (
                "archive".into(),
                ViewerOverride {
                    priority: Some(9),
                    ..ViewerOverride::default()
                },
            ),
            (
                "text".into(),
                ViewerOverride {
                    enabled: Some(false),
                    ..ViewerOverride::default()
                },
            ),
        ]);
        let mut cfg = OpenOptions {
            overrides: &overrides,
            ..options()
        };
        let opened = registry
            .open(request(1), file, Route::Automatic, &cfg, cancel_token())
            .unwrap();
        assert_eq!(opened.choice.id, "archive");
        assert_eq!(
            opened
                .eligible
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            ["forced", "archive", "info"]
        );
        let forced = registry
            .open(
                request(2),
                file,
                Route::Named("forced"),
                &cfg,
                cancel_token(),
            )
            .unwrap();
        assert_eq!(forced.choice.id, "forced");
        assert!(recorded(&calls, "forced", "probe").is_empty());
        for id in ["media", "text", "other"] {
            assert!(matches!(
                registry.open(request(3), file, Route::Named(id), &cfg, cancel_token()),
                Err(ViewerError::Unavailable(_))
            ));
        }
        let dependency = BTreeSet::from(["codec".into()]);
        cfg.available_dependencies = &dependency;
        let reopened = registry
            .open(
                request(4),
                file,
                Route::Named("media"),
                &cfg,
                cancel_token(),
            )
            .unwrap();
        assert_eq!(reopened.choice.id, "media");
        let overrides = BTreeMap::from([(
            "archive".into(),
            ViewerOverride {
                formats: Some(vec![Format::Extension("txt".into())]),
                ..ViewerOverride::default()
            },
        )]);
        let cfg = OpenOptions {
            overrides: &overrides,
            ..options()
        };
        let reloaded = registry
            .open(request(5), file, Route::Automatic, &cfg, cancel_token())
            .unwrap();
        assert_eq!(reloaded.choice.id, "text");
    }

    #[test]
    fn signature_reads_share_budgets_and_render_retains_caller_prefix() {
        let calls = Arc::default();
        let mut registry = registry(&calls);
        let mut first = Fake::new(
            &calls,
            "first",
            2,
            vec![Format::Signature {
                offset: 0,
                bytes: b"abc".to_vec(),
            }],
        );
        first.behavior = Behavior::Decline;
        registry.register(Arc::new(first)).unwrap();
        registry
            .register(Arc::new(Fake::new(
                &calls,
                "second",
                1,
                vec![Format::Signature {
                    offset: 1,
                    bytes: b"bc".to_vec(),
                }],
            )))
            .unwrap();
        let file = input("unknown", b"abcdef");
        let mut cfg = options();
        cfg.limits.max_bytes = 4;
        let opened = registry
            .open(request(1), file, Route::Automatic, &cfg, cancel_token())
            .unwrap();
        assert_eq!(opened.choice.id, "info");
        cfg.limits.max_bytes = 5;
        let opened = registry
            .open(request(2), file, Route::Automatic, &cfg, cancel_token())
            .unwrap();
        assert_eq!(opened.choice.id, "second");
        assert_eq!(opened.document, Document::text("second 6".into()));
        cfg.limits.max_time = Duration::ZERO;
        let opened = registry
            .open(request(3), file, Route::Automatic, &cfg, cancel_token())
            .unwrap();
        assert_eq!(opened.choice.id, "info");
        assert_eq!(recorded(&calls, "first", "probe").len(), 2);
    }

    #[test]
    fn creation_fault_falls_back_without_disposing_an_uncreated_session() {
        let calls = Arc::default();
        let mut registry = registry(&calls);
        let mut viewer = Fake::new(&calls, "broken", 9, vec![Format::Extension("bad".into())]);
        viewer.behavior = Behavior::CreateError;
        registry.register(Arc::new(viewer)).unwrap();
        registry
            .register(Arc::new(Fake::new(&calls, "text", 1, vec![Format::File])))
            .unwrap();

        let failed = registry
            .open(
                request(1),
                input("a.bad", b"a"),
                Route::Automatic,
                &options(),
                cancel_token(),
            )
            .unwrap();
        assert_eq!(failed.choice.id, "info");
        assert_eq!(
            failed.fallback_from.as_ref().unwrap().stage,
            ViewerStage::Create
        );
        drop(failed);
        assert_eq!(recorded(&calls, "broken", "create"), [Some(request(1))]);
        for operation in ["prepare", "render", "cleanup"] {
            assert!(recorded(&calls, "broken", operation).is_empty());
        }
        assert_eq!(recorded(&calls, "info", "cleanup"), [Some(request(1))]);
        let next = registry
            .open(
                request(2),
                input("b.txt", b"b"),
                Route::Automatic,
                &options(),
                cancel_token(),
            )
            .unwrap();
        assert_eq!(next.choice.id, "text");
    }

    #[test]
    fn cleanup_panic_is_contained_on_cancel_and_drop_and_does_not_prevent_reuse() {
        let calls = Arc::default();
        let mut registry = registry(&calls);
        let mut viewer = Fake::new(&calls, "text", 1, vec![Format::File]);
        viewer.behavior = Behavior::PanicCleanup;
        registry.register(Arc::new(viewer)).unwrap();
        for generation in 1..=2 {
            let mut session = registry
                .open(
                    request(generation),
                    input("a.txt", b"a"),
                    Route::Automatic,
                    &options(),
                    cancel_token(),
                )
                .unwrap();
            assert_eq!(session.choice.id, "text");
            if generation == 1 {
                session.cancel();
            }
        }
        assert_eq!(recorded(&calls, "text", "initialize"), [None]);
        assert_eq!(
            recorded(&calls, "text", "cleanup"),
            [Some(request(1)), Some(request(2))]
        );
        assert!(recorded(&calls, "info", "create").is_empty());
    }

    #[test]
    fn selected_fault_goes_directly_to_fallback_and_disposes_session() {
        for (behavior, stage) in [
            (Behavior::PrepareError, ViewerStage::Prepare),
            (Behavior::PanicRender, ViewerStage::Render),
        ] {
            let calls = Arc::default();
            let mut registry = registry(&calls);
            let mut viewer = Fake::new(&calls, "broken", 9, vec![Format::File]);
            viewer.behavior = behavior;
            registry.register(Arc::new(viewer)).unwrap();
            registry
                .register(Arc::new(Fake::new(&calls, "other", 3, vec![Format::File])))
                .unwrap();
            let opened = registry
                .open(
                    request(1),
                    input("a.txt", b"text"),
                    Route::Automatic,
                    &options(),
                    cancel_token(),
                )
                .unwrap();
            assert_eq!(opened.choice.id, "info");
            assert_eq!(opened.fallback_from.unwrap().stage, stage);
            assert_eq!(recorded(&calls, "broken", "cleanup"), [Some(request(1))]);
            assert!(recorded(&calls, "other", "create").is_empty());
        }
    }

    #[test]
    fn update_fault_closes_renderer_and_emits_fallback_content() {
        let calls = Arc::default();
        let mut registry = registry(&calls);
        let mut viewer = Fake::new(&calls, "broken", 9, vec![Format::File]);
        viewer.behavior = Behavior::UpdateError;
        registry.register(Arc::new(viewer)).unwrap();
        let input = input("a.txt", b"text");
        let mut opened = registry
            .open(
                request(1),
                input,
                Route::Automatic,
                &options(),
                cancel_token(),
            )
            .unwrap();
        assert_eq!(
            opened.update(&input).unwrap(),
            Some(Document::text("info 4".into()))
        );
        assert_eq!(opened.choice.id, "info");
        assert_eq!(
            opened.fallback_from.as_ref().unwrap().stage,
            ViewerStage::Update
        );
        assert_eq!(recorded(&calls, "broken", "cleanup"), [Some(request(1))]);
        drop(opened);
        assert_eq!(recorded(&calls, "info", "cleanup"), [Some(request(1))]);
    }

    #[test]
    fn cancellation_closes_a_partially_prepared_session_without_fallback() {
        let calls = Arc::default();
        let mut registry = registry(&calls);
        let mut viewer = Fake::new(&calls, "interrupted", 9, vec![Format::File]);
        viewer.behavior = Behavior::CancelPrepare;
        registry.register(Arc::new(viewer)).unwrap();
        assert!(matches!(
            registry.open(
                request(1),
                input("a.txt", b"text"),
                Route::Automatic,
                &options(),
                cancel_token()
            ),
            Err(ViewerError::Cancelled)
        ));
        assert_eq!(
            recorded(&calls, "interrupted", "cleanup"),
            [Some(request(1))]
        );
        assert!(recorded(&calls, "interrupted", "render").is_empty());
        assert!(recorded(&calls, "info", "create").is_empty());
    }

    #[test]
    fn failed_replacement_preserves_registration_and_external_id_precedence() {
        let calls = Arc::default();
        let mut registry = registry(&calls);
        let built_in = Fake::new(&calls, "shared", 9, vec![Format::File]);
        registry.register(Arc::new(built_in.clone())).unwrap();
        let mut external = Fake::new(&calls, "shared", 9, vec![Format::File]);
        external.spec.class = ViewerClass::External;
        external.spec.title = "User viewer".into();
        external.behavior = Behavior::InitError;
        assert!(registry.register(Arc::new(external.clone())).is_err());
        let file = input("a.txt", b"text");
        let opened = registry
            .open(
                request(1),
                file,
                Route::Automatic,
                &options(),
                cancel_token(),
            )
            .unwrap();
        assert_eq!(opened.choice.title, "shared");
        external.behavior = Behavior::Accept;
        registry.register(Arc::new(external.clone())).unwrap();
        registry.register(Arc::new(built_in)).unwrap();
        assert!(registry.register(Arc::new(external)).is_err());
        let opened = registry
            .open(
                request(2),
                file,
                Route::Automatic,
                &options(),
                cancel_token(),
            )
            .unwrap();
        assert_eq!(opened.choice.title, "User viewer");
    }
}
