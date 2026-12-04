<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    public function up(): void
    {
        Schema::table('todo_tasks', function (Blueprint $table) {
            $table->date('due_date')->nullable()->after('is_completed')->comment('截止日期');
            $table->unsignedTinyInteger('priority')->default(0)->after('due_date')->comment('优先级：0 无，1 低，2 中，3 高');
        });
    }

    public function down(): void
    {
        Schema::table('todo_tasks', function (Blueprint $table) {
            $table->dropColumn(['due_date', 'priority']);
        });
    }
};
