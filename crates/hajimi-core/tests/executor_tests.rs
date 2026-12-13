//! Core boundary test: no OS/platform dependency and no forged preview authority.
use hajimi_core::{
    executor::{Executor, Selection},
    fs_ops::*,
    ledger::{LedgerError, RunStatus},
    planner::{PlanInput, Planner},
    LocalizedMessage, Profile,
};
use std::{
    cell::Cell,
    fs::File,
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};
struct Deny(Cell<usize>);
impl Deny {
    fn no<T>(&self) -> io::Result<T> {
        self.0.set(self.0.get() + 1);
        Err(io::ErrorKind::Unsupported.into())
    }
}
impl FsPlatform for Deny {
    fn inspect(&self, _: &Path) -> io::Result<NodeMetadata> {
        self.no()
    }
    fn children(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
        self.no()
    }
    fn open_read(&self, _: &Path, _: &NodeMetadata) -> io::Result<BoundFile> {
        self.no()
    }
    fn create_file(&self, _: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        self.no()
    }
    fn create_dir(&self, _: &Path) -> io::Result<NodeMetadata> {
        self.no()
    }
    fn rename_noreplace(&self, _: &Path, _: &Path, _: &Manifest) -> io::Result<()> {
        self.no()
    }
    fn remove_file_checked(&self, _: &Path, _: &Entry) -> io::Result<()> {
        self.no()
    }
    fn remove_source_file_checked(
        &self,
        _: &Path,
        _: &Entry,
        _: &Path,
        _: &Entry,
    ) -> io::Result<()> {
        self.no()
    }
    fn set_directory_modified(&self, _: &Path, _: &NodeMetadata, _: SystemTime) -> io::Result<()> {
        self.no()
    }
    fn remove_empty_dir_checked(&self, _: &Path, _: &[u8]) -> io::Result<()> {
        self.no()
    }
}
struct NoLedger;
impl hajimi_core::executor::ExecutionLedger for NoLedger {
    fn start(&mut self, _: &str, _: i64) -> Result<i64, LedgerError> {
        panic!("unverified plan must not touch ledger")
    }
    fn append(&mut self, _: &hajimi_core::executor::ExecutionEvent) -> Result<i64, LedgerError> {
        panic!("unverified plan must not touch ledger")
    }
    fn finish(
        &mut self,
        _: i64,
        _: i64,
        _: RunStatus,
        _: LocalizedMessage,
    ) -> Result<(), LedgerError> {
        panic!("unverified plan must not touch ledger")
    }
}
#[test]
fn pure_preview_cannot_authorize_execution() -> Result<(), Box<dyn std::error::Error>> {
    let plan = Planner::build_plan(&PlanInput {
        profile: Profile::new("id", "name"),
        sources: vec![],
        existing: vec![],
    })?;
    let platform = Deny(Cell::new(0));
    let error = Executor::execute(
        &platform,
        &mut NoLedger,
        &plan,
        &Selection::default(),
        &mut NoCancellation,
    )
    .err()
    .ok_or("expected refusal")?;
    assert_eq!(error.message.key, "executor.result");
    assert_eq!(platform.0.get(), 0);
    Ok(())
}
#[test]
fn ordinary_file_conversion_retains_standard_io() -> io::Result<()> {
    let _: fn(File) -> BoundFile = BoundFile::from;
    Ok(())
}
