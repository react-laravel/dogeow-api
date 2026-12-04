use laravel::db;
use laravel::http::Next;
use laravel::prelude::*;
use laravel::validation::{Sometimes, Validate};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::api::{invalid, success};
use crate::auth::Principal;

use super::{books, learning::error, missing};

pub(super) fn routes(route: &mut Router) {
    route.get("/word/search/{keyword}", search);
    route.post("/word/create", create);
    route.patch("/word/{id}", update).middleware(require_editor);
}

#[derive(Deserialize, Serialize, Validate)]
struct Sentence {
    #[validate(required.message("例句英文内容不能为空"))]
    en: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    zh: Option<String>,
}

#[laravel::input]
#[validate(anyone)]
struct Creation {
    #[validate(required.message("单词内容不能为空"), max_length(255).message("单词长度不能超过 255 个字符"))]
    content: String,
    #[validate(max_length(255))]
    phonetic_us: Option<String>,
    explanation: Option<String>,
    #[validate]
    example_sentences: Option<Vec<Sentence>>,
    #[validate(each(one_of(
        "primary",
        "junior_high",
        "senior_high",
        "cet4",
        "cet6",
        "postgraduate",
        "ielts",
        "toefl",
        "tem4",
        "tem8"
    )))]
    education_level_codes: Option<Vec<String>>,
}

#[laravel::input]
#[validate(anyone)]
struct Change {
    phonetic_us: Sometimes<Option<String>>,
    explanation: Sometimes<Option<String>>,
    #[validate]
    example_sentences: Sometimes<Vec<Sentence>>,
}

async fn search(Params(keyword): Params<String>) -> laravel::Result<Response> {
    let keyword = keyword.trim();
    if keyword.is_empty() {
        return Ok(error(StatusCode::UNPROCESSABLE_ENTITY, "请输入搜索关键词"));
    }
    let id = db::query!("SELECT id FROM words WHERE content = {keyword}")
        .scalar::<i64>()
        .await?;
    let resource = match id {
        Some(id) => books::resources(&[id], false).await?.pop(),
        None => None,
    };
    Ok(success(
        StatusCode::OK,
        "Success",
        match resource {
            Some(word) => json!({ "found": true, "word": word }),
            None => json!({ "found": false, "keyword": keyword }),
        },
    ))
}

async fn create(Valid(input): Valid<Creation>) -> laravel::Result<Response> {
    let sentences = serde_json::to_string(&input.example_sentences.unwrap_or_default())?;
    let education_level_codes = input.education_level_codes.unwrap_or_default();
    let codes = serde_json::to_string(&education_level_codes)?;
    let id = db::transaction(async |tx| {
        let id = db::query!(tx,
            "INSERT INTO words (content, phonetic_us, explanation, example_sentences, difficulty, frequency, created_at, updated_at)
             VALUES ({input.content}, {input.phonetic_us}, {input.explanation}, {sentences}::json, 1, 1,
                CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
             ON CONFLICT (content) DO NOTHING RETURNING id"
        ).scalar::<i64>().await?;
        let Some(id) = id else { return Ok(None); };
        if !education_level_codes.is_empty() {
            db::query!(tx,
                "INSERT INTO word_education_level (word_id, education_level_id, created_at, updated_at)
                 SELECT {id}, level.id, CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
                   FROM word_education_levels level
                  WHERE level.code IN (SELECT value FROM jsonb_array_elements_text({codes}::jsonb))"
            ).update().await?;
            let books = db::query!(tx,
                "SELECT book.id FROM word_books book WHERE EXISTS (
                    SELECT 1 FROM word_book_education_level b JOIN word_education_level w
                      ON w.education_level_id = b.education_level_id WHERE b.word_book_id = book.id AND w.word_id = {id})
                 ORDER BY book.id FOR UPDATE"
            ).select_as::<i64>().await?;
            for book in books {
                db::query!(tx,
                    "INSERT INTO word_book_word (word_book_id, word_id, sort_order, created_at, updated_at)
                     VALUES ({book}, {id}, (SELECT COALESCE(MAX(sort_order), 0) + 1 FROM word_book_word WHERE word_book_id = {book}),
                             CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')"
                ).update().await?;
                db::query!(tx,
                    "UPDATE word_books SET total_words = (SELECT COUNT(*) FROM word_book_word p JOIN words w ON w.id = p.word_id
                        WHERE p.word_book_id = {book}), updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
                     WHERE id = {book}"
                ).update().await?;
            }
        }
        Ok(Some(id))
    }).await?;
    let Some(id) = id else {
        return Ok(invalid("content", "该单词已存在"));
    };
    let word = books::resources(&[id], false)
        .await?
        .pop()
        .ok_or_else(|| missing("Word", id))?;
    Ok(success(
        StatusCode::OK,
        "单词创建成功",
        json!({ "word": word }),
    ))
}

#[laravel::http::middleware]
async fn require_editor(request: Request, next: Next) -> Response {
    if request
        .extension::<Principal>()
        .is_some_and(|principal| principal.is_admin)
    {
        next.run(request).await
    } else {
        error(StatusCode::FORBIDDEN, "无权修改全局单词")
    }
}

async fn update(Params(id): Params<i64>, Valid(input): Valid<Change>) -> laravel::Result<Response> {
    let phonetic = input.phonetic_us.present().and_then(Option::as_deref);
    let explanation = input.explanation.present().and_then(Option::as_deref);
    let change_phonetic = !input.phonetic_us.is_missing();
    let change_explanation = !input.explanation.is_missing();
    if phonetic.is_some_and(|value| value.chars().count() > 255) {
        return Ok(invalid("phonetic_us", "音标不能超过 255 个字符。"));
    }
    let sentences = input
        .example_sentences
        .present()
        .map(serde_json::to_string)
        .transpose()?;
    let updated = db::query!(
        "UPDATE words SET phonetic_us = CASE WHEN {change_phonetic} THEN {phonetic} ELSE phonetic_us END,
                 explanation = CASE WHEN {change_explanation} THEN {explanation} ELSE explanation END,
                 example_sentences = CASE WHEN {sentences}::jsonb IS NULL THEN example_sentences
                    ELSE (jsonb_populate_record(NULL::words, jsonb_build_object('example_sentences', {sentences}::jsonb))).example_sentences END,
                 updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
          WHERE id = {id} RETURNING id"
    ).scalar::<i64>().await?.ok_or_else(|| missing("Word", id))?;
    let mut word = books::resources(&[updated], false)
        .await?
        .pop()
        .ok_or_else(|| missing("Word", id))?;
    if let Some(fields) = word.as_object_mut() {
        fields.remove("education_levels");
    }
    Ok(success(
        StatusCode::OK,
        "单词更新成功",
        json!({ "word": word }),
    ))
}
