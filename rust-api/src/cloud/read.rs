use cap_std::fs::File;
use laravel::axum::Extension;
use laravel::prelude::*;
use serde_json::json;
use tokio::io::AsyncReadExt;

use crate::auth::Principal;
use crate::binary;
use crate::media::Disk;

use super::{Entry, error, find, signed, signing_origin};

const PRIVATE_CACHE: &str = "private, no-store";
const TEXT_LIMIT: u64 = 512 * 1024;

pub(super) async fn raw(Params(id): Params<i64>, request: Request) -> laravel::Result<Response> {
    if !signed::valid(&request) {
        return Err(laravel::abort_with(403, "Invalid signature."));
    }
    let entry = find(id, None).await?;
    serve(entry, &request, true).await
}

pub(super) async fn download(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<Response> {
    let entry = find(id, Some(user.user_id)).await?;
    serve(entry, &request, false).await
}

async fn serve(entry: Entry, request: &Request, raw: bool) -> laravel::Result<Response> {
    if entry.is_folder.value() {
        let message = if raw {
            "不能预览文件夹"
        } else {
            "不能下载文件夹"
        };
        return Ok(error(StatusCode::BAD_REQUEST, message));
    }
    let Some(file) = stored(&entry)? else {
        return Ok(error(StatusCode::NOT_FOUND, "文件不存在"));
    };
    let extension = entry
        .extension
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    // 内联 MIME 只由允许预览的扩展名决定，上传方提供的 MIME 不能改变浏览器解释文件的方式。
    let inline_mime = raw.then(|| preview_mime(&extension)).flatten();
    let mime = inline_mime
        .or(entry.mime_type.as_deref())
        .unwrap_or("application/octet-stream");
    let name = entry.original_name.as_deref().unwrap_or(&entry.name);
    binary::reply(
        file,
        name,
        mime,
        inline_mime.is_some(),
        PRIVATE_CACHE,
        request,
        binary::RangeStyle::Standard,
    )
    .await
}

pub(super) async fn preview(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<Response> {
    let entry = find(id, Some(user.user_id)).await?;
    if entry.is_folder.value() {
        return Ok(error(StatusCode::BAD_REQUEST, "不能预览文件夹"));
    }
    let Some(file) = stored(&entry)? else {
        return Ok(error(StatusCode::NOT_FOUND, "文件不存在"));
    };
    let extension = entry
        .extension
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let data = match extension.as_str() {
        extension if preview_mime(extension).is_some() => json!({
            "type": if extension == "pdf" { "pdf" } else { "image" },
            "url": signed::raw_url(id, &signing_origin(&request))?,
        }),
        "pages" | "key" | "numbers" => json!({
            "type": "document",
            "message": format!("此文件是苹果 {} 格式，需要在 Mac 上使用相应的应用程序打开", extension.to_ascii_uppercase()),
            "suggestion": "您可以下载文件后在 Mac 上打开，或者将其导出为 PDF 格式以便在线预览",
        }),
        "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" => json!({
            "type": "document",
            "message": "此文件是 Microsoft Office 格式，需要使用相应的应用程序打开",
            "suggestion": "您可以下载文件后使用 Microsoft Office 或其他兼容软件打开",
        }),
        extension
            if matches!(
                extension,
                "txt" | "md" | "json" | "xml" | "html" | "css" | "js" | "php"
            ) || entry
                .mime_type
                .as_deref()
                .is_some_and(|mime| mime.starts_with("text/")) =>
        {
            let oversized = json!({
                "type": "document",
                "message": "文件过大，无法在线预览，请下载后查看",
                "suggestion": "当前仅支持预览不超过 512KB 的文本文件",
            });
            if file.metadata()?.len() > TEXT_LIMIT {
                oversized
            } else {
                let mut bytes = Vec::new();
                tokio::fs::File::from_std(file.into_std())
                    .take(TEXT_LIMIT + 1)
                    .read_to_end(&mut bytes)
                    .await?;
                if bytes.len() as u64 > TEXT_LIMIT {
                    oversized
                } else {
                    json!({ "type": "text", "content": String::from_utf8_lossy(&bytes) })
                }
            }
        }
        _ => json!({ "type": "unknown", "message": "此文件类型不支持预览，请下载后查看" }),
    };
    Ok(Json(data).into_response())
}

fn stored(entry: &Entry) -> laravel::Result<Option<File>> {
    if !entry.path.starts_with("cloud/") {
        return Ok(None);
    }
    match binary::open_under(&Disk::Cloud.path(), &entry.path)? {
        Some(file) => Ok(Some(file)),
        None => binary::open_under(&Disk::Public.path(), &entry.path),
    }
}

fn preview_mime(extension: &str) -> Option<&'static str> {
    match extension {
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "gif" => Some("image/gif"),
        "bmp" => Some("image/bmp"),
        "webp" => Some("image/webp"),
        "pdf" => Some("application/pdf"),
        _ => None,
    }
}
