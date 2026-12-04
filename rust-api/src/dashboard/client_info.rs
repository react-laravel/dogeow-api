use std::net::IpAddr;

use laravel::http::{client, header};
use laravel::prelude::*;
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(super) fn routes(route: &mut Router) {
    route.get("/client-basic-info", basic);
    route.get("/client-location-info", location);
    route.get("/client-info", combined);
}

#[derive(Default, Deserialize, Serialize)]
struct Location {
    country: Option<String>,
    #[serde(rename(deserialize = "regionName"))]
    region: Option<String>,
    city: Option<String>,
    isp: Option<String>,
    timezone: Option<String>,
}

#[derive(Deserialize)]
struct ProviderResponse {
    status: Option<String>,
    #[serde(flatten)]
    location: Location,
}

async fn basic(request: Request) -> Json<Value> {
    Json(json!({
        "ip": request.ip(),
        "user_agent": request.header(header::USER_AGENT),
    }))
}

async fn location(request: Request) -> Response {
    let ip = request.ip();
    match fetch(ip).await {
        Ok(location) => Json(json!({ "location": location })).into_response(),
        Err(error) => {
            tracing::warn!(%error, "客户端地理位置查询失败");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "location": Location::default(),
                    "error": "地理位置信息获取失败",
                })),
            )
                .into_response()
        }
    }
}

async fn combined(request: Request) -> Json<Value> {
    let ip = request.ip();
    let location = fetch(ip).await.unwrap_or_else(|error| {
        tracing::warn!(%error, "客户端地理位置查询失败");
        Location::default()
    });
    Json(json!({
        "ip": ip,
        "user_agent": request.header(header::USER_AGENT),
        "location": location,
    }))
}

async fn fetch(ip: IpAddr) -> laravel::Result<Location> {
    if !is_public(ip) {
        return Ok(Location::default());
    }
    let result: ProviderResponse = client::get(format!("http://ip-api.com/json/{ip}?lang=zh-CN"))
        .header(header::ACCEPT.as_str(), "application/json")
        .timeout(10.seconds())
        .await?
        .ensure_successful()?
        .json()?;
    if result
        .status
        .as_deref()
        .is_some_and(|status| status != "success")
    {
        return Err(laravel::Error::msg("地理位置服务返回失败状态"));
    }
    Ok(result.location)
}

fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => !matches!(
            ip.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 168, ..]
        ),
        IpAddr::V6(ip) => {
            !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_multicast()
                && !ip.is_unique_local()
                && !ip.is_unicast_link_local()
        }
    }
}
