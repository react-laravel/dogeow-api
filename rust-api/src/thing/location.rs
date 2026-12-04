use std::collections::HashMap;

use laravel::axum::{Extension, extract::Query};
use laravel::db::{self, sqlx::AssertSqlSafe};
use laravel::prelude::*;
use laravel::time::civil::DateTime;
use laravel::validation::Sometimes;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{item, missing};
use crate::api::{invalid, legacy_timestamp, success};
use crate::auth::Principal;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Area,
    Room,
    Spot,
}

#[derive(db::FromRow)]
struct Place {
    id: i64,
    user_id: i64,
    name: String,
    parent_id: Option<i64>,
    is_default: Option<bool>,
    created_at: Option<DateTime>,
    updated_at: Option<DateTime>,
    children_count: Option<i64>,
    items_count: Option<i64>,
}

#[derive(Deserialize, Default)]
struct Filter {
    area_id: Option<i64>,
    room_id: Option<i64>,
}

#[laravel::input]
#[validate(anyone)]
struct Input {
    #[validate(required.message("名称不能为空"), max_length(255).message("名称不能超过 255 个字符"))]
    name: Sometimes<String>,
    area_id: Sometimes<i64>,
    room_id: Sometimes<i64>,
}

impl Level {
    fn model(self) -> &'static str {
        match self {
            Self::Area => "Area",
            Self::Room => "Room",
            Self::Spot => "Spot",
        }
    }

    fn names(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Area => ("area", "areas", "区域"),
            Self::Room => ("room", "rooms", "房间"),
            Self::Spot => ("spot", "spots", "具体位置"),
        }
    }

    fn table(self) -> &'static str {
        match self {
            Self::Area => "thing_areas",
            Self::Room => "thing_rooms",
            Self::Spot => "thing_spots",
        }
    }

    fn parent(self) -> Option<(Self, &'static str)> {
        match self {
            Self::Area => None,
            Self::Room => Some((Self::Area, "area_id")),
            Self::Spot => Some((Self::Room, "room_id")),
        }
    }

    fn child(self) -> Option<(Self, &'static str)> {
        match self {
            Self::Area => Some((Self::Room, "area_id")),
            Self::Room => Some((Self::Spot, "room_id")),
            Self::Spot => None,
        }
    }

    fn filters(self, filter: Filter) -> Option<i64> {
        match self {
            Self::Area => None,
            Self::Room => filter.area_id,
            Self::Spot => filter.room_id,
        }
    }

    fn requested_parent(self, input: &Input) -> Option<i64> {
        match self {
            Self::Area => None,
            Self::Room => input.area_id.present().copied(),
            Self::Spot => input.room_id.present().copied(),
        }
    }

    fn projection(self, counts: bool) -> String {
        let parent = self
            .parent()
            .map(|(_, key)| format!("p.{key}"))
            .unwrap_or("NULL::bigint".into());
        let default = if self == Self::Area {
            "p.is_default::int = 1"
        } else {
            "NULL::boolean"
        };
        let (child_count, items_count) = if counts {
            let child = self.child().map(|(kind, key)| format!("(SELECT COUNT(*) FROM {} c WHERE c.{key} = p.id AND c.user_id = p.user_id)", kind.table()))
                .unwrap_or_else(|| "NULL::bigint".into());
            let (field, aggregate) = match self {
                Self::Area => ("area_id", "COALESCE(SUM(item.quantity), 0)"),
                Self::Room => ("room_id", "COALESCE(SUM(item.quantity), 0)"),
                Self::Spot => ("spot_id", "COUNT(*)"),
            };
            (
                child,
                format!(
                    "(SELECT {aggregate} FROM thing_items item WHERE item.{field} = p.id AND item.user_id = p.user_id)"
                ),
            )
        } else {
            ("NULL::bigint".into(), "NULL::bigint".into())
        };
        format!(
            "p.id, p.name, p.user_id, p.created_at, p.updated_at,
            {parent} AS parent_id, {default} AS is_default,
            {child_count} AS children_count, {items_count} AS items_count"
        )
    }
}

#[derive(serde::Serialize)]
struct Dates {
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

impl Place {
    fn payload(&self, level: Level, count: bool) -> Value {
        let mut payload = json!(Dates {
            created_at: self.created_at,
            updated_at: self.updated_at
        });
        payload["id"] = json!(self.id);
        payload["name"] = json!(self.name);
        payload["user_id"] = json!(self.user_id);
        if let Some((_, parent_key)) = level.parent() {
            payload[parent_key] = json!(self.parent_id);
        } else {
            payload["is_default"] = json!(self.is_default.unwrap_or(false));
        }
        if count {
            let key = match level {
                Level::Area => "rooms_count",
                Level::Room => "spots_count",
                Level::Spot => "items_count",
            };
            payload[key] = json!(
                if level == Level::Spot {
                    self.items_count
                } else {
                    self.children_count
                }
                .unwrap_or(0)
            );
        }
        payload
    }
}

pub(super) fn routes(route: &mut Router) {
    route.get("/locations/tree", tree);
    route.get("/areas/{area}/rooms", area_rooms);
    route.post("/areas/{area}/set-default", set_default);
    route.get("/rooms/{room}/spots", room_spots);

    for level in [Level::Area, Level::Room, Level::Spot] {
        let (name, plural, _) = level.names();
        let list = format!("/{plural}");
        let entity = format!("/{plural}/{{{name}}}");
        route.get(
            &list,
            move |Extension(user): Extension<Principal>, Query(filter): Query<Filter>| async move {
                list_places(
                    level,
                    user.user_id,
                    level.filters(filter),
                    true,
                    &format!("{} retrieved successfully", title_case(plural)),
                )
                .await
            },
        );
        route.post(
            &list,
            move |Extension(user): Extension<Principal>, Valid(input): Valid<Input>| async move {
                store(level, user, input).await
            },
        );
        route.get(
            &entity,
            move |Extension(user): Extension<Principal>, Params(id): Params<i64>| async move {
                show(level, user, id).await
            },
        );
        route.put(
            &entity,
            move |Extension(user): Extension<Principal>,
                  Params(id): Params<i64>,
                  Valid(input): Valid<Input>| async move {
                update(level, user, id, input).await
            },
        );
        route.patch(
            &entity,
            move |Extension(user): Extension<Principal>,
                  Params(id): Params<i64>,
                  Valid(input): Valid<Input>| async move {
                update(level, user, id, input).await
            },
        );
        route.delete(
            &entity,
            move |Extension(user): Extension<Principal>, Params(id): Params<i64>| async move {
                destroy(level, user, id).await
            },
        );
    }
}

async fn places(level: Level, user_id: i64, parent: Option<i64>) -> laravel::Result<Vec<Place>> {
    let columns = level.projection(true);
    let table = level.table();
    let mut sql = format!("SELECT {columns} FROM {table} p WHERE p.user_id = $1");
    if let Some((_, key)) = level.parent() {
        sql.push_str(&format!(" AND ($2::bigint IS NULL OR p.{key} = $2)"));
    }
    sql.push_str(" ORDER BY p.id");
    let conn = db::default_connection()?;
    let query = conn.query(AssertSqlSafe(sql)).bind(user_id);
    match level.parent() {
        Some(_) => query.bind(parent).select_as().await,
        None => query.select_as().await,
    }
}

async fn find(level: Level, id: i64) -> laravel::Result<Place> {
    lookup(level, id)
        .await?
        .ok_or_else(|| missing(level.model(), id))
}

async fn lookup(level: Level, id: i64) -> laravel::Result<Option<Place>> {
    let sql = format!(
        "SELECT {} FROM {} p WHERE p.id = $1",
        level.projection(false),
        level.table()
    );
    db::default_connection()?
        .query(AssertSqlSafe(sql))
        .bind(id)
        .select_one_as()
        .await
}

pub(super) async fn nested_spots(ids: Vec<i64>) -> laravel::Result<HashMap<(i64, i64), Value>> {
    let spots = lookup_batch(Level::Spot, ids).await?;
    let rooms = lookup_batch(
        Level::Room,
        spots.iter().filter_map(|spot| spot.parent_id).collect(),
    )
    .await?;
    let areas = lookup_batch(
        Level::Area,
        rooms.iter().filter_map(|room| room.parent_id).collect(),
    )
    .await?;
    let parents = Parents::new(&areas, &rooms);
    Ok(spots
        .iter()
        .map(|spot| {
            (
                (spot.id, spot.user_id),
                parents.enrich(Level::Spot, spot, false),
            )
        })
        .collect())
}

async fn lookup_batch(level: Level, ids: Vec<i64>) -> laravel::Result<Vec<Place>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {} FROM {} p WHERE p.id IN (SELECT value::bigint FROM jsonb_array_elements_text($1::jsonb))",
        level.projection(false),
        level.table()
    );
    db::default_connection()?
        .query(AssertSqlSafe(sql))
        .bind(serde_json::to_string(&ids)?)
        .select_as()
        .await
}

async fn lock(
    tx: &mut db::AnyTransaction<'_>,
    level: Level,
    id: i64,
    exclusive: bool,
) -> laravel::Result<Option<Place>> {
    let mode = if exclusive { "UPDATE" } else { "SHARE" };
    let sql = format!(
        "SELECT {} FROM {} p WHERE p.id = $1 FOR {mode}",
        level.projection(false),
        level.table()
    );
    tx.query(AssertSqlSafe(sql)).bind(id).select_one_as().await
}

fn has_access(place: &Place, user: Principal, admin_write: bool) -> bool {
    place.user_id == user.user_id || (admin_write && user.is_admin)
}

async fn store(level: Level, user: Principal, input: Input) -> laravel::Result<Response> {
    let Some(name) = input.name.present() else {
        return Ok(invalid("name", "名称不能为空"));
    };
    let user_id = user.user_id;
    let (key, _, label) = level.names();
    let table = level.table();
    db::transaction(async |tx| {
        let mut columns = String::from("name, user_id");
        let mut values = String::from("$1, $2");
        let mut parent_value = None;
        if let Some((parent, field)) = level.parent() {
            let Some(id) = level.requested_parent(&input) else {
                return Ok(invalid(field, &format!("{} ID 不能为空", parent.names().2)));
            };
            let Some(record) = lock(tx, parent, id, false).await? else {
                return Ok(invalid(field, &format!("所选{}不存在", parent.names().2)));
            };
            if !has_access(&record, user, true) {
                return Ok(error(StatusCode::FORBIDDEN, &format!("无权在此{}创建{label}", parent.names().2)));
            }
            columns.push_str(&format!(", {field}"));
            values.push_str(", $3");
            parent_value = Some(id);
        }
        let sql = format!("INSERT INTO {table} AS p ({columns}, created_at, updated_at)
            VALUES ({values}, CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
            RETURNING {}", level.projection(false));
        let query = tx.query(AssertSqlSafe(sql)).bind(name.as_str()).bind(user_id);
        let record = match parent_value {
            Some(id) => query.bind(id).select_one_as::<Place>().await?,
            None => query.select_one_as::<Place>().await?,
        }.or_abort(500)?;
        Ok(success(StatusCode::CREATED, &format!("{label}创建成功"), json!({key: record.payload(level, false)})))
    }).await
}

async fn update(level: Level, user: Principal, id: i64, input: Input) -> laravel::Result<Response> {
    let (key, _, label) = level.names();
    let table = level.table();
    let target = level.requested_parent(&input);
    db::transaction(async |tx| {
        let mut new_parent = None;
        if let Some((parent, field)) = level.parent() && let Some(target) = target {
            let Some(record) = lock(tx, parent, target, false).await? else {
                return Ok(invalid(field, &format!("所选{}不存在", parent.names().2)));
            };
            new_parent = Some(record);
        }
        let current = lock(tx, level, id, true).await?.ok_or_else(|| missing(level.model(), id))?;
        if !has_access(&current, user, true) {
            return Ok(error(StatusCode::FORBIDDEN, &format!("无权更新此{label}")));
        }
        if let Some(ref record) = new_parent && record.user_id != user.user_id {
            let parent_label = level.parent().map(|(parent, _)| parent.names().2).unwrap_or("");
            return Ok(error(StatusCode::FORBIDDEN, &format!("无权将{label}移动到此{parent_label}")));
        }

        let name = input.name.present().map(String::as_str).unwrap_or(&current.name);
        let moved = target.is_some() && target != current.parent_id;
        if name == current.name && !moved {
            return Ok(success(StatusCode::OK, &format!("{label}更新成功"), json!({key: current.payload(level, false)})));
        }
        let set_parent = level.parent().map(|(_, field)| format!(", {field} = COALESCE($3, {field})")).unwrap_or_default();
        let sql = format!("UPDATE {table} p SET name = $1, updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'{set_parent}
            WHERE p.id = $2 RETURNING {}", level.projection(false));
        let query = tx.query(AssertSqlSafe(sql)).bind(name).bind(id);
        let updated = match level.parent() {
            Some(_) => query.bind(target).select_one_as::<Place>().await?,
            None => query.select_one_as::<Place>().await?,
        }.or_abort(500)?;
        if moved && let Some(parent) = new_parent && parent.user_id == current.user_id {
            sync_item_ancestors(tx, level, &updated, parent).await?;
        }
        Ok(success(StatusCode::OK, &format!("{label}更新成功"), json!({key: updated.payload(level, false)})))
    }).await
}

async fn sync_item_ancestors(
    tx: &mut db::AnyTransaction<'_>,
    level: Level,
    place: &Place,
    parent: Place,
) -> laravel::Result<()> {
    let user_id = place.user_id;
    let id = place.id;
    match level {
        Level::Room => {
            let area = parent.id;
            db::query!(tx,
                "UPDATE thing_items SET area_id = {area}, room_id = {id} WHERE user_id = {user_id}
                 AND ((room_id = {id} AND spot_id IS NULL)
                  OR spot_id IN (SELECT id FROM thing_spots WHERE room_id = {id} AND user_id = {user_id}))"
            ).update().await?;
        }
        Level::Spot => {
            let room = parent.id;
            let area = parent.parent_id;
            db::query!(tx,
                "UPDATE thing_items SET area_id = {area}, room_id = {room} WHERE spot_id = {id} AND user_id = {user_id}"
            ).update().await?;
        }
        Level::Area => {}
    }
    Ok(())
}

async fn destroy(level: Level, user: Principal, id: i64) -> laravel::Result<Response> {
    let label = level.names().2;
    db::transaction(async |tx| {
        let record = lock(tx, level, id, true)
            .await?
            .ok_or_else(|| missing(level.model(), id))?;
        if !has_access(&record, user, true) {
            return Ok(error(StatusCode::FORBIDDEN, &format!("无权删除此{label}")));
        }
        if let Some((child, field)) = level.child() {
            let sql = format!(
                "SELECT EXISTS(SELECT 1 FROM {} WHERE {field} = $1)",
                child.table()
            );
            if tx
                .query(AssertSqlSafe(sql))
                .bind(id)
                .scalar::<bool>()
                .await?
                .unwrap_or(false)
            {
                return Ok(error(
                    StatusCode::BAD_REQUEST,
                    &format!("无法删除已有{}的{label}", child.names().2),
                ));
            }
        }
        let field = match level {
            Level::Area => "area_id",
            Level::Room => "room_id",
            Level::Spot => "spot_id",
        };
        let sql = format!("SELECT EXISTS(SELECT 1 FROM thing_items WHERE {field} = $1)");
        if tx
            .query(AssertSqlSafe(sql))
            .bind(id)
            .scalar::<bool>()
            .await?
            .unwrap_or(false)
        {
            return Ok(error(
                StatusCode::BAD_REQUEST,
                &format!("无法删除已有物品的{label}"),
            ));
        }
        let table = level.table();
        tx.query(AssertSqlSafe(format!("DELETE FROM {table} WHERE id = $1")))
            .bind(id)
            .delete()
            .await?;
        Ok(Json(json!({ "success": true, "message": format!("{label}删除成功") })).into_response())
    })
    .await
}

async fn set_default(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Response> {
    let area = find(Level::Area, id).await?;
    if !has_access(&area, user, true) {
        return Ok(error(StatusCode::FORBIDDEN, "无权设置此区域为默认"));
    }
    let user_id = area.user_id;
    db::transaction(async |tx| {
        db::query!(tx, "SELECT id FROM users WHERE id = {user_id} FOR UPDATE")
            .scalar::<i64>().await?.or_abort(404)?;
        let current = lock(tx, Level::Area, id, true).await?.ok_or_else(|| missing("Area", id))?;
        db::query!(tx,
            "UPDATE thing_areas SET is_default =
               (jsonb_populate_record(NULL::thing_areas, jsonb_build_object('is_default', 0))).is_default,
                updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
             WHERE user_id = {user_id} AND id <> {id} AND is_default::int <> 0"
        ).update().await?;
        let area = if current.is_default == Some(true) { current } else {
            db::query!(tx,
                "UPDATE thing_areas SET is_default =
                   (jsonb_populate_record(NULL::thing_areas, jsonb_build_object('is_default', 1))).is_default,
                    updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
                 WHERE id = {id} RETURNING id, name, user_id, created_at, updated_at, TRUE AS is_default,
                    NULL::bigint AS parent_id, NULL::bigint AS items_count, NULL::bigint AS children_count"
            ).select_one_as::<Place>().await?.or_abort(500)?
        };
        Ok(success(StatusCode::OK, "默认区域设置成功", json!({ "area": area.payload(Level::Area, false) })))
    }).await
}

async fn show(level: Level, user: Principal, id: i64) -> laravel::Result<Response> {
    let record = find(level, id).await?;
    if !has_access(&record, user, false) {
        return Ok(error(
            StatusCode::FORBIDDEN,
            &format!("无权查看此{}", level.names().2),
        ));
    }
    let mut area_rows = Vec::new();
    let mut room_rows = Vec::new();
    if level != Level::Area {
        area_rows = places(Level::Area, user.user_id, None).await?;
    }
    if level == Level::Spot {
        room_rows = places(Level::Room, user.user_id, None).await?;
    }
    let parents = Parents::new(&area_rows, &room_rows);
    let mut payload = parents.enrich(level, &record, false);
    match level {
        Level::Spot => {
            payload["items"] =
                json!(item::attached(item::Attachment::Spot, id, user.user_id).await?);
        }
        _ => {
            if let Some((child, _)) = level.child() {
                let records = places(child, user.user_id, Some(id)).await?;
                payload[child.names().1] = json!(
                    records
                        .iter()
                        .map(|row| row.payload(child, false))
                        .collect::<Vec<_>>()
                );
            }
        }
    }
    let key = level.names().0;
    Ok(success(
        StatusCode::OK,
        &format!("{} retrieved successfully", level.model()),
        json!({ key: payload }),
    ))
}

async fn area_rooms(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Response> {
    let area = find(Level::Area, id).await?;
    if !has_access(&area, user, false) {
        return Ok(error(StatusCode::FORBIDDEN, "无权查看此区域的房间"));
    }
    list_places(
        Level::Room,
        user.user_id,
        Some(id),
        true,
        "Area rooms retrieved successfully",
    )
    .await
}

async fn room_spots(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Response> {
    let room = find(Level::Room, id).await?;
    if !has_access(&room, user, false) {
        return Ok(error(StatusCode::FORBIDDEN, "无权查看此房间的位置"));
    }
    list_places(
        Level::Spot,
        user.user_id,
        Some(id),
        false,
        "Room spots retrieved successfully",
    )
    .await
}

async fn list_places(
    level: Level,
    user_id: i64,
    parent: Option<i64>,
    count: bool,
    detail: &str,
) -> laravel::Result<Response> {
    let records = places(level, user_id, parent).await?;
    let areas = if level == Level::Area || records.is_empty() {
        Vec::new()
    } else {
        places(Level::Area, user_id, None).await?
    };
    let rooms = if level == Level::Spot && !records.is_empty() {
        places(Level::Room, user_id, None).await?
    } else {
        Vec::new()
    };
    let ancestors = Parents::new(&areas, &rooms);
    let payload: Vec<_> = records
        .iter()
        .map(|record| ancestors.enrich(level, record, count))
        .collect();
    let key = level.names().1;
    Ok(success(StatusCode::OK, detail, json!({ key: payload })))
}

struct Parents<'a> {
    areas: HashMap<i64, &'a Place>,
    rooms: HashMap<i64, &'a Place>,
}

impl<'a> Parents<'a> {
    fn new(areas: &'a [Place], rooms: &'a [Place]) -> Self {
        Self {
            areas: areas.iter().map(|area| (area.id, area)).collect(),
            rooms: rooms.iter().map(|room| (room.id, room)).collect(),
        }
    }

    fn enrich(&self, level: Level, record: &Place, count: bool) -> Value {
        let mut payload = record.payload(level, count);
        match level {
            Level::Area => {}
            Level::Room => {
                let area = record
                    .parent_id
                    .and_then(|id| self.areas.get(&id))
                    .filter(|area| area.user_id == record.user_id);
                payload["area"] = area.map_or(Value::Null, |area| area.payload(Level::Area, false));
            }
            Level::Spot => {
                let room = record
                    .parent_id
                    .and_then(|id| self.rooms.get(&id))
                    .filter(|room| room.user_id == record.user_id);
                payload["room"] =
                    room.map_or(Value::Null, |room| self.enrich(Level::Room, room, false));
            }
        }
        payload
    }
}

async fn tree(Extension(user): Extension<Principal>) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let areas = places(Level::Area, user_id, None).await?;
    let rooms = places(Level::Room, user_id, None).await?;
    let spots = places(Level::Spot, user_id, None).await?;
    let parents = Parents::new(&areas, &rooms);
    let mut spots_by_room = HashMap::<_, Vec<_>>::new();
    for spot in &spots {
        spots_by_room
            .entry(spot.parent_id)
            .or_default()
            .push(tree_node(Level::Spot, spot));
    }
    let mut rooms_by_area = HashMap::<_, Vec<_>>::new();
    for room in &rooms {
        let mut node = tree_node(Level::Room, room);
        node["children"] = json!(spots_by_room.remove(&Some(room.id)).unwrap_or_default());
        rooms_by_area.entry(room.parent_id).or_default().push(node);
    }
    let tree: Vec<_> = areas
        .iter()
        .map(|area| {
            let mut node = tree_node(Level::Area, area);
            node["children"] = json!(rooms_by_area.remove(&Some(area.id)).unwrap_or_default());
            node
        })
        .collect();
    Ok(success(
        StatusCode::OK,
        "Location tree retrieved successfully",
        json!({
            "tree": tree,
            "areas": areas.iter().map(|area| parents.enrich(Level::Area, area, true)).collect::<Vec<_>>(),
            "rooms": rooms.iter().map(|room| parents.enrich(Level::Room, room, true)).collect::<Vec<_>>(),
            "spots": spots.iter().map(|spot| parents.enrich(Level::Spot, spot, true)).collect::<Vec<_>>(),
        }),
    ))
}

fn tree_node(level: Level, record: &Place) -> Value {
    let kind = level.names().0;
    let mut node = json!({
        "id": format!("{kind}_{}", record.id), "name": record.name, "type": kind,
        "original_id": record.id, "items_count": record.items_count.unwrap_or(0),
    });
    if let Some(parent) = record.parent_id {
        node["parent_id"] = json!(parent);
    }
    node
}

fn title_case(input: &str) -> String {
    let mut chars = input.chars();
    chars.next().map_or_else(String::new, |first| {
        format!("{}{}", first.to_ascii_uppercase(), chars.as_str())
    })
}

fn error(status: StatusCode, detail: &str) -> Response {
    (
        status,
        Json(json!({ "success": false, "message": detail, "errors": [] })),
    )
        .into_response()
}
