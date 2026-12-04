"""在独立 HTTP 服务上验证 Dashboard 权限、缓存、客户端信息和日志。"""

import argparse
from pathlib import Path
import subprocess
from uuid import uuid4

from account_todo import Client
from thing_locations import signup


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("php")
    parser.add_argument("rust")
    parser.add_argument("postgres")
    parser.add_argument("storage", type=Path)
    args = parser.parse_args()
    php, rust = Client(args.php), Client(args.rust)
    assert php.url.hostname == rust.url.hostname == "127.0.0.1"
    prefix = "dashboard-" + uuid4().hex[:10]
    actor = signup(rust, prefix)
    email = prefix + "@example.test"
    subprocess.run(["psql", args.postgres, "-v", "ON_ERROR_STOP=1", "-c",
                    f"UPDATE users SET is_admin = true WHERE email = '{email}'"], check=True)
    member = signup(rust, prefix + "-member")

    links = "/api/dashboard/home-links"
    assert php.request("GET", links, 200, token=actor) == rust.request("GET", links, 200, token=actor)
    rust.request("GET", links, 403, token=member)
    rust.request("GET", "/api/cache", 401)
    rust.request("DELETE", "/api/cache/musics_upyun_list", 403, token=member)
    assert rust.request("GET", "/api/cache", 200, token=actor)[0]["ttl_human"] == "6 小时"
    rust.request("DELETE", "/api/cache/unknown", 404, token=actor)
    result = rust.request("DELETE", "/api/cache/musics_upyun_list", 200, token=actor)
    assert result["had_value"] is False and result["forgotten"] is False

    basic = "/api/client-basic-info"
    headers = {"User-Agent": "DogeOW Dashboard fixture"}
    assert php.request("GET", basic, 200, extra_headers=headers) == rust.request("GET", basic, 200, extra_headers=headers)
    location = rust.request("GET", "/api/client-location-info", 200)["location"]
    assert location == dict.fromkeys(("country", "region", "city", "isp", "timezone"))
    assert rust.request("GET", "/api/client-info", 200)["location"] == location

    logs = args.storage / "logs"
    logs.mkdir(exist_ok=True)
    (logs / "laravel-2025-08-12.log").write_text("PHP 一\nPHP 二\n")
    (logs / "laravel.2025-08-12.log").write_text("Rust 一\nRust 二\n")
    summaries = rust.request("GET", "/api/logs", 200, token=actor)
    assert len([log for log in summaries if log["date"] == "2025-08-12"]) == 1
    assert rust.request("GET", "/api/logs/show?date=2025-08-12&lines=2", 200, token=actor) == {
        "date": "2025-08-12",
        "filename": "laravel-2025-08-12.log",
        "content": "Rust 二\n",
        "total_lines": 6,
    }
    rust.request("GET", "/api/logs/show?date=missing", 422, token=actor)
    rust.request("GET", "/api/logs/show?date=2025-08-12", 403, token=member)
    print("Dashboard 首页、缓存权限、客户端信息及跨运行时日志通过")


if __name__ == "__main__":
    main()
