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
        Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT},
        *,
    },
    Storage::FileSystem::*,
    System::{Pipes::*, Threading::*, IO::*},
};

const INSTANCES: u32 = 4;
const PREFIX: &str = r"\\.\pipe\";

#[derive(Clone, Debug)]
pub struct Pipe(String);

impl Default for Pipe {
    fn default() -> Self {
        Self(r"\\.\pipe\hajimi-drop-ipc".into())
    }
}

impl Pipe {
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
        let deadline = deadline(timeout)?;
        let bytes = req.encode()?;
        check_native(req)?;
        let pipe = self.open(deadline)?;
        verify_owner(&pipe)?;
        let mut stream = Stream::new(&pipe, None, Some(deadline))?;
        stream
            .write_all(&bytes)
            .map_err(|_| Error::OutcomeUnknown)?;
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
            // SAFETY: local NUL-terminated name, no inheritable handles. Restrict
            // server impersonation even before checking the pipe's owner SID.
            let handle = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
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
        Request::RunPaths { config, paths, .. } => {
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
    if stream.stop.is_some_and(stopped) {
        return Err(Error::Transport);
    }
    let bytes = handler(request).encode()?;
    stream.deadline = Some(deadline(timeout)?);
    stream.write_all(&bytes).map_err(|_| Error::Transport)?;
    // Disconnect discards unread bytes. Wait for client close with the same
    // deadline, since FlushFileBuffers could block indefinitely.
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

fn create_instance(name: &[u16], first: bool) -> Result<OwnedHandle, Error> {
    let user = current_user()?;
    let sid = user.token.User.Sid;
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let sd = std::ptr::from_mut(&mut descriptor).cast();
    let mut acl_storage = [0u32; 32]; // ACL header + one access ACE + maximum SID
    let acl = acl_storage.as_mut_ptr().cast();
    let flags = PIPE_ACCESS_DUPLEX
        | FILE_FLAG_OVERLAPPED
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
    // SAFETY: aligned ACL, descriptor and SID remain alive until creation copies
    // the descriptor. Explicit owner avoids a token's default group owner.
    unsafe {
        if InitializeAcl(
            acl,
            std::mem::size_of_val(&acl_storage) as u32,
            ACL_REVISION,
        ) == 0
            || AddAccessAllowedAce(acl, ACL_REVISION, FILE_ALL_ACCESS, sid) == 0
            || InitializeSecurityDescriptor(sd, 1) == 0
            || SetSecurityDescriptorOwner(sd, sid, 0) == 0
            || SetSecurityDescriptorDacl(sd, 1, acl, 0) == 0
        {
            return Err(Error::Denied);
        }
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
    let mut descriptor = null_mut();
    // SAFETY: owner borrows the returned local allocation until LocalFree.
    unsafe {
        if GetSecurityInfo(
            pipe.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        ) != ERROR_SUCCESS
        {
            return Err(Error::Denied);
        }
        let matches = !owner.is_null() && EqualSid(owner, user.token.User.Sid) != 0;
        LocalFree(descriptor);
        if !matches {
            return Err(Error::Denied);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_pipe_grants_only_its_current_user_owner() -> Result<(), Error> {
        let pipe = Pipe::named(&format!("hajimi-ipc-acl-{}", std::process::id()))?;
        let _server = pipe.serve(Duration::from_secs(2), |_| Response::Pong {})?;
        let client = pipe.open(deadline(Duration::from_secs(1))?)?;
        verify_owner(&client)?;
        let mut descriptor = null_mut();
        let mut owner = null_mut();
        let mut acl = null_mut();
        let mut ace = null_mut();
        // SAFETY: the returned ACL and SID borrow descriptor. Check the ACE
        // type before interpreting the variable-length SID in the kernel ACL.
        unsafe {
            assert_eq!(
                GetSecurityInfo(
                    client.as_raw_handle(),
                    SE_KERNEL_OBJECT,
                    OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                    &mut owner,
                    null_mut(),
                    &mut acl,
                    null_mut(),
                    &mut descriptor
                ),
                ERROR_SUCCESS
            );
            assert!(!acl.is_null() && !owner.is_null());
            assert_eq!((*acl).AceCount, 1);
            assert_ne!(GetAce(acl, 0, &mut ace), 0);
            assert_eq!((*ace.cast::<ACE_HEADER>()).AceType, 0); // ACCESS_ALLOWED_ACE_TYPE
            let sid = std::ptr::addr_of_mut!((*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart);
            assert_ne!(EqualSid(owner, sid.cast()), 0);
            LocalFree(descriptor);
        }
        Ok(())
    }
}
