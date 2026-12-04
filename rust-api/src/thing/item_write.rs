use std::collections::HashSet;

use laravel::axum::Extension;
use laravel::db::{self, sqlx::AssertSqlSafe};
use laravel::http::{UploadedFile, middleware::LimitUploads};
use laravel::numeric::Decimal;
use laravel::prelude::*;
use laravel::time::civil::Date;
use laravel::validation::Sometimes;

use super::{
    category::lock_owner,
    image_write::{self, Edits},
    item::{find, hydrate},
    missing,
};
use crate::api::{failure, invalid, success};
use crate::auth::Principal;
use crate::media::Files;

#[laravel::input]
#[validate(anyone)]
struct Input {
    #[validate(required.message("物品名称不能为空"), max_length(255).message("物品名称不能超过 255 个字符"))]
    name: String,
    description: Sometimes<Option<String>>,
    #[validate(min_value(1))]
    quantity: Option<i32>,
    #[validate(one_of("active", "inactive", "expired"))]
    status: Option<String>,
    expiry_date: Sometimes<Option<Date>>,
    purchase_date: Sometimes<Option<Date>>,
    #[validate(min_value(0))]
    purchase_price: Sometimes<Option<Decimal>>,
    category_id: Sometimes<Option<i64>>,
    area_id: Sometimes<Option<i64>>,
    room_id: Sometimes<Option<i64>>,
    spot_id: Sometimes<Option<i64>>,
    is_public: Option<bool>,
    #[validate(each(image, mimes("jpg", "jpeg", "png", "gif"), max_kilobytes(2048)))]
    images: Option<Vec<UploadedFile>>,
    image_paths: Option<Vec<String>>,
    tags: Sometimes<Option<Vec<i64>>>,
    tag_ids: Sometimes<Option<Vec<i64>>>,
    image_ids: Option<Vec<i64>>,
    image_order: Option<Vec<i64>>,
    primary_image_id: Option<i64>,
    delete_images: Option<Vec<i64>>,
}

impl Input {
    fn image_edits(&self) -> Edits<'_> {
        Edits {
            uploads: self.image_paths.as_deref(),
            keep: self.image_ids.as_deref(),
            order: self.image_order.as_deref(),
            primary: self.primary_image_id,
            delete: self.delete_images.as_deref(),
        }
    }
}

pub(super) fn routes(route: &mut Router) {
    route
        .post("/things/items", store)
        .middleware(LimitUploads::megabytes(44));
    route
        .put("/things/items/{item}", update)
        .middleware(LimitUploads::megabytes(44));
    route
        .patch("/things/items/{item}", update)
        .middleware(LimitUploads::megabytes(44));
    route.delete("/things/items/{item}", destroy);
}

async fn store(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<Input>,
) -> laravel::Result<Response> {
    save(user, user.user_id, None, input).await
}

async fn update(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    Valid(input): Valid<Input>,
) -> laravel::Result<Response> {
    let existing = find(id).await?;
    if existing.user_id != user.user_id && !user.is_admin {
        return Ok(failure(StatusCode::FORBIDDEN, "无权更新此物品"));
    }
    save(user, existing.user_id, Some(id), input).await
}

async fn save(
    user: Principal,
    owner: i64,
    item_id: Option<i64>,
    mut input: Input,
) -> laravel::Result<Response> {
    let uploads = input.images.take().unwrap_or_default();
    let direct = image_write::prepare_direct(uploads).await?;
    let mut files = Files::default();
    let saved = db::transaction(async |tx| {
        // 去背景 worker 使用上传者行锁，管理员代编辑时两端都要按同一顺序加锁。
        let actor = user.user_id;
        lock_owner(tx, owner.min(actor)).await?;
        if actor != owner {
            lock_owner(tx, owner.max(actor)).await?;
        }
        if let Some(field) = invalid_reference(tx, owner, &input).await? {
            return Ok(Err(invalid(
                &field,
                "所选记录不存在或不属于此物品的拥有者。",
            )));
        }
        let edits = input.image_edits();
        if let Some(id) = item_id {
            db::query!(
                tx,
                "SELECT id FROM thing_items WHERE id = {id} AND user_id = {owner} FOR UPDATE"
            )
            .scalar::<i64>()
            .await?
            .ok_or_else(|| missing("Item", id))?;
        }
        if let Some(field) = image_write::validate_edits(tx, item_id, user.user_id, &edits).await? {
            return Ok(Err(invalid(&field, "所选图片不存在或不属于此物品。")));
        }
        let id = save_row(tx, owner, item_id, &input).await?;
        let links = image_write::apply(tx, &mut files, id, user.user_id, direct, edits).await?;
        if let Some(tags) = input.tags.present().or_else(|| input.tag_ids.present()) {
            sync_tags(tx, id, tags.as_deref().unwrap_or_default()).await?;
        }
        image_write::persist_links(links).await?;
        Ok(Ok(id))
    })
    .await?;
    let id = match saved {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    files.commit();
    crate::note::enqueue_index().await?;
    let data = hydrate(vec![find(id).await?], true)
        .await?
        .pop()
        .or_abort(500)?;
    let (status, text) = if item_id.is_some() {
        (StatusCode::OK, "物品更新成功")
    } else {
        (StatusCode::CREATED, "物品创建成功")
    };
    Ok(success(status, text, data))
}

async fn save_row(
    tx: &mut db::AnyTransaction<'_>,
    owner: i64,
    item_id: Option<i64>,
    input: &Input,
) -> laravel::Result<i64> {
    let name = input.name.as_str();
    let description = input.description.present().and_then(Option::as_deref);
    let quantity = input.quantity;
    let status = input.status.as_deref();
    let expiry = input.expiry_date.present().copied().flatten();
    let purchase = input.purchase_date.present().copied().flatten();
    let price = input.purchase_price.present().and_then(Option::as_ref);
    let category = input.category_id.present().copied().flatten();
    let area = input.area_id.present().copied().flatten();
    let room = input.room_id.present().copied().flatten();
    let spot = input.spot_id.present().copied().flatten();
    let public = input.is_public.map(i32::from);

    if let Some(id) = item_id {
        let change_description = input.description.present().is_some();
        let change_expiry = input.expiry_date.present().is_some();
        let change_purchase = input.purchase_date.present().is_some();
        let change_price = input.purchase_price.present().is_some();
        let change_category = input.category_id.present().is_some();
        let change_area = input.area_id.present().is_some();
        let change_room = input.room_id.present().is_some();
        let change_spot = input.spot_id.present().is_some();
        db::query!(tx,
            "UPDATE thing_items SET name = {name},
                description = CASE WHEN {change_description} THEN {description} ELSE description END,
                quantity = COALESCE({quantity}, quantity), status = COALESCE({status}, status),
                expiry_date = CASE WHEN {change_expiry} THEN {expiry} ELSE expiry_date END,
                purchase_date = CASE WHEN {change_purchase} THEN {purchase} ELSE purchase_date END,
                purchase_price = CASE WHEN {change_price} THEN {price} ELSE purchase_price END,
                category_id = CASE WHEN {change_category} THEN {category} ELSE category_id END,
                area_id = CASE WHEN {change_area} THEN {area} ELSE area_id END,
                room_id = CASE WHEN {change_room} THEN {room} ELSE room_id END,
                spot_id = CASE WHEN {change_spot} THEN {spot} ELSE spot_id END,
                is_public = COALESCE((jsonb_populate_record(NULL::thing_items, jsonb_build_object('is_public', {public}::int))).is_public, is_public),
                updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
             WHERE id = {id} AND user_id = {owner} RETURNING id"
        ).scalar::<i64>().await?.or_abort(404)
    } else {
        db::query!(tx,
            "INSERT INTO thing_items (user_id, name, description, quantity, status, expiry_date,
                    purchase_date, purchase_price, category_id, area_id, room_id, spot_id, is_public, created_at, updated_at)
             VALUES ({owner}, {name}, {description}, COALESCE({quantity}, 1), COALESCE({status}, 'active'), {expiry},
                    {purchase}, {price}, {category}, {area}, {room}, {spot},
                    (jsonb_populate_record(NULL::thing_items, jsonb_build_object('is_public', COALESCE({public}, 0)::int))).is_public,
                    CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
             RETURNING id"
        ).scalar::<i64>().await?.or_abort(500)
    }
}

async fn invalid_reference(
    tx: &mut db::AnyTransaction<'_>,
    owner: i64,
    input: &Input,
) -> laravel::Result<Option<String>> {
    // 锁父级位置时沿用位置管理的祖先顺序，再验证分类和标签。
    for (field, table, value) in [
        ("area_id", "thing_areas", &input.area_id),
        ("room_id", "thing_rooms", &input.room_id),
        ("spot_id", "thing_spots", &input.spot_id),
        ("category_id", "thing_item_categories", &input.category_id),
    ] {
        if let Some(id) = value.present().copied().flatten() {
            let sql = format!("SELECT id FROM {table} WHERE id = $1 AND user_id = $2 FOR SHARE");
            if tx
                .query(AssertSqlSafe(sql))
                .bind(id)
                .bind(owner)
                .scalar::<i64>()
                .await?
                .is_none()
            {
                return Ok(Some(field.to_owned()));
            }
        }
    }
    for (field, tags) in [("tags", &input.tags), ("tag_ids", &input.tag_ids)] {
        if let Some(Some(tags)) = tags.present() {
            let ids = serde_json::to_string(tags)?;
            let valid = db::query!(tx, "SELECT id FROM thing_tags WHERE user_id = {owner} AND deleted_at IS NULL
                AND id IN (SELECT value::bigint FROM jsonb_array_elements_text({ids}::jsonb)) ORDER BY id")
                .select_as::<i64>().await?.into_iter().collect::<HashSet<_>>();
            if let Some(index) = tags.iter().position(|id| !valid.contains(id)) {
                return Ok(Some(format!("{field}.{index}")));
            }
        }
    }
    Ok(None)
}

async fn sync_tags(tx: &mut db::AnyTransaction<'_>, id: i64, tags: &[i64]) -> laravel::Result<()> {
    let tags = serde_json::to_string(tags)?;
    db::query!(
        tx,
        "DELETE FROM thing_item_tag WHERE item_id = {id} AND thing_tag_id NOT IN
           (SELECT value::bigint FROM jsonb_array_elements_text({tags}::jsonb))"
    )
    .delete()
    .await?;
    db::query!(tx,
        "INSERT INTO thing_item_tag (item_id, thing_tag_id, created_at, updated_at)
         SELECT {id}, value::bigint, CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
         FROM jsonb_array_elements_text({tags}::jsonb)
         ON CONFLICT (item_id, thing_tag_id) DO NOTHING"
    ).statement().await?;
    Ok(())
}

async fn destroy(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Response> {
    let item = find(id).await?;
    if item.user_id != user.user_id && !user.is_admin {
        return Ok(failure(StatusCode::FORBIDDEN, "无权删除此物品"));
    }
    let mut files = Files::default();
    db::transaction(async |tx| {
        lock_owner(tx, item.user_id).await?;
        db::query!(tx, "SELECT id FROM thing_items WHERE id = {id} FOR UPDATE")
            .scalar::<i64>()
            .await?
            .ok_or_else(|| missing("Item", id))?;
        remove_item(tx, &mut files, id).await
    })
    .await?;
    files.commit();
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub(crate) async fn purge_owned(
    tx: &mut db::AnyTransaction<'_>,
    files: &mut Files,
    owner: i64,
) -> laravel::Result<()> {
    let items = db::query!(
        tx,
        "SELECT id FROM thing_items WHERE user_id = {owner} ORDER BY id FOR UPDATE"
    )
    .select_as::<i64>()
    .await?;
    for id in items {
        remove_item(tx, files, id).await?;
    }
    Ok(())
}

async fn remove_item(
    tx: &mut db::AnyTransaction<'_>,
    files: &mut Files,
    id: i64,
) -> laravel::Result<()> {
    image_write::remove_all(tx, files, id).await?;
    db::query!(tx, "DELETE FROM thing_item_tag WHERE item_id = {id}")
        .delete()
        .await?;
    db::query!(
        tx,
        "DELETE FROM thing_item_relations WHERE item_id = {id} OR related_item_id = {id}"
    )
    .delete()
    .await?;
    db::query!(tx, "DELETE FROM thing_items WHERE id = {id}")
        .delete()
        .await?;
    Ok(())
}
