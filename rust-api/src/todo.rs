use std::collections::{HashMap, HashSet};

use laravel::axum::Extension;
use laravel::db;
use laravel::prelude::*;
use laravel::time::civil::{Date, DateTime};
use laravel::validation::Sometimes;
use serde::Serialize;

use crate::api::{LegacyFlag, invalid, legacy_timestamp};
use crate::auth::{Principal, require_user};

#[derive(db::FromRow, Serialize)]
struct List {
    id: i64,
    user_id: i64,
    name: String,
    description: Option<String>,
    position: i64,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

#[derive(db::FromRow, Serialize)]
struct Task {
    id: i64,
    todo_list_id: i64,
    title: String,
    is_completed: LegacyFlag,
    due_date: Option<Date>,
    priority: i32,
    position: i64,
    #[serde(serialize_with = "legacy_timestamp")]
    created_at: Option<DateTime>,
    #[serde(serialize_with = "legacy_timestamp")]
    updated_at: Option<DateTime>,
}

#[derive(Serialize)]
struct ListWithTasks {
    #[serde(flatten)]
    list: List,
    tasks: Vec<Task>,
}

#[laravel::input]
#[validate(anyone)]
struct ListInput {
    #[validate(required, max_length(255), label = "列表名称")]
    name: String,
    #[validate(max_length(500), label = "描述")]
    description: Sometimes<Option<String>>,
}

#[laravel::input]
#[validate(anyone)]
struct NewTask {
    #[validate(required, max_length(1000), label = "任务标题")]
    title: String,
    #[validate(date_format("%Y-%m-%d"), label = "截止日期")]
    due_date: Option<String>,
    #[validate(min_value(0), max_value(3), label = "优先级")]
    priority: Sometimes<i32>,
}

#[laravel::input]
#[validate(anyone)]
struct TaskPatch {
    #[validate(required, max_length(1000), label = "任务标题")]
    title: Sometimes<String>,
    #[validate(label = "完成状态")]
    is_completed: Sometimes<bool>,
    #[validate(min_value(0), label = "排序")]
    position: Sometimes<i64>,
    #[validate(date_format("%Y-%m-%d"), label = "截止日期")]
    due_date: Sometimes<Option<String>>,
    #[validate(min_value(0), max_value(3), label = "优先级")]
    priority: Sometimes<i32>,
}

#[laravel::input]
#[validate(anyone)]
struct Reorder {
    #[validate(required, label = "任务 ID 列表")]
    task_ids: Vec<i64>,
}

pub fn routes(route: &mut Router) {
    route.middleware(require_user).group(|route| {
        route.get("/todos", index);
        route.post("/todos", create_list);
        route.get("/todos/{id}", show);
        route.put("/todos/{id}", update_list);
        route.patch("/todos/{id}", update_list);
        route.delete("/todos/{id}", delete_list);
        route.post("/todos/{id}/tasks", create_task);
        route.put("/todos/{id}/tasks/reorder", reorder_tasks);
        route.patch("/todos/{id}/tasks/reorder", reorder_tasks);
        route.patch("/todos/{id}/tasks/{taskId}", update_task);
        route.delete("/todos/{id}/tasks/{taskId}", delete_task);
    });
}

async fn index(Extension(user): Extension<Principal>) -> laravel::Result<Json<Vec<ListWithTasks>>> {
    let user_id = user.user_id;
    let lists: Vec<List> =
        db::query!("SELECT * FROM todo_lists WHERE user_id = {user_id} ORDER BY position, id")
            .select_as()
            .await?;
    if lists.is_empty() {
        return Ok(Json(Vec::new()));
    }

    let tasks: Vec<Task> = db::query!(
        "SELECT task.* FROM todo_tasks task JOIN todo_lists list ON list.id = task.todo_list_id
         WHERE list.user_id = {user_id} ORDER BY task.position, task.id"
    )
    .select_as()
    .await?;
    let mut by_list = HashMap::<i64, Vec<Task>>::new();
    for task in tasks {
        by_list.entry(task.todo_list_id).or_default().push(task);
    }
    let result = lists
        .into_iter()
        .map(|list| ListWithTasks {
            tasks: by_list.remove(&list.id).unwrap_or_default(),
            list,
        })
        .collect();
    Ok(Json(result))
}

async fn show(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<Json<ListWithTasks>> {
    let user_id = user.user_id;
    let list = db::query!("SELECT * FROM todo_lists WHERE id = {id} AND user_id = {user_id}")
        .select_one_as::<List>()
        .await?
        .ok_or_else(|| missing("TodoList", id))?;
    let tasks =
        db::query!("SELECT * FROM todo_tasks WHERE todo_list_id = {id} ORDER BY position, id")
            .select_as()
            .await?;
    Ok(Json(ListWithTasks { list, tasks }))
}

async fn create_list(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<ListInput>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let ListInput { name, description } = input;
    let description = description.present().and_then(Option::as_deref);
    let result = db::transaction(async |tx| {
        // 同一个用户的列表追加操作共用行锁，避免分配出重复的顺序。
        db::query!(tx, "SELECT id FROM users WHERE id = {user_id} FOR UPDATE")
            .scalar::<i64>().await?.or_abort(401)?;
        db::query!(tx,
            "INSERT INTO todo_lists (user_id, name, description, position, created_at, updated_at)
             SELECT {user_id}, {name}, {description}, COALESCE(MAX(position), -1) + 1,
                    CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
             FROM todo_lists WHERE user_id = {user_id} RETURNING *"
        ).select_one_as::<List>().await?.or_abort(500)
    }).await;
    list_result(result, StatusCode::CREATED)
}

async fn update_list(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    Valid(input): Valid<ListInput>,
) -> laravel::Result<Response> {
    let user_id = user.user_id;
    let ListInput { name, description } = input;
    let replace_description = !description.is_missing();
    let description = description.present().and_then(Option::as_deref);
    let result = db::query!(
        "UPDATE todo_lists SET name = {name},
                description = CASE WHEN {replace_description} THEN {description} ELSE description END,
                updated_at = CASE WHEN name <> {name} OR ({replace_description} AND description IS DISTINCT FROM {description})
                                  THEN CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai' ELSE updated_at END
         WHERE id = {id} AND user_id = {user_id} RETURNING *"
    ).select_one_as::<List>().await.and_then(|list| list.ok_or_else(|| missing("TodoList", id)));
    list_result(result, StatusCode::OK)
}

async fn delete_list(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
) -> laravel::Result<StatusCode> {
    db::transaction(async |tx| {
        lock_list(tx, user.user_id, id).await?;
        db::query!(tx, "DELETE FROM todo_tasks WHERE todo_list_id = {id}")
            .delete()
            .await?;
        db::query!(tx, "DELETE FROM todo_lists WHERE id = {id}")
            .delete()
            .await?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn create_task(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    Valid(input): Valid<NewTask>,
) -> laravel::Result<(StatusCode, Json<Task>)> {
    let NewTask {
        title,
        due_date,
        priority,
    } = input;
    let due_date = due_date.as_deref().map(str::parse::<Date>).transpose()?;
    let priority = priority.present().copied().unwrap_or(0);
    let task = db::transaction(async |tx| {
        lock_list(tx, user.user_id, id).await?;
        // 完成状态使用表默认值，兼容早期用 smallint 建表的 PostgreSQL。
        db::query!(tx,
            "INSERT INTO todo_tasks (todo_list_id, title, due_date, priority, position, created_at, updated_at)
             SELECT {id}, {title}, {due_date}, {priority}, COALESCE(MAX(position), -1) + 1,
                    CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai', CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
             FROM todo_tasks WHERE todo_list_id = {id} RETURNING *"
        ).select_one_as::<Task>().await?.or_abort(500)
    }).await?;
    Ok((StatusCode::CREATED, Json(task)))
}

async fn update_task(
    Extension(user): Extension<Principal>,
    Params((id, task_id)): Params<(i64, i64)>,
    Valid(input): Valid<TaskPatch>,
) -> laravel::Result<Json<Task>> {
    let title = input.title.present().map(String::as_str);
    let completed = input.is_completed.present().copied().map(i32::from);
    let priority = input.priority.present().copied();
    let position = input.position.present().copied();
    let replace_due = !input.due_date.is_missing();
    let due_date = input
        .due_date
        .present()
        .and_then(Option::as_deref)
        .map(str::parse::<Date>)
        .transpose()?;
    db::transaction(async |tx| {
        lock_list(tx, user.user_id, id).await?;
        let task = db::query!(tx,
            "UPDATE todo_tasks SET title = COALESCE({title}, title),
                 is_completed = COALESCE(
                     (jsonb_populate_record(NULL::todo_tasks, jsonb_build_object('is_completed', {completed}::int))).is_completed,
                     is_completed),
                 priority = COALESCE({priority}, priority), position = COALESCE({position}, position),
                 due_date = CASE WHEN {replace_due} THEN {due_date} ELSE due_date END,
                 updated_at = CASE WHEN title <> {title} OR is_completed::int <> {completed}
                                      OR priority <> {priority} OR position <> {position}
                                      OR ({replace_due} AND due_date IS DISTINCT FROM {due_date})
                                   THEN CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai' ELSE updated_at END
             WHERE id = {task_id} AND todo_list_id = {id} RETURNING *"
        ).select_one_as::<Task>().await?.ok_or_else(|| missing("TodoTask", task_id))?;
        Ok(Json(task))
    }).await
}

async fn delete_task(
    Extension(user): Extension<Principal>,
    Params((id, task_id)): Params<(i64, i64)>,
) -> laravel::Result<StatusCode> {
    db::transaction(async |tx| {
        lock_list(tx, user.user_id, id).await?;
        let removed = db::query!(
            tx,
            "DELETE FROM todo_tasks WHERE id = {task_id} AND todo_list_id = {id}"
        )
        .delete()
        .await?;
        if removed == 0 {
            return Err(missing("TodoTask", task_id));
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn reorder_tasks(
    Extension(user): Extension<Principal>,
    Params(id): Params<i64>,
    Valid(input): Valid<Reorder>,
) -> laravel::Result<Response> {
    db::transaction(async |tx| {
        let list = lock_list(tx, user.user_id, id).await?;
        let current: HashSet<_> = db::query!(tx, "SELECT id FROM todo_tasks WHERE todo_list_id = {id}")
            .select_as::<i64>().await?.into_iter().collect();
        if input.task_ids.len() != current.len() {
            return Ok(invalid("task_ids", "任务重排时必须提交该列表中的全部任务 ID。"));
        }
        let mut seen = HashSet::with_capacity(input.task_ids.len());
        for (position, task_id) in input.task_ids.iter().enumerate() {
            let field = format!("task_ids.{position}");
            if !current.contains(task_id) {
                return Ok(invalid(&field, "所选任务不在此列表中。"));
            }
            if !seen.insert(task_id) {
                return Ok(invalid(&field, "所选任务 ID 有重复。"));
            }
        }
        let data = serde_json::to_string(&input.task_ids)?;
        db::query!(tx,
            "UPDATE todo_tasks task SET position = next.position - 1,
                 updated_at = CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai'
             FROM jsonb_array_elements_text({data}::jsonb) WITH ORDINALITY AS next(id, position)
             WHERE task.todo_list_id = {id} AND task.id = next.id::bigint AND task.position <> next.position - 1"
        ).update().await?;
        let tasks = db::query!(tx, "SELECT * FROM todo_tasks WHERE todo_list_id = {id} ORDER BY position, id")
            .select_as().await?;
        Ok(Json(ListWithTasks { list, tasks }).into_response())
    }).await
}

async fn lock_list(
    tx: &mut db::AnyTransaction<'_>,
    user_id: i64,
    id: i64,
) -> laravel::Result<List> {
    db::query!(
        tx,
        "SELECT * FROM todo_lists WHERE id = {id} AND user_id = {user_id} FOR UPDATE"
    )
    .select_one_as()
    .await?
    .ok_or_else(|| missing("TodoList", id))
}

fn missing(model: &str, id: i64) -> laravel::Error {
    laravel::abort_with(
        StatusCode::NOT_FOUND,
        format!("No query results for model [App\\Models\\Todo\\{model}] {id}"),
    )
}

fn list_result(result: laravel::Result<List>, status: StatusCode) -> laravel::Result<Response> {
    match result {
        Ok(list) => Ok((status, Json(list)).into_response()),
        Err(error) if db::is_unique_violation(&error) => Ok(invalid("name", "列表名称已被使用。")),
        Err(error) => Err(error),
    }
}
