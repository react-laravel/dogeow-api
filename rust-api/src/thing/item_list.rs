use std::str::FromStr;

use laravel::axum::Extension;
use laravel::db::{self, sqlx::AssertSqlSafe};
use laravel::numeric::Decimal;
use laravel::prelude::*;
use laravel::time::civil::Date;
use serde_json::{Value, json};
use url::{Url, form_urlencoded};

use super::item::{ITEM_FIELDS, Item, hydrate};
use crate::api::failure;
use crate::auth::Principal;

pub(super) struct Conditions {
    sql: String,
    args: Vec<db::Value<'static>>,
}

impl Conditions {
    pub(super) fn visible(user_id: i64) -> Self {
        Self {
            sql: "(i.user_id = $1 OR i.is_public::int = 1)".into(),
            args: vec![user_id.into()],
        }
    }

    // predicate 始终来自固定 SQL，问号被换成绑定参数的位置。
    pub(super) fn bind(&mut self, predicate: &str, value: impl Into<db::Value<'static>>) {
        self.args.push(value.into());
        self.clause(&predicate.replace('?', &format!("${}", self.args.len())));
    }

    fn clause(&mut self, predicate: &str) {
        self.sql.push_str(" AND ");
        self.sql.push_str(predicate);
    }

    pub(super) async fn count(&self) -> laravel::Result<i64> {
        let sql = format!("SELECT COUNT(*) FROM thing_items i WHERE {}", self.sql);
        let connection = db::default_connection()?;
        let mut query = connection.query(AssertSqlSafe(sql));
        for value in &self.args {
            query = query.bind(value);
        }
        Ok(query.scalar::<i64>().await?.unwrap_or_default())
    }

    pub(super) async fn rows(&self, limit: i64, offset: i64) -> laravel::Result<Vec<Item>> {
        let sql = format!(
            "SELECT {ITEM_FIELDS} FROM thing_items i WHERE {}
             ORDER BY i.created_at DESC, i.id DESC LIMIT ${} OFFSET ${}",
            self.sql,
            self.args.len() + 1,
            self.args.len() + 2,
        );
        let connection = db::default_connection()?;
        let mut query = connection.query(AssertSqlSafe(sql));
        for value in &self.args {
            query = query.bind(value);
        }
        query.bind(limit).bind(offset).select_as().await
    }
}

pub(super) fn routes(route: &mut Router) {
    route.get("/things/items", index);
}

async fn index(
    Extension(user): Extension<Principal>,
    request: Request,
) -> laravel::Result<Response> {
    let pairs = form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes())
        .into_owned()
        .collect::<Vec<_>>();
    let value = |key: &str| {
        pairs
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
    };
    if value("sort").is_some() {
        return Ok(failure(StatusCode::BAD_REQUEST, "不支持指定排序字段。"));
    }

    let mut conditions = Conditions::visible(user.user_id);
    let mut tags = Vec::new();
    for (key, value) in &pairs {
        let value = value.trim();
        let Some(filter) = key
            .strip_prefix("filter[")
            .and_then(|key| key.split_once(']'))
        else {
            continue;
        };
        if filter.0 == "tags" && !value.is_empty() {
            for id in value.split(',').map(str::trim).filter(|id| !id.is_empty()) {
                tags.push(decimal_id(id, key)?);
            }
            continue;
        }
        if !value.is_empty() {
            apply(&mut conditions, user.user_id, filter.0, value)?;
        }
    }
    if !tags.is_empty() {
        conditions.bind(
            "EXISTS (SELECT 1 FROM thing_item_tag pivot JOIN thing_tags t ON t.id = pivot.thing_tag_id
                     WHERE pivot.item_id = i.id AND i.user_id = t.user_id AND t.deleted_at IS NULL
                       AND t.id IN (SELECT value::bigint FROM jsonb_array_elements_text(?::jsonb)))",
            serde_json::to_string(&tags)?,
        );
    }

    let positive = |key, fallback| {
        value(key)
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(fallback)
    };
    let page = positive("page[number]", 1);
    let size = positive("page[size]", 30).min(positive("limit", 10));
    let offset = (page - 1).saturating_mul(size);
    let total = conditions.count().await?;
    let items = if offset < total {
        conditions.rows(size, offset).await?
    } else {
        Vec::new()
    };
    let data = hydrate(items, true).await?;
    let origin = request.url();
    Ok(Json(page_payload(&origin, &pairs, page, size, total, data)?).into_response())
}

fn apply(conditions: &mut Conditions, user_id: i64, key: &str, value: &str) -> laravel::Result<()> {
    let invalid = || laravel::abort_with(422, format!("筛选字段 {key} 的值无效。"));
    match key {
        "name" => conditions.bind("i.name ILIKE ?", format!("%{value}%")),
        "description" => conditions.bind("i.description ILIKE ?", format!("%{value}%")),
        "search" => conditions.bind("(i.name ILIKE ? OR i.description ILIKE ?)", format!("%{value}%")),
        "status" if value != "all" => conditions.bind("i.status = ?", value.to_owned()),
        "status" | "tags" => {}
        "own" if !matches!(value.to_ascii_lowercase().as_str(), "0" | "false") => conditions.bind("i.user_id = ?", user_id),
        "own" => {}
        "is_public" => match value.to_ascii_lowercase().as_str() {
            "1" | "true" => conditions.clause("i.is_public::int = 1"),
            "0" | "false" => conditions.clause("i.is_public::int = 0"),
            _ => return Err(invalid()),
        },
        "category_id" if value == "uncategorized" => conditions.clause("i.category_id IS NULL"),
        "category_id" => conditions.bind(
            "(i.category_id = ? OR EXISTS (SELECT 1 FROM thing_item_categories child
              JOIN thing_item_categories parent ON parent.id = child.parent_id
              WHERE child.id = i.category_id AND parent.id = ? AND parent.parent_id IS NULL
               AND child.user_id = i.user_id AND parent.user_id = i.user_id))",
            decimal_id(value, key)?,
        ),
        "area_id" => conditions.bind(
            "(i.area_id = ? OR EXISTS (SELECT 1 FROM thing_spots s
              JOIN thing_rooms r ON r.id = s.room_id JOIN thing_areas a ON a.id = r.area_id
              WHERE s.id = i.spot_id AND a.id = ? AND s.user_id = i.user_id
               AND r.user_id = i.user_id AND a.user_id = i.user_id))",
            decimal_id(value, key)?,
        ),
        "room_id" => conditions.bind(
            "(i.room_id = ? OR EXISTS (SELECT 1 FROM thing_spots s JOIN thing_rooms r ON r.id = s.room_id
              WHERE s.id = i.spot_id AND r.id = ? AND s.user_id = i.user_id AND r.user_id = i.user_id))",
            decimal_id(value, key)?,
        ),
        "spot_id" => conditions.bind("i.spot_id = ?", decimal_id(value, key)?),
        "purchase_date_from" | "purchase_date_to" | "expiry_date_from" | "expiry_date_to"
        | "purchase_date" | "expiry_date" => {
            let predicate = match key {
                "purchase_date_from" => "i.purchase_date >= ?",
                "purchase_date_to" => "i.purchase_date <= ?",
                "expiry_date_from" => "i.expiry_date >= ?",
                "expiry_date_to" => "i.expiry_date <= ?",
                "purchase_date" => "i.purchase_date = ?",
                _ => "i.expiry_date = ?",
            };
            conditions.bind(predicate, Date::from_str(value).map_err(|_| invalid())?);
        }
        "price_from" | "price_to" => {
            let predicate = if key == "price_from" { "i.purchase_price >= ?" } else { "i.purchase_price <= ?" };
            conditions.bind(predicate, Decimal::from_str(value).map_err(|_| invalid())?);
        }
        _ => return Err(laravel::abort_with(400, format!("不支持的物品筛选字段 {key}。"))),
    }
    Ok(())
}

fn decimal_id(value: &str, field: &str) -> laravel::Result<i64> {
    value
        .parse()
        .map_err(|_| laravel::abort_with(422, format!("筛选字段 {field} 必须为整数。")))
}

fn page_payload(
    url: &str,
    pairs: &[(String, String)],
    page: i64,
    size: i64,
    total: i64,
    items: Vec<Value>,
) -> laravel::Result<Value> {
    let base = Url::parse(url)?;
    let page_url = |number: i64| {
        let mut url = base.clone();
        url.query_pairs_mut()
            .clear()
            .extend_pairs(pairs.iter().filter(|(name, _)| name != "page[number]"))
            .append_pair("page[number]", &number.to_string());
        url.to_string()
    };
    let last = (total / size + i64::from(total % size != 0)).max(1);
    let previous = (page > 1).then_some(page - 1);
    let next = (page < last).then(|| page + 1);
    let prev_url = previous.map(page_url);
    let next_url = next.map(page_url);
    let mut links = vec![
        json!({ "url": prev_url, "label": "&laquo; Previous", "page": previous, "active": false }),
    ];
    for (first, end) in windows(page, last) {
        if first != 1 {
            links.push(json!({ "url": null, "label": "...", "active": false }));
        }
        links.extend((first..=end).map(|number| json!({
            "url": page_url(number), "label": number.to_string(), "page": number, "active": number == page,
        })));
    }
    links.push(json!({ "url": next_url, "label": "Next &raquo;", "page": next, "active": false }));
    let from = (!items.is_empty()).then(|| (page - 1) * size + 1);
    Ok(json!({
        "current_page": page, "data": items, "first_page_url": page_url(1), "from": from,
        "last_page": last, "last_page_url": page_url(last), "links": links,
        "next_page_url": next_url, "path": base.as_str(), "per_page": size, "prev_page_url": prev_url,
        "to": from.map(|from| from + items.len() as i64 - 1), "total": total,
    }))
}

fn windows(page: i64, last: i64) -> Vec<(i64, i64)> {
    if last < 14 {
        vec![(1, last)]
    } else if page <= 7 {
        vec![(1, 10), (last - 1, last)]
    } else if page > last - 7 {
        vec![(1, 2), (last - 9, last)]
    } else {
        vec![(1, 2), (page - 3, page + 3), (last - 1, last)]
    }
}
