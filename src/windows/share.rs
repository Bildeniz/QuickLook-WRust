use std::io;
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use windows::ApplicationModel::DataTransfer::{
    DataPackageOperation, DataRequest, DataRequestedEventArgs, DataTransferManager,
};
use windows::Foundation::TypedEventHandler;
use windows::Storage::{IStorageItem, StorageFile};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::Shell::IDataTransferManagerInterop;
use windows::core::{HSTRING, Interface, factory};
use windows_collections::IIterable;
use windows_future::AsyncOperationCompletedHandler;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

const WAITING: u8 = 0;
const REQUESTED: u8 = 1;
const CLOSED: u8 = 2;

/// Owns the one-shot data request registration on the preview's UI thread.
/// Drop it before changing the target, reopening Share, or destroying the window.
#[must_use]
pub struct ShareRequest {
    manager: DataTransferManager,
    token: i64,
    state: Arc<AtomicU8>,
    _apartment: Apartment,
}

/// Display Windows Share on a preview HWND and provide the selected file on demand.
pub fn show(hwnd: isize, path: &Path) -> io::Result<ShareRequest> {
    // SAFETY: the window APIs take a handle value and accept a null process-ID output.
    // The thread match also prohibits associating the registration with an unrelated HWND.
    if unsafe { GetWindowThreadProcessId(hwnd as _, null_mut()) != GetCurrentThreadId() } {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Share requires a preview window owned by the calling thread",
        ));
    }

    let path = std::path::absolute(path)?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Share requires a file path"))?;
    let title = HSTRING::from_wide(&name.encode_wide().collect::<Vec<_>>());
    let path = HSTRING::from_wide(&path.as_os_str().encode_wide().collect::<Vec<_>>());
    let apartment = Apartment::enter()?;
    let interop =
        factory::<DataTransferManager, IDataTransferManagerInterop>().map_err(io::Error::other)?;
    let hwnd = HWND(hwnd as _);
    // SAFETY: hwnd belongs to the calling UI thread, and this is the corresponding
    // WinRT class activation factory.
    let manager =
        unsafe { interop.GetForWindow::<DataTransferManager>(hwnd) }.map_err(io::Error::other)?;
    let state = Arc::new(AtomicU8::new(WAITING));
    let callback_state = Arc::clone(&state);
    let handler =
        TypedEventHandler::<DataTransferManager, DataRequestedEventArgs>::new(move |_, args| {
            let Some(args) = args.as_ref() else {
                return Ok(());
            };
            let request = args.Request()?;
            if callback_state
                .compare_exchange(WAITING, REQUESTED, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return fail(&request, "Select Share again to send the current file.");
            }
            if begin_transfer(&request, &path, &title, Arc::clone(&callback_state)).is_err() {
                fail(
                    &request,
                    "Windows could not open the selected file for sharing.",
                )?;
            }
            Ok(())
        });
    let token = manager.DataRequested(&handler).map_err(io::Error::other)?;
    let registration = ShareRequest {
        manager,
        token,
        state,
        _apartment: apartment,
    };
    // SAFETY: the source registration is active and tied to this validated HWND.
    unsafe { interop.ShowShareUIForWindow(hwnd) }.map_err(io::Error::other)?;
    Ok(registration)
}

impl Drop for ShareRequest {
    fn drop(&mut self) {
        self.state.store(CLOSED, Ordering::Release);
        let _ = self.manager.RemoveDataRequested(self.token);
    }
}

fn begin_transfer(
    request: &DataRequest,
    path: &HSTRING,
    title: &HSTRING,
    state: Arc<AtomicU8>,
) -> windows::core::Result<()> {
    let operation = StorageFile::GetFileFromPathAsync(path)?;
    let deferral = request.GetDeferral()?;
    let complete = deferral.clone();
    let completed_request = request.clone();
    let title = title.clone();
    let handler = AsyncOperationCompletedHandler::<StorageFile>::new(move |sender, _| {
        if state.load(Ordering::Acquire) == CLOSED {
            let _ = fail(&completed_request, "The selected preview has closed.");
        } else {
            let result = sender.ok().and_then(|operation| operation.GetResults());
            if result
                .and_then(|file| set_data(&completed_request, &title, file))
                .is_err()
            {
                let _ = fail(
                    &completed_request,
                    "Windows could not open the selected file for sharing.",
                );
            }
        }
        let _ = complete.Complete();
        Ok(())
    });
    if operation.SetCompleted(&handler).is_err() {
        let _ = fail(
            request,
            "Windows could not open the selected file for sharing.",
        );
        let _ = deferral.Complete();
    }
    Ok(())
}

fn set_data(
    request: &DataRequest,
    title: &HSTRING,
    file: StorageFile,
) -> windows::core::Result<()> {
    let item: IStorageItem = file.cast()?;
    let items = IIterable::<IStorageItem>::from(vec![Some(item)]);
    let data = request.Data()?;
    data.Properties()?.SetTitle(title)?;
    data.SetRequestedOperation(DataPackageOperation::Copy)?;
    data.SetStorageItemsReadOnly(&items)
}

fn fail(request: &DataRequest, reason: &str) -> windows::core::Result<()> {
    request.FailWithDisplayText(&HSTRING::from(reason))
}

struct Apartment(PhantomData<Rc<()>>);

impl Apartment {
    fn enter() -> io::Result<Self> {
        // SAFETY: enter only claims this thread's STA and balances each success in Drop.
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.map_err(io::Error::other)?;
        Ok(Self(PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: the !Send marker keeps Drop on the thread that called RoInitialize.
        unsafe { RoUninitialize() };
    }
}
