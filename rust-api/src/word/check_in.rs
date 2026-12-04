use std::collections::HashMap;

use laravel::axum::Extension;
use laravel::prelude::*;
use laravel::time::civil::{Date, DateTime};
use laravel::validation::ValidRequest;
use laravel::{cache, db};
use serde::Serialize;
use serde_json::{Value, json};

use crate::api::{failure, invalid, legacy_timestamp, message};
use crate::auth::Principal;

pub(super) fn routes(route: &mut Router) {
    route.post("/word/check-in", check_in);
    route.get("/word/calendar/year/{year}", year);
    route.get("/word/calendar/last365", last_year);
    route.get("/word/calendar/{year}/{month}", month);
    route.get("/word/stats", stats);
}

#[laravel::input]
#[validate(anyone)]
struct Input {
    local_date: Option<String>,
}

#[derive(db::FromRow, Serialize)]
struct CheckIn {
    id: i64,
    user_id: i64,
    #[serde(serialize_with = "date_timestamp")]
    check_in_date: Date,
    new_words_count: i32,
    review_words_count: i32,
    study_duration: i32,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

async fn check_in(
    Extension(user): Extension<Principal>,
    input: ValidRequest<Input>,
) -> laravel::Result<Response> {
    let (input, request) = input.into_parts();
    let date = match input
        .local_date
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        Some(value) => match value.parse::<Date>() {
            Ok(date) if date.year() > 0 => date,
            _ => {
                return Ok(invalid(
                    "local_date",
                    "日期必须使用有效的 YYYY-MM-DD 格式。",
                ));
            }
        },
        None => super::today()?,
    };
    let Some(key) = request
        .header("x-idempotency-key")
        .filter(|key| !key.is_empty())
    else {
        return Ok(Json(store(user.user_id, date).await?).into_response());
    };
    if key.len() > 128
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Ok(failure(
            StatusCode::BAD_REQUEST,
            "Invalid X-Idempotency-Key: must be 1-128 alphanumeric characters, dashes, or underscores",
        ));
    }
    let key = format!("word:check-in:{}:{key}", user.user_id);
    let lock = cache::lock(&format!("{key}:lock"), 10.seconds())?;
    let saved = lock
        .get(async || -> laravel::Result<(Value, bool)> {
            if let Some(payload) = cache::get::<Value>(&key).await? {
                return Ok((payload, true));
            }
            let payload = store(user.user_id, date).await?;
            cache::put(&key, &payload, 24.hours()).await?;
            Ok((payload, false))
        })
        .await?;
    Ok(match saved {
        Some((payload, true)) => {
            Response::new(Json(payload)).with_header("X-Idempotent-Replay", "true")
        }
        Some((payload, false)) => Json(payload).into_response(),
        None => message(StatusCode::TOO_MANY_REQUESTS, "请求正在处理中，请稍后重试"),
    })
}

async fn store(user_id: i64, day: Date) -> laravel::Result<Value> {
    let date = day.to_string();
    let inserted = db::query!(
        "INSERT INTO user_word_check_ins
           (user_id, check_in_date, new_words_count, review_words_count, study_duration, created_at, updated_at)
         SELECT {user_id}, {date}::date,
           COUNT(*) FILTER (WHERE created_at >= {date}::date AND created_at < {date}::date + 1),
           COUNT(*) FILTER (WHERE last_review_at >= {date}::date AND last_review_at < {date}::date + 1),
           0, CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
           FROM user_words
          WHERE user_id = {user_id} AND status <> 0
         ON CONFLICT (user_id, check_in_date) DO NOTHING
         RETURNING *"
    ).select_one_as::<CheckIn>().await?;
    if let Some(record) = inserted {
        return Ok(json!({ "message": "打卡成功", "check_in": record }));
    }
    let record = db::query!("SELECT * FROM user_word_check_ins WHERE user_id = {user_id} AND check_in_date = {date}::date")
        .select_one_as::<CheckIn>().await?.or_abort(404)?;
    Ok(json!({ "message": "今天已经打卡过了", "check_in": record }))
}

fn date_timestamp<S: serde::Serializer>(date: &Date, serializer: S) -> Result<S::Ok, S::Error> {
    legacy_timestamp(&Some(date.at(0, 0, 0, 0)), serializer)
}

async fn month(
    Extension(user): Extension<Principal>,
    Params((year, month)): Params<(i16, i8)>,
) -> laravel::Result<Response> {
    let first = match Date::new(year, month, 1) {
        Ok(date) if date.year() > 0 => date,
        _ => return Ok(invalid("month", "年月无效。")),
    };
    let calendar = calendar(user.user_id, first, first.last_of_month()).await?;
    Ok(Json(json!({ "year": year, "month": month, "calendar": calendar })).into_response())
}

async fn year(
    Extension(user): Extension<Principal>,
    Params(year): Params<i16>,
) -> laravel::Result<Response> {
    let first = match Date::new(year, 1, 1) {
        Ok(date) if date.year() > 0 => date,
        _ => return Ok(invalid("year", "年份无效。")),
    };
    let calendar = calendar(user.user_id, first, first.last_of_year()).await?;
    Ok(Json(json!({ "year": year, "calendar": calendar })).into_response())
}

async fn last_year(Extension(user): Extension<Principal>) -> laravel::Result<Json<Value>> {
    let end = super::today()?;
    let start = end.checked_sub(364.days())?;
    let calendar = calendar(user.user_id, start, end).await?;
    Ok(Json(
        json!({ "start_date": start, "end_date": end, "calendar": calendar }),
    ))
}

async fn calendar(user_id: i64, first: Date, end: Date) -> laravel::Result<Vec<Value>> {
    let start = first.to_string();
    let stop = end.to_string();
    let existing = db::query!(
        "SELECT * FROM user_word_check_ins WHERE user_id = {user_id}
        AND check_in_date BETWEEN {start}::date AND {stop}::date"
    )
    .select_as::<CheckIn>()
    .await?
    .into_iter()
    .map(|row| (row.check_in_date, row))
    .collect::<HashMap<_, _>>();
    let mut result = Vec::new();
    let mut date = first;
    loop {
        let row = existing.get(&date);
        result.push(json!({
            "date": date,
            "checked": row.is_some(),
            "new_words_count": row.map_or(0, |row| row.new_words_count),
            "review_words_count": row.map_or(0, |row| row.review_words_count),
        }));
        if date == end {
            return Ok(result);
        }
        date = date.tomorrow()?;
    }
}

#[derive(db::FromRow)]
struct Stats {
    days: i64,
    learned: i64,
    total: i32,
    learned_in_book: i64,
    today: bool,
}

async fn stats(Extension(user): Extension<Principal>) -> laravel::Result<Json<Value>> {
    let user_id = user.user_id;
    let date = super::today()?.to_string();
    let stats = db::query!(
        "WITH book AS (
            SELECT id, total_words FROM word_books WHERE id =
                (SELECT current_book_id FROM user_word_settings WHERE user_id = {user_id})
        )
        SELECT (SELECT COUNT(*) FROM user_word_check_ins WHERE user_id = {user_id}) AS days,
               (SELECT COUNT(DISTINCT word_id) FROM user_words WHERE user_id = {user_id} AND status <> 0) AS learned,
               COALESCE((SELECT total_words FROM book), 0) AS total,
               (SELECT COUNT(DISTINCT word_id) FROM user_words WHERE user_id = {user_id} AND status <> 0
                 AND word_book_id = (SELECT id FROM book)) AS learned_in_book,
               EXISTS(SELECT 1 FROM user_word_check_ins WHERE user_id = {user_id} AND check_in_date = {date}::date) AS today"
    ).select_one_as::<Stats>().await?.or_abort(500)?;
    let progress = if stats.total > 0 {
        (stats.learned_in_book as f64 * 10000.0 / f64::from(stats.total)).round() / 100.0
    } else {
        0.0
    };
    Ok(Json(json!({
        "check_in_days": stats.days,
        "learned_words_count": stats.learned,
        "total_words": stats.total,
        "progress_percentage": progress,
        "today_checked_in": stats.today,
    })))
}
