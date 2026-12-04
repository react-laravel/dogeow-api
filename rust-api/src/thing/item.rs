use std::{collections::HashMap, path::Path};

use laravel::axum::Extension;
use laravel::cache;
use laravel::db::{self, sqlx::AssertSqlSafe};
use laravel::prelude::*;
use laravel::time::civil::{Date, DateTime};
use serde::{Serialize, Serializer};
use serde_json::{Value, json};

use super::{category, location, missing, tag};
use crate::api::{LegacyFlag, failure, legacy_timestamp, success};
use crate::auth::{Principal, User};

// NUMERIC 在旧库和新库都以固定两位小数的字符串返回给客户端。
pub(super) const ITEM_FIELDS: &str = "i.id, i.user_id, i.name, i.description, i.quantity, i.status,
    i.purchase_date, i.expiry_date, i.purchase_price::numeric(10,2)::text AS purchase_price,
    i.category_id, i.area_id, i.room_id, i.spot_id, i.is_public, i.created_at, i.updated_at";

#[derive(db::FromRow, Serialize)]
pub(super) struct Item {
    pub id: i64,
    pub user_id: i64,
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
    pub is_public: LegacyFlag,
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
    let item = find(id).await?;
    if !item.visible_to(user.user_id) {
        return Ok(failure(StatusCode::FORBIDDEN, "无权查看此物品"));
    }
    let data = hydrate(vec![item], true).await?.pop().or_abort(500)?;
    Ok(success(StatusCode::OK, "Success", data))
}

pub(super) async fn find(id: i64) -> laravel::Result<Item> {
    db::default_connection()?
        .query(AssertSqlSafe(format!(
            "SELECT {ITEM_FIELDS} FROM thing_items i WHERE i.id = $1"
        )))
        .bind(id)
        .select_one_as::<Item>()
        .await?
        .ok_or_else(|| missing("Item", id))
}

impl Item {
    pub(super) fn visible_to(&self, user_id: i64) -> bool {
        self.user_id == user_id || self.is_public.value()
    }
}

pub(super) async fn hydrate(items: Vec<Item>, include_user: bool) -> laravel::Result<Vec<Value>> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let ids = serde_json::to_string(&items.iter().map(|item| item.id).collect::<Vec<_>>())?;
    let owner_ids =
        serde_json::to_string(&items.iter().map(|item| item.user_id).collect::<Vec<_>>())?;
    let category_ids = serde_json::to_string(
        &items
            .iter()
            .filter_map(|item| item.category_id)
            .collect::<Vec<_>>(),
    )?;
    let spots =
        location::nested_spots(items.iter().filter_map(|item| item.spot_id).collect()).await?;
    let users = if include_user {
        db::query!(
            "SELECT * FROM users WHERE id IN
             (SELECT value::bigint FROM jsonb_array_elements_text({owner_ids}::jsonb))"
        )
        .select_as::<User>()
        .await?
        .into_iter()
        .map(|user| (user.id, user))
        .collect::<HashMap<_, _>>()
    } else {
        HashMap::new()
    };
    let categories = if category_ids != "[]" {
        db::query!(
            "SELECT * FROM thing_item_categories WHERE id IN
             (SELECT value::bigint FROM jsonb_array_elements_text({category_ids}::jsonb))"
        )
        .select_as::<category::Category>()
        .await?
        .into_iter()
        .map(|category| (category.id, category))
        .collect::<HashMap<_, _>>()
    } else {
        HashMap::new()
    };
    let tags: Vec<RelatedTag> = db::query!(
        "SELECT tag.*, pivot.item_id AS pivot_item, pivot.thing_tag_id AS pivot_tag,
                  pivot.created_at AS pivot_created, pivot.updated_at AS pivot_updated
         FROM thing_item_tag pivot JOIN thing_tags tag ON tag.id = pivot.thing_tag_id
         JOIN thing_items i ON i.id = pivot.item_id AND i.user_id = tag.user_id
         WHERE tag.deleted_at IS NULL AND pivot.item_id IN
           (SELECT value::bigint FROM jsonb_array_elements_text({ids}::jsonb))
         ORDER BY pivot.id"
    )
    .select_as()
    .await?;
    let images: Vec<Image> = db::query!(
        "SELECT * FROM thing_item_images WHERE item_id IN
           (SELECT value::bigint FROM jsonb_array_elements_text({ids}::jsonb)) ORDER BY sort_order, id"
    ).select_as().await?;
    let mut tags_by_item = HashMap::<i64, Vec<RelatedTag>>::new();
    for tag in tags {
        tags_by_item.entry(tag.pivot.item_id).or_default().push(tag);
    }
    let images_by_item = load_images(images).await?;
    Ok(items
        .into_iter()
        .map(|item| {
            let images = images_by_item
                .get(&item.id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let tags = tags_by_item
                .get(&item.id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let primary = images.iter().find(|row| row.image.is_primary.value());
            let thumbnail = primary
                .and_then(|row| row.thumbnail_url.as_deref())
                .or_else(|| images.first().and_then(|row| row.thumbnail_url.as_deref()));
            let mut data = json!(item);
            data["thumbnail_url"] = json!(thumbnail);
            if include_user {
                data["user"] = json!(users.get(&item.user_id));
            }
            data["category"] = json!(
                item.category_id
                    .and_then(|id| categories.get(&id))
                    .filter(|category| category.user_id == item.user_id)
            );
            data["spot"] = json!(item.spot_id.and_then(|id| spots.get(&(id, item.user_id))));
            data["tags"] = json!(tags);
            data["primary_image"] = json!(primary);
            data["images"] = json!(images);
            data
        })
        .collect())
}

async fn load_images(images: Vec<Image>) -> laravel::Result<HashMap<i64, Vec<ImagePayload>>> {
    let mut grouped = HashMap::<i64, Vec<ImagePayload>>::new();
    if images.is_empty() {
        return Ok(grouped);
    }
    let sources = cache::many::<String>(
        images
            .iter()
            .map(|image| format!("rmbg_item_source:{}", image.id)),
    )
    .await?;
    #[derive(serde::Deserialize)]
    struct Processing {
        status: String,
    }
    let labels = if sources.iter().any(Option::is_some) {
        cache::many::<Processing>(
            sources
                .iter()
                .flatten()
                .map(|source| format!("rmbg_status:{source}")),
        )
        .await?
    } else {
        Vec::new()
    };
    let mut labels = labels.into_iter();
    for (image, source) in images.into_iter().zip(sources) {
        let label = source
            .and_then(|_| labels.next().flatten())
            .map(|job| job.status);
        grouped
            .entry(image.item_id)
            .or_default()
            .push(image_payload(image, label));
    }
    Ok(grouped)
}

fn image_payload(image: Image, rmbg_status: Option<String>) -> ImagePayload {
    let url = (!image.path.is_empty()).then(|| storage_url(&image.path));
    let thumbnail = thumb_path(&image.path);
    let thumbnail_url = thumbnail.as_deref().map(storage_url);
    let thumbnail_path = thumbnail.map(|path| format!("/storage/{path}"));
    ImagePayload {
        image,
        url,
        thumbnail_url,
        thumbnail_path,
        rmbg_status,
    }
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
