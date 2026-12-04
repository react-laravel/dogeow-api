use std::collections::HashSet;
use std::path::Path;

use laravel::prelude::*;
use laravel::{cache, db, http::UploadedFile};

use crate::media::{self, Files, ImageFiles};
use crate::upload::background;

#[derive(db::FromRow)]
struct Existing {
    id: i64,
    path: String,
    sort_order: i32,
}

pub(super) struct DirectImage {
    filename: String,
    files: ImageFiles,
}

pub(super) struct Edits<'a> {
    pub uploads: Option<&'a [String]>,
    pub keep: Option<&'a [i64]>,
    pub order: Option<&'a [i64]>,
    pub primary: Option<i64>,
    pub delete: Option<&'a [i64]>,
}

pub(super) async fn prepare_direct(
    uploads: Vec<UploadedFile>,
) -> laravel::Result<Vec<DirectImage>> {
    laravel::task::spawn_blocking(move || {
        uploads
            .iter()
            .map(|upload| {
                let extension = upload
                    .client_extension()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let format = media::format(&extension)
                    .ok_or_else(|| laravel::abort_with(422, "不支持的图片格式。"))?;
                let bytes = std::fs::read(upload.path())?;
                let files = media::prepare_item_image(bytes, format)?;
                let filename = format!("{}.{extension}", laravel::str::random(32));
                Ok(DirectImage { filename, files })
            })
            .collect()
    })
    .await?
}

pub(super) async fn validate_edits(
    tx: &mut db::AnyTransaction<'_>,
    item_id: Option<i64>,
    user_id: i64,
    edits: &Edits<'_>,
) -> laravel::Result<Option<String>> {
    let existing = if let Some(item_id) = item_id {
        db::query!(
            tx,
            "SELECT id FROM thing_item_images WHERE item_id = {item_id}"
        )
        .select_as::<i64>()
        .await?
        .into_iter()
        .collect::<HashSet<_>>()
    } else {
        HashSet::new()
    };
    for (key, ids) in [
        ("image_ids", edits.keep),
        ("image_order", edits.order),
        ("delete_images", edits.delete),
    ] {
        if let Some(ids) = ids
            && let Some(index) = ids.iter().position(|id| !existing.contains(id))
        {
            return Ok(Some(format!("{key}.{index}")));
        }
    }
    if edits
        .primary
        .is_some_and(|primary| !existing.contains(&primary))
    {
        return Ok(Some("primary_image_id".into()));
    }
    if let Some(paths) = edits.uploads
        && let Some(index) = paths
            .iter()
            .position(|path| upload_filename(path, user_id).is_none())
    {
        return Ok(Some(format!("image_paths.{index}")));
    }
    Ok(None)
}

pub(super) async fn apply(
    tx: &mut db::AnyTransaction<'_>,
    files: &mut Files,
    item_id: i64,
    actor: i64,
    direct: Vec<DirectImage>,
    edits: Edits<'_>,
) -> laravel::Result<Vec<(String, i64)>> {
    let mut before = db::query!(tx, "SELECT id, path, sort_order FROM thing_item_images WHERE item_id = {item_id} ORDER BY sort_order, id")
        .select_as::<Existing>().await?;
    if let Some(keep) = edits.keep {
        let keep: HashSet<_> = keep.iter().copied().collect();
        for image in &before {
            if !keep.contains(&image.id) {
                remove(tx, files, item_id, image).await?;
            }
        }
        before.retain(|image| keep.contains(&image.id));
    }

    let mut sort_order = before
        .iter()
        .map(|image| image.sort_order)
        .max()
        .unwrap_or(0);
    for image in direct {
        let path = format!("items/{item_id}/{}", image.filename);
        write_item(files, &path, image.files)?;
        sort_order += 1;
        insert(tx, item_id, &path, sort_order).await?;
    }

    let mut links = Vec::new();
    let mut seen = before
        .iter()
        .map(|image| image.path.clone())
        .collect::<HashSet<_>>();
    for original in edits.uploads.unwrap_or_default() {
        let state = background::get(original).await?;
        let source = state
            .as_ref()
            .filter(|state| state.status == "done")
            .and_then(|state| state.path.as_deref())
            .filter(|path| upload_filename(path, actor).is_some())
            .unwrap_or(original);
        let filename = upload_filename(source, actor)
            .ok_or_else(|| laravel::abort_with(422, "只能使用自己上传的图片"))?;
        let path = format!("items/{item_id}/{filename}");
        if !seen.insert(path.clone()) {
            continue;
        }
        let pending = state
            .as_ref()
            .is_some_and(|state| matches!(state.status.as_str(), "pending" | "processing"));
        let origin = if let Some(path) = state
            .as_ref()
            .and_then(|state| state.origin_path.as_deref())
            .filter(|path| media::filename_under(path, &format!("uploads/{actor}/")).is_some())
        {
            files.read(path)?.map(|bytes| (path.to_owned(), bytes))
        } else {
            read_origin(files, source)?
        };
        let display = files.read(source)?;
        let thumb = companion(source, "-thumb")
            .and_then(|path| files.read(&path).transpose())
            .transpose()?;
        let generated = display.is_none() || thumb.is_none();
        let data = match (display, thumb) {
            (Some(display), Some(thumbnail)) => ImageFiles { display, thumbnail },
            (display, _) => {
                let available = display.or_else(|| origin.as_ref().map(|(_, data)| data.clone()));
                let Some(bytes) = available else {
                    return Err(laravel::abort_with(422, "上传图片不存在或已被使用"));
                };
                let format = Path::new(&path)
                    .extension()
                    .and_then(|value| value.to_str())
                    .and_then(media::format)
                    .ok_or_else(|| laravel::abort_with(422, "不支持的图片格式"))?;
                laravel::task::spawn_blocking(move || media::prepare_item_image(bytes, format))
                    .await??
            }
        };
        write_item(files, &path, data)?;
        if let Some((origin_path, bytes)) = origin {
            let extension = Path::new(&origin_path)
                .extension()
                .and_then(|value| value.to_str())
                .or_abort(422)?;
            let stem = path.rsplit_once('.').map(|(stem, _)| stem).or_abort(422)?;
            files.create(&format!("{stem}-origin.{extension}"), &bytes)?;
            if !pending && !generated {
                files.delete_after_commit(&origin_path)?;
            }
        }
        if !pending && !generated {
            files.delete_after_commit(source)?;
            if let Some(thumb) = companion(source, "-thumb") {
                files.delete_after_commit(&thumb)?;
            }
            if source != original {
                files.delete_after_commit(original)?;
                if let Some(thumb) = companion(original, "-thumb") {
                    files.delete_after_commit(&thumb)?;
                }
            }
        }
        sort_order += 1;
        let id = insert(tx, item_id, &path, sort_order).await?;
        if pending {
            links.push((original.clone(), id));
        }
    }

    if let Some(order) = edits.order {
        for (position, id) in order.iter().enumerate() {
            let position = i32::try_from(position + 1)?;
            db::query!(tx, "UPDATE thing_item_images SET sort_order = {position}, updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
                WHERE id = {id} AND item_id = {item_id}").update().await?;
        }
    }
    if let Some(primary) = edits.primary {
        db::query!(tx,
            "UPDATE thing_item_images SET is_primary = (jsonb_populate_record(NULL::thing_item_images,
                   jsonb_build_object('is_primary', (id = {primary})::int))).is_primary,
                   updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
             WHERE item_id = {item_id} AND EXISTS (
                 SELECT 1 FROM thing_item_images WHERE item_id = {item_id} AND id = {primary})"
        ).update().await?;
    }
    if let Some(delete) = edits.delete {
        let delete: HashSet<_> = delete.iter().copied().collect();
        for image in &before {
            if delete.contains(&image.id) {
                remove(tx, files, item_id, image).await?;
            }
        }
    }
    Ok(links)
}

fn upload_filename(path: &str, user_id: i64) -> Option<String> {
    let name = media::filename_under(path, &format!("uploads/{user_id}/"))?;
    let stem = Path::new(&name).file_stem()?.to_str()?;
    let suffix = Path::new(&name).extension()?.to_str()?;
    if stem.ends_with("-origin") || stem.ends_with("-thumb") || media::format(suffix).is_none() {
        return None;
    }
    Some(name)
}

fn companion(path: &str, suffix: &str) -> Option<String> {
    media::companion(path, suffix)
}

fn read_origin(files: &mut Files, source: &str) -> laravel::Result<Option<(String, Vec<u8>)>> {
    let Some((base, ext)) = source.rsplit_once('.') else {
        return Ok(None);
    };
    for suffix in [ext, "jpg", "jpeg", "png", "webp", "gif", "heic", "heif"] {
        let path = format!("{base}-origin.{suffix}");
        if let Some(bytes) = files.read(&path)? {
            return Ok(Some((path, bytes)));
        }
    }
    Ok(None)
}

fn write_item(files: &mut Files, path: &str, data: ImageFiles) -> laravel::Result<()> {
    files.create(path, &data.display)?;
    let thumbnail = companion(path, "-thumb").or_abort(422)?;
    files.create(&thumbnail, &data.thumbnail)?;
    Ok(())
}

async fn insert(
    tx: &mut db::AnyTransaction<'_>,
    item_id: i64,
    path: &str,
    sort_order: i32,
) -> laravel::Result<i64> {
    let is_primary = i32::from(sort_order == 1);
    db::query!(tx,
        "INSERT INTO thing_item_images (item_id, path, is_primary, sort_order, created_at, updated_at)
         VALUES ({item_id}, {path},
             (jsonb_populate_record(NULL::thing_item_images, jsonb_build_object('is_primary', {is_primary}::int))).is_primary,
             {sort_order}, CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
         RETURNING id"
    ).scalar::<i64>().await?.or_abort(500)
}

async fn remove(
    tx: &mut db::AnyTransaction<'_>,
    files: &mut Files,
    item_id: i64,
    image: &Existing,
) -> laravel::Result<()> {
    if media::filename_under(&image.path, &format!("items/{item_id}/")).is_some() {
        files.delete_after_commit(&image.path)?;
        if let Some(path) = companion(&image.path, "-thumb") {
            files.delete_after_commit(&path)?;
        }
        if let Some((base, extension)) = image.path.rsplit_once('.') {
            let mut extensions = HashSet::from([
                extension, "jpg", "jpeg", "png", "webp", "gif", "heic", "heif",
            ]);
            for ext in extensions.drain() {
                files.delete_after_commit(&format!("{base}-origin.{ext}"))?;
            }
        }
    }
    let id = image.id;
    db::query!(
        tx,
        "DELETE FROM thing_item_images WHERE id = {id} AND item_id = {item_id}"
    )
    .delete()
    .await?;
    Ok(())
}

pub(super) async fn remove_all(
    tx: &mut db::AnyTransaction<'_>,
    files: &mut Files,
    item_id: i64,
) -> laravel::Result<()> {
    let rows = db::query!(
        tx,
        "SELECT id, path, sort_order FROM thing_item_images WHERE item_id = {item_id}"
    )
    .select_as::<Existing>()
    .await?;
    for image in &rows {
        remove(tx, files, item_id, image).await?;
    }
    Ok(())
}

pub(super) async fn persist_links(links: Vec<(String, i64)>) -> laravel::Result<()> {
    for (source, id) in links {
        cache::put(&format!("rmbg_item_link:{source}"), id, 1.hours()).await?;
        cache::put(&format!("rmbg_item_source:{id}"), &source, 1.hours()).await?;
    }
    Ok(())
}
