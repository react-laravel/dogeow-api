use laravel::db;
use laravel::http::{HeaderMap, header};
use sha2::{Digest, Sha256};

pub async fn bearer_admin(headers: &HeaderMap) -> laravel::Result<Option<bool>> {
    let Some((id, secret)) = bearer_token(headers) else {
        return Ok(None);
    };
    let digest = hex::encode(Sha256::digest(secret.as_bytes()));
    let user_type = r"App\Models\User";

    // 旧表的无时区时间戳按 PHP 应用时区读写。
    let admin = db::query!(
        "UPDATE personal_access_tokens AS token
         SET last_used_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai',
             updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
         FROM users
         WHERE token.token = {digest}
           AND ({id}::bigint IS NULL OR token.id = {id})
           AND token.tokenable_type = {user_type}
           AND token.tokenable_id = users.id
           AND (token.expires_at IS NULL OR token.expires_at >= CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
         RETURNING users.is_admin"
    )
    .scalar::<bool>()
    .await?;

    Ok(admin)
}

fn bearer_token(headers: &HeaderMap) -> Option<(Option<i64>, &str)> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer") || token.is_empty() {
        return None;
    }

    match token.split_once('|') {
        Some((id, secret))
            if id.bytes().all(|byte| byte.is_ascii_digit()) && !secret.is_empty() =>
        {
            Some((Some(id.parse().ok()?), secret))
        }
        Some(_) => None,
        None => Some((None, token)),
    }
}
