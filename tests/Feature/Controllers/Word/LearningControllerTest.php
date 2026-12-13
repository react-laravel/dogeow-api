<?php

namespace Tests\Feature\Controllers\Word;

use App\Models\User;
use App\Models\Word\Book;
use App\Models\Word\Category;
use App\Models\Word\EducationLevel;
use App\Models\Word\UserSetting;
use App\Models\Word\UserWord;
use App\Models\Word\Word;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Tests\TestCase;

class LearningControllerTest extends TestCase
{
    use RefreshDatabase;

    private function createCategory(array $attributes = []): Category
    {
        return Category::create(array_merge([
            'name' => 'Test Category',
            'description' => 'Test Category Description',
            'sort_order' => 1,
        ], $attributes));
    }

    private function createBook(array $attributes = []): Book
    {
        $category = $this->createCategory();

        return Book::create(array_merge([
            'word_category_id' => $category->id,
            'name' => 'Test Book',
            'description' => 'Test Book Description',
            'difficulty' => 1,
            'total_words' => 10,
            'sort_order' => 1,
        ], $attributes));
    }

    private function createWord(array $attributes = []): Word
    {
        return Word::create(array_merge([
            'content' => 'test',
            'phonetic_us' => '/test/',
            'explanation' => json_encode(['en' => 'test', 'zh' => '测试']),
            'example_sentences' => [],
            'difficulty' => 1,
            'frequency' => 1,
        ], $attributes));
    }

    private function createEducationLevel(array $attributes = []): EducationLevel
    {
        return EducationLevel::create(array_merge([
            'code' => 'primary',
            'name' => 'Primary',
            'sort_order' => 1,
        ], $attributes));
    }

    private function createUserSetting(User $user, array $attributes = []): UserSetting
    {
        return UserSetting::create(array_merge([
            'user_id' => $user->id,
            'daily_new_words' => 10,
            'review_multiplier' => 2,
            'is_auto_pronounce' => true,
        ], $attributes));
    }

    public function test_can_get_daily_words(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook();
        $word = $this->createWord(['content' => 'apple']);
        $book->words()->attach($word->id, ['sort_order' => 1]);
        $this->createUserSetting($user, ['current_book_id' => $book->id]);

        $response = $this->actingAs($user)
            ->getJson('/api/word/daily');

        $response->assertStatus(200);
        $data = $response->json('data');
        $this->assertIsArray($data);
        $this->assertNotEmpty($data);
        $this->assertEquals('apple', $data[0]['content']);
    }

    public function test_get_daily_words_returns_empty_when_no_book(): void
    {
        $user = User::factory()->create();
        $this->createUserSetting($user);

        $response = $this->actingAs($user)
            ->getJson('/api/word/daily');

        $response->assertStatus(200);
        $response->assertJsonPath('data', []);
    }

    public function test_get_daily_words_returns_empty_when_current_book_does_not_exist(): void
    {
        $user = User::factory()->create();
        $this->createUserSetting($user, ['current_book_id' => 999999]);

        $response = $this->actingAs($user)
            ->getJson('/api/word/daily');

        $response->assertStatus(200)
            ->assertJsonPath('data', []);
    }

    public function test_can_get_review_words(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook();
        $word = $this->createWord(['content' => 'review']);
        $this->createUserSetting($user, ['current_book_id' => $book->id]);

        // Create a user word that needs review (status 1-3, next_review_at in past)
        UserWord::create([
            'user_id' => $user->id,
            'word_id' => $word->id,
            'word_book_id' => $book->id,
            'status' => 1,
            'stage' => 1,
            'ease_factor' => 2.50,
            'next_review_at' => now()->subDay(),
            'review_count' => 0,
        ]);

        $response = $this->actingAs($user)
            ->getJson('/api/word/review');

        $response->assertStatus(200);
        $data = $response->json('data');
        $this->assertIsArray($data);
    }

    public function test_can_mark_word_as_remembered(): void
    {
        $this->markTestSkipped('word_user_words table does not exist in test database');
    }

    public function test_mark_word_as_not_remembered_does_not_create_record_for_new_word(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook();
        $word = $this->createWord();
        $book->words()->attach($word->id, ['sort_order' => 1]);
        $this->createUserSetting($user, ['current_book_id' => $book->id]);

        $response = $this->actingAs($user)
            ->postJson('/api/word/mark/' . $word->id, [
                'remembered' => false,
            ]);

        $response->assertStatus(200);
        $response->assertJsonPath('message', '单词标记成功');

        $this->assertNull(UserWord::where('user_id', $user->id)
            ->where('word_id', $word->id)
            ->first());
    }

    public function test_mark_word_as_not_remembered_updates_existing_record(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook();
        $word = $this->createWord();
        $book->words()->attach($word->id, ['sort_order' => 1]);
        $this->createUserSetting($user, ['current_book_id' => $book->id]);

        UserWord::create([
            'user_id' => $user->id,
            'word_id' => $word->id,
            'word_book_id' => $book->id,
            'status' => 1,
            'stage' => 1,
            'ease_factor' => 2.50,
            'next_review_at' => now()->subDay(),
            'review_count' => 1,
        ]);

        $response = $this->actingAs($user)
            ->postJson('/api/word/mark/' . $word->id, [
                'remembered' => false,
            ]);

        $response->assertStatus(200);

        $userWord = UserWord::where('user_id', $user->id)
            ->where('word_id', $word->id)
            ->first();
        $this->assertNotNull($userWord);
        $this->assertGreaterThan(1, $userWord->review_count);
        $this->assertGreaterThan(0, $userWord->wrong_count);
    }

    public function test_get_daily_words_returns_next_unlearned_batch(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook(['total_words' => 20]);
        $firstWord = $this->createWord(['content' => 'alpha']);
        $secondWord = $this->createWord(['content' => 'beta']);
        $book->words()->attach($firstWord->id, ['sort_order' => 1]);
        $book->words()->attach($secondWord->id, ['sort_order' => 2]);
        $this->createUserSetting($user, ['current_book_id' => $book->id, 'daily_new_words' => 1]);

        UserWord::create([
            'user_id' => $user->id,
            'word_id' => $firstWord->id,
            'word_book_id' => $book->id,
            'status' => 1,
            'stage' => 0,
            'ease_factor' => 2.50,
            'next_review_at' => now()->addDay(),
            'review_count' => 1,
        ]);

        $response = $this->actingAs($user)
            ->getJson('/api/word/daily');

        $response->assertStatus(200);
        $data = $response->json('data');
        $this->assertCount(1, $data);
        $this->assertEquals('beta', $data[0]['content']);
        $this->assertFalse($data[0]['is_review_word']);
    }

    public function test_get_daily_words_picks_new_words_randomly_instead_of_book_order(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook(['total_words' => 30]);
        $wordIds = [];
        for ($i = 1; $i <= 30; $i++) {
            $word = $this->createWord(['content' => sprintf('word%02d', $i)]);
            $book->words()->attach($word->id, ['sort_order' => $i]);
            $wordIds[] = $word->id;
        }
        $this->createUserSetting($user, ['current_book_id' => $book->id, 'daily_new_words' => 5]);

        $firstInBookOrder = array_slice($wordIds, 0, 5);
        $onlyBookOrder = true;

        for ($attempt = 0; $attempt < 10; $attempt++) {
            $data = $this->actingAs($user)->getJson('/api/word/daily')->assertOk()->json('data');
            $ids = array_column($data, 'id');

            $this->assertCount(5, $ids);
            $this->assertCount(5, array_unique($ids));
            $this->assertEmpty(array_diff($ids, $wordIds));

            if ($ids !== $firstInBookOrder) {
                $onlyBookOrder = false;
            }
        }

        $this->assertFalse($onlyBookOrder, 'New words should not always follow the book order');
    }

    public function test_get_daily_words_includes_same_day_forgotten_words(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook();
        $word = $this->createWord(['content' => 'retry']);
        $book->words()->attach($word->id, ['sort_order' => 1]);
        $this->createUserSetting($user, ['current_book_id' => $book->id, 'daily_new_words' => 5]);

        UserWord::create([
            'user_id' => $user->id,
            'word_id' => $word->id,
            'word_book_id' => $book->id,
            'status' => 1,
            'stage' => 0,
            'ease_factor' => 2.50,
            'wrong_count' => 0,
            'review_count' => 1,
            'last_review_at' => now(),
            'next_review_at' => now()->subDay(),
        ]);

        $this->actingAs($user)->postJson('/api/word/mark/' . $word->id, ['remembered' => false])->assertOk();
        $response = $this->getJson('/api/word/daily');

        $response->assertStatus(200);
        $data = $response->json('data');
        $this->assertNotEmpty($data);
        $this->assertEquals('retry', $data[0]['content']);
        $this->assertTrue($data[0]['is_review_word']);
    }

    public function test_can_mark_word_as_not_remembered(): void
    {
        $this->markTestSkipped('Replaced by test_mark_word_as_not_remembered_updates_existing_record');
    }

    public function test_mark_word_initializes_existing_pending_user_word(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook();
        $word = $this->createWord();
        $this->createUserSetting($user, ['current_book_id' => $book->id]);

        $userWord = UserWord::create([
            'user_id' => $user->id,
            'word_id' => $word->id,
            'word_book_id' => $book->id,
            'status' => 0,
            'stage' => 5,
            'ease_factor' => 1.3,
        ]);

        $response = $this->actingAs($user)
            ->postJson('/api/word/mark/' . $word->id, [
                'remembered' => true,
            ]);

        $response->assertStatus(200);
        $userWord->refresh();
        $this->assertGreaterThanOrEqual(1, $userWord->stage);
        $this->assertGreaterThan(1.3, $userWord->ease_factor);
        $this->assertSame(1, $userWord->review_count);
    }

    public function test_mark_word_validates_remembered_boolean(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook();
        $word = $this->createWord();
        $book->words()->attach($word->id, ['sort_order' => 1]);
        $this->createUserSetting($user, ['current_book_id' => $book->id]);

        $response = $this->actingAs($user)
            ->postJson('/api/word/mark/' . $word->id, [
                'remembered' => 'not-a-boolean',
            ]);

        $response->assertStatus(422);
    }

    public function test_can_mark_word_as_simple(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook();
        $word = $this->createWord();
        $book->words()->attach($word->id, ['sort_order' => 1]);
        $this->createUserSetting($user, ['current_book_id' => $book->id]);

        $response = $this->actingAs($user)
            ->postJson('/api/word/simple/' . $word->id);

        $response->assertStatus(200);
        $response->assertJsonPath('message', '已设为简单词');

        $userWord = UserWord::where('user_id', $user->id)
            ->where('word_id', $word->id)
            ->first();
        $this->assertNotNull($userWord);
        $this->assertSame(4, $userWord->status);
        $this->assertNull($userWord->next_review_at);
    }

    public function test_mark_word_as_simple_requires_book(): void
    {
        $user = User::factory()->create();
        $word = $this->createWord();
        $this->createUserSetting($user);

        $response = $this->actingAs($user)
            ->postJson('/api/word/simple/' . $word->id);

        $response->assertStatus(422);
    }

    public function test_can_get_progress(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook();
        $this->createUserSetting($user, ['current_book_id' => $book->id]);

        $response = $this->actingAs($user)
            ->getJson('/api/word/progress');

        $response->assertStatus(200);
        $response->assertJsonStructure([
            'data' => [
                'total_words',
                'learned_words',
                'mastered_words',
                'difficult_words',
                'simple_words',
                'progress_percentage',
            ],
        ]);
    }

    public function test_get_progress_returns_zero_when_no_book(): void
    {
        $user = User::factory()->create();
        $this->createUserSetting($user);

        $response = $this->actingAs($user)
            ->getJson('/api/word/progress');

        $response->assertStatus(200);
        $response->assertJsonPath('data.total_words', 0);
        $response->assertJsonPath('data.learned_words', 0);
        $response->assertJsonPath('data.progress_percentage', 0);
    }

    public function test_get_progress_returns_not_found_when_current_book_is_missing(): void
    {
        $user = User::factory()->create();
        $this->createUserSetting($user, ['current_book_id' => 999999]);

        $response = $this->actingAs($user)
            ->getJson('/api/word/progress');

        $response->assertStatus(404)
            ->assertJsonPath('message', '单词书不存在');
    }

    public function test_get_progress_returns_zero_percentage_when_book_has_no_words(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook(['total_words' => 0]);
        $this->createUserSetting($user, ['current_book_id' => $book->id]);

        $response = $this->actingAs($user)
            ->getJson('/api/word/progress');

        $response->assertStatus(200)
            ->assertJsonPath('data.total_words', 0)
            ->assertJsonPath('data.progress_percentage', 0);
    }

    public function test_can_search_word(): void
    {
        $user = User::factory()->create();
        $word = $this->createWord(['content' => 'hello']);

        $response = $this->actingAs($user)
            ->getJson('/api/word/search/hello');

        $response->assertStatus(200);
        $response->assertJsonPath('data.found', true);
        $response->assertJsonPath('data.word.content', 'hello');
    }

    public function test_search_word_returns_not_found(): void
    {
        $user = User::factory()->create();

        $response = $this->actingAs($user)
            ->getJson('/api/word/search/nonexistentword');

        $response->assertStatus(200)
            ->assertJsonPath('data.found', false);
    }

    public function test_search_word_requires_non_empty_keyword(): void
    {
        $user = User::factory()->create();

        $response = $this->actingAs($user)
            ->getJson('/api/word/search/%20%20');

        $response->assertStatus(422)
            ->assertJsonPath('message', '请输入搜索关键词');
    }

    public function test_admin_can_update_word(): void
    {
        $admin = User::factory()->create(['is_admin' => true]);
        $word = $this->createWord();

        $response = $this->actingAs($admin)
            ->patchJson('/api/word/' . $word->id, [
                'explanation' => 'Updated explanation',
            ]);

        $response->assertStatus(200);
        $response->assertJsonPath('message', '单词更新成功');
        $response->assertJsonPath('data.word.explanation', 'Updated explanation');
    }

    public function test_non_admin_cannot_update_global_word(): void
    {
        $user = User::factory()->create(['is_admin' => false]);
        $word = $this->createWord(['explanation' => 'original']);

        $response = $this->actingAs($user)
            ->patchJson('/api/word/' . $word->id, [
                'explanation' => 'tampered',
            ]);

        $response->assertStatus(403);
        $this->assertSame('original', $word->fresh()->explanation);
    }

    public function test_can_create_word_and_attach_books_by_education_level(): void
    {
        $user = User::factory()->create();
        $level = $this->createEducationLevel([
            'code' => 'ielts',
            'name' => 'IELTS',
        ]);
        $book = $this->createBook(['total_words' => 0]);
        $book->educationLevels()->attach($level->id);

        $response = $this->actingAs($user)
            ->postJson('/api/word/create', [
                'content' => 'aberration',
                'phonetic_us' => '/ˌæbəˈreɪʃən/',
                'explanation' => 'something that differs',
                'example_sentences' => [
                    ['en' => 'It was an aberration.', 'zh' => '那是个例外。'],
                ],
                'education_level_codes' => ['ielts'],
            ]);

        $response->assertStatus(200)
            ->assertJsonPath('message', '单词创建成功')
            ->assertJsonPath('data.word.content', 'aberration');

        $word = Word::where('content', 'aberration')->firstOrFail();
        $this->assertDatabaseHas('word_education_level', [
            'word_id' => $word->id,
            'education_level_id' => $level->id,
        ]);
        $this->assertDatabaseHas('word_book_word', [
            'word_book_id' => $book->id,
            'word_id' => $word->id,
            'sort_order' => 1,
        ]);
        $this->assertSame(1, $book->fresh()->total_words);
    }

    public function test_can_get_fill_blank_words(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook();
        $word = $this->createWord([
            'example_sentences' => [
                ['en' => 'This is a test sentence.', 'zh' => '这是一个测试句子。'],
            ],
        ]);
        $book->words()->attach($word->id, ['sort_order' => 1]);
        $this->createUserSetting($user, ['current_book_id' => $book->id]);

        // Create user word with status 1 (learning)
        UserWord::create([
            'user_id' => $user->id,
            'word_id' => $word->id,
            'word_book_id' => $book->id,
            'status' => 1,
            'stage' => 0,
            'ease_factor' => 2.50,
        ]);

        $response = $this->actingAs($user)
            ->getJson('/api/word/fill-blank');

        $response->assertStatus(200);
        $data = $response->json('data');
        $this->assertIsArray($data);
        $this->assertNotEmpty($data);
        $this->assertArrayHasKey('content', $data[0]);
        $this->assertArrayHasKey('example_sentences', $data[0]);
    }

    public function test_fill_blank_returns_empty_collection_when_no_example_sentences(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook();
        $wordWithoutExamples = $this->createWord([
            'content' => 'empty-examples',
            'example_sentences' => [],
        ]);
        $book->words()->attach($wordWithoutExamples->id, ['sort_order' => 1]);
        $this->createUserSetting($user, ['current_book_id' => $book->id]);

        UserWord::create([
            'user_id' => $user->id,
            'word_id' => $wordWithoutExamples->id,
            'word_book_id' => $book->id,
            'status' => 1,
            'stage' => 0,
            'ease_factor' => 2.50,
        ]);

        $response = $this->actingAs($user)
            ->getJson('/api/word/fill-blank');

        $response->assertStatus(200);
        $this->assertSame([], $response->json('data'));
    }

    public function test_fill_blank_ignores_words_with_empty_example_arrays(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook();
        $withExamples = $this->createWord([
            'content' => 'has-examples',
            'example_sentences' => [
                ['en' => 'I have an example.', 'zh' => '我有例句。'],
            ],
        ]);
        $withoutExamples = $this->createWord([
            'content' => 'no-examples',
            'example_sentences' => [],
        ]);
        $book->words()->attach($withExamples->id, ['sort_order' => 1]);
        $book->words()->attach($withoutExamples->id, ['sort_order' => 2]);
        $this->createUserSetting($user, [
            'current_book_id' => $book->id,
            'daily_new_words' => 10,
        ]);

        foreach ([$withExamples, $withoutExamples] as $word) {
            UserWord::create([
                'user_id' => $user->id,
                'word_id' => $word->id,
                'word_book_id' => $book->id,
                'status' => 1,
                'stage' => 0,
                'ease_factor' => 2.50,
            ]);
        }

        $response = $this->actingAs($user)
            ->getJson('/api/word/fill-blank');

        $response->assertStatus(200);
        $data = $response->json('data');
        $this->assertCount(1, $data);
        $this->assertSame('has-examples', $data[0]['content']);
    }

    public function test_can_estimate_vocabulary_size(): void
    {
        $user = User::factory()->create();
        $alpha = $this->createWord([
            'content' => 'Alpha',
            'explanation' => 'Alpha explanation',
        ]);
        $beta = $this->createWord([
            'content' => 'beta',
            'explanation' => 'Beta explanation',
        ]);
        $gamma = $this->createWord([
            'content' => 'Gamma',
            'explanation' => 'Gamma explanation',
        ]);
        $this->createWord([
            'content' => 'ignored',
            'explanation' => '',
        ]);

        $response = $this->actingAs($user)
            ->postJson('/api/word/quiz/estimate', [
                'answers' => [
                    ['word_id' => $alpha->id, 'correct' => true],
                    ['word_id' => $beta->id, 'correct' => true],
                    ['word_id' => $gamma->id, 'correct' => false],
                ],
            ]);

        $response->assertStatus(200)
            ->assertJsonPath('data.tested_count', 3)
            ->assertJsonPath('data.correct_count', 2)
            ->assertJsonPath('data.accuracy', 0.5385)
            ->assertJsonPath('data.estimated_vocabulary_size', 2)
            ->assertJsonPath('data.confidence', 'low');
    }

    public function test_estimate_vocabulary_validates_answers_payload(): void
    {
        $user = User::factory()->create();

        $response = $this->actingAs($user)
            ->postJson('/api/word/quiz/estimate', [
                'answers' => [],
            ]);

        $response->assertStatus(422);
    }

    public function test_requires_authentication_for_daily_words(): void
    {
        $response = $this->getJson('/api/word/daily');

        $response->assertStatus(401);
    }

    public function test_requires_authentication_for_progress(): void
    {
        $response = $this->getJson('/api/word/progress');

        $response->assertStatus(401);
    }

    public function test_daily_words_uses_saved_limits_and_includes_pending_new_words(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook(['total_words' => 24]);
        $this->createUserSetting($user, ['current_book_id' => $book->id, 'daily_new_words' => 4]);

        for ($index = 1; $index <= 24; $index++) {
            $word = $this->createWord(['content' => 'new-' . $index]);
            $book->words()->attach($word->id, ['sort_order' => $index]);
            if ($index <= 20) {
                UserWord::create([
                    'user_id' => $user->id, 'word_id' => $word->id,
                    'word_book_id' => $book->id, 'status' => 0, 'stage' => 0,
                ]);
            }
        }

        $this->actingAs($user)->putJson('/api/word/settings', [
            'daily_new_words' => 10, 'review_multiplier' => 3,
        ])->assertOk()->assertJsonPath('setting.daily_new_words', 10);

        $first = $this->getJson('/api/word/daily')->assertOk()->assertJsonCount(10, 'data')->json('data');
        foreach ($first as $word) {
            $this->assertFalse($word['is_review_word']);
            $this->postJson('/api/word/mark/' . $word['id'], ['remembered' => true])->assertOk();
        }
        $second = $this->getJson('/api/word/daily')->assertOk()->assertJsonCount(10, 'data')->json('data');
        $this->assertSame([], array_values(array_intersect(array_column($first, 'id'), array_column($second, 'id'))));
    }

    public function test_four_completed_review_words_do_not_repeat_despite_historical_mistakes(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook(['total_words' => 4]);
        $this->createUserSetting($user, ['current_book_id' => $book->id]);
        for ($index = 1; $index <= 4; $index++) {
            $word = $this->createWord(['content' => 'review-' . $index]);
            $book->words()->attach($word->id, ['sort_order' => $index]);
            UserWord::create([
                'user_id' => $user->id, 'word_id' => $word->id, 'word_book_id' => $book->id,
                'status' => 1, 'stage' => 1, 'wrong_count' => 1, 'review_count' => 2,
                'last_review_at' => now()->subDays(2), 'next_review_at' => now()->subDay(),
            ]);
        }
        $first = $this->actingAs($user)->getJson('/api/word/daily')
            ->assertOk()->assertJsonCount(4, 'data')->json('data');
        foreach ($first as $word) {
            $this->postJson('/api/word/mark/' . $word['id'], ['remembered' => true])->assertOk();
        }
        $this->getJson('/api/word/daily')->assertOk()->assertJsonPath('data', []);
    }

    public function test_daily_words_applies_new_word_and_due_review_limits_independently(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook(['total_words' => 45]);
        $this->createUserSetting($user, ['current_book_id' => $book->id]);
        for ($index = 1; $index <= 45; $index++) {
            $word = $this->createWord(['content' => 'quota-' . $index]);
            $book->words()->attach($word->id, ['sort_order' => $index]);
            if ($index <= 30) {
                UserWord::create([
                    'user_id' => $user->id, 'word_id' => $word->id, 'word_book_id' => $book->id,
                    'status' => 1, 'stage' => 1, 'next_review_at' => now()->subDay(),
                ]);
            }
        }
        $this->actingAs($user);
        foreach ([[4, 1], [10, 2], [5, 3]] as [$newCount, $multiplier]) {
            $this->putJson('/api/word/settings', [
                'daily_new_words' => $newCount, 'review_multiplier' => $multiplier,
            ])->assertOk();
            $words = $this->getJson('/api/word/daily')->assertOk()->json('data');
            $this->assertCount($newCount, array_filter($words, fn ($word) => ! $word['is_review_word']));
            $this->assertCount($newCount * $multiplier, array_filter($words, fn ($word) => $word['is_review_word']));
        }
    }

    public function test_forgotten_review_stays_due_until_remembered(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook();
        $word = $this->createWord(['content' => 'unfinished']);
        $book->words()->attach($word->id);
        $this->createUserSetting($user, ['current_book_id' => $book->id]);
        $record = UserWord::create([
            'user_id' => $user->id, 'word_id' => $word->id, 'word_book_id' => $book->id,
            'status' => 1, 'stage' => 4, 'wrong_count' => 0, 'next_review_at' => now()->subDay(),
        ]);
        $this->actingAs($user)->postJson('/api/word/mark/' . $word->id, ['remembered' => false])->assertOk();
        $this->assertTrue($record->fresh()->next_review_at->lte(now()));
        $this->getJson('/api/word/daily')->assertOk()->assertJsonPath('data.0.id', $word->id);
        $this->postJson('/api/word/mark/' . $word->id, ['remembered' => true])->assertOk();
        $this->assertTrue($record->fresh()->next_review_at->gt(now()));
        $this->getJson('/api/word/daily')->assertOk()->assertJsonPath('data', []);
    }

    public function test_review_words_only_include_the_selected_book_and_are_marked_as_reviews(): void
    {
        $user = User::factory()->create();
        $book = $this->createBook();
        $otherBook = $this->createBook();
        $this->createUserSetting($user, ['current_book_id' => $book->id]);
        foreach ([$book, $otherBook] as $currentBook) {
            $word = $this->createWord(['content' => 'book-' . $currentBook->id]);
            $currentBook->words()->attach($word->id);
            UserWord::create([
                'user_id' => $user->id, 'word_id' => $word->id, 'word_book_id' => $currentBook->id,
                'status' => 1, 'stage' => 1, 'next_review_at' => now()->subDay(),
            ]);
        }
        $this->actingAs($user)->getJson('/api/word/review')
            ->assertOk()->assertJsonCount(1, 'data')
            ->assertJsonPath('data.0.content', 'book-' . $book->id)
            ->assertJsonPath('data.0.is_review_word', true);
    }
}
