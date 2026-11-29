use super::encoding::decode_text;
use super::{CompareError, CompareErrorKind};
use similar::{ChangeTag, TextDiff as SimilarTextDiff};
use std::{
    fs,
    io::{BufReader, Read},
    ops::Range,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub const DEFAULT_TEXT_SIZE_LIMIT: u64 = 32 * 1024 * 1024;
pub const DEFAULT_BUFFER_SIZE: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct FileCompareOptions {
    pub text_size_limit: u64,
    pub buffer_size: usize,
    pub ignore_line_endings: bool,
    pub ignore_whitespace: bool,
}
impl Default for FileCompareOptions {
    fn default() -> Self {
        Self {
            text_size_limit: DEFAULT_TEXT_SIZE_LIMIT,
            buffer_size: DEFAULT_BUFFER_SIZE,
            ignore_line_endings: true,
            ignore_whitespace: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileDiffKind {
    Text,
    Binary,
    TooLarge,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HunkKind {
    Added,
    Removed,
    Changed,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffHunk {
    pub left_range: Range<usize>,
    pub right_range: Range<usize>,
    pub kind: HunkKind,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextDiff {
    pub left_lines: Vec<String>,
    pub right_lines: Vec<String>,
    pub hunks: Vec<DiffHunk>,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileDiff {
    pub kind: FileDiffKind,
    pub equal: bool,
    pub text: Option<TextDiff>,
}

/// Compares editable UTF-8 buffers using the same normalization options as file comparison.
pub fn compare_texts(left: &str, right: &str, options: &FileCompareOptions) -> TextDiff {
    let left_lines = display_lines(left);
    let right_lines = display_lines(right);
    let left_compare = normalized(left, options);
    let right_compare = normalized(right, options);
    TextDiff {
        left_lines,
        right_lines,
        hunks: build_hunks(&left_compare, &right_compare),
    }
}

pub fn compare_files(
    left: impl AsRef<Path>,
    right: impl AsRef<Path>,
    options: &FileCompareOptions,
) -> Result<FileDiff, CompareError> {
    let left = left.as_ref();
    let right = right.as_ref();
    let left_metadata = fs::metadata(left).map_err(|e| CompareError::io(left, e))?;
    let right_metadata = fs::metadata(right).map_err(|e| CompareError::io(right, e))?;
    if !left_metadata.is_file() || !right_metadata.is_file() {
        return Err(CompareError {
            path: None,
            kind: CompareErrorKind::InvalidPath,
            message: "file comparison requires two regular files".into(),
        });
    }
    let equal = buffered_files_equal(left, right, options.buffer_size)?;
    let too_large = FileDiff {
        kind: FileDiffKind::TooLarge,
        equal,
        text: None,
    };
    if left_metadata.len() > options.text_size_limit
        || right_metadata.len() > options.text_size_limit
    {
        return Ok(too_large);
    }
    let Some(left_bytes) = read_bounded_bytes(left, options.text_size_limit)? else {
        return Ok(too_large);
    };
    let Some(right_bytes) = read_bounded_bytes(right, options.text_size_limit)? else {
        return Ok(too_large);
    };
    let (Ok((left_text, _)), Ok((right_text, _))) = (
        decode_text(left, &left_bytes),
        decode_text(right, &right_bytes),
    ) else {
        return Ok(FileDiff {
            kind: FileDiffKind::Binary,
            equal,
            text: None,
        });
    };
    let text = compare_texts(&left_text, &right_text, options);
    Ok(FileDiff {
        kind: FileDiffKind::Text,
        equal: text.hunks.is_empty(),
        text: Some(text),
    })
}

pub fn buffered_files_equal(
    left: impl AsRef<Path>,
    right: impl AsRef<Path>,
    buffer_size: usize,
) -> Result<bool, CompareError> {
    Ok(buffered_files_equal_cancellable(left, right, buffer_size, None)?.unwrap_or(false))
}

/// Compares two files in bounded buffers. `Ok(None)` means cancellation was requested.
pub fn buffered_files_equal_cancellable(
    left: impl AsRef<Path>,
    right: impl AsRef<Path>,
    buffer_size: usize,
    cancellation: Option<&AtomicBool>,
) -> Result<Option<bool>, CompareError> {
    let left = left.as_ref();
    let right = right.as_ref();
    if is_cancelled(cancellation) {
        return Ok(None);
    }
    let left_len = fs::metadata(left)
        .map_err(|e| CompareError::io(left, e))?
        .len();
    if left_len
        != fs::metadata(right)
            .map_err(|e| CompareError::io(right, e))?
            .len()
    {
        return Ok(Some(false));
    }
    let left_reader = fs::File::open(left).map_err(|e| CompareError::io(left, e))?;
    let right_reader = fs::File::open(right).map_err(|e| CompareError::io(right, e))?;
    buffered_readers_equal(
        (left, left_reader),
        (right, right_reader),
        buffer_size,
        cancellation,
    )
}

fn buffered_readers_equal(
    (left, mut left_reader): (&Path, impl Read),
    (right, mut right_reader): (&Path, impl Read),
    buffer_size: usize,
    cancellation: Option<&AtomicBool>,
) -> Result<Option<bool>, CompareError> {
    let size = buffer_size.max(1);
    let mut left_buffer = vec![0; size];
    let mut right_buffer = vec![0; size];
    loop {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let left_count = read_chunk(&mut left_reader, &mut left_buffer)
            .map_err(|e| CompareError::io(left, e))?;
        let right_count = read_chunk(&mut right_reader, &mut right_buffer)
            .map_err(|e| CompareError::io(right, e))?;
        if left_buffer[..left_count] != right_buffer[..right_count] {
            return Ok(Some(false));
        }
        if left_count < size {
            return Ok(Some(true));
        }
    }
}

fn read_chunk(reader: &mut impl Read, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Compares files as bounded text when an ignore option is active. Files
/// that are binary, undecodable, or larger than [`DEFAULT_TEXT_SIZE_LIMIT`]
/// retain the regular byte-comparison behavior.
///
/// `Ok(None)` means cancellation was requested. Reads are performed in bounded
/// chunks, with cancellation checked between chunks.
pub(crate) fn files_equal_with_ignores_cancellable(
    left: impl AsRef<Path>,
    right: impl AsRef<Path>,
    buffer_size: usize,
    ignore_whitespace: bool,
    ignore_line_endings: bool,
    cancellation: Option<&AtomicBool>,
) -> Result<Option<bool>, CompareError> {
    let left = left.as_ref();
    let right = right.as_ref();
    // Equal bytes are equal under every ignore rule. Avoid decoding and
    // allocating normalized copies for the unchanged majority of a folder.
    let exact = buffered_files_equal_cancellable(left, right, buffer_size, cancellation)?;
    if exact != Some(false) || (!ignore_whitespace && !ignore_line_endings) {
        return Ok(exact);
    }
    let left_len = fs::metadata(left)
        .map_err(|error| CompareError::io(left, error))?
        .len();
    let right_len = fs::metadata(right)
        .map_err(|error| CompareError::io(right, error))?
        .len();
    if left_len > DEFAULT_TEXT_SIZE_LIMIT || right_len > DEFAULT_TEXT_SIZE_LIMIT {
        return Ok(if is_cancelled(cancellation) {
            None
        } else {
            exact
        });
    }
    let Some(left_text) = read_bounded_text_cancellable(left, left_len, buffer_size, cancellation)?
    else {
        return Ok(None);
    };
    let Some(right_text) =
        read_bounded_text_cancellable(right, right_len, buffer_size, cancellation)?
    else {
        return Ok(None);
    };
    let (Some(left_text), Some(right_text)) = (left_text, right_text) else {
        return Ok(if is_cancelled(cancellation) {
            None
        } else {
            exact
        });
    };
    if is_cancelled(cancellation) {
        return Ok(None);
    }
    let options = FileCompareOptions {
        buffer_size,
        ignore_whitespace,
        ignore_line_endings,
        ..FileCompareOptions::default()
    };
    Ok(Some(
        normalized(&left_text, &options) == normalized(&right_text, &options),
    ))
}

/// The outer `Option` reports cancellation and the inner one reports binary or
/// undecodable data, which must fall back to a byte comparison.
fn read_bounded_text_cancellable(
    path: &Path,
    length: u64,
    buffer_size: usize,
    cancellation: Option<&AtomicBool>,
) -> Result<Option<Option<String>>, CompareError> {
    let mut reader = BufReader::with_capacity(
        buffer_size.max(1),
        fs::File::open(path).map_err(|error| CompareError::io(path, error))?,
    );
    let mut bytes = Vec::with_capacity(length as usize);
    let mut buffer = vec![0; buffer_size.max(1)];
    loop {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let read = reader
            .read(&mut buffer)
            .map_err(|error| CompareError::io(path, error))?;
        if read == 0 {
            break;
        }
        if bytes.len().saturating_add(read) as u64 > DEFAULT_TEXT_SIZE_LIMIT {
            return Ok(Some(None));
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    match decode_text(path, &bytes) {
        Ok((text, _)) => Ok(Some(Some(text))),
        Err(_) => Ok(Some(None)),
    }
}

fn is_cancelled(cancellation: Option<&AtomicBool>) -> bool {
    cancellation.is_some_and(|value| value.load(Ordering::Relaxed))
}

pub(super) fn read_text(
    path: &Path,
    limit: u64,
) -> Result<(String, super::TextEncoding), CompareError> {
    let metadata = fs::metadata(path).map_err(|e| CompareError::io(path, e))?;
    let too_large = || CompareError {
        path: Some(path.to_owned()),
        kind: CompareErrorKind::TooLarge,
        message: format!("file exceeds the text limit of {limit} bytes"),
    };
    if metadata.len() > limit {
        return Err(too_large());
    }
    let bytes = read_bounded_bytes(path, limit)?.ok_or_else(too_large)?;
    decode_text(path, &bytes)
}

// Metadata can become stale while the file is open.
fn read_bounded_bytes(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, CompareError> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(limit.saturating_add(1)).read_to_end(&mut bytes))
        .map_err(|error| CompareError::io(path, error))?;
    Ok(((bytes.len() as u64) <= limit).then_some(bytes))
}

pub(crate) fn display_lines(text: &str) -> Vec<String> {
    split_preserving_line_endings(text)
        .into_iter()
        .map(|line| {
            line.strip_suffix("\r\n")
                .or_else(|| line.strip_suffix('\n'))
                .or_else(|| line.strip_suffix('\r'))
                .unwrap_or(&line)
                .to_owned()
        })
        .collect()
}
pub(crate) fn normalized(text: &str, options: &FileCompareOptions) -> Vec<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if options.ignore_line_endings {
        return text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .split_inclusive('\n')
            .map(|line| {
                normalize_inline_whitespace(line.strip_suffix('\n').unwrap_or(line), options)
            })
            .collect();
    }
    split_preserving_line_endings(text)
        .into_iter()
        .map(|line| normalize_inline_whitespace(&line, options))
        .collect()
}

fn normalize_inline_whitespace(line: &str, options: &FileCompareOptions) -> String {
    if options.ignore_whitespace {
        line.chars()
            .filter(|character| !character.is_whitespace() || matches!(character, '\r' | '\n'))
            .collect()
    } else {
        line.to_owned()
    }
}

fn split_preserving_line_endings(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\n' => {
                lines.push(text[start..=index].to_owned());
                index += 1;
                start = index;
            }
            b'\r' => {
                let end = if bytes.get(index + 1) == Some(&b'\n') {
                    index + 1
                } else {
                    index
                };
                lines.push(text[start..=end].to_owned());
                index = end + 1;
                start = index;
            }
            _ => index += 1,
        }
    }
    if start < text.len() {
        lines.push(text[start..].to_owned());
    }
    lines
}
pub(crate) fn build_hunks(left: &[String], right: &[String]) -> Vec<DiffHunk> {
    let left_refs: Vec<&str> = left.iter().map(String::as_str).collect();
    let right_refs: Vec<&str> = right.iter().map(String::as_str).collect();
    let diff = SimilarTextDiff::from_slices(&left_refs, &right_refs);
    let mut hunks = Vec::new();
    let mut start_left = 0;
    let mut start_right = 0;
    let mut end_left = 0;
    let mut end_right = 0;
    let mut has_delete = false;
    let mut has_insert = false;
    let mut active = false;
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Equal => {
                if active {
                    hunks.push(DiffHunk {
                        left_range: start_left..end_left,
                        right_range: start_right..end_right,
                        kind: if has_delete && has_insert {
                            HunkKind::Changed
                        } else if has_delete {
                            HunkKind::Removed
                        } else {
                            HunkKind::Added
                        },
                    });
                    active = false;
                    has_delete = false;
                    has_insert = false;
                }
                end_left = change.old_index().unwrap_or(end_left) + 1;
                end_right = change.new_index().unwrap_or(end_right) + 1;
            }
            ChangeTag::Delete => {
                if !active {
                    start_left = change.old_index().unwrap_or(end_left);
                    start_right = change.new_index().unwrap_or(end_right);
                    active = true;
                }
                end_left = change.old_index().unwrap_or(end_left) + 1;
                end_right = change.new_index().unwrap_or(end_right);
                has_delete = true;
            }
            ChangeTag::Insert => {
                if !active {
                    start_left = change.old_index().unwrap_or(end_left);
                    start_right = change.new_index().unwrap_or(end_right);
                    active = true;
                }
                end_left = change.old_index().unwrap_or(end_left);
                end_right = change.new_index().unwrap_or(end_right) + 1;
                has_insert = true;
            }
        }
    }
    if active {
        hunks.push(DiffHunk {
            left_range: start_left..end_left,
            right_range: start_right..end_right,
            kind: if has_delete && has_insert {
                HunkKind::Changed
            } else if has_delete {
                HunkKind::Removed
            } else {
                HunkKind::Added
            },
        });
    }
    hunks
}

#[cfg(test)]
#[path = "../../tests/unit/core/compare/mod.rs"]
mod tests;
