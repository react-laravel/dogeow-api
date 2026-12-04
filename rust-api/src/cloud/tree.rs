use std::collections::{BTreeMap, HashMap};

use laravel::axum::Extension;
use laravel::db;
use laravel::http::header;
use laravel::prelude::*;
use serde::Serialize;
use serde_json::{Value, json};

use crate::auth::Principal;

use super::{TYPES, kind};

#[derive(db::FromRow, Serialize)]
struct Folder {
    id: i64,
    name: String,
    #[serde(skip)]
    parent_id: Option<i64>,
}

pub(super) async fn folders(Extension(user): Extension<Principal>) -> laravel::Result<Response> {
    let records = db::query!(
        "SELECT id, name, parent_id FROM cloud_files WHERE user_id = {user.user_id} AND is_folder::int = 1
         ORDER BY name, id"
    ).select_as::<Folder>().await?;
    let mut children: HashMap<Option<i64>, Vec<Folder>> = HashMap::new();
    for folder in records {
        children.entry(folder.parent_id).or_default().push(folder);
    }
    // 按目录层级迭代写入 JSON，避免深层目录消耗递归调用栈。
    let mut output = Vec::new();
    let mut level = children
        .remove(&None)
        .unwrap_or_default()
        .into_iter()
        .peekable();
    let mut parents = Vec::new();
    output.push(b'[');
    loop {
        if let Some(folder) = level.next() {
            let id = folder.id;
            serde_json::to_writer(&mut output, &folder)?;
            output.pop();
            output.extend_from_slice(b",\"children\":[");
            parents.push(level);
            level = children
                .remove(&Some(id))
                .unwrap_or_default()
                .into_iter()
                .peekable();
        } else if let Some(parent) = parents.pop() {
            output.extend_from_slice(b"]}");
            level = parent;
            if level.peek().is_some() {
                output.push(b',');
            }
        } else {
            output.push(b']');
            break;
        }
    }
    Ok(Response::new(output).with_header(header::CONTENT_TYPE, "application/json"))
}

#[derive(db::FromRow)]
struct Usage {
    folder: bool,
    extension: Option<String>,
    count: i64,
    size: i64,
}

pub(super) async fn statistics(
    Extension(user): Extension<Principal>,
) -> laravel::Result<Json<Value>> {
    let rows = db::query!(
        "SELECT is_folder::int = 1 AS folder, LOWER(extension) AS extension,
                COUNT(*) AS count, COALESCE(SUM(size), 0)::bigint AS size
           FROM cloud_files WHERE user_id = {user.user_id} GROUP BY is_folder, LOWER(extension)"
    )
    .select_as::<Usage>()
    .await?;
    let mut total = 0;
    let mut file_count = 0;
    let mut folder_count = 0;
    let mut by_type = BTreeMap::<&str, (i64, i64)>::new();
    for row in rows {
        if row.folder {
            folder_count += row.count;
        } else {
            total += row.size;
            file_count += row.count;
            let file_type = kind(row.extension.as_deref().unwrap_or_default());
            let label = TYPES
                .iter()
                .find(|(kind, _, _)| *kind == file_type)
                .map_or("其他", |(_, label, _)| *label);
            let (count, size) = by_type.entry(label).or_default();
            *count += row.count;
            *size += row.size;
        }
    }
    let breakdown = by_type.into_iter().map(|(label, (count, size))| {
        json!({ "file_type": label, "count": count, "total_size": size })
    }).collect::<Vec<_>>();
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut human = total.max(0) as f64;
    let mut unit = 0;
    while human >= 1024.0 && unit < units.len() - 1 {
        human /= 1024.0;
        unit += 1;
    }
    Ok(Json(json!({
        "total_size": total,
        "human_readable_size": format!("{} {}", (human * 100.0).round() / 100.0, units[unit]),
        "file_count": file_count,
        "folder_count": folder_count,
        "files_by_type": breakdown,
    })))
}
