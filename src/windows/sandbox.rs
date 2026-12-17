//! Launches the exact validated executable bytes in a one-shot, less privileged AppContainer.

use std::{
    ffi::{OsStr, OsString, c_void},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    marker::PhantomData,
    mem::{size_of, size_of_val},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{
        DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE,
        INVALID_HANDLE_VALUE, LocalFree, RtlNtStatusToDosError, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
        EqualSid, FreeSid, GetTokenInformation,
        Isolation::{
            CreateAppContainerProfile, DeleteAppContainerProfile, GetAppContainerFolderPath,
        },
        PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES, TOKEN_APPCONTAINER_INFORMATION,
        TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER, TokenAppContainerSid, TokenCapabilities,
        TokenIsAppContainer, TokenUser,
    },
    Storage::FileSystem::{CreateDirectoryW, SYNCHRONIZE},
    System::{
        Com::CoTaskMemFree,
        IO::CancelSynchronousIo,
        JobObjects::{
            CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
            JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_LIMIT_PROCESS_TIME,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject,
        },
        Pipes::CreatePipe,
        SystemInformation::GetSystemWindowsDirectoryW,
        Threading::{
            CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateEventW, CreateProcessW,
            DETACHED_PROCESS, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
            GetCurrentProcess, GetExitCodeProcess, InitializeProcThreadAttributeList,
            LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcessToken,
            PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
            PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            PROC_THREAD_ATTRIBUTE_JOB_LIST, PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, ResumeThread,
            STARTF_USESTDHANDLES, STARTUPINFOEXW, SetEvent, TerminateProcess,
            UpdateProcThreadAttribute, WaitForSingleObject,
        },
        WindowsProgramming::{
            PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT,
            PROCESS_CREATION_CHILD_PROCESS_RESTRICTED,
        },
    },
};

pub const MAX_EXECUTABLE_BYTES: usize = 64 * 1024 * 1024;
const MAX_PIPE_BYTES: usize = 2 * 1024 * 1024;
const MEMORY_BYTES: usize = 256 * 1024 * 1024;
const CPU_LIMIT_TICKS: i64 = 2 * 10_000_000;
const RUN_TIMEOUT: Duration = Duration::from_secs(5);
const CANCEL_GRACE_MS: u32 = 150;
const STOP_GRACE_MS: u32 = 500;
const WAIT_SLICE_MS: u32 = 15;
const CANCEL_EVENT_ENV: &str = "QUICKLOOK_WRUST_CANCEL_EVENT";

/// The worker reads one request through EOF and writes one response. It may poll
/// the wait-only event handle in QUICKLOOK_WRUST_CANCEL_EVENT before doing more work.
pub fn run(exe: &[u8], input: &[u8], cancel: &AtomicBool) -> io::Result<Vec<u8>> {
    if input.len() > MAX_PIPE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "plugin request too large",
        ));
    }
    run_owned(exe, input.to_owned(), cancel, MAX_PIPE_BYTES, false)
}

/// Only bundled decoders can receive this larger, owned input buffer.
/// Image replies get a bounded pixel budget. Plugin limits stay unchanged.
pub(super) fn run_thumbnail(
    exe: &[u8],
    input: Vec<u8>,
    cancel: &AtomicBool,
) -> io::Result<Vec<u8>> {
    if input.len() > crate::thumbnail::INPUT_LIMIT + 16 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "thumbnail request too large",
        ));
    }
    let image = input
        .split(|b| *b == 0)
        .next()
        .is_some_and(|ext| crate::thumbnail::IMAGES.iter().any(|s| s.as_bytes() == ext));
    run_owned(
        exe,
        input,
        cancel,
        if image {
            crate::thumbnail::OUTPUT_LIMIT
        } else {
            MAX_PIPE_BYTES
        },
        true,
    )
}

fn run_owned(
    exe: &[u8],
    input: Vec<u8>,
    cancel: &AtomicBool,
    output_limit: usize,
    bundled: bool,
) -> io::Result<Vec<u8>> {
    if exe.is_empty() || exe.len() > MAX_EXECUTABLE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "worker input exceeds its limit",
        ));
    }
    if cancel.load(Ordering::Acquire) {
        return Err(cancelled());
    }

    let profile = if bundled {
        NEXT.take()
            .filter(|(until, _)| *until > Instant::now())
            .map(|(_, profile)| profile)
            .map_or_else(Profile::create, Ok)?
    } else {
        Profile::create()?
    };
    let stage = Stage::create(exe, &profile)?;
    let job = create_job()?;
    // SAFETY: unnamed event, with default ACL and no inheritable parent handle.
    let cancel_event = owned(unsafe { CreateEventW(null(), 1, 0, null()) })?;
    let inherited_cancel = inheritable(&cancel_event, Some(SYNCHRONIZE))?;
    let (worker_input, parent_input) = pipe()?;
    let (parent_output, worker_output) = pipe()?;
    let null_output: OwnedHandle = OpenOptions::new().write(true).open("NUL")?.into();
    let inherited = [
        inheritable(&worker_input, None)?,
        inheritable(&worker_output, None)?,
        inheritable(&null_output, None)?,
        inherited_cancel,
    ];
    drop((worker_input, worker_output, null_output));

    let (mut process, main_thread) = launch(&stage, &profile, job, &inherited)?;
    // The broker must release its copies of the worker's pipe ends before it reads EOF.
    drop(inherited);

    let (write_tx, write_rx) = mpsc::channel();
    let (read_tx, read_rx) = mpsc::channel();
    let writer = thread::Builder::new()
        .name("quicklook-worker-stdin".into())
        .spawn(move || {
            let result = File::from(parent_input).write_all(&input);
            let _ = write_tx.send(result);
        })?;
    let reader = match thread::Builder::new()
        .name("quicklook-worker-stdout".into())
        .spawn(move || {
            let _ = read_tx.send(read_output(File::from(parent_output), output_limit));
        }) {
        Ok(reader) => reader,
        Err(error) => {
            process.stop();
            cancel_io(&writer);
            return Err(error);
        }
    };

    let result = if cancel.load(Ordering::Acquire) {
        Err(cancelled())
    // SAFETY: the verified worker thread still owns its initial suspend count.
    } else if unsafe { ResumeThread(main_thread.as_raw_handle()) } != 1 {
        Err(io::Error::other(
            "worker thread could not start from its initial suspension",
        ))
    } else {
        collect(&mut process, &cancel_event, cancel, &read_rx, &write_rx)
    };
    drop(main_thread);

    // If operations are blocked, close the worker's pipe endpoints before cancelling the IO.
    process.stop();
    cancel_io(&writer);
    cancel_io(&reader);
    if bundled && result.is_ok() {
        // Return the result before deleting the spent profile. Process and job
        // handles still close here. No profile ever serves two requests.
        SPENT.set(Some((stage, profile)));
    }
    result
}

fn collect(
    process: &mut Process,
    cancel_event: &OwnedHandle,
    cancel: &AtomicBool,
    read_rx: &mpsc::Receiver<io::Result<Vec<u8>>>,
    write_rx: &mpsc::Receiver<io::Result<()>>,
) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + RUN_TIMEOUT;
    let mut output = None;
    loop {
        if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
            // SAFETY: only the broker owns event modification rights.
            if unsafe { SetEvent(cancel_event.as_raw_handle()) } != 0 {
                let _ = process.wait(CANCEL_GRACE_MS);
            }
            return if cancel.load(Ordering::Acquire) {
                Err(cancelled())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "preview worker timed out",
                ))
            };
        }
        if output.is_none() {
            match read_rx.try_recv() {
                Ok(result) => output = Some(result?),
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(io::Error::other("worker output reader closed"));
                }
            }
        }
        if process.wait(WAIT_SLICE_MS)? {
            let mut exit = 0;
            // SAFETY: the process handle remains owned after its exit.
            win_bool(unsafe { GetExitCodeProcess(process.handle.as_raw_handle(), &mut exit) })?;
            if exit != 0 {
                return Err(io::Error::other(format!(
                    "preview worker exited with status {exit:#x}"
                )));
            }
            // Process exit closes all worker pipe handles. Require delivery of the request
            // to its input pipe before accepting the response.
            write_rx
                .recv_timeout(Duration::from_millis(STOP_GRACE_MS.into()))
                .map_err(|_| io::Error::other("worker input writer did not finish"))??;
            return match output {
                Some(output) => Ok(output),
                None => read_rx
                    .recv_timeout(Duration::from_millis(STOP_GRACE_MS.into()))
                    .map_err(|_| io::Error::other("worker output reader did not finish"))?,
            };
        }
    }
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "preview worker cancelled")
}

fn read_output(mut pipe: File, limit: usize) -> io::Result<Vec<u8>> {
    let mut result = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let count = pipe.read(&mut buffer)?;
        if count == 0 {
            return Ok(result);
        }
        if result.len() + count > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "worker output exceeds its limit",
            ));
        }
        if result.capacity() - result.len() < count && limit > MAX_PIPE_BYTES {
            // Avoid Vec doubling a nearly full high-resolution image buffer.
            let next = (result.capacity().max(8192) * 2).min(limit);
            result.reserve_exact(next - result.len());
        }
        result.extend_from_slice(&buffer[..count]);
    }
}

fn cancel_io<T>(thread: &thread::JoinHandle<T>) {
    if !thread.is_finished() {
        // SAFETY: the join handle keeps the Windows thread handle live. Cancellation
        // is harmless if the thread already returned from its pipe operation.
        unsafe { CancelSynchronousIo(thread.as_raw_handle()) };
    }
}

thread_local! {
    static SPENT: std::cell::Cell<Option<(Stage, Profile)>> = const { std::cell::Cell::new(None) };
    static NEXT: std::cell::Cell<Option<(Instant, Profile)>> = const { std::cell::Cell::new(None) };
}

// Release profiles before thread-local destructors run under the Windows
// loader lock, including when the renderer exits via a disconnected queue.
pub(super) struct RendererCleanup;
impl Drop for RendererCleanup {
    fn drop(&mut self) {
        drop(SPENT.take());
        drop(NEXT.take());
    }
}

// Only the owning renderer touches the SID. Prepare at most one empty profile
// after delivering content, never a live process or a reusable security context.
pub(super) fn after_delivery() {
    if let Some(spent) = SPENT.take() {
        drop(spent);
        if let Ok(profile) = Profile::create() {
            NEXT.set(Some((Instant::now() + Duration::from_secs(5), profile)));
        }
    }
}
pub(super) fn profile_wait() -> Option<Duration> {
    let (until, profile) = NEXT.take()?;
    let remaining = until.checked_duration_since(Instant::now())?;
    NEXT.set(Some((until, profile)));
    Some(remaining)
}

struct Profile {
    name: String,
    sid: PSID,
}

impl Profile {
    fn create() -> io::Result<Self> {
        let mut random = [0u8; 16];
        // SAFETY: ask the OS RNG to fill the exact stack buffer.
        let status = unsafe {
            BCryptGenRandom(
                null_mut(),
                random.as_mut_ptr(),
                random.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            return Err(io::Error::from_raw_os_error(
                unsafe { RtlNtStatusToDosError(status) } as i32,
            ));
        }
        use std::fmt::Write as _;
        let mut name = String::from("QuickLookWRust.");
        for byte in random {
            write!(&mut name, "{byte:02x}").expect("writing to a String does not fail");
        }
        let wide_name = wide(&name);
        let mut sid = null_mut();
        // SAFETY: no capabilities; Windows allocates the SID and creates only this user profile.
        let status = unsafe {
            CreateAppContainerProfile(
                wide_name.as_ptr(),
                wide_name.as_ptr(),
                wide_name.as_ptr(),
                null(),
                0,
                &mut sid,
            )
        };
        if status < 0 {
            return Err(io::Error::other(format!(
                "create AppContainer profile failed ({status:#010x})"
            )));
        }
        let profile = Self { name, sid };
        if profile.sid.is_null() {
            return Err(io::Error::other("AppContainer profile returned no SID"));
        }
        Ok(profile)
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let name = wide(&self.name);
        // SAFETY: only a successfully created fresh profile is stored here.
        unsafe {
            DeleteAppContainerProfile(name.as_ptr());
            if !self.sid.is_null() {
                FreeSid(self.sid);
            }
        }
    }
}

struct Stage {
    directory: PathBuf,
    executable: PathBuf,
}

impl Stage {
    fn create(exe: &[u8], profile: &Profile) -> io::Result<Self> {
        let directory = std::env::temp_dir().join(&profile.name);
        let user_token = process_token(unsafe { GetCurrentProcess() })?;
        let user_storage = token_info(&user_token, TokenUser)?;
        let user = user_storage.as_ptr().cast::<TOKEN_USER>();
        // SAFETY: GetTokenInformation initialized the validated TOKEN_USER allocation.
        let user_sid = sid_string(unsafe { (*user).User.Sid })?;
        let container_sid = sid_string(profile.sid)?;
        // Protect the stage from parent inheritance. Only the host user and system
        // may modify it; the exact LPAC SID may read and execute its one image.
        let sddl = wide(format!(
            "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{user_sid})(A;OICI;GRGX;;;{container_sid})"
        ));
        let mut security = null_mut();
        win_bool(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut security,
                null_mut(),
            )
        })?;
        let security = LocalAllocation(security);
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: security.0,
            bInheritHandle: 0,
        };
        let path = wide(directory.as_os_str());
        // SAFETY: creation is atomic, with a fresh name and an OS initialized security descriptor.
        win_bool(unsafe { CreateDirectoryW(path.as_ptr(), &attributes) })?;
        let stage = Self {
            executable: directory.join("worker.exe"),
            directory,
        };
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage.executable)?
            .write_all(exe)?;
        Ok(stage)
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.executable);
        let _ = fs::remove_dir(&self.directory);
    }
}

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: Win32 allocated this buffer with the LocalAlloc allocator.
        unsafe { LocalFree(self.0) };
    }
}

fn sid_string(sid: PSID) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: SID was supplied by the Windows token/profile APIs.
    win_bool(unsafe { ConvertSidToStringSidW(sid, &mut text) })?;
    let _allocation = LocalAllocation(text.cast());
    let mut length = 0;
    // SAFETY: ConvertSidToStringSidW supplies a UTF-16 NUL terminated SID.
    unsafe {
        while *text.add(length) != 0 {
            length += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(text, length))
            .map_err(|_| io::Error::other("invalid Windows SID"))
    }
}

fn create_job() -> io::Result<OwnedHandle> {
    // SAFETY: unnamed private job.
    let handle = owned(unsafe { CreateJobObjectW(null(), null()) })?;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_PROCESS_TIME
        | JOB_OBJECT_LIMIT_PROCESS_MEMORY
        | JOB_OBJECT_LIMIT_JOB_MEMORY;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    limits.BasicLimitInformation.PerProcessUserTimeLimit = CPU_LIMIT_TICKS;
    limits.ProcessMemoryLimit = MEMORY_BYTES;
    limits.JobMemoryLimit = MEMORY_BYTES;
    // SAFETY: the structure length and information class match.
    win_bool(unsafe {
        SetInformationJobObject(
            handle.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
    })?;
    Ok(handle)
}

fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write) = (null_mut(), null_mut());
    // SAFETY: both outputs are valid, pipe is unnamed and non-inheritable by default.
    win_bool(unsafe { CreatePipe(&mut read, &mut write, null(), 8192) })?;
    Ok((owned(read)?, owned(write)?))
}

fn inheritable(handle: &OwnedHandle, access: Option<u32>) -> io::Result<OwnedHandle> {
    let mut copy = null_mut();
    // SAFETY: DuplicateHandle copies only an owned handle within the current process.
    unsafe {
        let process = GetCurrentProcess();
        win_bool(DuplicateHandle(
            process,
            handle.as_raw_handle(),
            process,
            &mut copy,
            access.unwrap_or(0),
            1,
            if access.is_none() {
                DUPLICATE_SAME_ACCESS
            } else {
                0
            },
        ))?;
    }
    owned(copy)
}

struct Process {
    handle: OwnedHandle,
    job: OwnedHandle,
    exited: bool,
}

impl Process {
    fn wait(&mut self, milliseconds: u32) -> io::Result<bool> {
        // SAFETY: the process handle is owned and kept live through the wait.
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), milliseconds) } {
            WAIT_OBJECT_0 => {
                self.exited = true;
                Ok(true)
            }
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn stop(&mut self) {
        if !self.exited {
            // SAFETY: only this per-invocation job and its process can be terminated.
            unsafe {
                if TerminateJobObject(self.job.as_raw_handle(), 1) == 0 {
                    TerminateProcess(self.handle.as_raw_handle(), 1);
                }
            }
            let _ = self.wait(STOP_GRACE_MS);
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.stop();
    }
}

fn launch(
    stage: &Stage,
    profile: &Profile,
    job: OwnedHandle,
    inherited: &[OwnedHandle; 4],
) -> io::Result<(Process, OwnedHandle)> {
    let handles = inherited.each_ref().map(AsRawHandle::as_raw_handle);
    let jobs = [job.as_raw_handle()];
    let capabilities = SECURITY_CAPABILITIES {
        AppContainerSid: profile.sid,
        ..Default::default()
    };
    let all_packages = PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT;
    let no_children = PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;
    // PROCESS_CREATION_MITIGATION_POLICY_WIN32K_SYSTEM_CALL_DISABLE_ALWAYS_ON.
    let no_win32k = 1u64 << 28;
    let mut attributes = Attributes::new(6)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &capabilities)?;
    attributes.set(
        PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
        &all_packages,
    )?;
    attributes.set(PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, &no_children)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, &no_win32k)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handles)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;

    let application = wide(stage.executable.as_os_str());
    let directory = wide(stage.directory.as_os_str());
    let mut argument = Vec::with_capacity(application.len() + 2);
    argument.push(u16::from(b'"'));
    argument.extend_from_slice(&application[..application.len() - 1]);
    argument.extend([u16::from(b'"'), 0]);
    let environment = environment_block(profile.sid, handles[3])?;
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = handles[0];
    startup.StartupInfo.hStdOutput = handles[1];
    startup.StartupInfo.hStdError = handles[2];
    startup.lpAttributeList = attributes.raw();
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: all values referenced by STARTUPINFOEX and its attribute list outlive the call.
    // Only the private worker handles are inherited; the child starts suspended inside the job.
    win_bool(unsafe {
        CreateProcessW(
            application.as_ptr(),
            argument.as_mut_ptr(),
            null(),
            null(),
            1,
            // A console host cannot initialize inside this restricted profile.
            // The worker uses only the explicit stdin/stdout handles.
            DETACHED_PROCESS
                | CREATE_SUSPENDED
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            environment.as_ptr().cast(),
            directory.as_ptr(),
            &startup.StartupInfo,
            &mut info,
        )
    })?;
    let process = Process {
        handle: owned(info.hProcess)?,
        job,
        exited: false,
    };
    let primary = owned(info.hThread)?;
    verify_process(&process, profile.sid)?;
    Ok((process, primary))
}

fn environment_block(profile_sid: PSID, cancel_event: HANDLE) -> io::Result<Vec<u16>> {
    let mut system = [0u16; 32768];
    // SAFETY: Windows directory is obtained from the OS rather than the inherited environment.
    let length =
        unsafe { GetSystemWindowsDirectoryW(system.as_mut_ptr(), system.len() as u32) } as usize;
    if length == 0 || length >= system.len() {
        return Err(io::Error::other("system root unavailable"));
    }
    let profile = profile_directory(profile_sid)?;
    let temp = profile.join("Temp");
    let mut result = Vec::new();
    for (name, value) in [
        ("LOCALAPPDATA", profile.as_os_str().to_owned()),
        (
            CANCEL_EVENT_ENV,
            OsString::from((cancel_event as usize).to_string()),
        ),
        ("SystemRoot", OsString::from_wide(&system[..length])),
        ("TEMP", temp.as_os_str().to_owned()),
        ("TMP", temp.into_os_string()),
    ] {
        result.extend(name.encode_utf16().chain([u16::from(b'=')]));
        result.extend(wide(&value));
    }
    result.push(0);
    Ok(result)
}

fn profile_directory(sid: PSID) -> io::Result<PathBuf> {
    let sid = wide(sid_string(sid)?);
    let mut path = null_mut();
    // SAFETY: the SID string belongs to this new profile and the output pointer is writable.
    let status = unsafe { GetAppContainerFolderPath(sid.as_ptr(), &mut path) };
    if status < 0 || path.is_null() {
        return Err(io::Error::other(format!(
            "get AppContainer folder failed ({status:#010x})"
        )));
    }
    let mut length = 0;
    // SAFETY: Windows allocated and NUL terminated the UTF-16 directory.
    unsafe {
        while *path.add(length) != 0 {
            length += 1;
        }
        let directory = PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(
            path, length,
        )));
        CoTaskMemFree(path.cast());
        Ok(directory)
    }
}

struct Attributes<'value>(Vec<usize>, PhantomData<&'value ()>);

impl<'value> Attributes<'value> {
    fn new(count: u32) -> io::Result<Self> {
        let mut length = 0;
        // SAFETY: null requests the required capacity.
        unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut length) };
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; length.div_ceil(size_of::<usize>())];
        // SAFETY: aligned storage covers the exact length the OS returned.
        win_bool(unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), count, 0, &mut length)
        })?;
        Ok(Self(storage, PhantomData))
    }

    fn raw(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }

    fn set<T>(&mut self, attribute: u32, value: &'value T) -> io::Result<()> {
        // SAFETY: launch keeps the value live until CreateProcess returns.
        win_bool(unsafe {
            UpdateProcThreadAttribute(
                self.raw(),
                0,
                attribute as usize,
                (value as *const T).cast(),
                size_of::<T>(),
                null_mut(),
                null(),
            )
        })
    }
}

impl Drop for Attributes<'_> {
    fn drop(&mut self) {
        // SAFETY: this list was initialized and its buffer is still live.
        unsafe { DeleteProcThreadAttributeList(self.raw()) };
    }
}

fn verify_process(process: &Process, expected_sid: PSID) -> io::Result<()> {
    let mut in_job = 0;
    // SAFETY: both handles are live and the BOOL output is writable.
    win_bool(unsafe {
        IsProcessInJob(
            process.handle.as_raw_handle(),
            process.job.as_raw_handle(),
            &mut in_job,
        )
    })?;
    let token = process_token(process.handle.as_raw_handle())?;
    let app_container = token_info(&token, TokenIsAppContainer)?;
    let app_sid = token_info(&token, TokenAppContainerSid)?;
    let capabilities = token_info(&token, TokenCapabilities)?;
    // SAFETY: token information storage was initialized by Windows according to its class.
    let matches = unsafe {
        let info = &*app_sid.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>();
        *app_container.as_ptr().cast::<u32>() == 1
            && !info.TokenAppContainer.is_null()
            && EqualSid(info.TokenAppContainer, expected_sid) != 0
            && *capabilities.as_ptr().cast::<u32>() == 0
    };
    if in_job == 0 || !matches {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "worker isolation could not be verified",
        ));
    }
    Ok(())
}

fn process_token(process: HANDLE) -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: process is a live handle/pseudo handle and the token out value is writable.
    win_bool(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) })?;
    owned(token)
}

fn token_info(token: &OwnedHandle, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<usize>> {
    let mut length = 0;
    // SAFETY: null first call requests the buffer length, then aligned storage is used.
    unsafe {
        GetTokenInformation(token.as_raw_handle(), class, null_mut(), 0, &mut length);
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || length == 0 {
            return Err(error);
        }
        let mut data = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
        win_bool(GetTokenInformation(
            token.as_raw_handle(),
            class,
            data.as_mut_ptr().cast(),
            length,
            &mut length,
        ))?;
        Ok(data)
    }
}

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain([0]).collect()
}

fn win_bool(status: i32) -> io::Result<()> {
    if status != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: the producing Win32 call transfers the unique kernel handle to us.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        net::TcpListener,
        process::{Command, Stdio},
    };

    #[test]
    fn rejects_input_limits_and_prelaunch_cancellation() {
        let running = AtomicBool::new(false);
        assert_eq!(
            run(&[], b"", &running).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            run(b"fixture", &vec![0; MAX_PIPE_BYTES + 1], &running)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            run(b"fixture", b"", &AtomicBool::new(true))
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
    }

    // The account must be able to create an AppContainer profile. Run this with the
    // normal user's Windows token; nested restricted brokers may deny that API.
    #[test]
    #[ignore = "needs a standard-user Windows desktop with AppContainer creation available"]
    fn windows_lpac_protects_host_resources_and_recovers_from_worker_failures() {
        let workspace = Fixture::new().unwrap();
        let worker = &workspace.exe;
        let outside_file = workspace.directory.join("host-data.txt");
        fs::write(&outside_file, "protected host data").unwrap();
        let outside_path = outside_file.to_str().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let running = AtomicBool::new(false);
        let ask = |request: &str| run(worker, request.as_bytes(), &running);

        assert_eq!(ask("echo").unwrap(), b"echo");
        assert_eq!(ask(&format!("read\n{outside_path}")).unwrap(), b"denied");
        assert_eq!(ask(&format!("write\n{outside_path}")).unwrap(), b"denied");
        assert_eq!(
            fs::read_to_string(&outside_file).unwrap(),
            "protected host data"
        );
        // Verify the same probe can actually reach this loopback endpoint
        // outside the restricted profile before testing the isolated process.
        let network = format!("network\n{address}");
        let mut control = Command::new(workspace.directory.join("probe.exe"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        control
            .stdin
            .take()
            .unwrap()
            .write_all(network.as_bytes())
            .unwrap();
        let result = control.wait_with_output().unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, b"allowed");
        listener.set_nonblocking(true).unwrap();
        drop(listener.accept().unwrap());
        let isolated = ask(&network).unwrap();
        // Some Windows builds refuse Winsock initialization in this LPAC
        // before connect can run (WSASYSCALLFAILURE).
        assert!(
            isolated == b"denied" || isolated == b"winsock unavailable 10107",
            "unexpected network result: {}",
            String::from_utf8_lossy(&isolated)
        );
        println!("Network probe: {}", String::from_utf8_lossy(&isolated));
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(ask("child").unwrap(), b"denied");
        assert_eq!(ask("crash").unwrap_err().kind(), io::ErrorKind::Other);
        assert_eq!(
            ask("overflow").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(ask("timeout").unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(ask("echo").unwrap(), b"echo");

        thread::scope(|scope| {
            let cancellation = scope.spawn(|| run(worker, b"cancel", &running));
            thread::sleep(Duration::from_millis(350));
            running.store(true, Ordering::Release);
            assert_eq!(
                cancellation.join().unwrap().unwrap_err().kind(),
                io::ErrorKind::Interrupted
            );
        });
        assert_eq!(
            run(worker, b"echo", &AtomicBool::new(false)).unwrap(),
            b"echo"
        );
    }

    struct Fixture {
        directory: PathBuf,
        exe: Vec<u8>,
    }

    impl Fixture {
        fn new() -> io::Result<Self> {
            let directory =
                std::env::temp_dir().join(format!("quicklook-sandbox-test-{}", std::process::id()));
            fs::create_dir(&directory)?;
            let mut fixture = Self {
                directory,
                exe: Vec::new(),
            };
            let source = fixture.directory.join("probe.rs");
            let executable = fixture.directory.join("probe.exe");
            fs::write(&source, SOURCE)?;
            let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
            let status = Command::new(compiler)
                .args(["--edition", "2024", "-C", "debuginfo=0", "-o"])
                .arg(&executable)
                .arg(source)
                .status()?;
            if !status.success() {
                return Err(io::Error::other("the worker test fixture did not compile"));
            }
            fixture.exe = fs::read(executable)?;
            Ok(fixture)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            for name in ["probe.rs", "probe.exe", "probe.pdb", "host-data.txt"] {
                let _ = fs::remove_file(self.directory.join(name));
            }
            let _ = fs::remove_dir(&self.directory);
        }
    }

    const SOURCE: &str = r#"
use std::{env, fs, io::{self, Read, Write}, net::{SocketAddr, TcpStream}, process::Command, time::Duration};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn WaitForSingleObject(handle: usize, milliseconds: u32) -> u32;
}

#[link(name = "ws2_32")]
unsafe extern "system" {
    fn WSAStartup(version: u16, data: *mut u8) -> i32;
}

fn main() {
    if env::args().any(|arg| arg == "--child") {
        return;
    }
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).unwrap();
    let (mode, argument) = input.split_once('\n').unwrap_or((&input, ""));
    let denied = match mode {
        "echo" => { print!("echo"); return; }
        "read" => fs::read(argument).is_err(),
        "write" => fs::write(argument, "changed").is_err(),
        "network" => {
            let mut data = [0usize; 128];
            let status = unsafe { WSAStartup(0x0202, data.as_mut_ptr().cast()) };
            if status != 0 {
                print!("winsock unavailable {status}");
                return;
            }
            TcpStream::connect_timeout(&argument.parse::<SocketAddr>().unwrap(), Duration::from_millis(250)).is_err()
        }
        "child" => Command::new(env::current_exe().unwrap()).arg("--child").status().is_err(),
        "crash" => std::process::abort(),
        "overflow" => {
            io::stdout().write_all(&vec![b'x'; 2 * 1024 * 1024 + 1]).unwrap();
            return;
        }
        "timeout" => { std::thread::sleep(Duration::from_secs(30)); return; }
        "cancel" => {
            let event = env::var("QUICKLOOK_WRUST_CANCEL_EVENT").unwrap().parse().unwrap();
            assert_eq!(unsafe { WaitForSingleObject(event, 20_000) }, 0);
            return;
        }
        _ => unreachable!(),
    };
    print!("{}", if denied { "denied" } else { "allowed" });
}
"#;
}
