use std::collections::HashMap;

use laravel::axum::Extension;
use laravel::db;
use laravel::prelude::*;
use laravel::time::civil::DateTime;
use laravel::validation::Sometimes;
use serde::Serialize;
use serde_json::json;

use super::{item, missing};
use crate::api::{failure, invalid, legacy_timestamp, success};
use crate::auth::Principal;

#[derive(db::FromRow, Serialize)]
pub(super) struct Category {
    pub id: i64,
    name: String,
    pub user_id: i64,
    parent_id: Option<i64>,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

#[derive(Serialize)]
struct Counted {
    #[serde(flatten)]
    category: Category,
    items_count: i64,
}

impl db::FromRow for Counted {
    fn from_row(row: &db::AnyRow) -> laravel::Result<Self> {
        Ok(Self {
            category: Category::from_row(row)?,
            items_count: row.try_get("items_count")?,
        })
    }
}

#[laravel::input]
#[validate(anyone)]
struct Input {
    #[validate(required.message("分类名称不能为空"), max_length(255).message("分类名称不能超过 255 个字符"))]
    name: String,
    parent_id: Sometimes<Option<i64>>,
}

pub(super) fn routes(route: &mut Router) {
    route.get("/things/categories", index);
    route.post("/things/categories", store);
    route.get("/things/categories/{category}", show);
    route.put("/things/categories/{category}", update);
    route.patch("/things/categories/{category}", update);
    route.delete("/things/categories/{category}", destroy);
}

async fn index(Extension(user): Extension<Principal>) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let rows = db::query!(
        "SELECT c.*, (SELECT COUNT(*) FROM thing_items item WHERE item.category_id = c.id AND item.user_id = c.user_id) AS items_count
         FROM thing_item_categories c WHERE c.user_id = {user_id}
         ORDER BY c.parent_id NULLS FIRST, c.name, c.id"
    ).select_as::<Counted>().await?;
    let by_id: HashMap<_, _> = rows
        .iter()
        .map(|row| (row.category.id, &row.category))
        .collect();
    let mut grouped = HashMap::<i64, Vec<&Counted>>::new();
    for row in &rows {
        if let Some(parent_id) = row.category.parent_id {
            grouped.entry(parent_id).or_default().push(row);
        }
    }
    #[derive(Serialize)]
    struct Entry<'a> {
        #[serde(flatten)]
        category: &'a Category,
        parent: Option<&'a Category>,
        children: &'a [&'a Counted],
        items_count: i64,
    }
    let payload = rows
        .iter()
        .map(|row| {
            let category = &row.category;
            let children = grouped
                .get(&category.id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let descendants = if category.parent_id.is_none() {
                children.iter().map(|child| child.items_count).sum()
            } else {
                0
            };
            Entry {
                category,
                parent: category.parent_id.and_then(|id| by_id.get(&id).copied()),
                children,
                items_count: row.items_count + descendants,
            }
        })
        .collect::<Vec<_>>();
    Ok(success(StatusCode::OK, "Success", payload))
}

pub(super) async fn flat(Extension(user): Extension<Principal>) -> laravel::Result<Response> {
    let id = user.user_id;
    let categories =
        db::query!("SELECT * FROM thing_item_categories WHERE user_id = {id} ORDER BY id")
            .select_as::<Category>()
            .await?;
    Ok(success(StatusCode::OK, "Success", categories))
}

async fn show(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Response> {
    let category = find(id).await?;
    if category.user_id != user.user_id {
        return Ok(failure(StatusCode::FORBIDDEN, "无权查看此分类"));
    }
    let items = item::attached(item::Attachment::Category, id, user.user_id).await?;
    #[derive(Serialize)]
    struct Detail {
        #[serde(flatten)]
        category: Category,
        items: Vec<item::BareItem>,
    }
    Ok(success(
        StatusCode::OK,
        "Success",
        Detail { category, items },
    ))
}

async fn store(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<Input>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let name = input.name;
    let parent_id = input.parent_id.present().copied().flatten();
    db::transaction(async |tx| {
        lock_owner(tx, user_id).await?;
        let parent = match validate_parent(tx, user_id, parent_id).await? {
            Ok(parent) => parent,
            Err(response) => return Ok(response),
        };
        let category = db::query!(tx,
            "INSERT INTO thing_item_categories (name, user_id, parent_id, created_at, updated_at)
             VALUES ({name}, {user_id}, {parent_id},
                     CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
             RETURNING *"
        ).select_one_as::<Category>().await?.or_abort(500)?;
        #[derive(Serialize)]
        struct Created {
            #[serde(flatten)]
            category: Category,
            parent: Option<Category>,
            children: Vec<Category>,
        }
        Ok(success(StatusCode::CREATED, "分类创建成功", Created { category, parent, children: Vec::new() }))
    }).await
}

async fn update(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    Valid(input): Valid<Input>,
) -> laravel::Result<Response> {
    let owner = find(id).await?.user_id;
    if owner != user.user_id && !user.is_admin {
        return Ok(failure(StatusCode::FORBIDDEN, "无权更新此分类"));
    }
    db::transaction(async |tx| {
        lock_owner(tx, owner).await?;
        let current = lock_category(tx, id).await?;
        let parent_id = input
            .parent_id
            .present()
            .copied()
            .unwrap_or(current.parent_id);
        if input.parent_id.present().is_some()
            && let Some(parent_id) = parent_id
        {
            if id == parent_id {
                return Ok(failure(
                    StatusCode::BAD_REQUEST,
                    "不能将分类设置为自身的父分类",
                ));
            }
            if let Err(response) = validate_parent(tx, owner, Some(parent_id)).await? {
                return Ok(response);
            }
            if current.parent_id != Some(parent_id) && has_children(tx, id).await? {
                return Ok(failure(
                    StatusCode::BAD_REQUEST,
                    "有子分类的分类不能移到其他分类下",
                ));
            }
        }
        let name = input.name;
        let category = db::query!(
            tx,
            "UPDATE thing_item_categories SET name = {name}, parent_id = {parent_id},
                updated_at = CASE WHEN name <> {name} OR parent_id IS DISTINCT FROM {parent_id}
                    THEN CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai' ELSE updated_at END
             WHERE id = {id} RETURNING *"
        )
        .select_one_as::<Category>()
        .await?
        .or_abort(500)?;
        Ok(success(StatusCode::OK, "分类更新成功", category))
    })
    .await
}

async fn destroy(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Response> {
    let owner = find(id).await?.user_id;
    if owner != user.user_id && !user.is_admin {
        return Ok(failure(StatusCode::FORBIDDEN, "无权删除此分类"));
    }
    db::transaction(async |tx| {
        lock_owner(tx, owner).await?;
        lock_category(tx, id).await?;
        let assigned = db::query!(
            tx,
            "SELECT EXISTS(SELECT 1 FROM thing_items WHERE category_id = {id})"
        )
        .scalar::<bool>()
        .await?
        .unwrap_or(false);
        if assigned {
            return Ok(failure(StatusCode::BAD_REQUEST, "无法删除已有物品的分类"));
        }
        if has_children(tx, id).await? {
            return Ok(failure(StatusCode::BAD_REQUEST, "无法删除有子分类的分类"));
        }
        db::query!(tx, "DELETE FROM thing_item_categories WHERE id = {id}")
            .delete()
            .await?;
        Ok(Json(json!({ "success": true, "message": "分类删除成功" })).into_response())
    })
    .await
}

async fn validate_parent(
    tx: &mut db::AnyTransaction<'_>,
    owner: i64,
    parent_id: Option<i64>,
) -> laravel::Result<Result<Option<Category>, Response>> {
    let Some(parent_id) = parent_id else {
        return Ok(Ok(None));
    };
    let parent = db::query!(
        tx,
        "SELECT * FROM thing_item_categories WHERE id = {parent_id} FOR SHARE"
    )
    .select_one_as::<Category>()
    .await?;
    let Some(parent) = parent else {
        return Ok(Err(invalid("parent_id", "指定的父分类不存在")));
    };
    if parent.user_id != owner {
        return Ok(Err(failure(
            StatusCode::BAD_REQUEST,
            "指定的父分类不存在或无权访问",
        )));
    }
    if parent.parent_id.is_some() {
        return Ok(Err(failure(
            StatusCode::BAD_REQUEST,
            "不能在子分类下创建分类",
        )));
    }
    Ok(Ok(Some(parent)))
}

pub(super) async fn lock_owner(
    tx: &mut db::AnyTransaction<'_>,
    user_id: i64,
) -> laravel::Result<()> {
    db::query!(tx, "SELECT id FROM users WHERE id = {user_id} FOR UPDATE")
        .scalar::<i64>()
        .await?
        .or_abort(404)?;
    Ok(())
}

async fn has_children(tx: &mut db::AnyTransaction<'_>, id: i64) -> laravel::Result<bool> {
    Ok(db::query!(
        tx,
        "SELECT EXISTS(SELECT 1 FROM thing_item_categories WHERE parent_id = {id})"
    )
    .scalar::<bool>()
    .await?
    .unwrap_or(false))
}

async fn lock_category(tx: &mut db::AnyTransaction<'_>, id: i64) -> laravel::Result<Category> {
    db::query!(
        tx,
        "SELECT * FROM thing_item_categories WHERE id = {id} FOR UPDATE"
    )
    .select_one_as()
    .await?
    .ok_or_else(|| missing("ItemCategory", id))
}

async fn find(id: i64) -> laravel::Result<Category> {
    db::query!("SELECT * FROM thing_item_categories WHERE id = {id}")
        .select_one_as()
        .await?
        .ok_or_else(|| missing("ItemCategory", id))
}
