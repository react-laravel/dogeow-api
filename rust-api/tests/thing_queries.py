"""比较物品分页、搜索历史与关联，使用独立测试库。"""

import argparse
from concurrent.futures import ThreadPoolExecutor
from time import sleep
from urllib.parse import urlencode
from uuid import uuid4

from account_todo import Client
from thing_locations import signup


ITEMS = "/api/things/items"
SEARCH = "/api/things/search"


def endpoint(path, **params):
    return path + "?" + urlencode(params)


def create(php, owner, name, **settings):
    return php.request("POST", ITEMS, 201, {"name": name, **settings}, owner)["data"]["id"]


def lists(php, rust, owner, prefix, private, public, category, tag):
    queries = [
        {"filter[name]": prefix, "page[size]": 1, "page[number]": 2},
        {"filter[name]": prefix, "filter[category_id]": category},
        {"filter[name]": prefix, "filter[tags]": tag},
        {"filter[name]": prefix, "filter[own]": "true"},
        {"filter[name]": prefix, "filter[price_from]": 15, "filter[price_to]": 27},
        {"filter[name]": prefix, "filter[purchase_date_from]": "2026-11-20"},
        {"filter[name]": prefix, "filter[status]": "all", "filter[description]": "shared"},
    ]
    for query in queries:
        path = endpoint(ITEMS, **query)
        old = php.request("GET", path, 200, token=owner)
        new = rust.request("GET", path, 200, token=owner)
        for key in ("current_page", "per_page", "last_page", "total", "from", "to"):
            assert old[key] == new[key], (query, key, old[key], new[key])
        assert sorted(old["data"], key=lambda item: item["id"]) == sorted(new["data"], key=lambda item: item["id"])
    large = rust.request("GET", endpoint(ITEMS, **{"filter[name]": prefix}), 200, token=owner)
    assert {item["id"] for item in large["data"]} == {private, public}
    assert large["total"] == 2


def search_history(php, rust, owner, outsider, prefix, private, public):
    assert rust.request("GET", SEARCH, 200, token=owner) == {"search_term": "", "count": 0, "results": []}
    old = php.request("GET", endpoint(SEARCH, q=prefix, limit=10), 200, token=owner)
    new = rust.request("GET", endpoint(SEARCH, q=prefix, limit=10), 200, token=owner)
    assert {item["id"] for item in new["results"]} == {private, public}
    assert sorted(old["results"], key=lambda item: item["id"]) == sorted(new["results"], key=lambda item: item["id"])
    suggestion = endpoint(SEARCH + "/suggestions", q=prefix)
    assert php.request("GET", suggestion, 200, token=owner) == rust.request("GET", suggestion, 200, token=owner) == [prefix]
    assert rust.request("GET", suggestion, 200, token=outsider) == []
    route = SEARCH + "/history"
    history = rust.request("GET", route, 200, token=owner)["history"]
    assert history == php.request("GET", route, 200, token=owner)["history"]
    assert history[0]["search_count"] == 2
    rust.request("DELETE", route, 200, token=owner)
    assert php.request("GET", route, 200, token=owner)["history"] == []


def relations(php, rust, owner, outsider, private, public, hidden):
    path = f"{ITEMS}/{private}/relations"
    linked = {"related_item_id": public, "relation_type": "related", "description": "描述"}
    rust.request("POST", path, 400, {"related_item_id": private, "relation_type": "related"}, owner)
    rust.request("POST", path, 403, {"related_item_id": hidden, "relation_type": "related"}, owner)
    rust.request("POST", path, 422, {"related_item_id": 900000000, "relation_type": "related"}, owner)
    def add_once(_):
        try:
            rust.request("POST", path, 201, linked, owner)
            return True
        except AssertionError as error:
            assert error.args[0][3] == 400, error
            return False

    with ThreadPoolExecutor(max_workers=3) as pool:
        assert sum(pool.map(add_once, range(3))) == 1
    rust.request("POST", path, 400, linked, owner)
    result = rust.request("POST", path + "/batch", 200, {"relations": [
        linked, {**linked, "relation_type": "bundle"}, {"related_item_id": hidden, "relation_type": "bundle"},
    ]}, owner)["data"]
    assert result["success_count"] == 1 and len(result["errors"]) == 2
    assert {row["pivot"]["relation_type"] for row in result["relations"]} == {"related", "bundle"}
    assert all(row["user"]["name"] and "images" in row and "tags" in row for row in result["relations"])
    visible = php.request("GET", path, 200, token=owner)["data"]
    assert {row["pivot"]["relation_type"] for row in visible["related_items"]} == {"related", "bundle"}
    assert not rust.request("GET", f"{ITEMS}/{public}/relations", 200, token=outsider)["data"]["relating_items"]

    php.request("PUT", f"{ITEMS}/{public}", 200, {"name": "已经转为私有", "is_public": False}, outsider)
    assert not rust.request("GET", path, 200, token=owner)["data"]["related_items"]
    result = rust.request("DELETE", path + f"/{public}", 200, token=owner)["data"]
    assert result["relations"] == []
    assert php.request("GET", path, 200, token=owner)["data"]["related_items"] == []

    for target in (public, hidden):
        php.request("PUT", f"{ITEMS}/{target}", 200, {"name": "可公开关联", "is_public": True}, outsider)

    def reversed_batch(targets):
        return rust.request("POST", path + "/batch", 200, {"relations": [
            {"related_item_id": target, "relation_type": "accessory"} for target in targets
        ]}, owner)["data"]

    with ThreadPoolExecutor(max_workers=2) as pool:
        assert sum(data["success_count"] for data in pool.map(reversed_batch, [(public, hidden), (hidden, public)])) == 2
    for target in (public, hidden):
        rust.request("DELETE", path + f"/{target}", 200, token=owner)


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("php")
    args.add_argument("rust")
    urls = args.parse_args()
    php, rust = Client(urls.php), Client(urls.rust)
    prefix = f"inventory-{uuid4().hex[:14]}"
    owner = signup(php, f"{prefix}-owner")
    outsider = signup(php, f"{prefix}-outsider")
    root = rust.request("POST", "/api/things/categories", 201, {"name": "Parent"}, owner)["data"]["id"]
    leaf = rust.request("POST", "/api/things/categories", 201, {"name": "Child", "parent_id": root}, owner)["data"]["id"]
    tag = rust.request("POST", "/api/things/tags", 201, {"name": prefix}, owner)["id"]
    private = create(php, owner, f"{prefix}-private", purchase_price=20.5, category_id=leaf, tags=[tag],
                     purchase_date="2026-12-01", description="shared")
    # PHP 对相同秒级创建时间没有次排序键，这里单独比较确定的分页结果。
    sleep(1.05)
    public = create(php, outsider, f"{prefix}-public", purchase_price=35, purchase_date="2026-11-01", is_public=True)
    hidden = create(php, outsider, f"{prefix}-hidden")
    rust.request("GET", ITEMS, 401)
    lists(php, rust, owner, prefix, private, public, root, tag)
    search_history(php, rust, owner, outsider, prefix, private, public)
    relations(php, rust, owner, outsider, private, public, hidden)
    print("物品分页、筛选、搜索历史、关联跨账号隔离和并发安全的去重通过")


if __name__ == "__main__":
    main()
