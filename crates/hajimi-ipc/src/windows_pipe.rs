//! Local, current-user, one-request-per-connection named pipes.
#![allow(unsafe_code)]
use crate::{Error, Request, Response};
use std::{
    io::{self, Read, Write},
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
        },
        *,
    },
    Storage::FileSystem::*,
    System::{Pipes::*, Threading::*, IO::*},
};

const INSTANCES: u32 = 4;
const PREFIX: &str = r"\\.\pipe\";
const DEFAULT_LEAF_PREFIX: &str = "hajimi-drop-ipc-";
/// Bound post-reply drain wait so stalled clients cannot starve the fixed worker pool.
const POST_REPLY_GRACE: Duration = Duration::from_millis(50);
const SECURITY_MANDATORY_MEDIUM_RID: u32 = 0x2000;
const SYSTEM_MANDATORY_LABEL_ACE_TYPE: u8 = 17;
const MANDATORY_LABEL_AUTHORITY: [u8; 6] = [0, 0, 0, 0, 0, 16];

#[derive(Clone, Debug)]
pub struct Pipe(String);

impl Default for Pipe {
    fn default() -> Self {
        let leaf = current_user_sid_string()
            .map(|sid| default_pipe_leaf(&sid))
            .unwrap_or_else(|_| "hajimi-drop-ipc".into());
        Self(format!("{PREFIX}{leaf}"))
    }
}

/// Deterministic 128-bit FNV-1a hex hash of the current user's SID string (zero external crates).
fn default_pipe_leaf(sid: &str) -> String {
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    for byte in sid.as_bytes() {
        hash ^= u128::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{DEFAULT_LEAF_PREFIX}{hash:032x}")
}

impl Pipe {
    /// Default timeout for establishing/verifying the pipe connection and sending a request.
    pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
    /// Default timeout for waiting on long-running host execution replies (e.g. large copies).
    pub const DEFAULT_EXECUTION_TIMEOUT: Duration = Duration::from_secs(60);

    /// A local leaf name only. Use Default for the application endpoint.
    pub fn named(leaf: &str) -> Result<Self, Error> {
        if leaf.is_empty()
            || leaf.len() + PREFIX.len() > 255
            || !leaf
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::Malformed);
        }
        Ok(Self(format!("{PREFIX}{leaf}")))
    }
    pub fn name(&self) -> &str {
        &self.0
    }
    fn wide(&self) -> Vec<u16> {
        self.0.encode_utf16().chain([0]).collect()
    }

    /// One deadline covers opening and all I/O. Never reconnect after a write.
    pub fn call(&self, req: &Request, timeout: Duration) -> Result<Response, Error> {
        self.call_with_timeouts(req, timeout, timeout)
    }

    /// Split connect/write deadline from execution-reply read deadline so fast connection
    /// failure does not truncate long host operations (and vice versa). Never reconnects after write.
    pub fn call_with_timeouts(
        &self,
        req: &Request,
        connect_timeout: Duration,
        read_timeout: Duration,
    ) -> Result<Response, Error> {
        let connect_deadline = deadline(connect_timeout)?;
        let bytes = req.encode()?;
        check_native(req)?;
        let pipe = self.open(connect_deadline)?;
        verify_owner(&pipe)?;
        let mut stream = Stream::new(&pipe, None, Some(connect_deadline))?;
        stream
            .write_all(&bytes)
            .map_err(|_| Error::OutcomeUnknown)?;
        stream.deadline = Some(deadline(read_timeout)?);
        let response = Response::read_from(stream).map_err(|_| Error::OutcomeUnknown)?;
        if !response.matches_request(req) {
            return Err(Error::OutcomeUnknown);
        }
        Ok(response)
    }

    fn open(&self, deadline: Instant) -> Result<OwnedHandle, Error> {
        let name = self.wide();
        let mut saw_busy = false;
        loop {
            if Instant::now() >= deadline {
                return Err(if saw_busy {
                    Error::Busy
                } else {
                    Error::Transport
                });
            }
            // SAFETY: local NUL-terminated name, no inheritable handles. Request READ_CONTROL
            // to inspect the server pipe's owner + Medium-IL mandatory label, and restrict
            // server impersonation to SECURITY_IDENTIFICATION even before verifying the owner.
            let handle = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE | READ_CONTROL,
                    0,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                // SAFETY: successful CreateFileW transfers one owned handle.
                return Ok(unsafe { OwnedHandle::from_raw_handle(handle) });
            }
            // SAFETY: inspect the immediately preceding failed CreateFileW.
            match unsafe { GetLastError() } {
                ERROR_FILE_NOT_FOUND if !saw_busy => return Err(Error::ServerUnavailable),
                ERROR_ACCESS_DENIED => return Err(Error::Denied),
                ERROR_PIPE_BUSY => saw_busy = true,
                _ => return Err(Error::Transport),
            }
            let ms = remaining(deadline);
            // SAFETY: name remains alive. Zero would select the server default.
            if ms == 0 || unsafe { WaitNamedPipeW(name.as_ptr(), ms) } == 0 {
                return Err(Error::Busy);
            }
        }
    }

    /// Four fixed workers. The timeout applies separately to reading a request
    /// and delivering its reply. Callbacks must return and are joined on stop.
    pub fn serve(
        &self,
        timeout: Duration,
        handler: impl Fn(Request) -> Response + Send + Sync + 'static,
    ) -> Result<Server, Error> {
        deadline(timeout)?;
        let mut server = Server {
            stop: Arc::new(event()?),
            workers: Vec::new(),
        };
        let handler = Arc::new(handler);
        let name = self.wide();
        for i in 0..INSTANCES {
            let pipe = create_instance(&name, i == 0)?;
            let stop = server.stop.clone();
            let handler = handler.clone();
            let worker = thread::Builder::new()
                .spawn(move || worker(pipe, &stop, timeout, &*handler))
                .map_err(|_| Error::Transport)?;
            server.workers.push(worker);
        }
        Ok(server)
    }
}

fn check_native(req: &Request) -> Result<(), Error> {
    match req {
        Request::RunPaths { config, paths, .. } | Request::RunVaultPaths { config, paths, .. } => {
            for path in std::iter::once(config).chain(paths) {
                if !path.to_path()?.is_absolute() {
                    return Err(Error::Malformed);
                }
            }
        }
        Request::DropPaths { paths } => {
            for path in paths {
                if !path.to_path()?.is_absolute() {
                    return Err(Error::Malformed);
                }
            }
        }
        Request::Ping {} | Request::GetStatus {} | Request::ReloadConfig {} => {}
    }
    Ok(())
}

pub struct Server {
    stop: Arc<OwnedHandle>,
    workers: Vec<JoinHandle<Result<(), Error>>>,
}
impl Server {
    pub fn shutdown(mut self) -> Result<(), Error> {
        self.stop_and_join()
    }
    fn stop_and_join(&mut self) -> Result<(), Error> {
        // SAFETY: the manual-reset event outlives all its waiters.
        unsafe {
            SetEvent(self.stop.as_raw_handle());
        }
        let mut result = Ok(());
        for worker in self.workers.drain(..) {
            if !matches!(worker.join(), Ok(Ok(()))) {
                result = Err(Error::Transport)
            }
        }
        result
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.stop_and_join();
    }
}

fn stopped(stop: &OwnedHandle) -> bool {
    // SAFETY: stop is a live event and is never reset.
    unsafe { WaitForSingleObject(stop.as_raw_handle(), 0) != WAIT_TIMEOUT }
}

fn worker(
    pipe: OwnedHandle,
    stop: &OwnedHandle,
    timeout: Duration,
    handler: &impl Fn(Request) -> Response,
) -> Result<(), Error> {
    let mut stream = Stream::new(&pipe, Some(stop), None)?;
    while !stopped(stop) {
        stream.deadline = None;
        match stream.perform(Operation::Connect) {
            Ok(_) => {
                // A bad frame or missing peer affects only this connection.
                let _ = exchange(&mut stream, timeout, handler);
            }
            Err(_) if stopped(stop) => break,
            Err(e) if e.raw_os_error() == Some(ERROR_NO_DATA as i32) => {}
            Err(_) => return Err(Error::Transport),
        }
        // SAFETY: no outstanding I/O and this worker owns the sole instance.
        unsafe {
            DisconnectNamedPipe(pipe.as_raw_handle());
        }
    }
    Ok(())
}

fn exchange(
    stream: &mut Stream<'_>,
    timeout: Duration,
    handler: &impl Fn(Request) -> Response,
) -> Result<(), Error> {
    stream.deadline = Some(deadline(timeout)?);
    let request = Request::read_from(&mut *stream)?;
    check_native(&request)?;
    // Verify client SID and Medium+ integrity level after reading the first bytes (required by
    // ImpersonateNamedPipeClient) and strictly BEFORE dispatching to the handler.
    verify_client_security(stream.pipe)?;
    if stream.stop.is_some_and(stopped) {
        return Err(Error::Transport);
    }
    let bytes = handler(request).encode()?;
    stream.deadline = Some(deadline(timeout)?);
    stream.write_all(&bytes).map_err(|_| Error::Transport)?;
    // DisconnectNamedPipe discards unread bytes, while waiting the full timeout lets slow
    // clients starve the 4-worker pool. Bound the post-reply drain to a tiny grace window.
    stream.deadline = Some(deadline(timeout.min(POST_REPLY_GRACE))?);
    let _ = stream.read(&mut [0]);
    Ok(())
}

fn deadline(timeout: Duration) -> Result<Instant, Error> {
    if timeout.is_zero() {
        return Err(Error::Transport);
    }
    Instant::now().checked_add(timeout).ok_or(Error::Transport)
}
fn remaining(end: Instant) -> u32 {
    end.saturating_duration_since(Instant::now())
        .as_millis()
        .min((INFINITE - 1) as u128) as u32
}
fn event() -> Result<OwnedHandle, Error> {
    // SAFETY: unnamed non-inheritable manual reset event, owned on success.
    unsafe {
        let h = CreateEventW(null(), 1, 0, null());
        if h.is_null() {
            return Err(Error::Transport);
        }
        Ok(OwnedHandle::from_raw_handle(h))
    }
}

struct Stream<'a> {
    pipe: &'a OwnedHandle,
    stop: Option<&'a OwnedHandle>,
    ready: OwnedHandle,
    deadline: Option<Instant>,
}
enum Operation<'a> {
    Connect,
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}
impl<'a> Stream<'a> {
    fn new(
        pipe: &'a OwnedHandle,
        stop: Option<&'a OwnedHandle>,
        deadline: Option<Instant>,
    ) -> Result<Self, Error> {
        Ok(Self {
            pipe,
            stop,
            deadline,
            ready: event()?,
        })
    }
    fn perform(&mut self, op: Operation<'_>) -> io::Result<usize> {
        if self.stop.is_some_and(stopped) || self.deadline.is_some_and(|t| remaining(t) == 0) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let pipe = self.pipe.as_raw_handle();
        let ready = self.ready.as_raw_handle();
        let mut overlapped = OVERLAPPED {
            hEvent: ready,
            ..Default::default()
        };
        let ov = std::ptr::addr_of_mut!(overlapped);
        let mut count = 0;
        // SAFETY: each stream serializes calls on an overlapped handle. The
        // event, OVERLAPPED and borrowed buffers stay live through completion,
        // including cancellation races. No early exit with pending I/O.
        unsafe {
            if ResetEvent(ready) == 0 {
                return Err(io::Error::last_os_error());
            }
            let ok = match op {
                Operation::Connect => ConnectNamedPipe(pipe, ov),
                Operation::Read(b) => {
                    ReadFile(pipe, b.as_mut_ptr(), b.len() as u32, null_mut(), ov)
                }
                Operation::Write(b) => WriteFile(pipe, b.as_ptr(), b.len() as u32, null_mut(), ov),
            };
            if ok == 0 {
                let code = GetLastError();
                if code == ERROR_PIPE_CONNECTED {
                    return Ok(0);
                }
                if code != ERROR_IO_PENDING {
                    return Err(io::Error::from_raw_os_error(code as i32));
                }
                let handles = [
                    ready,
                    self.stop.map_or(null_mut(), AsRawHandle::as_raw_handle),
                ];
                let n = if self.stop.is_some() { 2 } else { 1 };
                if WaitForMultipleObjects(
                    n,
                    handles.as_ptr(),
                    0,
                    self.deadline.map_or(INFINITE, remaining),
                ) != WAIT_OBJECT_0
                {
                    CancelIoEx(pipe, ov);
                    GetOverlappedResult(pipe, ov, &mut count, 1);
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
            if GetOverlappedResult(pipe, ov, &mut count, 1) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(count as usize)
    }
}
impl Read for Stream<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.perform(Operation::Read(b))
    }
}
impl Write for Stream<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.perform(Operation::Write(b))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// GetTokenInformation stores a pointer inside the supplied buffer. Keep that
// allocation stable while the SID is used to build or check the descriptor.
#[repr(C)]
struct User {
    token: TOKEN_USER,
    storage: [u8; SECURITY_MAX_SID_SIZE as usize],
}
fn current_user() -> Result<Box<User>, Error> {
    let mut user = Box::new(User {
        token: TOKEN_USER::default(),
        storage: [0; SECURITY_MAX_SID_SIZE as usize],
    });
    let mut handle = null_mut();
    let mut len = 0;
    // SAFETY: valid process pseudo-handle, aligned writable TOKEN_USER + SID.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) == 0 {
            return Err(Error::Denied);
        }
        let token = OwnedHandle::from_raw_handle(handle);
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            std::ptr::from_mut(&mut *user).cast(),
            size_of::<User>() as u32,
            &mut len,
        ) == 0
        {
            return Err(Error::Denied);
        }
    }
    Ok(user)
}

struct LocalMem(*mut std::ffi::c_void);
impl Drop for LocalMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owns a single LocalAlloc allocation returned by Win32 security APIs.
            unsafe {
                LocalFree(self.0);
            }
        }
    }
}

struct ImpersonationGuard;
impl Drop for ImpersonationGuard {
    fn drop(&mut self) {
        // SAFETY: paired 1:1 with a successful ImpersonateNamedPipeClient on this worker thread.
        unsafe {
            let _ = RevertToSelf();
        }
    }
}

fn sid_to_string(sid: PSID) -> Result<String, Error> {
    let mut wide_ptr = null_mut();
    // SAFETY: `sid` is a valid SID owned by the caller; `wide_ptr` is freed via LocalMem.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut wide_ptr) == 0 || wide_ptr.is_null() {
            return Err(Error::Denied);
        }
        let _guard = LocalMem(wide_ptr.cast());
        let mut len = 0usize;
        while *wide_ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(wide_ptr, len);
        String::from_utf16(slice).map_err(|_| Error::Denied)
    }
}

fn current_user_sid_string() -> Result<String, Error> {
    let user = current_user()?;
    sid_to_string(user.token.User.Sid)
}

/// Checks that `sid` is a valid Mandatory Label SID (`S-1-16-*`) with RID >= Medium (`0x2000`).
unsafe fn is_medium_or_higher_label_sid(sid: PSID) -> bool {
    if sid.is_null() || IsValidSid(sid) == 0 {
        return false;
    }
    let authority = GetSidIdentifierAuthority(sid);
    if authority.is_null() || (*authority).Value != MANDATORY_LABEL_AUTHORITY {
        return false;
    }
    let count_ptr = GetSidSubAuthorityCount(sid);
    if count_ptr.is_null() || *count_ptr == 0 {
        return false;
    }
    let rid_ptr = GetSidSubAuthority(sid, u32::from(*count_ptr - 1));
    !rid_ptr.is_null() && *rid_ptr >= SECURITY_MANDATORY_MEDIUM_RID
}

fn pipe_sddl(user_sid: &str) -> String {
    // Owner = current user, Protected DACL = Generic All for current user ONLY,
    // Mandatory Label SACL = Medium Integrity + No-Write-Up (blocks Low-IL / AppContainer).
    format!("O:{user_sid}D:P(A;;GA;;;{user_sid})S:(ML;;NW;;;ME)")
}

fn create_instance(name: &[u16], first: bool) -> Result<OwnedHandle, Error> {
    let user_sid = current_user_sid_string()?;
    let sddl_wide: Vec<u16> = pipe_sddl(&user_sid).encode_utf16().chain([0]).collect();
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    let flags = PIPE_ACCESS_DUPLEX
        | FILE_FLAG_OVERLAPPED
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
    // SAFETY: NUL-terminated SDDL string; returned security descriptor is freed via LocalMem
    // after CreateNamedPipeW copies it into the kernel object.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_wide.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        ) == 0
            || sd.is_null()
        {
            return Err(Error::Denied);
        }
        let _sd_guard = LocalMem(sd);
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let handle = CreateNamedPipeW(
            name.as_ptr(),
            flags,
            PIPE_REJECT_REMOTE_CLIENTS,
            INSTANCES,
            16384,
            16384,
            0,
            &attrs,
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(if GetLastError() == ERROR_ACCESS_DENIED {
                Error::Denied
            } else {
                Error::Transport
            });
        }
        Ok(OwnedHandle::from_raw_handle(handle))
    }
}

fn verify_owner(pipe: &OwnedHandle) -> Result<(), Error> {
    let user = current_user()?;
    let mut owner = null_mut();
    let mut sacl = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: owner and sacl borrow descriptor until _guard drops (LocalFree).
    unsafe {
        if GetSecurityInfo(
            pipe.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            &mut sacl,
            &mut descriptor,
        ) != ERROR_SUCCESS
        {
            return Err(Error::Denied);
        }
        let _guard = LocalMem(descriptor);
        if owner.is_null() || EqualSid(owner, user.token.User.Sid) == 0 {
            return Err(Error::Denied);
        }
        if !sacl_has_medium_or_higher_label(sacl) {
            return Err(Error::Denied);
        }
    }
    Ok(())
}

unsafe fn sacl_has_medium_or_higher_label(sacl: *const ACL) -> bool {
    if sacl.is_null() {
        return false;
    }
    let count = u32::from((*sacl).AceCount);
    for idx in 0..count {
        let mut ace = null_mut();
        if GetAce(sacl, idx, &mut ace) == 0 || ace.is_null() {
            continue;
        }
        let header = &*ace.cast::<ACE_HEADER>();
        if header.AceType == SYSTEM_MANDATORY_LABEL_ACE_TYPE {
            let sid = std::ptr::addr_of!((*ace.cast::<SYSTEM_MANDATORY_LABEL_ACE>()).SidStart);
            if is_medium_or_higher_label_sid(sid as PSID) {
                return true;
            }
        }
    }
    false
}

#[repr(C)]
struct LabelInfo {
    label: TOKEN_MANDATORY_LABEL,
    storage: [u8; SECURITY_MAX_SID_SIZE as usize],
}

fn verify_client_security(pipe: &OwnedHandle) -> Result<(), Error> {
    let server_user = current_user()?;
    // SAFETY: ImpersonateNamedPipeClient is paired with RAII ImpersonationGuard (RevertToSelf),
    // and OpenThreadToken queries only the impersonated client's SID and Integrity Level.
    unsafe {
        if ImpersonateNamedPipeClient(pipe.as_raw_handle()) == 0 {
            return Err(Error::Denied);
        }
        let _revert = ImpersonationGuard;
        let mut raw_token = null_mut();
        if OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut raw_token) == 0
            || raw_token.is_null()
        {
            return Err(Error::Denied);
        }
        let token = OwnedHandle::from_raw_handle(raw_token);

        let mut client_user = Box::new(User {
            token: TOKEN_USER::default(),
            storage: [0; SECURITY_MAX_SID_SIZE as usize],
        });
        let mut len = 0u32;
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            std::ptr::from_mut(&mut *client_user).cast(),
            size_of::<User>() as u32,
            &mut len,
        ) == 0
            || client_user.token.User.Sid.is_null()
            || EqualSid(client_user.token.User.Sid, server_user.token.User.Sid) == 0
        {
            return Err(Error::Denied);
        }

        let mut il = Box::new(LabelInfo {
            label: TOKEN_MANDATORY_LABEL::default(),
            storage: [0; SECURITY_MAX_SID_SIZE as usize],
        });
        let mut il_len = 0u32;
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            std::ptr::from_mut(&mut *il).cast(),
            size_of::<LabelInfo>() as u32,
            &mut il_len,
        ) == 0
            || !is_medium_or_higher_label_sid(il.label.Label.Sid)
        {
            return Err(Error::Denied);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_pipe_name_is_deterministic_and_sid_derived() {
        let a = Pipe::default();
        let b = Pipe::default();
        assert_eq!(a.name(), b.name());
        let expected_prefix = format!("{PREFIX}{DEFAULT_LEAF_PREFIX}");
        let hash = a
            .name()
            .strip_prefix(&expected_prefix)
            .unwrap_or_else(|| panic!("unexpected default pipe name: {}", a.name()));
        assert_eq!(hash.len(), 32);
        assert!(hash.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(
            default_pipe_leaf("S-1-5-21-1-2-3-1001"),
            default_pipe_leaf("S-1-5-21-1-2-3-1002")
        );
    }

    #[test]
    fn live_pipe_grants_only_current_user_owner_with_medium_integrity_label() -> Result<(), Error> {
        let pipe = Pipe::named(&format!("hajimi-ipc-acl-{}", std::process::id()))?;
        let _server = pipe.serve(Duration::from_secs(2), |_| Response::Pong {})?;
        let client = pipe.open(deadline(Duration::from_secs(1))?)?;
        verify_owner(&client)?;
        let mut descriptor = null_mut();
        let mut owner = null_mut();
        let mut acl = null_mut();
        let mut sacl = null_mut();
        let mut ace = null_mut();
        // SAFETY: the returned ACL, SACL, and SID borrow descriptor. Check the ACE
        // type before interpreting the variable-length SID in the kernel ACL.
        unsafe {
            assert_eq!(
                GetSecurityInfo(
                    client.as_raw_handle(),
                    SE_KERNEL_OBJECT,
                    OWNER_SECURITY_INFORMATION
                        | DACL_SECURITY_INFORMATION
                        | LABEL_SECURITY_INFORMATION,
                    &mut owner,
                    null_mut(),
                    &mut acl,
                    &mut sacl,
                    &mut descriptor
                ),
                ERROR_SUCCESS
            );
            let _guard = LocalMem(descriptor);
            assert!(!acl.is_null() && !owner.is_null() && !sacl.is_null());
            assert_eq!((*acl).AceCount, 1);
            assert_ne!(GetAce(acl, 0, &mut ace), 0);
            assert_eq!((*ace.cast::<ACE_HEADER>()).AceType, 0); // ACCESS_ALLOWED_ACE_TYPE
            let sid = std::ptr::addr_of_mut!((*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart);
            assert_ne!(EqualSid(owner, sid.cast()), 0);
            assert!(
                sacl_has_medium_or_higher_label(sacl),
                "pipe SACL must enforce Medium-IL mandatory label"
            );
        }
        Ok(())
    }
}
