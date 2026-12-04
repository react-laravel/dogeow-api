use laravel::axum::Extension;
use laravel::db;
use laravel::prelude::*;
use laravel::time::civil::DateTime;
use laravel::validation::Sometimes;
use serde::Serialize;

use super::{category::lock_owner, missing};
use crate::api::{invalid, legacy_timestamp};
use crate::auth::Principal;

#[derive(Serialize, db::FromRow)]
pub(super) struct Tag {
    pub id: i64,
    user_id: i64,
    name: String,
    color: String,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    deleted_at: Option<DateTime>,
}

#[derive(Serialize)]
struct Counted {
    #[serde(flatten)]
    tag: Tag,
    items_count: i64,
}

impl db::FromRow for Counted {
    fn from_row(row: &db::AnyRow) -> laravel::Result<Self> {
        Ok(Self {
            tag: Tag::from_row(row)?,
            items_count: row.try_get("items_count")?,
        })
    }
}

#[laravel::input]
#[validate(anyone)]
struct Input {
    #[validate(required, max_length(50), label = "标签名称")]
    name: String,
    #[validate(regex("^#[A-Fa-f0-9]{6}$"), label = "标签颜色")]
    color: Sometimes<String>,
}

pub(super) fn routes(route: &mut Router) {
    route.get("/things/tags", index);
    route.post("/things/tags", store);
    route.get("/things/tags/{tag}", show);
    route.put("/things/tags/{tag}", update);
    route.patch("/things/tags/{tag}", update);
    route.delete("/things/tags/{tag}", destroy);
}

async fn index(Extension(user): Extension<Principal>) -> laravel::Result<Json<Vec<Counted>>> {
    let user_id = user.user_id;
    Ok(Json(db::query!(
        "SELECT tag.*, (SELECT COUNT(*) FROM thing_item_tag pivot JOIN thing_items i ON i.id = pivot.item_id
                        WHERE pivot.thing_tag_id = tag.id AND i.user_id = tag.user_id) AS items_count
         FROM thing_tags tag WHERE tag.user_id = {user_id} AND tag.deleted_at IS NULL
         ORDER BY tag.created_at DESC, tag.id DESC"
    ).select_as().await?))
}

async fn store(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<Input>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let name = input.name;
    let color = input
        .color
        .present()
        .map(String::as_str)
        .unwrap_or("#3b82f6");
    db::transaction(async |tx| {
        // 原表没有按用户和标签名建立唯一键，同一用户的命名操作共享用户行锁。
        lock_owner(tx, user_id).await?;
        if name_taken(tx, user_id, &name, None).await? {
            return Ok(invalid("name", "标签名称已被使用。"));
        }
        let tag = db::query!(tx,
            "INSERT INTO thing_tags (user_id, name, color, created_at, updated_at)
             VALUES ({user_id}, {name}, {color},
                     CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
             RETURNING *"
        ).select_one_as::<Tag>().await?.or_abort(500)?;
        Ok((StatusCode::CREATED, Json(tag)).into_response())
    }).await
}

async fn show(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Json<Tag>> {
    let user_id = user.user_id;
    let tag = db::query!(
        "SELECT * FROM thing_tags WHERE id = {id} AND user_id = {user_id} AND deleted_at IS NULL"
    )
    .select_one_as::<Tag>()
    .await?
    .ok_or_else(|| missing("Tag", id))?;
    Ok(Json(tag))
}

async fn update(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    Valid(input): Valid<Input>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let name = input.name;
    let color = input.color.present().map(String::as_str);
    db::transaction(async |tx| {
        lock_owner(tx, user_id).await?;
        if name_taken(tx, user_id, &name, Some(id)).await? {
            return Ok(invalid("name", "标签名称已被使用。"));
        }
        let tag = db::query!(
            tx,
            "UPDATE thing_tags SET name = {name}, color = COALESCE({color}, color),
                updated_at = CASE WHEN name <> {name} OR color <> {color}
                    THEN CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai' ELSE updated_at END
             WHERE id = {id} AND user_id = {user_id} AND deleted_at IS NULL RETURNING *"
        )
        .select_one_as::<Tag>()
        .await?
        .ok_or_else(|| missing("Tag", id))?;
        Ok(Json(tag).into_response())
    })
    .await
}

async fn destroy(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<StatusCode> {
    let user_id = user.user_id;
    db::transaction(async |tx| {
        lock_owner(tx, user_id).await?;
        let updated = db::query!(
            tx,
            "UPDATE thing_tags SET deleted_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai',
                updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
             WHERE id = {id} AND user_id = {user_id} AND deleted_at IS NULL"
        )
        .update()
        .await?;
        if updated == 0 {
            return Err(missing("Tag", id));
        }
        db::query!(tx, "DELETE FROM thing_item_tag WHERE thing_tag_id = {id}")
            .delete()
            .await?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn name_taken(
    tx: &mut db::AnyTransaction<'_>,
    user_id: i64,
    name: &str,
    except: Option<i64>,
) -> laravel::Result<bool> {
    Ok(db::query!(
        tx,
        "SELECT EXISTS(SELECT 1 FROM thing_tags WHERE user_id = {user_id} AND name = {name}
                       AND ({except}::bigint IS NULL OR id <> {except}))"
    )
    .scalar::<bool>()
    .await?
    .unwrap_or(false))
}
