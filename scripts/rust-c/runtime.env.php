<?php

declare(strict_types=1);

// 以现有应用用户运行，使用线上同一套配置解析规则生成 Rust 专用覆盖项。
require '/usr/local/libexec/dogeow-api-runtime.php';
$app = dogeowApplication();
$app->make(Illuminate\Contracts\Console\Kernel::class)->bootstrap();

$database = config('database.connections.pgsql');
$redis = config('database.redis.default');
if (($database['host'] ?? '') !== '127.0.0.1' || ($redis['host'] ?? '') !== '127.0.0.1') {
    fwrite(STDERR, "部署配置与服务器 C 的数据库地址不一致。\n");
    exit(1);
}
$credentials = rawurlencode((string) $database['username']) . ':' . rawurlencode((string) $database['password']);
$redisPassword = (string) ($redis['password'] ?? '');
$redisUser = rawurlencode((string) ($redis['username'] ?? 'default'));
$redisAuth = $redisPassword === '' ? '' : $redisUser . ':' . rawurlencode($redisPassword) . '@';

$overrides = [
    'DATABASE_URL' => 'postgresql://' . $credentials . '@127.0.0.1:' . (int) $database['port']
        . '/' . rawurlencode((string) $database['database']) . '?sslmode=' . rawurlencode((string) ($database['sslmode'] ?? 'prefer')),
    'REDIS_URL' => 'redis://' . $redisAuth . '127.0.0.1:' . (int) $redis['port'],
    'DB_CONNECTION' => 'postgres',
    'SESSION_CONNECTION' => 'default',
    'SESSION_COOKIE' => 'dogeow_rust_session',
    'QUEUE_CONNECTION' => 'redis',
    'REDIS_QUEUE_CONNECTION' => 'default',
    'REDIS_QUEUE' => 'dogeow-rust',
    'CACHE_PREFIX' => 'dogeow_rust_cache:',
    // 切换期间 Rust 需要读取 PHP 已写入的 OAuth state，必须使用 PHP 的实际键前缀和库号。
    'PHP_REDIS_PREFIX' => (string) config('database.redis.options.prefix', ''),
    'PHP_CACHE_PREFIX' => (string) config('cache.prefix', ''),
    'PHP_CACHE_REDIS_DB' => (string) (int) config('database.redis.cache.database', 1),
    'LARAVEL_STORAGE_PATH' => '/var/www/dogeow-api/shared/storage',
    'MUSIC_DIRECTORY' => '/var/www/dogeow-api/current/public/musics',
    'REVERB_HOST' => '127.0.0.1',
    'REVERB_PORT' => '18080',
    'REVERB_SCHEME' => 'http',
    'RMBG_API_URL' => (string) config('services.rmbg.url'),
    'DOGEOW_RMBG_LINK_AVAILABLE' => filled(config('services.rmbg.url')) ? 'true' : 'false',
];
foreach ($overrides as $key => $value) {
    if (str_contains($value, "\n") || str_contains($value, "\r")) {
        fwrite(STDERR, "Rust 运行配置包含多行值。\n");
        exit(1);
    }
    printf("%s=\"%s\"\n", $key, addcslashes($value, "\\\""));
}
