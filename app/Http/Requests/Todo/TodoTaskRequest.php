<?php

namespace App\Http\Requests\Todo;

use Illuminate\Contracts\Validation\ValidationRule;
use Illuminate\Foundation\Http\FormRequest;

class TodoTaskRequest extends FormRequest
{
    public function authorize(): bool
    {
        return true;
    }

    /**
     * @return array<string, ValidationRule|array<mixed>|string>
     */
    public function rules(): array
    {
        $rules = [
            'title' => 'sometimes|required|string|max:1000',
            'is_completed' => 'sometimes|boolean',
            'position' => 'sometimes|integer|min:0',
            'due_date' => 'sometimes|nullable|date_format:Y-m-d',
            'priority' => 'sometimes|integer|in:0,1,2,3',
        ];

        return $rules;
    }

    /**
     * @return array<string, string>
     */
    public function attributes(): array
    {
        return [
            'title' => '任务标题',
            'is_completed' => '完成状态',
            'position' => '排序',
            'due_date' => '截止日期',
            'priority' => '优先级',
        ];
    }
}
