use std::collections::HashMap;

use laravel::axum::extract::Query;
use laravel::db;
use laravel::http::HeaderMap;
use laravel::prelude::*;
use laravel::time::civil::DateTime;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;

use crate::auth::bearer_admin;

mod write;

#[derive(db::FromRow, Serialize)]
struct Category {
    id: i64,
    name: String,
    icon: Option<String>,
    description: Option<String>,
    sort_order: i32,
    is_visible: LegacyFlag,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    deleted_at: Option<DateTime>,
}

#[derive(db::FromRow, Serialize)]
struct Item {
    id: i64,
    nav_category_id: i64,
    name: String,
    url: String,
    icon: Option<String>,
    description: Option<String>,
    sort_order: i32,
    is_visible: LegacyFlag,
    is_new_window: LegacyFlag,
    clicks: i32,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    deleted_at: Option<DateTime>,
}

// 线上导入表的标志列为 smallint，全新迁移建表时为 boolean。
#[derive(Serialize)]
#[serde(transparent)]
struct LegacyFlag(bool);

impl db::Decode for LegacyFlag {
    fn decode(row: &db::AnyRow, index: usize) -> laravel::Result<Self> {
        let value = bool::decode(row, index)
            .or_else(|_| i64::decode(row, index).map(|value| value != 0))?;
        Ok(Self(value))
    }
}

// Laravel PHP 将旧表里的上海本地时间序列化为 UTC。
fn legacy_timestamp<S: Serializer>(
    value: &Option<DateTime>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => {
            let zoned = value
                .in_tz("Asia/Shanghai")
                .map_err(serde::ser::Error::custom)?;
            serializer.serialize_str(&format!("{:.6}", zoned.timestamp()))
        }
        None => serializer.serialize_none(),
    }
}

#[derive(Serialize)]
struct CategoryWithItems {
    #[serde(flatten)]
    category: Category,
    items: Vec<Item>,
}

#[derive(Serialize)]
struct ItemWithCategory<'a> {
    #[serde(flatten)]
    item: Item,
    category: Option<&'a Category>,
}

#[derive(Serialize)]
struct CategoryWithCount {
    #[serde(flatten)]
    category: Category,
    items_count: i64,
}

impl db::FromRow for CategoryWithCount {
    fn from_row(row: &db::AnyRow) -> laravel::Result<Self> {
        Ok(Self {
            category: Category::from_row(row)?,
            items_count: row.try_get("items_count")?,
        })
    }
}

#[derive(Deserialize)]
struct CategoryQuery {
    #[serde(rename = "filter[name]")]
    name: Option<String>,
}

#[derive(Deserialize)]
struct ItemQuery {
    category_id: Option<String>,
    show_all: Option<String>,
}

pub fn routes(route: &mut Router) {
    route.get("/nav/categories", categories);
    route.get("/nav/categories/{category}", category);
    route.get("/nav/items", items);
    route.get("/nav/items/{item}", item);
    route.post("/nav/items/{item}/click", write::record_click);

    route.middleware(admin_only).group(|route| {
        route.get("/nav/categories/all", all_categories);
        write::routes(route);
    });
}

async fn categories(
    Query(query): Query<CategoryQuery>,
) -> laravel::Result<Json<Vec<CategoryWithItems>>> {
    let categories: Vec<Category> = db::query!(
        "SELECT * FROM nav_categories WHERE deleted_at IS NULL AND is_visible::int = 1 ORDER BY sort_order, id"
    )
    .select_as()
    .await?;
    if categories.is_empty() {
        return Ok(Json(Vec::new()));
    }

    let filter = query
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| format!("%{name}%"));
    let rows: Vec<Item> = db::query!(
        "SELECT nav_items.* FROM nav_items
         JOIN nav_categories ON nav_categories.id = nav_items.nav_category_id
         WHERE nav_categories.deleted_at IS NULL AND nav_categories.is_visible::int = 1
           AND nav_items.deleted_at IS NULL
           AND ({filter}::text IS NULL OR nav_items.name ILIKE {filter})
         ORDER BY nav_items.id"
    )
    .select_as()
    .await?;
    let mut grouped = HashMap::<i64, Vec<Item>>::new();
    for item in rows {
        grouped.entry(item.nav_category_id).or_default().push(item);
    }

    Ok(Json(
        categories
            .into_iter()
            .filter_map(|category| {
                let items = grouped.remove(&category.id).unwrap_or_default();
                (filter.is_none() || !items.is_empty())
                    .then_some(CategoryWithItems { category, items })
            })
            .collect(),
    ))
}

async fn category(Params(id): Params<String>) -> laravel::Result<Response> {
    let Ok(id) = id.parse::<i64>() else {
        return Ok(model_not_found("Category", &id));
    };
    let Some(category) = find_category(id).await? else {
        return Ok(model_not_found("Category", &id.to_string()));
    };
    let items = db::query!(
        "SELECT * FROM nav_items WHERE nav_category_id = {id} AND deleted_at IS NULL ORDER BY id"
    )
    .select_as()
    .await?;

    Ok(Json(CategoryWithItems { category, items }).into_response())
}

#[laravel::http::middleware]
async fn admin_only(request: Request, next: laravel::http::Next) -> laravel::Result<Response> {
    match bearer_admin(request.headers()).await? {
        None => Ok(message(StatusCode::UNAUTHORIZED, "Unauthenticated.")),
        Some(false) => Ok(message(StatusCode::FORBIDDEN, "需要管理员权限")),
        Some(true) => Ok(next.run(request).await),
    }
}

async fn all_categories() -> laravel::Result<Json<Vec<CategoryWithCount>>> {
    let categories = db::query!(
        "SELECT c.*, (SELECT COUNT(*) FROM nav_items i WHERE i.nav_category_id = c.id AND i.deleted_at IS NULL) AS items_count
         FROM nav_categories c WHERE c.deleted_at IS NULL ORDER BY c.sort_order, c.id"
    )
    .select_as::<CategoryWithCount>()
    .await?;

    Ok(Json(categories))
}

async fn items(Query(query): Query<ItemQuery>, headers: HeaderMap) -> laravel::Result<Response> {
    let show_all = query.show_all.as_deref().is_some_and(|value| {
        matches!(
            value.to_ascii_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        )
    }) && bearer_admin(&headers).await? == Some(true);
    let category_id = match query.category_id {
        Some(id) => match id.parse::<i64>() {
            Ok(id) => Some(id),
            Err(_) => return Ok(Json(Vec::<Item>::new()).into_response()),
        },
        None => None,
    };
    let items: Vec<Item> = db::query!(
        "SELECT * FROM nav_items WHERE deleted_at IS NULL AND ({show_all} OR is_visible::int = 1)
         AND ({category_id}::bigint IS NULL OR nav_category_id = {category_id})
         ORDER BY sort_order, id"
    )
    .select_as()
    .await?;
    if items.is_empty() {
        return Ok(Json(Vec::<Item>::new()).into_response());
    }

    let categories: Vec<Category> = db::query!(
        "SELECT c.* FROM nav_categories c WHERE c.deleted_at IS NULL AND EXISTS (
            SELECT 1 FROM nav_items i WHERE i.nav_category_id = c.id AND i.deleted_at IS NULL AND ({show_all} OR i.is_visible::int = 1)
              AND ({category_id}::bigint IS NULL OR i.nav_category_id = {category_id})
         )"
    )
    .select_as()
    .await?;
    let categories: HashMap<_, _> = categories
        .into_iter()
        .map(|category| (category.id, category))
        .collect();

    let rows: Vec<_> = items
        .into_iter()
        .map(|item| ItemWithCategory {
            category: categories.get(&item.nav_category_id),
            item,
        })
        .collect();
    Ok(Json(rows).into_response())
}

async fn item(Params(id): Params<String>) -> laravel::Result<Response> {
    let Ok(id) = id.parse::<i64>() else {
        return Ok(model_not_found("Item", &id));
    };
    let item: Option<Item> =
        db::query!("SELECT * FROM nav_items WHERE id = {id} AND deleted_at IS NULL")
            .select_one_as()
            .await?;
    let Some(item) = item else {
        return Ok(model_not_found("Item", &id.to_string()));
    };
    let category = find_category(item.nav_category_id).await?;

    Ok(Json(ItemWithCategory {
        item,
        category: category.as_ref(),
    })
    .into_response())
}

async fn find_category(id: i64) -> laravel::Result<Option<Category>> {
    db::query!("SELECT * FROM nav_categories WHERE id = {id} AND deleted_at IS NULL")
        .select_one_as()
        .await
}

fn model_not_found(model: &str, id: &str) -> Response {
    message(
        StatusCode::NOT_FOUND,
        &format!("No query results for model [App\\Models\\Nav\\{model}] {id}"),
    )
}

fn message(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "message": detail }))).into_response()
}
