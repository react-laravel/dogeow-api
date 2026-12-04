use laravel::axum::Extension;
use laravel::db;
use laravel::prelude::*;
use serde::Serialize;
use serde_json::json;

use crate::api::invalid;
use crate::auth::{Principal, require_user};

#[derive(db::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Mark {
    id: String,
    book_id: String,
    kind: String,
    chapter_id: String,
    chapter_title: String,
    scroll_top: f64,
    pair_index: Option<i64>,
    excerpt: String,
    note: String,
    #[serde(rename = "createdAt")]
    created_at_ms: i64,
}

#[laravel::input]
#[validate(anyone)]
struct Input {
    #[validate(required, max_length(80))]
    id: String,
    #[validate(required)]
    kind: String,
    #[serde(rename = "chapterId")]
    #[validate(required, max_length(64))]
    chapter_id: String,
    #[serde(rename = "chapterTitle")]
    #[validate(required, max_length(255))]
    chapter_title: String,
    #[serde(rename = "scrollTop")]
    #[validate(required, min_value(0))]
    scroll_top: f64,
    #[serde(rename = "pairIndex")]
    #[validate(min_value(0))]
    pair_index: Option<i64>,
    #[validate(max_length(4000))]
    excerpt: Option<String>,
    #[validate(max_length(4000))]
    note: Option<String>,
    #[serde(rename = "createdAt")]
    #[validate(required, min_value(1))]
    created_at: i64,
}

pub fn routes(route: &mut Router) {
    route.middleware(require_user).group(|route| {
        route.get("/books/{book}/marks", index);
        route.post("/books/{book}/marks", store);
        route.delete("/books/{book}/marks/{mark}", destroy);
    });
}

async fn index(
    Extension(user): Extension<Principal>,
    Params(book): Params<String>,
) -> laravel::Result<Json<Vec<Mark>>> {
    let user_id = user.user_id;
    let marks = db::query!(
        "SELECT id, book_id, kind, chapter_id, chapter_title, scroll_top::float8 AS scroll_top, pair_index,
                COALESCE(excerpt, '') AS excerpt, COALESCE(note, '') AS note, created_at_ms
         FROM book_marks WHERE user_id = {user_id} AND book_id = {book} ORDER BY created_at_ms DESC, id"
    ).select_as().await?;
    Ok(Json(marks))
}

async fn store(
    Extension(user): Extension<Principal>,
    Params(book): Params<String>,
    Valid(input): Valid<Input>,
) -> laravel::Result<Response> {
    if book.chars().count() > 64 {
        return Ok(invalid("book", "书籍 ID 不能超过 64 个字符。"));
    }
    if !input.scroll_top.is_finite() || input.scroll_top > 9_999_999_999.99 {
        return Ok(invalid("scrollTop", "滚动位置超出范围。"));
    }
    let user_id = user.user_id;
    let Input {
        id,
        kind,
        chapter_id,
        chapter_title,
        scroll_top,
        pair_index,
        excerpt,
        note,
        created_at,
    } = input;
    let position_key = match kind.as_str() {
        "position" => {
            let position = match pair_index {
                Some(pair) => format!("pair:{pair}"),
                None => format!("scroll:{:.0}", scroll_top.round()),
            };
            Some(format!("chapter:{chapter_id}:{position}"))
        }
        "collection" => None,
        _ => return Ok(invalid("kind", "书签类型无效。")),
    };
    let excerpt = excerpt.as_deref().unwrap_or_default().trim();
    let note = note.as_deref().unwrap_or_default().trim();
    let inserted = db::query!(
        "INSERT INTO book_marks
          (id, user_id, book_id, kind, chapter_id, chapter_title, scroll_top, pair_index, position_key, excerpt, note, created_at_ms, created_at, updated_at)
         VALUES ({id}, {user_id}, {book}, {kind}, {chapter_id}, {chapter_title}, {scroll_top}, {pair_index},
                 {position_key}, {excerpt}, {note}, {created_at},
                 CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
         ON CONFLICT DO NOTHING
         RETURNING id, book_id, kind, chapter_id, chapter_title, scroll_top::float8 AS scroll_top, pair_index,
                   COALESCE(excerpt, '') AS excerpt, COALESCE(note, '') AS note, created_at_ms"
    ).select_one_as::<Mark>().await?;
    if let Some(mark) = inserted {
        return Ok((
            StatusCode::CREATED,
            Json(json!({ "mark": mark, "created": true })),
        )
            .into_response());
    }

    // 读回同一用户的既有书签，涵盖并发收藏和请求重试。
    let existing = db::query!(
        "SELECT id, book_id, kind, chapter_id, chapter_title, scroll_top::float8 AS scroll_top, pair_index,
                COALESCE(excerpt, '') AS excerpt, COALESCE(note, '') AS note, created_at_ms
         FROM book_marks WHERE user_id = {user_id} AND book_id = {book}
            AND (id = {id} OR (kind = 'position' AND position_key = {position_key}))
         ORDER BY CASE WHEN kind = 'position' AND position_key = {position_key} THEN 0 ELSE 1 END LIMIT 1"
    ).select_one_as::<Mark>().await?;
    Ok(match existing {
        Some(mark) => Json(json!({ "mark": mark, "created": false })).into_response(),
        None => invalid("id", "书签 ID 已被使用。"),
    })
}

async fn destroy(
    Extension(user): Extension<Principal>,
    Params((book, mark)): Params<(String, String)>,
) -> laravel::Result<StatusCode> {
    let user_id = user.user_id;
    db::query!(
        "DELETE FROM book_marks WHERE user_id = {user_id} AND book_id = {book} AND id = {mark}"
    )
    .delete()
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
