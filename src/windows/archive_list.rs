//! Owner-data ListView. Windows requests text only for visible cells.
use super::*;
use crate::windows::archive::Tree;
use rusty_quicklook::archive::Kind;
use windows_sys::Win32::UI::{
    Controls::*,
    Input::KeyboardAndMouse::{GetFocus, VK_BACK},
};

pub(super) const LIST: usize = 50;
pub(super) const UP: usize = 51;
pub(super) const ROOT: usize = 52;
pub(super) const ENTER: usize = 53;
pub(super) struct Browser {
    list: HWND,
    tree: Tree,
    current: usize,
    title: String,
}

impl Browser {
    fn caption(&self) -> String {
        let mut path = vec![];
        let mut id = self.current;
        while id != 0 {
            path.push(self.tree.nodes[id].name.as_str());
            id = self.tree.nodes[id].parent;
        }
        path.reverse();
        if path.is_empty() {
            format!("{} · {}", self.title, self.tree.summary)
        } else {
            format!(
                "{} · {} · {}",
                path.join(" / "),
                self.title,
                self.tree.summary
            )
        }
    }
    fn cell(&self, row: usize, col: i32) -> String {
        if row == 0 && self.current != 0 {
            return if col == 0 { "..".into() } else { String::new() };
        }
        let parent = &self.tree.nodes[self.current];
        let Some(&index) = parent.children.get(row - usize::from(self.current != 0)) else {
            return String::new();
        };
        let node = &self.tree.nodes[index];
        match col {
            0 => node.name.clone(),
            1 => match node.kind {
                Kind::File => "File",
                Kind::Locked => "Encrypted",
                Kind::Folder => "Folder",
                Kind::Nested => "Archive",
                Kind::Link => "Link",
            }
            .into(),
            2 if node.kind != Kind::Folder => node.size.to_string(),
            _ => String::new(),
        }
    }
}

impl PreviewWindow {
    pub fn set_archive(&self, title: &str, tree: Tree) {
        self.set_content(title, &tree.summary);
        let state = &self.state;
        let hwnd = state.hwnd.get();
        // SAFETY: owner-thread creation. The parent owns the ListView, which
        // copies the column labels before each synchronous send returns.
        unsafe {
            let init = INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            InitCommonControlsEx(&init);
            let list = CreateWindowExW(
                0,
                WC_LISTVIEWW,
                w!("Archive contents"),
                WS_CHILD
                    | WS_TABSTOP
                    | LVS_REPORT
                    | LVS_OWNERDATA
                    | LVS_SINGLESEL
                    | LVS_SHOWSELALWAYS
                    | LVS_NOSORTHEADER,
                0,
                0,
                1,
                1,
                hwnd,
                LIST as _,
                null_mut(),
                null(),
            );
            if list.is_null() {
                self.set_content(title, "Archive list unavailable.");
                return;
            }
            SendMessageW(list, LVM_SETUNICODEFORMAT, 1, 0);
            SendMessageW(
                list,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                0,
                (LVS_EX_DOUBLEBUFFER | LVS_EX_FULLROWSELECT) as isize,
            );
            for (i, label) in ["Name", "Type", "Size (bytes)"].iter().enumerate() {
                let mut label = wide(label, false);
                let col = LVCOLUMNW {
                    mask: LVCF_TEXT | LVCF_WIDTH,
                    pszText: label.as_mut_ptr(),
                    cx: 100,
                    ..Default::default()
                };
                SendMessageW(list, LVM_INSERTCOLUMNW, i, (&raw const col) as isize);
            }
            ShowWindow(state.controls.get().content, SW_HIDE);
            state.browser.replace(Some(Browser {
                list,
                tree,
                current: 0,
                title: title.into(),
            }));
            layout(hwnd, state);
            refresh(state);
            ShowWindow(list, SW_SHOWNOACTIVATE);
            if GetForegroundWindow() == hwnd {
                SetFocus(list);
            }
        }
    }

    pub fn archive_focused(&self) -> bool {
        // SAFETY: queried only on the window owner thread.
        self.state
            .browser
            .borrow()
            .as_ref()
            .is_some_and(|b| unsafe { GetFocus() == b.list })
    }
}

pub(super) fn close(state: &WindowState) {
    let old = state.browser.take();
    if let Some(b) = old {
        // SAFETY: detach first so notifications during destruction are ignored.
        unsafe {
            DestroyWindow(b.list);
            ShowWindow(state.controls.get().content, SW_SHOWNOACTIVATE);
        }
    }
}
pub(super) fn position(state: &WindowState, rect: RECT) {
    let Some(list) = state.browser.borrow().as_ref().map(|b| b.list) else {
        return;
    };
    let px = |x| scaled(x, state.dpi.get());
    let w = rect.right - rect.left;
    // SAFETY: all layout messages target this window's live child.
    unsafe {
        MoveWindow(list, rect.left, rect.top, w, rect.bottom - rect.top, 1);
        SendMessageW(list, WM_SETFONT, state.content_font.get() as usize, 0);
        let palette = state.palette.get();
        let bg = palette.map_or_else(|| GetSysColor(COLOR_WINDOW), |p| p.canvas);
        let fg = palette.map_or_else(|| GetSysColor(COLOR_WINDOWTEXT), |p| p.text);
        for (msg, color) in [
            (LVM_SETBKCOLOR, bg),
            (LVM_SETTEXTBKCOLOR, bg),
            (LVM_SETTEXTCOLOR, fg),
        ] {
            SendMessageW(list, msg, 0, color as isize);
        }
        for (idx, width) in [(w - px(265)).max(px(110)), px(105), px(135)]
            .into_iter()
            .enumerate()
        {
            SendMessageW(list, LVM_SETCOLUMNWIDTH, idx, width as isize);
        }
    }
}

fn refresh(state: &WindowState) {
    let Some((list, count, title)) = state.browser.borrow().as_ref().map(|b| {
        (
            b.list,
            b.tree.nodes[b.current].children.len() + usize::from(b.current != 0),
            b.caption(),
        )
    }) else {
        return;
    };
    // SAFETY: no mutable tree borrow remains across synchronous display callbacks.
    unsafe {
        SetWindowTextW(state.controls.get().heading, wide(&title, false).as_ptr());
        SendMessageW(list, LVM_SETITEMCOUNT, count, 0);
        let item = LVITEMW {
            state: LVIS_SELECTED | LVIS_FOCUSED,
            stateMask: LVIS_SELECTED | LVIS_FOCUSED,
            ..Default::default()
        };
        SendMessageW(list, LVM_SETITEMSTATE, 0, (&raw const item) as isize);
        SendMessageW(list, LVM_ENSUREVISIBLE, 0, 0);
        InvalidateRect(list, null(), 0);
    }
}
pub(super) fn command(state: &WindowState, id: usize) {
    let Some(list) = state.browser.borrow().as_ref().map(|b| b.list) else {
        return;
    };
    // SAFETY: the selected index is queried synchronously and checked below.
    let row = unsafe { SendMessageW(list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize) };
    {
        let mut slot = state.browser.borrow_mut();
        let Some(b) = slot.as_mut() else { return };
        let node = &b.tree.nodes[b.current];
        b.current = match id {
            ROOT => 0,
            UP => node.parent,
            ENTER if row == 0 && b.current != 0 => node.parent,
            ENTER if row >= 0 => {
                let Some(&idx) = node
                    .children
                    .get(row as usize - usize::from(b.current != 0))
                else {
                    return;
                };
                if !b.tree.nodes[idx].folder() {
                    return;
                }
                idx
            }
            _ => return,
        };
    }
    refresh(state);
}

pub(super) unsafe fn notify(state: &WindowState, l: LPARAM) -> bool {
    let Some(list) = state.browser.borrow().as_ref().map(|b| b.list) else {
        return false;
    };
    // SAFETY: WM_NOTIFY contains an NMHDR followed by the type-specific data.
    unsafe {
        let hdr = &*(l as *const NMHDR);
        if hdr.hwndFrom != list {
            return false;
        }
        match hdr.code {
            LVN_GETDISPINFOW => {
                let item = &mut (*(l as *mut NMLVDISPINFOW)).item;
                if item.mask & LVIF_TEXT != 0
                    && item.iItem >= 0
                    && !item.pszText.is_null()
                    && item.cchTextMax > 0
                {
                    let slot = state.browser.borrow();
                    let Some(b) = slot.as_ref() else { return false };
                    let cell = b.cell(item.iItem as usize, item.iSubItem);
                    let mut written = 0;
                    for c in cell.chars() {
                        if written + c.len_utf16() >= item.cchTextMax as usize {
                            break;
                        }
                        for unit in c.encode_utf16(&mut [0; 2]) {
                            item.pszText.add(written).write(*unit);
                            written += 1;
                        }
                    }
                    item.pszText.add(written).write(0);
                }
            }
            LVN_ITEMACTIVATE => command(state, ENTER),
            LVN_KEYDOWN if (*(l as *const NMLVKEYDOWN)).wVKey == VK_BACK => command(state, UP),
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_quicklook::archive::Listing;
    #[test]
    fn owner_data_returns_unicode_cells_and_releases_the_tree() {
        let tree = Tree::build(
            Listing {
                items: vec![("Türkçe/🎵.txt".into(), 42, Kind::File)],
                ..Default::default()
            },
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let ui = PreviewWindow::create(0, 22, tx, PreviewOptions::default()).unwrap();
        ui.set_archive("Docs.zip", tree);
        let state = &ui.state;
        let list = state.browser.borrow().as_ref().unwrap().list;
        let read = |row, col| {
            let mut info = NMLVDISPINFOW::default();
            let mut buf = [0u16; 64];
            info.hdr.hwndFrom = list;
            info.hdr.code = LVN_GETDISPINFOW;
            info.item.mask = LVIF_TEXT;
            info.item.iItem = row;
            info.item.iSubItem = col;
            info.item.pszText = buf.as_mut_ptr();
            info.item.cchTextMax = 64;
            // SAFETY: the window and display buffer belong to this test thread.
            unsafe {
                SendMessageW(state.hwnd.get(), WM_NOTIFY, LIST, (&raw mut info) as isize);
            }
            String::from_utf16_lossy(&buf[..buf.iter().position(|u| *u == 0).unwrap()])
        };
        assert_eq!(read(0, 0), "Türkçe");
        command(state, ENTER);
        assert_eq!(read(0, 0), "..");
        assert_eq!(read(1, 0), "🎵.txt");
        assert_eq!(read(1, 2), "42");
        command(state, UP);
        assert_eq!(read(0, 1), "Folder");
        ui.set_content("New", "replacement");
        assert!(state.browser.borrow().is_none());
    }
}
