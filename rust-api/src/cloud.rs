use laravel::axum::{Extension, extract::Query};
use laravel::db::{self, sqlx::AssertSqlSafe};
use laravel::http::{
    UploadedFile,
    middleware::{LimitUploads, Throttle},
};
use laravel::prelude::*;
use laravel::time::civil::DateTime;
use laravel::validation::{Sometimes, ValidRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{LegacyFlag, invalid, legacy_timestamp};
use crate::auth::{Principal, require_user};
use crate::media::{Disk, Files};

mod read;
mod signed;
mod tree;

pub(crate) use signed::configure;

#[derive(db::FromRow, Serialize)]
struct Entry {
    id: i64,
    name: String,
    original_name: Option<String>,
    path: String,
    mime_type: Option<String>,
    extension: Option<String>,
    size: i64,
    parent_id: Option<i64>,
    user_id: i64,
    is_folder: LegacyFlag,
    description: Option<String>,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

impl Entry {
    fn payload(self, origin: &str) -> laravel::Result<Value> {
        let mut value = json!(self);
        value["type"] = json!(if self.is_folder.value() {
            "folder"
        } else {
            kind(self.extension.as_deref().unwrap_or_default())
        });
        if !self.is_folder.value() {
            value["path"] = json!(signed::raw_url(self.id, origin)?);
        }
        Ok(value)
    }
}

const TYPES: [(&str, &str, &[&str]); 7] = [
    (
        "image",
        "图片",
        &["jpg", "jpeg", "png", "gif", "bmp", "svg", "webp"],
    ),
    ("pdf", "PDF", &["pdf"]),
    (
        "document",
        "文档",
        &["doc", "docx", "txt", "rtf", "md", "pages", "key", "numbers"],
    ),
    ("spreadsheet", "表格", &["xls", "xlsx", "csv"]),
    ("archive", "压缩包", &["zip", "rar", "7z", "tar", "gz"]),
    ("audio", "音频", &["mp3", "wav", "ogg", "flac"]),
    ("video", "视频", &["mp4", "avi", "mov", "wmv", "mkv"]),
];

fn kind(extension: &str) -> &'static str {
    let lower = extension.to_ascii_lowercase();
    TYPES
        .iter()
        .find(|(_, _, extensions)| extensions.contains(&lower.as_str()))
        .map_or("other", |(kind, _, _)| *kind)
}

#[derive(Deserialize)]
struct Listing {
    parent_id: Option<String>,
    search: Option<String>,
    scope: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    sort_by: Option<String>,
    sort_direction: Option<String>,
}

#[laravel::input]
#[validate(anyone)]
struct Folder {
    #[validate(required, max_length(255))]
    name: String,
    parent_id: Option<i64>,
    description: Option<String>,
}

#[laravel::input]
#[validate(anyone)]
struct Upload {
    #[validate(required, max_kilobytes(102400))]
    file: UploadedFile,
    parent_id: Option<i64>,
    description: Option<String>,
}

#[laravel::input]
#[validate(anyone)]
struct Change {
    #[validate(required, max_length(255))]
    name: String,
    description: Sometimes<Option<String>>,
}

#[laravel::input]
#[validate(anyone)]
struct Move {
    #[validate(required, min_items(1), max_items(500), distinct)]
    file_ids: Vec<i64>,
    target_folder_id: Sometimes<Option<i64>>,
}

pub fn routes(route: &mut Router) {
    route.get("/cloud/files/{id}/raw", read::raw);
    route.middleware(require_user).group(|route| {
        route.get("/cloud/files", listing);
        route.get("/cloud/files/{id}", show);
        route.post("/cloud/folders", create_folder);
        route.post("/cloud/files", upload).middleware((
            Throttle::per_minute(20).bucket("cloud-upload"),
            LimitUploads::megabytes(104),
        ));
        route.get("/cloud/files/{id}/download", read::download);
        route.get("/cloud/files/{id}/preview", read::preview);
        route.delete("/cloud/files/{id}", delete);
        route.put("/cloud/files/{id}", update);
        route.patch("/cloud/files/{id}", update);
        route.post("/cloud/files/move", move_files);
        route.get("/cloud/tree", tree::folders);
        route.get("/cloud/statistics", tree::statistics);
    });
}

async fn listing(
    Extension(user): Extension<Principal>,
    Query(input): Query<Listing>,
    request: Request,
) -> laravel::Result<Response> {
    let parent_id = match input
        .parent_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => match value.parse::<i64>() {
            Ok(value) if value >= 1 => Some(value),
            _ => return Ok(invalid("parent_id", "父文件夹 ID 必须为正整数。")),
        },
        None => None,
    };
    let search = input
        .search
        .as_deref()
        .map(str::trim)
        .filter(|search| !search.is_empty());
    if search.is_some_and(|search| search.chars().count() > 255) {
        return Ok(invalid("search", "搜索词不能超过 255 个字符。"));
    }
    let everywhere = match input.scope.as_deref() {
        None | Some("current") => false,
        Some("all") => search.is_some(),
        _ => return Ok(invalid("scope", "搜索范围无效。")),
    };
    let order = match input.sort_by.as_deref() {
        None | Some("created_at") => "created_at",
        Some("updated_at") => "updated_at",
        Some("name") => "name",
        Some("size") => "size",
        _ => return Ok(invalid("sort_by", "不支持的排序字段。")),
    };
    let direction = match input.sort_direction.as_deref() {
        None | Some("desc") => "DESC",
        Some("asc") => "ASC",
        _ => return Ok(invalid("sort_direction", "不支持的排序方向。")),
    };
    let filter = input
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let extensions = match filter {
        Some("folder" | "other") | None => &[][..],
        Some(value) => match TYPES.iter().find(|(kind, _, _)| *kind == value) {
            Some((_, _, extensions)) => *extensions,
            None => return Ok(invalid("type", "文件类型无效。")),
        },
    };
    let extension_filter = (!extensions.is_empty())
        .then(|| serde_json::to_string(extensions))
        .transpose()?;
    let folder = filter.map(|kind| i32::from(kind == "folder"));
    let pattern = search.map(|search| format!("%{search}%"));
    let sql = format!(
        "SELECT * FROM cloud_files WHERE user_id = $1 AND ($2 OR parent_id IS NOT DISTINCT FROM $3::bigint)
           AND ($4::text IS NULL OR name LIKE $4)
           AND ($5::int IS NULL OR is_folder::int = $5)
           AND ($6::jsonb IS NULL OR LOWER(extension) IN (SELECT value FROM jsonb_array_elements_text($6::jsonb)))
         ORDER BY {order} {direction}, id {direction}"
    );
    let rows = db::default_connection()?
        .query(AssertSqlSafe(sql))
        .bind(user.user_id)
        .bind(everywhere)
        .bind(parent_id)
        .bind(pattern)
        .bind(folder)
        .bind(extension_filter)
        .select_as::<Entry>()
        .await?;
    let origin = signing_origin(&request);
    Ok(Json(
        rows.into_iter()
            .map(|row| row.payload(&origin))
            .collect::<laravel::Result<Vec<_>>>()?,
    )
    .into_response())
}

async fn show(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<Json<Value>> {
    Ok(Json(
        find(id, Some(user.user_id))
            .await?
            .payload(&signing_origin(&request))?,
    ))
}

async fn create_folder(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<Folder>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let parent = input.parent_id;
    let name = input.name;
    let description = input.description;
    let path = format!("folders/{}", laravel::str::uuid());
    let result = db::transaction(async |tx| {
        lock_user(tx, user_id).await?;
        if !valid_parent(tx, user_id, parent).await? {
            return Ok(None);
        }
        db::query!(tx,
            "INSERT INTO cloud_files (name, parent_id, user_id, is_folder, path, description, created_at, updated_at)
             VALUES ({name}, {parent}, {user_id},
               (jsonb_populate_record(NULL::cloud_files, jsonb_build_object('is_folder', 1))).is_folder,
               {path}, {description}, CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
             RETURNING *"
        ).select_one_as::<Entry>().await
    }).await?;
    let Some(folder) = result else {
        return Ok(invalid("parent_id", "父文件夹不存在或无权访问"));
    };
    Ok((StatusCode::CREATED, Json(folder.payload("")?)).into_response())
}

async fn upload(
    Extension(user): Extension<Principal>,
    input: ValidRequest<Upload>,
) -> laravel::Result<Response> {
    let (input, request) = input.into_parts();
    let user_id = user.user_id;
    let parent = input.parent_id;
    let original = input.file.client_name().to_owned();
    if original.is_empty()
        || matches!(original.as_str(), "." | "..")
        || original.chars().count() > 255
    {
        return Ok(invalid("file", "文件名无效。"));
    }
    let source = std::path::Path::new(&original);
    let name = source
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or(&original)
        .to_owned();
    let extension = input
        .file
        .client_extension()
        .filter(|ext| ext.len() <= 20 && ext.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .unwrap_or_default()
        .to_owned();
    let mime = input
        .file
        .content_type()
        .unwrap_or_else(|| {
            mime_guess::from_ext(&extension)
                .first_raw()
                .unwrap_or("application/octet-stream")
        })
        .to_owned();
    let size = input.file.size() as i64;
    let description = input.description;
    let date = laravel::now().strftime("%Y/%m/%d").to_string();
    let filename = laravel::str::uuid();
    let path = if extension.is_empty() {
        format!("cloud/{user_id}/{date}/{filename}")
    } else {
        format!("cloud/{user_id}/{date}/{filename}.{extension}")
    };
    let staged_path = path.clone();
    let upload = input.file;
    let files = laravel::task::spawn_blocking(move || -> laravel::Result<Files> {
        let mut files = Files::local(Disk::Cloud);
        files.create_from(&staged_path, std::fs::File::open(upload.path())?)?;
        Ok(files)
    })
    .await??;
    let result = db::transaction(async |tx| {
        lock_user(tx, user_id).await?;
        if !valid_parent(tx, user_id, parent).await? {
            return Ok(None);
        }
        db::query!(tx,
            "INSERT INTO cloud_files (user_id, parent_id, name, original_name, extension, mime_type,
                                      path, size, description, created_at, updated_at)
             VALUES ({user_id}, {parent}, {name}, {original}, {extension}, {mime},
                     {path}, {size}, {description}, CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai',
                     CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
             RETURNING *"
        )
        .select_one_as::<Entry>()
        .await
    })
    .await?;
    let Some(entry) = result else {
        return Ok(invalid("parent_id", "父文件夹不存在或无权访问"));
    };
    files.commit();
    Ok((
        StatusCode::CREATED,
        Json(entry.payload(&signing_origin(&request))?),
    )
        .into_response())
}

async fn update(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    input: ValidRequest<Change>,
) -> laravel::Result<Json<Value>> {
    let (input, request) = input.into_parts();
    let user_id = user.user_id;
    let replace = !input.description.is_missing();
    let description = input.description.present().and_then(Option::as_deref);
    let name = input.name;
    let record = db::query!(
        "UPDATE cloud_files SET name = {name},
              description = CASE WHEN {replace} THEN {description} ELSE description END,
              updated_at = CASE WHEN name <> {name} OR ({replace} AND description IS DISTINCT FROM {description})
                      THEN CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai' ELSE updated_at END
         WHERE id = {id} AND user_id = {user_id} RETURNING *"
    ).select_one_as::<Entry>().await?.ok_or_else(|| missing(id))?;
    Ok(Json(record.payload(&signing_origin(&request))?))
}

async fn move_files(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<Move>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let Some(target) = input.target_folder_id.present().copied() else {
        return Ok(invalid("target_folder_id", "请选择目标目录。"));
    };
    let ids = serde_json::to_string(&input.file_ids)?;
    db::transaction(async |tx| {
        lock_user(tx, user_id).await?;
        let owned = db::query!(tx,
            "SELECT id FROM cloud_files WHERE user_id = {user_id} AND id IN
               (SELECT value::bigint FROM jsonb_array_elements_text({ids}::jsonb))"
        ).select_as::<i64>().await?.into_iter().collect::<std::collections::HashSet<_>>();
        for (index, id) in input.file_ids.iter().enumerate() {
            if !owned.contains(id) {
                return Ok(invalid(&format!("file_ids.{index}"), "所选文件不存在或无权访问。"));
            }
        }
        if let Some(target) = target {
            let destination = db::query!(tx, "SELECT * FROM cloud_files WHERE id = {target}")
                .select_one_as::<Entry>().await?;
            let Some(destination) = destination else {
                return Ok(invalid("target_folder_id", "目标文件夹不存在。"));
            };
            if destination.user_id != user_id || !destination.is_folder.value() {
                return Err(missing(target));
            }
            let circular = db::query!(tx,
                "WITH RECURSIVE ancestors AS (
                   SELECT id, parent_id FROM cloud_files WHERE id = {target} AND user_id = {user_id}
                   UNION SELECT folder.id, folder.parent_id FROM cloud_files folder
                     JOIN ancestors child ON child.parent_id = folder.id
                     WHERE folder.user_id = {user_id}
                 )
                 SELECT EXISTS (SELECT 1 FROM ancestors
                     WHERE id IN (SELECT value::bigint FROM jsonb_array_elements_text({ids}::jsonb)))"
            ).scalar::<bool>().await?.unwrap_or(false);
            if circular {
                return Ok(error(StatusCode::BAD_REQUEST, "不能将文件夹移动到自身或其子文件夹中"));
            }
        }
        db::query!(tx,
            "UPDATE cloud_files SET parent_id = {target}, updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
             WHERE user_id = {user_id} AND id IN (SELECT value::bigint FROM jsonb_array_elements_text({ids}::jsonb))"
        ).update().await?;
        Ok(Json(json!({ "success": true })).into_response())
    }).await
}

async fn delete(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<StatusCode> {
    let user_id = user.user_id;
    let mut private = Files::local(Disk::Cloud);
    let mut public = Files::local(Disk::Public);
    db::transaction(async |tx| {
        lock_user(tx, user_id).await?;
        let deleted = db::query!(tx,
            "WITH RECURSIVE subtree AS (
                SELECT id, is_folder FROM cloud_files WHERE id = {id} AND user_id = {user_id}
                UNION SELECT item.id, item.is_folder FROM cloud_files item JOIN subtree folder ON folder.id = item.parent_id
                 WHERE item.user_id = {user_id} AND folder.is_folder::int = 1
             )
             DELETE FROM cloud_files WHERE user_id = {user_id} AND id IN (SELECT id FROM subtree)
             RETURNING *"
        ).select_as::<Entry>().await?;
        if deleted.is_empty() {
            return Err(missing(id));
        }
        for entry in deleted.into_iter().filter(|entry| !entry.is_folder.value()) {
            let path = &entry.path;
            if path.starts_with("cloud/") {
                private.delete_after_commit(path)?;
                public.delete_after_commit(path)?;
            }
        }
        Ok(())
    }).await?;
    private.commit();
    public.commit();
    Ok(StatusCode::NO_CONTENT)
}

async fn lock_user(tx: &mut db::AnyTransaction<'_>, id: i64) -> laravel::Result<()> {
    db::query!(tx, "SELECT id FROM users WHERE id = {id} FOR UPDATE")
        .scalar::<i64>()
        .await?
        .or_abort(401)?;
    Ok(())
}

async fn valid_parent(
    tx: &mut db::AnyTransaction<'_>,
    user_id: i64,
    parent: Option<i64>,
) -> laravel::Result<bool> {
    let Some(parent) = parent else {
        return Ok(true);
    };
    Ok(db::query!(tx,
        "SELECT EXISTS(SELECT 1 FROM cloud_files WHERE id = {parent} AND user_id = {user_id} AND is_folder::int = 1)"
    ).scalar::<bool>().await?.unwrap_or(false))
}

async fn find(id: i64, user: Option<i64>) -> laravel::Result<Entry> {
    db::query!(
        "SELECT * FROM cloud_files WHERE id = {id} AND ({user}::bigint IS NULL OR user_id = {user})"
    )
    .select_one_as()
    .await?
    .ok_or_else(|| missing(id))
}

fn missing(id: i64) -> laravel::Error {
    laravel::abort_with(
        404,
        format!("No query results for model [App\\Models\\Cloud\\File] {id}"),
    )
}

fn signing_origin(request: &Request) -> String {
    let config = laravel::config();
    if config.app.url.starts_with("https://") {
        config.app.url.clone()
    } else {
        request.origin()
    }
}

fn error(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "error": detail }))).into_response()
}
