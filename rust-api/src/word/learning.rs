use laravel::axum::Extension;
use laravel::db;
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::api::success;
use crate::auth::Principal;

use super::{books, missing, settings};

const INTERVALS: [i32; 8] = [1, 2, 4, 7, 15, 30, 60, 180];

pub(super) fn routes(route: &mut Router) {
    route.get("/word/daily", daily);
    route.get("/word/review", review);
    route.get("/word/fill-blank", fill_blank);
    route.get("/word/progress", progress);
    route.post("/word/mark/{id}", mark);
    route.post("/word/simple/{id}", simple);
}

async fn daily(Extension(user): Extension<Principal>) -> laravel::Result<Json<Value>> {
    let user_id = user.user_id;
    let profile = settings::get(user_id).await?;
    let Some(book) = profile.current_book_id else {
        return Ok(collection(Vec::new()));
    };
    if db::query!("SELECT id FROM word_books WHERE id = {book}")
        .scalar::<i64>()
        .await?
        .is_none()
    {
        return Ok(collection(Vec::new()));
    }
    let mut rows = due(user_id, book, &profile).await?;
    let limit = i64::from(profile.daily_new_words.max(0));
    let ids = db::query!(
        "SELECT w.id FROM word_book_word p JOIN words w ON w.id = p.word_id WHERE p.word_book_id = {book}
           AND NOT EXISTS(SELECT 1 FROM user_words u WHERE u.user_id = {user_id} AND u.word_id = w.id
             AND u.word_book_id = {book} AND u.status <> 0)
         ORDER BY p.sort_order, w.id LIMIT {limit}"
    ).select_as::<i64>().await?;
    rows.extend(books::resources(&ids, false).await?);
    Ok(collection(rows))
}

async fn review(Extension(user): Extension<Principal>) -> laravel::Result<Json<Value>> {
    let profile = settings::get(user.user_id).await?;
    if let Some(book) = profile.current_book_id {
        return Ok(collection(due(user.user_id, book, &profile).await?));
    }
    Ok(collection(Vec::new()))
}

async fn due(user_id: i64, book: i64, profile: &settings::Setting) -> laravel::Result<Vec<Value>> {
    let limit =
        i64::from(profile.daily_new_words.max(0)) * i64::from(profile.review_multiplier.max(0));
    let ids = db::query!(
        "SELECT u.word_id FROM user_words u JOIN words w ON w.id = u.word_id
          WHERE u.user_id = {user_id} AND u.word_book_id = {book} AND u.status NOT IN (0,4)
            AND u.next_review_at <= CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
          ORDER BY u.next_review_at, u.id LIMIT {limit}"
    )
    .select_as::<i64>()
    .await?;
    books::resources(&ids, true).await
}

async fn fill_blank(Extension(user): Extension<Principal>) -> laravel::Result<Json<Value>> {
    let profile = settings::get(user.user_id).await?;
    let count = i64::from(profile.daily_new_words.max(0));
    let candidates = count * 3;
    let ids = db::query!(
        "WITH pool AS (
            SELECT u.word_id FROM user_words u JOIN words w ON w.id = u.word_id
             WHERE u.user_id = {user.user_id} AND u.status NOT IN (0,4)
               AND CASE WHEN jsonb_typeof(w.example_sentences::jsonb) = 'array'
                     THEN jsonb_array_length(w.example_sentences::jsonb) ELSE 0 END > 0
             ORDER BY u.id LIMIT {candidates}
         )
         SELECT word_id FROM pool ORDER BY RANDOM() LIMIT {count}"
    )
    .select_as::<i64>()
    .await?;
    Ok(collection(books::resources(&ids, false).await?))
}

#[derive(Debug, Default, db::FromRow)]
struct Progress {
    learned: i64,
    mastered: i64,
    difficult: i64,
    simple: i64,
}

async fn progress(Extension(user): Extension<Principal>) -> laravel::Result<Response> {
    let profile = settings::get(user.user_id).await?;
    let (total, counts) = if let Some(book) = profile.current_book_id {
        let Some(total) = db::query!("SELECT total_words FROM word_books WHERE id = {book}")
            .scalar::<i32>()
            .await?
        else {
            return Ok(error(StatusCode::NOT_FOUND, "单词书不存在"));
        };
        let counts = db::query!(
            "SELECT COUNT(*) FILTER (WHERE status <> 0) AS learned,
                   COUNT(*) FILTER (WHERE status = 2) AS mastered,
                   COUNT(*) FILTER (WHERE status = 3) AS difficult,
                   COUNT(*) FILTER (WHERE status = 4) AS simple
             FROM user_words WHERE user_id = {user.user_id} AND word_book_id = {book}"
        )
        .select_one_as::<Progress>()
        .await?
        .unwrap_or_default();
        (total, counts)
    } else {
        (0, Progress::default())
    };
    let percentage = if total > 0 {
        (counts.learned as f64 * 10000.0 / f64::from(total)).round() / 100.0
    } else {
        0.0
    };
    Ok(success(
        StatusCode::OK,
        "Success",
        json!({
            "total_words": total,
            "learned_words": counts.learned,
            "mastered_words": counts.mastered,
            "difficult_words": counts.difficult,
            "simple_words": counts.simple,
            "progress_percentage": percentage,
        }),
    ))
}

#[laravel::input]
#[validate(anyone)]
struct Mark {
    #[validate(required)]
    remembered: bool,
}

#[derive(db::FromRow)]
struct Study {
    id: i64,
    status: i32,
    stage: i32,
    ease: i32,
    wrong_count: i32,
}

async fn mark(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    Valid(input): Valid<Mark>,
) -> laravel::Result<Response> {
    ensure_word(id).await?;
    let profile = settings::get(user.user_id).await?;
    let Some(book) = profile.current_book_id else {
        return Ok(if input.remembered {
            error(StatusCode::UNPROCESSABLE_ENTITY, "请先选择单词书")
        } else {
            marked()
        });
    };
    db::transaction(async |tx| {
        if input.remembered {
            db::query!(tx,
                "INSERT INTO user_words (user_id, word_id, word_book_id, status, stage, ease_factor, created_at, updated_at)
                 VALUES ({user.user_id}, {id}, {book}, 1, 0, 2.50,
                   CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
                 ON CONFLICT (user_id, word_id, word_book_id) DO NOTHING"
            ).update().await?;
        }
        let Some(study) = db::query!(tx, "SELECT id, status, stage, ROUND(ease_factor * 100)::int AS ease, wrong_count
                FROM user_words WHERE user_id = {user.user_id} AND word_id = {id} AND word_book_id = {book} FOR UPDATE"
        ).select_one_as::<Study>().await? else { return Ok(()); };
        let (stage, ease) = if study.status == 0 { (0, 250) } else { (study.stage, study.ease) };
        let remembered = i32::from(input.remembered);
        let forgotten = 1 - remembered;
        let stage = (stage + remembered - forgotten).clamp(0, 7);
        let ease = (ease + remembered * 15 - forgotten * 20).clamp(130, 300);
        let days = if input.remembered { INTERVALS[stage as usize] } else { 0 };
        let status = if stage >= 7 { 2 } else if study.wrong_count + forgotten >= 3 { 3 } else { 1 };
        db::query!(tx,
            "UPDATE user_words SET status = {status}, stage = {stage}, ease_factor = {ease}::numeric / 100,
                 review_count = review_count + 1, correct_count = correct_count + {remembered},
                 wrong_count = wrong_count + {forgotten}, last_review_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai',
                 next_review_at = (CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai') + MAKE_INTERVAL(days => {days}),
                 updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
             WHERE id = {study.id}"
        ).update().await?;
        Ok(())
    }).await?;
    Ok(marked())
}

async fn simple(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Response> {
    ensure_word(id).await?;
    let profile = settings::get(user.user_id).await?;
    let Some(book) = profile.current_book_id else {
        return Ok(error(StatusCode::UNPROCESSABLE_ENTITY, "请先选择单词书"));
    };
    db::query!(
        "INSERT INTO user_words (user_id, word_id, word_book_id, status, stage, ease_factor, created_at, updated_at)
         VALUES ({user.user_id}, {id}, {book}, 4, 0, 2.50,
           CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
         ON CONFLICT (user_id, word_id, word_book_id) DO UPDATE SET
            status = 4, next_review_at = NULL, updated_at = EXCLUDED.updated_at"
    ).update().await?;
    Ok(success(StatusCode::OK, "已设为简单词", json!([])))
}

async fn ensure_word(id: i64) -> laravel::Result<()> {
    db::query!("SELECT id FROM words WHERE id = {id}")
        .scalar::<i64>()
        .await?
        .ok_or_else(|| missing("Word", id))?;
    Ok(())
}

fn collection(rows: Vec<Value>) -> Json<Value> {
    Json(json!({ "data": rows }))
}

fn marked() -> Response {
    success(StatusCode::OK, "单词标记成功", json!([]))
}

pub(super) fn error(status: StatusCode, message: &str) -> Response {
    (
        status,
        Json(json!({ "success": false, "message": message, "errors": [] })),
    )
        .into_response()
}
