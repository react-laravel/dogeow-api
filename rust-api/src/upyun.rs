use std::{collections::HashSet, time::SystemTime};

use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use laravel::config::{Config, Env};
use laravel::http::client;
use laravel::time::ToSpan;
use md5::{Digest, Md5};
use serde::Deserialize;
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

impl Settings {
    fn credentials(&self) -> Option<(&str, &str, &str)> {
        Some((
            self.bucket.as_deref().filter(|value| !value.is_empty())?,
            self.operator.as_deref().filter(|value| !value.is_empty())?,
            self.password.as_deref().filter(|value| !value.is_empty())?,
        ))
    }
}

pub fn configured() -> bool {
    laravel::config()
        .section::<Settings>()
        .credentials()
        .is_some()
}

pub async fn upload(path: &str, mime: &str, bytes: Vec<u8>) -> laravel::Result<Option<String>> {
    let config = laravel::config();
    let settings = config.section::<Settings>();
    let content_md5 = hex::encode(Md5::digest(&bytes));
    let (url, date, authorization) = authorize(settings, "PUT", path, Some(&content_md5))?;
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
    Ok(settings
        .domain
        .as_deref()
        .map(|domain| format!("{}{}", domain.trim_end_matches('/'), encoded_path(path))))
}

#[derive(Deserialize)]
pub struct Entry {
    pub name: String,
    #[serde(default)]
    pub length: i64,
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    files: Vec<Entry>,
    iter: Option<String>,
}

pub async fn list(path: &str) -> laravel::Result<Vec<Entry>> {
    let mut files = Vec::new();
    let mut cursor: Option<String> = None;
    let mut seen = HashSet::new();
    loop {
        let mut request = read_request(path)?
            .header("Accept", "application/json")
            .header("x-list-limit", "1000");
        if let Some(iter) = &cursor {
            request = request.header("x-list-iter", iter);
        }
        let response = request.await?;
        if !response.successful() {
            return Err(laravel::Error::msg(format!(
                "又拍云目录读取失败，HTTP {}",
                response.status()
            )));
        }
        let page: Page = response.json()?;
        files.extend(page.files);
        cursor = page
            .iter
            .or_else(|| response.header("x-upyun-list-iter").map(str::to_owned));
        let Some(iter) = cursor
            .as_deref()
            .filter(|iter| !matches!(*iter, "" | "g2gCZAAEbmV4dGQAA2VvZg"))
        else {
            return Ok(files);
        };
        if !seen.insert(iter.to_owned()) {
            return Err(laravel::Error::msg("又拍云目录分页游标重复"));
        }
    }
}

pub async fn read(path: &str) -> laravel::Result<client::Response> {
    Ok(read_request(path)?.await?)
}

pub fn public_url(path: &str) -> String {
    let config = laravel::config();
    let domain = config
        .section::<Settings>()
        .domain
        .as_deref()
        .unwrap_or_default();
    format!("{}{}", domain.trim_end_matches('/'), encoded_path(path))
}

fn read_request(path: &str) -> laravel::Result<client::PendingRequest> {
    let config = laravel::config();
    let (url, date, authorization) = authorize(config.section::<Settings>(), "GET", path, None)?;
    Ok(client::get(url.as_str())
        .header("Date", date)
        .header("Authorization", authorization)
        .timeout(30.seconds()))
}

fn authorize(
    settings: &Settings,
    method: &str,
    path: &str,
    md5: Option<&str>,
) -> laravel::Result<(Url, String, String)> {
    let (bucket, operator, password) = settings
        .credentials()
        .ok_or_else(|| laravel::Error::msg("又拍云尚未配置"))?;
    let url = target(&settings.host, bucket, path)?;
    let date = httpdate::fmt_http_date(SystemTime::now());
    let key = hex::encode(Md5::digest(password.as_bytes()));
    let mut mac = Hmac::<Sha1>::new_from_slice(key.as_bytes()).expect("HMAC 支持任意长度的密钥");
    mac.update(format!("{method}&{}&{date}", url.path()).as_bytes());
    if let Some(md5) = md5 {
        mac.update(b"&");
        mac.update(md5.as_bytes());
    }
    let authorization = format!(
        "UPYUN {operator}:{}",
        STANDARD.encode(mac.finalize().into_bytes())
    );
    Ok((url, date, authorization))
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
    target.set_path(&format!("{}{}", encoded_path(bucket), encoded_path(path)));
    Ok(target)
}

fn encoded_path(path: &str) -> String {
    use std::fmt::Write;

    let mut encoded = String::from("/");
    for byte in path.trim_start_matches('/').bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            write!(encoded, "%{byte:02X}").expect("写入字符串不会失败");
        }
    }
    encoded
}
