"""在共用独立 PostgreSQL 测试库的 PHP 和 Rust 服务上检查账号和待办契约。"""

import argparse
import concurrent.futures
import http.client
from http.cookies import SimpleCookie
import json
from urllib.parse import unquote, urlsplit
from uuid import uuid4


ORIGIN = "http://localhost:3000"
PASSWORD = "test-password-123"
NEW_PASSWORD = "changed-password-123"


class Client:
    def __init__(self, base, origin=None):
        self.url = urlsplit(base)
        self.origin = origin
        self.cookies = {}

    def request(self, method, path, status, data=None, token=None, csrf=True, extra_headers=None):
        headers = {"Accept": "application/json"}
        if self.origin:
            headers["Origin"] = self.origin
        if self.cookies:
            headers["Cookie"] = "; ".join(f"{key}={value}" for key, value in self.cookies.items())
        if csrf and method not in {"GET", "HEAD", "OPTIONS"} and "XSRF-TOKEN" in self.cookies:
            headers["X-XSRF-TOKEN"] = unquote(self.cookies["XSRF-TOKEN"])
        if token:
            headers["Authorization"] = f"Bearer {token}"
        if extra_headers:
            headers.update(extra_headers)
        body = None
        if data is not None:
            headers["Content-Type"] = "application/json"
            body = json.dumps(data).encode()

        connect = http.client.HTTPSConnection if self.url.scheme == "https" else http.client.HTTPConnection
        connection = connect(self.url.hostname, self.url.port, timeout=10)
        try:
            connection.request(method, path, body, headers)
            response = connection.getresponse()
            payload = response.read()
            assert response.status == status, (
                method, path, status, response.status, payload[:600] if response.status >= 400 else b"",
            )
            if self.origin == ORIGIN:
                assert response.getheader("Access-Control-Allow-Origin") == ORIGIN
                assert response.getheader("Access-Control-Allow-Credentials") == "true"
            if self.origin:
                for key, value in response.getheaders():
                    if key.lower() == "set-cookie":
                        parsed = SimpleCookie(value)
                        self.cookies.update((name, cookie.value) for name, cookie in parsed.items())
            return json.loads(payload) if payload else None
        finally:
            connection.close()


def account_contract(php, rust, browser, prefix):
    legacy = {
        "name": "PHP 账号",
        "email": f"{prefix}-php@example.test",
        "password": PASSWORD,
        "password_confirmation": PASSWORD,
    }
    created = php.request("POST", "/api/register", 201, legacy)["data"]
    assert rust.request("GET", "/api/user", 200, token=created["token"])["data"]["id"] == created["user"]["id"]
    rust_login = rust.request("POST", "/api/login", 200, legacy)["data"]
    before = php.request("GET", "/api/user", 200, token=rust_login["token"])["data"]
    assert before == rust_login["user"] and "password" not in before and "remember_token" not in before

    form = {**legacy, "name": "Rust 账号", "email": f"{prefix}-rust@example.test"}
    browser.request("POST", "/api/register", 419, form, csrf=False)
    browser.request("GET", "/sanctum/csrf-cookie", 204)
    old_cookie = browser.cookies["dogeow_rust_session"]
    created = browser.request("POST", "/api/register", 201, form)["data"]
    assert browser.cookies["dogeow_rust_session"] != old_cookie
    assert php.request("GET", "/api/user", 200, token=created["token"])["data"]["id"] == created["user"]["id"]
    assert browser.request("GET", "/api/user", 200, token=rust_login["token"])["data"]["id"] == created["user"]["id"]

    outside = Client(browser.url.geturl(), origin="https://outside.example.test")
    outside.cookies = browser.cookies.copy()
    outside.request("GET", "/api/user", 401)

    browser.request("PATCH", "/api/profile", 419, form, csrf=False)
    updated = {"name": "修改后的账号", "email": f"{prefix}-edit@example.test"}
    profile = browser.request("PATCH", "/api/profile", 200, updated)["data"]["user"]
    assert profile["email"] == updated["email"] and "is_admin" not in profile
    body = {"current_password": "incorrect", "password": NEW_PASSWORD, "password_confirmation": NEW_PASSWORD}
    browser.request("PUT", "/api/profile/password", 422, body)
    browser.request("PUT", "/api/profile/password", 200, {**body, "current_password": PASSWORD})
    rust.request("POST", "/api/login", 401, {"email": updated["email"], "password": PASSWORD})
    rust.request("POST", "/api/login", 200, {"email": updated["email"], "password": NEW_PASSWORD})

    return rust_login["token"], created["token"]


def todo_contract(rust, first_token, second_token, prefix):
    todos = "/api/todos"
    utf8_title = "示例任务" * 100
    first_list = rust.request("POST", todos, 201, {"name": f"{prefix}-one"}, first_token)
    second_list = rust.request("POST", todos, 201, {"name": f"{prefix}-two"}, second_token)
    list_path = f"{todos}/{first_list['id']}"
    rust.request("GET", list_path, 404, token=second_token)
    rust.request("POST", f"{list_path}/tasks", 404, {"title": "越权"}, second_token)

    task_input = {"title": utf8_title, "due_date": "2026-12-20", "priority": 3}
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        tasks = list(pool.map(
            lambda i: rust.request("POST", f"{list_path}/tasks", 201,
                                   {**task_input, "title": f"{i} {utf8_title}"}, first_token),
            range(4),
        ))
    assert sorted(task["position"] for task in tasks) == list(range(4))
    assert all(task["due_date"] == task_input["due_date"] and task["priority"] == 3 for task in tasks)
    task_id = tasks[0]["id"]
    task_path = f"{list_path}/tasks/{task_id}"
    rust.request("PATCH", task_path, 422, {"due_date": "2026-02-31"}, first_token)
    task = rust.request("PATCH", task_path, 200, {"due_date": None, "is_completed": True}, first_token)
    assert task["due_date"] is None and task["is_completed"] is True and task["priority"] == 3
    task = rust.request("PATCH", task_path, 200, {"title": "更新标题"}, first_token)
    assert task["is_completed"] is True and task["priority"] == 3

    ordered = [task["id"] for task in reversed(tasks)]
    reorder_path = f"{list_path}/tasks/reorder"
    rust.request("PUT", reorder_path, 422, {"task_ids": ordered[:-1]}, first_token)
    rust.request("PUT", reorder_path, 422, {"task_ids": [*ordered[:-1], ordered[0]]}, first_token)
    response = rust.request("PUT", reorder_path, 200, {"task_ids": ordered}, first_token)
    assert [task["id"] for task in response["tasks"]] == ordered
    assert [task["position"] for task in response["tasks"]] == list(range(4))
    lists = rust.request("GET", todos, 200, token=first_token)
    assert [row["id"] for row in lists] == [first_list["id"]]
    assert lists[0]["tasks"] == response["tasks"]
    rust.request("DELETE", task_path, 204, token=first_token)
    rust.request("DELETE", list_path, 204, token=first_token)
    rust.request("GET", list_path, 404, token=first_token)
    rust.request("DELETE", f"{todos}/{second_list['id']}", 204, token=second_token)


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("php")
    args.add_argument("rust")
    urls = args.parse_args()
    php, rust, browser = Client(urls.php), Client(urls.rust), Client(urls.rust, origin=ORIGIN)
    prefix = f"contract-{uuid4().hex[:12]}"
    old, new = account_contract(php, rust, browser, prefix)
    todo_contract(rust, old, new, prefix)
    browser.request("POST", "/api/logout", 200, token=new)
    browser.request("GET", "/api/user", 401)
    php.request("GET", "/api/user", 401, token=new)
    rust.request("GET", "/api/user", 200, token=old)
    print("PHP/Rust 令牌互通、Cookie/CSRF、待办隔离、并发追加及重排通过")


if __name__ == "__main__":
    main()
