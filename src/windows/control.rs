use quicklook_wrust::protocol::{MAX_FRAME, Outcome, Request};
use std::{
    io::{self, ErrorKind},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    ptr::{null, null_mut},
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY,
        ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, LocalFree, SetLastError, WAIT_OBJECT_0,
    },
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        },
        GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
        PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
            PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
        },
        RemoteDesktop::ProcessIdToSessionId,
        Threading::{
            CreateEventW, CreateMutexW, GetCurrentProcess, GetCurrentProcessId, INFINITE,
            OpenProcessToken, SetEvent, WaitForMultipleObjects,
        },
    },
};

const IO_TIMEOUT_MS: u32 = 1_500;

pub struct Instance {
    _guard: OwnedHandle,
    endpoint: Vec<u16>,
    sid: String,
    pub primary: bool,
}

impl Instance {
    pub fn get(isolation: Option<&Path>) -> io::Result<Self> {
        let sid = user_sid()?;
        let mut session = 0;
        // SAFETY: the out parameter is live, and the process id describes this process.
        if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) } == 0 {
            return Err(io::Error::last_os_error());
        }
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        isolation.hash(&mut hash);
        let name = format!("QuickLook-WRust-v1-{sid}-{session}-{:016x}", hash.finish());
        let mutex_name = wide(&format!("Local\\{name}"));
        // SAFETY: the name is terminated and the handle is unique to this call.
        let raw = unsafe {
            SetLastError(0);
            CreateMutexW(null(), 0, mutex_name.as_ptr())
        };
        // SAFETY: Win32 reports whether the successful create opened an existing object.
        let primary = unsafe { GetLastError() } != ERROR_ALREADY_EXISTS;
        Ok(Self {
            _guard: owned(raw)?,
            endpoint: wide(&format!(r"\\.\pipe\{name}")),
            sid,
            primary,
        })
    }

    pub fn send(&self, request: &Request) -> io::Result<Outcome> {
        let deadline = Instant::now() + Duration::from_secs(3);
        let file = loop {
            // SAFETY: endpoint is a terminated application-owned pipe name.
            let handle = unsafe {
                CreateFileW(
                    self.endpoint.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    null_mut(),
                )
            };
            match owned(handle) {
                Ok(file) => break file,
                Err(error)
                    if Instant::now() < deadline
                        && error.raw_os_error().is_some_and(|code| {
                            code == ERROR_FILE_NOT_FOUND as i32 || code == ERROR_PIPE_BUSY as i32
                        }) =>
                {
                    thread::sleep(Duration::from_millis(30))
                }
                Err(error) => return Err(error),
            }
        };
        let frame = request.encode()?;
        write(raw(&file), &frame, None)?;
        let mut response = [0; 2];
        if read(raw(&file), &mut response, None)? != response.len() {
            return Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                "short control reply",
            ));
        }
        Outcome::decode(response)
    }

    pub fn listen(
        &self,
        mut dispatch: impl FnMut(Request) -> Outcome + Send + 'static,
    ) -> io::Result<Listener> {
        let pipe = user_pipe(&self.endpoint, &self.sid)?;
        let stop = Arc::new(event()?);
        let stop_for_worker = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("quicklook-control".into())
            .spawn(move || {
                let handle = raw(&pipe);
                let cancel = Some(raw(&stop_for_worker));
                let mut frame = vec![0; MAX_FRAME];
                while operation(
                    handle,
                    cancel,
                    INFINITE,
                    ERROR_PIPE_CONNECTED,
                    |overlapped, _| {
                        // SAFETY: handle and overlapped remain valid until operation finishes.
                        unsafe { ConnectNamedPipe(handle, overlapped) }
                    },
                )
                .is_ok()
                {
                    let outcome = match read(handle, &mut frame, cancel) {
                        Ok(size) => {
                            Request::decode(&frame[..size]).map_or(Outcome::Rejected, &mut dispatch)
                        }
                        Err(_) => Outcome::Rejected,
                    };
                    if write(handle, &outcome.encode(), None).is_ok() {
                        // Let the receiver consume its reply and close before disconnecting.
                        let _ = read(handle, &mut [0], cancel);
                    }
                    // SAFETY: this is the server end and any I/O has finished.
                    unsafe { DisconnectNamedPipe(handle) };
                }
            })?;
        Ok(Listener {
            stop,
            thread: Some(thread),
        })
    }
}

pub struct Listener {
    stop: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: the stop event remains owned until the thread has exited.
        unsafe { SetEvent(raw(&self.stop)) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn user_sid() -> io::Result<String> {
    let mut token = null_mut();
    // SAFETY: a live output pointer receives a newly owned access token.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = owned(token)?;
    let mut size = 0;
    // SAFETY: a null buffer is supported for querying the required size.
    unsafe { GetTokenInformation(raw(&token), TokenUser, null_mut(), 0, &mut size) };
    if size == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = vec![0_usize; (size as usize).div_ceil(size_of::<usize>())];
    // SAFETY: buffer is properly aligned and at least the requested size in bytes.
    if unsafe {
        GetTokenInformation(
            raw(&token),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: TokenUser guarantees a TOKEN_USER and a SID stored within the above buffer.
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut string = null_mut();
    // SAFETY: sid is valid and string receives a LocalFree-allocated string.
    if unsafe { ConvertSidToStringSidW(sid, &mut string) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut length = 0;
    // SAFETY: the API guarantees a terminated UTF-16 string valid until LocalFree.
    let result = unsafe {
        while *string.add(length) != 0 {
            length += 1;
        }
        let result = String::from_utf16_lossy(std::slice::from_raw_parts(string, length));
        LocalFree(string.cast());
        result
    };
    Ok(result)
}

fn user_pipe(name: &[u16], sid: &str) -> io::Result<OwnedHandle> {
    let sddl = wide(&format!("D:P(A;;GA;;;{sid})"));
    let mut descriptor = null_mut();
    // SAFETY: descriptor receives memory owned by LocalFree after the call.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    // SAFETY: the ACL and terminated name remain live through creation.
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            64,
            MAX_FRAME as u32,
            0,
            &attributes,
        )
    };
    let pipe = owned(handle);
    // SAFETY: this is the descriptor returned by ConvertStringSecurityDescriptor.
    unsafe { LocalFree(descriptor) };
    pipe
}

fn read(file: HANDLE, buffer: &mut [u8], cancel: Option<HANDLE>) -> io::Result<usize> {
    operation(file, cancel, IO_TIMEOUT_MS, 0, |overlapped, count| {
        // SAFETY: buffer stays valid and exclusive throughout this synchronous wrapper.
        unsafe {
            ReadFile(
                file,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                count,
                overlapped,
            )
        }
    })
}

fn write(file: HANDLE, data: &[u8], cancel: Option<HANDLE>) -> io::Result<()> {
    let count = operation(file, cancel, IO_TIMEOUT_MS, 0, |overlapped, count| {
        // SAFETY: data stays live throughout this synchronous wrapper.
        unsafe { WriteFile(file, data.as_ptr(), data.len() as u32, count, overlapped) }
    })?;
    if count == data.len() {
        Ok(())
    } else {
        Err(io::Error::new(ErrorKind::WriteZero, "short control write"))
    }
}

fn operation(
    file: HANDLE,
    cancel: Option<HANDLE>,
    timeout: u32,
    other_success: u32,
    start: impl FnOnce(*mut OVERLAPPED, *mut u32) -> i32,
) -> io::Result<usize> {
    let completion = event()?;
    let mut overlapped = OVERLAPPED {
        hEvent: raw(&completion),
        ..OVERLAPPED::default()
    };
    let mut count = 0;
    if start(&mut overlapped, &mut count) != 0 {
        return Ok(count as usize);
    }
    // SAFETY: retrieve the result of the failed start before making another Win32 call.
    let code = unsafe { GetLastError() };
    if code == other_success && other_success != 0 {
        return Ok(count as usize);
    }
    if code != ERROR_IO_PENDING {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let handles = [raw(&completion), cancel.unwrap_or(null_mut())];
    // SAFETY: each handle counted here refers to a live event.
    let signal = unsafe {
        WaitForMultipleObjects(
            1 + u32::from(cancel.is_some()),
            handles.as_ptr(),
            0,
            timeout,
        )
    };
    if signal != WAIT_OBJECT_0 {
        // SAFETY: wait for completion even after requesting cancellation so the kernel
        // releases its reference to the operation and I/O buffer before we return.
        unsafe {
            CancelIoEx(file, &overlapped);
            GetOverlappedResult(file, &overlapped, &mut count, 1);
        }
        return Err(io::Error::new(
            ErrorKind::TimedOut,
            "control operation cancelled or timed out",
        ));
    }
    // SAFETY: the completion event belongs solely to this operation.
    if unsafe { GetOverlappedResult(file, &overlapped, &mut count, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(count as usize)
}

fn event() -> io::Result<OwnedHandle> {
    // SAFETY: creates a private manual-reset event.
    owned(unsafe { CreateEventW(null(), 1, 0, null()) })
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: each caller passes a fresh kernel handle with CloseHandle ownership.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    handle.as_raw_handle()
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}
