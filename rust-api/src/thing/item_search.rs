use laravel::axum::{Extension, extract::Query};
use laravel::db;
use laravel::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::form_urlencoded;

use super::{item::hydrate, item_list::Conditions};
use crate::api::{invalid, message};
use crate::auth::Principal;

#[derive(Deserialize)]
struct HistoryQuery {
    limit: Option<i64>,
}

#[derive(Deserialize)]
struct SuggestionQuery {
    q: Option<String>,
    limit: Option<i64>,
}

#[derive(db::FromRow, Serialize)]
struct History {
    search_term: String,
    last_searched: String,
    search_count: i64,
}

pub(super) fn routes(route: &mut Router) {
    route.get("/things/search", search);
    route.get("/things/search/suggestions", suggestions);
    route.get("/things/search/history", history);
    route.delete("/things/search/history", clear);
}

async fn search(
    Extension(user): Extension<Principal>,
    request: Request,
) -> laravel::Result<Response> {
    let pairs =
        form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes()).collect::<Vec<_>>();
    let scalar = |key: &str| {
        pairs
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
    };
    let q = scalar("q").unwrap_or_default();
    if q.chars().count() > 100 {
        return Ok(invalid("q", "搜索关键词不能超过 100 个字符。"));
    }
    let limit = bounded(scalar("limit"), "limit", 20, 100)?;
    let page = scalar("page")
        .map(|value| bounded(Some(value), "page", 1, i64::MAX))
        .transpose()?;
    let category = scalar("category_id")
        .map(|id| {
            id.parse::<i64>()
                .map_err(|_| laravel::abort_with(422, "分类 ID 必须为整数。"))
        })
        .transpose()?;
    if scalar("tags").is_some() {
        return Ok(invalid("tags", "标签必须是数组。"));
    }
    let tags = pairs
        .iter()
        .filter(|(key, value)| {
            !value.trim().is_empty()
                && key
                    .strip_prefix("tags[")
                    .is_some_and(|key| key.ends_with(']'))
        })
        .map(|(_, value)| value.trim())
        .collect::<Vec<_>>();

    if q.is_empty() {
        return Ok(Json(json!({ "search_term": "", "count": 0, "results": [] })).into_response());
    }
    let user_id = user.user_id;
    let mut conditions = Conditions::visible(user_id);
    conditions.bind(
        "(i.name ILIKE ? OR i.description ILIKE ?
          OR EXISTS (SELECT 1 FROM thing_item_categories c WHERE c.id = i.category_id AND c.user_id = i.user_id AND c.name ILIKE ?)
          OR EXISTS (SELECT 1 FROM thing_item_tag p JOIN thing_tags t ON t.id = p.thing_tag_id
                    WHERE p.item_id = i.id AND t.user_id = i.user_id AND t.deleted_at IS NULL AND t.name ILIKE ?)
          OR EXISTS (SELECT 1 FROM thing_spots s LEFT JOIN thing_rooms r ON r.id = s.room_id AND r.user_id = i.user_id
                     LEFT JOIN thing_areas a ON a.id = r.area_id AND a.user_id = i.user_id
                     WHERE s.id = i.spot_id AND s.user_id = i.user_id AND (s.name ILIKE ? OR r.name ILIKE ? OR a.name ILIKE ?)))",
        format!("%{q}%"),
    );
    if let Some(category) = category {
        conditions.bind("i.category_id = ?", category);
    }
    if !tags.is_empty() {
        let numeric_ids = tags
            .iter()
            .filter_map(|value| value.parse::<i64>().ok())
            .filter(|id| *id > 0)
            .collect::<Vec<_>>();
        conditions.bind(
            "EXISTS (SELECT 1 FROM thing_item_tag p JOIN thing_tags t ON t.id = p.thing_tag_id
                WHERE p.item_id = i.id AND t.user_id = i.user_id AND t.deleted_at IS NULL
                AND (t.name IN (SELECT value FROM jsonb_array_elements_text(?::jsonb -> 'names'))
                  OR t.id IN (SELECT value::bigint FROM jsonb_array_elements_text(?::jsonb -> 'ids'))))",
            json!({ "names": tags, "ids": numeric_ids }).to_string(),
        );
    }
    let rows = conditions.rows(limit, 0).await?;
    let results = hydrate(rows, false).await?;
    let count = results.len() as i32;
    let mut filters = serde_json::Map::new();
    if let Some(page) = page {
        filters.insert("page".into(), json!(page.to_string()));
    }
    if let Some(category) = category {
        filters.insert("category_id".into(), json!(category.to_string()));
    }
    if !tags.is_empty() {
        filters.insert("tags".into(), json!(tags));
    }
    let filters = if filters.is_empty() {
        "[]".to_owned()
    } else {
        json!(filters).to_string()
    };
    let ip = request.ip().to_string();
    // 搜索历史失败不影响搜索结果，与原接口一致。
    let _ = db::query!(
        "INSERT INTO thing_search_history (user_id, search_term, results_count, filters, ip_address, created_at, updated_at)
         VALUES ({user_id}, {q}, {count}, {filters}::text::json, {ip},
                 CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')"
    ).statement().await;
    Ok(Json(json!({ "search_term": q, "count": count, "results": results })).into_response())
}

async fn suggestions(
    Extension(user): Extension<Principal>,
    Query(query): Query<SuggestionQuery>,
) -> laravel::Result<Response> {
    let Some(q) = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty() && q.chars().count() <= 50)
    else {
        return Ok(invalid("q", "搜索关键词不能为空且不能超过 50 个字符。"));
    };
    let limit = query.limit.unwrap_or(5);
    if !(1..=20).contains(&limit) {
        return Ok(invalid("limit", "返回数量须在 1 到 20 之间。"));
    }
    let user_id = user.user_id;
    let pattern = format!("%{q}%");
    let values = db::query!(
        "SELECT search_term FROM thing_search_history WHERE user_id = {user_id} AND search_term ILIKE {pattern}
         GROUP BY search_term ORDER BY COUNT(*) DESC, MAX(created_at) DESC, search_term ASC LIMIT {limit}"
    ).select_as::<String>().await?;
    Ok(Json(values).into_response())
}

async fn history(
    Extension(user): Extension<Principal>,
    Query(query): Query<HistoryQuery>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let limit = query.limit.unwrap_or(10).max(0);
    let history = db::query!(
        "SELECT search_term, MAX(created_at)::text AS last_searched, COUNT(*) AS search_count
         FROM thing_search_history WHERE user_id = {user_id}
         GROUP BY search_term ORDER BY MAX(created_at) DESC, search_term LIMIT {limit}"
    )
    .select_as::<History>()
    .await?;
    Ok(Json(json!({ "history": history })).into_response())
}

async fn clear(Extension(user): Extension<Principal>) -> laravel::Result<Response> {
    let user_id = user.user_id;
    db::query!("DELETE FROM thing_search_history WHERE user_id = {user_id}")
        .delete()
        .await?;
    Ok(message(StatusCode::OK, "搜索历史已清除"))
}

fn bounded(value: Option<&str>, field: &str, default: i64, max: i64) -> laravel::Result<i64> {
    match value {
        None => Ok(default),
        Some(value) => value
            .parse::<i64>()
            .ok()
            .filter(|value| (1..=max).contains(value))
            .ok_or_else(|| laravel::abort_with(422, format!("参数 {field} 超出范围。"))),
    }
}
