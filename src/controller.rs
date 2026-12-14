use std::{collections::BTreeMap, path::PathBuf};

pub type WindowId = u64;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequestId {
    pub window: WindowId,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenMode {
    Toggle,
    Switch,
    Invoke,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Change {
    None,
    Close(WindowId),
    Load { request: RequestId, path: PathBuf },
}

#[derive(Debug)]
struct Preview {
    path: PathBuf,
    generation: u64,
    ready: bool,
    pinned: bool,
}

#[derive(Default)]
pub struct Controller {
    previews: BTreeMap<WindowId, Preview>,
    active: Option<WindowId>,
    next_window: WindowId,
}

impl Controller {
    pub fn active(&self) -> Option<WindowId> {
        self.active
    }

    pub fn path(&self, window: WindowId) -> Option<&std::path::Path> {
        self.previews
            .get(&window)
            .map(|preview| preview.path.as_path())
    }

    pub fn accepts(&self, request: RequestId) -> bool {
        self.previews
            .get(&request.window)
            .is_some_and(|preview| preview.generation == request.generation)
    }

    pub fn finish(&mut self, request: RequestId) -> bool {
        if !self.accepts(request) {
            return false;
        }
        let preview = self.previews.get_mut(&request.window);
        if let Some(preview) = preview {
            preview.ready = true;
        }
        true
    }

    pub fn is_ready(&self, window: WindowId) -> bool {
        self.previews.get(&window).is_some_and(|p| p.ready)
    }

    pub fn is_pinned(&self, window: WindowId) -> bool {
        self.previews.get(&window).is_some_and(|p| p.pinned)
    }

    pub fn open(&mut self, mode: OpenMode, path: Option<PathBuf>) -> Change {
        let Some(path) = path else {
            if mode == OpenMode::Toggle {
                return self.close_active();
            }
            return Change::None;
        };
        if let Some(window) = self.active {
            if self.path(window) == Some(path.as_path()) {
                return if mode == OpenMode::Toggle {
                    self.close_active()
                } else {
                    Change::None
                };
            }
            if let Some(preview) = self.previews.get_mut(&window) {
                preview.path = path;
                return load(window, preview);
            }
        }
        if mode == OpenMode::Switch {
            return Change::None;
        }
        self.next_window += 1;
        let window = self.next_window;
        let mut preview = Preview {
            path,
            generation: 0,
            ready: false,
            pinned: false,
        };
        let change = load(window, &mut preview);
        self.previews.insert(window, preview);
        self.active = Some(window);
        change
    }

    pub fn reload(&mut self, window: WindowId) -> Change {
        self.previews
            .get_mut(&window)
            .map_or(Change::None, |preview| load(window, preview))
    }

    pub fn pin(&mut self, window: WindowId) -> bool {
        let Some(preview) = self.previews.get_mut(&window) else {
            return false;
        };
        preview.pinned = !preview.pinned;
        if preview.pinned && self.active == Some(window) {
            self.active = None;
        } else if !preview.pinned && self.active.is_none() {
            self.active = Some(window);
        }
        preview.pinned
    }

    pub fn close(&mut self, window: WindowId) -> Change {
        if self.previews.remove(&window).is_none() {
            return Change::None;
        }
        if self.active == Some(window) {
            self.active = None;
        }
        Change::Close(window)
    }

    pub fn close_active(&mut self) -> Change {
        self.active
            .map_or(Change::None, |window| self.close(window))
    }
}

fn load(window: WindowId, preview: &mut Preview) -> Change {
    preview.generation += 1;
    preview.ready = false;
    Change::Load {
        request: RequestId {
            window,
            generation: preview.generation,
        },
        path: preview.path.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(controller: &mut Controller, path: &str) -> RequestId {
        match controller.open(OpenMode::Invoke, Some(PathBuf::from(path))) {
            Change::Load { request, .. } => request,
            other => panic!("unexpected result {other:?}"),
        }
    }

    #[test]
    fn replacing_or_closing_rejects_the_old_completion() {
        let mut controller = Controller::default();
        let a = open(&mut controller, "a.txt");
        let b = open(&mut controller, "b.txt");
        assert_eq!(a.window, b.window);
        assert!(!controller.finish(a));
        assert!(controller.finish(b));
        controller.close(b.window);
        assert_eq!(controller.close(b.window), Change::None);
        assert!(!controller.finish(b));
    }

    #[test]
    fn pin_detaches_and_reload_only_invalidates_that_window() {
        let mut controller = Controller::default();
        let a = open(&mut controller, "a.txt");
        assert!(controller.pin(a.window));
        let b = open(&mut controller, "b.txt");
        assert_ne!(a.window, b.window);
        controller.reload(a.window);
        assert!(!controller.accepts(a));
        assert!(controller.accepts(b));
        controller.close(b.window);
        assert_eq!(
            controller.path(a.window),
            Some(std::path::Path::new("a.txt"))
        );
    }

    #[test]
    fn toggle_and_switch_obey_the_active_slot() {
        let mut controller = Controller::default();
        assert_eq!(
            controller.open(OpenMode::Switch, Some("a".into())),
            Change::None
        );
        let a = open(&mut controller, "a");
        assert_eq!(
            controller.open(OpenMode::Toggle, Some("a".into())),
            Change::Close(a.window)
        );
        let b = open(&mut controller, "b");
        assert_eq!(
            controller.open(OpenMode::Toggle, None),
            Change::Close(b.window)
        );
    }

    #[test]
    fn close_before_content_and_reload_during_load_invalidate_the_generation() {
        let mut controller = Controller::default();
        let first = open(&mut controller, "loading.txt");
        assert!(!controller.is_ready(first.window));
        let Change::Load {
            request: after_reload,
            ..
        } = controller.reload(first.window)
        else {
            panic!("reload must supersede an in-flight request");
        };
        assert!(!controller.finish(first));
        assert_ne!(first, after_reload);
        assert_eq!(controller.close(first.window), Change::Close(first.window));
        assert_eq!(controller.close(first.window), Change::None);
        assert!(!controller.finish(after_reload));
    }
}
