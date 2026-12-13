//! Bounded local IPC between the CLI and desktop host. Only
//! [`Error::ServerUnavailable`] permits offline execution of a delegated apply.
pub mod protocol;
pub use protocol::*;
#[cfg(windows)]
pub mod windows_pipe;
