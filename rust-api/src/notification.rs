use laravel::axum::Extension;
use laravel::config::{Config, Env};
use laravel::prelude::*;
use laravel::time::civil::DateTime;
use laravel::{cache, db};
use serde_json::{Value, json};

use crate::api::{message, success};
use crate::auth::{Principal, USER_TYPE, require_user};

mod push;

pub fn configure(config: &mut Config, env: &Env) {
    push::configure(config, env);
}

pub fn routes(route: &mut Router) {
    route.get("/webpush/vapid", push::vapid);
    route.middleware(require_user).group(|route| {
        route.post("/user/push-subscription", push::subscribe);
        route.delete("/user/push-subscription", push::unsubscribe);
        route.get("/notifications/unread", unread);
        route.post("/notifications/{id}/read", mark_read);
        route.post("/notifications/read-all", read_all);
    });
}

#[derive(db::FromRow)]
struct Notification {
    id: String,
    kind: String,
    data: String,
    created_at: DateTime,
    unread_count: i64,
}

async fn unread(Extension(user): Extension<Principal>) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let notifications = db::query!(
        "SELECT id::text, type AS kind, data::text, created_at, COUNT(*) OVER () AS unread_count
          FROM notifications
          WHERE notifiable_type = {USER_TYPE} AND notifiable_id = {user_id} AND read_at IS NULL
          ORDER BY created_at DESC, id DESC LIMIT 50"
    )
    .select_as::<Notification>()
    .await?;
    let count = notifications
        .first()
        .map_or(0, |notification| notification.unread_count);
    let items = notifications
        .into_iter()
        .map(|row| -> laravel::Result<Value> {
            let data: Value = serde_json::from_str(&row.data)?;
            let date = row
                .created_at
                .in_tz("Asia/Shanghai")?
                .strftime("%Y-%m-%dT%H:%M:%S%:z")
                .to_string();
            Ok(json!({ "id": row.id, "type": row.kind, "data": data, "created_at": date }))
        })
        .collect::<laravel::Result<Vec<_>>>()?;
    if count > 0 && push::ready() && push::has_subscriptions(user_id).await? {
        let cooldown = format!("user:{user_id}:unread_summary_push_at");
        if cache::add(&cooldown, true, 5.minutes()).await?
            && let Err(error) = push::enqueue_summary(user_id, count).await
        {
            cache::forget(&cooldown).await?;
            tracing::warn!(%error, user_id, "未读通知汇总入队失败");
        }
    }
    Ok(success(
        StatusCode::OK,
        "Success",
        json!({ "count": count, "items": items }),
    ))
}

async fn mark_read(
    Extension(user): Extension<Principal>,
    Params(id): Params<String>,
) -> laravel::Result<Response> {
    let affected = db::query!(
        "UPDATE notifications SET read_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai',
                updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
          WHERE id::text = {id} AND notifiable_type = {USER_TYPE} AND notifiable_id = {user.user_id} AND read_at IS NULL"
    ).update().await?;
    if affected == 0 {
        return Ok(message(
            StatusCode::NOT_FOUND,
            "No query results for model [Illuminate\\Notifications\\DatabaseNotification]",
        ));
    }
    Ok(success(StatusCode::OK, "已标记为已读", json!([])))
}

async fn read_all(Extension(user): Extension<Principal>) -> laravel::Result<Response> {
    db::query!(
        "UPDATE notifications SET read_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai',
                updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
          WHERE notifiable_type = {USER_TYPE} AND notifiable_id = {user.user_id} AND read_at IS NULL"
    ).update().await?;
    Ok(success(StatusCode::OK, "已全部标记为已读", json!([])))
}
