<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    public function up(): void
    {
        Schema::table('book_marks', function (Blueprint $table) {
            $table->string('chapter_id', 64)->change();
        });
    }

    public function down(): void
    {
        if (DB::connection()->getDriverName() === 'pgsql') {
            // PostgreSQL 回滚时要求显式转换，不兼容的章节 ID 会使回滚失败并保留原数据。
            DB::statement('ALTER TABLE book_marks ALTER COLUMN chapter_id TYPE integer USING chapter_id::integer');

            return;
        }

        Schema::table('book_marks', function (Blueprint $table) {
            $table->unsignedInteger('chapter_id')->change();
        });
    }
};
