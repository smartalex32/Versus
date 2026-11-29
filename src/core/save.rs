use super::{
    CompareError,
    replacement::{destination_permissions, rename_vacant, replace_user_file},
};
use std::path::Path;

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
    replace_user_file(
        path,
        contents,
        existing.is_some(),
        |_| Ok(()),
        rename_vacant,
    )
    .map(|_| ())
}
