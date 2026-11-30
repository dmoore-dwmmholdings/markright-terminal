//! The file-system boundary of the storage layer.
//!
//! Every disk operation goes through [`Fs`], so tests can inject disk-full,
//! permission and I/O failures at an exact step ([`FaultFs`]). [`RealFs`]
//! is the production implementation on `std::fs`.

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Kind of a directory entry. Symbolic links are reported, never followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

/// Metadata of one path, read without following a final symbolic link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryInfo {
    pub kind: EntryKind,
    pub len: u64,
    pub readonly: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: OsString,
    pub kind: EntryKind,
}

/// Disk operations used by the storage layer.
pub trait Fs: fmt::Debug + Send + Sync {
    /// Read a regular file, refusing a final symbolic link, up to `limit`
    /// bytes. A larger file is an `io::ErrorKind::FileTooLarge` error.
    fn read(&self, path: &Path, limit: u64) -> io::Result<Vec<u8>>;
    /// Create a new file (it must not exist), write `data` and flush it to
    /// stable storage.
    fn write_new(&self, path: &Path, data: &[u8]) -> io::Result<()>;
    /// Create a new file with the contents of `from`, flushed to stable
    /// storage. Returns the number of bytes copied.
    fn copy_new(&self, from: &Path, to: &Path, limit: u64) -> io::Result<u64>;
    /// Atomically rename, replacing `to` if it exists.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Create a hard link. Fails if `to` exists (no-clobber publish).
    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    fn remove_dir(&self, path: &Path) -> io::Result<()>;
    fn create_dir(&self, path: &Path) -> io::Result<()>;
    /// Flush a directory's entries to stable storage (no-op where the
    /// platform has no directory sync).
    fn sync_dir(&self, path: &Path) -> io::Result<()>;
    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>>;
    fn entry(&self, path: &Path) -> io::Result<EntryInfo>;
    /// Give `to` the permissions of `from` (best effort).
    fn copy_permissions(&self, from: &Path, to: &Path) -> io::Result<()>;
}

/// Production file system on `std::fs`.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealFs;

#[cfg(target_os = "macos")]
const O_NOFOLLOW: i32 = 0x0100;
#[cfg(any(target_os = "linux", target_os = "android"))]
const O_NOFOLLOW: i32 = 0o400000;

fn open_nofollow(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(O_NOFOLLOW);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

fn read_limited(mut file: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    file.by_ref()
        .take(limit.saturating_add(1))
        .read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "file exceeds the storage limit",
        ));
    }
    Ok(data)
}

fn kind_of(meta: &fs::Metadata) -> EntryKind {
    let t = meta.file_type();
    if t.is_symlink() {
        EntryKind::Symlink
    } else if t.is_dir() {
        EntryKind::Dir
    } else if t.is_file() {
        EntryKind::File
    } else {
        EntryKind::Other
    }
}

impl Fs for RealFs {
    fn read(&self, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
        read_limited(open_nofollow(path)?, limit)
    }

    fn write_new(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(data)?;
        file.sync_all()
    }

    fn copy_new(&self, from: &Path, to: &Path, limit: u64) -> io::Result<u64> {
        let source = File::open(from)?;
        if !source.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        let mut file = OpenOptions::new().write(true).create_new(true).open(to)?;
        let copied = io::copy(&mut source.take(limit.saturating_add(1)), &mut file)?;
        if copied > limit {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "file exceeds the storage limit",
            ));
        }
        file.sync_all()?;
        Ok(copied)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::hard_link(from, to)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir(path)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        fs::create_dir(path)
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        #[cfg(unix)]
        {
            File::open(path)?.sync_all()
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Ok(())
        }
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let meta = fs::symlink_metadata(entry.path())?;
            out.push(DirEntry {
                name: entry.file_name(),
                kind: kind_of(&meta),
            });
        }
        Ok(out)
    }

    fn entry(&self, path: &Path) -> io::Result<EntryInfo> {
        let meta = fs::symlink_metadata(path)?;
        Ok(EntryInfo {
            kind: kind_of(&meta),
            len: meta.len(),
            readonly: meta.permissions().readonly(),
        })
    }

    fn copy_permissions(&self, from: &Path, to: &Path) -> io::Result<()> {
        let perms = fs::symlink_metadata(from)?.permissions();
        fs::set_permissions(to, perms)
    }
}

/// A file-system operation, for fault injection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Read,
    /// Writing file contents (a fault here leaves a partial file, as a real
    /// disk-full error does).
    Write,
    /// Flushing a written file (`fsync`).
    Sync,
    Copy,
    Rename,
    Link,
    RemoveFile,
    RemoveDir,
    CreateDir,
    SyncDir,
    ReadDir,
    Entry,
}

/// The error a fault produces. On Unix these are the real OS error codes
/// (`ENOSPC`, `EACCES`), so classification is tested end to end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectedError {
    DiskFull,
    PermissionDenied,
    Io,
}

impl InjectedError {
    pub fn to_io(self) -> io::Error {
        match self {
            #[cfg(unix)]
            InjectedError::DiskFull => io::Error::from_raw_os_error(28),
            #[cfg(not(unix))]
            InjectedError::DiskFull => {
                io::Error::new(io::ErrorKind::StorageFull, "injected: disk full")
            }
            #[cfg(unix)]
            InjectedError::PermissionDenied => io::Error::from_raw_os_error(13),
            #[cfg(not(unix))]
            InjectedError::PermissionDenied => io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected: permission denied",
            ),
            InjectedError::Io => io::Error::other("injected I/O failure"),
        }
    }
}

/// One planned failure.
#[derive(Debug, Clone)]
pub struct Fault {
    pub op: Op,
    pub error: InjectedError,
    /// Only paths whose text contains this match.
    pub path_contains: Option<String>,
    /// Matching calls to let through before failing.
    pub skip: usize,
    /// How many times to fail (`usize::MAX` = every time).
    pub times: usize,
}

impl Fault {
    pub fn new(op: Op, error: InjectedError) -> Self {
        Self {
            op,
            error,
            path_contains: None,
            skip: 0,
            times: 1,
        }
    }
    pub fn on_path(mut self, fragment: &str) -> Self {
        self.path_contains = Some(fragment.to_owned());
        self
    }
    pub fn after(mut self, skip: usize) -> Self {
        self.skip = skip;
        self
    }
    pub fn always(mut self) -> Self {
        self.times = usize::MAX;
        self
    }
}

/// A real file system that fails planned operations. For tests only, but
/// public so client test suites can use it too.
#[derive(Debug, Default)]
pub struct FaultFs {
    inner: RealFs,
    faults: Mutex<Vec<Fault>>,
    log: Mutex<Vec<(Op, PathBuf)>>,
}

impl FaultFs {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn inject(&self, fault: Fault) {
        self.faults.lock().unwrap().push(fault);
    }
    pub fn clear(&self) {
        self.faults.lock().unwrap().clear();
    }
    /// Every operation seen, in order.
    pub fn log(&self) -> Vec<(Op, PathBuf)> {
        self.log.lock().unwrap().clone()
    }
    /// Faults that have not fired yet.
    pub fn pending(&self) -> usize {
        self.faults
            .lock()
            .unwrap()
            .iter()
            .filter(|f| f.times > 0)
            .count()
    }

    fn check(&self, op: Op, path: &Path) -> io::Result<()> {
        self.log.lock().unwrap().push((op, path.to_path_buf()));
        let text = path.to_string_lossy();
        let mut faults = self.faults.lock().unwrap();
        let hit = faults.iter_mut().find(|f| {
            f.op == op && f.times > 0 && f.path_contains.as_deref().is_none_or(|p| text.contains(p))
        });
        if let Some(f) = hit {
            if f.skip > 0 {
                f.skip -= 1;
                return Ok(());
            }
            if f.times != usize::MAX {
                f.times -= 1;
            }
            return Err(f.error.to_io());
        }
        Ok(())
    }
}

impl Fs for FaultFs {
    fn read(&self, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
        self.check(Op::Read, path)?;
        self.inner.read(path, limit)
    }

    fn write_new(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        if let Err(e) = self.check(Op::Write, path) {
            // A real ENOSPC usually arrives after part of the data is written.
            let _ = file.write_all(&data[..data.len() / 2]);
            return Err(e);
        }
        file.write_all(data)?;
        self.check(Op::Sync, path)?;
        file.sync_all()
    }

    fn copy_new(&self, from: &Path, to: &Path, limit: u64) -> io::Result<u64> {
        self.check(Op::Copy, to)?;
        self.inner.copy_new(from, to, limit)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.check(Op::Rename, to)?;
        self.inner.rename(from, to)
    }

    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.check(Op::Link, to)?;
        self.inner.hard_link(from, to)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.check(Op::RemoveFile, path)?;
        self.inner.remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.check(Op::RemoveDir, path)?;
        self.inner.remove_dir(path)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.check(Op::CreateDir, path)?;
        self.inner.create_dir(path)
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.check(Op::SyncDir, path)?;
        self.inner.sync_dir(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        self.check(Op::ReadDir, path)?;
        self.inner.read_dir(path)
    }

    fn entry(&self, path: &Path) -> io::Result<EntryInfo> {
        self.check(Op::Entry, path)?;
        self.inner.entry(path)
    }

    fn copy_permissions(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.copy_permissions(from, to)
    }
}
