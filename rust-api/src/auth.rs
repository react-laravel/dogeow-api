use laravel::db;
use laravel::http::middleware::Throttle;
use laravel::http::{HeaderMap, Next, header};
use laravel::prelude::*;
use sha2::{Digest, Sha256};

use crate::api::message;

mod account;
mod browser;
mod github;
mod one_time;
mod sso;

pub(crate) use account::{User, find_user};
pub use browser::{api_middleware, web_routes};

pub(crate) const USER_TYPE: &str = r"App\Models\User";
const SESSION_USER: &str = "auth.user_id";

#[derive(Clone, Copy, db::FromRow)]
pub struct Principal {
    pub user_id: i64,
    pub is_admin: bool,
    pub token_id: Option<i64>,
}

pub fn routes(route: &mut Router) {
    route
        .post("/register", account::register)
        .middleware(Throttle::per_minute(3).bucket("register"));
    route
        .post("/login", account::login)
        .middleware(Throttle::per_minute(5).bucket("login"));
    route.middleware(require_user).group(account::routes);
    sso::routes(route);
    github::routes(route);
}

pub fn configure(config: &mut laravel::config::Config, env: &laravel::config::Env) {
    browser::configure(config, env);
    one_time::configure(config, env);
    sso::configure(config, env);
    github::configure(config, env);
}

#[laravel::http::middleware]
pub async fn require_user(mut request: Request, next: Next) -> laravel::Result<Response> {
    let Some(principal) = authenticate(&request).await? else {
        return Ok(message(StatusCode::UNAUTHORIZED, "Unauthenticated."));
    };
    request.extensions_mut().insert(principal);
    Ok(next.run(request).await)
}

#[laravel::http::middleware]
pub async fn admin_only(request: Request, next: Next) -> laravel::Result<Response> {
    match authenticate(&request).await?.map(|user| user.is_admin) {
        None => Ok(message(StatusCode::UNAUTHORIZED, "Unauthenticated.")),
        Some(false) => Ok(message(StatusCode::FORBIDDEN, "需要管理员权限")),
        Some(true) => Ok(next.run(request).await),
    }
}

pub async fn authenticate(request: &Request) -> laravel::Result<Option<Principal>> {
    if let Some(user) = session_user(request).await? {
        return Ok(Some(user));
    }

    let Some((id, secret)) = bearer_token(request.headers()) else {
        return Ok(None);
    };
    query_token(id, secret).await
}

pub(crate) async fn authenticate_token(token: &str) -> laravel::Result<Option<Principal>> {
    let Some((id, secret)) = split_token(token) else {
        return Ok(None);
    };
    query_token(id, secret).await
}

async fn query_token(id: Option<i64>, secret: &str) -> laravel::Result<Option<Principal>> {
    let digest = token_digest(secret);
    // Sanctum 与 Rust 共享同一令牌表，数据库中只存令牌摘要。
    db::query!(
        "UPDATE personal_access_tokens AS token
         SET last_used_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai',
             updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
         FROM users
         WHERE token.token = {digest}
           AND ({id}::bigint IS NULL OR token.id = {id})
           AND token.tokenable_type = {USER_TYPE}
           AND token.tokenable_id = users.id
           AND (token.expires_at IS NULL OR token.expires_at >= CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
         RETURNING users.id AS user_id, users.is_admin, token.id AS token_id"
    )
    .select_one_as()
    .await
}

pub async fn session_user(request: &Request) -> laravel::Result<Option<Principal>> {
    let Some(user_id) = request
        .session()
        .ok()
        .and_then(|session| session.get::<i64>(SESSION_USER))
    else {
        return Ok(None);
    };
    db::query!(
        "SELECT id AS user_id, is_admin, NULL::bigint AS token_id FROM users WHERE id = {user_id}"
    )
    .select_one_as()
    .await
}

fn token_digest(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

fn bearer_token(headers: &HeaderMap) -> Option<(Option<i64>, &str)> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return None;
    }
    split_token(token)
}

fn split_token(token: &str) -> Option<(Option<i64>, &str)> {
    match token.split_once('|') {
        Some((id, secret))
            if id.bytes().all(|byte| byte.is_ascii_digit()) && !secret.is_empty() =>
        {
            Some((Some(id.parse().ok()?), secret))
        }
        Some(_) => None,
        None => (!token.is_empty()).then_some((None, token)),
    }
}
