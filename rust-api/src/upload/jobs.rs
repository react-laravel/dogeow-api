use std::path::Path;

use laravel::prelude::*;
use laravel::{
    db,
    queue::{Queueable, job},
};

use super::{
    background::{self, Status, Target},
    url,
};
use crate::media::{self, Files, ImageFiles};

#[derive(Queueable)]
pub(super) struct Renditions {
    pub owner_id: i64,
    pub origin: String,
    pub path: String,
    pub remove_bg: bool,
}

#[job(name = "dogeow.images.renditions", queue = "dogeow-rust", tries = 3, timeout = 180.seconds())]
impl Renditions {
    async fn handle(self) -> laravel::Result<()> {
        validate_paths(self.owner_id, &self.path, &self.origin)?;
        let mut reader = Files::default();
        let raw = reader
            .read(&self.origin)?
            .ok_or_else(|| laravel::Error::msg("找不到上传原图"))?;
        let ext = Path::new(&self.path)
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default();
        let format = media::format(ext).ok_or_else(|| laravel::Error::msg("图片输出格式无效"))?;
        let output =
            laravel::task::spawn_blocking(move || media::prepare_upload(raw, format)).await??;

        let mut files = Files::default();
        let active = db::transaction(async |tx| {
            if !lock_owner(tx, self.owner_id).await? {
                return Ok(false);
            }
            store_render(&mut files, &self.path, &output)?;
            Ok(true)
        })
        .await?;
        files.commit();
        if active && self.remove_bg {
            Cutout {
                owner_id: self.owner_id,
                path: self.path,
                origin: self.origin,
            }
            .dispatch()
            .await?;
        }
        Ok(())
    }

    async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        if self.remove_bg {
            background::status_event(
                self.owner_id,
                &self.path,
                "failed",
                Some("图片处理失败，已保留原图。".into()),
                None,
            )
            .await?;
        }
        Ok(())
    }
}

#[derive(Queueable)]
struct Cutout {
    owner_id: i64,
    path: String,
    origin: String,
}

#[job(name = "dogeow.images.remove-background", queue = "dogeow-rust", tries = 2, timeout = 600.seconds())]
impl Cutout {
    async fn handle(self) -> laravel::Result<()> {
        validate_paths(self.owner_id, &self.path, &self.origin)?;
        if background::get(&self.path)
            .await?
            .is_some_and(|status| status.status == "done")
        {
            return Ok(());
        }
        let target = background::target(&self.path).await?;
        if !background::enabled() {
            return background::status_event(
                self.owner_id,
                &self.path,
                "failed",
                Some("自动去背景已停用，已保留原图。".into()),
                target.as_ref(),
            )
            .await;
        }
        background::status_event(
            self.owner_id,
            &self.path,
            "processing",
            None,
            target.as_ref(),
        )
        .await?;
        let png = background::request(&self.origin).await?;
        let output = laravel::task::spawn_blocking(move || media::prepare_cutout(png)).await??;
        let mut files = Files::default();
        let completed = db::transaction(async |tx| {
            if !lock_owner(tx, self.owner_id).await? {
                return Ok(None);
            }
            // 等待物品上传挂载提交后重新读取链接，避免网络请求期间把结果写回旧位置。
            let linked = if let Some(link) = background::target(&self.path).await? {
                let id = link.id;
                db::query!(
                    tx,
                    "SELECT id, item_id, path FROM thing_item_images WHERE id = {id} FOR UPDATE"
                )
                .select_one_as::<Target>()
                .await?
            } else {
                None
            };
            let (destination, origin) = if let Some(ref linked) = linked {
                place_in_item(tx, &mut files, linked, &self.path, &self.origin, &output).await?
            } else {
                let destination = result_path(&self.path)?;
                store_render(&mut files, &destination, &output)?;
                Ok::<_, laravel::Error>((destination, self.origin.clone()))?
            };
            Ok(Some((destination, origin, linked)))
        })
        .await?;
        files.commit();
        let Some((destination, origin, linked)) = completed else {
            return Ok(());
        };
        let thumbnail = media::companion(&destination, "-thumb").or_abort(500)?;
        let status = Status {
            status: "done".into(),
            url: Some(url(&destination)),
            path: Some(destination),
            thumbnail_url: Some(url(&thumbnail)),
            thumbnail_path: Some(thumbnail),
            origin_url: Some(url(&origin)),
            origin_path: Some(origin),
            message: None,
        };
        background::publish(self.owner_id, &self.path, status, linked.as_ref()).await
    }

    async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        let target = background::target(&self.path).await?;
        background::status_event(
            self.owner_id,
            &self.path,
            "failed",
            Some("去背景失败，已保留原图。".into()),
            target.as_ref(),
        )
        .await
    }
}

fn validate_paths(owner: i64, path: &str, origin: &str) -> laravel::Result<()> {
    let prefix = format!("uploads/{owner}/");
    if media::filename_under(path, &prefix).is_none()
        || media::filename_under(origin, &prefix).is_none()
    {
        return Err(laravel::Error::msg("上传图片路径不属于此用户"));
    }
    Ok(())
}

async fn lock_owner(tx: &mut db::AnyTransaction<'_>, owner: i64) -> laravel::Result<bool> {
    Ok(
        db::query!(tx, "SELECT id FROM users WHERE id = {owner} FOR UPDATE")
            .scalar::<i64>()
            .await?
            .is_some(),
    )
}

fn store_render(files: &mut Files, path: &str, output: &ImageFiles) -> laravel::Result<()> {
    let thumbnail = media::companion(path, "-thumb").or_abort(500)?;
    if !files.exists(path)? {
        files.create(path, &output.display)?;
    }
    if !files.exists(&thumbnail)? {
        files.create(&thumbnail, &output.thumbnail)?;
    }
    Ok(())
}

fn result_path(source: &str) -> laravel::Result<String> {
    let (base, ext) = source.rsplit_once('.').or_abort(500)?;
    // PNG 也保存到一个新文件，失败时原始展示图仍可访问。
    Ok(if ext.eq_ignore_ascii_case("png") {
        format!("{base}-rmbg.png")
    } else {
        format!("{base}.png")
    })
}

async fn place_in_item(
    tx: &mut db::AnyTransaction<'_>,
    files: &mut Files,
    linked: &Target,
    source: &str,
    origin: &str,
    output: &ImageFiles,
) -> laravel::Result<(String, String)> {
    let prefix = format!("items/{}/", linked.item_id);
    if media::filename_under(&linked.path, &prefix).is_none() {
        return Err(laravel::Error::msg("关联图片路径无效"));
    }
    let uploaded = result_path(source)?;
    let filename = Path::new(&uploaded)
        .file_name()
        .and_then(|name| name.to_str())
        .or_abort(500)?;
    let destination = format!("{prefix}{filename}");
    store_render(files, &destination, output)?;

    let origin_ext = origin.rsplit_once('.').map(|(_, ext)| ext).or_abort(500)?;
    let origin_name = media::companion(&destination, "-origin").or_abort(500)?;
    let origin_target = format!(
        "{}.{origin_ext}",
        origin_name.rsplit_once('.').or_abort(500)?.0
    );
    if !files.exists(&origin_target)? {
        let raw = files
            .read(origin)?
            .ok_or_else(|| laravel::Error::msg("找不到去背景原图"))?;
        files.create(&origin_target, &raw)?;
    }
    if linked.path != destination {
        files.delete_after_commit(&linked.path)?;
        if let Some(thumbnail) = media::companion(&linked.path, "-thumb") {
            files.delete_after_commit(&thumbnail)?;
        }
        let old_origin = format!(
            "{}-origin.{origin_ext}",
            linked.path.rsplit_once('.').or_abort(500)?.0
        );
        if old_origin != origin_target {
            files.delete_after_commit(&old_origin)?;
        }
    }
    let id = linked.id;
    db::query!(tx, "UPDATE thing_item_images SET path = {destination}, updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai' WHERE id = {id}")
        .update().await?;
    Ok((destination, origin_target))
}
