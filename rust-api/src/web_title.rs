use std::sync::LazyLock;

use futures_util::StreamExt;
use laravel::axum::extract::Query;
use laravel::cache;
use laravel::http::client::{self, reqwest};
use laravel::http::middleware::Throttle;
use laravel::prelude::*;
use laravel::time::ToSpan;
use md5::{Digest, Md5};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use url::{Host, Url};

use crate::outbound::{is_public, resolve_public};

const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;

pub fn routes(route: &mut Router) {
    route
        .get("/fetch-title", title)
        .middleware(Throttle::per_minute(10).bucket("web-title"));
}

#[derive(Deserialize)]
struct TitleQuery {
    url: Option<String>,
}

async fn title(Query(query): Query<TitleQuery>) -> laravel::Result<Response> {
    let Some(value) = query
        .url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "缺少 url 参数" })),
        )
            .into_response());
    };
    let key = format!("app:{}", hex::encode(Md5::digest(value.as_bytes())));
    if let Some(cached) = cache::get::<Value>(&key).await? {
        return Ok(reply(cached));
    }
    let (data, ttl) = match checked_url(value) {
        Some(url) => match fetch(&url).await {
            Ok(data) => (data, 24.hours()),
            Err(FetchError::InvalidTarget) => (error(400), 30.minutes()),
            Err(FetchError::Request) => (error(500), 30.minutes()),
        },
        None => (error(400), 30.minutes()),
    };
    cache::put(&key, &data, ttl).await?;
    Ok(reply(data))
}

fn error(status_code: u16) -> Value {
    json!({ "error": "请求异常", "details": "无法获取目标网页内容", "status_code": status_code })
}

fn reply(payload: Value) -> Response {
    let status = if payload.get("error").is_some() {
        payload["status_code"]
            .as_u64()
            .and_then(|code| u16::try_from(code).ok())
            .and_then(|code| StatusCode::from_u16(code).ok())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    } else {
        StatusCode::OK
    };
    (status, Json(payload)).into_response()
}

fn checked_url(value: &str) -> Option<Url> {
    let mut url = match Url::parse(value) {
        Ok(url) => url,
        Err(url::ParseError::RelativeUrlWithoutBase) => {
            Url::parse(&format!("https://{value}")).ok()?
        }
        Err(_) => return None,
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    url.set_fragment(None);
    Some(url)
}

enum FetchError {
    InvalidTarget,
    Request,
}

async fn fetch(url: &Url) -> Result<Value, FetchError> {
    let mut response = client::get(url.as_str())
        .timeout(5.seconds())
        .configure_transport(|transport| {
            transport
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
        });
    match url.host() {
        Some(Host::Domain(host)) => {
            let addresses = resolve_public(host, url.port_or_known_default().unwrap_or(443))
                .await
                .map_err(|_| FetchError::InvalidTarget)?;
            let host = host.to_owned();
            response = response.configure_transport(move |transport| {
                transport.resolve_to_addrs(&host, &addresses)
            });
        }
        Some(Host::Ipv4(ip)) if is_public(ip.into()) => {}
        Some(Host::Ipv6(ip)) if is_public(ip.into()) => {}
        _ => return Err(FetchError::InvalidTarget),
    }
    let response = response.stream().await.map_err(|_| FetchError::Request)?;
    if response.status() != StatusCode::OK {
        return Err(FetchError::Request);
    }
    let mut chunks = response.chunks();
    let mut html = Vec::new();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| FetchError::Request)?;
        let remaining = MAX_HTML_BYTES - html.len();
        html.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        if html.len() == MAX_HTML_BYTES {
            break;
        }
    }
    Ok(metadata(&String::from_utf8_lossy(&html), url))
}

fn metadata(html: &str, url: &Url) -> Value {
    static TITLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title\s*>").unwrap());
    static ICON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<link\b[^>]*\brel=["']?(?:shortcut )?icon["']?[^>]*>"#).unwrap()
    });
    static HREF: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)\bhref=["']([^"']+)["']"#).unwrap());
    let title = TITLE
        .captures(html)
        .and_then(|value| value.get(1))
        .map_or("", |value| value.as_str());
    let favicon = ICON
        .find(html)
        .and_then(|value| HREF.captures(value.as_str()))
        .and_then(|value| value.get(1))
        .and_then(|value| url.join(value.as_str()).ok())
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
        })
        .unwrap_or_else(|| url.join("/favicon.ico").expect("已验证站点地址"));
    json!({ "title": title, "favicon": favicon.as_str() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_legacy_title_and_resolves_icon_paths() {
        let url = checked_url("example.test/folder/page").unwrap();
        let html = r#"<TITLE>示例 &amp; 测试</TITLE><link href="icon.png" rel="shortcut icon">"#;
        assert_eq!(
            metadata(html, &url),
            json!({
                "title": "示例 &amp; 测试", "favicon": "https://example.test/folder/icon.png",
            })
        );
        assert_eq!(
            metadata("", &url)["favicon"],
            "https://example.test/favicon.ico"
        );
        assert!(checked_url("file:///example").is_none());
    }
}
