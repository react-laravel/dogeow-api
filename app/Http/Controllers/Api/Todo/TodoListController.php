<?php

namespace App\Http\Controllers\Api\Todo;

use App\Http\Controllers\Controller;
use App\Http\Requests\Todo\ReorderTodoTasksRequest;
use App\Http\Requests\Todo\StoreTodoTaskRequest;
use App\Http\Requests\Todo\TodoListRequest;
use App\Http\Requests\Todo\TodoTaskRequest;
use App\Models\Todo\TodoList;
use Closure;
use Illuminate\Http\JsonResponse;
use Illuminate\Support\Facades\DB;
use Illuminate\Validation\ValidationException;

class TodoListController extends Controller
{
    /**
     * 当前用户的所有待办列表(含任务，按 position 排序)
     */
    public function index(): JsonResponse
    {
        $lists = TodoList::with('tasks')
            ->where('user_id', $this->getCurrentUserId())
            ->orderBy('position')
            ->orderBy('id')
            ->get();

        return response()->json($lists);
    }

    /**
     * 单个待办列表(含任务)
     */
    public function show(string $id): JsonResponse
    {
        $list = $this->findUserList($id);
        $list->load('tasks');

        return response()->json($list);
    }

    /**
     * 创建待办列表
     */
    public function store(TodoListRequest $request): JsonResponse
    {
        $userId = $this->getCurrentUserId();
        $maxPosition = TodoList::where('user_id', $userId)->max('position') ?? -1;

        $list = TodoList::create([
            'user_id' => $userId,
            'name' => $request->validated('name'),
            'description' => $request->validated('description'),
            'position' => $maxPosition + 1,
        ]);

        return response()->json($list, 201);
    }

    /**
     * 更新待办列表
     */
    public function update(TodoListRequest $request, string $id): JsonResponse
    {
        $list = $this->findUserList($id);
        $list->update($request->validated());

        return response()->json($list);
    }

    /**
     * 删除待办列表(及其任务)
     */
    public function destroy(string $id): JsonResponse
    {
        return $this->withLockedList($id, function (TodoList $list) {
            $list->tasks()->reorder()->delete();
            $list->delete();

            return response()->json([], 204);
        });
    }

    /**
     * 在列表中创建任务(可带截止日期与优先级)
     */
    public function storeTask(StoreTodoTaskRequest $request, string $id): JsonResponse
    {
        $data = $request->validated();

        return $this->withLockedList($id, function (TodoList $list) use ($data) {
            $maxPosition = $list->tasks()->reorder()->max('position') ?? -1;

            $task = $list->tasks()->create([
                'title' => $data['title'],
                'is_completed' => false,
                'due_date' => $data['due_date'] ?? null,
                'priority' => $data['priority'] ?? 0,
                'position' => $maxPosition + 1,
            ]);

            return response()->json($task->refresh(), 201);
        });
    }

    /**
     * 更新任务(标题、完成状态、截止日期、优先级、排序)
     */
    public function updateTask(TodoTaskRequest $request, string $listId, string $taskId): JsonResponse
    {
        return $this->withLockedList($listId, function (TodoList $list) use ($request, $taskId) {
            $task = $list->tasks()->findOrFail($taskId);
            $task->update($request->validated());

            return response()->json($task);
        });
    }

    /**
     * 删除任务
     */
    public function destroyTask(string $listId, string $taskId): JsonResponse
    {
        return $this->withLockedList($listId, function (TodoList $list) use ($taskId) {
            $list->tasks()->findOrFail($taskId)->delete();

            return response()->json([], 204);
        });
    }

    /**
     * 批量重排任务顺序(传 task_ids 顺序即新 position 0,1,2...)
     */
    public function reorderTasks(ReorderTodoTasksRequest $request, string $listId): JsonResponse
    {
        $taskIds = $request->validated('task_ids');

        return $this->withLockedList($listId, function (TodoList $list) use ($taskIds) {
            $tasks = $list->tasks->keyBy('id');
            $errors = [];

            if (count($taskIds) !== $tasks->count()) {
                $errors['task_ids'] = '任务重排时必须提交该列表中的全部任务 ID。';
            }

            foreach ($taskIds as $position => $taskId) {
                if (! $tasks->has((int) $taskId)) {
                    $errors["task_ids.{$position}"] = '所选任务不在此列表中。';
                }
            }

            if ($errors !== []) {
                throw ValidationException::withMessages($errors);
            }

            foreach ($taskIds as $position => $taskId) {
                $tasks[(int) $taskId]->update(['position' => $position]);
            }

            return response()->json($list->load('tasks'));
        });
    }

    private function withLockedList(string $id, Closure $callback): JsonResponse
    {
        return DB::transaction(function () use ($id, $callback) {
            // 同一列表的任务变更共享一把行锁，避免重排期间增删任务。
            $list = TodoList::where('user_id', $this->getCurrentUserId())
                ->lockForUpdate()
                ->findOrFail($id);

            return $callback($list);
        });
    }

    private function findUserList(string $id): TodoList
    {
        return TodoList::where('user_id', $this->getCurrentUserId())->findOrFail($id);
    }
}
