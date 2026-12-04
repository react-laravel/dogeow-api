use laravel::config::{Config, Env};
use laravel::cookie::EncryptCookies;
use laravel::http::middleware::PreventRequestForgery;
use laravel::http::{Method, MiddlewareGroup, Next, header};
use laravel::prelude::*;
use laravel::session::StartSession;

pub(super) struct SanctumConfig {
    frontend_url: Option<String>,
    domains: Option<String>,
    pub token_prefix: Option<String>,
}

#[derive(Clone, Copy)]
struct FirstParty;

pub fn configure(config: &mut Config, env: &Env) {
    config.set(SanctumConfig {
        frontend_url: env.get("FRONTEND_URL"),
        domains: env.get("SANCTUM_STATEFUL_DOMAINS"),
        token_prefix: env.get("SANCTUM_TOKEN_PREFIX"),
    });
}

pub fn web_routes(route: &mut Router) {
    route.get("/sanctum/csrf-cookie", async || StatusCode::NO_CONTENT);
    route.get("/login", async || {
        crate::api::message(StatusCode::UNAUTHORIZED, "Unauthenticated.")
    });
}

pub fn api_middleware(group: &mut MiddlewareGroup) {
    group.append((stateful_cookies, stateful_session, stateful_csrf));
}

#[laravel::http::middleware]
async fn stateful_cookies(mut request: Request, next: Next) -> laravel::Result<Response> {
    let github_callback =
        request.method() == Method::GET && request.path() == "/api/auth/github/callback";
    if !github_callback && !is_first_party(&request) {
        return Ok(next.run(request).await);
    }
    request.extensions_mut().insert(FirstParty);
    EncryptCookies::default().handle(request, next).await
}

#[laravel::http::middleware]
async fn stateful_session(request: Request, next: Next) -> laravel::Result<Response> {
    if request.extension::<FirstParty>().is_some() {
        StartSession.handle(request, next).await
    } else {
        Ok(next.run(request).await)
    }
}

#[laravel::http::middleware]
async fn stateful_csrf(request: Request, next: Next) -> laravel::Result<Response> {
    if request.extension::<FirstParty>().is_some() {
        PreventRequestForgery::new()
            .except([
                "api/broadcasting/auth",
                "api/auth/github/callback",
                "api/auth/sso/exchange",
            ])
            .handle(request, next)
            .await
    } else {
        Ok(next.run(request).await)
    }
}

fn is_first_party(request: &Request) -> bool {
    let origin = request
        .headers()
        .get(header::REFERER)
        .or_else(|| request.headers().get(header::ORIGIN))
        .and_then(|origin| origin.to_str().ok())
        .and_then(authority);
    let Some(origin) = origin else {
        return false;
    };

    let config = laravel::config();
    let settings = config.section::<SanctumConfig>();
    let default_domains = "localhost,localhost:3000,127.0.0.1,127.0.0.1:3000,127.0.0.1:8000,[::1]";
    settings
        .domains
        .as_deref()
        .unwrap_or(default_domains)
        .split(',')
        .map(str::trim)
        .any(|pattern| origin_matches(&origin, pattern))
        || settings
            .frontend_url
            .as_deref()
            .and_then(authority)
            .is_some_and(|frontend| frontend == origin)
        || authority(&config.app.url).is_some_and(|app| app == origin)
}

fn authority(value: &str) -> Option<String> {
    let uri: laravel::axum::http::Uri = value.parse().ok()?;
    if !matches!(uri.scheme_str(), Some("http" | "https")) {
        return None;
    }
    let authority = uri.authority()?.as_str();
    if authority.contains('@') {
        return None;
    }
    Some(authority.to_ascii_lowercase())
}

fn origin_matches(origin: &str, pattern: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase();
    match pattern.strip_prefix("*.") {
        Some(suffix) => origin
            .strip_suffix(suffix)
            .is_some_and(|prefix| prefix.len() > 1 && prefix.ends_with('.')),
        None => origin == pattern,
    }
}
