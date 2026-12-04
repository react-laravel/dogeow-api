use laravel::axum::Extension;
use laravel::db;
use laravel::prelude::*;
use laravel::time::civil::DateTime;
use laravel::validation::Sometimes;
use serde::Serialize;

use super::{FullNote, missing};
use crate::api::{invalid, legacy_timestamp};
use crate::auth::Principal;

#[derive(db::FromRow, Serialize)]
pub(super) struct Category {
    pub id: i64,
    user_id: i64,
    name: String,
    description: Option<String>,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    deleted_at: Option<DateTime>,
}

#[derive(db::FromRow, Serialize)]
pub(super) struct Tag {
    id: i64,
    user_id: i64,
    pub name: String,
    color: String,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    deleted_at: Option<DateTime>,
}

#[laravel::input]
#[validate(anyone)]
struct CategoryInput {
    #[validate(required, max_length(50), label = "分类名称")]
    name: String,
    #[validate(max_length(200), label = "分类描述")]
    description: Sometimes<Option<String>>,
}

#[laravel::input]
#[validate(anyone)]
struct TagInput {
    #[validate(required, max_length(50), label = "标签名称")]
    name: String,
    #[validate(regex("^#[A-Fa-f0-9]{6}$"), label = "标签颜色")]
    color: Sometimes<String>,
}

pub(super) fn routes(route: &mut Router) {
    route.get("/notes/categories", categories);
    route.post("/notes/categories", create_category);
    route.get("/notes/categories/{category}", show_category);
    route.put("/notes/categories/{category}", update_category);
    route.patch("/notes/categories/{category}", update_category);
    route.delete("/notes/categories/{category}", delete_category);
    route.get("/notes/tags", tags);
    route.post("/notes/tags", create_tag);
    route.get("/notes/tags/{tag}", show_tag);
    route.put("/notes/tags/{tag}", update_tag);
    route.patch("/notes/tags/{tag}", update_tag);
    route.delete("/notes/tags/{tag}", delete_tag);
}

async fn categories(Extension(user): Extension<Principal>) -> laravel::Result<Json<Vec<Category>>> {
    let id = user.user_id;
    let rows = db::query!("SELECT * FROM note_categories WHERE user_id = {id} AND deleted_at IS NULL ORDER BY name, id")
        .select_as().await?;
    Ok(Json(rows))
}

async fn create_category(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<CategoryInput>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let description = input.description.present().and_then(Option::as_deref);
    let name = input.name;
    let category = db::query!(
        "INSERT INTO note_categories (user_id, name, description, created_at, updated_at)
         VALUES ({user_id}, {name}, {description},
            CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
         ON CONFLICT (user_id, name) DO NOTHING RETURNING *"
    ).select_one_as::<Category>().await?;
    Ok(match category {
        Some(category) => (StatusCode::CREATED, Json(category)).into_response(),
        None => invalid("name", "分类名称已被使用。"),
    })
}

async fn show_category(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let category = db::query!("SELECT * FROM note_categories WHERE id = {id} AND user_id = {user_id} AND deleted_at IS NULL")
        .select_one_as::<Category>().await?.ok_or_else(|| missing("NoteCategory", id))?;
    let notes = db::query!(
        "SELECT * FROM notes WHERE note_category_id = {id} AND deleted_at IS NULL
         AND (user_id = {user_id} OR is_wiki::int = 1) ORDER BY id"
    )
    .select_as::<FullNote>()
    .await?;
    #[derive(Serialize)]
    struct WithNotes {
        #[serde(flatten)]
        category: Category,
        notes: Vec<FullNote>,
    }
    Ok(Json(WithNotes { category, notes }).into_response())
}

async fn update_category(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    Valid(input): Valid<CategoryInput>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let replace = !input.description.is_missing();
    let description = input.description.present().and_then(Option::as_deref);
    let name = input.name;
    let result = db::query!(
        "UPDATE note_categories SET name = {name},
                 description = CASE WHEN {replace} THEN {description} ELSE description END,
                 updated_at = CASE WHEN name <> {name} OR ({replace} AND description IS DISTINCT FROM {description})
                      THEN CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai' ELSE updated_at END
         WHERE id = {id} AND user_id = {user_id} AND deleted_at IS NULL RETURNING *"
    ).select_one_as::<Category>().await;
    update_result(result, "NoteCategory", id, "分类名称已被使用。")
}

async fn delete_category(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<StatusCode> {
    let user_id = user.user_id;
    db::transaction(async |tx| {
        let removed = db::query!(tx,
            "UPDATE note_categories SET deleted_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai',
                    updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
             WHERE id = {id} AND user_id = {user_id} AND deleted_at IS NULL"
        )
        .update()
        .await?;
        if removed == 0 {
            return Err(missing("NoteCategory", id));
        }
        db::query!(
            tx,
            "UPDATE notes SET note_category_id = NULL WHERE note_category_id = {id}"
        )
        .update()
        .await?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

pub(super) async fn owns_category(
    tx: &mut db::AnyTransaction<'_>,
    user_id: i64,
    category_id: i64,
) -> laravel::Result<bool> {
    // 先锁分类，再写笔记。删除分类使用相同的顺序。
    Ok(db::query!(tx,
        "SELECT id FROM note_categories WHERE id = {category_id} AND user_id = {user_id} AND deleted_at IS NULL FOR SHARE"
    ).scalar::<i64>().await?.is_some())
}

async fn tags(Extension(user): Extension<Principal>) -> laravel::Result<Json<Vec<Tag>>> {
    let user_id = user.user_id;
    Ok(Json(db::query!(
        "SELECT * FROM note_tags WHERE user_id = {user_id} AND deleted_at IS NULL ORDER BY created_at DESC, id DESC"
    ).select_as().await?))
}

async fn create_tag(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<TagInput>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let name = input.name;
    let color = input
        .color
        .present()
        .map(String::as_str)
        .unwrap_or("#3b82f6");
    let created = db::query!(
        "INSERT INTO note_tags (user_id, name, color, created_at, updated_at)
         VALUES ({user_id}, {name}, {color},
            CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
         ON CONFLICT (user_id, name) DO NOTHING RETURNING *"
    ).select_one_as::<Tag>().await?;
    Ok(match created {
        Some(tag) => (StatusCode::CREATED, Json(tag)).into_response(),
        None => invalid("name", "标签名称已被使用。"),
    })
}

async fn show_tag(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Json<Tag>> {
    let user_id = user.user_id;
    let tag = db::query!(
        "SELECT * FROM note_tags WHERE id = {id} AND user_id = {user_id} AND deleted_at IS NULL"
    )
    .select_one_as::<Tag>()
    .await?
    .ok_or_else(|| missing("NoteTag", id))?;
    Ok(Json(tag))
}

async fn update_tag(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    Valid(input): Valid<TagInput>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let name = input.name;
    let color = input.color.present().map(String::as_str);
    let result = db::query!(
        "UPDATE note_tags SET name = {name}, color = COALESCE({color}, color),
                 updated_at = CASE WHEN name <> {name} OR color <> {color}
                      THEN CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai' ELSE updated_at END
         WHERE id = {id} AND user_id = {user_id} AND deleted_at IS NULL RETURNING *"
    )
    .select_one_as::<Tag>()
    .await;
    update_result(result, "NoteTag", id, "标签名称已被使用。")
}

async fn delete_tag(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<StatusCode> {
    let user_id = user.user_id;
    db::transaction(async |tx| {
        let removed = db::query!(
            tx,
            "UPDATE note_tags SET deleted_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai',
                    updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
             WHERE id = {id} AND user_id = {user_id} AND deleted_at IS NULL"
        )
        .update()
        .await?;
        if removed == 0 {
            return Err(missing("NoteTag", id));
        }
        db::query!(tx, "DELETE FROM note_note_tag WHERE note_tag_id = {id}")
            .delete()
            .await?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

fn update_result<T: Serialize>(
    result: laravel::Result<Option<T>>,
    model: &str,
    id: i64,
    duplicate: &str,
) -> laravel::Result<Response> {
    match result {
        Ok(Some(value)) => Ok(Json(value).into_response()),
        Ok(None) => Err(missing(model, id)),
        Err(ref error) if db::is_unique_violation(error) => Ok(invalid("name", duplicate)),
        Err(error) => Err(error),
    }
}
