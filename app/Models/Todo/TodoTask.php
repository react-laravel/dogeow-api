<?php

namespace App\Models\Todo;

use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;
use Illuminate\Support\Carbon;

/**
 * @property int $id
 * @property int $todo_list_id
 * @property string $title
 * @property bool $is_completed
 * @property int $position
 * @property Carbon|null $due_date
 * @property int $priority
 */
class TodoTask extends Model
{
    protected $table = 'todo_tasks';

    protected $fillable = ['todo_list_id', 'title', 'is_completed', 'due_date', 'priority', 'position'];

    protected function casts(): array
    {
        return [
            'todo_list_id' => 'integer',
            'is_completed' => 'boolean',
            'position' => 'integer',
            'due_date' => 'date:Y-m-d',
            'priority' => 'integer',
        ];
    }

    public function todoList(): BelongsTo
    {
        return $this->belongsTo(TodoList::class, 'todo_list_id');
    }
}
