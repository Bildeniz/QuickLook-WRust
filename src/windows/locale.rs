pub(super) struct Labels {
    pub open: &'static str,
    pub pin: &'static str,
    pub unpin: &'static str,
    pub more: &'static str,
    pub heading: &'static str,
    pub content: &'static str,
    pub open_with: &'static str,
    pub copy_path: &'static str,
    pub share: &'static str,
    pub reload: &'static str,
    pub topmost: &'static str,
    pub restore: &'static str,
    pub maximize: &'static str,
    pub exit_fullscreen: &'static str,
    pub fullscreen: &'static str,
    pub close: &'static str,
    pub button_widths: [i32; 3],
}

impl Labels {
    pub(super) fn current() -> &'static Self {
        &ENGLISH
    }
}

static ENGLISH: Labels = Labels {
    open: "Open",
    pin: "Pin",
    unpin: "Unpin",
    more: "More",
    heading: "Preview",
    content: "Preview content",
    open_with: "Open with…",
    copy_path: "Copy path",
    share: "Share…",
    reload: "Reload",
    topmost: "Always on top",
    restore: "Restore size",
    maximize: "Maximize",
    exit_fullscreen: "Exit fullscreen",
    fullscreen: "Fullscreen",
    close: "Close",
    button_widths: [56, 58, 54],
};
