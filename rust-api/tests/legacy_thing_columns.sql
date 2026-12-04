-- 在独立测试库复现 C 站导入的物品、分类和位置表类型。
BEGIN;
ALTER TABLE thing_areas
    ALTER COLUMN id TYPE numeric(20, 0),
    ALTER COLUMN user_id TYPE numeric(20, 0),
    ALTER COLUMN is_default DROP DEFAULT,
    ALTER COLUMN is_default TYPE smallint USING is_default::int,
    ALTER COLUMN is_default SET DEFAULT 0;
ALTER TABLE thing_rooms
    ALTER COLUMN id TYPE numeric(20, 0),
    ALTER COLUMN user_id TYPE numeric(20, 0),
    ALTER COLUMN area_id TYPE numeric(20, 0);
ALTER TABLE thing_spots
    ALTER COLUMN id TYPE numeric(20, 0),
    ALTER COLUMN user_id TYPE numeric(20, 0),
    ALTER COLUMN room_id TYPE numeric(20, 0);
ALTER TABLE thing_item_categories
    ALTER COLUMN id TYPE numeric(20, 0),
    ALTER COLUMN user_id TYPE numeric(20, 0),
    ALTER COLUMN parent_id TYPE numeric(20, 0);
ALTER TABLE thing_items
    ALTER COLUMN id TYPE numeric(20, 0),
    ALTER COLUMN user_id TYPE numeric(20, 0),
    ALTER COLUMN category_id TYPE numeric(20, 0),
    ALTER COLUMN area_id TYPE numeric(20, 0),
    ALTER COLUMN room_id TYPE numeric(20, 0),
    ALTER COLUMN spot_id TYPE numeric(20, 0),
    ALTER COLUMN is_public DROP DEFAULT,
    ALTER COLUMN is_public TYPE smallint USING is_public::int,
    ALTER COLUMN is_public SET DEFAULT 0;
ALTER TABLE thing_item_images
    ALTER COLUMN id TYPE numeric(20, 0),
    ALTER COLUMN item_id TYPE numeric(20, 0),
    ALTER COLUMN is_primary DROP DEFAULT,
    ALTER COLUMN is_primary TYPE smallint USING is_primary::int,
    ALTER COLUMN is_primary SET DEFAULT 0;
COMMIT;
