"""验证批量上传、Redis worker、HEIC 与去背景结果回写。只对独立测试服务运行。"""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import struct
from threading import Event, Thread
import time
from urllib.parse import urlencode, urlsplit
from uuid import uuid4

from account_todo import Client
from thing_locations import signup
from thing_writes import multipart, png


BATCH = "/api/upload/images"
STATUS = f"{BATCH}/rmbg-status"
ITEMS = "/api/things/items"


def wait_for(action, description, seconds=15):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = action()
        if value:
            return value
        time.sleep(0.1)
    raise AssertionError(f"等待超时：{description}")


def mock_cutout(port, expected_url):
    invoked, release = Event(), Event()
    rendered = png(128, 64)

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            image_url = urlsplit(payload.get("image_url", ""))
            valid = (self.path == "/remove-bg" and payload.get("bg") == "transparent"
                     and f"{image_url.scheme}://{image_url.netloc}" == expected_url
                     and image_url.path.startswith("/storage/uploads/") and "-origin." in image_url.path)
            if not valid:
                self.send_response(400)
                self.end_headers()
                return
            invoked.set()
            release.wait(15)
            self.send_response(200)
            self.send_header("Content-Type", "image/png")
            self.end_headers()
            self.wfile.write(rendered)

        def log_message(self, *_):
            return

    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    Thread(target=server.serve_forever, daemon=True).start()
    return server, invoked, release, rendered


def dimensions(data):
    assert data[:8] == b"\x89PNG\r\n\x1a\n"
    return struct.unpack(">II", data[16:24])


def upload(url, token, data, extension="png", remove=False):
    status, response = multipart(
        url, "POST", BATCH, token, {"remove_bg": "1" if remove else "0"}, [data],
        file_extension=extension,
    )
    assert status == 200, response
    assert len(response) == 1 and response[0]["processing"] is True
    return response[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("rust")
    parser.add_argument("storage", type=Path)
    parser.add_argument("heic", type=Path)
    parser.add_argument("--mock-port", type=int, default=8832)
    options = parser.parse_args()
    rust = Client(options.rust)
    root = options.storage / "app/public"
    fixture = "uploads-" + uuid4().hex[:9]
    owner = signup(rust, fixture)
    outsider = signup(rust, fixture + "-other")
    server, invoked, release, rendered = mock_cutout(options.mock_port, options.rust)
    try:
        png_upload = upload(options.rust, owner, png(900, 450))
        display = root / png_upload["path"]
        thumb = display.with_stem(display.stem + "-thumb")
        wait_for(lambda: display.exists() and thumb.exists(), "PNG 压缩与缩略图")
        assert dimensions(display.read_bytes()) == (800, 400)
        assert dimensions(thumb.read_bytes()) == (200, 100)

        heic = upload(options.rust, owner, options.heic.read_bytes(), "heic")
        assert heic["origin_path"].endswith("-origin.heic") and heic["path"].endswith(".jpg")
        jpeg = root / heic["path"]
        jpeg_thumb = jpeg.with_stem(jpeg.stem + "-thumb")
        wait_for(lambda: jpeg.exists() and jpeg_thumb.exists(), "HEIC 转换")
        assert jpeg.read_bytes().startswith(b"\xff\xd8\xff")
        assert jpeg_thumb.read_bytes().startswith(b"\xff\xd8\xff")

        queued = upload(options.rust, owner, png(), remove=True)
        assert queued["rmbg_status"] == "pending"
        lookup = f"{STATUS}?{urlencode({'path': queued['path']})}"
        assert invoked.wait(15), "worker 没有调用去背景服务"
        rust.request("GET", lookup, 403, token=outsider)
        assert rust.request("GET", lookup, 200, token=owner)["status"] == "processing"
        item = rust.request("POST", ITEMS, 201, {
            "name": "上传过程中保存", "image_paths": [queued["path"]],
        }, owner)["data"]
        before = item["primary_image"]
        assert before["rmbg_status"] == "processing"
        release.set()

        def completed():
            state = rust.request("GET", lookup, 200, token=owner)
            assert state["status"] != "failed", state
            return state if state["status"] == "done" else None

        state = wait_for(completed, "去背景结果回写")
        latest = rust.request("GET", f"{ITEMS}/{item['id']}", 200, token=owner)["data"]["primary_image"]
        assert latest["id"] == before["id"] and latest["path"] == state["path"]
        assert (root / latest["path"]).read_bytes() == rendered
        assert (root / state["origin_path"]).is_file()
        assert not (root / before["path"]).exists()

        direct = upload(options.rust, owner, png(), remove=True)
        direct_lookup = f"{STATUS}?{urlencode({'path': direct['path']})}"
        done = wait_for(
            lambda: (state if (state := rust.request("GET", direct_lookup, 200, token=owner))["status"] == "done" else None),
            "未挂载上传的去背景",
        )
        assert done["path"] != direct["path"]
        newer = rust.request("POST", ITEMS, 201, {
            "name": "用原上传路径保存去背景后的图", "image_paths": [direct["path"]],
        }, owner)["data"]["primary_image"]
        assert (root / newer["path"]).read_bytes() == rendered
        assert (root / Path(newer["path"]).with_stem(Path(newer["path"]).stem + "-origin")).is_file()
        print("Redis worker 已验证 PNG 缩放、HEIC 转换、去背景状态及挂载前后结果回写")
    finally:
        release.set()
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    main()
