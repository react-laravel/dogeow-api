use std::collections::HashSet;

use laravel::db;
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::json;

use super::{Category, Item, message, model_not_found};

#[laravel::input]
#[validate(anyone)]
struct CategoryInput {
    #[validate(required, max_length(50))]
    name: String,
    #[validate(max_length(100))]
    icon: Sometimes<Option<String>>,
    description: Sometimes<Option<String>>,
    sort_order: Option<i32>,
    is_visible: Option<bool>,
}

#[laravel::input]
#[validate(anyone)]
struct ItemInput {
    #[validate(required)]
    nav_category_id: i64,
    #[validate(required, max_length(50))]
    name: String,
    #[validate(required, max_length(255))]
    url: String,
    #[validate(max_length(100))]
    icon: Sometimes<Option<String>>,
    description: Sometimes<Option<String>>,
    sort_order: Option<i32>,
    is_visible: Option<bool>,
    is_new_window: Option<bool>,
}

#[laravel::input]
#[validate(anyone)]
struct ReorderInput {
    #[validate(required)]
    nav_category_id: i64,
    #[validate(required)]
    item_ids: Vec<i64>,
}

pub(super) fn routes(route: &mut Router) {
    route.post("/nav/categories", store_category);
    route.put("/nav/categories/{category}", update_category);
    route.patch("/nav/categories/{category}", update_category);
    route.delete("/nav/categories/{category}", delete_category);

    route.post("/nav/items", store_item);
    route.post("/nav/items/reorder", reorder_items);
    route.put("/nav/items/{item}", update_item);
    route.patch("/nav/items/{item}", update_item);
    route.delete("/nav/items/{item}", delete_item);
}

async fn store_category(Valid(input): Valid<CategoryInput>) -> laravel::Result<Response> {
    let CategoryInput {
        name,
        icon,
        description,
        sort_order,
        is_visible,
    } = input;
    let icon = icon.present().and_then(Option::as_deref);
    let description = description.present().and_then(Option::as_deref);
    // 用 PostgreSQL 的表类型把 0/1 转为对应的 boolean 或 smallint。
    let category = db::query!(
        "INSERT INTO nav_categories (name, icon, description, sort_order, is_visible, created_at, updated_at)
         VALUES ({name}, {icon}, {description}, COALESCE({sort_order}, 0),
             (jsonb_populate_record(NULL::nav_categories, jsonb_build_object('is_visible', COALESCE({is_visible}, TRUE)::int))).is_visible,
             CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
         RETURNING *"
    ).select_one_as::<Category>().await?.or_abort(500)?;

    Ok((
        StatusCode::CREATED,
        Json(json!({"message": "分类创建成功", "category": category})),
    )
        .into_response())
}

async fn update_category(
    Params(id): Params<i64>,
    Valid(input): Valid<CategoryInput>,
) -> laravel::Result<Response> {
    let CategoryInput {
        name,
        icon,
        description,
        sort_order,
        is_visible,
    } = input;
    let replace_icon = !icon.is_missing();
    let replace_description = !description.is_missing();
    let icon = icon.present().and_then(Option::as_deref);
    let description = description.present().and_then(Option::as_deref);
    let category = db::query!(
        "UPDATE nav_categories SET name = {name},
             icon = CASE WHEN {replace_icon} THEN {icon} ELSE icon END,
             description = CASE WHEN {replace_description} THEN {description} ELSE description END,
             sort_order = COALESCE({sort_order}, sort_order),
             is_visible = COALESCE((jsonb_populate_record(NULL::nav_categories, jsonb_build_object('is_visible', {is_visible}::boolean::int))).is_visible, is_visible),
             updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
         WHERE id = {id} AND deleted_at IS NULL RETURNING *"
    ).select_one_as::<Category>().await?;

    Ok(match category {
        Some(category) => {
            Json(json!({"message": "分类更新成功", "category": category})).into_response()
        }
        None => model_not_found("Category", &id.to_string()),
    })
}

async fn delete_category(Params(id): Params<i64>) -> laravel::Result<Response> {
    db::transaction(async |tx| {
        if !lock_category(tx, id).await? {
            return Ok(model_not_found("Category", &id.to_string()));
        }
        let used = db::query!(tx,
            "SELECT EXISTS (SELECT 1 FROM nav_items WHERE nav_category_id = {id} AND deleted_at IS NULL)"
        ).scalar::<bool>().await?.unwrap_or(false);
        if used {
            return Ok(message(StatusCode::UNPROCESSABLE_ENTITY, "该分类下存在导航项，无法删除"));
        }
        db::query!(tx,
            "UPDATE nav_categories SET deleted_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai',
                 updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
             WHERE id = {id}"
        ).update().await?;
        Ok(message(StatusCode::OK, "分类删除成功"))
    }).await
}

async fn store_item(Valid(input): Valid<ItemInput>) -> laravel::Result<Response> {
    save_item(None, input).await
}

async fn update_item(
    Params(id): Params<i64>,
    Valid(input): Valid<ItemInput>,
) -> laravel::Result<Response> {
    save_item(Some(id), input).await
}

async fn save_item(id: Option<i64>, input: ItemInput) -> laravel::Result<Response> {
    let ItemInput {
        nav_category_id,
        name,
        url,
        icon,
        description,
        sort_order,
        is_visible,
        is_new_window,
    } = input;
    let replace_icon = !icon.is_missing();
    let replace_description = !description.is_missing();
    let icon = icon.present().and_then(Option::as_deref);
    let description = description.present().and_then(Option::as_deref);
    db::transaction(async |tx| {
        if !lock_category(tx, nav_category_id).await? {
            return Ok(invalid_category());
        }
        if let Some(id) = id {
            let updated = db::query!(tx,
                "UPDATE nav_items SET nav_category_id = {nav_category_id}, name = {name}, url = {url},
                     icon = CASE WHEN {replace_icon} THEN {icon} ELSE icon END,
                     description = CASE WHEN {replace_description} THEN {description} ELSE description END,
                     sort_order = COALESCE({sort_order}, sort_order),
                     is_visible = COALESCE((jsonb_populate_record(NULL::nav_items, jsonb_build_object('is_visible', {is_visible}::boolean::int))).is_visible, is_visible),
                     is_new_window = COALESCE((jsonb_populate_record(NULL::nav_items, jsonb_build_object('is_new_window', {is_new_window}::boolean::int))).is_new_window, is_new_window),
                     updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
                 WHERE id = {id} AND deleted_at IS NULL RETURNING *"
            ).select_one_as::<Item>().await?;

            return Ok(match updated {
                Some(item) => Json(json!({"message": "导航项更新成功", "item": item})).into_response(),
                None => model_not_found("Item", &id.to_string()),
            });
        }
        let item = db::query!(tx,
            "INSERT INTO nav_items
                 (nav_category_id, name, url, icon, description, sort_order, is_visible, is_new_window, created_at, updated_at)
             VALUES ({nav_category_id}, {name}, {url}, {icon}, {description}, COALESCE({sort_order}, 0),
                 (jsonb_populate_record(NULL::nav_items, jsonb_build_object('is_visible', COALESCE({is_visible}, TRUE)::int))).is_visible,
                 (jsonb_populate_record(NULL::nav_items, jsonb_build_object('is_new_window', COALESCE({is_new_window}, FALSE)::int))).is_new_window,
                 CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
             RETURNING *"
        ).select_one_as::<Item>().await?.or_abort(500)?;
        Ok((StatusCode::CREATED, Json(json!({"message": "导航项创建成功", "item": item}))).into_response())
    }).await
}

async fn delete_item(Params(id): Params<i64>) -> laravel::Result<Response> {
    let updated = db::query!(
        "UPDATE nav_items SET deleted_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai',
             updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
         WHERE id = {id} AND deleted_at IS NULL"
    )
    .update()
    .await?;
    Ok(if updated == 0 {
        model_not_found("Item", &id.to_string())
    } else {
        message(StatusCode::OK, "导航项删除成功")
    })
}

pub(super) async fn record_click(Params(id): Params<i64>) -> laravel::Result<Response> {
    let clicks = db::query!(
        "UPDATE nav_items SET clicks = clicks + 1, updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
         WHERE id = {id} AND deleted_at IS NULL RETURNING clicks"
    ).scalar::<i32>().await?;
    Ok(match clicks {
        Some(clicks) => Json(json!({"message": "点击记录成功", "clicks": clicks})).into_response(),
        None => model_not_found("Item", &id.to_string()),
    })
}

async fn reorder_items(Valid(input): Valid<ReorderInput>) -> laravel::Result<Response> {
    let ReorderInput {
        nav_category_id,
        item_ids,
    } = input;
    let distinct: HashSet<_> = item_ids.iter().collect();
    if distinct.len() != item_ids.len() || item_ids.is_empty() {
        return Ok(message(
            StatusCode::UNPROCESSABLE_ENTITY,
            "导航项顺序不能为空或包含重复项",
        ));
    }
    let ordered_ids = serde_json::to_string(&item_ids)?;
    db::transaction(async |tx| {
        if !lock_category(tx, nav_category_id).await? {
            return Ok(invalid_category());
        }
        let items = db::query!(tx,
            "SELECT id FROM nav_items WHERE nav_category_id = {nav_category_id} AND deleted_at IS NULL
             AND id IN (SELECT value::bigint FROM jsonb_array_elements_text({ordered_ids}::jsonb))
             ORDER BY id FOR UPDATE"
        ).select_as::<i64>().await?;
        if items.len() != item_ids.len() {
            return Ok(message(StatusCode::UNPROCESSABLE_ENTITY, "导航项不属于该分类"));
        }
        db::query!(tx,
            "UPDATE nav_items AS item
             SET sort_order = desired.position - 1, updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
             FROM jsonb_array_elements_text({ordered_ids}::jsonb) WITH ORDINALITY AS desired(id, position)
             WHERE item.id = desired.id::bigint AND item.sort_order <> desired.position - 1"
        ).update().await?;
        Ok(message(StatusCode::OK, "排序已更新"))
    }).await
}

async fn lock_category(tx: &mut db::AnyTransaction<'_>, id: i64) -> laravel::Result<bool> {
    let found = db::query!(
        tx,
        "SELECT id FROM nav_categories WHERE id = {id} AND deleted_at IS NULL FOR UPDATE"
    )
    .scalar::<i64>()
    .await?;
    Ok(found.is_some())
}

fn invalid_category() -> Response {
    let detail = "选定的 分类 ID 无效。";
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "message": detail,
            "errors": {"nav_category_id": [detail]}
        })),
    )
        .into_response()
}
