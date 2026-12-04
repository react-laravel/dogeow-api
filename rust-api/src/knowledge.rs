use laravel::axum::Extension;
use laravel::db;
use laravel::prelude::*;
use laravel::time::civil::DateTime;
use laravel::validation::Sometimes;
use serde::Serialize;
use serde_json::{Value, json};

use crate::api::{invalid, legacy_timestamp, message};
use crate::auth::{Principal, require_user};

#[derive(db::FromRow, Serialize)]
struct Graph {
    id: i64,
    name: String,
    description: Option<String>,
    #[db(json)]
    data: Option<Value>,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

#[laravel::input]
#[validate(anyone)]
struct Input {
    #[validate(required, max_length(100), label = "图谱名称")]
    name: String,
    #[validate(max_length(500), label = "描述")]
    description: Sometimes<Option<String>>,
    data: Sometimes<Option<Value>>,
}

impl Input {
    fn valid_data(&self) -> bool {
        self.data
            .present()
            .and_then(Option::as_ref)
            .is_none_or(|data| data.is_array() || data.is_object())
    }
}

pub fn routes(route: &mut Router) {
    route.middleware(require_user).group(|route| {
        route.get("/knowledge-graphs", index);
        route.post("/knowledge-graphs", store);
        route.get("/knowledge-graphs/{graph}", show);
        route.put("/knowledge-graphs/{graph}", update);
        route.patch("/knowledge-graphs/{graph}", update);
        route.delete("/knowledge-graphs/{graph}", destroy);
    });
}

async fn index(Extension(user): Extension<Principal>) -> laravel::Result<Json<Vec<Graph>>> {
    let id = user.user_id;
    let rows = db::query!("SELECT * FROM knowledge_graphs WHERE user_id = {id} AND deleted_at IS NULL ORDER BY updated_at DESC, id DESC")
        .select_as().await?;
    Ok(Json(rows))
}

async fn store(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<Input>,
) -> laravel::Result<Response> {
    if !input.valid_data() {
        return Ok(invalid("data", "图谱数据必须是数组或对象。"));
    }
    let user_id = user.user_id;
    let name = input.name;
    let description = input.description.present().and_then(Option::as_deref);
    let data = input
        .data
        .present()
        .and_then(Option::as_ref)
        .map(Value::to_string);
    let graph = db::query!(
        "INSERT INTO knowledge_graphs (user_id, name, description, data, created_at, updated_at)
         VALUES ({user_id}, {name}, {description}, {data}::text::json,
                 CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
         RETURNING *"
    ).select_one_as::<Graph>().await?.or_abort(500)?;
    Ok(graph_response(
        StatusCode::CREATED,
        "图谱创建成功",
        graph,
        user_id,
    ))
}

async fn show(
    Extension(user): Extension<Principal>,
    Params(graph): Params<i64>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let result = db::query!("SELECT * FROM knowledge_graphs WHERE id = {graph} AND user_id = {user_id} AND deleted_at IS NULL")
        .select_one_as::<Graph>().await?;
    match result {
        Some(result) => Ok(Json(result).into_response()),
        None => Err(missing_or_forbidden(graph).await?),
    }
}

async fn update(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    Valid(input): Valid<Input>,
) -> laravel::Result<Response> {
    if !input.valid_data() {
        return Ok(invalid("data", "图谱数据必须是数组或对象。"));
    }
    let user_id = user.user_id;
    let name = input.name;
    let replace_description = !input.description.is_missing();
    let description = input.description.present().and_then(Option::as_deref);
    let replace_data = !input.data.is_missing();
    let data = input
        .data
        .present()
        .and_then(Option::as_ref)
        .map(Value::to_string);
    let updated = db::query!(
        "UPDATE knowledge_graphs SET name = {name},
                 description = CASE WHEN {replace_description} THEN {description} ELSE description END,
                 data = CASE WHEN {replace_data} THEN {data}::text::json ELSE data::json END,
                 updated_at = CASE WHEN name <> {name}
                           OR ({replace_description} AND description IS DISTINCT FROM {description})
                           OR ({replace_data} AND data::jsonb IS DISTINCT FROM {data}::text::jsonb)
                     THEN CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai' ELSE updated_at END
         WHERE id = {id} AND user_id = {user_id} AND deleted_at IS NULL RETURNING *"
    ).select_one_as::<Graph>().await?;
    match updated {
        Some(graph) => Ok(graph_response(
            StatusCode::OK,
            "图谱更新成功",
            graph,
            user_id,
        )),
        None => Err(missing_or_forbidden(id).await?),
    }
}

async fn destroy(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let updated = db::query!(
        "UPDATE knowledge_graphs SET deleted_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai',
                 updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
         WHERE id = {id} AND user_id = {user_id} AND deleted_at IS NULL"
    )
    .update()
    .await?;
    if updated == 0 {
        return Err(missing_or_forbidden(id).await?);
    }
    Ok(message(StatusCode::OK, "图谱删除成功"))
}

async fn missing_or_forbidden(id: i64) -> laravel::Result<laravel::Error> {
    let exists = db::query!(
        "SELECT EXISTS (SELECT 1 FROM knowledge_graphs WHERE id = {id} AND deleted_at IS NULL)"
    )
    .scalar::<bool>()
    .await?
    .unwrap_or(false);
    Ok(if exists {
        laravel::abort_with(403, "无权访问此图谱")
    } else {
        laravel::abort_with(
            404,
            format!("No query results for model [App\\Models\\KnowledgeGraph] {id}"),
        )
    })
}

fn graph_response(status: StatusCode, message: &str, graph: Graph, user_id: i64) -> Response {
    #[derive(Serialize)]
    struct WithOwner {
        #[serde(flatten)]
        graph: Graph,
        user_id: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        deleted_at: Option<()>,
    }
    let full = WithOwner {
        graph,
        user_id,
        deleted_at: (status == StatusCode::OK).then_some(()),
    };
    (status, Json(json!({ "message": message, "graph": full }))).into_response()
}
