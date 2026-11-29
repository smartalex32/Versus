use super::CompareError;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LineEnding {
    /// Retain the buffer exactly as it was edited, including mixed line endings.
    Preserve,
    Lf,
    Crlf,
}
#[derive(Clone, Debug)]
pub struct SaveOptions {
    pub overwrite: bool,
    pub line_ending: LineEnding,
}
impl Default for SaveOptions {
    fn default() -> Self {
        Self {
            overwrite: false,
            line_ending: LineEnding::Lf,
        }
    }
}
pub fn save_text_safely(
    path: impl AsRef<Path>,
    contents: &str,
    options: &SaveOptions,
) -> Result<(), CompareError> {
    let rendered = match options.line_ending {
        LineEnding::Preserve => contents.to_owned(),
        LineEnding::Lf => contents.replace("\r\n", "\n"),
        LineEnding::Crlf => contents.replace("\r\n", "\n").replace('\n', "\r\n"),
    };
    save_bytes_safely(path.as_ref(), rendered.as_bytes(), options.overwrite)
}

pub(super) fn save_bytes_safely(
    path: &Path,
    contents: &[u8],
    overwrite: bool,
) -> Result<(), CompareError> {
    let existing = destination_permissions(path)?;
    if existing.is_some() && !overwrite {
        return Err(CompareError {
            path: Some(path.to_path_buf()),
            kind: super::CompareErrorKind::Io,
            message: "destination already exists; explicit overwrite is required".into(),
        });
    }
    let parent = path.parent().ok_or_else(|| CompareError {
        path: Some(path.to_path_buf()),
        kind: super::CompareErrorKind::InvalidPath,
        message: "destination has no parent directory".into(),
    })?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = parent.join(format!(".{name}.versus-{stamp}.tmp"));
    let backup = parent.join(format!(".{name}.versus-{stamp}.backup"));
    let mut create = fs::OpenOptions::new();
    create.create_new(true).write(true);
    #[cfg(unix)]
    if existing.is_some() {
        use std::os::unix::fs::OpenOptionsExt;
        create.mode(0o600);
    }
    let mut file = create
        .open(&temporary)
        .map_err(|e| CompareError::io(&temporary, e))?;
    let write_result = (|| {
        file.write_all(contents)
            .map_err(|e| CompareError::io(&temporary, e))?;
        file.sync_all()
            .map_err(|e| CompareError::io(&temporary, e))?;
        let had_destination = destination_permissions(path)?.is_some();
        if had_destination && !overwrite {
            return Err(CompareError {
                path: Some(path.to_path_buf()),
                kind: super::CompareErrorKind::Io,
                message: "destination appeared while saving; explicit overwrite is required".into(),
            });
        }
        if had_destination {
            fs::rename(path, &backup).map_err(|e| CompareError::io(path, e))?;
        }
        let replace = (|| {
            if had_destination {
                // Inspect the entry actually moved, in case the destination changed
                // after the preflight check. A symlink goes through normal rollback.
                let moved =
                    fs::symlink_metadata(&backup).map_err(|e| CompareError::io(&backup, e))?;
                let permissions = regular_file_permissions(path, moved)?;
                file.set_permissions(permissions)
                    .map_err(|e| CompareError::io(&temporary, e))?;
            }
            drop(file);
            rename_to_vacant_destination(&temporary, path)
        })();
        if let Err(error) = replace {
            if had_destination {
                if let Err(restore_error) = rename_to_vacant_destination(&backup, path) {
                    return Err(CompareError {
                        path: Some(backup.clone()),
                        kind: super::CompareErrorKind::Io,
                        message: format!(
                            "failed to replace destination ({error}) and restore backup ({restore_error})"
                        ),
                    });
                }
            }
            return Err(error);
        }
        if had_destination {
            // The new destination has already been written. A stale recovery backup is
            // preferable to reporting a failed save after that point.
            let _ = fs::remove_file(&backup);
        }
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    write_result
}

fn destination_permissions(path: &Path) -> Result<Option<fs::Permissions>, CompareError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => regular_file_permissions(path, metadata).map(Some),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(CompareError::io(path, error)),
    }
}

fn regular_file_permissions(
    path: &Path,
    metadata: fs::Metadata,
) -> Result<fs::Permissions, CompareError> {
    if metadata.is_file() {
        Ok(metadata.permissions())
    } else {
        Err(CompareError {
            path: Some(path.to_path_buf()),
            kind: super::CompareErrorKind::InvalidPath,
            message: "choose a regular file as the output; symlinks and other file types cannot be replaced".into(),
        })
    }
}

// Check the vacated name immediately before publishing or rolling back. If
// another writer claimed it, preserve that entry and leave the recovery copy.
fn rename_to_vacant_destination(source: &Path, path: &Path) -> Result<(), CompareError> {
    if destination_permissions(path)?.is_some() {
        return Err(CompareError {
            path: Some(path.to_path_buf()),
            kind: super::CompareErrorKind::Io,
            message: "another file appeared at the output path while saving".into(),
        });
    }
    fs::rename(source, path).map_err(|e| CompareError::io(path, e))
}
