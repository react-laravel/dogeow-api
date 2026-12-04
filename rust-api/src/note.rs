use std::collections::{BTreeSet, HashMap};

use laravel::axum::{Extension, extract::Query};
use laravel::db;
use laravel::prelude::*;
use laravel::time::civil::DateTime;
use laravel::validation::Sometimes;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::{LegacyFlag, invalid, legacy_timestamp, success};
use crate::auth::{Principal, require_user};

mod graph;
mod index_job;
mod metadata;

pub use index_job::configure;
pub(crate) use index_job::notify as enqueue_index;

#[derive(db::FromRow, Serialize)]
struct Summary {
    id: i64,
    user_id: Option<i64>,
    note_category_id: Option<i64>,
    title: String,
    slug: Option<String>,
    summary: Option<String>,
    is_wiki: LegacyFlag,
    is_draft: LegacyFlag,
    content_markdown: Option<String>,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

#[derive(Serialize)]
struct FullNote {
    #[serde(flatten)]
    summary: Summary,
    content: Option<String>,
    #[serde(serialize_with = "legacy_timestamp")]
    deleted_at: Option<DateTime>,
}

impl db::FromRow for FullNote {
    fn from_row(row: &db::AnyRow) -> laravel::Result<Self> {
        Ok(Self {
            summary: Summary::from_row(row)?,
            content: row.try_get("content")?,
            deleted_at: row.try_get("deleted_at")?,
        })
    }
}

#[derive(Serialize)]
struct Pivot {
    note_id: i64,
    note_tag_id: i64,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

#[derive(Serialize)]
struct RelatedTag {
    #[serde(flatten)]
    tag: metadata::Tag,
    pivot: Pivot,
}

impl db::FromRow for RelatedTag {
    fn from_row(row: &db::AnyRow) -> laravel::Result<Self> {
        Ok(Self {
            tag: metadata::Tag::from_row(row)?,
            pivot: Pivot {
                note_id: row.try_get("pivot_note_id")?,
                note_tag_id: row.try_get("pivot_tag_id")?,
                created_at: row.try_get("pivot_created")?,
                updated_at: row.try_get("pivot_updated")?,
            },
        })
    }
}

#[derive(Serialize)]
struct WithRelations<'a, T> {
    #[serde(flatten)]
    note: T,
    category: Option<&'a metadata::Category>,
    tags: &'a [RelatedTag],
}

#[derive(Default)]
struct Relations {
    categories: HashMap<i64, metadata::Category>,
    tags: HashMap<i64, Vec<RelatedTag>>,
}

#[derive(Deserialize)]
struct View {
    view: Option<String>,
}

#[laravel::input]
#[validate(anyone)]
struct Input {
    #[validate(required, max_length(255), label = "笔记标题")]
    title: Sometimes<String>,
    content: Sometimes<Option<String>>,
    content_markdown: Sometimes<Option<String>>,
    is_draft: Sometimes<Option<bool>>,
    is_wiki: Sometimes<Option<bool>>,
    #[validate(max_length(255))]
    slug: Sometimes<Option<String>>,
    summary: Sometimes<Option<String>>,
    note_category_id: Sometimes<Option<i64>>,
    #[validate(max_items(50), each(required, max_length(255)), label = "标签")]
    tags: Sometimes<Vec<String>>,
}

pub fn routes(route: &mut Router) {
    route.get("/notes/article/{slug}", graph::article);
    route.get("/notes/wiki/articles", graph::wiki_articles);
    route.middleware(require_user).group(|route| {
        metadata::routes(route);
        graph::routes(route);
        route.get("/notes", index);
        route.post("/notes", store);
        route.get("/notes/{note}", show);
        route.put("/notes/{note}", update);
        route.patch("/notes/{note}", update);
        route.delete("/notes/{note}", destroy);
    });
}

async fn index(
    Extension(user): Extension<Principal>,
    Query(view): Query<View>,
) -> laravel::Result<Response> {
    if view.view.as_deref() == Some("graph") {
        return graph::get(Extension(user)).await;
    }

    let user_id = user.user_id;
    let notes: Vec<Summary> = db::query!(
        "SELECT id, user_id, title, note_category_id, is_draft, is_wiki, slug, summary, created_at, updated_at,
                SUBSTR(COALESCE(content_markdown, ''), 1, 240) AS content_markdown
         FROM notes WHERE user_id = {user_id} AND deleted_at IS NULL ORDER BY updated_at DESC, id DESC"
    ).select_as().await?;
    let relations = load_relations(notes.iter()).await?;
    let payload = notes
        .iter()
        .map(|note| relations.for_note(note, note))
        .collect::<Vec<_>>();
    Ok(success(
        StatusCode::OK,
        "Notes retrieved successfully",
        payload,
    ))
}

async fn show(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let note = db::query!(
        "SELECT * FROM notes WHERE id = {id} AND deleted_at IS NULL AND (user_id = {user_id} OR is_wiki::int = 1)"
    ).select_one_as::<FullNote>().await?.ok_or_else(|| missing("Note", id))?;
    note_response(StatusCode::OK, "Note retrieved successfully", note).await
}

async fn store(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<Input>,
) -> laravel::Result<Response> {
    let Some(title) = input.title.present() else {
        return Ok(invalid("title", "笔记标题是必填项。"));
    };
    let is_wiki = input.is_wiki.present().copied().flatten().unwrap_or(false);
    if is_wiki && !user.is_admin {
        return Err(laravel::abort_with(403, "仅管理员可将笔记设为 Wiki"));
    }
    let user_id = user.user_id;
    let category = input.note_category_id.present().copied().flatten();
    let content = input
        .content
        .present()
        .and_then(Option::as_deref)
        .unwrap_or("");
    let markdown = input
        .content_markdown
        .present()
        .and_then(Option::as_deref)
        .filter(|markdown| !markdown.is_empty() && *markdown != "0")
        .map(str::to_owned)
        .unwrap_or_else(|| derive_markdown(content));
    let is_draft = i32::from(input.is_draft.present().copied().flatten().unwrap_or(false));
    let wiki_flag = i32::from(is_wiki);
    let old_slug = input.slug.present().and_then(Option::as_deref);
    let summary = input.summary.present().and_then(Option::as_deref);
    let tags = input.tags.present();
    let result = db::transaction(async |tx| {
        if let Some(category) = category && !metadata::owns_category(tx, user_id, category).await? {
            return Ok(None);
        }
        let auto_slug = is_wiki && old_slug.is_none_or(|slug| slug.is_empty() || slug == "0");
        let slug = choose_slug(tx, old_slug, auto_slug.then_some(title.as_str()), None).await?;
        let note = db::query!(tx,
            "INSERT INTO notes (user_id, note_category_id, title, content, content_markdown, is_draft, is_wiki, slug, summary, created_at, updated_at)
             VALUES ({user_id}, {category}, {title}, {content}, {markdown},
                 (jsonb_populate_record(NULL::notes, jsonb_build_object('is_draft', {is_draft}::int))).is_draft,
                 (jsonb_populate_record(NULL::notes, jsonb_build_object('is_wiki', {wiki_flag}::int))).is_wiki,
                 {slug}, {summary}, CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
             RETURNING *"
        ).select_one_as::<FullNote>().await?.or_abort(500)?;
        if let Some(tags) = tags {
            sync_tags(tx, note.summary.id, user_id, tags).await?;
        }
        Ok(Some(note))
    }).await;
    finish_write(StatusCode::CREATED, "Note created successfully", result).await
}

async fn update(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    Valid(input): Valid<Input>,
) -> laravel::Result<Response> {
    if input.is_wiki.present().is_some_and(Option::is_none) {
        return Ok(invalid("is_wiki", "Wiki 节点必须为布尔值。"));
    }
    if input.is_draft.present().is_some_and(Option::is_none) {
        return Ok(invalid("is_draft", "草稿状态必须为布尔值。"));
    }
    let result = db::transaction(async |tx| {
        if let Some(category) = input.note_category_id.present().copied().flatten()
            && !metadata::owns_category(tx, user.user_id, category).await? {
            return Ok(None);
        }
        let existing = lock_for_write(tx, user, id).await?;
        let previous = &existing.summary;
        let requested_wiki = input.is_wiki.present().copied().flatten();
        if !user.is_admin && requested_wiki == Some(true) && !previous.is_wiki.value() {
            return Err(laravel::abort_with(403, "仅管理员可将笔记设为 Wiki"));
        }
        let is_wiki = if user.is_admin {
            requested_wiki.unwrap_or(previous.is_wiki.value())
        } else {
            previous.is_wiki.value()
        };
        let is_draft = input.is_draft.present().copied().flatten().unwrap_or(previous.is_draft.value());
        let title = input.title.present().map(String::as_str).unwrap_or(&previous.title);
        let category = input.note_category_id.present().copied().unwrap_or(previous.note_category_id);
        let summary = input.summary.present().map(Option::as_deref).unwrap_or(previous.summary.as_deref());
        let content = input.content.present().map(|value| Some(value.as_deref().unwrap_or_default()))
            .unwrap_or(existing.content.as_deref());
        let chosen_markdown = input.content_markdown.present().map(Option::as_deref);
        let derived = if input.content.present().is_some() && chosen_markdown.flatten().is_none() {
            Some(derive_markdown(content.unwrap_or_default()))
        } else {
            None
        };
        let markdown = derived.as_deref().or_else(|| chosen_markdown.unwrap_or(previous.content_markdown.as_deref()));
        let explicit_slug = input.slug.present().and_then(Option::as_deref);
        let auto_slug = is_wiki && explicit_slug.is_none() &&
            (input.title.present().is_some() || (requested_wiki == Some(true) && previous.slug.is_none()));
        let slug = if auto_slug || input.slug.present().is_some() {
            choose_slug(tx, explicit_slug, auto_slug.then_some(title), Some(id)).await?
        } else {
            previous.slug.clone()
        };
        let changed = title != previous.title || category != previous.note_category_id
            || summary != previous.summary.as_deref() || content != existing.content.as_deref()
            || markdown != previous.content_markdown.as_deref() || slug != previous.slug
            || is_wiki != previous.is_wiki.value() || is_draft != previous.is_draft.value();

        let updated = if changed {
            let wiki_flag = i32::from(is_wiki);
            let draft_flag = i32::from(is_draft);
            db::query!(tx,
                "UPDATE notes SET title = {title}, note_category_id = {category}, summary = {summary},
                 content = {content}, content_markdown = {markdown}, slug = {slug},
                 is_draft = (jsonb_populate_record(NULL::notes, jsonb_build_object('is_draft', {draft_flag}::int))).is_draft,
                 is_wiki = (jsonb_populate_record(NULL::notes, jsonb_build_object('is_wiki', {wiki_flag}::int))).is_wiki,
                 updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
                 WHERE id = {id} RETURNING *"
            ).select_one_as::<FullNote>().await?.or_abort(500)?
        } else {
            existing
        };
        if let Some(tags) = input.tags.present() {
            sync_tags(tx, id, updated.summary.user_id.unwrap_or(user.user_id), tags).await?;
        }
        Ok(Some(updated))
    }).await;
    finish_write(StatusCode::OK, "Note updated successfully", result).await
}

async fn destroy(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<StatusCode> {
    db::transaction(async |tx| {
        lock_for_write(tx, user, id).await?;
        db::query!(
            tx,
            "UPDATE notes SET deleted_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai',
                      updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai' WHERE id = {id}"
        )
        .update()
        .await?;
        Ok(())
    })
    .await?;
    index_job::notify().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn lock_for_write(
    tx: &mut db::AnyTransaction<'_>,
    user: Principal,
    id: i64,
) -> laravel::Result<FullNote> {
    let user_id = user.user_id;
    let note = db::query!(tx,
        "SELECT * FROM notes WHERE id = {id} AND deleted_at IS NULL AND (user_id = {user_id} OR is_wiki::int = 1)
         FOR UPDATE"
    ).select_one_as::<FullNote>().await?.ok_or_else(|| missing("Note", id))?;
    if note.summary.user_id != Some(user_id) && !user.is_admin {
        return Err(laravel::abort_with(
            403,
            "You do not have permission to modify this note",
        ));
    }
    Ok(note)
}

async fn finish_write(
    status: StatusCode,
    detail: &str,
    result: laravel::Result<Option<FullNote>>,
) -> laravel::Result<Response> {
    let note = match result {
        Ok(Some(note)) => note,
        Ok(None) => return Ok(invalid("note_category_id", "所选分类无效。")),
        Err(error) if db::is_unique_violation(&error) => {
            return Ok(invalid("slug", "Slug 已被使用。"));
        }
        Err(error) => return Err(error),
    };
    index_job::notify().await?;
    note_response(status, detail, note).await
}

async fn note_response(
    status: StatusCode,
    detail: &str,
    note: FullNote,
) -> laravel::Result<Response> {
    let relations = load_relations(std::iter::once(&note.summary)).await?;
    Ok(success(
        status,
        detail,
        relations.for_note(&note.summary, &note),
    ))
}

async fn load_relations<'a>(
    notes: impl IntoIterator<Item = &'a Summary>,
) -> laravel::Result<Relations> {
    let (mut category_ids, mut note_ids) = (BTreeSet::new(), Vec::new());
    for note in notes {
        if let Some(category) = note.note_category_id {
            category_ids.insert(category);
        }
        note_ids.push(note.id);
    }
    if note_ids.is_empty() {
        return Ok(Relations::default());
    }
    let category_ids = serde_json::to_string(&category_ids)?;
    let note_ids = serde_json::to_string(&note_ids)?;
    let categories = db::query!(
        "SELECT * FROM note_categories WHERE deleted_at IS NULL AND id IN
           (SELECT value::bigint FROM jsonb_array_elements_text({category_ids}::jsonb))"
    )
    .select_as::<metadata::Category>()
    .await?;
    let tags = db::query!(
        "SELECT tag.*, pivot.note_id AS pivot_note_id, pivot.note_tag_id AS pivot_tag_id,
             pivot.created_at AS pivot_created, pivot.updated_at AS pivot_updated
         FROM note_note_tag pivot JOIN note_tags tag ON tag.id = pivot.note_tag_id
         WHERE tag.deleted_at IS NULL AND pivot.note_id IN
           (SELECT value::bigint FROM jsonb_array_elements_text({note_ids}::jsonb))
         ORDER BY pivot.id"
    )
    .select_as::<RelatedTag>()
    .await?;
    let mut related = Relations {
        categories: categories
            .into_iter()
            .map(|category| (category.id, category))
            .collect(),
        tags: HashMap::new(),
    };
    for tag in tags {
        related.tags.entry(tag.pivot.note_id).or_default().push(tag);
    }
    Ok(related)
}

impl Relations {
    fn for_note<T>(&self, summary: &Summary, note: T) -> WithRelations<'_, T> {
        WithRelations {
            note,
            category: summary
                .note_category_id
                .and_then(|id| self.categories.get(&id)),
            tags: self.tags.get(&summary.id).map(Vec::as_slice).unwrap_or(&[]),
        }
    }
}

async fn sync_tags(
    tx: &mut db::AnyTransaction<'_>,
    id: i64,
    user_id: i64,
    tags: &[String],
) -> laravel::Result<()> {
    let names: BTreeSet<_> = tags
        .iter()
        .map(|tag| tag.trim())
        .filter(|tag| !tag.is_empty() && *tag != "0")
        .collect();
    let mut ids = Vec::with_capacity(names.len());
    for name in names {
        let tag_id = db::query!(tx,
            "INSERT INTO note_tags (user_id, name, color, created_at, updated_at)
             VALUES ({user_id}, {name}, '#3b82f6', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai')
             ON CONFLICT (user_id, name) DO UPDATE SET deleted_at = NULL, updated_at =
                 CASE WHEN note_tags.deleted_at IS NOT NULL THEN CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai' ELSE note_tags.updated_at END
             RETURNING id"
        ).scalar::<i64>().await?.or_abort(500)?;
        ids.push(tag_id);
    }
    let ids = serde_json::to_string(&ids)?;
    db::query!(
        tx,
        "DELETE FROM note_note_tag WHERE note_id = {id} AND note_tag_id NOT IN
            (SELECT value::bigint FROM jsonb_array_elements_text({ids}::jsonb))"
    )
    .delete()
    .await?;
    db::query!(tx,
        "INSERT INTO note_note_tag (note_id, note_tag_id, created_at, updated_at)
         SELECT {id}, value::bigint, CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
         FROM jsonb_array_elements_text({ids}::jsonb)
         ON CONFLICT (note_id, note_tag_id) DO NOTHING"
    ).statement().await?;
    Ok(())
}

async fn choose_slug(
    tx: &mut db::AnyTransaction<'_>,
    slug: Option<&str>,
    title: Option<&str>,
    exclude: Option<i64>,
) -> laravel::Result<Option<String>> {
    if title.is_none() && slug.is_none() {
        return Ok(None);
    }
    db::query!(
        tx,
        "SELECT pg_advisory_xact_lock(hashtext('dogeow:notes:slug'))"
    )
    .statement()
    .await?;
    let Some(title) = title else {
        return Ok(slug.map(str::to_owned));
    };
    let base = normalize_slug(title);
    let mut number = 0;
    loop {
        let candidate = if number == 0 {
            base.clone()
        } else {
            let suffix = format!("-{number}");
            let trimmed: String = base.chars().take(255 - suffix.len()).collect();
            trimmed + &suffix
        };
        let used = db::query!(tx,
            "SELECT EXISTS (SELECT 1 FROM notes WHERE slug = {candidate} AND ({exclude}::bigint IS NULL OR id <> {exclude}))"
        ).scalar::<bool>().await?.unwrap_or(false);
        if !used {
            return Ok(Some(candidate));
        }
        number += 1;
    }
}

fn normalize_slug(title: &str) -> String {
    let mut result = String::new();
    for char in title.chars().flat_map(char::to_lowercase) {
        if char.is_whitespace() || char == '-' {
            if !result.is_empty() && !result.ends_with('-') {
                result.push('-');
            }
        } else if char.is_alphanumeric() || char == '_' {
            result.push(char);
        }
    }
    let slug = result.trim_end_matches('-');
    if slug.is_empty() || slug == "0" {
        title.to_owned()
    } else {
        slug.to_owned()
    }
}

fn derive_markdown(content: &str) -> String {
    if content == "0" {
        return String::new();
    }
    let text = content.trim();
    if !text.starts_with(['{', '[']) {
        return content.to_owned();
    }
    let Ok(document) = serde_json::from_str::<Value>(text) else {
        return content.to_owned();
    };
    let mut markdown = String::new();
    if let Some(nodes) = document["content"].as_array() {
        for node in nodes {
            markdown_node(node, &mut markdown);
        }
    }
    markdown.trim().to_owned()
}

fn markdown_node(node: &Value, text: &mut String) {
    let Some(kind) = node["type"].as_str() else {
        return;
    };
    if kind == "text"
        && let Some(value) = node["text"].as_str()
    {
        text.push_str(value);
    } else if let Some(children) = node["content"].as_array() {
        for child in children {
            markdown_node(child, text);
        }
        if kind == "paragraph" {
            text.push('\n');
        }
    }
}

fn missing(model: &str, id: i64) -> laravel::Error {
    laravel::abort_with(
        404,
        format!("No query results for model [App\\Models\\Note\\{model}] {id}"),
    )
}
