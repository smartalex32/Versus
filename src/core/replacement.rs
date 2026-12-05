//! Stage bytes on the destination filesystem. Configuration files can replace
//! directly. User files need the permissions (and sometimes the exact bytes)
//! of the entry actually displaced, so retain it until publication succeeds.
use super::{CompareError, CompareErrorKind};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

struct Staging {
    directory: PathBuf,
    output: PathBuf,
}

impl Staging {
    fn create(path: &Path) -> io::Result<Self> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let absolute = std::path::absolute(path)?;
        let parent = absolute.parent().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "destination has no parent")
        })?;
        // Keep recovery and cleanup paths valid if an ancestor alias changes.
        let parent = fs::canonicalize(parent)?;
        #[cfg(not(unix))]
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            builder
        };
        loop {
            let id = SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let directory = parent.join(format!(".versus-{}-{id}", std::process::id()));
            match builder.create(&directory) {
                Ok(()) => {
                    return Ok(Self {
                        output: directory.join("output.tmp"),
                        directory,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }

    fn move_aside(
        &self,
        destination: &Path,
        original: &Path,
        rename: &impl Fn(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let moved = rename(destination, original);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Err(error) = &moved
            && exclusive_unsupported(error)
            && matches!(fs::symlink_metadata(original), Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            // Probe before vacating the public name. The private recovery name
            // has never been used, so ordinary rename cannot clobber a writer.
            let probe = self.directory.join("link-probe");
            link_private(&self.output, &probe)?;
            fs::remove_file(probe)?;
            return fs::rename(destination, original);
        }
        moved
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        // A failed rollback leaves "original" here. Never recursively clean up.
        let _ = fs::remove_dir(&self.directory);
    }
}

fn stage_and_publish<T, E>(
    path: &Path,
    bytes: &[u8],
    map_error: impl Fn(io::Error) -> E,
    publish: impl FnOnce(&Staging) -> Result<T, E>,
) -> Result<T, E> {
    let stage = Staging::create(path).map_err(&map_error)?;
    let mut file = File::create_new(&stage.output).map_err(&map_error)?;
    let write = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let published = match write.map_err(map_error).and_then(|()| publish(&stage)) {
        Ok(published) => published,
        Err(error) => {
            let _ = fs::remove_file(&stage.output);
            return Err(error);
        }
    };
    let parent = stage.directory.parent().unwrap().to_owned();
    drop(stage);
    let _ = File::open(parent).and_then(|dir| dir.sync_all());
    Ok(published)
}

/// Atomically publish per-user configuration, replacing any previous entry.
pub fn replace_config_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    stage_and_publish(
        path,
        bytes,
        |e| e,
        |stage| {
            #[cfg(windows)]
            {
                move_windows(&stage.output, path, true)
            }
            #[cfg(not(windows))]
            {
                fs::rename(&stage.output, path)
            }
        },
    )
}

pub(super) fn destination_permissions(
    path: &Path,
) -> Result<Option<fs::Permissions>, CompareError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(Some(metadata.permissions())),
        Ok(_) => Err(CompareError {
            path: Some(path.to_owned()),
            kind: CompareErrorKind::InvalidPath,
            message: "choose a regular file as the output; symlinks and other file types cannot be replaced".into(),
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(CompareError::io(path, e)),
    }
}

pub(super) fn replace_user_file(
    path: &Path,
    bytes: &[u8],
    existing: bool,
    validate: impl FnOnce(&Path) -> Result<(), CompareError>,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<PathBuf, CompareError> {
    let io_error = |e: io::Error| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            CompareError::io(
                path,
                io::Error::new(
                    e.kind(),
                    "destination already exists; reload or choose another output path",
                ),
            )
        } else {
            CompareError::io(path, e)
        }
    };
    let raw_leaf = path
        .as_os_str()
        .as_encoded_bytes()
        .rsplit(|&byte| std::path::is_separator(char::from(byte)))
        .next();
    let leaf = path
        .file_name()
        .filter(|_| !matches!(raw_leaf, Some(b"" | b"." | b"..")))
        .ok_or_else(|| {
            io_error(io::Error::new(
                io::ErrorKind::InvalidInput,
                "choose a destination ending in a file name",
            ))
        })?;
    stage_and_publish(path, bytes, io_error, |stage| {
        // Resolve the parent once. A redirected ancestor alias must not send
        // publication or recovery to a different directory after move-aside.
        let destination = stage.directory.parent().unwrap().join(leaf);
        let target = destination.as_path();
        let publish = |source: &Path| publish_private(source, target, &rename);
        if !existing {
            publish(&stage.output).map_err(io_error)?;
            return Ok(destination);
        }

        let original = stage.directory.join("original");
        // A network server can complete a rename even if its reply is lost.
        // If the recovery entry exists, handle the error through rollback.
        let moved = match stage.move_aside(target, &original, &rename) {
            Err(error) if matches!(fs::symlink_metadata(&original), Err(e) if e.kind() == io::ErrorKind::NotFound) =>
            {
                return Err(io_error(error));
            }
            result => result.map_err(io_error),
        };
        let replace = moved.and_then(|()| {
            let permissions = destination_permissions(&original)?.ok_or_else(|| {
                io_error(io::Error::new(
                    io::ErrorKind::NotFound,
                    "moved original is missing",
                ))
            })?;
            validate(&original)?;
            fs::set_permissions(&stage.output, permissions).map_err(io_error)?;
            publish(&stage.output).map_err(io_error)
        });
        if let Err(mut error) = replace {
            if let Err(restore) = publish(&original) {
                return Err(CompareError {
                    message: format!(
                        "Could not save {}: {}. The original was not restored: {}. Recover it from {}",
                        path.display(),
                        error.message,
                        restore,
                        original.display()
                    ),
                    path: Some(original),
                    kind: CompareErrorKind::Io,
                });
            }
            error.path = Some(path.to_owned());
            return Err(error);
        }
        let _ = fs::remove_file(original);
        Ok(destination)
    })
}

// The source belongs to this transaction. Never call this for a public source:
// unlinking a reclaimed public name could delete another writer's entry.
fn publish_private(
    source: &Path,
    destination: &Path,
    rename: &impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let staged = fs::symlink_metadata(source)?;
    let result = rename(source, destination);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Err(error) = &result {
        // A server may have committed the rename before returning an error.
        if matches!(fs::symlink_metadata(source), Err(e) if e.kind() == io::ErrorKind::NotFound)
            && same_entry(&staged, destination)
        {
            return Ok(());
        }
        if exclusive_unsupported(error) {
            link_private(source, destination)?;
            // Publication has committed. A private cleanup error cannot undo it.
            let _ = fs::remove_file(source);
            return Ok(());
        }
    }
    result
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn exclusive_unsupported(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput)
        // ENOSYS on the supported x86-64 Linux target.
        || cfg!(target_os = "linux") && error.raw_os_error() == Some(38)
        // Darwin ENOTSUP does not map to ErrorKind::Unsupported.
        || cfg!(target_os = "macos") && error.raw_os_error() == Some(45)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn same_entry(staged: &fs::Metadata, destination: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(destination)
        .is_ok_and(|entry| entry.dev() == staged.dev() && entry.ino() == staged.ino())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn link_private(source: &Path, destination: &Path) -> io::Result<()> {
    // On Linux hard_link links the directory entry itself, including a symlink
    // displaced before validation. Compare identities without following it.
    match fs::hard_link(source, destination) {
        Ok(()) => Ok(()),
        Err(_) if fs::symlink_metadata(source).is_ok_and(|s| same_entry(&s, destination)) => Ok(()),
        Err(e) if exclusive_unsupported(&e) || e.kind() == io::ErrorKind::PermissionDenied => {
            Err(io::Error::new(
                e.kind(),
                format!(
                    "exclusive rename is unavailable and a hard link could not be created ({e}); choose another writable destination"
                ),
            ))
        }
        Err(e) => Err(e),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn rename_vacant(source: &Path, destination: &Path) -> io::Result<()> {
    use std::{
        ffi::{CString, c_char, c_int, c_uint},
        os::unix::ffi::OsStrExt,
    };
    let source = CString::new(source.as_os_str().as_bytes())?;
    let destination = CString::new(destination.as_os_str().as_bytes())?;
    #[cfg(target_os = "linux")]
    let result = unsafe {
        unsafe extern "C" {
            fn renameat2(
                oldfd: c_int,
                old: *const c_char,
                newfd: c_int,
                new: *const c_char,
                flags: c_uint,
            ) -> c_int;
        }
        const AT_FDCWD: c_int = -100;
        const RENAME_NOREPLACE: c_uint = 1;
        renameat2(
            AT_FDCWD,
            source.as_ptr(),
            AT_FDCWD,
            destination.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let result = unsafe {
        unsafe extern "C" {
            fn renamex_np(old: *const c_char, new: *const c_char, flags: c_uint) -> c_int;
        }
        const RENAME_EXCL: c_uint = 4;
        renamex_np(source.as_ptr(), destination.as_ptr(), RENAME_EXCL)
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
pub(super) fn rename_vacant(source: &Path, destination: &Path) -> io::Result<()> {
    move_windows(source, destination, false)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(super) fn rename_vacant(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

#[cfg(windows)]
fn move_windows(source: &Path, destination: &Path, overwrite: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "Kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    const MOVEFILE_REPLACE_EXISTING: u32 = 1;
    const MOVEFILE_WRITE_THROUGH: u32 = 8;
    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        // Canonicalize only the parent: the leaf can be missing or a symlink.
        // Windows returns the extended-length form for local and UNC paths.
        let path = std::path::absolute(path)?;
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let path = fs::canonicalize(parent)?.join(name);
        let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
        if units.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        units.push(0);
        Ok(units)
    }
    let from = wide(source)?;
    let to = wide(destination)?;
    let flags = if overwrite {
        MOVEFILE_WRITE_THROUGH | MOVEFILE_REPLACE_EXISTING
    } else {
        MOVEFILE_WRITE_THROUGH
    };
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
