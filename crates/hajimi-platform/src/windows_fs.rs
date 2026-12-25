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
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_RAMDISK: u32 = 6;
const FILE_NAMED_STREAMS_FLAG: u32 = 0x0004_0000;
const FILE_SUPPORTS_HARD_LINKS_FLAG: u32 = 0x0040_0000;
const FILE_SUPPORTS_TRANSACTIONS_FLAG: u32 = 0x0020_0000;
const MAX_MOTW_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VolumeCaps {
    supports_txf: bool,
    supports_streams: bool,
    supports_hard_links: bool,
}

fn classify_local_volume(drive_type: u32, fs_name: &str, flags: u32) -> io::Result<VolumeCaps> {
    if !matches!(drive_type, DRIVE_REMOVABLE | DRIVE_FIXED | DRIVE_RAMDISK) {
        return Err(unsupported());
    }
    let allowed = fs_name.eq_ignore_ascii_case("NTFS")
        || fs_name.eq_ignore_ascii_case("ReFS")
        || fs_name.eq_ignore_ascii_case("exFAT")
        || fs_name.eq_ignore_ascii_case("FAT32");
    if !allowed {
        return Err(unsupported());
    }
    Ok(VolumeCaps {
        supports_txf: fs_name.eq_ignore_ascii_case("NTFS")
            && (flags & FILE_SUPPORTS_TRANSACTIONS_FLAG != 0),
        supports_streams: flags & FILE_NAMED_STREAMS_FLAG != 0,
        supports_hard_links: fs_name.eq_ignore_ascii_case("NTFS")
            || fs_name.eq_ignore_ascii_case("ReFS")
            || (flags & FILE_SUPPORTS_HARD_LINKS_FLAG != 0),
    })
}

fn is_allowed_stream_name(name: &str) -> bool {
    name == "::$DATA" || name.eq_ignore_ascii_case(":Zone.Identifier:$DATA")
}
#[derive(Default)]
pub struct WindowsFs {
    receipts: RefCell<BTreeMap<PathBuf, Manifest>>,
    trash: RefCell<Option<Box<dyn TrashProvider>>>,
    protect_vault: bool,
}
impl WindowsFs {
    pub fn new() -> Self {
        Self::default()
    }
    /// Exclude vault files from source/target authority, including nested
    /// entries in directory manifests. The vault adapter uses normal I/O.
    pub fn for_organizing() -> Self {
        Self {
            protect_vault: true,
            ..Self::default()
        }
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
                    PlatformErrorKind::Unavailable
                    | PlatformErrorKind::ResourceManagerUnavailable => io::ErrorKind::Unsupported,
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
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with(['.', ' '])
            || part
                .chars()
                .any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
            || hajimi_core::is_windows_reserved_name(part)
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
    let caps = eligible(file)?;
    metadata_with_caps(file, caps)
}

fn metadata_with_caps(file: &File, caps: VolumeCaps) -> io::Result<NodeMetadata> {
    let mut basic = FILE_ATTRIBUTE_TAG_INFO::default();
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
            FileStandardInfo,
            &mut standard as *mut _ as _,
            std::mem::size_of_val(&standard) as u32,
        )
        .map_err(err)?;
    }
    let bad_links = caps.supports_hard_links && standard.NumberOfLinks != 1;
    if basic.FileAttributes & (0x400 | 0x40 | 0x1000 | 0x4000 | 0x40000) != 0
        || bad_links
        || standard.DeletePending.as_bool()
    {
        return Err(unsupported());
    }
    let mut id = FILE_ID_INFO::default();
    let identity = match unsafe {
        GetFileInformationByHandleEx(
            handle(file),
            FileIdInfo,
            &mut id as *mut _ as _,
            std::mem::size_of_val(&id) as u32,
        )
    } {
        Ok(()) => {
            let mut out = id.VolumeSerialNumber.to_le_bytes().to_vec();
            out.extend(id.FileId.Identifier);
            out
        }
        Err(_) => {
            // Fallback for local filesystems (e.g. FAT32/exFAT) that do not expose 128-bit FileIdInfo.
            let mut by_handle = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: live handle and writable stack struct.
            unsafe { GetFileInformationByHandle(handle(file), &mut by_handle) }.map_err(err)?;
            let mut out = u64::from(by_handle.dwVolumeSerialNumber)
                .to_le_bytes()
                .to_vec();
            out.extend(by_handle.nFileIndexLow.to_le_bytes());
            out.extend(by_handle.nFileIndexHigh.to_le_bytes());
            out.extend([0u8; 8]);
            out
        }
    };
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

fn drive_root_from_handle(file: &File) -> io::Result<Vec<u16>> {
    let mut actual = [0u16; 512];
    // SAFETY: live handle and bounded UTF-16 output buffer.
    let n = unsafe {
        GetFinalPathNameByHandleW(handle(file), &mut actual, GETFINALPATHNAMEBYHANDLE_FLAGS(0))
    } as usize;
    if n == 0 || n >= actual.len() {
        return Err(unsupported());
    }
    let final_path = String::from_utf16_lossy(&actual[..n]);
    let trimmed = final_path.strip_prefix(r"\\?\").ok_or_else(unsupported)?;
    let bytes = trimmed.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || &bytes[1..3] != b":\\" {
        return Err(unsupported());
    }
    Ok(vec![
        u16::from(bytes[0]),
        u16::from(b':'),
        u16::from(b'\\'),
        0,
    ])
}

fn eligible(file: &File) -> io::Result<VolumeCaps> {
    let root = drive_root_from_handle(file)?;
    // SAFETY: root is a NUL-terminated drive root such as "C:\\\0".
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    let mut fs = [0u16; 32];
    let mut flags = 0u32;
    // SAFETY: live handle and valid writable output buffers.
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
    let fs_name = String::from_utf16_lossy(&fs[..fs.iter().position(|x| *x == 0).unwrap_or(32)]);
    classify_local_volume(drive_type, &fs_name, flags)
}

/// Hold every ancestor without FILE_SHARE_DELETE, resolving each component no-follow.
fn ancestors(path: &Path) -> io::Result<Vec<File>> {
    path_check(path)?;
    let mut list: Vec<_> = path.ancestors().skip(1).collect();
    list.reverse();
    let mut held = Vec::new();
    for p in list {
        let f = raw_open(p, READ, 3, false, None)?;
        let caps = eligible(&f)?;
        let m = metadata_with_caps(&f, caps)?;
        if m.kind != NodeKind::Directory {
            return Err(invalid());
        }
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
        // 38 = ERROR_HANDLE_EOF (no streams); 1 = ERROR_INVALID_FUNCTION (FS lacks ADS support, e.g. FAT32/exFAT).
        Err(e) if matches!(e.code().0 as u32 & 0xffff, 38 | 1) => return Ok(()),
        Err(e) => return Err(err(e)),
    };
    let result = (|| {
        loop {
            let n = data
                .cStreamName
                .iter()
                .position(|x| *x == 0)
                .unwrap_or(data.cStreamName.len());
            let stream_name = String::from_utf16_lossy(&data.cStreamName[..n]);
            if !is_allowed_stream_name(&stream_name) {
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

fn streams_if_supported(path: &Path, caps: VolumeCaps, tx: Option<HANDLE>) -> io::Result<()> {
    if !caps.supports_streams {
        return Ok(());
    }
    streams(path, tx)
}

fn zone_identifier_path(path: &Path) -> io::Result<Vec<u16>> {
    path_check(path)?;
    let mut out: Vec<u16> = path.as_os_str().encode_wide().collect();
    out.extend(":Zone.Identifier:$DATA".encode_utf16());
    out.push(0);
    Ok(out)
}

fn copy_zone_identifier_stream(source: &Path, target: &Path) -> io::Result<()> {
    use std::io::Write;
    let src_ads = zone_identifier_path(source)?;
    // SAFETY: terminated UTF-16 ADS path, OPEN_EXISTING + FILE_FLAG_OPEN_REPARSE_POINT never follows reparse points.
    let src_handle = match unsafe {
        CreateFileW(
            PCWSTR(src_ads.as_ptr()),
            READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(FLAGS),
            HANDLE::default(),
        )
    } {
        Ok(h) => h,
        Err(e) => {
            let code = e.code().0 as u32 & 0xffff;
            // Absent MOTW or non-ADS source volume: nothing to propagate.
            if matches!(code, 1 | 2 | 3 | 50 | 87 | 123) {
                return Ok(());
            }
            return Err(err(e));
        }
    };
    // SAFETY: handle uniquely transferred to File.
    let mut src_file = unsafe { File::from_raw_handle(src_handle.0) };
    let mut buf = Vec::new();
    Read::take(&mut src_file, (MAX_MOTW_BYTES + 1) as u64).read_to_end(&mut buf)?;
    if buf.len() > MAX_MOTW_BYTES {
        buf.truncate(MAX_MOTW_BYTES);
    }
    let dst_ads = zone_identifier_path(target)?;
    // SAFETY: terminated UTF-16 target ADS path; CREATE_ALWAYS writes only :Zone.Identifier:$DATA without following reparse points.
    let dst_handle = match unsafe {
        CreateFileW(
            PCWSTR(dst_ads.as_ptr()),
            WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            CREATE_ALWAYS,
            FILE_FLAGS_AND_ATTRIBUTES(FLAGS),
            HANDLE::default(),
        )
    } {
        Ok(h) => h,
        Err(e) => {
            let code = e.code().0 as u32 & 0xffff;
            // Target FS (e.g. FAT32/exFAT) does not support ADS: ignore unsupported-volume errors cleanly.
            if matches!(code, 1 | 50 | 87 | 123) {
                return Ok(());
            }
            return Err(err(e));
        }
    };
    // SAFETY: handle uniquely transferred to File.
    let mut dst_file = unsafe { File::from_raw_handle(dst_handle.0) };
    dst_file.write_all(&buf)?;
    dst_file.sync_data()?;
    Ok(())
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
fn verify_tree(root: &Path, expected: &Manifest, tx: Option<HANDLE>) -> io::Result<()> {
    fn walk(
        root: &Path,
        rel: &Path,
        tx: Option<HANDLE>,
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
        let mut f = raw_open(&p, READ, 7, false, tx)?;
        let caps = eligible(&f)?;
        let m = metadata_with_caps(&f, caps)?;
        streams_if_supported(&p, caps, tx)?;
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
            for child in children_tx(&p, tx)? {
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

fn ancestor_caps(held: &[File]) -> io::Result<VolumeCaps> {
    let parent = held.last().ok_or_else(invalid)?;
    eligible(parent)
}

fn create_file_with<F>(path: &Path, inspect_meta: F) -> io::Result<(BoundFile, NodeMetadata)>
where
    F: FnOnce(&File) -> io::Result<NodeMetadata>,
{
    let held = ancestors(path)?;
    // P1-05a: include DELETE right so error-path FileDispositionInfo cleanup succeeds without leaving temp orphans.
    let f = raw_open(path, READ | WRITE | DELETE, 0, true, None)?;
    let m = match inspect_meta(&f) {
        Ok(m) => m,
        Err(e) => {
            let _ = disposition(&f);
            return Err(e);
        }
    };
    Ok((BoundFile::new(f, Box::new(held)), m))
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
            verify_tree(&backup, old, Some(tx.0)).map_err(|e| {
                if e.kind() == io::ErrorKind::InvalidData {
                    io::Error::from(io::ErrorKind::AlreadyExists)
                } else {
                    e
                }
            })?;
            tx.rename(staged, target)?;
            verify_tree(target, new, Some(tx.0))?;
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
                verify_tree(staged, new, Some(tx.0))?;
                tx.rename(&backup, target)?;
                verify_tree(target, old, Some(tx.0))?;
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
        let held = ancestors(path)?;
        let caps = ancestor_caps(&held)?;
        let token = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| invalid())?
            .as_nanos();
        let stage = path.with_file_name(format!(".hajimi-delete-{}-{token}", std::process::id()));
        path_check(&stage)?;
        if caps.supports_txf {
            let tx = Transaction::new()?;
            tx.rename(path, &stage)?;
            verify_tree(&stage, expected, Some(tx.0))?;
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
        } else {
            let a = wide(path);
            let b = wide(&stage);
            // SAFETY: terminated UTF-16 paths; MOVE_FILE_FLAGS(0) refuses to overwrite an existing stage.
            unsafe { MoveFileExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), MOVE_FILE_FLAGS(0)) }
                .map_err(err)?;
            if let Err(e) = verify_tree(&stage, expected, None) {
                let _ = unsafe {
                    MoveFileExW(PCWSTR(b.as_ptr()), PCWSTR(a.as_ptr()), MOVE_FILE_FLAGS(0))
                };
                return Err(e);
            }
            for rel in expected.entries.keys().rev() {
                let p = if rel.as_os_str().is_empty() {
                    stage.clone()
                } else {
                    stage.join(rel)
                };
                let f = raw_open(&p, READ | DELETE, 0, false, None)?;
                disposition(&f)?;
            }
            Ok(())
        }
    }
    fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
        if self.protect_vault && crate::vault_paths::is_reserved_name(path) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let _held = ancestors(path)?;
        let f = raw_open(path, READ, 7, false, None)?;
        let caps = eligible(&f)?;
        let m = metadata_with_caps(&f, caps)?;
        streams_if_supported(path, caps, None)?;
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
        let caps = eligible(&f)?;
        if metadata_with_caps(&f, caps)? != *expected {
            return Err(changed());
        }
        streams_if_supported(path, caps, None)?;
        Ok(BoundFile::new(f, Box::new(held)))
    }
    fn create_file(&self, path: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        create_file_with(path, metadata)
    }
    fn create_dir(&self, path: &Path) -> io::Result<NodeMetadata> {
        let held = ancestors(path)?;
        let caps = ancestor_caps(&held)?;
        let p = wide(path);
        if caps.supports_txf {
            let tx = Transaction::new()?;
            unsafe { CreateDirectoryTransactedW(PCWSTR::null(), PCWSTR(p.as_ptr()), None, tx.0) }
                .map_err(err)?;
            let f = raw_open(path, READ, 7, false, Some(tx.0))?;
            let m = metadata_with_caps(&f, caps)?;
            drop(f);
            tx.commit()?;
            Ok(m)
        } else {
            // SAFETY: terminated UTF-16 path; CreateDirectoryW fails with ERROR_ALREADY_EXISTS if occupied.
            unsafe { CreateDirectoryW(PCWSTR(p.as_ptr()), None) }.map_err(err)?;
            let f = raw_open(path, READ | DELETE, 0, false, None)?;
            match metadata_with_caps(&f, caps) {
                Ok(m) => Ok(m),
                Err(e) => {
                    let _ = disposition(&f);
                    Err(e)
                }
            }
        }
    }
    fn rename_noreplace(&self, from: &Path, to: &Path, expected: &Manifest) -> io::Result<()> {
        let held_a = ancestors(from)?;
        let held_b = ancestors(to)?;
        let caps_a = ancestor_caps(&held_a)?;
        let caps_b = ancestor_caps(&held_b)?;
        self.receipts.borrow_mut().remove(to);
        if caps_a.supports_txf && caps_b.supports_txf {
            let tx = Transaction::new()?;
            tx.rename(from, to)?;
            verify_tree(to, expected, Some(tx.0))?;
            tx.commit()?;
        } else {
            verify_tree(from, expected, None)?;
            let a = wide(from);
            let b = wide(to);
            // SAFETY: terminated UTF-16 paths; MOVE_FILE_FLAGS(0) atomically rejects an occupied target.
            unsafe { MoveFileExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), MOVE_FILE_FLAGS(0)) }
                .map_err(err)?;
        }
        self.receipts
            .borrow_mut()
            .insert(to.to_owned(), expected.clone());
        Ok(())
    }
    fn remove_file_checked(&self, path: &Path, expected: &Entry) -> io::Result<()> {
        let _held = ancestors(path)?;
        let mut f = raw_open(path, READ | DELETE, 0, false, None)?;
        let caps = eligible(&f)?;
        streams_if_supported(path, caps, None)?;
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
        let p_caps = eligible(&p)?;
        streams_if_supported(preserved, p_caps, None)?;
        verify_file(&mut p, copy)?;
        let mut f = raw_open(path, READ | DELETE, 0, false, None)?;
        let f_caps = eligible(&f)?;
        streams_if_supported(path, f_caps, None)?;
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
    fn propagate_motw(&self, source: &Path, target: &Path) -> io::Result<()> {
        let _src_ancestors = ancestors(source)?;
        let _dst_ancestors = ancestors(target)?;
        copy_zone_identifier_stream(source, target)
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

#[cfg(test)]
mod tests {
    use super::*;

    // P1-01: Local volume classifier allows NTFS/ReFS/exFAT/FAT32 on local drives and rejects remote/CD/unknown FS.
    #[test]
    fn classify_local_volume_accepts_safe_local_filesystems_and_rejects_remote() {
        let ntfs = classify_local_volume(
            DRIVE_FIXED,
            "NTFS",
            FILE_SUPPORTS_TRANSACTIONS_FLAG
                | FILE_NAMED_STREAMS_FLAG
                | FILE_SUPPORTS_HARD_LINKS_FLAG,
        )
        .unwrap_or_else(|e| panic!("NTFS rejected: {e}"));
        assert!(ntfs.supports_txf);
        assert!(ntfs.supports_streams);
        assert!(ntfs.supports_hard_links);

        let refs = classify_local_volume(DRIVE_FIXED, "ReFS", FILE_NAMED_STREAMS_FLAG)
            .unwrap_or_else(|e| panic!("ReFS rejected: {e}"));
        assert!(!refs.supports_txf);
        assert!(refs.supports_streams);
        assert!(refs.supports_hard_links);

        let exfat = classify_local_volume(DRIVE_REMOVABLE, "exFAT", 0)
            .unwrap_or_else(|e| panic!("exFAT rejected: {e}"));
        assert!(!exfat.supports_txf);
        assert!(!exfat.supports_streams);
        assert!(!exfat.supports_hard_links);

        let fat32 = classify_local_volume(DRIVE_REMOVABLE, "FAT32", 0)
            .unwrap_or_else(|e| panic!("FAT32 rejected: {e}"));
        assert!(!fat32.supports_txf);
        assert!(!fat32.supports_streams);
        assert!(!fat32.supports_hard_links);

        // DRIVE_REMOTE (4) and DRIVE_CDROM (5) and unknown filesystems must be rejected.
        assert!(classify_local_volume(4, "NTFS", FILE_SUPPORTS_TRANSACTIONS_FLAG).is_err());
        assert!(classify_local_volume(5, "NTFS", FILE_SUPPORTS_TRANSACTIONS_FLAG).is_err());
        assert!(classify_local_volume(DRIVE_FIXED, "UDF", 0).is_err());
    }

    // P1-01: Stream allowlist permits only default ::$DATA and browser :Zone.Identifier:$DATA (case-insensitive).
    #[test]
    fn stream_allowlist_accepts_default_and_motw_only() {
        assert!(is_allowed_stream_name("::$DATA"));
        assert!(is_allowed_stream_name(":Zone.Identifier:$DATA"));
        assert!(is_allowed_stream_name(":zone.identifier:$data"));
        assert!(!is_allowed_stream_name(":evil:$DATA"));
        assert!(!is_allowed_stream_name(":Zone.Identifier.extra:$DATA"));
        assert!(!is_allowed_stream_name(":secret:$DATA"));
    }

    // P1-05a: create_file opens with DELETE right so metadata-failure cleanup removes the temp file cleanly.
    #[test]
    fn create_file_error_cleanup_removes_temp_orphan() {
        // Keep this injected failure fixture beside the test binary. The ambient
        // runner temp path may be an 8.3 alias/reparse chain rejected by ancestors().
        let dir = std::env::current_exe()
            .unwrap_or_else(|e| panic!("current exe: {e}"))
            .with_file_name(format!(
                "hajimi-p105a-orphan-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
        std::fs::create_dir(&dir).unwrap_or_else(|e| panic!("temp dir: {e}"));
        let temp_file = dir.join("temp-orphan.bin");
        let mut injected = false;
        let res = create_file_with(&temp_file, |_| {
            injected = true;
            Err(unsupported())
        });
        assert!(
            injected,
            "metadata failure injection callback was not called"
        );
        assert!(res.is_err());
        assert!(
            !temp_file.exists(),
            "P1-05a regression: temp orphan file leaked on create_file error path"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
