<?php

namespace App\Http\Requests\Nav;

use Illuminate\Contracts\Validation\ValidationRule;
use Illuminate\Foundation\Http\FormRequest;

/**
 * 导航项拖拽排序请求：同一分类下按给定顺序重写 sort_order
 */
class ReorderItemsRequest extends FormRequest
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
        return [
            'nav_category_id' => ['required', 'integer', 'exists:nav_categories,id'],
            'item_ids' => ['required', 'array', 'list', 'min:1'],
            'item_ids.*' => ['required', 'integer', 'distinct'],
        ];
    }

    /**
     * @return array<string, string>
     */
    public function attributes(): array
    {
        return [
            'nav_category_id' => '分类 ID',
            'item_ids' => '导航项顺序',
        ];
    }
}
