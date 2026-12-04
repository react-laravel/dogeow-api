use laravel::axum::{Extension, extract::Query};
use laravel::broadcast::Channels;
use laravel::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::auth::{Principal, authenticate_token, find_user, require_user};

pub fn routes(route: &mut Router) {
    let mut channels = Channels::default();
    for pattern in [
        "App.Models.User.{user}",
        "user.{user}",
        "user.{user}.notifications",
        "user.{user}.uploads",
    ] {
        channels.private(pattern, owns_channel);
    }
    route.options("/broadcasting/auth", async || Json(json!([])));
    route
        .post("/broadcasting/auth", channels)
        .middleware(require_user);
    route
        .get("/websocket-test", websocket_test)
        .middleware(require_user);
}

async fn owns_channel(
    Params(user): Params<i64>,
    Extension(principal): Extension<Principal>,
) -> bool {
    user == principal.user_id
}

#[derive(Deserialize)]
struct TestQuery {
    token: Option<String>,
}

async fn websocket_test(
    Query(query): Query<TestQuery>,
    request: Request,
) -> laravel::Result<Response> {
    let Some(token) = query
        .token
        .as_deref()
        .filter(|token| !token.is_empty())
        .or_else(|| request.bearer_token())
    else {
        return Ok(unauthorized("未授权：缺少 token"));
    };
    let Some(principal) = authenticate_token(token).await? else {
        return Ok(unauthorized("未授权：Token 无效"));
    };
    let Some(user) = find_user(principal.user_id).await? else {
        return Ok(unauthorized("未授权：Token 无效"));
    };
    Ok(Json(json!({
        "message": "WebSocket authentication successful",
        "user": { "id": user.id, "name": user.name, "email": user.email },
    }))
    .into_response())
}

fn unauthorized(error: &str) -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({ "error": error }))).into_response()
}
