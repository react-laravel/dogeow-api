use std::collections::HashMap;

use laravel::axum::Extension;
use laravel::db::{self, sqlx::AssertSqlSafe};
use laravel::prelude::*;
use laravel::time::civil::DateTime;
use serde::Serialize;
use serde_json::{Value, json};

use super::{
    item::{ITEM_FIELDS, Item, find, hydrate},
    missing,
};
use crate::api::{LegacyFlag, failure, invalid, legacy_timestamp, success};
use crate::auth::Principal;

#[laravel::input]
#[validate(anyone)]
struct RelationInput {
    #[validate(required.message("关联物品不能为空"))]
    related_item_id: i64,
    #[validate(required.message("关联类型不能为空"), one_of("accessory", "replacement", "related", "bundle", "parent", "child"))]
    relation_type: String,
    #[validate(max_length(500).message("关联描述不能超过 500 个字符"))]
    description: Option<String>,
}

#[laravel::input]
#[validate(anyone)]
struct Batch {
    #[validate(required.message("关联列表不能为空"), min_items(1).message("至少需要提供一个关联"))]
    relations: Vec<RelationInput>,
}

#[derive(db::FromRow)]
struct Access {
    id: i64,
    user_id: i64,
    is_public: LegacyFlag,
}

impl Access {
    fn visible_to(&self, user_id: i64) -> bool {
        self.user_id == user_id || self.is_public.value()
    }

    fn can_edit(&self, user: Principal) -> bool {
        self.user_id == user.user_id || user.is_admin
    }
}

#[derive(Serialize)]
struct Pivot {
    item_id: i64,
    related_item_id: i64,
    relation_type: String,
    description: Option<String>,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

struct Joined(Item, Pivot);

impl db::FromRow for Joined {
    fn from_row(row: &db::AnyRow) -> laravel::Result<Self> {
        Ok(Self(
            Item::from_row(row)?,
            Pivot {
                item_id: row.try_get("pivot_item")?,
                related_item_id: row.try_get("pivot_related")?,
                relation_type: row.try_get("pivot_type")?,
                description: row.try_get("pivot_description")?,
                created_at: row.try_get("pivot_created")?,
                updated_at: row.try_get("pivot_updated")?,
            },
        ))
    }
}

pub(super) fn routes(route: &mut Router) {
    route.get("/things/items/{item}/relations", index);
    route.post("/things/items/{item}/relations", add);
    route.post("/things/items/{item}/relations/batch", add_batch);
    route.delete("/things/items/{item}/relations/{relatedItemId}", remove);
}

async fn index(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Response> {
    if !find(id).await?.visible_to(user.user_id) {
        return Ok(failure(StatusCode::FORBIDDEN, "无权查看此物品"));
    }
    let outgoing = edges(id, user.user_id, false).await?;
    let incoming = edges(id, user.user_id, true).await?;
    let split = outgoing.len();
    let mut data = with_pivots(outgoing.into_iter().chain(incoming).collect()).await?;
    let incoming = data.split_off(split);
    Ok(success(
        StatusCode::OK,
        "Success",
        json!({ "related_items": data, "relating_items": incoming }),
    ))
}

async fn add(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    Valid(input): Valid<RelationInput>,
) -> laravel::Result<Response> {
    let status = db::transaction(async |tx| {
        let ids = [id, input.related_item_id];
        let rows = lock_items(tx, &ids).await?;
        let source = rows.get(&id).ok_or_else(|| missing("Item", id))?;
        let Some(peer) = rows.get(&input.related_item_id) else {
            return Ok(Err(invalid("related_item_id", "关联物品不存在")));
        };
        if !source.can_edit(user) {
            return Ok(Err(failure(StatusCode::FORBIDDEN, "无权修改此物品")));
        }
        if id == peer.id {
            return Ok(Err(failure(StatusCode::BAD_REQUEST, "不能关联自己")));
        }
        if !peer.visible_to(user.user_id) {
            return Ok(Err(failure(StatusCode::FORBIDDEN, "无权访问关联的物品")));
        }
        if !attach(tx, id, &input).await? {
            return Ok(Err(failure(StatusCode::BAD_REQUEST, "该关联已存在")));
        }
        Ok(Ok(()))
    })
    .await?;
    if let Err(response) = status {
        return Ok(response);
    }
    let relations = with_pivots(edges(id, user.user_id, false).await?).await?;
    Ok(success(
        StatusCode::CREATED,
        "关联添加成功",
        json!({ "relations": relations }),
    ))
}

async fn add_batch(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    Valid(input): Valid<Batch>,
) -> laravel::Result<Response> {
    let result = db::transaction(async |tx| {
        let ids = std::iter::once(id)
            .chain(
                input
                    .relations
                    .iter()
                    .map(|relation| relation.related_item_id),
            )
            .collect::<Vec<_>>();
        let rows = lock_items(tx, &ids).await?;
        let item = rows.get(&id).ok_or_else(|| missing("Item", id))?;
        if !item.can_edit(user) {
            return Ok(Err(failure(StatusCode::FORBIDDEN, "无权修改此物品")));
        }
        for (position, relation) in input.relations.iter().enumerate() {
            if !rows.contains_key(&relation.related_item_id) {
                return Ok(Err(invalid(
                    &format!("relations.{position}.related_item_id"),
                    "关联物品不存在",
                )));
            }
        }
        let mut count = 0;
        let mut errors = Vec::new();
        for input in &input.relations {
            let related_id = input.related_item_id;
            let peer = &rows[&related_id];
            let error = if id == related_id {
                Some("不能关联自己")
            } else if !peer.visible_to(user.user_id) {
                Some("无权访问关联的物品")
            } else if !attach(tx, id, input).await? {
                Some("该关联已存在")
            } else {
                None
            };
            if let Some(error) = error {
                errors.push(json!({ "related_item_id": related_id, "error": error }));
            } else {
                count += 1;
            }
        }
        Ok(Ok((count, errors)))
    })
    .await?;
    let (count, errors) = match result {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let relations = with_pivots(edges(id, user.user_id, false).await?).await?;
    Ok(success(
        StatusCode::OK,
        &format!("成功添加 {count} 个关联"),
        json!({
            "success_count": count, "errors": errors, "relations": relations,
        }),
    ))
}

async fn remove(
    Extension(user): Extension<Principal>,
    Params((id, related)): Params<(i64, i64)>,
) -> laravel::Result<Response> {
    let removed = db::transaction(async |tx| {
        let rows = lock_items(tx, &[id]).await?;
        let source = rows.get(&id).ok_or_else(|| missing("Item", id))?;
        if !source.can_edit(user) {
            return Ok(false);
        }
        db::query!(
            tx,
            "DELETE FROM thing_item_relations WHERE item_id = {id} AND related_item_id = {related}"
        )
        .delete()
        .await?;
        Ok(true)
    })
    .await?;
    if !removed {
        return Ok(failure(StatusCode::FORBIDDEN, "无权修改此物品"));
    }
    let relations = with_pivots(edges(id, user.user_id, false).await?).await?;
    Ok(success(
        StatusCode::OK,
        "关联删除成功",
        json!({ "relations": relations }),
    ))
}

async fn lock_items(
    tx: &mut db::AnyTransaction<'_>,
    ids: &[i64],
) -> laravel::Result<HashMap<i64, Access>> {
    let ids = serde_json::to_string(ids)?;
    // 固定物品锁顺序，让两个反向排序的批次不会在关联唯一键上互相等待。
    let rows = db::query!(tx,
        "SELECT id, user_id, is_public FROM thing_items WHERE id IN
           (SELECT value::bigint FROM jsonb_array_elements_text({ids}::jsonb)) ORDER BY id FOR NO KEY UPDATE"
    ).select_as::<Access>().await?;
    Ok(rows.into_iter().map(|item| (item.id, item)).collect())
}

async fn attach(
    tx: &mut db::AnyTransaction<'_>,
    source: i64,
    input: &RelationInput,
) -> laravel::Result<bool> {
    let target = input.related_item_id;
    let kind = &input.relation_type;
    let description = input.description.as_deref();
    let inserted = db::query!(tx,
        "INSERT INTO thing_item_relations (item_id, related_item_id, relation_type, description, created_at, updated_at)
         VALUES ({source}, {target}, {kind}, {description},
                 CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
         ON CONFLICT (item_id, related_item_id, relation_type) DO NOTHING"
    ).statement().await?;
    Ok(inserted.rows_affected() != 0)
}

async fn edges(id: i64, user_id: i64, incoming: bool) -> laravel::Result<Vec<Joined>> {
    let (link, other) = if incoming {
        ("related_item_id", "item_id")
    } else {
        ("item_id", "related_item_id")
    };
    let sql = format!(
        "SELECT {ITEM_FIELDS}, r.item_id AS pivot_item, r.related_item_id AS pivot_related,
                 r.relation_type AS pivot_type, r.description AS pivot_description,
                 r.created_at AS pivot_created, r.updated_at AS pivot_updated
         FROM thing_item_relations r JOIN thing_items i ON i.id = r.{other}
         WHERE r.{link} = $1 AND (i.is_public::int = 1 OR i.user_id = $2) ORDER BY r.id"
    );
    db::default_connection()?
        .query(AssertSqlSafe(sql))
        .bind(id)
        .bind(user_id)
        .select_as()
        .await
}

async fn with_pivots(rows: Vec<Joined>) -> laravel::Result<Vec<Value>> {
    let (items, pivots): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .map(|Joined(item, pivot)| (item, pivot))
        .unzip();
    Ok(hydrate(items, true)
        .await?
        .into_iter()
        .zip(pivots)
        .map(|(mut item, pivot)| {
            item["pivot"] = json!(pivot);
            item
        })
        .collect())
}
