use std::time::SystemTime;

use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use laravel::config::{Config, Env};
use laravel::http::client;
use laravel::time::ToSpan;
use md5::{Digest, Md5};
use sha1::Sha1;
use url::Url;

struct Settings {
    bucket: Option<String>,
    operator: Option<String>,
    password: Option<String>,
    host: String,
    domain: Option<String>,
}

pub fn configure(config: &mut Config, env: &Env) {
    config.set(Settings {
        bucket: env.get("UPYUN_BUCKET"),
        operator: env.get("UPYUN_OPERATOR"),
        password: env.get("UPYUN_PASSWORD"),
        host: env
            .get("UPYUN_API_HOST")
            .unwrap_or_else(|| "v0.api.upyun.com".into()),
        domain: env.get("UPYUN_DOMAIN"),
    });
}

pub async fn upload(path: &str, mime: &str, bytes: Vec<u8>) -> laravel::Result<Option<String>> {
    let config = laravel::config();
    let settings = config.section::<Settings>();
    let (Some(bucket), Some(operator), Some(password)) = (
        settings.bucket.as_deref(),
        settings.operator.as_deref(),
        settings.password.as_deref(),
    ) else {
        return Err(laravel::Error::msg("又拍云尚未配置"));
    };
    let url = target(&settings.host, bucket, path)?;
    let content_md5 = hex::encode(Md5::digest(&bytes));
    let date = httpdate::fmt_http_date(SystemTime::now());
    let key = hex::encode(Md5::digest(password.as_bytes()));
    let mut mac = Hmac::<Sha1>::new_from_slice(key.as_bytes()).expect("HMAC 支持任意长度的密钥");
    mac.update(format!("PUT&{}&{date}&{content_md5}", url.path()).as_bytes());
    let authorization = format!(
        "UPYUN {operator}:{}",
        STANDARD.encode(mac.finalize().into_bytes())
    );
    let response = client::put(url.as_str())
        .header("Authorization", authorization)
        .header("Date", date)
        .header("Content-MD5", content_md5)
        .header("Content-Length", bytes.len().to_string())
        .body(bytes, mime)
        .timeout(60.seconds())
        .await?;
    if !response.successful() {
        return Err(laravel::Error::msg(format!(
            "又拍云上传失败，HTTP {}",
            response.status()
        )));
    }
    Ok(settings.domain.as_deref().map(|domain| {
        let remote = url
            .path()
            .split_once('/')
            .and_then(|(_, rest)| rest.split_once('/'))
            .map_or(path, |(_, rest)| rest);
        format!(
            "{}/{}",
            domain.trim_end_matches('/'),
            remote.trim_start_matches('/')
        )
    }))
}

fn target(host: &str, bucket: &str, path: &str) -> laravel::Result<Url> {
    let mut target = Url::parse(&format!("https://{host}/"))?;
    if !target.username().is_empty()
        || target.password().is_some()
        || target.path() != "/"
        || target.query().is_some()
        || target.fragment().is_some()
    {
        return Err(laravel::Error::msg("又拍云地址必须是合法的主机名"));
    }
    {
        let mut segments = target
            .path_segments_mut()
            .map_err(|_| laravel::Error::msg("又拍云地址无效"))?;
        segments
            .clear()
            .push(bucket)
            .extend(path.split('/').filter(|part| !part.is_empty()));
    }
    Ok(target)
}
