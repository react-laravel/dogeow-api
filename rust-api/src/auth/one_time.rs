use laravel::config::redis::ConnectionConfig;
use laravel::config::{Config, Env};
use laravel::redis;
use laravel::str::Str;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;

struct KeyPrefix {
    redis: String,
    php_redis: String,
    php_cache: String,
}

const PHP_CACHE_CONNECTION: &str = "php-cache";

pub(super) fn configure(config: &mut Config, env: &Env) {
    let app = config.app.name.slug().replace('-', "_");
    let redis_prefix = env
        .get::<String>("REDIS_PREFIX")
        .unwrap_or_else(|| format!("{app}_database_"));
    // Rust 自己的 CACHE_PREFIX 可能与 PHP 不同，读取 PHP 缓存时使用部署时导出的 PHP 实际值。
    config.set(KeyPrefix {
        php_redis: env
            .get("PHP_REDIS_PREFIX")
            .unwrap_or_else(|| redis_prefix.clone()),
        redis: redis_prefix,
        php_cache: env
            .get("PHP_CACHE_PREFIX")
            .or_else(|| env.get("CACHE_PREFIX"))
            .unwrap_or_else(|| format!("{app}_cache_")),
    });
    let redis_url = env
        .get::<String>("REDIS_URL")
        .unwrap_or_else(|| legacy_redis_url(env));
    if env.get::<String>("REDIS_URL").is_none() {
        config.redis.add_connection(
            "default",
            ConnectionConfig::new(redis_url.clone()).database(env.get("REDIS_DB").unwrap_or(0)),
        );
        config.redis.add_connection(
            "cache",
            ConnectionConfig::new(redis_url.clone())
                .database(env.get("REDIS_CACHE_DB").unwrap_or(1)),
        );
    }
    config.redis.add_connection(
        PHP_CACHE_CONNECTION,
        ConnectionConfig::new(redis_url.clone()).database(
            env.get("PHP_CACHE_REDIS_DB")
                .or_else(|| env.get("REDIS_CACHE_DB"))
                .unwrap_or(1),
        ),
    );
    config.redis.add_connection(
        "sessions",
        ConnectionConfig::new(redis_url).database(env.get("REDIS_SESSION_DB").unwrap_or(2)),
    );
    if config.session.connection.is_none() {
        config.session.connection = Some("sessions".into());
    }
}

fn legacy_redis_url(env: &Env) -> String {
    let host = env
        .get::<String>("REDIS_HOST")
        .unwrap_or_else(|| "127.0.0.1".into());
    let port = env.get("REDIS_PORT").unwrap_or(6379);
    let user = env.get::<String>("REDIS_USERNAME");
    let password = env.get::<String>("REDIS_PASSWORD");
    if host.starts_with('/') {
        let mut address = Url::parse("redis+unix:///").expect("有效的本地 Redis URL");
        address.set_path(&host);
        let mut query = address.query_pairs_mut();
        if let Some(user) = user {
            query.append_pair("user", &user);
        }
        if let Some(password) = password {
            query.append_pair("pass", &password);
        }
        drop(query);
        return address.into();
    }
    let mut address = Url::parse("redis://127.0.0.1").expect("有效的 Redis URL");
    address.set_host(Some(&host)).expect("REDIS_HOST 无效");
    address.set_port(Some(port)).expect("REDIS_PORT 无效");
    if let Some(user) = user {
        address.set_username(&user).expect("Redis URL 支持用户名");
    }
    if let Some(password) = password {
        address
            .set_password(Some(&password))
            .expect("Redis URL 支持密码");
    }
    address.into()
}

pub(super) fn php_key(key: &str) -> String {
    format!("{}{key}", laravel::config().section::<KeyPrefix>().redis)
}

pub(super) async fn store(key: &str, value: &str, ttl: u64) -> laravel::Result<()> {
    let () = redis::default_connection()?
        .command("SETEX")
        .arg(key)
        .arg(ttl)
        .arg(value)
        .await?;
    Ok(())
}

pub(super) async fn take(key: &str) -> laravel::Result<Option<String>> {
    atomic_take(redis::default_connection()?, key).await
}

pub(super) async fn take_php_cache(key: &str) -> laravel::Result<Option<String>> {
    atomic_take(
        redis::connection(PHP_CACHE_CONNECTION)?,
        &php_cache_key(key),
    )
    .await
}

pub(super) fn php_cache_key(key: &str) -> String {
    let config = laravel::config();
    let prefixes = config.section::<KeyPrefix>();
    format!("{}{}{key}", prefixes.php_redis, prefixes.php_cache)
}

#[cfg(test)]
pub(super) fn php_cache_connection() -> laravel::Result<redis::Connection> {
    redis::connection(PHP_CACHE_CONNECTION)
}

async fn atomic_take(connection: redis::Connection, key: &str) -> laravel::Result<Option<String>> {
    // 兼容 GETDEL 之前的 Redis，读取和删除仍属于同一次原子操作。
    connection
        .command("EVAL")
        .arg("local value = redis.call('GET', KEYS[1]); if value then redis.call('DEL', KEYS[1]); end; return value")
        .arg(1)
        .arg(key)
        .await
}

pub(super) fn random_bytes() -> laravel::Result<[u8; 32]> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| laravel::Error::msg("系统随机数不可用"))?;
    Ok(bytes)
}

pub(super) fn secret_matches(expected: &str, supplied: &str) -> bool {
    let left = Sha256::digest(expected.as_bytes());
    let right = Sha256::digest(supplied.as_bytes());
    bool::from(left.ct_eq(&right))
}
