use super::CompareError;
use std::path::Path;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextEncoding {
    Utf8 { bom: bool },
    Utf16Le,
    Utf16Be,
}

pub(super) fn decode_text(
    path: &Path,
    bytes: &[u8],
) -> Result<(String, TextEncoding), CompareError> {
    let invalid = |message| CompareError::invalid_text(path, message);
    if bytes.starts_with(&[0xff, 0xfe, 0, 0]) || bytes.starts_with(&[0, 0, 0xfe, 0xff]) {
        return Err(invalid(
            "UTF-32 is unsupported; convert the file to UTF-8 or BOM-marked UTF-16",
        ));
    }
    let (body, encoding) = if let Some(body) = bytes.strip_prefix(&[0xff, 0xfe]) {
        (body, TextEncoding::Utf16Le)
    } else if let Some(body) = bytes.strip_prefix(&[0xfe, 0xff]) {
        (body, TextEncoding::Utf16Be)
    } else {
        let body = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]);
        let encoding = TextEncoding::Utf8 {
            bom: body.is_some(),
        };
        let body = body.unwrap_or(bytes);
        if body.contains(&0) {
            return Err(invalid(
                "binary data (NUL byte); text must be UTF-8 or BOM-marked UTF-16",
            ));
        }
        let text = std::str::from_utf8(body)
            .map_err(|_| invalid("invalid UTF-8; use UTF-8 or BOM-marked UTF-16"))?;
        return Ok((text.to_owned(), encoding));
    };

    if !body.len().is_multiple_of(2) {
        return Err(invalid("invalid UTF-16: incomplete final code unit"));
    }
    let words = body.chunks_exact(2).map(|pair| {
        let bytes = [pair[0], pair[1]];
        if encoding == TextEncoding::Utf16Le {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        }
    });
    let text = char::decode_utf16(words)
        .collect::<Result<String, _>>()
        .map_err(|_| invalid("invalid UTF-16: unpaired surrogate"))?;
    Ok((text, encoding))
}

pub(super) fn encode_text(text: &str, encoding: TextEncoding) -> Vec<u8> {
    let mut bytes = Vec::new();
    match encoding {
        TextEncoding::Utf8 { bom } => {
            if bom {
                bytes.extend_from_slice(&[0xef, 0xbb, 0xbf]);
            }
            bytes.extend_from_slice(text.as_bytes());
        }
        TextEncoding::Utf16Le => {
            bytes.extend_from_slice(&[0xff, 0xfe]);
            for word in text.encode_utf16() {
                bytes.extend_from_slice(&word.to_le_bytes());
            }
        }
        TextEncoding::Utf16Be => {
            bytes.extend_from_slice(&[0xfe, 0xff]);
            for word in text.encode_utf16() {
                bytes.extend_from_slice(&word.to_be_bytes());
            }
        }
    }
    bytes
}
