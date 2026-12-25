//! A frame is a little-endian u32 followed by that many UTF-8 JSON bytes.
//! Both directions accept 1..=MAX_BODY_BYTES. Each read consumes one frame.
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    fmt,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub const MAX_BODY_BYTES: usize = 1024 * 1024;
pub const MAX_RUN_PATHS: usize = 2048;
pub const MAX_DROP_PATHS: usize = 2048;

/// Native code units, including unpaired UTF-16 surrogates on Windows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WirePath {
    Windows(Vec<u16>),
    Unix(Vec<u8>),
}

impl WirePath {
    #[cfg(windows)]
    pub fn from_path(path: &Path) -> Self {
        use std::os::windows::ffi::OsStrExt;
        Self::Windows(path.as_os_str().encode_wide().collect())
    }

    #[cfg(unix)]
    pub fn from_path(path: &Path) -> Self {
        use std::os::unix::ffi::OsStrExt;
        Self::Unix(path.as_os_str().as_bytes().to_vec())
    }

    pub fn to_path(&self) -> Result<PathBuf, Error> {
        match self {
            #[cfg(windows)]
            Self::Windows(units) => {
                use std::os::windows::ffi::OsStringExt;
                Ok(std::ffi::OsString::from_wide(units).into())
            }
            #[cfg(unix)]
            Self::Unix(bytes) => {
                use std::os::unix::ffi::OsStrExt;
                Ok(std::ffi::OsStr::from_bytes(bytes).into())
            }
            _ => Err(Error::Malformed),
        }
    }

    fn absolute(&self) -> bool {
        match self {
            Self::Windows(w) => !w.contains(&0) && windows_absolute(w),
            Self::Unix(b) => b.starts_with(b"/") && !b.contains(&0),
        }
    }
}

// Check drive roots and UNC server/share pairs without interpreting native units
// as Unicode. Filesystem identity, canonicalization and policy belong to the host.
fn windows_absolute(w: &[u16]) -> bool {
    let sep = |c: &u16| matches!(*c, 47 | 92);
    let drive = |p: &[u16]| matches!(p, [65..=90 | 97..=122, 58, s, ..] if sep(s));
    let unc = |p: &[u16]| {
        let mut parts = p.split(sep);
        [parts.next(), parts.next()].iter().all(
            |part| matches!(part, Some(s) if !s.is_empty() && !matches!(*s, [46] | [46,46] | [63])),
        )
    };
    match w {
        [92, 92, 63, 92, 85, 78, 67, 92, rest @ ..] => unc(rest), // \\?\UNC\
        [92, 92, 63, 92, rest @ ..] => drive(rest),
        [a, b, rest @ ..] if sep(a) && sep(b) => unc(rest),
        _ => drive(w),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum Request {
    Ping {},
    /// Explicit apply only. The host must match the trusted configuration and
    /// Profile ID, re-plan locally, gate risks/conflicts and revalidate sources.
    /// A config path selects a configuration, it grants no authority to load it.
    RunPaths {
        config: WirePath,
        profile_id: String,
        paths: Vec<WirePath>,
    },
    /// Same trust checks as RunPaths, but credential steps must never use
    /// the system store. A distinct tag makes older hosts reject the request.
    RunVaultPaths {
        config: WirePath,
        profile_id: String,
        paths: Vec<WirePath>,
    },
    GetStatus {},
    ReloadConfig {},
    /// Secondary-instance / Explorer SendTo path handoff to the active profile's drop pipeline.
    /// Always goes through the host's ExecutionPlan risk/conflict approval gates.
    DropPaths {
        paths: Vec<WirePath>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum Response {
    Pong {},
    /// One terminal outcome per input, in request order. Never replay a batch.
    RunPaths {
        outcomes: Vec<Outcome>,
    },
    Status {
        pending_review: u64,
    },
    Reloaded {},
    DropAccepted {
        preview: bool,
    },
    /// Whole request refused before execution. No offline fallback.
    Rejected {
        reason: Rejection,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Outcome {
    Applied {
        run_id: i64,
    },
    NeedsReview,
    Skipped,
    Failed,
    /// An intent or filesystem change may have committed. Check history, never replay.
    Uncertain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rejection {
    ProfileMismatch,
    Busy,
    Denied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidLength,
    Truncated,
    Malformed,
    Busy,
    /// Only the first open found no server. This alone permits offline apply.
    ServerUnavailable,
    /// Transmission may have started. Consult history, never retry automatically.
    OutcomeUnknown,
    Transport,
    Denied,
}

impl Error {
    pub fn key(self) -> &'static str {
        match self {
            Self::InvalidLength => "ipc.invalid_length",
            Self::Truncated => "ipc.truncated",
            Self::Malformed => "ipc.malformed",
            Self::Busy => "ipc.busy",
            Self::ServerUnavailable => "ipc.server_unavailable",
            Self::OutcomeUnknown => "ipc.outcome_unknown",
            Self::Transport => "ipc.transport",
            Self::Denied => "ipc.denied",
        }
    }
}
impl Rejection {
    pub fn key(self) -> &'static str {
        match self {
            Self::ProfileMismatch => "ipc.profile_mismatch",
            Self::Busy => "ipc.busy",
            Self::Denied => "ipc.denied",
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.key())
    }
}
impl std::error::Error for Error {}

impl Request {
    fn validate(&self) -> Result<(), Error> {
        match self {
            Self::RunPaths {
                config,
                profile_id,
                paths,
            }
            | Self::RunVaultPaths {
                config,
                profile_id,
                paths,
            } => {
                if profile_id.trim().is_empty()
                    || profile_id.contains('\0')
                    || !config.absolute()
                    || paths.is_empty()
                    || paths.len() > MAX_RUN_PATHS
                    || paths.iter().any(|p| {
                        std::mem::discriminant(p) != std::mem::discriminant(config) || !p.absolute()
                    })
                {
                    return Err(Error::Malformed);
                }
            }
            Self::DropPaths { paths } => {
                let Some(first) = paths.first() else {
                    return Err(Error::Malformed);
                };
                if paths.len() > MAX_DROP_PATHS
                    || paths.iter().any(|p| {
                        std::mem::discriminant(p) != std::mem::discriminant(first) || !p.absolute()
                    })
                {
                    return Err(Error::Malformed);
                }
            }
            Self::Ping {} | Self::GetStatus {} | Self::ReloadConfig {} => {}
        }
        Ok(())
    }
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        encode(self)
    }
    pub fn read_from(input: impl Read) -> Result<Self, Error> {
        let req: Self = decode(input)?;
        req.validate()?;
        Ok(req)
    }
}

impl Response {
    fn validate(&self) -> Result<(), Error> {
        if let Self::RunPaths { outcomes } = self {
            if outcomes.is_empty()
                || outcomes.len() > MAX_RUN_PATHS
                || outcomes
                    .iter()
                    .any(|o| matches!(o,Outcome::Applied{run_id} if *run_id<=0))
            {
                return Err(Error::Malformed);
            }
        }
        Ok(())
    }
    pub fn matches_request(&self, req: &Request) -> bool {
        match (self, req) {
            (Self::Rejected { .. }, _)
            | (Self::Pong {}, Request::Ping {})
            | (Self::Status { .. }, Request::GetStatus {})
            | (Self::Reloaded {}, Request::ReloadConfig {})
            | (Self::DropAccepted { .. }, Request::DropPaths { .. }) => true,
            (
                Self::RunPaths { outcomes },
                Request::RunPaths { paths, .. } | Request::RunVaultPaths { paths, .. },
            ) => outcomes.len() == paths.len(),
            _ => false,
        }
    }
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        encode(self)
    }
    pub fn read_from(input: impl Read) -> Result<Self, Error> {
        let reply: Self = decode(input)?;
        reply.validate()?;
        Ok(reply)
    }
}

struct Frame(Vec<u8>);
impl Write for Frame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_BODY_BYTES + 4 - self.0.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn encode(value: &impl Serialize) -> Result<Vec<u8>, Error> {
    let mut frame = Frame(vec![0; 4]);
    serde_json::to_writer(&mut frame, value).map_err(|e| {
        if e.is_io() {
            Error::InvalidLength
        } else {
            Error::Malformed
        }
    })?;
    let len = (frame.0.len() - 4) as u32;
    frame.0[..4].copy_from_slice(&len.to_le_bytes());
    Ok(frame.0)
}
fn decode<T: DeserializeOwned>(mut input: impl Read) -> Result<T, Error> {
    let read_error = |e: io::Error| match e.kind() {
        io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe => Error::Truncated,
        _ => Error::Transport,
    };
    let mut header = [0; 4];
    input.read_exact(&mut header).map_err(read_error)?;
    let len = u32::from_le_bytes(header) as usize;
    if !(1..=MAX_BODY_BYTES).contains(&len) {
        return Err(Error::InvalidLength);
    }
    let mut body = vec![0; len];
    input.read_exact(&mut body).map_err(read_error)?;
    serde_json::from_slice(&body).map_err(|_| Error::Malformed)
}
