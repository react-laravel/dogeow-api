use laravel::axum::Extension;
use laravel::db;
use laravel::prelude::*;
use laravel::time::civil::DateTime;
use laravel::validation::Sometimes;
use serde::Serialize;
use serde_json::{Value, json};

use crate::api::{LegacyFlag, invalid, legacy_timestamp};
use crate::auth::Principal;

pub(super) fn routes(route: &mut Router) {
    route.get("/word/settings", show);
    route.put("/word/settings", update);
    route.patch("/word/settings", update);
}

#[derive(db::FromRow, Serialize)]
pub(super) struct Setting {
    id: i64,
    user_id: i64,
    pub daily_new_words: i32,
    pub review_multiplier: i32,
    pub current_book_id: Option<i64>,
    is_auto_pronounce: LegacyFlag,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

#[laravel::input]
#[validate(anyone)]
struct Change {
    #[validate(min_value(1), max_value(100))]
    daily_new_words: Sometimes<i32>,
    #[validate(min_value(1), max_value(3))]
    review_multiplier: Sometimes<i32>,
    current_book_id: Sometimes<Option<i64>>,
    is_auto_pronounce: Sometimes<bool>,
}

pub(super) async fn get(user_id: i64) -> laravel::Result<Setting> {
    if let Some(setting) = db::query!("SELECT * FROM user_word_settings WHERE user_id = {user_id}")
        .select_one_as::<Setting>()
        .await?
    {
        return Ok(setting);
    }
    db::query!(
        "INSERT INTO user_word_settings (user_id, created_at, updated_at)
         VALUES ({user_id}, CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
         ON CONFLICT (user_id) DO NOTHING"
    ).update().await?;
    db::query!("SELECT * FROM user_word_settings WHERE user_id = {user_id}")
        .select_one_as::<Setting>()
        .await?
        .or_abort(500)
}

async fn show(Extension(user): Extension<Principal>) -> laravel::Result<Json<Value>> {
    Ok(Json(view(get(user.user_id).await?).await?))
}

async fn update(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<Change>,
) -> laravel::Result<Response> {
    let current_book = input.current_book_id.present().copied().flatten();
    if let Some(id) = current_book
        && db::query!("SELECT id FROM word_books WHERE id = {id}")
            .scalar::<i64>()
            .await?
            .is_none()
    {
        return Ok(invalid("current_book_id", "所选单词书不存在。"));
    }
    let setting = get(user.user_id).await?;
    let has_book = input.current_book_id.present().is_some();
    let daily = input.daily_new_words.present().copied();
    let reviews = input.review_multiplier.present().copied();
    let auto = input.is_auto_pronounce.present().copied().map(i32::from);
    let record = db::query!(
        "UPDATE user_word_settings SET
           daily_new_words = COALESCE({daily}, daily_new_words),
           review_multiplier = COALESCE({reviews}, review_multiplier),
           current_book_id = CASE WHEN {has_book} THEN {current_book} ELSE current_book_id END,
           is_auto_pronounce = CASE WHEN {auto}::int IS NULL THEN is_auto_pronounce
               ELSE (jsonb_populate_record(NULL::user_word_settings, jsonb_build_object('is_auto_pronounce', {auto}::int))).is_auto_pronounce END,
           updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
         WHERE id = {setting.id} RETURNING *"
    ).select_one_as::<Setting>().await?.or_abort(500)?;
    Ok(Json(json!({ "message": "设置更新成功", "setting": view(record).await? })).into_response())
}

async fn view(setting: Setting) -> laravel::Result<Value> {
    let book = match setting.current_book_id {
        Some(id) => super::books::model(id).await?,
        None => None,
    };
    let mut json = serde_json::to_value(setting)?;
    json["current_book"] = serde_json::to_value(book)?;
    Ok(json)
}
