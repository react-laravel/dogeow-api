-- 在独立测试库复现 C 站笔记和链接表的数字 ID 与小整数布尔值。
BEGIN;
ALTER TABLE notes
    ALTER COLUMN id TYPE numeric(20, 0),
    ALTER COLUMN user_id TYPE numeric(20, 0),
    ALTER COLUMN note_category_id TYPE numeric(20, 0),
    ALTER COLUMN is_wiki DROP DEFAULT,
    ALTER COLUMN is_draft DROP DEFAULT,
    ALTER COLUMN is_wiki TYPE smallint USING is_wiki::int,
    ALTER COLUMN is_draft TYPE smallint USING is_draft::int,
    ALTER COLUMN is_wiki SET DEFAULT 0,
    ALTER COLUMN is_draft SET DEFAULT 0;
ALTER TABLE note_links
    ALTER COLUMN id TYPE numeric(20, 0),
    ALTER COLUMN source_id TYPE numeric(20, 0),
    ALTER COLUMN target_id TYPE numeric(20, 0);
COMMIT;
