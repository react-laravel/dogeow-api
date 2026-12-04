use laravel::axum::Extension;
use laravel::config::{Config, Env};
use laravel::db;
use laravel::http::client::{self, reqwest};
use laravel::prelude::*;
use laravel::queue::{Queueable, job};
use laravel::validation::{Valid, Validate};
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;
use url::Url;
use web_push::{ContentEncoding, SubscriptionInfo, VapidSignatureBuilder, WebPushMessageBuilder};

use crate::api::{invalid, success};
use crate::auth::{Principal, USER_TYPE};
use crate::outbound;

#[derive(Default)]
struct Settings {
    subject: Option<String>,
    public_key: Option<String>,
    private_key: Option<String>,
    pem_file: Option<PathBuf>,
    proxy: Option<String>,
}

pub(super) fn configure(config: &mut Config, env: &Env) {
    config.set(Settings {
        subject: env.get("VAPID_SUBJECT"),
        public_key: env.get("VAPID_PUBLIC_KEY"),
        private_key: env.get("VAPID_PRIVATE_KEY"),
        pem_file: env.get("VAPID_PEM_FILE"),
        proxy: env.get("WEBPUSH_HTTP_PROXY"),
    });
}

#[laravel::input]
#[validate(anyone)]
pub(super) struct Subscribe {
    #[validate(required, max_length(500))]
    endpoint: String,
    #[validate]
    keys: BrowserKeys,
}

#[derive(Deserialize, Validate)]
struct BrowserKeys {
    #[validate(required, max_length(255))]
    p256dh: String,
    #[validate(required, max_length(255))]
    auth: String,
}

#[laravel::input]
#[validate(anyone)]
pub(super) struct Unsubscribe {
    #[validate(required, max_length(2000))]
    endpoint: String,
}

pub(super) async fn vapid() -> Response {
    let config = laravel::config();
    match config
        .section::<Settings>()
        .public_key
        .as_deref()
        .filter(|key| !key.is_empty())
    {
        Some(key) => Json(json!({ "public_key": key })).into_response(),
        None => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "success": false,
                "message": "服务端未配置 VAPID 公钥，请运行 php artisan webpush:vapid",
                "errors": [],
            })),
        )
            .into_response(),
    }
}

pub(super) async fn subscribe(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<Subscribe>,
) -> laravel::Result<Response> {
    if parse_endpoint(&input.endpoint).is_none() {
        return Ok(invalid("endpoint", "推送端点必须是有效的 HTTPS 地址。"));
    }
    db::query!(
        "INSERT INTO push_subscriptions
           (subscribable_type, subscribable_id, endpoint, public_key, auth_token, created_at, updated_at)
         VALUES ({USER_TYPE}, {user.user_id}, {input.endpoint}, {input.keys.p256dh}, {input.keys.auth},
                 CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
         ON CONFLICT (endpoint) DO UPDATE SET
           subscribable_type = EXCLUDED.subscribable_type, subscribable_id = EXCLUDED.subscribable_id,
           public_key = EXCLUDED.public_key, auth_token = EXCLUDED.auth_token, content_encoding = NULL,
           updated_at = EXCLUDED.updated_at"
    ).update().await?;
    Ok(success(StatusCode::OK, "推送订阅已保存", json!([])))
}

pub(super) async fn unsubscribe(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<Unsubscribe>,
) -> laravel::Result<Response> {
    db::query!(
        "DELETE FROM push_subscriptions WHERE subscribable_type = {USER_TYPE}
          AND subscribable_id = {user.user_id} AND endpoint = {input.endpoint}"
    )
    .delete()
    .await?;
    Ok(success(StatusCode::OK, "推送订阅已删除", json!([])))
}

pub(super) fn ready() -> bool {
    let config = laravel::config();
    let settings = config.section::<Settings>();
    settings
        .private_key
        .as_deref()
        .is_some_and(|key| !key.is_empty())
        || settings.pem_file.is_some()
}

pub(super) async fn has_subscriptions(user_id: i64) -> laravel::Result<bool> {
    Ok(db::query!(
        "SELECT EXISTS(SELECT 1 FROM push_subscriptions WHERE subscribable_type = {USER_TYPE}
           AND subscribable_id = {user_id} AND public_key IS NOT NULL AND auth_token IS NOT NULL)"
    )
    .scalar::<bool>()
    .await?
    .unwrap_or(false))
}

pub(super) async fn enqueue_summary(user_id: i64, count: i64) -> laravel::Result<()> {
    Summary { user_id, count }.dispatch().await?;
    Ok(())
}

#[derive(Queueable)]
struct Summary {
    user_id: i64,
    count: i64,
}

#[job(name = "dogeow.notifications.summary", queue = "dogeow-rust", timeout = 120.seconds())]
impl Summary {
    async fn handle(self) -> laravel::Result<()> {
        let payload = serde_json::to_vec(&json!({
            "title": format!("你有 {} 条未读消息", self.count),
            "body": "点击查看",
            "icon": "/480.png",
            "badge": "/80.png",
            "data": { "url": "/" },
        }))?;
        send(self.user_id, 300, &payload).await
    }
}

#[derive(db::FromRow)]
struct Subscription {
    id: i64,
    endpoint: String,
    public_key: String,
    auth_token: String,
    content_encoding: Option<String>,
}

pub(super) async fn send(user_id: i64, ttl: u32, payload: &[u8]) -> laravel::Result<()> {
    if !ready() {
        return Ok(());
    }
    let subscriptions = db::query!(
        "SELECT id, endpoint, public_key, auth_token, content_encoding FROM push_subscriptions
           WHERE subscribable_type = {USER_TYPE} AND subscribable_id = {user_id}
             AND public_key IS NOT NULL AND auth_token IS NOT NULL ORDER BY id"
    )
    .select_as::<Subscription>()
    .await?;
    for subscription in subscriptions {
        let result = deliver(&subscription, ttl, payload).await;
        match result {
            Ok(StatusCode::GONE | StatusCode::NOT_FOUND) => {
                db::query!("DELETE FROM push_subscriptions WHERE id = {subscription.id}
                    AND subscribable_id = {user_id} AND subscribable_type = {USER_TYPE}
                    AND public_key = {subscription.public_key} AND auth_token = {subscription.auth_token}"
                ).delete().await?;
            }
            Ok(status) if status.is_success() => {}
            Ok(status) => {
                tracing::warn!(%status, user_id, subscription_id = subscription.id, "推送服务拒绝了通知")
            }
            Err(_) => tracing::warn!(user_id, subscription_id = subscription.id, "推送通知失败"),
        }
    }
    Ok(())
}

async fn deliver(
    subscription: &Subscription,
    ttl: u32,
    payload: &[u8],
) -> laravel::Result<StatusCode> {
    let url = parse_endpoint(&subscription.endpoint)
        .ok_or_else(|| laravel::Error::msg("推送端点无效"))?;
    let host = url.host_str().expect("推送端点已有主机名").to_owned();
    let config = laravel::config();
    let settings = config.section::<Settings>();
    let payload = encrypt(subscription, ttl, payload, settings)?;
    let addresses = outbound::resolve_public(&host, 443).await?;
    let proxy = settings
        .proxy
        .as_deref()
        .filter(|_| browser_gateway(&host))
        .map(reqwest::Proxy::all)
        .transpose()?;
    let mut request = client::post(url.as_str())
        .configure_transport(move |transport| {
            let transport = transport
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .resolve_to_addrs(&host, &addresses);
            match proxy.clone() {
                Some(proxy) => transport.proxy(proxy),
                None => transport,
            }
        })
        .timeout(12.seconds())
        .header("TTL", ttl.to_string())
        .header("Content-Encoding", payload.content_encoding.to_str())
        .body(payload.content, "application/octet-stream");
    for (name, value) in payload.crypto_headers {
        request = request.header(name, value);
    }
    Ok(request.stream().await?.status())
}

fn encrypt(
    subscription: &Subscription,
    ttl: u32,
    payload: &[u8],
    settings: &Settings,
) -> laravel::Result<web_push::WebPushPayload> {
    let url = &subscription.endpoint;
    let info = SubscriptionInfo::new(
        url.as_str(),
        subscription.public_key.as_str(),
        subscription.auth_token.as_str(),
    );
    let mut signature = if let Some(key) = settings
        .private_key
        .as_deref()
        .filter(|key| !key.is_empty())
    {
        VapidSignatureBuilder::from_base64(key, &info)
    } else if let Some(path) = &settings.pem_file {
        VapidSignatureBuilder::from_pem(std::fs::File::open(path)?, &info)
    } else {
        return Err(laravel::Error::msg("VAPID 未配置"));
    }
    .map_err(|error| laravel::Error::msg(error.to_string()))?;
    if let Some(subject) = &settings.subject {
        signature.add_claim("sub", subject.as_str());
    }
    let signature = signature
        .build()
        .map_err(|error| laravel::Error::msg(error.to_string()))?;
    let mut builder = WebPushMessageBuilder::new(&info);
    let encoding = if subscription.content_encoding.as_deref() == Some("aesgcm") {
        ContentEncoding::AesGcm
    } else {
        ContentEncoding::Aes128Gcm
    };
    builder.set_vapid_signature(signature);
    builder.set_ttl(ttl);
    builder.set_payload(encoding, payload);
    let message = builder
        .build()
        .map_err(|error| laravel::Error::msg(error.to_string()))?;
    Ok(message.payload.expect("推送消息已包含 payload"))
}

fn parse_endpoint(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    (url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.domain().is_some())
    .then_some(url)
}

fn browser_gateway(host: &str) -> bool {
    host == "fcm.googleapis.com"
        || host == "updates.push.services.mozilla.com"
        || host.ends_with(".push.apple.com")
        || host.ends_with(".notify.windows.com")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypts_payload_and_adds_vapid_authorization() {
        let settings = Settings {
            subject: Some("mailto:webpush@example.test".into()),
            private_key: Some("RS0WdYWWo1HajXg3NZR1olzCf31i-ZBGDkFyCs7j1jw".into()),
            ..Settings::default()
        };
        let subscription = Subscription {
            id: 1,
            endpoint: "https://fcm.googleapis.com/fcm/send/fixture".into(),
            public_key: "BLn9b-VR0ca83knDNZ32dCHGyjJp-1riX9ZTN40MqV8K_LpQmLqxC_DoHvqvFXO_nGdAB4W9dogZb_sM-uV4JbY".into(),
            auth_token: "_ordMnz7uTCmrpBTeUV4Bw".into(),
            content_encoding: None,
        };
        let raw = b"{\"title\":\"notification fixture\"}";
        let message = encrypt(&subscription, 300, raw, &settings).unwrap();
        assert_eq!(message.content_encoding, ContentEncoding::Aes128Gcm);
        assert!(!message.content.windows(raw.len()).any(|chunk| chunk == raw));
        assert!(message.crypto_headers.iter().any(|(name, value)| {
            *name == "Authorization" && value.starts_with("vapid t=") && value.contains(", k=")
        }));
    }
}
