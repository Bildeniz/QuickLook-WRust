use super::*;
use windows_sys::Win32::UI::Controls::EM_SETLIMITTEXT;
use zeroize::Zeroizing;

pub(super) const UNLOCK: usize = 72;
impl PreviewWindow {
    pub fn prompt_active(&self) -> bool {
        self.state.prompt.get().is_some()
    }
    pub fn pdf_password(&self, page: u32) -> Option<super::super::pdf::Password> {
        if page == 0 {
            self.state.secret.take();
            return None;
        }
        self.state.secret.borrow().clone()
    }
    pub fn prompt(&self, title: &str, message: &str, origin: isize) {
        self.set_content(title, message);
        let s = &self.state;
        s.secret.take();
        let hwnd = s.hwnd.get();
        let mut children = [null_mut(); 3];
        let label = wide(message, false);
        // SAFETY: create and focus controls on their live parent thread.
        unsafe {
            for (i, (class, text, style)) in [
                (w!("STATIC"), label.as_ptr(), 0),
                (
                    w!("EDIT"),
                    w!(""),
                    WS_TABSTOP | WS_BORDER | (ES_PASSWORD | ES_AUTOHSCROLL) as u32,
                ),
                (
                    w!("BUTTON"),
                    w!("Unlock"),
                    WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let child = CreateWindowExW(
                    0,
                    class,
                    text,
                    WS_CHILD | style,
                    0,
                    0,
                    1,
                    1,
                    hwnd,
                    (70 + i) as _,
                    null_mut(),
                    null(),
                );
                if child.is_null() {
                    for c in &children[..i] {
                        DestroyWindow(*c);
                    }
                    self.set_content(title, "Password input unavailable.");
                    return;
                }
                children[i] = child;
                SendMessageW(child, WM_SETFONT, s.font.get() as usize, 1);
            }
            SendMessageW(children[1], EM_SETLIMITTEXT, 256, 0);
            s.prompt.set(Some(children));
            ShowWindow(s.controls.get().content, SW_HIDE);
            layout(hwnd, s);
            let previous = GetForegroundWindow();
            if previous != hwnd && previous as isize == origin && !previous.is_null() {
                SetForegroundWindow(hwnd);
                // The shell can still own keyboard input after asynchronous loading.
                // Share its input queue only for activation, never while waiting for input.
                if GetForegroundWindow() == previous {
                    use windows_sys::Win32::System::Threading::AttachThreadInput;
                    use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetActiveWindow;
                    let other = GetWindowThreadProcessId(previous, null_mut());
                    let current = GetCurrentThreadId();
                    if other != 0 && other != current && AttachThreadInput(current, other, 1) != 0 {
                        if GetForegroundWindow() == previous {
                            SetForegroundWindow(hwnd);
                            SetActiveWindow(hwnd);
                        }
                        AttachThreadInput(current, other, 0);
                    }
                }
            }
            if GetForegroundWindow() == hwnd {
                SetFocus(children[1]);
            }
            PostMessageW(hwnd, FOCUS_PASSWORD, children[1] as usize, 0);
        }
    }
}
pub(super) fn position(s: &WindowState, r: RECT) {
    let Some([label, input, button]) = s.prompt.get() else {
        return;
    };
    let px = |n| scaled(n, s.dpi.get());
    let width = (r.right - r.left).clamp(0, px(390));
    let x = (r.left + r.right - width) / 2;
    let y = ((r.top + r.bottom) / 2).max(r.top + px(30));
    let button_width = px(86).min(width);
    // SAFETY: these children belong to this window until close.
    unsafe {
        position_child(label, x, y - px(29), width, px(25), true);
        position_child(
            input,
            x,
            y,
            (width - button_width - px(8)).max(1),
            px(30),
            true,
        );
        position_child(
            button,
            x + width - button_width,
            y,
            button_width,
            px(30),
            true,
        );
    }
}
pub(super) fn close(s: &WindowState) {
    if let Some(children) = s.prompt.take() {
        // SAFETY: remove each owned control once on the window thread.
        unsafe {
            SetWindowTextW(children[1], w!(""));
            for child in children {
                DestroyWindow(child);
            }
            ShowWindow(s.controls.get().content, SW_SHOWNOACTIVATE);
        }
    }
}
pub(super) fn submit(s: &WindowState) {
    let Some([_, input, _]) = s.prompt.get() else {
        return;
    };
    let mut buf = Zeroizing::new([0u16; 257]);
    // SAFETY: the edit limit is 256 UTF-16 units plus a terminator.
    let len = unsafe { GetWindowTextW(input, buf.as_mut_ptr(), 257) };
    if len <= 0 {
        return;
    }
    if let Ok(value) = String::from_utf16(&buf[..len as usize]) {
        s.secret
            .replace(Some(std::sync::Arc::new(Zeroizing::new(value))));
        emit(s, |_| PreviewEvent::Unlock(s.request.get()));
    }
}
