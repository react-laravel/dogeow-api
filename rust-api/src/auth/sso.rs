use std::collections::HashMap;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use laravel::axum::Extension;
use laravel::config::{Config, Env};
use laravel::db;
use laravel::http::middleware::Throttle;
use laravel::prelude::*;
use laravel::validation::ValidRequest;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use url::Url;

use super::{Principal, account, one_time, require_user, token_digest};
use crate::api::{failure, invalid, success};

struct Settings {
    clients: HashMap<&'static str, Client>,
    ttl: u64,
}

struct Client {
    secret: Option<String>,
    callback: String,
    allowed: Vec<AllowedOrigin>,
    admin_only: bool,
    mode: Mode,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Confidential,
    Pkce,
    PkceDirect,
}

struct Defaults {
    name: &'static str,
    env_prefix: &'static str,
    hostname: &'static str,
    port: u16,
    mode: Mode,
}

enum AllowedOrigin {
    Exact(String),
    Pattern(Regex),
}

impl AllowedOrigin {
    fn parse(value: &str) -> Option<Self> {
        let pattern = value.trim().trim_end_matches('/').to_ascii_lowercase();
        if pattern.contains('*') {
            let pattern = regex::escape(&pattern).replace(r"\*", ".*");
            return Regex::new(&format!("^{pattern}$")).ok().map(Self::Pattern);
        }
        let url = Url::parse(&pattern).ok()?;
        (url.path() == "/"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none())
        .then(|| Self::Exact(url.origin().ascii_serialization()))
    }

    fn matches(&self, origin: &str) -> bool {
        match self {
            Self::Exact(allowed) => allowed == origin,
            Self::Pattern(allowed) => allowed.is_match(origin),
        }
    }
}

pub(super) fn configure(config: &mut Config, env: &Env) {
    let confidential = [
        ("rpg", "RPG", 3001),
        ("game", "GAME", 3002),
        ("repo-watch", "REPO_WATCH", 3012),
        ("chat", "CHAT", 3013),
        ("mysql-compare", "MYSQL_COMPARE", 3006),
    ]
    .map(|(name, env_prefix, port)| Defaults {
        name,
        env_prefix,
        hostname: name,
        port,
        mode: Mode::Confidential,
    });
    let public = [
        Defaults {
            name: "knowledge-graph",
            env_prefix: "KNOWLEDGE_GRAPH",
            hostname: "mind",
            port: 5173,
            mode: Mode::Pkce,
        },
        Defaults {
            name: "ai-translate",
            env_prefix: "AI_TRANSLATE",
            hostname: "next",
            port: 0,
            mode: Mode::PkceDirect,
        },
    ];

    let clients = confidential
        .into_iter()
        .chain(public)
        .map(|default| {
            let env_prefix = default.env_prefix;
            let host = default.hostname;
            let port = default.port;
            let origins = if default.mode == Mode::PkceDirect {
                "https://*.chromiumapp.org,chrome-extension://*,moz-extension://*".into()
            } else {
                format!("https://{host}.dogeow.com,http://localhost:{port},http://127.0.0.1:{port}")
            };
            let callback_path = if default.mode == Mode::Confidential {
                "/auth/callback"
            } else {
                "/"
            };
            let client = Client {
                secret: env.get(&format!("{env_prefix}_SSO_CLIENT_SECRET")),
                callback: env
                    .get(&format!("{env_prefix}_SSO_CALLBACK_URL"))
                    .unwrap_or_else(|| format!("https://{host}.dogeow.com{callback_path}")),
                allowed: env
                    .get::<String>(&format!("{env_prefix}_SSO_RETURN_ORIGINS"))
                    .unwrap_or(origins)
                    .split(',')
                    .filter_map(AllowedOrigin::parse)
                    .collect(),
                admin_only: default.name == "mysql-compare",
                mode: default.mode,
            };
            (default.name, client)
        })
        .collect();
    config.set(Settings {
        clients,
        ttl: env
            .get::<u64>("SSO_TICKET_LIFETIME_SECONDS")
            .unwrap_or(60)
            .clamp(10, 300),
    });
}

#[laravel::input]
#[validate(anyone)]
struct Issue {
    #[validate(required)]
    client: String,
    #[validate(required, url("http", "https"), max_length(2048))]
    return_to: String,
    #[validate(min_length(43), max_length(43), regex("^[A-Za-z0-9_-]+$"))]
    code_challenge: Option<String>,
}

#[laravel::input]
#[validate(anyone)]
struct Exchange {
    #[validate(required)]
    client: String,
    #[validate(required, min_length(64), max_length(64))]
    ticket: String,
    #[validate(min_length(43), max_length(128), regex("^[A-Za-z0-9._~-]+$"))]
    code_verifier: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Ticket {
    client: String,
    identity: Identity,
    code_challenge: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Identity {
    id: i64,
    name: String,
    email: Option<String>,
    is_admin: bool,
    permissions: Vec<String>,
}

pub(super) fn routes(route: &mut Router) {
    route
        .post("/auth/sso/ticket", issue)
        .middleware((require_user, Throttle::per_minute(30).bucket("sso-issue")));
    route
        .post("/auth/sso/exchange", exchange)
        .middleware(Throttle::per_minute(60).bucket("sso-exchange"));
}

async fn issue(
    Extension(principal): Extension<Principal>,
    Valid(input): Valid<Issue>,
) -> laravel::Result<Response> {
    let config = laravel::config();
    let settings = config.section::<Settings>();
    let Some(client) = settings.clients.get(input.client.as_str()) else {
        return Ok(invalid("client", "The selected client is invalid."));
    };
    let Ok(return_to) = Url::parse(&input.return_to) else {
        return Ok(invalid("return_to", "Invalid SSO return URL."));
    };
    if !valid_return(&return_to, &client.allowed) {
        return Ok(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "SSO return URL is not allowed.",
        ));
    }
    if client.mode != Mode::Confidential && input.code_challenge.is_none() {
        return Ok(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "SSO PKCE challenge is required.",
        ));
    }
    let Some(user) = account::find_user(principal.user_id).await? else {
        return Ok(failure(
            StatusCode::UNAUTHORIZED,
            "SSO user no longer exists.",
        ));
    };
    if client.admin_only && !user.is_admin {
        return Ok(failure(
            StatusCode::FORBIDDEN,
            "SSO access is restricted to administrators.",
        ));
    }
    let mut callback = if client.mode == Mode::PkceDirect {
        return_to
    } else {
        let Ok(url) = Url::parse(&client.callback) else {
            return Ok(failure(
                StatusCode::FORBIDDEN,
                "SSO callback is not configured.",
            ));
        };
        if !matches!(url.scheme(), "http" | "https") {
            return Ok(failure(
                StatusCode::FORBIDDEN,
                "SSO callback is not configured.",
            ));
        }
        url
    };
    let ticket = hex::encode(one_time::random_bytes()?);
    let identity = Identity {
        id: user.id,
        name: user.name,
        email: Some(user.email),
        is_admin: user.is_admin,
        permissions: if user.is_admin {
            vec!["admin".into()]
        } else {
            Vec::new()
        },
    };
    let body = serde_json::to_string(&Ticket {
        client: input.client,
        identity,
        code_challenge: input.code_challenge,
    })?;
    one_time::store(&ticket_key(&ticket), &body, settings.ttl).await?;

    callback
        .query_pairs_mut()
        .append_pair("ticket", &ticket)
        .append_pair("return_to", &input.return_to);
    Ok(success(
        StatusCode::OK,
        "SSO ticket issued",
        json!({
            "redirect_url": callback.as_str(), "expires_in": settings.ttl,
        }),
    ))
}

async fn exchange(input: ValidRequest<Exchange>) -> laravel::Result<Response> {
    let (input, request) = input.into_parts();
    let config = laravel::config();
    let Some(client) = config
        .section::<Settings>()
        .clients
        .get(input.client.as_str())
    else {
        return Ok(invalid("client", "The selected client is invalid."));
    };
    if client.mode == Mode::Confidential {
        let supplied = request.header("X-SSO-Client-Secret").unwrap_or_default();
        if !client
            .secret
            .as_deref()
            .is_some_and(|secret| !secret.is_empty() && one_time::secret_matches(secret, supplied))
        {
            return Ok(failure(
                StatusCode::UNAUTHORIZED,
                "Invalid SSO client credentials.",
            ));
        }
    }
    let Some(body) = one_time::take(&ticket_key(&input.ticket)).await? else {
        return Ok(failure(
            StatusCode::UNAUTHORIZED,
            "SSO ticket is invalid, expired, or already used.",
        ));
    };
    let Ok(ticket) = serde_json::from_str::<Ticket>(&body) else {
        return Ok(failure(
            StatusCode::UNAUTHORIZED,
            "SSO ticket payload is invalid.",
        ));
    };
    if ticket.client != input.client {
        return Ok(failure(
            StatusCode::UNAUTHORIZED,
            "SSO ticket payload is invalid.",
        ));
    }
    if client.mode != Mode::Confidential {
        let matches = ticket
            .code_challenge
            .as_deref()
            .zip(input.code_verifier.as_deref())
            .is_some_and(|(expected, verifier)| {
                let actual = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
                one_time::secret_matches(expected, &actual)
            });
        if !matches {
            return Ok(failure(
                StatusCode::UNAUTHORIZED,
                "Invalid SSO PKCE verifier.",
            ));
        }
    }
    let id = ticket.identity.id;
    let Some(user) = account::find_user(id).await? else {
        return Ok(failure(
            StatusCode::UNAUTHORIZED,
            "SSO user no longer exists.",
        ));
    };
    if client.admin_only && !user.is_admin {
        return Ok(failure(
            StatusCode::UNAUTHORIZED,
            "SSO access is restricted to administrators.",
        ));
    }
    let identity = Identity {
        id,
        name: user.name.clone(),
        email: Some(user.email.clone()),
        is_admin: user.is_admin,
        permissions: if user.is_admin {
            vec!["admin".into()]
        } else {
            Vec::new()
        },
    };
    let data = if client.mode == Mode::Confidential {
        json!({ "identity": identity })
    } else {
        let token = db::transaction(async |tx| {
            db::query!(tx, "SELECT id FROM users WHERE id = {id} FOR UPDATE")
                .scalar::<i64>()
                .await?
                .or_abort(401)?;
            account::create_token(tx, id, &format!("sso:{}", input.client)).await
        })
        .await?;
        json!({ "identity": identity, "user": user, "token": token })
    };
    Ok(success(StatusCode::OK, "SSO ticket exchanged", data))
}

fn ticket_key(ticket: &str) -> String {
    one_time::php_key(&format!("sso:ticket:{}", token_digest(ticket)))
}

fn valid_return(url: &Url, allowed: &[AllowedOrigin]) -> bool {
    if !matches!(url.scheme(), "https" | "http")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let origin = url.origin().ascii_serialization();
    allowed.iter().any(|allowed| allowed.matches(&origin))
}
