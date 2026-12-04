<?php

namespace Tests\Feature\Controllers\Todo;

use App\Models\Todo\TodoList;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Laravel\Sanctum\Sanctum;
use Tests\TestCase;

class TodoTaskSchedulingTest extends TestCase
{
    use RefreshDatabase;

    public function test_store_task_accepts_due_date_and_priority(): void
    {
        $list = $this->createList();

        $this->postJson("/api/todos/{$list->id}/tasks", [
            'title' => '交房租',
            'due_date' => '2026-12-10',
            'priority' => 3,
        ])
            ->assertCreated()
            ->assertJsonPath('due_date', '2026-12-10')
            ->assertJsonPath('priority', 3);
    }

    public function test_store_task_defaults_to_no_due_date_and_no_priority(): void
    {
        $list = $this->createList();

        $this->postJson("/api/todos/{$list->id}/tasks", ['title' => '随手记'])
            ->assertCreated()
            ->assertJsonPath('due_date', null)
            ->assertJsonPath('priority', 0);
    }

    public function test_update_task_sets_and_clears_due_date_and_priority(): void
    {
        $list = $this->createList();
        $taskId = $this->postJson("/api/todos/{$list->id}/tasks", ['title' => 'A'])->json('id');

        $this->patchJson("/api/todos/{$list->id}/tasks/{$taskId}", ['due_date' => '2026-12-31', 'priority' => 2])
            ->assertOk()
            ->assertJsonPath('due_date', '2026-12-31')
            ->assertJsonPath('priority', 2);

        $this->patchJson("/api/todos/{$list->id}/tasks/{$taskId}", ['due_date' => null, 'priority' => 0])
            ->assertOk()
            ->assertJsonPath('due_date', null)
            ->assertJsonPath('priority', 0);
    }

    public function test_rejects_invalid_due_date_and_priority(): void
    {
        $list = $this->createList();

        $this->postJson("/api/todos/{$list->id}/tasks", [
            'title' => 'A',
            'due_date' => '12/10/2026',
            'priority' => 5,
        ])
            ->assertUnprocessable()
            ->assertJsonValidationErrors(['due_date', 'priority']);
    }

    public function test_list_index_includes_scheduling_fields(): void
    {
        $list = $this->createList();
        $this->postJson("/api/todos/{$list->id}/tasks", ['title' => 'A', 'due_date' => '2026-12-05', 'priority' => 1]);

        $this->getJson('/api/todos')
            ->assertOk()
            ->assertJsonPath('0.tasks.0.due_date', '2026-12-05')
            ->assertJsonPath('0.tasks.0.priority', 1);
    }

    private function createList(): TodoList
    {
        $user = User::factory()->create();
        Sanctum::actingAs($user);

        return TodoList::query()->create(['user_id' => $user->id, 'name' => 'Work']);
    }
}
