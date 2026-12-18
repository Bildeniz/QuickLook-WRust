//! Render one page on a worker, keeping WinRT handles out of window state.
use super::{design::Image, shell_art::Bitmap, viewers::MenuAction};
use pdfium_render::prelude::{PdfBitmapFormat, PdfRenderConfig, Pdfium};
use rusty_quicklook::sdk::{Action, NavigationTarget};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use windows::{
    Data::Pdf::{PdfDocument, PdfPageRenderOptions},
    Storage::{
        StorageFile,
        Streams::{DataReader, InMemoryRandomAccessStream},
    },
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::HSTRING,
};

fn load_pdfium() -> Option<Pdfium> {
    use sha2::{Digest, Sha256};
    use std::os::windows::fs::OpenOptionsExt;
    let dll = std::env::current_exe()
        .ok()?
        .parent()?
        .join("runtimes/pdfium/pdfium.dll");
    let mut file = std::fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&dll)
        .ok()?;
    if file.metadata().ok()?.len() != 8073216 {
        return None;
    }
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).ok()?;
    if format!("{:x}", hash.finalize())
        != "6cf559f7cfc9b780802a2416494b3b3043f67be8e09b08037a3b35e6a7002f8b"
    {
        return None;
    }
    Some(Pdfium::new(Pdfium::bind_to_library(dll).ok()?))
}

fn draw_pdfium(doc: &pdfium_render::prelude::PdfDocument, number: u32) -> Option<(Bitmap, u32)> {
    let total = u32::try_from(doc.pages().len()).ok()?;
    if !(1..=total).contains(&number) {
        return None;
    }
    let page = doc.pages().get((number - 1) as i32).ok()?;
    let (w, h) = (page.width().value, page.height().value);
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let dim = |n: f32| (n / w.max(h) * 1280.0).round().clamp(1.0, 1280.0) as i32;
    let config = PdfRenderConfig::new()
        .set_target_size(dim(w), dim(h))
        .set_format(PdfBitmapFormat::BGRA)
        .set_reverse_byte_order(false);
    let pixels = page.render_with_config(&config).ok()?;
    let (width, height) = (pixels.width() as u32, pixels.height() as u32);
    if width.max(height) > 1280 {
        return None;
    }
    let bgra = pixels.as_raw_bytes();
    if bgra.len() != crate::thumbnail::image_size(width, height)? {
        return None;
    }
    Some((
        Bitmap {
            width,
            height,
            bgra,
            thumbnail: true,
        },
        total,
    ))
}

pub type Password = std::sync::Arc<zeroize::Zeroizing<String>>;
const LOCKED: u32 = u32::MAX;
pub enum Preview {
    Page(Image, u32),
    Locked,
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: this balances the successful worker-thread initialization.
        unsafe { RoUninitialize() }
    }
}
fn draw(path: &Path, number: u32) -> Option<(Bitmap, u32)> {
    // SAFETY: no apartment objects leave this function.
    unsafe {
        RoInitialize(RO_INIT_MULTITHREADED).ok()?;
    }
    let _apt = Apartment;
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))
        .ok()?
        .join()
        .ok()?;
    let doc = PdfDocument::LoadFromFileAsync(&file).ok()?.join().ok()?;
    let total = doc.PageCount().ok()?;
    if number == 0 || number > total {
        return None;
    }
    let page = doc.GetPage(number - 1).ok()?;
    let size = page.Size().ok()?;
    if !(size.Width > 0.0 && size.Height > 0.0) {
        return None;
    }
    let scale = 1280.0 / size.Width.max(size.Height);
    let opts = PdfPageRenderOptions::new().ok()?;
    // Avoid compressing and then decompressing PNG on every navigation.
    opts.SetBitmapEncoderId(windows::Graphics::Imaging::BitmapEncoder::BmpEncoderId().ok()?)
        .ok()?;
    opts.SetDestinationWidth((size.Width * scale).round() as u32)
        .ok()?;
    opts.SetDestinationHeight((size.Height * scale).round() as u32)
        .ok()?;
    let stream = InMemoryRandomAccessStream::new().ok()?;
    page.RenderWithOptionsToStreamAsync(&stream, &opts)
        .ok()?
        .join()
        .ok()?;
    page.Close().ok()?;
    let length = u32::try_from(stream.Size().ok()?).ok()?;
    if length > 10 * 1024 * 1024 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
    if reader.LoadAsync(length).ok()?.join().ok()? != length {
        return None;
    }
    let mut bytes = vec![0; length as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    let pixels = image::load_from_memory(&bytes).ok()?.into_rgba8();
    let (width, height) = pixels.dimensions();
    let mut bgra = pixels.into_raw();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        px[3] = 255;
    }
    let bitmap = Bitmap {
        width,
        height,
        bgra,
        thumbnail: true,
    };

    Some((bitmap, total))
}

use std::{
    cell::RefCell,
    io::{self, Read, Write},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        process::CommandExt,
    },
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

fn word(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}
/// The WinRT renderer retains a large graphics cache even after releasing the
/// document. Give each render lane a disposable helper, with a short idle lease.
/// Pass the bounded UTF-8 password through inherited stdin only.
pub fn serve() -> io::Result<()> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut r = io::stdin().lock();
        while let Ok(length @ 1..=32768) = word(&mut r) {
            let Ok(page) = word(&mut r) else { break };
            let mut bytes = vec![0; length as usize * 2];
            if r.read_exact(&mut bytes).is_err() {
                break;
            }
            let path = std::ffi::OsString::from_wide(
                &bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(u16::from_le_bytes)
                    .collect::<Vec<_>>(),
            );
            let Ok(size @ 0..=1024) = word(&mut r) else {
                break;
            };
            let mut secret = zeroize::Zeroizing::new(vec![0; size as usize]);
            if r.read_exact(&mut secret).is_err() {
                break;
            }
            if tx.send((path, page, secret)).is_err() {
                break;
            }
        }
    });
    let engine = load_pdfium();
    let mut out = io::stdout().lock();
    while let Ok((path, page, secret)) = rx.recv_timeout(Duration::from_secs(3)) {
        let result = match &engine {
            Some(engine) => {
                use pdfium_render::prelude::{PdfiumError, PdfiumInternalError};
                let Ok(s) = std::str::from_utf8(&secret) else {
                    break;
                };
                if s.contains('\0') {
                    break;
                }
                match engine.load_pdf_from_file(Path::new(&path), (!s.is_empty()).then_some(s)) {
                    Ok(doc) => draw_pdfium(&doc, page),
                    Err(PdfiumError::PdfiumLibraryInternalError(
                        PdfiumInternalError::PasswordError,
                    )) => {
                        out.write_all(&LOCKED.to_le_bytes())?;
                        out.flush()?;
                        continue;
                    }
                    Err(_) => None,
                }
            }
            None => draw(Path::new(&path), page),
        };
        let Some((bitmap, total)) = result else {
            out.write_all(&0u32.to_le_bytes())?;
            out.flush()?;
            break;
        };
        for n in [total, bitmap.width, bitmap.height] {
            out.write_all(&n.to_le_bytes())?
        }
        out.write_all(&bitmap.bgra)?;
        out.flush()?;
    }
    Ok(())
}

struct Renderer {
    child: Child,
    replies: mpsc::Receiver<Option<Preview>>,
}
impl Drop for Renderer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn reply(input: &mut impl Read) -> Option<Preview> {
    let total = word(input).ok()?;
    if total == LOCKED {
        return Some(Preview::Locked);
    }
    if total == 0 {
        return None;
    }
    let width = word(input).ok()?;
    let height = word(input).ok()?;
    if width.max(height) > 1280 {
        return None;
    }
    let mut bgra = vec![0; crate::thumbnail::image_size(width, height)?];
    input.read_exact(&mut bgra).ok()?;
    let bitmap = Bitmap {
        width,
        height,
        bgra,
        thumbnail: true,
    };
    Some(Preview::Page(
        Image {
            frames: vec![(0, bitmap)],
            metadata: String::new(),
            loops: 0,
            opaque: true,
        },
        total,
    ))
}
impl Renderer {
    fn start() -> Option<Self> {
        let mut child = Command::new(std::env::current_exe().ok()?)
            .arg("--internal-pdf-worker")
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut pipe = child.stdout.take()?;
        let (tx, replies) = mpsc::sync_channel(1);
        let renderer = Self { child, replies };
        std::thread::Builder::new()
            .name("pdf-page".into())
            .spawn(move || {
                loop {
                    let page = reply(&mut pipe);
                    let eof = page.is_none();
                    if tx.send(page).is_err() || eof {
                        break;
                    }
                }
            })
            .ok()?;
        Some(renderer)
    }
    fn send(&mut self, request: &[u8]) -> bool {
        self.child.try_wait().is_ok_and(|s| s.is_none())
            && self
                .child
                .stdin
                .as_mut()
                .is_some_and(|pipe| pipe.write_all(request).is_ok())
    }
}
thread_local! {static RENDERER:RefCell<Option<Renderer>>=const{RefCell::new(None)};}
pub fn render(path: &Path, number: u32, password: &str, cancel: &AtomicBool) -> Option<Preview> {
    let path: Vec<_> = path.as_os_str().encode_wide().collect();
    if path.len() > 32768 || cancel.load(Ordering::Relaxed) {
        return None;
    }
    if password.len() > 1024 {
        return None;
    }
    let mut req = zeroize::Zeroizing::new(Vec::with_capacity(12 + path.len() * 2 + password.len()));
    req.extend((path.len() as u32).to_le_bytes());
    req.extend(number.to_le_bytes());
    req.extend(path.into_iter().flat_map(u16::to_le_bytes));
    req.extend((password.len() as u32).to_le_bytes());
    req.extend_from_slice(password.as_bytes());
    RENDERER.with(|slot| {
        let mut renderer = slot.take();
        if !renderer.as_mut().is_some_and(|r| r.send(&req)) {
            renderer = Some(Renderer::start()?);
            if !renderer.as_mut()?.send(&req) {
                return None;
            }
        }
        let limit = Instant::now() + Duration::from_secs(5);
        while Instant::now() < limit && !cancel.load(Ordering::Relaxed) {
            match renderer
                .as_ref()?
                .replies
                .recv_timeout(Duration::from_millis(15))
            {
                Ok(Some(page)) => {
                    slot.replace(renderer);
                    return Some(page);
                }
                Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        None
    })
}
#[test]
fn invalid_page_envelope() {
    for size in [0u32, 1281, u32::MAX] {
        let buf = [1, size, 1]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        assert!(reply(&mut buf.as_slice()).is_none());
    }
}
pub fn actions(n: u32, total: u32) -> Vec<MenuAction> {
    let mut items = vec![];
    for (number, label) in [
        (n.saturating_sub(1), "Previous page\tPgUp"),
        (n.saturating_add(1), "Next page\tPgDn"),
    ] {
        if (1..=total).contains(&number) {
            items.push(MenuAction {
                label: label.into(),
                action: Action::Navigate {
                    target: NavigationTarget::Page { number },
                },
            })
        }
    }
    items.push(MenuAction {
        label: "Full PDF reader…".into(),
        action: Action::Reopen {
            viewer: "builtin.pdf".into(),
        },
    });
    items
}
