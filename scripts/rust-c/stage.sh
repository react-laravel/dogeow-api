#!/bin/bash
set -euo pipefail
umask 027

release_sha="${1:?需要 Git 提交 SHA}"
[[ "$release_sha" =~ ^[a-f0-9]{40}$ ]] || exit 2
[[ "$(id -u)" -eq 0 ]] || exit 2
staged="$(cd -- "${2:?需要运行包目录}" && pwd)"
base=/var/www/dogeow-api-rust

cd "$staged"
sha256sum --strict --check dogeow-api.sha256
install -d -m 0750 -o root -g dogeow-api "$base/releases"
install -d -m 0755 "$base/releases/$release_sha"
install -m 0755 dogeow-api "$base/releases/$release_sha/dogeow-api"
install -m 0755 run "$base/run"
install -m 0644 dogeow-api-rust@.service dogeow-api-rust-scheduler.timer /etc/systemd/system/
runtime_env="$(mktemp "$base/.runtime.XXXXXX")"
trap 'rm -f -- "$runtime_env"' EXIT
sudo -u dogeow-api /usr/bin/php8.5 -d display_errors=0 < runtime.env.php > "$runtime_env"
chown root:dogeow-api "$runtime_env"
chmod 0640 "$runtime_env"
mv -f -- "$runtime_env" "$base/runtime.env"

ln -sfn -- "releases/$release_sha" "$base/.next"
mv -T -- "$base/.next" "$base/current"
systemctl daemon-reload
services=(dogeow-api-rust@reverb.service dogeow-api-rust@http.service dogeow-api-rust@worker.service)
for unit in "${services[@]}"; do
    if systemctl is-failed --quiet "$unit"; then
        systemctl reset-failed "$unit"
    fi
done
# worker 常驻进程会一直持有旧二进制，必须随发布一起重启；定时器需要显式启用才会触发。
systemctl enable "${services[@]}" dogeow-api-rust-scheduler.timer
systemctl restart "${services[@]}"
systemctl start dogeow-api-rust-scheduler.timer

# 保留最近 5 个版本用于回滚，当前版本始终保留。
current="$(basename -- "$(readlink -- "$base/current")")"
{ ls -1t -- "$base/releases" | grep -E '^[a-f0-9]{40}$' | grep -vxF -- "$current" || true; } \
    | tail -n +5 | while read -r old; do rm -rf -- "${base:?}/releases/$old"; done
