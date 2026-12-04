use laravel::axum::{Extension, extract::Query};
use laravel::db::{self, sqlx::AssertSqlSafe};
use laravel::prelude::*;
use laravel::time::civil::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{legacy_timestamp, pagination_windows};
use crate::auth::Principal;

pub(super) fn routes(route: &mut Router) {
    route.get("/word/books", index);
    route.get("/word/books/{id}", show);
    route.get("/word/books/{id}/words", words);
}

#[derive(db::FromRow, Serialize)]
struct Book {
    id: i64,
    name: String,
    description: Option<String>,
    difficulty: i32,
    sort_order: i32,
    total_words: i64,
    word_category_id: i64,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
    #[serde(skip)]
    category: Option<Value>,
}

impl Book {
    fn resource(self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "description": self.description,
            "difficulty": self.difficulty,
            "sort_order": self.sort_order,
            "total_words": self.total_words,
            "category": self.category,
        })
    }
}

async fn list(id: Option<i64>) -> laravel::Result<Vec<Book>> {
    db::query!(
        "SELECT b.id, b.name, b.description, b.difficulty, b.sort_order, b.word_category_id, b.created_at, b.updated_at,
               (SELECT COUNT(*) FROM word_book_word w JOIN words v ON v.id = w.word_id WHERE w.word_book_id = b.id) AS total_words,
               CASE WHEN c.id IS NULL THEN NULL ELSE to_jsonb(c) || jsonb_build_object(
                 'created_at', TO_CHAR(c.created_at - interval '8 hours', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                 'updated_at', TO_CHAR(c.updated_at - interval '8 hours', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')) END AS category
          FROM word_books b LEFT JOIN word_categories c ON c.id = b.word_category_id
         WHERE {id}::bigint IS NULL OR b.id = {id} ORDER BY b.sort_order, b.id"
    ).select_as::<Book>().await
}

pub(super) async fn model(id: i64) -> laravel::Result<Option<Value>> {
    list(Some(id))
        .await?
        .pop()
        .map(serde_json::to_value)
        .transpose()
        .map_err(Into::into)
}

async fn index() -> laravel::Result<Json<Value>> {
    let books = list(None)
        .await?
        .into_iter()
        .map(Book::resource)
        .collect::<Vec<_>>();
    Ok(Json(json!({ "data": books })))
}

async fn show(Params(id): Params<i64>) -> laravel::Result<Json<Value>> {
    let book = list(Some(id))
        .await?
        .pop()
        .ok_or_else(|| super::missing("Book", id))?;
    Ok(Json(json!({ "data": book.resource() })))
}

#[derive(Default, Deserialize)]
struct WordQuery {
    filter: Option<String>,
    keyword: Option<String>,
    per_page: Option<i64>,
    page: Option<i64>,
}

#[derive(db::FromRow)]
struct WordPage {
    total: i64,
    ids: Value,
}

async fn words(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    Query(query): Query<WordQuery>,
    request: Request,
) -> laravel::Result<Json<Value>> {
    db::query!("SELECT id FROM word_books WHERE id = {id}")
        .scalar::<i64>()
        .await?
        .ok_or_else(|| super::missing("Book", id))?;
    let status = match query.filter.as_deref() {
        Some("mastered") => Some(2),
        Some("difficult") => Some(3),
        Some("simple") => Some(4),
        _ => None,
    };
    let pattern = query
        .keyword
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|keyword| format!("%{keyword}%"));
    let size = query.per_page.filter(|size| *size > 0).unwrap_or(20);
    let page = query.page.unwrap_or(1).max(1);
    let offset = (page - 1).saturating_mul(size);
    let selection = db::query!(
        "WITH matching AS (
            SELECT w.id, p.sort_order FROM word_book_word p JOIN words w ON w.id = p.word_id
             WHERE p.word_book_id = {id} AND ({pattern}::text IS NULL OR w.content LIKE {pattern})
               AND ({status}::int IS NULL OR EXISTS (
                   SELECT 1 FROM user_words uw WHERE uw.word_id = w.id AND uw.word_book_id = {id}
                    AND uw.user_id = {user.user_id} AND uw.status = {status}))
         ), page AS (
            SELECT id, sort_order FROM matching ORDER BY sort_order, id LIMIT {size} OFFSET {offset}
         )
         SELECT (SELECT COUNT(*) FROM matching) AS total,
               COALESCE((SELECT jsonb_agg(id ORDER BY sort_order, id) FROM page), '[]'::jsonb) AS ids"
    ).select_one_as::<WordPage>().await?.or_abort(500)?;
    let ids: Vec<i64> = serde_json::from_value(selection.ids)?;
    let rows = resources(&ids, false).await?;
    Ok(Json(page_payload(
        &request.url(),
        page,
        size,
        selection.total,
        rows,
    )))
}

pub(super) async fn resources(ids: &[i64], review: bool) -> laravel::Result<Vec<Value>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids = serde_json::to_string(ids)?;
    let query = format!(
        "SELECT {fields}
           FROM jsonb_array_elements_text($1::jsonb) WITH ORDINALITY selected(id, position)
           JOIN words w ON w.id = selected.id::bigint ORDER BY selected.position",
        fields = WORD_RESOURCE
    );
    db::default_connection()?
        .query(AssertSqlSafe(query))
        .bind(ids)
        .bind(review)
        .select_as::<Value>()
        .await
}

const WORD_RESOURCE: &str = "
    jsonb_build_object(
      'id', w.id, 'content', w.content, 'phonetic_us', w.phonetic_us, 'explanation', w.explanation,
      'example_sentences', w.example_sentences, 'difficulty', w.difficulty, 'frequency', w.frequency, 'is_review_word', $2::boolean,
      'education_levels', COALESCE((SELECT jsonb_agg(jsonb_build_object('id', e.id, 'code', e.code, 'name', e.name) ORDER BY e.id)
        FROM word_education_level l JOIN word_education_levels e ON e.id = l.education_level_id
        WHERE l.word_id = w.id), '[]'::jsonb))";

fn page_payload(path: &str, page: i64, size: i64, total: i64, data: Vec<Value>) -> Value {
    let url = |page: i64| format!("{path}?page={page}");
    let last = (total / size + i64::from(total % size != 0)).max(1);
    let previous = (page > 1).then(|| page - 1);
    let following = (page < last).then(|| page + 1);
    let mut links = vec![
        json!({ "url": previous.map(url), "label": "&laquo; Previous", "page": previous, "active": false }),
    ];
    for (first, end) in pagination_windows(page, last) {
        if first != 1 {
            links.push(json!({ "url": null, "label": "...", "active": false }));
        }
        for number in first..=end {
            links.push(json!({ "url": url(number), "label": number.to_string(), "page": number, "active": number == page }));
        }
    }
    links.push(json!({ "url": following.map(url), "label": "Next &raquo;", "page": following, "active": false }));
    let from = (!data.is_empty()).then(|| (page - 1) * size + 1);
    let to = from.map(|first| first + data.len() as i64 - 1);
    json!({
        "data": data,
        "links": { "first": url(1), "last": url(last), "prev": previous.map(url), "next": following.map(url) },
        "meta": { "current_page": page, "from": from, "last_page": last, "links": links,
                  "path": path, "per_page": size, "to": to, "total": total }
    })
}
