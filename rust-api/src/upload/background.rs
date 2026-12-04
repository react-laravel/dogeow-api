use laravel::config::{Config, Env};
use laravel::prelude::*;
use laravel::{cache, db};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

struct Rmbg {
    endpoint: Option<String>,
    timeout: i64,
}

#[derive(db::FromRow)]
pub(super) struct Target {
    pub id: i64,
    pub item_id: i64,
    pub path: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Status {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

pub(super) fn configure(config: &mut Config, env: &Env) {
    config.set(Rmbg {
        endpoint: env.get("RMBG_API_URL"),
        timeout: env.get::<i64>("RMBG_TIMEOUT").unwrap_or(120).clamp(1, 600),
    });
}

pub(super) fn enabled() -> bool {
    laravel::config().section::<Rmbg>().endpoint.is_some()
}

pub(super) async fn request(origin: &str) -> laravel::Result<Vec<u8>> {
    let config = laravel::config();
    let settings = config.section::<Rmbg>();
    let endpoint = settings
        .endpoint
        .as_deref()
        .ok_or_else(|| laravel::Error::msg("自动去背景已停用"))?;
    let response = laravel::http::client::post(endpoint)
        .json(json!({ "image_url": super::url(origin), "bg": "transparent" }))
        .timeout(settings.timeout.seconds())
        .await?;
    if !response.successful() {
        return Err(laravel::Error::msg(format!(
            "去背景服务返回错误：HTTP {}",
            response.status()
        )));
    }
    Ok(response.bytes().to_vec())
}

pub(crate) fn status_key(path: &str) -> String {
    format!("rmbg_status:{path}")
}

pub(crate) async fn get(path: &str) -> laravel::Result<Option<Status>> {
    cache::get(&status_key(path)).await
}

pub(super) async fn target(path: &str) -> laravel::Result<Option<Target>> {
    let Some(id) = cache::get::<i64>(&format!("rmbg_item_link:{path}")).await? else {
        return Ok(None);
    };
    db::query!("SELECT id, item_id, path FROM thing_item_images WHERE id = {id}")
        .select_one_as()
        .await
}

pub(super) async fn status_event(
    owner_id: i64,
    path: &str,
    status: &str,
    message: Option<String>,
    target: Option<&Target>,
) -> laravel::Result<()> {
    publish(
        owner_id,
        path,
        Status {
            status: status.into(),
            path: None,
            url: None,
            thumbnail_url: None,
            thumbnail_path: None,
            origin_path: None,
            origin_url: None,
            message,
        },
        target,
    )
    .await
}

pub(super) async fn publish(
    owner_id: i64,
    source: &str,
    status: Status,
    target: Option<&Target>,
) -> laravel::Result<()> {
    cache::put(&status_key(source), &status, 1.hours()).await?;
    if let Some(path) = status.path.as_deref()
        && path.starts_with("uploads/")
        && path != source
    {
        cache::put(&status_key(path), &status, 1.hours()).await?;
    }
    let notice = json!({
        "upload_path": source, "status": status.status, "path": status.path,
        "url": status.url, "thumbnail_url": status.thumbnail_url, "thumbnail_path": status.thumbnail_path,
        "origin_path": status.origin_path, "origin_url": status.origin_url, "message": status.message,
        "item_id": target.map(|target| target.item_id), "item_image_id": target.map(|target| target.id),
    });
    if let Err(error) = broadcast(owner_id, notice).await {
        tracing::warn!(%error, owner_id, "去背景状态广播失败");
    }
    Ok(())
}

async fn broadcast(owner_id: i64, event: Value) -> laravel::Result<()> {
    laravel::broadcast::private(format!("user.{owner_id}.uploads"))
        .send_now("rmbg.status.updated", event)
        .await?;
    Ok(())
}
