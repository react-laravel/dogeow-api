"""对照 PHP 与 Rust 的位置、分类和标签契约，使用独立的测试数据库。"""

import argparse
from concurrent.futures import ThreadPoolExecutor
from uuid import uuid4

from account_todo import Client, PASSWORD


def create(service, path, token, name, key, **fields):
    data = service.request("POST", f"/api/{path}", 201, {"name": name, **fields}, token)
    return data["data"][key]["id"]


def signup(service, prefix):
    return service.request("POST", "/api/register", 201, {
        "name": prefix, "email": f"{prefix}@example.test",
        "password": PASSWORD, "password_confirmation": PASSWORD,
    })["data"]["token"]


def taxonomy(php, rust, owner, outsider, prefix):
    parent = rust.request("POST", "/api/things/categories", 201, {"name": f"{prefix}-parent"}, owner)["data"]["id"]
    child = php.request("POST", "/api/things/categories", 201, {"name": f"{prefix}-child", "parent_id": parent}, owner)["data"]["id"]
    second = rust.request("POST", "/api/things/categories", 201, {"name": f"{prefix}-other"}, owner)["data"]["id"]
    rust.request("PUT", f"/api/things/categories/{parent}", 400, {"name": "禁止三级", "parent_id": second}, owner)
    rust.request("PUT", f"/api/things/categories/{parent}", 400, {"name": "禁止自指", "parent_id": parent}, owner)
    rust.request("POST", "/api/things/categories", 400, {"name": "必须有归属", "parent_id": parent}, outsider)
    rust.request("GET", f"/api/things/categories/{parent}", 403, token=outsider)
    rust.request("DELETE", f"/api/things/categories/{parent}", 400, token=owner)
    categories = rust.request("GET", "/api/things/categories", 200, token=owner)["data"]
    assert categories == php.request("GET", "/api/things/categories", 200, token=owner)["data"]
    assert next(category for category in categories if category["id"] == parent)["children"][0]["id"] == child
    assert (
        rust.request("GET", "/api/things/items/categories", 200, token=owner)["data"]
        == php.request("GET", "/api/things/items/categories", 200, token=owner)["data"]
    )

    tag_path = "/api/things/tags"
    label = {"name": "标签并发测试", "color": "#2255aa"}

    def contest(_):
        try:
            return rust.request("POST", tag_path, 201, label, owner)["id"]
        except AssertionError as error:
            assert error.args[0][3] == 422, error
            return None

    with ThreadPoolExecutor(max_workers=3) as pool:
        ids = [id for id in pool.map(contest, range(3)) if id is not None]
    assert len(ids) == 1
    tag = ids[0]
    rust.request("PUT", f"{tag_path}/{tag}", 200, {"name": "改名"}, owner)
    assert php.request("GET", f"{tag_path}/{tag}", 200, token=owner)["color"] == "#2255aa"
    rust.request("GET", f"{tag_path}/{tag}", 404, token=outsider)
    return parent, child, tag


def location_contract(php, rust, owner, outsider, prefix, parent, child, tag):
    area = create(rust, "areas", owner, f"{prefix}-area", "area")
    second_area = create(php, "areas", owner, f"{prefix}-area2", "area")
    third_area = create(rust, "areas", outsider, f"{prefix}-foreign", "area")
    room = create(rust, "rooms", owner, f"{prefix}-room", "room", area_id=area)
    second_room = create(php, "rooms", owner, f"{prefix}-room2", "room", area_id=second_area)
    spot = create(rust, "spots", owner, f"{prefix}-spot", "spot", room_id=room)
    rust.request("POST", "/api/rooms", 403, {"name": "别人的区域", "area_id": third_area}, owner)
    rust.request("GET", f"/api/spots/{spot}", 403, token=outsider)
    rust.request("PUT", f"/api/rooms/{room}", 403, {"area_id": third_area}, owner)
    rust.request("DELETE", f"/api/rooms/{room}", 400, token=owner)
    rust.request("DELETE", f"/api/areas/{area}", 400, token=owner)
    with ThreadPoolExecutor(max_workers=2) as pool:
        list(pool.map(lambda id: rust.request("POST", f"/api/areas/{id}/set-default", 200, {}, owner), (area, second_area)))
    areas = rust.request("GET", "/api/areas", 200, token=owner)["data"]["areas"]
    assert sum(area["is_default"] for area in areas) == 1

    item_path = "/api/things/items"
    fixture = php.request("POST", item_path, 201, {
        "name": f"{prefix}-item", "quantity": 4, "purchase_date": "2026-12-02", "purchase_price": 34.50,
        "category_id": child, "area_id": area, "room_id": room, "spot_id": spot, "tags": [tag],
    }, owner)["data"]
    id = fixture["id"]
    rust.request("GET", item_path + f"/{id}", 403, token=outsider)
    returned = rust.request("GET", item_path + f"/{id}", 200, token=owner)["data"]
    for key in ("id", "quantity", "purchase_price", "purchase_date", "user", "category", "spot", "tags"):
        assert returned[key] == fixture[key], (key, returned[key], fixture[key])
    rust.request("DELETE", f"/api/things/categories/{child}", 400, token=owner)
    rust.request("DELETE", f"/api/spots/{spot}", 400, token=owner)

    tree = rust.request("GET", "/api/locations/tree", 200, token=owner)["data"]
    assert tree == php.request("GET", "/api/locations/tree", 200, token=owner)["data"]
    assert next(node for node in tree["tree"] if node["original_id"] == area)["items_count"] == 4
    node = next(item for item in tree["spots"] if item["id"] == spot)
    assert node["items_count"] == 1
    assert (
        rust.request("GET", f"/api/rooms/{room}/spots", 200, token=owner)["data"]
        == php.request("GET", f"/api/rooms/{room}/spots", 200, token=owner)["data"]
    )
    assert (
        rust.request("GET", "/api/rooms", 200, token=owner)["data"]
        == php.request("GET", "/api/rooms", 200, token=owner)["data"]
    )

    rust.request("PATCH", f"/api/spots/{spot}", 200, {"room_id": second_room}, owner)
    moved = php.request("GET", item_path + f"/{id}", 200, token=owner)["data"]
    assert moved["area_id"] == second_area and moved["room_id"] == second_room
    rust.request("DELETE", f"/api/things/tags/{tag}", 204, token=owner)
    assert not php.request("GET", item_path + f"/{id}", 200, token=owner)["data"]["tags"]
    php.request("DELETE", item_path + f"/{id}", 204, token=owner)
    rust.request("DELETE", f"/api/spots/{spot}", 200, token=owner)
    rust.request("DELETE", f"/api/rooms/{room}", 200, token=owner)
    rust.request("DELETE", f"/api/rooms/{second_room}", 200, token=owner)
    rust.request("DELETE", f"/api/areas/{area}", 200, token=owner)
    rust.request("DELETE", f"/api/areas/{second_area}", 200, token=owner)
    rust.request("DELETE", f"/api/things/categories/{child}", 200, token=owner)
    rust.request("DELETE", f"/api/things/categories/{parent}", 200, token=owner)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("php")
    parser.add_argument("rust")
    args = parser.parse_args()
    php, rust = Client(args.php), Client(args.rust)
    prefix = f"thing-{uuid4().hex[:12]}"
    owner, outsider = signup(php, prefix), signup(rust, f"{prefix}-other")
    parent, child, tag = taxonomy(php, rust, owner, outsider, prefix)
    location_contract(php, rust, owner, outsider, prefix, parent, child, tag)
    print("区域、房间和位置、分类层级、标签并发、物品详情及访问隔离通过")


if __name__ == "__main__":
    main()
