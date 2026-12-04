use hmac::{Hmac, KeyInit, Mac};
use laravel::config::{Config, Env};
use laravel::http::Request;
use laravel::time::Timestamp;
use sha2::Sha256;

struct SigningKeys(Vec<String>);

pub(crate) fn configure(config: &mut Config, env: &Env) {
    let previous = env.get::<String>("APP_PREVIOUS_KEYS").unwrap_or_default();
    let primary = env.get::<String>("APP_KEY");
    let keys = primary
        .into_iter()
        .chain(
            previous
                .split(',')
                .map(str::trim)
                .filter(|key| !key.is_empty())
                .map(str::to_owned),
        )
        .collect();
    config.set(SigningKeys(keys));
}

pub(super) fn raw_url(id: i64, origin: &str) -> laravel::Result<String> {
    let config = laravel::config();
    let keys = config.section::<SigningKeys>();
    let key = keys
        .0
        .first()
        .ok_or_else(|| laravel::Error::msg("未配置网盘 URL 的应用签名密钥"))?;
    let expires = Timestamp::now().as_second() + 3600;
    let unsigned = format!(
        "{}/api/cloud/files/{id}/raw?expires={expires}",
        origin.trim_end_matches('/')
    );
    Ok(format!(
        "{unsigned}&signature={}",
        hex::encode(sign(key, &unsigned).finalize().into_bytes())
    ))
}

pub(super) fn valid(request: &Request) -> bool {
    let mut query = Vec::new();
    let mut signature = None;
    let mut expires = None;
    for field in request.uri().query().unwrap_or_default().split('&') {
        match field.split_once('=') {
            Some(("signature", value)) if signature.is_none() => {
                let Ok(decoded) = hex::decode(value) else {
                    return false;
                };
                signature = Some(decoded);
            }
            Some(("signature", _)) => return false,
            Some(("expires", value)) if expires.is_none() => {
                let Ok(timestamp) = value.parse::<i64>() else {
                    return false;
                };
                expires = Some(timestamp);
                query.push(field);
            }
            Some(("expires", _)) => return false,
            _ => query.push(field),
        }
    }
    let (Some(signature), Some(expires)) = (signature, expires) else {
        return false;
    };
    if signature.len() != 32 || expires < Timestamp::now().as_second() {
        return false;
    }
    let original = format!(
        "{}?{}",
        request.url().trim_end_matches('/'),
        query.join("&")
    );
    laravel::config()
        .section::<SigningKeys>()
        .0
        .iter()
        .any(|key| sign(key, &original).verify_slice(&signature).is_ok())
}

fn sign(key: &str, message: &str) -> Hmac<Sha256> {
    // PHP URL 生成器使用配置中的原始 APP_KEY（包含 base64: 前缀）。
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC 支持任意长度的密钥");
    mac.update(message.as_bytes());
    mac
}
