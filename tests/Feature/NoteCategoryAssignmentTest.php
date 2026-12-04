<?php

namespace Tests\Feature;

use App\Models\Note\Note;
use App\Models\Note\NoteCategory;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Laravel\Sanctum\Sanctum;
use Tests\TestCase;

/**
 * 笔记编辑器中设置分类与标签
 */
class NoteCategoryAssignmentTest extends TestCase
{
    use RefreshDatabase;

    protected User $user;

    protected function setUp(): void
    {
        parent::setUp();
        $this->user = User::factory()->create(['is_admin' => false]);
        Sanctum::actingAs($this->user);
    }

    public function test_store_assigns_own_category_and_tags(): void
    {
        $category = NoteCategory::create(['user_id' => $this->user->id, 'name' => '工作']);

        $response = $this->postJson('/api/notes', [
            'title' => '周报',
            'note_category_id' => $category->id,
            'tags' => ['计划', '复盘'],
        ]);

        $response->assertStatus(201)
            ->assertJsonPath('data.note_category_id', $category->id)
            ->assertJsonPath('data.category.name', '工作')
            ->assertJsonCount(2, 'data.tags');
    }

    public function test_update_changes_and_clears_category(): void
    {
        $category = NoteCategory::create(['user_id' => $this->user->id, 'name' => '生活']);
        $note = Note::factory()->create(['user_id' => $this->user->id, 'note_category_id' => null]);

        $this->putJson("/api/notes/{$note->id}", ['note_category_id' => $category->id])
            ->assertOk()
            ->assertJsonPath('data.category.name', '生活');
        $this->assertSame($category->id, $note->fresh()->note_category_id);

        $this->putJson("/api/notes/{$note->id}", ['note_category_id' => null])
            ->assertOk()
            ->assertJsonPath('data.category', null);
        $this->assertNull($note->fresh()->note_category_id);
    }

    public function test_update_without_category_field_keeps_existing_category(): void
    {
        $category = NoteCategory::create(['user_id' => $this->user->id, 'name' => '保留']);
        $note = Note::factory()->create(['user_id' => $this->user->id, 'note_category_id' => $category->id]);

        $this->putJson("/api/notes/{$note->id}", ['title' => '只改标题'])->assertOk();

        $this->assertSame($category->id, $note->fresh()->note_category_id);
    }

    public function test_rejects_category_owned_by_another_user(): void
    {
        $other = User::factory()->create();
        $foreign = NoteCategory::create(['user_id' => $other->id, 'name' => '别人的']);
        $note = Note::factory()->create(['user_id' => $this->user->id]);

        $this->postJson('/api/notes', ['title' => 'x', 'note_category_id' => $foreign->id])
            ->assertStatus(422)
            ->assertJsonValidationErrors('note_category_id');

        $this->putJson("/api/notes/{$note->id}", ['note_category_id' => $foreign->id])
            ->assertStatus(422)
            ->assertJsonValidationErrors('note_category_id');
    }

    public function test_rejects_missing_category(): void
    {
        $this->postJson('/api/notes', ['title' => 'x', 'note_category_id' => 999999])
            ->assertStatus(422)
            ->assertJsonValidationErrors('note_category_id');
    }
}
