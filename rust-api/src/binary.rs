use std::path::Path;

use cap_std::{
    ambient_authority,
    fs::{Dir, File},
};
use laravel::axum::{body::Body, http};
use laravel::http::{HeaderValue, header};
use laravel::prelude::*;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio_util::io::ReaderStream;

pub fn open_under(root: &Path, relative: &str) -> laravel::Result<Option<File>> {
    crate::media::ensure_relative(relative)?;
    let dir = match Dir::open_ambient_dir(root, ambient_authority()) {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    match dir.open(relative) {
        Ok(file) if file.metadata()?.is_file() => Ok(Some(file)),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[derive(Clone, Copy)]
pub enum RangeStyle {
    Standard,
    LegacyMusic,
}

pub async fn reply(
    file: File,
    name: &str,
    mime: &str,
    inline: bool,
    cache: &str,
    request: &Request,
    range_style: RangeStyle,
) -> laravel::Result<Response> {
    let size = file.metadata()?.len();
    let range = match request.header("range") {
        Some(header) => match parse_range(header, size, range_style) {
            Some(range) => Some(range),
            None if matches!(range_style, RangeStyle::LegacyMusic) => None,
            None => {
                return Ok(Response::new(StatusCode::RANGE_NOT_SATISFIABLE)
                    .with_header(header::CONTENT_RANGE, format!("bytes */{size}")));
            }
        },
        None => None,
    };
    let mut file = tokio::fs::File::from_std(file.into_std());
    let mut response = http::Response::builder()
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_str(mime)
                .unwrap_or(HeaderValue::from_static("application/octet-stream")),
        )
        .header(header::CONTENT_DISPOSITION, disposition(name, inline))
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, cache)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    let length = if let Some((start, end)) = range {
        file.seek(SeekFrom::Start(start)).await?;
        response = response
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
        end - start + 1
    } else {
        size
    };
    Ok(Response::from_http(
        response
            .header(header::CONTENT_LENGTH, length)
            .body(Body::from_stream(ReaderStream::new(file.take(length))))?,
    ))
}

fn parse_range(header: &str, size: u64, style: RangeStyle) -> Option<(u64, u64)> {
    let last = size.checked_sub(1)?;
    let (start, end) = header.strip_prefix("bytes=")?.split_once('-')?;
    if start.is_empty() && matches!(style, RangeStyle::Standard) {
        let suffix = end.parse::<u64>().ok()?;
        return (suffix > 0).then(|| (size.saturating_sub(suffix), last));
    }
    let start = if start.is_empty() {
        0
    } else {
        start.parse::<u64>().ok()?
    };
    let end = if end.is_empty() {
        last
    } else {
        end.parse::<u64>().ok()?.min(last)
    };
    if matches!(style, RangeStyle::LegacyMusic) {
        // 保留旧音乐接口对范围边界和省略起点的处理方式。
        let start = start.min(last);
        return Some((start, end.max(start)));
    }
    (start <= end).then_some((start, end))
}

fn disposition(name: &str, inline: bool) -> String {
    let action = if inline { "inline" } else { "attachment" };
    let clean = name
        .chars()
        .filter(|character| !character.is_control())
        .collect::<String>();
    let ascii = clean
        .chars()
        .map(|character| {
            if character.is_ascii() && !matches!(character, '"' | '\\' | '/' | '%') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if clean == ascii
        && clean
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return format!("{action}; filename={ascii}");
    }
    let encoded = url::form_urlencoded::byte_serialize(clean.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    format!("{action}; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}
