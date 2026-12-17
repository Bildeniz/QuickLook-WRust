//! WebView2 is created asynchronously on the preview STA. All callbacks hold weak
//! session references so late completions cannot replace a newer selection.
use super::*;
use crate::windows::document::Page;
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    Win32::Foundation::{HWND as Handle, RECT as Bounds},
    core::{HSTRING, PCWSTR, PWSTR, Result as WinResult},
};
pub(super) struct Session {
    owner: std::rc::Weak<WindowState>,
    request: RequestId,
    controller: RefCell<Option<ICoreWebView2Controller>>,
    bounds: Cell<Bounds>,
    status: HWND,
}
impl Drop for Session {
    fn drop(&mut self) {
        if let Some(c) = self.controller.take() {
            // SAFETY: controller owned by this STA.
            unsafe {
                let _ = c.Close();
            }
        }
    }
}
impl Session {
    fn error(&self) {
        // SAFETY: live session owns status control via the parent window.
        unsafe {
            SetWindowTextW(
                self.status,
                w!("Preview unavailable. Check WebView2 or reopen as Text."),
            );
            ShowWindow(self.status, SW_SHOWNOACTIVATE);
        }
    }
    fn show(
        self: &Rc<Self>,
        c: ICoreWebView2Controller,
        env: ICoreWebView2Environment,
        page: Page,
    ) -> WinResult<()> {
        // SAFETY: COM objects and handler registrations remain on the preview thread.
        unsafe {
            self.controller.replace(Some(c.clone()));
            c.SetBounds(self.bounds.get())?;
            let v = c.CoreWebView2()?;
            let settings = v.Settings()?;
            let player = matches!(page, Page::Media(_));
            settings.SetIsScriptEnabled(player)?;
            settings.SetAreDevToolsEnabled(false)?;
            settings.SetAreDefaultContextMenusEnabled(false)?;
            settings.SetIsWebMessageEnabled(false)?;
            settings.SetAreHostObjectsAllowed(false)?;
            settings.SetAreDefaultScriptDialogsEnabled(false)?;
            let mut token = 0;
            if player {
                let weak = Rc::downgrade(self);
                v.add_DocumentTitleChanged(
                    &DocumentTitleChangedEventHandler::create(Box::new(move |view, _| {
                        if let Some(v) = view
                            && let Some(s) = weak.upgrade()
                            && let Some(state) = s.owner.upgrade()
                        {
                            let mut text = PWSTR::null();
                            v.DocumentTitle(&mut text)?;
                            match take_pwstr(text).as_str() {
                                "Ready" => {
                                    emit(&state, |_| PreviewEvent::MediaStatus(s.request, true))
                                }
                                "Unavailable" => {
                                    emit(&state, |_| PreviewEvent::MediaStatus(s.request, false))
                                }
                                _ => {}
                            }
                        }
                        Ok(())
                    })),
                    &mut token,
                )?;
            }
            v.add_NewWindowRequested(
                &NewWindowRequestedEventHandler::create(Box::new(|_, a| {
                    if let Some(a) = a {
                        a.SetHandled(true)?;
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let (target, mime) = match &page {
                Page::Media(_) => (
                    "https://preview.invalid/player.html",
                    "text/html; charset=utf-8",
                ),
                Page::Html(_) => (
                    "https://preview.invalid/document.html",
                    "text/html; charset=utf-8",
                ),
                Page::Pdf(_) => ("https://preview.invalid/document.pdf", "application/pdf"),
            };
            {
                use windows::Win32::UI::Shell::{SHCreateMemStream, SHCreateStreamOnFileEx};
                let mut media = None;
                let stream = match page {
                    Page::Media(p) => {
                        media = Some((p.path, p.len, p.mime));
                        SHCreateMemStream(Some(p.html.as_bytes()))
                            .ok_or_else(windows::core::Error::from_thread)?
                    }
                    Page::Html(html) => SHCreateMemStream(Some(html.as_bytes()))
                        .ok_or_else(windows::core::Error::from_thread)?,
                    Page::Pdf(path) => SHCreateStreamOnFileEx(
                        &HSTRING::from(path.as_os_str()),
                        0x40,
                        0,
                        false,
                        None,
                    )?,
                };
                v.AddWebResourceRequestedFilter(
                    &HSTRING::from("*"),
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                )?;
                v.add_WebResourceRequested(
                    &WebResourceRequestedEventHandler::create(Box::new(move |_, a| {
                        if let Some(a) = a {
                            let req = a.Request()?;
                            let mut uri = PWSTR::null();
                            req.Uri(&mut uri)?;
                            let uri = take_pwstr(uri);
                            let response = if uri == "https://preview.invalid/stream"
                                && let Some((path, len, kind)) = &media
                            {
                                media_response(&env, &req, path, *len, kind)?
                            } else if uri == target {
                                env.CreateWebResourceResponse(
                                    &stream,
                                    200,
                                    &HSTRING::from("OK"),
                                    &HSTRING::from(format!(
                                        "Content-Type: {mime}\r\nCache-Control: no-store"
                                    )),
                                )?
                            } else {
                                env.CreateWebResourceResponse(
                                    None,
                                    403,
                                    &HSTRING::from("Blocked"),
                                    PCWSTR::null(),
                                )?
                            };
                            a.SetResponse(&response)?;
                        }
                        Ok(())
                    })),
                    &mut token,
                )?;
            }
            let weak = Rc::downgrade(self);
            v.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, a| {
                    if let Some(a) = a {
                        let mut uri = PWSTR::null();
                        a.Uri(&mut uri)?;
                        let uri = take_pwstr(uri);
                        if uri.split('#').next() != Some(target) {
                            a.SetCancel(true)?;
                            let mut user = Default::default();
                            a.IsUserInitiated(&mut user)?;
                            if user.as_bool()
                                && let Ok(u) = url::Url::parse(&uri)
                                && matches!(u.scheme(), "http" | "https")
                                && u.host_str().is_some()
                                && let Some(session) = weak.upgrade()
                                && let Some(state) = session.owner.upgrade()
                            {
                                emit(&state, |_| {
                                    PreviewEvent::External(session.request, u.into())
                                });
                            }
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let weak = Rc::downgrade(self);
            v.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, a| {
                    if let Some(s) = weak.upgrade() {
                        let mut ok = Default::default();
                        if let Some(a) = a {
                            a.IsSuccess(&mut ok)?;
                        }
                        if ok.as_bool() {
                            ShowWindow(s.status, SW_HIDE);
                            if let Some(state) = s.owner.upgrade() {
                                emit(&state, |_| PreviewEvent::WebReady(s.request));
                            }
                        } else {
                            s.error();
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            c.SetIsVisible(true)?;
            v.Navigate(&HSTRING::from(target))
        }
    }
}
impl PreviewWindow {
    pub fn set_web(&self, title: &str, page: Page) {
        self.set_content(title, "Preparing document…");
        let state = &self.state;
        let session = Rc::new(Session {
            owner: Rc::downgrade(state),
            request: state.request.get(),
            controller: RefCell::new(None),
            bounds: Cell::default(),
            status: state.controls.get().content,
        });
        state.web.replace(Some(session.clone()));
        let hwnd = state.hwnd.get();
        let weak = Rc::downgrade(&session);
        let dir = std::env::var_os("QUICKLOOK_WRUST_DATA_DIR")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("LOCALAPPDATA")
                    .map(|s| std::path::PathBuf::from(s).join("RustyQuicklook"))
            })
            .unwrap_or_else(std::env::temp_dir)
            .join("WebView2");
        // SAFETY: creation starts on the existing STA. The weak reference guards the parent.
        unsafe {
            layout(hwnd, state);
            let handler =
                CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |hr, env| {
                    let Some(s) = weak.upgrade() else {
                        return Ok(());
                    };
                    if hr.is_err() || env.is_none() {
                        s.error();
                        return Ok(());
                    }
                    let environment = env.clone().unwrap();
                    let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                        move |hr, controller| {
                            if let Some(s) = weak.upgrade() {
                                if hr.is_err()
                                    || controller
                                        .is_none_or(|c| s.show(c, environment, page).is_err())
                                {
                                    s.error();
                                }
                            } else if let Some(c) = controller {
                                let _ = c.Close();
                            }
                            Ok(())
                        },
                    ));
                    if env
                        .unwrap()
                        .CreateCoreWebView2Controller(Handle(hwnd), &handler)
                        .is_err()
                    {
                        s.error()
                    }
                    Ok(())
                }));
            let options = CoreWebView2EnvironmentOptions::default();
            options.set_language("en-US".into());
            let options: ICoreWebView2EnvironmentOptions = options.into();
            if CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                &HSTRING::from(dir.as_os_str()),
                &options,
                &handler,
            )
            .is_err()
            {
                session.error();
            }
        }
    }
}
pub(super) fn position(s: &WindowState, r: RECT) {
    let Some(session) = s.web.borrow().clone() else {
        return;
    };
    let b = Bounds {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };
    session.bounds.set(b);
    if let Some(c) = session.controller.borrow().as_ref() {
        // SAFETY: update controller on its owner STA.
        unsafe {
            let _ = c.SetBounds(b);
        }
    }
}

pub(super) fn confirm(parent: HWND, u: String) {
    // SAFETY: invoked outside the WebView callback on the owning UI thread.
    unsafe {
        let prompt = wide(&format!("Open in your default browser?\n\n{u}"), false);
        if MessageBoxW(
            parent,
            prompt.as_ptr(),
            w!("External link"),
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_TOPMOST,
        ) == IDYES
        {
            windows_sys::Win32::UI::Shell::ShellExecuteW(
                null_mut(),
                w!("open"),
                wide(u.as_str(), false).as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            );
        }
    }
}

/// Pass a seekable file stream to WebView2, including the offset for a seek.
/// No media payload is buffered in the host.
fn media_response(
    env: &ICoreWebView2Environment,
    req: &ICoreWebView2WebResourceRequest,
    path: &std::path::Path,
    len: u64,
    kind: &str,
) -> WinResult<ICoreWebView2WebResourceResponse> {
    use windows::Win32::{System::Com::STREAM_SEEK_SET, UI::Shell::SHCreateStreamOnFileEx};
    // SAFETY: all COM objects are used on the preview STA. Each response owns
    // a separate read-only stream, so seeks cannot disturb a previous request.
    unsafe {
        let headers = req.Headers()?;
        let mut range = PWSTR::null();
        let start = if headers
            .GetHeader(&HSTRING::from("Range"), &mut range)
            .is_ok()
        {
            let header = take_pwstr(range);
            let Some(n) = header
                .strip_prefix("bytes=")
                .and_then(|v| v.split_once('-'))
                .and_then(|(v, _)| v.parse::<u64>().ok())
                .filter(|v| *v < len)
            else {
                return env.CreateWebResourceResponse(
                    None,
                    416,
                    &HSTRING::from("Range Not Satisfiable"),
                    &HSTRING::from(format!("Content-Range: bytes */{len}")),
                );
            };
            Some(n)
        } else {
            None
        };
        let mut fields = format!(
            "Content-Type: {kind}\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\nContent-Length: {}",
            len - start.unwrap_or(0)
        );
        let file = SHCreateStreamOnFileEx(&HSTRING::from(path.as_os_str()), 0x40, 0, false, None)?;
        let (status, reason) = if let Some(n) = start {
            file.Seek(n as i64, STREAM_SEEK_SET, None)?;
            fields.push_str(&format!("\r\nContent-Range: bytes {n}-{}/{len}", len - 1));
            (206, "Partial Content")
        } else {
            (200, "OK")
        };
        env.CreateWebResourceResponse(
            &file,
            status,
            &HSTRING::from(reason),
            &HSTRING::from(fields),
        )
    }
}
