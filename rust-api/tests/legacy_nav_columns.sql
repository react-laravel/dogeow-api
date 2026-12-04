-- 在已跑完 PHP 迁移的独立测试库复现线上旧表列类型。
BEGIN;

ALTER TABLE nav_categories
    ALTER COLUMN id TYPE numeric(20, 0),
    ALTER COLUMN is_visible DROP DEFAULT,
    ALTER COLUMN is_visible TYPE smallint USING is_visible::int,
    ALTER COLUMN is_visible SET DEFAULT 1;

ALTER TABLE nav_items
    ALTER COLUMN id TYPE numeric(20, 0),
    ALTER COLUMN nav_category_id TYPE numeric(20, 0),
    ALTER COLUMN is_visible DROP DEFAULT,
    ALTER COLUMN is_new_window DROP DEFAULT,
    ALTER COLUMN is_visible TYPE smallint USING is_visible::int,
    ALTER COLUMN is_new_window TYPE smallint USING is_new_window::int,
    ALTER COLUMN is_visible SET DEFAULT 1,
    ALTER COLUMN is_new_window SET DEFAULT 0;

COMMIT;
