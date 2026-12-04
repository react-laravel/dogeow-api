use std::path::Path;

use laravel::axum::Extension;
use laravel::cache;
use laravel::db::{self, sqlx::AssertSqlSafe};
use laravel::prelude::*;
use laravel::time::civil::{Date, DateTime};
use serde::{Serialize, Serializer};
use serde_json::json;

use super::{category, location, missing, tag};
use crate::api::{LegacyFlag, failure, legacy_timestamp, success};
use crate::auth::{Principal, find_user};

// NUMERIC 在旧库和新库都以固定两位小数的字符串返回给客户端。
const ITEM_FIELDS: &str = "i.id, i.user_id, i.name, i.description, i.quantity, i.status,
    i.purchase_date, i.expiry_date, i.purchase_price::numeric(10,2)::text AS purchase_price,
    i.category_id, i.area_id, i.room_id, i.spot_id, i.is_public, i.created_at, i.updated_at";

#[derive(db::FromRow, Serialize)]
struct Item {
    id: i64,
    user_id: i64,
    name: String,
    description: Option<String>,
    quantity: i64,
    status: String,
    #[serde(serialize_with = "legacy_date")]
    purchase_date: Option<Date>,
    #[serde(serialize_with = "legacy_date")]
    expiry_date: Option<Date>,
    purchase_price: Option<String>,
    category_id: Option<i64>,
    area_id: Option<i64>,
    room_id: Option<i64>,
    spot_id: Option<i64>,
    is_public: LegacyFlag,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

#[derive(Serialize)]
pub(super) struct BareItem {
    #[serde(flatten)]
    item: Item,
    thumbnail_url: Option<String>,
}

#[derive(db::FromRow, Serialize)]
struct Image {
    id: i64,
    item_id: i64,
    path: String,
    is_primary: LegacyFlag,
    sort_order: i64,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

#[derive(Serialize)]
struct ImagePayload {
    #[serde(flatten)]
    image: Image,
    url: Option<String>,
    thumbnail_url: Option<String>,
    thumbnail_path: Option<String>,
    rmbg_status: Option<String>,
}

#[derive(Serialize)]
struct TagPivot {
    item_id: i64,
    thing_tag_id: i64,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

#[derive(Serialize)]
struct RelatedTag {
    #[serde(flatten)]
    tag: tag::Tag,
    pivot: TagPivot,
}

impl db::FromRow for RelatedTag {
    fn from_row(row: &db::AnyRow) -> laravel::Result<Self> {
        Ok(Self {
            tag: tag::Tag::from_row(row)?,
            pivot: TagPivot {
                item_id: row.try_get("pivot_item")?,
                thing_tag_id: row.try_get("pivot_tag")?,
                created_at: row.try_get("pivot_created")?,
                updated_at: row.try_get("pivot_updated")?,
            },
        })
    }
}

#[derive(Clone, Copy)]
pub(super) enum Attachment {
    Category,
    Spot,
}

pub(super) fn routes(route: &mut Router) {
    route.get("/things/items/categories", category::flat);
    route.get("/things/items/{item}", show);
}

pub(super) async fn attached(
    field: Attachment,
    id: i64,
    owner: i64,
) -> laravel::Result<Vec<BareItem>> {
    let key = match field {
        Attachment::Category => "category_id",
        Attachment::Spot => "spot_id",
    };
    let sql = format!(
        "SELECT {ITEM_FIELDS},
               (SELECT image.path FROM thing_item_images image WHERE image.item_id = i.id
                ORDER BY image.is_primary::int DESC, image.sort_order, image.id LIMIT 1) AS thumbnail_source
         FROM thing_items i WHERE i.{key} = $1 AND i.user_id = $2 ORDER BY i.id"
    );
    struct WithPath(Item, Option<String>);
    impl db::FromRow for WithPath {
        fn from_row(row: &db::AnyRow) -> laravel::Result<Self> {
            Ok(Self(Item::from_row(row)?, row.try_get("thumbnail_source")?))
        }
    }
    let rows = db::default_connection()?
        .query(AssertSqlSafe(sql))
        .bind(id)
        .bind(owner)
        .select_as::<WithPath>()
        .await?;
    Ok(rows
        .into_iter()
        .map(|WithPath(item, path)| BareItem {
            item,
            thumbnail_url: path
                .as_deref()
                .and_then(thumb_path)
                .map(|path| storage_url(&path)),
        })
        .collect())
}

async fn show(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Response> {
    let Some(item) = db::default_connection()?
        .query(AssertSqlSafe(format!(
            "SELECT {ITEM_FIELDS} FROM thing_items i WHERE i.id = $1"
        )))
        .bind(id)
        .select_one_as::<Item>()
        .await?
    else {
        return Err(missing("Item", id));
    };
    if item.user_id != user.user_id && !item.is_public.value() {
        return Ok(failure(StatusCode::FORBIDDEN, "无权查看此物品"));
    }
    let owner_id = item.user_id;
    let owner = find_user(owner_id).await?;
    let category = if let Some(category_id) = item.category_id {
        db::query!(
            "SELECT * FROM thing_item_categories WHERE id = {category_id} AND user_id = {owner_id}"
        )
        .select_one_as::<category::Category>()
        .await?
    } else {
        None
    };
    let spot = if let Some(spot_id) = item.spot_id {
        location::nested_spot(spot_id, owner_id).await?
    } else {
        None
    };
    let tags = db::query!(
        "SELECT tag.*, pivot.item_id AS pivot_item, pivot.thing_tag_id AS pivot_tag,
                  pivot.created_at AS pivot_created, pivot.updated_at AS pivot_updated
         FROM thing_item_tag pivot JOIN thing_tags tag ON tag.id = pivot.thing_tag_id
         WHERE pivot.item_id = {id} AND tag.deleted_at IS NULL AND tag.user_id = {owner_id}
         ORDER BY pivot.id"
    )
    .select_as::<RelatedTag>()
    .await?;
    let rows =
        db::query!("SELECT * FROM thing_item_images WHERE item_id = {id} ORDER BY sort_order, id")
            .select_as::<Image>()
            .await?;
    let mut images = Vec::with_capacity(rows.len());
    for image in rows {
        images.push(image_payload(image).await?);
    }
    let primary_image = images.iter().find(|image| image.image.is_primary.value());
    let thumbnail_url = primary_image
        .and_then(|image| image.thumbnail_url.as_deref())
        .or_else(|| {
            images
                .first()
                .and_then(|image| image.thumbnail_url.as_deref())
        });

    let mut data = json!(item);
    data["thumbnail_url"] = json!(thumbnail_url);
    data["user"] = json!(owner);
    data["category"] = json!(category);
    data["spot"] = json!(spot);
    data["tags"] = json!(tags);
    data["primary_image"] = json!(primary_image);
    data["images"] = json!(images);
    Ok(success(StatusCode::OK, "Success", data))
}

async fn image_payload(image: Image) -> laravel::Result<ImagePayload> {
    let url = (!image.path.is_empty()).then(|| storage_url(&image.path));
    let thumbnail = thumb_path(&image.path);
    let thumbnail_url = thumbnail.as_deref().map(storage_url);
    let thumbnail_path = thumbnail.map(|path| format!("/storage/{path}"));
    let source: Option<String> = cache::get(&format!("rmbg_item_source:{}", image.id)).await?;
    #[derive(serde::Deserialize)]
    struct Processing {
        status: String,
    }
    let rmbg_status = if let Some(source) = source {
        cache::get::<Processing>(&format!("rmbg_status:{source}"))
            .await?
            .map(|job| job.status)
    } else {
        None
    };
    Ok(ImagePayload {
        image,
        url,
        thumbnail_url,
        thumbnail_path,
        rmbg_status,
    })
}

fn storage_url(path: &str) -> String {
    let config = laravel::config();
    format!(
        "{}/storage/{}",
        config.app.url.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

fn thumb_path(path: &str) -> Option<String> {
    let path = Path::new(path);
    let parent = path.parent()?.to_str()?.trim_end_matches('/');
    let file = path.file_stem()?.to_str()?;
    let extension = path
        .extension()
        .and_then(|part| part.to_str())
        .unwrap_or_default();
    let parent = if parent.is_empty() { "." } else { parent };
    Some(format!("{parent}/{file}-thumb.{extension}"))
}

fn legacy_date<S: Serializer>(value: &Option<Date>, serializer: S) -> Result<S::Ok, S::Error> {
    legacy_timestamp(&value.map(|date| date.at(0, 0, 0, 0)), serializer)
}
