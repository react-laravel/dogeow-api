use std::collections::BTreeMap;

use laravel::axum::Extension;
use laravel::db;
use laravel::http::middleware::Throttle;
use laravel::prelude::*;
use laravel::time::{Timestamp, civil::DateTime};
use serde_json::{Value, json};

use crate::api::{invalid, success};
use crate::auth::{Principal, require_user};

const MAX_WORDS: usize = 20_000;
const OVER_BUDGET: &str = "单词数量超过上限（最多 20000 个）。";
type Words = BTreeMap<String, Value>;

#[laravel::input]
#[validate(anyone)]
struct Input {
    known: Option<Value>,
    studying: Option<Value>,
    client_revision: Option<i64>,
}

#[derive(db::FromRow)]
struct Stored {
    #[db(json)]
    known: Option<Value>,
    #[db(json)]
    studying: Option<Value>,
    revision: i64,
    synced_at: Option<DateTime>,
}

pub fn routes(route: &mut Router) {
    route.middleware(require_user).group(|route| {
        route.get("/ai-translate/words", show);
        route
            .post("/ai-translate/words/sync", sync)
            .middleware(Throttle::per_minute(30).bucket("ai-translate-sync"));
        route
            .put("/ai-translate/words", replace)
            .middleware(Throttle::per_minute(20).bucket("ai-translate-replace"));
    });
}

async fn show(Extension(user): Extension<Principal>) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let record = db::query!("SELECT * FROM ai_translate_word_syncs WHERE user_id = {user_id}")
        .select_one_as::<Stored>()
        .await?;
    let data = match record {
        Some(record) => record.payload()?,
        None => json!({ "known": [], "studying": [], "revision": 0, "synced_at": null }),
    };
    Ok(success(StatusCode::OK, "AI Translate words loaded", data))
}

async fn sync(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<Input>,
) -> laravel::Result<Response> {
    if input.client_revision.is_some_and(|revision| revision < 0) {
        return Ok(invalid("client_revision", "版本号不能小于 0。"));
    }
    save(user.user_id, input, true).await
}

async fn replace(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<Input>,
) -> laravel::Result<Response> {
    save(user.user_id, input, false).await
}

async fn save(user_id: i64, input: Input, merge: bool) -> laravel::Result<Response> {
    let mut count = 0;
    for (field, data) in [("known", &input.known), ("studying", &input.studying)] {
        count += match data {
            Some(Value::Object(fields)) => fields.len(),
            Some(Value::Array(entries)) => entries.len(),
            None | Some(Value::Null) => 0,
            _ => return Ok(invalid(field, "单词集合必须是数组或对象。")),
        };
    }
    if count > MAX_WORDS {
        return Ok(invalid("words", OVER_BUDGET));
    }

    db::transaction(async |tx| {
        // 首次写入也要排队，确保并发请求不会覆盖已经合并的单词和版本号。
        db::query!(tx, "SELECT id FROM users WHERE id = {user_id} FOR UPDATE")
            .scalar::<i64>().await?.or_abort(401)?;
        let remote = db::query!(tx, "SELECT * FROM ai_translate_word_syncs WHERE user_id = {user_id} FOR UPDATE")
            .select_one_as::<Stored>().await?;
        let (known, studying) = if merge {
            merge_words(input.known.as_ref(), input.studying.as_ref(), remote.as_ref())
        } else {
            (clean(input.known.as_ref(), false), clean(input.studying.as_ref(), true))
        };
        if known.len() + studying.len() > MAX_WORDS {
            return Ok(invalid("words", OVER_BUDGET));
        }
        let known = serialize_words(known).to_string();
        let studying = serialize_words(studying).to_string();
        let revision = remote.as_ref().map_or(1, |record| record.revision.max(1)) + 1;
        let record = db::query!(tx,
            "INSERT INTO ai_translate_word_syncs (user_id, known, studying, revision, synced_at, created_at, updated_at)
             VALUES ({user_id}, {known}::text::json, {studying}::text::json, {revision},
                     CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
             ON CONFLICT (user_id) DO UPDATE SET
                 known = excluded.known, studying = excluded.studying, revision = excluded.revision,
                 synced_at = excluded.synced_at, updated_at = excluded.updated_at
             RETURNING *"
        ).select_one_as::<Stored>().await?.or_abort(500)?;
        let message = if merge { "AI Translate words synced" } else { "AI Translate words replaced" };
        Ok(success(StatusCode::OK, message, record.payload()?))
    }).await
}

impl Stored {
    fn payload(self) -> laravel::Result<Value> {
        let synced_at = self
            .synced_at
            .map(|value| {
                value
                    .in_tz("Asia/Shanghai")
                    .map(|zoned| zoned.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string())
            })
            .transpose()?;
        Ok(json!({
            "known": self.known.unwrap_or_else(|| json!([])),
            "studying": self.studying.unwrap_or_else(|| json!([])),
            "revision": self.revision, "synced_at": synced_at,
        }))
    }
}

fn serialize_words(words: Words) -> Value {
    if words.is_empty() {
        json!([])
    } else {
        json!(words)
    }
}

fn merge_words(
    known: Option<&Value>,
    studying: Option<&Value>,
    remote: Option<&Stored>,
) -> (Words, Words) {
    let mut candidates = BTreeMap::<String, (bool, i64, &Value)>::new();
    for (is_studying, collection) in [
        (false, known),
        (true, studying),
        (false, remote.and_then(|record| record.known.as_ref())),
        (true, remote.and_then(|record| record.studying.as_ref())),
    ] {
        let Some(collection) = collection.and_then(Value::as_object) else {
            continue;
        };
        for (raw, entry) in collection {
            let Some(word) = normalize(raw) else {
                continue;
            };
            let activity = activity(entry);
            let candidate = candidates
                .entry(word)
                .or_insert((is_studying, activity, entry));
            if activity > candidate.1 {
                *candidate = (is_studying, activity, entry);
            }
        }
    }
    let mut known = Words::new();
    let mut studying = Words::new();
    for (word, (is_studying, _, entry)) in candidates {
        let target = if is_studying {
            &mut studying
        } else {
            &mut known
        };
        target.insert(word, sanitize(entry, is_studying));
    }
    (known, studying)
}

fn clean(input: Option<&Value>, studying: bool) -> Words {
    let Some(entries) = input.and_then(Value::as_object) else {
        return Words::new();
    };
    entries
        .iter()
        .filter_map(|(word, entry)| normalize(word).map(|word| (word, sanitize(entry, studying))))
        .collect()
}

fn normalize(raw: &str) -> Option<String> {
    let word = raw.trim().to_ascii_lowercase();
    let mut bytes = word.bytes();
    if !bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        || !bytes.all(|byte| byte.is_ascii_lowercase() || matches!(byte, b'\'' | b'-'))
        || (word.len() < 2 && word != "a" && word != "i")
    {
        return None;
    }
    Some(word)
}

fn sanitize(entry: &Value, studying: bool) -> Value {
    let added_at =
        timestamp(&entry["addedAt"]).unwrap_or_else(|| Timestamp::now().as_millisecond());
    if !studying {
        return json!({ "addedAt": added_at });
    }
    let history: Vec<_> = recent_history(&entry["history"])
        .iter()
        .filter_map(|item| {
            let action = action(&item["action"])?;
            let at = timestamp(&item["at"])?;
            Some(json!({ "at": at, "action": action }))
        })
        .collect();
    json!({
        "addedAt": added_at,
        "level": integer(&entry["level"]).unwrap_or(-1).clamp(-1, 5),
        "lastReviewedAt": timestamp(&entry["lastReviewedAt"]),
        "nextReviewAt": timestamp(&entry["nextReviewAt"]),
        "lastAction": action(&entry["lastAction"]),
        "history": history,
    })
}

fn activity(entry: &Value) -> i64 {
    ["lastReviewedAt", "updatedAt", "addedAt"]
        .into_iter()
        .filter_map(|field| timestamp(&entry[field]))
        .chain(
            entry["history"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| timestamp(&item["at"])),
        )
        .max()
        .unwrap_or(0)
}

fn recent_history(value: &Value) -> &[Value] {
    let entries = value.as_array().map_or(&[][..], Vec::as_slice);
    &entries[entries.len().saturating_sub(20)..]
}

fn action(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|action| matches!(*action, "remember" | "forget"))
}

fn timestamp(value: &Value) -> Option<i64> {
    integer(value).filter(|number| *number > 0)
}

fn integer(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number as i64))
        .or_else(|| value.as_str().and_then(|number| number.trim().parse().ok()))
}
