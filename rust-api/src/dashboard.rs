use laravel::cache;
use laravel::config::{Config, Env};
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::api::message;
use crate::auth::admin_only;
use crate::music::{CACHE_KEY, CACHE_TTL_SECONDS};

mod client_info;
mod logs;

struct Settings {
    rmbg_available: bool,
}

const MUSIC_CACHE_ID: &str = "musics_upyun_list";
const HOME_LINKS: &str = include_str!("dashboard/home_links.json");

pub fn configure(config: &mut Config, env: &Env) {
    logs::configure(config, env);
    config.set(Settings {
        rmbg_available: env
            .get::<bool>("DOGEOW_RMBG_LINK_AVAILABLE")
            .unwrap_or_else(|| {
                env.get::<String>("RMBG_API_URL")
                    .is_none_or(|url| !url.trim().is_empty())
            }),
    });
}

pub fn routes(route: &mut Router) {
    client_info::routes(route);
    route.middleware(admin_only).group(|route| {
        route.get("/dashboard/home-links", home_links);
        route.get("/cache", cache_index);
        route.delete("/cache/{id}", clear_cache);
        logs::routes(route);
    });
}

async fn home_links() -> laravel::Result<Json<Vec<Value>>> {
    let mut links: Vec<Value> = serde_json::from_str(HOME_LINKS)?;
    if !laravel::config().section::<Settings>().rmbg_available {
        links.retain(|link| link["id"] != "rmbg");
    }
    Ok(Json(links))
}

async fn cache_index() -> laravel::Result<Json<Value>> {
    Ok(Json(json!([{
        "id": MUSIC_CACHE_ID,
        "name": "音乐列表缓存",
        "description": "用于 /api/musics，避免每次请求都访问又拍云目录接口",
        "cache_key": CACHE_KEY,
        "ttl_seconds": CACHE_TTL_SECONDS,
        "ttl_human": format!("{} 小时", CACHE_TTL_SECONDS / 3600),
        "has_value": cache::has(CACHE_KEY).await?,
    }])))
}

async fn clear_cache(Params(id): Params<String>) -> laravel::Result<Response> {
    if id != MUSIC_CACHE_ID {
        return Ok(message(StatusCode::NOT_FOUND, "缓存项不存在"));
    }
    let forgotten = cache::forget(CACHE_KEY).await?;
    Ok(Json(json!({
        "message": "缓存已清理",
        "id": id,
        "cache_key": CACHE_KEY,
        "had_value": forgotten,
        "forgotten": forgotten,
    }))
    .into_response())
}
