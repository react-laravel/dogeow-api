"""验证物品写入、上传目录隔离、图片排序和账号清理。只对独立测试服务运行。"""

import argparse
import http.client
import json
from pathlib import Path
import struct
from urllib.parse import urlsplit
from uuid import uuid4
import zlib

from account_todo import Client, PASSWORD
from thing_locations import signup


ITEMS = "/api/things/items"


def png(width=280, height=150):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    rows = (b"\0" + bytes([16, 96, 160, 255]) * width) * height
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(rows))
        + chunk(b"IEND", b"")
    )


def multipart(url, method, path, token, fields, raw_images, file_extension="png"):
    base = urlsplit(url)
    boundary = f"dogeow-{uuid4().hex}"
    body = bytearray()
    for name, value in fields.items():
        body.extend(f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"\r\n\r\n{value}\r\n'.encode())
    for index, data in enumerate(raw_images):
        body.extend(
            f'--{boundary}\r\nContent-Disposition: form-data; name="images[{index}]"; '
            f'filename="fixture-{index}.{file_extension}"\r\nContent-Type: image/{file_extension}\r\n\r\n'.encode()
        )
        body.extend(data)
        body.extend(b"\r\n")
    body.extend(f"--{boundary}--\r\n".encode())
    connection = http.client.HTTPConnection(base.hostname, base.port, timeout=10)
    try:
        connection.request(method, path, bytes(body), {
            "Accept": "application/json",
            "Authorization": f"Bearer {token}",
            "Content-Type": f"multipart/form-data; boundary={boundary}",
        })
        response = connection.getresponse()
        return response.status, json.loads(response.read())
    finally:
        connection.close()


def create_origin(root, owner_id, filename):
    directory = root / "uploads" / str(owner_id)
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / f"{filename}-origin.png"
    path.write_bytes(png())
    return f"uploads/{owner_id}/{filename}.png"


def assert_thumbnail(root, display):
    path = Path(display)
    thumb = root / path.with_stem(f"{path.stem}-thumb")
    data = thumb.read_bytes()
    assert data.startswith(b"\x89PNG")
    assert struct.unpack(">II", data[16:24]) == (200, 200)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("rust")
    parser.add_argument("storage", type=Path)
    parser.add_argument("--php")
    options = parser.parse_args()
    root = options.storage / "app/public"
    rust = Client(options.rust)
    unique = uuid4().hex[:12]
    owner = signup(rust, f"media-{unique}")
    outsider = signup(rust, f"outsider-{unique}")
    owner_id = rust.request("GET", "/api/user", 200, token=owner)["data"]["id"]
    other_id = rust.request("GET", "/api/user", 200, token=outsider)["data"]["id"]
    tag = rust.request("POST", "/api/things/tags", 201, {"name": "物品标签"}, owner)["id"]
    upload = create_origin(root, owner_id, f"{unique}-pending")
    foreign = create_origin(root, other_id, f"{unique}-foreign")
    rust.request("POST", ITEMS, 422, {"name": "他人图片", "image_paths": [foreign]}, owner)

    fields = {
        "name": f"{unique}-物品", "purchase_price": "24.75", "purchase_date": "2026-12-02",
        "is_public": "0", "tags[0]": str(tag), "image_paths[0]": upload,
    }
    status, body = multipart(options.rust, "POST", ITEMS, owner, fields, [png()])
    assert status == 201, body
    item = body["data"]
    id = item["id"]
    location = f"{ITEMS}/{id}"
    assert item["quantity"] == 1 and item["purchase_price"] == "24.75"
    assert [row["id"] for row in item["tags"]] == [tag]
    first, second = item["images"]
    assert item["primary_image"]["id"] == first["id"]
    for image in (first, second):
        assert_thumbnail(root, image["path"])
    assert (root / f"items/{id}/{unique}-pending-origin.png").exists()
    rust.request("PUT", location, 403, {"name": "越权更新"}, outsider)
    rust.request("PUT", location, 422, {"name": item["name"], "image_order": [99999999]}, owner)

    updated = rust.request("PUT", location, 200, {
        "name": item["name"], "image_order": [second["id"], first["id"]], "primary_image_id": second["id"],
    }, owner)["data"]
    assert [image["id"] for image in updated["images"]] == [second["id"], first["id"]]
    assert updated["primary_image"]["id"] == second["id"]
    kept = rust.request("PATCH", location, 200, {
        "name": item["name"], "image_ids": [second["id"]], "tag_ids": [],
    }, owner)["data"]
    assert [image["id"] for image in kept["images"]] == [second["id"]]
    assert kept["tags"] == [] and not (root / first["path"]).exists()

    saved_paths = set(root.glob("items/*/*.png"))
    good = create_origin(root, owner_id, f"{unique}-good")
    missing = f"uploads/{owner_id}/{unique}-missing.png"
    rust.request("POST", ITEMS, 422, {"name": "不完整保存", "image_paths": [good, missing]}, owner)
    assert saved_paths == set(root.glob("items/*/*.png"))
    assert (root / good.replace(".png", "-origin.png")).exists()
    rust.request("DELETE", location, 204, token=owner)
    assert not (root / second["path"]).exists()
    assert not (root / f"items/{id}/{unique}-pending-origin.png").exists()
    rust.request("GET", location, 404, token=owner)

    if options.php:
        status, uploaded = multipart(options.php, "POST", "/api/upload/images", owner, {}, [png()])
        assert status == 200, uploaded
        upload_path = uploaded[0]["path"]
        assert (root / upload_path).is_file()
        legacy = rust.request("POST", ITEMS, 201, {"name": "沿用 PHP 已上传图片", "image_paths": [upload_path]}, owner)["data"]
        read_back = Client(options.php).request("GET", ITEMS + f"/{legacy['id']}", 200, token=owner)["data"]
        assert read_back["primary_image"]["path"] == legacy["primary_image"]["path"]
        assert (root / read_back["primary_image"]["path"]).exists()
        assert not (root / upload_path).exists()

    status, body = multipart(options.rust, "POST", ITEMS, owner, {"name": "注销时清理"}, [png()])
    assert status == 201, body
    disposable = root / body["data"]["primary_image"]["path"]
    assert disposable.exists()
    rust.request("DELETE", "/api/profile", 422, {"password": "wrong"}, owner)
    assert disposable.exists()
    rust.request("DELETE", "/api/profile", 200, {"password": PASSWORD}, owner)
    assert not disposable.exists()
    rust.request("GET", "/api/user", 401, token=owner)
    assert (root / foreign.replace(".png", "-origin.png")).exists()
    print("物品写入、文件回滚、缩略图、主图顺序、跨账号隔离和账号清理通过")


if __name__ == "__main__":
    main()
