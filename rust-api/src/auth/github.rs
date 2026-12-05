use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use laravel::axum::extract::Query;
use laravel::config::{Config, Env};
use laravel::db;
use laravel::hash;
use laravel::http::client;
use laravel::http::middleware::Throttle;
use laravel::prelude::*;
use laravel::validation::ValidRequest;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use url::Url;

use super::{account, one_time, token_digest};
use crate::api::{failure, success};

const AUTHORIZE: &str = "https://github.com/login/oauth/authorize";
const EXCHANGE: &str = "https://github.com/login/oauth/access_token";
const USER: &str = "https://api.github.com/user";
const EMAILS: &str = "https://api.github.com/user/emails";

struct Settings {
    id: Option<String>,
    secret: Option<String>,
    callback: Option<String>,
}

pub(super) fn configure(config: &mut Config, env: &Env) {
    config.set(Settings {
        id: env.get("GITHUB_CLIENT_ID"),
        secret: env.get("GITHUB_CLIENT_SECRET"),
        callback: env.get("GITHUB_REDIRECT_URI"),
    });
}

#[laravel::input]
#[validate(anyone)]
struct Callback {
    code: Option<String>,
    state: Option<String>,
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
}

#[derive(Serialize)]
struct TokenRequest<'a> {
    client_id: &'a str,
    client_secret: &'a str,
    code: &'a str,
    redirect_uri: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    code_verifier: Option<&'a str>,
}

#[derive(Deserialize)]
struct ProviderToken {
    access_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Deserialize)]
struct ProviderUser {
    id: u64,
    login: String,
    name: Option<String>,
    avatar_url: Option<String>,
}

#[derive(Deserialize)]
struct ProviderEmail {
    email: String,
    primary: bool,
    verified: bool,
}

pub(super) fn routes(route: &mut Router) {
    route
        .get("/auth/github", redirect)
        .middleware(Throttle::per_minute(30).bucket("github-redirect"));
    route
        .get("/auth/github/callback", callback_get)
        .middleware(Throttle::per_minute(30).bucket("github-exchange"));
    route
        .post("/auth/github/callback", callback_post)
        .middleware(Throttle::per_minute(30).bucket("github-exchange"));
}

async fn redirect() -> laravel::Result<Response> {
    let config = laravel::config();
    let settings = config.section::<Settings>();
    let (Some(id), Some(callback)) = (settings.id.as_deref(), settings.callback.as_deref()) else {
        return Ok(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "GitHub 登录尚未配置",
        ));
    };
    let state = laravel::str::random(40);
    let verifier = URL_SAFE_NO_PAD.encode(one_time::random_bytes()?);
    one_time::store(&state_key(&state), &verifier, 600).await?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut url = Url::parse(AUTHORIZE)?;
    url.query_pairs_mut()
        .append_pair("client_id", id)
        .append_pair("redirect_uri", callback)
        .append_pair("scope", "read:user user:email")
        .append_pair("state", &state)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");
    Ok(success(
        StatusCode::OK,
        "Success",
        json!({ "url": url.as_str(), "state": state }),
    ))
}

async fn callback_get(
    Query(query): Query<CallbackQuery>,
    request: Request,
) -> laravel::Result<Response> {
    complete(
        &request,
        query.code.as_deref(),
        query.state.as_deref(),
        true,
    )
    .await
}

async fn callback_post(input: ValidRequest<Callback>) -> laravel::Result<Response> {
    let (input, request) = input.into_parts();
    complete(
        &request,
        input.code.as_deref(),
        input.state.as_deref(),
        false,
    )
    .await
}

async fn complete(
    request: &Request,
    code: Option<&str>,
    state: Option<&str>,
    redirect_to_ui: bool,
) -> laravel::Result<Response> {
    let Some(code) = code.map(str::trim).filter(|code| !code.is_empty()) else {
        return Ok(failure(StatusCode::UNPROCESSABLE_ENTITY, "缺少授权码"));
    };
    let Some(state) = state.map(str::trim).filter(|state| !state.is_empty()) else {
        return Ok(failure(StatusCode::UNPROCESSABLE_ENTITY, "缺少 state 参数"));
    };
    if state.len() != 40 || !state.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Ok(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "state 无效或已过期",
        ));
    }
    let config = laravel::config();
    let settings = config.section::<Settings>();
    let (Some(id), Some(secret), Some(callback)) = (
        settings.id.as_deref(),
        settings.secret.as_deref(),
        settings.callback.as_deref(),
    ) else {
        return Ok(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "GitHub 登录尚未配置",
        ));
    };
    let verifier = one_time::take(&state_key(state)).await?;
    if verifier.is_none() {
        // 切换中允许完成 PHP 已发出的短期 state。新流程一律使用 PKCE。
        let legacy = one_time::take_php_cache(&format!("github_oauth_state:{state}")).await?;
        if !matches!(legacy.as_deref(), Some("b:1;" | "1")) {
            return Ok(failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                "state 无效或已过期",
            ));
        }
    }

    let token_response = client::post(EXCHANGE)
        .accept_json()
        .form(TokenRequest {
            client_id: id,
            client_secret: secret,
            code,
            redirect_uri: callback,
            code_verifier: verifier.as_deref(),
        })
        .await?;
    let received: ProviderToken = token_response.json()?;
    if received.error.is_some() || !token_response.successful() {
        return Ok(failure(
            StatusCode::UNAUTHORIZED,
            received
                .error_description
                .as_deref()
                .unwrap_or("GitHub 授权失败"),
        ));
    }
    let Some(access_token) = received
        .access_token
        .as_deref()
        .filter(|token| !token.is_empty())
    else {
        return Ok(failure(StatusCode::UNAUTHORIZED, "未获取到 access token"));
    };
    let profile = client::get(USER)
        .accept_json()
        .header("User-Agent", "DogeOW")
        .token(access_token)
        .await?;
    if !profile.successful() {
        return Ok(failure(
            StatusCode::UNAUTHORIZED,
            "获取 GitHub 用户信息失败",
        ));
    }
    let profile: ProviderUser = profile.json()?;
    let github_id = profile.id.to_string();
    let Some(user) = find_or_create(profile, &github_id, access_token).await? else {
        return Ok(failure(
            StatusCode::CONFLICT,
            "GitHub 账号缺少可用的已验证邮箱，或该邮箱已被使用。",
        ));
    };
    let id = user.id;
    if redirect_to_ui {
        account::start_session(request, id)?;
        let mut destination = Url::parse(callback)?;
        if destination.path().ends_with("/auth/github/callback") {
            let base_path = destination
                .path()
                .trim_end_matches("/auth/github/callback")
                .to_owned();
            destination.set_path(&base_path);
            destination.set_query(None);
            destination.set_fragment(None);
        }
        return Ok(Redirect::to(destination.as_str()).into_response());
    }
    let token = db::transaction(async |tx| {
        db::query!(tx, "SELECT id FROM users WHERE id = {id} FOR UPDATE")
            .scalar::<i64>()
            .await?
            .or_abort(401)?;
        account::create_token(tx, id, "auth-token").await
    })
    .await?;
    Ok(Json(json!({ "token": token, "user": user })).into_response())
}

async fn find_or_create(
    profile: ProviderUser,
    github_id: &str,
    access_token: &str,
) -> laravel::Result<Option<account::User>> {
    let existing = db::query!("SELECT * FROM users WHERE github_id = {github_id}")
        .select_one_as::<account::User>()
        .await?;
    if existing.is_some() {
        return Ok(existing);
    }
    let addresses = client::get(EMAILS)
        .accept_json()
        .header("User-Agent", "DogeOW")
        .token(access_token)
        .await?;
    if !addresses.successful() {
        return Ok(None);
    }
    let emails: Vec<ProviderEmail> = addresses.json()?;
    let Some(email) = emails
        .iter()
        .filter(|email| email.verified)
        .max_by_key(|email| email.primary)
        .map(|email| email.email.as_str())
    else {
        return Ok(None);
    };
    let name = profile
        .name
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or(&profile.login);
    let avatar = profile.avatar_url.as_deref();
    let password = hash::make(laravel::str::random(32)).await?;
    let created = db::query!(
        "INSERT INTO users (name, email, password, github_id, github_avatar, created_at, updated_at)
           VALUES ({name}, {email}, {password}, {github_id}, {avatar},
                   CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
           ON CONFLICT DO NOTHING RETURNING *"
    ).select_one_as::<account::User>().await?;
    if created.is_some() {
        return Ok(created);
    }
    // 并发登录可能已经创建了同一 GitHub ID。禁止通过邮箱把账号自动合并。
    db::query!("SELECT * FROM users WHERE github_id = {github_id}")
        .select_one_as()
        .await
}

fn state_key(state: &str) -> String {
    one_time::php_key(&format!("rust:github:state:{}", token_digest(state)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use laravel::testing::prelude::*;

    fn oauth_app() -> Application {
        crate::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_env("DB_CONNECTION", "postgres")
            .with_env(
                "DATABASE_URL",
                std::env::var("DOGEOW_TEST_POSTGRES_URL").expect("需要独立测试库"),
            )
            .with_env(
                "REDIS_URL",
                std::env::var("DOGEOW_TEST_REDIS_URL").expect("需要独立测试 Redis"),
            )
            .with_env(
                "REDIS_PREFIX",
                format!("oauth-test-{}:", laravel::str::random(10)),
            )
            .with_env("GITHUB_CLIENT_ID", "fixture-client")
            .with_env("GITHUB_CLIENT_SECRET", "fixture-secret")
            .with_env(
                "GITHUB_REDIRECT_URI",
                "http://localhost:3000/auth/github/callback",
            )
            .with_env("CACHE_PREFIX", "oauth-rust-cache:")
            .with_env("PHP_CACHE_PREFIX", "oauth-fixture-cache:")
            .create()
    }

    #[laravel::test(app = oauth_app)]
    #[ignore = "需要已应用用户和令牌迁移的独立 PostgreSQL 与 Redis"]
    async fn exchanges_once_using_pkce_and_authenticates_with_cookie_on_get(app: Application) {
        let random = one_time::random_bytes().unwrap();
        let sample = hex::encode(&random[..8]);
        let id = u64::from_be_bytes(random[..8].try_into().unwrap());
        let email = format!("{sample}@example.test");
        let fake = client::fake()
            .with(
                "https://github.com/login/oauth/access_token",
                json!({ "access_token": "fixture-github-token" }),
            )
            .with(
                "https://api.github.com/user/emails",
                json!([
                    { "primary": true, "verified": false, "email": "unverified@example.test" },
                    { "primary": false, "verified": true, "email": email }
                ]),
            )
            .with(
                "https://api.github.com/user",
                json!({ "id": id, "login": "fixture-github", "name": null }),
            )
            .prevent_stray_requests();

        let init = app.get("/api/auth/github").await;
        init.assert_ok();
        let init = init.json();
        let state = init["data"]["state"].as_str().unwrap();
        let to_github = Url::parse(init["data"]["url"].as_str().unwrap()).unwrap();
        let challenge = to_github
            .query_pairs()
            .find(|(field, _)| field == "code_challenge")
            .unwrap()
            .1
            .into_owned();
        let exchanged = app
            .post("/api/auth/github/callback")
            .json(json!({ "code": "fixture-code", "state": state }))
            .await;
        exchanged
            .assert_ok()
            .assert_json_path("user.email", &email)
            .assert_json_path("user.github_id", id.to_string())
            .assert_json_missing_path("user.password");
        let payload = exchanged.json();
        let token = payload["token"].as_str().unwrap();
        app.get("/api/user")
            .token(token)
            .await
            .assert_ok()
            .assert_json_path("data.email", &email);
        fake.assert_sent(|request| {
            let params = request.data();
            request.url() == EXCHANGE
                && params["code_verifier"].as_str().is_some_and(|verifier| {
                    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) == challenge
                })
        });
        app.post("/api/auth/github/callback")
            .json(json!({ "code": "fixture-code", "state": state }))
            .await
            .assert_status(422);
        fake.assert_sent_count(3);

        let next = app.get("/api/auth/github").await.json();
        let next_state = next["data"]["state"].as_str().unwrap();
        let callback = app
            .get(format!(
                "/api/auth/github/callback?code=fixture-code&state={next_state}"
            ))
            .await;
        callback
            .assert_status(302)
            .assert_redirect_to("http://localhost:3000/")
            .assert_cookie_present("dogeow_rust_session");
        // 第二次登录直接复用 GitHub ID 绑定的用户，无需再查询邮箱。
        fake.assert_sent_count(5);

        let legacy = laravel::str::random(40);
        let key = one_time::php_cache_key(&format!("github_oauth_state:{legacy}"));
        assert!(key.contains("oauth-fixture-cache:github_oauth_state:"));
        let () = one_time::php_cache_connection()
            .unwrap()
            .command("SETEX")
            .arg(key)
            .arg(60)
            .arg("b:1;")
            .await
            .unwrap();
        let payload = json!({ "code": "old-php-state-code", "state": legacy });
        app.post("/api/auth/github/callback")
            .json(&payload)
            .await
            .assert_ok();
        fake.assert_sent(|request| {
            request.url() == EXCHANGE
                && request.data()["code"] == "old-php-state-code"
                && request.data().get("code_verifier").is_none()
        });
        app.post("/api/auth/github/callback")
            .json(&payload)
            .await
            .assert_status(422);
        fake.assert_sent_count(7);
    }
}
