use std::collections::{HashMap, HashSet};

use laravel::db;
use laravel::prelude::*;
use laravel::validation::Validate;
use serde::Deserialize;
use serde_json::json;

use crate::api::{invalid, success};

pub(super) fn routes(route: &mut Router) {
    route.post("/word/quiz/estimate", estimate);
}

#[derive(Deserialize, Validate)]
struct Answer {
    #[validate(required)]
    word_id: i64,
    #[validate(required)]
    correct: bool,
}

#[laravel::input]
#[validate(anyone)]
struct Quiz {
    #[validate(required, min_items(1))]
    #[validate]
    answers: Vec<Answer>,
}

#[derive(db::FromRow)]
struct Sample {
    id: i64,
    content: String,
    measurable: bool,
}

async fn estimate(Valid(input): Valid<Quiz>) -> laravel::Result<Response> {
    let mut ids = HashSet::new();
    for (index, answer) in input.answers.iter().enumerate() {
        if !ids.insert(answer.word_id) {
            return Ok(invalid(
                &format!("answers.{index}.word_id"),
                "单词不能重复作答。",
            ));
        }
    }
    let ids = serde_json::to_string(&ids)?;
    let words = db::query!(
        "SELECT id, content, COALESCE(TRIM(explanation) <> '', false) AS measurable
           FROM words WHERE id IN (SELECT value::bigint FROM jsonb_array_elements_text({ids}::jsonb))"
    ).select_as::<Sample>().await?.into_iter().map(|word| (word.id, word)).collect::<HashMap<_, _>>();
    let mut normalized = HashMap::new();
    for (index, answer) in input.answers.iter().enumerate() {
        let Some(word) = words.get(&answer.word_id) else {
            return Ok(invalid(&format!("answers.{index}.word_id"), "单词不存在。"));
        };
        if word.measurable && !word.content.is_empty() {
            normalized.insert(word.content.to_lowercase(), answer.correct);
        }
    }
    let tested = normalized.len();
    let correct = normalized.values().filter(|correct| **correct).count();
    let total = db::query!(
        "SELECT COUNT(DISTINCT LOWER(content)) FROM words WHERE TRIM(explanation) <> ''"
    )
    .scalar::<i64>()
    .await?
    .unwrap_or_default();
    let accuracy = (correct + 5) as f64 / (tested + 10) as f64;
    let confidence = match tested {
        0..=14 => "low",
        15..=39 => "medium",
        _ => "high",
    };
    Ok(success(
        StatusCode::OK,
        "Success",
        json!({
            "estimated_vocabulary_size": (accuracy * total as f64).round() as i64,
            "accuracy": (accuracy * 10000.0).round() / 10000.0,
            "confidence": confidence,
            "tested_count": tested,
            "correct_count": correct,
        }),
    ))
}
