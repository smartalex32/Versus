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
}

impl Drop for Staging {
    fn drop(&mut self) {
        // A failed rollback leaves "original" here. Never recursively clean up.
        let _ = fs::remove_dir(&self.directory);
    }
}

fn stage_and_publish<E>(
    path: &Path,
    bytes: &[u8],
    map_error: impl Fn(io::Error) -> E,
    publish: impl FnOnce(&Staging) -> Result<(), E>,
) -> Result<(), E> {
    let stage = Staging::create(path).map_err(&map_error)?;
    let mut file = File::create_new(&stage.output).map_err(&map_error)?;
    let write = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = write.map_err(map_error).and_then(|()| publish(&stage)) {
        let _ = fs::remove_file(&stage.output);
        return Err(error);
    }
    let parent = stage.directory.parent().unwrap().to_owned();
    drop(stage);
    let _ = File::open(parent).and_then(|dir| dir.sync_all());
    Ok(())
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
) -> Result<(), CompareError> {
    let io_error = |e| CompareError::io(path, e);
    stage_and_publish(path, bytes, io_error, |stage| {
        if !existing {
            return rename(&stage.output, path).map_err(io_error);
        }

        let original = stage.directory.join("original");
        let moved = rename(path, &original).map_err(io_error);
        // A network server can complete a rename even if its reply is lost.
        // If the recovery entry exists, handle the error through rollback.
        if moved.is_err()
            && matches!(fs::symlink_metadata(&original), Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            return moved;
        }
        let replace = moved.and_then(|()| {
            let permissions = destination_permissions(&original)?.ok_or_else(|| {
                io_error(io::Error::new(
                    io::ErrorKind::NotFound,
                    "moved original is missing",
                ))
            })?;
            validate(&original)?;
            fs::set_permissions(&stage.output, permissions).map_err(io_error)?;
            rename(&stage.output, path).map_err(io_error)
        });
        if let Err(mut error) = replace {
            if let Err(restore) = rename(&original, path) {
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
        Ok(())
    })
}

// Never emulate exclusive rename with an existence check followed by rename.
// Filesystems without this operation fail closed, including at move-aside.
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
