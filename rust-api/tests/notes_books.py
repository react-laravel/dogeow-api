"""检查独立测试库上 PHP 与 Rust 的笔记、书签接口契约。"""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from urllib.parse import quote
from uuid import uuid4

from account_todo import Client, PASSWORD


NOTES = "/api/notes"
TAGS = f"{NOTES}/tags"
CATEGORIES = f"{NOTES}/categories"
LINKS = f"{NOTES}/links"


def token(client, prefix):
    return client.request("POST", "/api/register", 201, {
        "name": prefix,
        "email": f"{prefix}@example.test",
        "password": PASSWORD,
        "password_confirmation": PASSWORD,
    })["data"]["token"]


def note_contract(php, rust, owner, outsider, admin, prefix):
    category = php.request("POST", CATEGORIES, 201, {"name": f"{prefix}-category"}, owner)
    cid = category["id"]
    tag = rust.request("POST", TAGS, 201, {"name": "手工标签", "color": "#102030"}, owner)
    tid = tag["id"]
    rust.request("PUT", f"{TAGS}/{tid}", 200, {"name": "手工标签"}, owner)
    assert php.request("GET", f"{TAGS}/{tid}", 200, token=owner)["color"] == "#102030"
    rust.request("PUT", f"{TAGS}/{tid}", 422, {"name": "手工标签", "color": "bad"}, owner)
    rust.request("GET", f"{TAGS}/{tid}", 404, token=outsider)

    text = "正文" * 140
    content = json.dumps({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": text}]}
    ]})
    slug = f"{prefix}-private"
    created = rust.request("POST", NOTES, 201, {
        "title": "私有笔记",
        "content": content,
        "note_category_id": cid,
        "slug": slug,
        "tags": [" 手工标签 ", "自动标签", "手工标签"],
    }, owner)["data"]
    note_id = created["id"]
    note_path = f"{NOTES}/{note_id}"
    assert created["content_markdown"] == text
    before = php.request("GET", note_path, 200, token=owner)["data"]
    assert before["content"] == content and before["category"]["id"] == cid
    assert {row["name"] for row in before["tags"]} == {"手工标签", "自动标签"}
    assert all(row["pivot"]["note_id"] == note_id for row in before["tags"])
    note_list = rust.request("GET", NOTES, 200, token=owner)["data"]
    assert note_list[0]["content_markdown"] == text[:240] and "content" not in note_list[0]

    rust.request("GET", f"{NOTES}/article/{slug}", 404)
    rust.request("GET", note_path, 404, token=outsider)
    rust.request("GET", note_path, 404, token=admin)
    rust.request("PATCH", note_path, 422, {"note_category_id": 999999}, owner)
    rust.request("PATCH", note_path, 403, {"is_wiki": True}, owner)
    changed = rust.request("PATCH", note_path, 200, {"title": "私有笔记新名称", "content": ""}, owner)["data"]
    assert changed["content"] == "" and changed["content_markdown"] == ""
    assert changed["note_category_id"] == cid and len(changed["tags"]) == 2
    assert rust.request("GET", f"{CATEGORIES}/{cid}", 200, token=owner)["notes"][0]["id"] == note_id

    second = rust.request("POST", NOTES, 201, {"title": "链接节点"}, owner)["data"]["id"]
    form = {"source_id": note_id, "target_id": second, "type": "related"}
    link = rust.request("POST", LINKS, 201, form, owner)["data"]["link"]
    assert link["source"] == note_id and link["target"] == second and link["type"] == "related"
    rust.request("POST", LINKS, 422, form, owner)
    rust.request("POST", LINKS, 403, form, outsider)
    edge_path = f"{LINKS}/{link['id']}"
    rust.request("DELETE", edge_path, 403, token=outsider)
    graph = rust.request("GET", f"{NOTES}?view=graph", 200, token=owner)["data"]
    assert link in graph["links"]
    private_graph = rust.request("GET", f"{NOTES}/graph", 200, token=outsider)["data"]
    assert note_id not in {node["id"] for node in private_graph["nodes"]}
    assert link not in private_graph["links"]

    title = f"{prefix} 中文 Wiki"
    with ThreadPoolExecutor(max_workers=2) as pool:
        wiki = list(pool.map(lambda _: rust.request("POST", NOTES, 201, {
            "title": title, "is_wiki": True, "content": "Wiki 正文",
        }, admin)["data"], range(2)))
    assert {row["slug"] for row in wiki} == {f"{prefix}-中文-wiki", f"{prefix}-中文-wiki-1"}
    first = wiki[0]
    article = php.request("GET", f"{NOTES}/article/{quote(first['slug'])}", 200)["data"]
    assert article["content"] == "Wiki 正文" and article["html"] == article["content"]
    public = rust.request("GET", f"{NOTES}/wiki/articles", 200)["data"]["articles"]
    assert first["slug"] in {row["slug"] for row in public}
    assert slug not in {row["slug"] for row in public}
    rust.request("GET", f"{NOTES}/{first['id']}", 200, token=outsider)
    rust.request("PUT", f"{NOTES}/{first['id']}", 403, {"title": "越权更新"}, outsider)
    for row in wiki:
        rust.request("DELETE", f"{NOTES}/{row['id']}", 204, token=admin)
    rust.request("GET", f"{NOTES}/article/{quote(first['slug'])}", 404)

    rust.request("DELETE", edge_path, 200, token=owner)
    rust.request("DELETE", f"{TAGS}/{tid}", 204, token=owner)
    rust.request("DELETE", f"{CATEGORIES}/{cid}", 204, token=owner)
    detached = php.request("GET", note_path, 200, token=owner)["data"]
    assert detached["note_category_id"] is None and detached["category"] is None
    assert [tag["name"] for tag in detached["tags"]] == ["自动标签"]
    rust.request("PATCH", note_path, 200, {"tags": []}, owner)
    assert rust.request("GET", note_path, 200, token=owner)["data"]["tags"] == []
    for id in (note_id, second):
        rust.request("DELETE", f"{NOTES}/{id}", 204, token=owner)
        php.request("GET", f"{NOTES}/{id}", 404, token=owner)


def book_contract(php, rust, owner, outsider, prefix):
    path = f"/api/books/{prefix}/marks"
    mark = {
        "id": f"{prefix}-mark", "kind": "position", "chapterId": "part-2",
        "chapterTitle": "第 2 章", "scrollTop": 24.25, "pairIndex": 7,
        "excerpt": "摘录", "note": "备注", "createdAt": 1810000000000,
    }
    saved = php.request("POST", path, 201, mark, owner)["mark"]
    assert rust.request("GET", path, 200, token=owner) == [saved]
    replay = rust.request("POST", path, 200, {**mark, "id": f"{prefix}-retry"}, owner)
    assert replay == {"mark": saved, "created": False}
    assert rust.request("GET", path, 200, token=outsider) == []
    rust.request("DELETE", f"{path}/{mark['id']}", 204, token=outsider)
    assert php.request("GET", path, 200, token=owner) == [saved]

    new_mark = {**mark, "id": f"{prefix}-collection", "kind": "collection", "createdAt": mark["createdAt"] + 1}
    created = rust.request("POST", path, 201, new_mark, owner)["mark"]
    assert php.request("GET", path, 200, token=owner) == [created, saved]
    for row in (created, saved):
        rust.request("DELETE", f"{path}/{row['id']}", 204, token=owner)
    assert php.request("GET", path, 200, token=owner) == []


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("php")
    parser.add_argument("rust")
    args = parser.parse_args()
    admin = os.environ["NOTES_TEST_ADMIN_TOKEN"]
    prefix = f"notes-{uuid4().hex[:12]}"
    php, rust = Client(args.php), Client(args.rust)
    owner, outsider = token(php, prefix), token(rust, f"{prefix}-other")
    note_contract(php, rust, owner, outsider, admin, prefix)
    book_contract(php, rust, owner, outsider, prefix)
    print("笔记权限、标签与分类、图谱、Wiki 并发 slug、软删除和书签去重通过")


if __name__ == "__main__":
    main()
