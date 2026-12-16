//! Local NTFS user-mode authority: no-follow opens and handle identity checks.
//! Existing TxF publishes isolate/verify trees; Shell recycling is a separate reversible stage.
#![allow(unsafe_code)] // Documented Win32 calls; File/Transaction own every returned handle.
use crate::{windows::WindowsPlatform, TrashProvider};
use hajimi_core::fs_ops::*;
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{self, Read},
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Path, PathBuf},
    time::SystemTime,
};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Storage::FileSystem::*,
    },
};
const READ: u32 = 0x80000000;
const WRITE: u32 = 0x40000000;
const DELETE: u32 = 0x10000;
const FLAGS: u32 = 0x02200000;
#[derive(Default)]
pub struct WindowsFs {
    receipts: RefCell<BTreeMap<PathBuf, Manifest>>,
    trash: RefCell<Option<Box<dyn TrashProvider>>>,
}
impl WindowsFs {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_trash_provider(provider: Box<dyn TrashProvider>) -> Self {
        Self {
            trash: RefCell::new(Some(provider)),
            ..Self::default()
        }
    }
    /// Compare and publish bounded UTF-8 config text under the same NTFS transaction.
    /// Ancestors cannot be exchanged while the final no-follow handle is held.
    pub fn publish_text(path: &Path, expected: Option<&str>, text: &str) -> io::Result<()> {
        use std::io::{Seek, Write};
        let _parents = ancestors(path)?;
        let tx = Transaction::new()?;
        let mut file = raw_open(path, READ | WRITE, 0, expected.is_none(), Some(tx.0))?;
        let meta = metadata(&file)?;
        if meta.kind != NodeKind::File || meta.size != expected.map_or(0, |s| s.len() as u64) {
            return Err(changed());
        }
        streams(path, Some(tx.0))?;
        if let Some(before) = expected {
            let mut found = String::new();
            file.read_to_string(&mut found)?;
            if before != found {
                return Err(changed());
            }
            file.rewind()?;
            file.set_len(0)?;
        }
        file.write_all(text.as_bytes())?;
        drop(file);
        tx.commit()
    }
    fn recycle(&self, path: &Path) -> io::Result<()> {
        let mut provider = self.trash.borrow_mut();
        if provider.is_none() {
            *provider = Some(Box::new(
                WindowsPlatform::new("HAJIMI-Drop", &std::env::current_exe()?, &[])
                    .map_err(|_| unsupported())?,
            ));
        }
        provider
            .as_mut()
            .ok_or_else(unsupported)?
            .move_to_trash(&PathBuf::from(path.to_string_lossy().replace('/', "\\")))
            .map_err(|e| {
                use crate::PlatformErrorKind;
                io::Error::from(match e.kind {
                    PlatformErrorKind::PermissionDenied => io::ErrorKind::PermissionDenied,
                    PlatformErrorKind::Unavailable => io::ErrorKind::Unsupported,
                    PlatformErrorKind::InvalidInput => io::ErrorKind::InvalidInput,
                    PlatformErrorKind::Io => io::ErrorKind::Other,
                })
            })
    }
}
fn verified_current(platform: &WindowsFs, path: &Path, expected: &Manifest) -> io::Result<()> {
    if manifest(platform, path).map_err(|_| changed())? != *expected {
        return Err(changed());
    }
    Ok(())
}
fn fs_error(e: io::Error, committed: bool) -> FsError {
    let kind = match e.kind() {
        io::ErrorKind::AlreadyExists => FsErrorKind::Conflict,
        io::ErrorKind::InvalidData => FsErrorKind::SourceChanged,
        io::ErrorKind::Unsupported => FsErrorKind::Unsupported,
        io::ErrorKind::PermissionDenied => FsErrorKind::PermissionDenied,
        _ => FsErrorKind::Io,
    };
    let mut message = hajimi_core::LocalizedMessage::new("fs.operation_failed");
    message.params.insert("reason".into(), "platform".into());
    message.params.insert("committed".into(), committed.into());
    FsError {
        kind,
        committed,
        message,
        cleanup_failures: Vec::new(),
    }
}
fn err(e: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error((e.code().0 as u32 & 0xffff) as i32)
}
fn unsupported() -> io::Error {
    io::ErrorKind::Unsupported.into()
}
fn invalid() -> io::Error {
    io::ErrorKind::InvalidInput.into()
}
fn changed() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}
fn handle(f: &File) -> HANDLE {
    HANDLE(f.as_raw_handle())
}
fn path_check(path: &Path) -> io::Result<()> {
    let s = path.to_str().ok_or_else(invalid)?.replace('\\', "/");
    let b = s.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || &b[1..3] != b":/" || s.len() > 240 {
        return Err(invalid());
    }
    if s.len() == 3 {
        return Ok(());
    }
    for part in s[3..].split('/') {
        let stem = part.split('.').next().unwrap_or("").to_uppercase();
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with(['.', ' '])
            || part
                .chars()
                .any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
            || matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
            || ["COM", "LPT"].iter().any(|p| {
                stem.strip_prefix(p).is_some_and(|s| {
                    matches!(
                        s,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
            })
        {
            return Err(invalid());
        }
    }
    Ok(())
}
fn raw_open(
    path: &Path,
    access: u32,
    share: u32,
    create: bool,
    tx: Option<HANDLE>,
) -> io::Result<File> {
    let file = if let Some(tx) = tx {
        let p = wide(path);
        // SAFETY: UTF16 name is terminated; handle is transferred exactly once to File.
        let h = unsafe {
            CreateFileTransactedW(
                PCWSTR(p.as_ptr()),
                access,
                FILE_SHARE_MODE(share),
                None,
                if create { CREATE_NEW } else { OPEN_EXISTING },
                FILE_FLAGS_AND_ATTRIBUTES(FLAGS),
                HANDLE::default(),
                tx,
                None,
                None,
            )
        }
        .map_err(err)?;
        unsafe { File::from_raw_handle(h.0) }
    } else {
        OpenOptions::new()
            .access_mode(access)
            .share_mode(share)
            .custom_flags(FLAGS)
            .create_new(create)
            .open(path)?
    };
    if tx.is_none() && !create {
        metadata(&file)?;
        normalized(&file, path)?;
    }
    Ok(file)
}
fn normalized(file: &File, path: &Path) -> io::Result<()> {
    let mut actual = [0u16; 512];
    let n = unsafe {
        GetFinalPathNameByHandleW(handle(file), &mut actual, GETFINALPATHNAMEBYHANDLE_FLAGS(0))
    } as usize;
    if n == 0 || n >= actual.len() {
        return Err(unsupported());
    }
    let actual = String::from_utf16_lossy(&actual[..n]);
    let expected = format!("\\\\?\\{}", path.display()).replace('/', "\\");
    if actual.trim_end_matches('\\').to_lowercase()
        != expected.trim_end_matches('\\').to_lowercase()
    {
        return Err(unsupported());
    }
    Ok(())
}
fn metadata(file: &File) -> io::Result<NodeMetadata> {
    let mut basic = FILE_ATTRIBUTE_TAG_INFO::default();
    let mut id = FILE_ID_INFO::default();
    let mut standard = FILE_STANDARD_INFO::default();
    // SAFETY: initialized correctly sized output buffers, live handle.
    unsafe {
        GetFileInformationByHandleEx(
            handle(file),
            FileAttributeTagInfo,
            &mut basic as *mut _ as _,
            std::mem::size_of_val(&basic) as u32,
        )
        .map_err(err)?;
        GetFileInformationByHandleEx(
            handle(file),
            FileIdInfo,
            &mut id as *mut _ as _,
            std::mem::size_of_val(&id) as u32,
        )
        .map_err(err)?;
        GetFileInformationByHandleEx(
            handle(file),
            FileStandardInfo,
            &mut standard as *mut _ as _,
            std::mem::size_of_val(&standard) as u32,
        )
        .map_err(err)?;
    }
    if basic.FileAttributes & (0x400 | 0x40 | 0x1000 | 0x4000 | 0x40000) != 0
        || standard.NumberOfLinks != 1
        || standard.DeletePending.as_bool()
    {
        return Err(unsupported());
    }
    let mut identity = id.VolumeSerialNumber.to_le_bytes().to_vec();
    identity.extend(id.FileId.Identifier);
    let m = file.metadata()?;
    Ok(NodeMetadata {
        identity,
        kind: if m.is_dir() {
            NodeKind::Directory
        } else if m.is_file() {
            NodeKind::File
        } else {
            return Err(unsupported());
        },
        size: if m.is_dir() { 0 } else { m.len() },
        modified: m.modified()?,
        hidden: Some(basic.FileAttributes & 0x2 != 0),
    })
}
fn eligible(file: &File) -> io::Result<()> {
    let mut fs = [0u16; 32];
    let mut flags = 0u32;
    unsafe {
        GetVolumeInformationByHandleW(
            handle(file),
            None,
            None,
            None,
            Some(&mut flags),
            Some(&mut fs),
        )
        .map_err(err)?;
    }
    if String::from_utf16_lossy(&fs[..fs.iter().position(|x| *x == 0).unwrap_or(32)]) != "NTFS"
        || flags & 0x00200000 == 0
    {
        return Err(unsupported());
    }
    Ok(())
}
/// Hold every ancestor without FILE_SHARE_DELETE, resolving each component no-follow.
fn ancestors(path: &Path) -> io::Result<Vec<File>> {
    path_check(path)?;
    let mut list: Vec<_> = path.ancestors().skip(1).collect();
    list.reverse();
    let mut held = Vec::new();
    for p in list {
        let f = raw_open(p, READ, 3, false, None)?;
        let m = metadata(&f)?;
        if m.kind != NodeKind::Directory {
            return Err(invalid());
        }
        eligible(&f)?;
        normalized(&f, p)?;
        held.push(f);
    }
    Ok(held)
}
fn streams(path: &Path, tx: Option<HANDLE>) -> io::Result<()> {
    let p = wide(path);
    let mut data = WIN32_FIND_STREAM_DATA::default();
    let found = unsafe {
        if let Some(tx) = tx {
            FindFirstStreamTransactedW(
                PCWSTR(p.as_ptr()),
                FindStreamInfoStandard,
                &mut data as *mut _ as _,
                0,
                tx,
            )
        } else {
            FindFirstStreamW(
                PCWSTR(p.as_ptr()),
                FindStreamInfoStandard,
                &mut data as *mut _ as _,
                0,
            )
        }
    };
    let h = match found {
        Ok(h) => h,
        Err(e) if e.code().0 as u32 & 0xffff == 38 => return Ok(()),
        Err(e) => return Err(err(e)),
    };
    let result = (|| {
        loop {
            let n = data
                .cStreamName
                .iter()
                .position(|x| *x == 0)
                .unwrap_or(data.cStreamName.len());
            if String::from_utf16_lossy(&data.cStreamName[..n]) != "::$DATA" {
                return Err(unsupported());
            }
            match unsafe { FindNextStreamW(h, &mut data as *mut _ as _) } {
                Ok(()) => {}
                Err(e) if e.code().0 as u32 & 0xffff == 38 => break,
                Err(e) => return Err(err(e)),
            }
        }
        Ok(())
    })();
    unsafe {
        let _ = FindClose(h);
    }
    result
}
fn children_tx(path: &Path, tx: Option<HANDLE>) -> io::Result<Vec<PathBuf>> {
    let p = wide(&path.join("*"));
    let mut data = WIN32_FIND_DATAW::default();
    let found = unsafe {
        if let Some(tx) = tx {
            FindFirstFileTransactedW(
                PCWSTR(p.as_ptr()),
                FindExInfoStandard,
                &mut data as *mut _ as _,
                FindExSearchNameMatch,
                None,
                0,
                tx,
            )
        } else {
            FindFirstFileW(PCWSTR(p.as_ptr()), &mut data)
        }
    };
    let h = match found {
        Ok(h) => h,
        Err(e) if e.code().0 as u32 & 0xffff == 2 => return Ok(Vec::new()),
        Err(e) => return Err(err(e)),
    };
    let result = (|| {
        let mut out = Vec::new();
        loop {
            let n = data
                .cFileName
                .iter()
                .position(|x| *x == 0)
                .ok_or_else(unsupported)?;
            let name = String::from_utf16(&data.cFileName[..n]).map_err(|_| unsupported())?;
            if name != "." && name != ".." {
                let p = path.join(name);
                path_check(&p)?;
                out.push(p);
                if out.len() > 65536 {
                    return Err(unsupported());
                }
            }
            match unsafe { FindNextFileW(h, &mut data) } {
                Ok(()) => {}
                Err(e) if e.code().0 as u32 & 0xffff == 18 => break,
                Err(e) => return Err(err(e)),
            }
        }
        Ok(out)
    })();
    unsafe {
        let _ = FindClose(h);
    }
    result
}
struct Transaction(HANDLE);
impl Transaction {
    fn new() -> io::Result<Self> {
        Ok(Self(
            unsafe {
                CreateTransaction(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    30000,
                    PCWSTR::null(),
                )
            }
            .map_err(err)?,
        ))
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let a = wide(from);
        let b = wide(to);
        unsafe {
            MoveFileTransactedW(
                PCWSTR(a.as_ptr()),
                PCWSTR(b.as_ptr()),
                None,
                None,
                MOVE_FILE_FLAGS(0),
                self.0,
            )
        }
        .map_err(err)
    }
    fn commit(&self) -> io::Result<()> {
        unsafe { CommitTransaction(self.0) }.map_err(err)
    }
}
impl Drop for Transaction {
    fn drop(&mut self) {
        unsafe {
            let _ = RollbackTransaction(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}
fn digest(file: &mut File) -> io::Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut b = [0; 65536];
    loop {
        let n = file.read(&mut b)?;
        if n == 0 {
            break;
        }
        hash.update(&b[..n]);
    }
    Ok(hash.finalize().into())
}
fn verify_tree(root: &Path, expected: &Manifest, tx: HANDLE) -> io::Result<()> {
    fn walk(
        root: &Path,
        rel: &Path,
        tx: HANDLE,
        out: &mut BTreeMap<PathBuf, Entry>,
        depth: usize,
    ) -> io::Result<()> {
        if depth > 128 || out.len() >= 65536 {
            return Err(unsupported());
        }
        let p = if rel.as_os_str().is_empty() {
            root.to_owned()
        } else {
            root.join(rel)
        };
        path_check(&p)?;
        let mut f = raw_open(&p, READ, 7, false, Some(tx))?;
        let m = metadata(&f)?;
        streams(&p, Some(tx))?;
        let sha256 = if m.kind == NodeKind::File {
            Some(digest(&mut f)?)
        } else {
            None
        };
        let dir = m.kind == NodeKind::Directory;
        out.insert(
            rel.to_owned(),
            Entry {
                metadata: m,
                sha256,
            },
        );
        if dir {
            for child in children_tx(&p, Some(tx))? {
                walk(
                    root,
                    &rel.join(child.file_name().ok_or_else(invalid)?),
                    tx,
                    out,
                    depth + 1,
                )?;
            }
        }
        Ok(())
    }
    let mut actual = BTreeMap::new();
    walk(root, Path::new(""), tx, &mut actual, 0)?;
    if actual != expected.entries {
        return Err(changed());
    }
    Ok(())
}
fn disposition(file: &File) -> io::Result<()> {
    let data = FILE_DISPOSITION_INFO {
        DeleteFile: true.into(),
    };
    unsafe {
        SetFileInformationByHandle(
            handle(file),
            FileDispositionInfo,
            &data as *const _ as _,
            std::mem::size_of_val(&data) as u32,
        )
    }
    .map_err(err)
}
fn verify_file(f: &mut File, expected: &Entry) -> io::Result<()> {
    if metadata(f)? != expected.metadata {
        return Err(changed());
    }
    if let Some(hash) = expected.sha256 {
        if digest(f)? != hash {
            return Err(changed());
        }
    }
    Ok(())
}
impl FsPlatform for WindowsFs {
    fn trash_verified(
        &self,
        path: &Path,
        isolation: &Path,
        expected: &Manifest,
    ) -> Result<(), FsError> {
        self.rename_noreplace(path, isolation, expected)
            .map_err(|e| fs_error(e, false))?;
        self.take_publish_receipt(isolation);
        // Shell recycling is not part of the NTFS transaction; retain/restorably isolate first.
        let recycled =
            verified_current(self, isolation, expected).and_then(|()| self.recycle(isolation));
        if let Err(e) = recycled {
            let mut failure = fs_error(e, false);
            if let Err(e) = self.rename_noreplace(isolation, path, expected) {
                failure.committed = true;
                failure
                    .message
                    .params
                    .insert("committed".into(), true.into());
                failure.cleanup_failures.push(CleanupFailure {
                    path: isolation.to_owned(),
                    kind: fs_error(e, false).kind,
                });
            } else {
                self.take_publish_receipt(path);
            }
            return Err(failure);
        }
        Ok(())
    }
    fn replace_verified(
        &self,
        staged: &Path,
        target: &Path,
        new: &Manifest,
        old: &Manifest,
        trash_existing: bool,
    ) -> Result<(), FsError> {
        let backup = target.with_file_name(format!(
            ".hajimi-replaced-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        self.receipts.borrow_mut().remove(target);
        let publish = (|| {
            let _a = ancestors(staged)?;
            let _b = ancestors(target)?;
            let tx = Transaction::new()?;
            tx.rename(target, &backup)?;
            verify_tree(&backup, old, tx.0).map_err(|e| {
                if e.kind() == io::ErrorKind::InvalidData {
                    io::Error::from(io::ErrorKind::AlreadyExists)
                } else {
                    e
                }
            })?;
            tx.rename(staged, target)?;
            verify_tree(target, new, tx.0)?;
            tx.commit()
        })();
        publish.map_err(|e| fs_error(e, false))?;
        self.receipts
            .borrow_mut()
            .insert(target.to_owned(), new.clone());
        let dispose = if trash_existing {
            verified_current(self, &backup, old).and_then(|()| self.recycle(&backup))
        } else {
            self.delete_verified(&backup, old)
        };
        if let Err(e) = dispose {
            let mut failure = fs_error(e, false);
            // Refuse rollback over externally modified output/backup. Never overwrite a foreign object.
            let restore = (|| {
                let _a = ancestors(target)?;
                let _b = ancestors(staged)?;
                let tx = Transaction::new()?;
                tx.rename(target, staged)?;
                verify_tree(staged, new, tx.0)?;
                tx.rename(&backup, target)?;
                verify_tree(target, old, tx.0)?;
                tx.commit()
            })();
            if let Err(e) = restore {
                failure.committed = true;
                failure
                    .message
                    .params
                    .insert("committed".into(), true.into());
                failure.cleanup_failures.push(CleanupFailure {
                    path: backup,
                    kind: fs_error(e, false).kind,
                });
            } else {
                self.receipts.borrow_mut().remove(target);
            }
            return Err(failure);
        }
        Ok(())
    }
    fn same_volume(&self, source: &Path, parent: &Path) -> io::Result<bool> {
        let a = self.inspect(source)?;
        let b = self.inspect(parent)?;
        Ok(a.identity[..8] == b.identity[..8])
    }
    fn bind_ancestors(
        &self,
        expected: &[(PathBuf, Vec<u8>)],
    ) -> io::Result<Box<dyn std::any::Any>> {
        let mut held = Vec::new();
        let mut sorted: Vec<_> = expected.iter().collect();
        sorted.sort_by_key(|(p, _)| p.components().count());
        for (path, id) in sorted {
            let parents = ancestors(path)?;
            let f = raw_open(path, READ, 3, false, None)?;
            if metadata(&f)?.identity != *id {
                return Err(changed());
            }
            held.extend(parents);
            held.push(f);
        }
        Ok(Box::new(held))
    }
    fn take_publish_receipt(&self, target: &Path) -> Option<Manifest> {
        self.receipts.borrow_mut().remove(target)
    }
    fn delete_verified(&self, path: &Path, expected: &Manifest) -> io::Result<()> {
        let _held = ancestors(path)?;
        let token = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| invalid())?
            .as_nanos();
        let stage = path.with_file_name(format!(".hajimi-delete-{}-{token}", std::process::id()));
        path_check(&stage)?;
        let tx = Transaction::new()?;
        tx.rename(path, &stage)?;
        verify_tree(&stage, expected, tx.0)?;
        for rel in expected.entries.keys().rev() {
            let p = if rel.as_os_str().is_empty() {
                stage.clone()
            } else {
                stage.join(rel)
            };
            let f = raw_open(&p, READ | DELETE, 7, false, Some(tx.0))?;
            disposition(&f)?;
        }
        tx.commit()
    }
    fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
        let _held = ancestors(path)?;
        let f = raw_open(path, READ, 7, false, None)?;
        eligible(&f)?;
        let m = metadata(&f)?;
        streams(path, None)?;
        Ok(m)
    }
    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        let _held = ancestors(path)?;
        let f = raw_open(path, READ, 1, false, None)?;
        if metadata(&f)?.kind != NodeKind::Directory {
            return Err(invalid());
        }
        children_tx(path, None)
    }
    fn open_read(&self, path: &Path, expected: &NodeMetadata) -> io::Result<BoundFile> {
        let held = ancestors(path)?;
        let f = raw_open(path, READ, 1, false, None)?;
        if metadata(&f)? != *expected {
            return Err(changed());
        }
        streams(path, None)?;
        Ok(BoundFile::new(f, Box::new(held)))
    }
    fn create_file(&self, path: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        let held = ancestors(path)?;
        let f = raw_open(path, READ | WRITE, 0, true, None)?;
        let m = match metadata(&f) {
            Ok(m) => m,
            Err(e) => {
                let _ = disposition(&f);
                return Err(e);
            }
        };
        Ok((BoundFile::new(f, Box::new(held)), m))
    }
    fn create_dir(&self, path: &Path) -> io::Result<NodeMetadata> {
        let _held = ancestors(path)?;
        let tx = Transaction::new()?;
        let p = wide(path);
        unsafe { CreateDirectoryTransactedW(PCWSTR::null(), PCWSTR(p.as_ptr()), None, tx.0) }
            .map_err(err)?;
        let f = raw_open(path, READ, 7, false, Some(tx.0))?;
        let m = metadata(&f)?;
        drop(f);
        tx.commit()?;
        Ok(m)
    }
    fn rename_noreplace(&self, from: &Path, to: &Path, expected: &Manifest) -> io::Result<()> {
        let _a = ancestors(from)?;
        let _b = ancestors(to)?;
        let tx = Transaction::new()?;
        self.receipts.borrow_mut().remove(to);
        tx.rename(from, to)?;
        verify_tree(to, expected, tx.0)?;
        tx.commit()?;
        self.receipts
            .borrow_mut()
            .insert(to.to_owned(), expected.clone());
        Ok(())
    }
    fn remove_file_checked(&self, path: &Path, expected: &Entry) -> io::Result<()> {
        let _held = ancestors(path)?;
        let mut f = raw_open(path, READ | DELETE, 0, false, None)?;
        streams(path, None)?;
        verify_file(&mut f, expected)?;
        disposition(&f)
    }
    fn remove_source_file_checked(
        &self,
        path: &Path,
        expected: &Entry,
        preserved: &Path,
        copy: &Entry,
    ) -> io::Result<()> {
        let _a = ancestors(path)?;
        let _b = ancestors(preserved)?;
        let mut p = raw_open(preserved, READ, 1, false, None)?;
        streams(preserved, None)?;
        verify_file(&mut p, copy)?;
        let mut f = raw_open(path, READ | DELETE, 0, false, None)?;
        streams(path, None)?;
        verify_file(&mut f, expected)?;
        disposition(&f)
    }
    fn set_directory_modified(
        &self,
        path: &Path,
        expected: &NodeMetadata,
        modified: SystemTime,
    ) -> io::Result<()> {
        let _held = ancestors(path)?;
        let f = raw_open(path, READ | 0x100, 0, false, None)?;
        if metadata(&f)? != *expected {
            return Err(changed());
        }
        f.set_modified(modified)
    }
    fn remove_empty_dir_checked(&self, path: &Path, identity: &[u8]) -> io::Result<()> {
        let _held = ancestors(path)?;
        let f = raw_open(path, READ | DELETE, 0, false, None)?;
        let m = metadata(&f)?;
        if m.identity != identity || m.kind != NodeKind::Directory {
            return Err(changed());
        }
        disposition(&f)
    }
}
