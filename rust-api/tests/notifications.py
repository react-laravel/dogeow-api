"""在独立 PostgreSQL 测试库验证订阅、数据库通知和读取状态。"""

import argparse
import subprocess
from urllib.parse import urlsplit
from uuid import uuid4

from account_todo import Client
from thing_locations import signup


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("php")
    parser.add_argument("rust")
    parser.add_argument("postgres")
    args = parser.parse_args()
    php, rust = Client(args.php), Client(args.rust)
    assert php.url.hostname == rust.url.hostname == urlsplit(args.postgres).hostname == "127.0.0.1"
    prefix = "notice-" + uuid4().hex[:10]
    owner = signup(php, prefix)
    other = signup(php, prefix + "-other")
    owner_id, other_id = (int(rust.request("GET", "/api/user", 200, token=token)["data"]["id"])
                          for token in (owner, other))
    own_notice, other_notice = uuid4(), uuid4()
    values = [
        f"('{ident}','ExampleNotification','App\\Models\\User',{user},'{payload}',"
        " '2026-10-15 12:30:00', '2026-10-15 12:30:00')"
        for ident, user, payload in (
            (own_notice, owner_id, '{"title":"测试通知"}'),
            (other_notice, other_id, '{"title":"其他用户的通知"}'),
        )
    ]
    subprocess.run(["psql", args.postgres, "-v", "ON_ERROR_STOP=1", "-c",
                    "INSERT INTO notifications (id,type,notifiable_type,notifiable_id,data,created_at,updated_at) VALUES "
                    + ",".join(values)], check=True)

    unread = "/api/notifications/unread"
    rust.request("GET", unread, 401)
    expected = php.request("GET", unread, 200, token=owner)
    assert expected == rust.request("GET", unread, 200, token=owner)
    assert expected["data"]["items"][0]["id"] == str(own_notice)
    rust.request("POST", f"/api/notifications/{other_notice}/read", 404, {}, owner)
    rust.request("POST", f"/api/notifications/{own_notice}/read", 200, {}, owner)
    rust.request("POST", f"/api/notifications/{own_notice}/read", 404, {}, owner)
    assert php.request("GET", unread, 200, token=owner)["data"]["count"] == 0
    assert rust.request("GET", unread, 200, token=other)["data"]["count"] == 1
    rust.request("POST", "/api/notifications/read-all", 200, {}, other)
    assert php.request("GET", unread, 200, token=other)["data"]["count"] == 0

    subscriptions = "/api/user/push-subscription"
    endpoint = f"https://fcm.googleapis.com/fcm/send/{prefix}"
    form = {"endpoint": endpoint, "keys": {"p256dh": "fixture-public", "auth": "fixture-auth"}}
    rust.request("POST", subscriptions, 422, {"endpoint": endpoint, "keys": {}}, owner)
    rust.request("POST", subscriptions, 200, form, owner)
    rust.request("DELETE", subscriptions, 200, {"endpoint": endpoint}, other)
    rust.request("POST", subscriptions, 200, form, other)
    rust.request("DELETE", subscriptions, 200, {"endpoint": endpoint}, owner)
    rust.request("DELETE", subscriptions, 200, {"endpoint": endpoint}, other)

    assert rust.request("GET", "/api/webpush/vapid", 200)["public_key"] == "fixture-public-vapid"
    rust.request("GET", "/api/fetch-title", 400)
    print("通知旧数据互通、归属、已读状态及 Web Push 订阅通过")


if __name__ == "__main__":
    main()
