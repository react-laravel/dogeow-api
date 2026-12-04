"""用独立 PostgreSQL 和共享测试盘验证 PHP 与 Rust 的网盘契约。"""

import argparse
import http.client
import json
from pathlib import Path
from urllib.parse import urlencode, urlsplit
from uuid import uuid4

from account_todo import Client
from thing_locations import signup


FILES = "/api/cloud/files"
FOLDERS = "/api/cloud/folders"
MOVE = f"{FILES}/move"


def binary(service, path, expected, *, method="GET", token=None, body=None, headers=None):
    headers = {"Accept": "application/json", **(headers or {})}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    target = urlsplit(path)
    if target.netloc:
        headers["Host"] = target.netloc  # 保留签名时使用的 Host，连接目的端口由 service 指定。
    connection = http.client.HTTPConnection(service.url.hostname, service.url.port, timeout=15)
    try:
        connection.request(method, target.path + (f"?{target.query}" if target.query else ""), body, headers)
        response = connection.getresponse()
        data = response.read()
        assert response.status == expected, (method, target.path, response.status, data[:250])
        return dict((key.lower(), value) for key, value in response.getheaders()), data
    finally:
        connection.close()


def upload(service, token, parent, name, content, mime="text/plain"):
    boundary = "fixture-" + uuid4().hex
    fields = [
        f'--{boundary}\r\nContent-Disposition: form-data; name="parent_id"\r\n\r\n{parent}\r\n',
        f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="{name}"\r\n'
        f'Content-Type: {mime}\r\n\r\n',
    ]
    body = "".join(fields).encode() + content + f"\r\n--{boundary}--\r\n".encode()
    _, result = binary(service, FILES, 201, method="POST", token=token, body=body, headers={
        "Content-Type": f"multipart/form-data; boundary={boundary}",
    })
    return json.loads(result)


def check_cloud(php, rust, storage):
    prefix = "cloud-" + uuid4().hex[:10]
    owner = signup(rust, prefix)
    outsider = signup(rust, prefix + "-other")
    root = rust.request("POST", FOLDERS, 201, {"name": "根目录"}, owner)
    assert root["type"] == "folder"
    child = php.request("POST", FOLDERS, 201, {"name": "子目录", "parent_id": root["id"]}, owner)
    third = rust.request("POST", FOLDERS, 201, {"name": "目录三", "parent_id": child["id"]}, owner)
    foreign = rust.request("POST", FOLDERS, 201, {"name": "其他用户目录"}, outsider)
    payload = "私有网盘文件\n".encode()
    report = upload(rust, owner, child["id"], "说明.txt", payload)
    report_path = f"{FILES}/{report['id']}"
    assert report["name"] == "说明" and report["type"] == "document"

    # 在两个 HTTP 进程之间交叉读取签名链接。
    _, data = binary(php, report["path"], 200)
    assert data == payload
    previous = php.request("GET", report_path, 200, token=owner)
    headers, data = binary(rust, previous["path"], 200)
    assert data == payload and headers["content-disposition"].startswith("attachment")
    rust.request("GET", f"{report_path}/raw", 403)
    rust.request("GET", f"{report_path}/raw?expires=1&signature={'0' * 64}", 403)
    rust.request("GET", f"{report_path}/download", 404, token=outsider)
    php.request("GET", f"{report_path}/download", 404, token=outsider)
    assert rust.request("GET", f"{report_path}/preview", 200, token=owner) == {
        "type": "text", "content": payload.decode(),
    }
    headers, data = binary(rust, f"{report_path}/download", 206, token=owner, headers={"Range": "bytes=0-2"})
    assert data == payload[:3] and headers["content-range"] == f"bytes 0-2/{len(payload)}"

    # 旧公开盘文件和现有浏览器内联预览仍可读取。
    [private] = (storage / "app/cloud/cloud" / str(root["user_id"])).rglob("*.txt")
    public = storage / "app/public" / private.relative_to(storage / "app/cloud")
    public.parent.mkdir(parents=True, exist_ok=True)
    private.rename(public)
    assert binary(rust, report["path"], 200)[1] == payload
    image = upload(rust, owner, child["id"], "photo.png", b"fixture", "application/octet-stream")
    headers, _ = binary(rust, image["path"], 200)
    assert headers["content-type"] == "image/png" and headers["content-disposition"].startswith("inline")
    assert headers["x-content-type-options"] == "nosniff"
    big = upload(rust, owner, child["id"], "big.txt", b"a" * (512 * 1024 + 1))
    assert rust.request("GET", f"{FILES}/{big['id']}/preview", 200, token=owner)["type"] == "document"

    root_query = f"{FILES}?parent_id="
    assert [entry["id"] for entry in rust.request("GET", root_query, 200, token=owner)] == [root["id"]]
    search = urlencode({"search": "说明", "scope": "all", "type": "document"})
    assert [entry["id"] for entry in rust.request("GET", f"{FILES}?{search}", 200, token=owner)] == [report["id"]]
    rust.request("POST", MOVE, 400, {"file_ids": [root["id"]], "target_folder_id": third["id"]}, owner)
    rust.request("POST", MOVE, 422, {"file_ids": [report["id"], foreign["id"]], "target_folder_id": None}, owner)
    assert rust.request("GET", report_path, 200, token=owner)["parent_id"] == child["id"]
    rust.request("POST", MOVE, 404, {"file_ids": [report["id"]], "target_folder_id": foreign["id"]}, owner)
    rust.request("POST", MOVE, 200, {"file_ids": [report["id"]], "target_folder_id": None}, owner)
    changed = rust.request("PATCH", report_path, 200, {"name": "修改", "description": "保留"}, owner)
    assert changed["name"] == "修改" and changed["parent_id"] is None
    changed = rust.request("PUT", report_path, 200, {"name": "修改二"}, owner)
    assert changed["description"] == "保留"

    tree = "/api/cloud/tree"
    assert php.request("GET", tree, 200, token=owner) == rust.request("GET", tree, 200, token=owner)
    statistics = "/api/cloud/statistics"
    php_stats, rust_stats = (service.request("GET", statistics, 200, token=owner) for service in (php, rust))
    for stats in (php_stats, rust_stats):
        stats["files_by_type"].sort(key=lambda row: row["file_type"])
    assert php_stats == rust_stats and rust_stats["file_count"] == 3

    rust.request("DELETE", f"{FILES}/{root['id']}", 204, token=owner)
    php.request("GET", f"{FILES}/{image['id']}", 404, token=owner)
    assert rust.request("GET", statistics, 200, token=owner)["folder_count"] == 0
    rust.request("DELETE", report_path, 204, token=owner)
    assert not public.exists()
    rust.request("GET", f"{FILES}/{foreign['id']}", 200, token=outsider)


def check_audio(rust, storage):
    music = storage / "musics" / "fixture.mp3"
    music.parent.mkdir(exist_ok=True)
    music.write_bytes(b"0123456789")
    path = "/api/musics/fixture.mp3"
    headers, data = binary(rust, path, 206, headers={"Range": "bytes=2-4"})
    assert data == b"234" and headers["content-range"] == "bytes 2-4/10"
    assert headers["content-type"] == "audio/mpeg"
    assert headers["cache-control"] == "public, max-age=3600"
    assert binary(rust, path, 206, headers={"Range": "bytes=-2"})[1] == b"012"
    assert binary(rust, path, 206, headers={"Range": "bytes=11-12"})[1] == b"9"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("php")
    parser.add_argument("rust")
    parser.add_argument("storage", type=Path)
    args = parser.parse_args()
    php, rust = Client(args.php), Client(args.rust)
    check_cloud(php, rust, args.storage)
    check_audio(rust, args.storage)
    print("网盘双向签名、用户隔离、原子移动、历史文件、预览上限、目录统计和音频 Range 通过")


if __name__ == "__main__":
    main()
