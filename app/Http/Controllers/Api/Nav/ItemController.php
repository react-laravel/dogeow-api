<?php

namespace App\Http\Controllers\Api\Nav;

use App\Http\Controllers\Controller;
use App\Http\Requests\Nav\ItemRequest;
use App\Http\Requests\Nav\ReorderItemsRequest;
use App\Models\Nav\Item;
use Illuminate\Http\JsonResponse;
use Illuminate\Http\Request;
use Illuminate\Support\Facades\DB;

class ItemController extends Controller
{
    /**
     * 获取所有导航项
     */
    public function index(Request $request): JsonResponse
    {
        $query = Item::with('category');

        // 按分类筛选
        if ($request->has('category_id')) {
            $query->where('nav_category_id', $request->category_id);
        }

        // show_all 仅管理员可见隐藏项；公开请求一律只返回可见项
        // 公开路由未挂 auth:sanctum 中间件，需显式通过 sanctum guard 解析 Bearer token
        $canShowAll = $request->boolean('show_all')
            && $request->user('sanctum')?->isAdmin();

        if (! $canShowAll) {
            $query->where('is_visible', true);
        }

        $items = $query->orderBy('sort_order')->get();

        return response()->json($items);
    }

    /**
     * 创建导航项
     */
    public function store(ItemRequest $request): JsonResponse
    {
        $item = Item::create($request->validated());

        return response()->json([
            'message' => '导航项创建成功',
            'item' => $item,
        ], 201);
    }

    /**
     * 显示指定导航项
     */
    public function show(Item $item): JsonResponse
    {
        $item->load('category');

        return response()->json($item);
    }

    /**
     * 更新指定导航项
     */
    public function update(ItemRequest $request, Item $item): JsonResponse
    {
        $item->update($request->validated());

        return response()->json([
            'message' => '导航项更新成功',
            'item' => $item,
        ]);
    }

    /**
     * 删除指定导航项
     */
    public function destroy(Item $item): JsonResponse
    {
        $item->delete();

        return response()->json([
            'message' => '导航项删除成功',
        ]);
    }

    /**
     * 按给定顺序批量更新同一分类下导航项的 sort_order
     */
    public function reorder(ReorderItemsRequest $request): JsonResponse
    {
        $categoryId = (int) $request->validated('nav_category_id');
        $itemIds = array_map('intval', $request->validated('item_ids'));

        $items = Item::query()
            ->where('nav_category_id', $categoryId)
            ->whereIn('id', $itemIds)
            ->get()
            ->keyBy('id');

        if ($items->count() !== count($itemIds)) {
            return response()->json([
                'message' => '导航项不属于该分类',
            ], 422);
        }

        DB::transaction(function () use ($items, $itemIds): void {
            foreach ($itemIds as $position => $id) {
                $item = $items->get($id);
                if ($item->sort_order !== $position) {
                    $item->update(['sort_order' => $position]);
                }
            }
        });

        return response()->json([
            'message' => '排序已更新',
        ]);
    }

    /**
     * 记录点击
     */
    public function recordClick(Item $item): JsonResponse
    {
        $item->incrementClicks();

        return response()->json([
            'message' => '点击记录成功',
            'clicks' => $item->clicks,
        ]);
    }
}
