use laravel::axum::Extension;
use laravel::db;
use laravel::prelude::*;
use serde::Serialize;
use serde_json::json;

use super::missing;
use crate::api::{invalid, success};
use crate::auth::Principal;

#[derive(db::FromRow, Serialize)]
struct Node {
    id: i64,
    title: String,
    slug: Option<String>,
    #[db(json)]
    tags: Vec<String>,
    summary: String,
}

#[derive(db::FromRow, Serialize)]
struct Link {
    id: i64,
    source: i64,
    target: i64,
    #[db(rename = "type")]
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(db::FromRow, Serialize)]
struct Article {
    title: String,
    slug: Option<String>,
    content: Option<String>,
    content_markdown: Option<String>,
}

#[laravel::input]
#[validate(anyone)]
struct LinkInput {
    #[validate(required)]
    source_id: i64,
    #[validate(required)]
    target_id: i64,
    #[serde(rename = "type")]
    #[validate(max_length(255))]
    kind: Option<String>,
}

pub(super) fn routes(route: &mut Router) {
    route.get("/notes/graph", get);
    route.post("/notes/links", create_link);
    route.delete("/notes/links/{id}", delete_link);
}

pub(super) async fn get(Extension(user): Extension<Principal>) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let nodes = db::query!(
        "SELECT n.id, n.title, n.slug, COALESCE(n.summary, '') AS summary,
                COALESCE((SELECT json_agg(tag.name ORDER BY pivot.id)
                    FROM note_note_tag pivot JOIN note_tags tag ON tag.id = pivot.note_tag_id
                    WHERE pivot.note_id = n.id AND tag.deleted_at IS NULL), '[]'::json) AS tags
         FROM notes n WHERE n.deleted_at IS NULL AND (n.is_wiki::int = 1 OR n.user_id = {user_id})
         ORDER BY n.id LIMIT 5000"
    )
    .select_as::<Node>()
    .await?;
    let links = db::query!(
        "SELECT edge.id, edge.source_id AS source, edge.target_id AS target, edge.type
         FROM note_links edge JOIN notes src ON src.id = edge.source_id JOIN notes dest ON dest.id = edge.target_id
         WHERE src.deleted_at IS NULL AND dest.deleted_at IS NULL
           AND (src.user_id = {user_id} OR src.is_wiki::int = 1)
           AND (dest.user_id = {user_id} OR dest.is_wiki::int = 1)
         ORDER BY edge.id LIMIT 5000"
    ).select_as::<Link>().await?;
    Ok(success(
        StatusCode::OK,
        "Graph retrieved successfully",
        json!({ "nodes": nodes, "links": links }),
    ))
}

pub(super) async fn article(Params(slug): Params<String>) -> laravel::Result<Response> {
    let result = db::query!(
        "SELECT title, slug, content, content_markdown FROM notes
         WHERE slug = {slug} AND is_wiki::int = 1 AND deleted_at IS NULL"
    )
    .select_one_as::<Article>()
    .await?;
    let Some(article) = result else {
        return Ok(error(StatusCode::NOT_FOUND, "Article not found"));
    };
    Ok(success(
        StatusCode::OK,
        "Article retrieved successfully",
        json!({
            "title": article.title, "slug": article.slug, "content": article.content,
            "content_markdown": article.content_markdown, "html": article.content,
        }),
    ))
}

pub(super) async fn wiki_articles() -> laravel::Result<Response> {
    let articles = db::query!(
        "SELECT title, slug, content, content_markdown FROM notes WHERE is_wiki::int = 1 AND deleted_at IS NULL
         ORDER BY updated_at DESC, id DESC"
    ).select_as::<Article>().await?;
    Ok(success(
        StatusCode::OK,
        "All wiki articles retrieved successfully",
        json!({ "articles": articles }),
    ))
}

async fn create_link(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<LinkInput>,
) -> laravel::Result<Response> {
    if input.source_id == input.target_id {
        return Ok(invalid("target_id", "源笔记和目标笔记必须不同。"));
    }
    let LinkInput {
        source_id,
        target_id,
        kind,
    } = input;
    db::transaction(async |tx| {
        let notes = db::query!(tx,
            "SELECT id, user_id FROM notes WHERE id IN ({source_id}, {target_id}) AND deleted_at IS NULL
             ORDER BY id FOR SHARE"
        ).select_as::<(i64, Option<i64>)>().await?;
        for (field, id) in [("source_id", source_id), ("target_id", target_id)] {
            if !notes.iter().any(|(note_id, _)| *note_id == id) {
                return Ok(invalid(field, "所选笔记无效。"));
            }
        }
        if notes.iter().any(|(_, owner)| *owner != Some(user.user_id)) {
            return Ok(error(StatusCode::FORBIDDEN, "You do not have permission to create this link"));
        }
        let link = db::query!(tx,
            "INSERT INTO note_links (source_id, target_id, type, created_at, updated_at)
             VALUES ({source_id}, {target_id}, {kind},
                     CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
             ON CONFLICT (source_id, target_id) DO NOTHING
             RETURNING id, source_id AS source, target_id AS target, type"
        ).select_one_as::<Link>().await?;
        Ok(match link {
            Some(link) => success(StatusCode::CREATED, "Link created successfully", json!({ "link": link })),
            None => error(StatusCode::UNPROCESSABLE_ENTITY, "Link already exists"),
        })
    }).await
}

async fn delete_link(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    db::transaction(async |tx| {
        let pair = db::query!(tx, "SELECT source_id, target_id FROM note_links WHERE id = {id} FOR UPDATE")
            .select_one_as::<(i64, i64)>().await?.ok_or_else(|| missing("NoteLink", id))?;
        let (source, target) = pair;
        let owns = db::query!(tx,
            "SELECT EXISTS (SELECT 1 FROM notes WHERE id IN ({source}, {target}) AND user_id = {user_id} AND deleted_at IS NULL)"
        ).scalar::<bool>().await?.unwrap_or(false);
        if !owns {
            return Ok(error(StatusCode::FORBIDDEN, "You do not have permission to delete this link"));
        }
        db::query!(tx, "DELETE FROM note_links WHERE id = {id}").delete().await?;
        Ok(success(StatusCode::OK, "Link deleted successfully", json!([])))
    }).await
}

fn error(status: StatusCode, message: &str) -> Response {
    (
        status,
        Json(json!({ "success": false, "message": message, "errors": [] })),
    )
        .into_response()
}
