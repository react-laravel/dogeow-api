-- 在应用完待办迁移的独立测试库复现 C 站导入表的 ID、排序和布尔字段类型。
BEGIN;

ALTER TABLE todo_lists
    ALTER COLUMN id TYPE numeric(20, 0),
    ALTER COLUMN user_id TYPE numeric(20, 0),
    ALTER COLUMN position TYPE bigint;

ALTER TABLE todo_tasks
    ALTER COLUMN id TYPE numeric(20, 0),
    ALTER COLUMN todo_list_id TYPE numeric(20, 0),
    ALTER COLUMN position TYPE bigint,
    ALTER COLUMN is_completed DROP DEFAULT,
    ALTER COLUMN is_completed TYPE smallint USING is_completed::int,
    ALTER COLUMN is_completed SET DEFAULT 0;

COMMIT;
