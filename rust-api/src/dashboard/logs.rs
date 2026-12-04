use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use laravel::axum::extract::Query;
use laravel::config::{Config, Env};
use laravel::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{invalid, message};

pub(super) fn configure(config: &mut Config, env: &Env) {
    if let Some(root) = env.get::<PathBuf>("LARAVEL_STORAGE_PATH") {
        config.logging.path = root.join("logs");
    }
}

pub(super) fn routes(route: &mut Router) {
    route.get("/logs", index);
    route.get("/logs/show", show);
    route.post("/logs/notify", notify);
}

#[derive(Default)]
struct Day {
    files: Vec<String>,
    modified: u64,
    size: u64,
}

#[derive(Deserialize)]
struct LogQuery {
    date: Option<String>,
    lines: Option<i64>,
}

async fn index() -> laravel::Result<Json<Vec<Value>>> {
    let directory = directory();
    let days = laravel::task::spawn_blocking(move || discover(&directory)).await??;
    Ok(Json(
        days.into_iter()
            .rev()
            .map(|(date, log)| {
                json!({
                    "name": format!("laravel-{date}.log"),
                    "date": date,
                    "size": log.size,
                    "modified": log.modified,
                })
            })
            .collect(),
    ))
}

async fn show(Query(query): Query<LogQuery>) -> laravel::Result<Response> {
    let Some(date) = query.date.filter(|date| date_format(date)) else {
        return Ok(invalid("date", "日期必须使用 YYYY-MM-DD 格式。"));
    };
    let directory = directory();
    let result = laravel::task::spawn_blocking(move || -> laravel::Result<Option<Value>> {
        let Some(log) = discover(&directory)?.remove(&date) else {
            return Ok(None);
        };
        let mut tail = VecDeque::new();
        let mut count = 0;
        let limit = query.lines.unwrap_or(500);
        for filename in &log.files {
            let Some(file) = crate::binary::open_under(&directory, filename)? else {
                continue;
            };
            let mut reader = BufReader::new(file);
            let mut ended_with_newline = true;
            loop {
                let mut line = Vec::new();
                if reader.read_until(b'\n', &mut line)? == 0 && !ended_with_newline {
                    break;
                }
                count += 1;
                if limit >= 0 || count > limit.unsigned_abs() {
                    if limit > 0 && tail.len() as u64 == limit as u64 {
                        tail.pop_front();
                    }
                    tail.push_back(
                        String::from_utf8_lossy(line.strip_suffix(b"\n").unwrap_or(&line))
                            .into_owned(),
                    );
                }
                ended_with_newline = line.ends_with(b"\n");
                if line.is_empty() {
                    break;
                }
            }
        }
        let content = tail.into_iter().collect::<Vec<_>>().join("\n");
        Ok(Some(json!({
            "date": date,
            "filename": format!("laravel-{date}.log"),
            "content": content,
            "total_lines": count,
        })))
    })
    .await??;
    Ok(match result {
        Some(payload) => Json(payload).into_response(),
        None => message(StatusCode::NOT_FOUND, "日志文件不存在"),
    })
}

async fn notify() -> laravel::Result<Response> {
    let directory = directory();
    let days = laravel::task::spawn_blocking(move || discover(&directory)).await??;
    let Some((date, log)) = days.into_iter().max_by_key(|(_, log)| log.modified) else {
        return Ok(message(StatusCode::NOT_FOUND, "未找到日志文件"));
    };
    laravel::broadcast::public("log-updates")
        .send("log.updated", json!({ "date": date, "size": log.size }))
        .await?;
    Ok(
        Json(json!({ "message": "日志更新通知已发送", "date": date, "size": log.size }))
            .into_response(),
    )
}

fn directory() -> PathBuf {
    let config = laravel::config();
    config.app.base_path.join(&config.logging.path)
}

fn discover(directory: &Path) -> laravel::Result<BTreeMap<String, Day>> {
    let mut days = BTreeMap::<String, Day>::new();
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(days),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(date) = log_date(&name) else {
            continue;
        };
        if !entry.file_type()?.is_file() {
            continue;
        }
        let metadata = entry.metadata()?;
        let log = days.entry(date.to_owned()).or_default();
        log.files.push(name);
        log.size += metadata.len();
        let modified = metadata
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        log.modified = log.modified.max(modified);
    }
    for entry in days.values_mut() {
        entry.files.sort();
    }
    Ok(days)
}

fn log_date(name: &str) -> Option<&str> {
    // 同一日期可同时包含切换前的 Laravel 日志和 Rust 日志。
    let date = name
        .strip_prefix("laravel-")
        .or_else(|| name.strip_prefix("laravel."))?
        .strip_suffix(".log")?;
    date_format(date).then_some(date)
}

fn date_format(date: &str) -> bool {
    date.len() == 10
        && date.bytes().enumerate().all(|(index, byte)| {
            if index == 4 || index == 7 {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        })
}
