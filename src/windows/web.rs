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
            settings.SetIsScriptEnabled(false)?;
            settings.SetAreDevToolsEnabled(false)?;
            settings.SetAreDefaultContextMenusEnabled(false)?;
            settings.SetIsWebMessageEnabled(false)?;
            settings.SetAreHostObjectsAllowed(false)?;
            settings.SetAreDefaultScriptDialogsEnabled(false)?;
            let mut token = 0;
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
                Page::Html(_) => (
                    "https://preview.invalid/document.html",
                    "text/html; charset=utf-8",
                ),
                Page::Pdf(_) => ("https://preview.invalid/document.pdf", "application/pdf"),
            };
            {
                use windows::Win32::UI::Shell::{SHCreateMemStream, SHCreateStreamOnFileEx};
                let stream = match page {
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
                            let response = if take_pwstr(uri) == target {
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
