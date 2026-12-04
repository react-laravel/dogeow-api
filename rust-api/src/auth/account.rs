use laravel::axum::Extension;
use laravel::db;
use laravel::hash::{self, Password, PasswordHash};
use laravel::prelude::*;
use laravel::time::civil::DateTime;
use laravel::validation::ValidRequest;
use serde::Serialize;
use serde_json::json;

use super::{
    Principal, SESSION_USER, USER_TYPE, bearer_token, browser::SanctumConfig, token_digest,
};
use crate::api::{invalid, legacy_timestamp, message, success};
use crate::{media::Files, thing::purge_owned};

#[derive(db::FromRow, Serialize)]
pub(crate) struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    github_id: Option<String>,
    github_avatar: Option<String>,
    pub is_admin: bool,
    #[serde(serialize_with = "legacy_timestamp")]
    email_verified_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

impl User {
    fn profile(&self) -> serde_json::Value {
        let mut value = json!(self);
        if let Some(fields) = value.as_object_mut() {
            for key in ["github_id", "github_avatar", "is_admin"] {
                fields.remove(key);
            }
        }
        value
    }
}

#[laravel::input]
#[validate(anyone)]
pub(super) struct Register {
    #[validate(required.message("姓名是必填项。"), max_length(255))]
    name: String,
    #[validate(required.message("邮箱是必填项。"), email.message("邮箱格式不正确。"), max_length(255))]
    email: String,
    #[validate(required.message("密码是必填项。"), min_length(8).message("密码至少需要 8 个字符。"), confirmed.message("两次输入的密码不一致。"))]
    password: Password,
}

#[laravel::input]
#[validate(anyone)]
pub(super) struct Login {
    #[validate(required.message("邮箱是必填项。"), email.message("邮箱格式不正确。"))]
    email: String,
    #[validate(required.message("密码是必填项。"))]
    password: Password,
}

#[laravel::input]
#[validate(anyone)]
struct Profile {
    #[validate(required.message("姓名是必填项"), max_length(255).message("姓名不能超过 255 个字符"))]
    name: String,
    #[validate(required.message("邮箱是必填项"), email.message("邮箱格式不正确"), max_length(255).message("邮箱不能超过 255 个字符"))]
    email: String,
}

#[laravel::input]
#[validate(anyone)]
struct ChangePassword {
    #[validate(required)]
    current_password: Password,
    #[validate(required, min_length(8), confirmed)]
    password: Password,
}

#[laravel::input]
#[validate(anyone)]
struct CloseAccount {
    #[validate(required)]
    password: Password,
}

pub(super) fn routes(route: &mut Router) {
    route.post("/logout", logout);
    route.get("/user", user);
    route.put("/user", update_user);
    route.get("/profile", profile);
    route.put("/profile", update_profile);
    route.patch("/profile", update_profile);
    route.put("/profile/password", change_password);
    route.delete("/profile", close_account);
}

pub(super) async fn register(input: ValidRequest<Register>) -> laravel::Result<Response> {
    let (
        Register {
            name,
            email,
            password,
        },
        request,
    ) = input.into_parts();
    let password = hash::make(&password).await?;

    let registered = db::transaction(async |tx| {
        let user = db::query!(tx,
            "INSERT INTO users (name, email, password, created_at, updated_at)
             VALUES ({name}, {email}, {password},
                     CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
             ON CONFLICT (email) DO NOTHING RETURNING *"
        )
        .select_one_as::<User>()
        .await?;
        let Some(user) = user else {
            return Ok(None);
        };
        let token = create_token(tx, user.id, "auth_token").await?;
        Ok(Some((user, token)))
    })
    .await?;
    let Some((user, token)) = registered else {
        return Ok(invalid("email", "该邮箱已被使用。"));
    };

    start_session(&request, user.id)?;
    let mut registered_user = user.profile();
    if let Some(fields) = registered_user.as_object_mut() {
        fields.remove("email_verified_at");
    }
    Ok(success(
        StatusCode::CREATED,
        "User registered successfully",
        json!({
            "user": registered_user,
            "token": token,
        }),
    ))
}

pub(super) async fn login(input: ValidRequest<Login>) -> laravel::Result<Response> {
    let (Login { email, password }, request) = input.into_parts();
    #[derive(db::FromRow)]
    struct Credentials {
        id: i64,
        password: PasswordHash,
    }
    let credentials = db::query!("SELECT id, password FROM users WHERE email = {email}")
        .select_one_as::<Credentials>()
        .await?;
    let Some(credentials) = credentials else {
        return Ok(wrong_credentials());
    };
    if !hash::check(&password, &credentials.password).await {
        return Ok(wrong_credentials());
    }

    let id = credentials.id;
    let rehash = if hash::needs_rehash(&credentials.password) {
        Some(hash::make(&password).await?)
    } else {
        None
    };
    let old_hash = credentials.password;
    let account = db::transaction(async |tx| {
        // 登录校验完成后再次锁住账号，防止用已被改掉的密码创建令牌。
        let user = db::query!(tx, "SELECT * FROM users WHERE id = {id} AND password = {old_hash} FOR UPDATE")
            .select_one_as::<User>()
            .await?;
        let Some(mut user) = user else {
            return Ok(None);
        };
        if let Some(rehash) = rehash {
            user.updated_at = db::query!(tx,
                "UPDATE users SET password = {rehash}, updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
                 WHERE id = {id} RETURNING updated_at"
            ).scalar::<DateTime>().await?;
        }
        let token = create_token(tx, id, "auth_token").await?;
        Ok(Some((user, token)))
    }).await?;
    let Some((user, token)) = account else {
        return Ok(wrong_credentials());
    };
    start_session(&request, id)?;
    Ok(success(
        StatusCode::OK,
        "Login successful",
        json!({ "user": user, "token": token }),
    ))
}

async fn logout(
    Extension(principal): Extension<Principal>,
    request: Request,
) -> laravel::Result<Response> {
    let user_id = principal.user_id;
    if let Some(token_id) = principal.token_id {
        db::query!("DELETE FROM personal_access_tokens WHERE id = {token_id} AND tokenable_id = {user_id} AND tokenable_type = {USER_TYPE}")
            .delete().await?;
    } else if let Some((id, secret)) = bearer_token(request.headers()) {
        let digest = token_digest(secret);
        db::query!(
            "DELETE FROM personal_access_tokens WHERE token = {digest}
             AND ({id}::bigint IS NULL OR id = {id}) AND tokenable_id = {user_id} AND tokenable_type = {USER_TYPE}"
        ).delete().await?;
    }
    if let Ok(session) = request.session() {
        session.invalidate()?;
    }
    Ok(success(
        StatusCode::OK,
        "Successfully logged out",
        json!([]),
    ))
}

async fn user(Extension(principal): Extension<Principal>) -> laravel::Result<Response> {
    let Some(user) = find_user(principal.user_id).await? else {
        return Ok(message(StatusCode::UNAUTHORIZED, "Unauthenticated."));
    };
    Ok(success(StatusCode::OK, "Success", user))
}

async fn profile(Extension(principal): Extension<Principal>) -> laravel::Result<Response> {
    let Some(user) = find_user(principal.user_id).await? else {
        return Ok(message(StatusCode::UNAUTHORIZED, "Unauthenticated."));
    };
    Ok(success(
        StatusCode::OK,
        "Success",
        json!({ "user": user.profile() }),
    ))
}

async fn update_user(
    Extension(principal): Extension<Principal>,
    Valid(profile): Valid<Profile>,
) -> laravel::Result<Response> {
    save_profile(principal.user_id, profile, false).await
}

async fn update_profile(
    Extension(principal): Extension<Principal>,
    Valid(profile): Valid<Profile>,
) -> laravel::Result<Response> {
    save_profile(principal.user_id, profile, true).await
}

async fn save_profile(
    id: i64,
    Profile { name, email }: Profile,
    profile: bool,
) -> laravel::Result<Response> {
    let updated = db::query!(
        "UPDATE users SET name = {name}, email = {email},
             email_verified_at = CASE WHEN {profile} AND email <> {email} THEN NULL ELSE email_verified_at END,
             updated_at = CASE WHEN name <> {name} OR email <> {email}
                 THEN CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai' ELSE updated_at END
         WHERE id = {id} RETURNING *"
    )
    .select_one_as::<User>()
    .await;
    let user = match updated {
        Ok(Some(user)) => user,
        Ok(None) => return Ok(message(StatusCode::UNAUTHORIZED, "Unauthenticated.")),
        Err(ref error) if db::is_unique_violation(error) => {
            return Ok(invalid("email", "该邮箱已被使用"));
        }
        Err(error) => return Err(error),
    };
    let data = if profile {
        json!({ "user": user.profile() })
    } else {
        json!(user)
    };
    Ok(success(
        StatusCode::OK,
        "Profile updated successfully",
        data,
    ))
}

async fn change_password(
    Extension(principal): Extension<Principal>,
    Valid(input): Valid<ChangePassword>,
) -> laravel::Result<Response> {
    let id = principal.user_id;
    let Some(old) = db::query!("SELECT password FROM users WHERE id = {id}")
        .scalar::<PasswordHash>()
        .await?
    else {
        return Ok(message(StatusCode::UNAUTHORIZED, "Unauthenticated."));
    };
    if !hash::check(&input.current_password, &old).await {
        return Ok(invalid("current_password", "当前密码不正确。"));
    }
    let password = hash::make(&input.password).await?;
    let changed = db::query!(
        "UPDATE users SET password = {password}, updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
         WHERE id = {id} AND password = {old}"
    ).update().await?;
    if changed == 0 {
        return Ok(invalid("current_password", "当前密码不正确。"));
    }
    Ok(success(
        StatusCode::OK,
        "Password updated successfully",
        json!([]),
    ))
}

async fn close_account(
    Extension(principal): Extension<Principal>,
    input: ValidRequest<CloseAccount>,
) -> laravel::Result<Response> {
    let (input, request) = input.into_parts();
    let id = principal.user_id;
    let Some(password) = db::query!("SELECT password FROM users WHERE id = {id}")
        .scalar::<PasswordHash>()
        .await?
    else {
        return Ok(message(StatusCode::UNAUTHORIZED, "Unauthenticated."));
    };
    if !hash::check(&input.password, &password).await {
        return Ok(invalid("password", "密码不正确。"));
    }
    let mut files = Files::default();
    let removed = db::transaction(async |tx| {
        let valid = db::query!(tx, "SELECT id FROM users WHERE id = {id} AND password = {password} FOR UPDATE")
            .scalar::<i64>().await?.is_some();
        if !valid {
            return Ok(false);
        }
        purge_owned(tx, &mut files, id).await?;
        db::query!(tx, "DELETE FROM personal_access_tokens WHERE tokenable_id = {id} AND tokenable_type = {USER_TYPE}")
            .delete().await?;
        db::query!(tx, "DELETE FROM users WHERE id = {id}").delete().await?;
        Ok(true)
    }).await?;
    if !removed {
        return Ok(invalid("password", "密码不正确。"));
    }
    files.commit();
    if let Ok(session) = request.session() {
        session.invalidate()?;
    }
    Ok(success(
        StatusCode::OK,
        "Account deleted successfully",
        json!([]),
    ))
}

pub(crate) async fn find_user(id: i64) -> laravel::Result<Option<User>> {
    db::query!("SELECT * FROM users WHERE id = {id}")
        .select_one_as()
        .await
}

pub(super) fn start_session(request: &Request, user_id: i64) -> laravel::Result<()> {
    if let Ok(session) = request.session() {
        session.regenerate()?;
        session.put(SESSION_USER, user_id);
    }
    Ok(())
}

fn wrong_credentials() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "success": false, "message": "提供的凭证不正确。", "errors": [] })),
    )
        .into_response()
}

pub(super) async fn create_token(
    tx: &mut db::AnyTransaction<'_>,
    user_id: i64,
    name: &str,
) -> laravel::Result<String> {
    let config = laravel::config();
    let prefix = config
        .section::<SanctumConfig>()
        .token_prefix
        .as_deref()
        .unwrap_or("");
    let secret = format!("{prefix}{}", laravel::str::random(48));
    let digest = token_digest(&secret);
    let id = db::query!(tx,
        "INSERT INTO personal_access_tokens (tokenable_type, tokenable_id, name, token, abilities, created_at, updated_at)
         VALUES ({USER_TYPE}, {user_id}, {name}, {digest}, '[\"*\"]',
                 CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
         RETURNING id"
    ).scalar::<i64>().await?.or_abort(500)?;
    Ok(format!("{id}|{secret}"))
}
