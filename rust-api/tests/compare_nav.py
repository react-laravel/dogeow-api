"""对同一份测试数据上的两个 HTTP 服务检查导航契约并比较延迟。"""

import argparse
import http.client
import json
import math
import os
import statistics
import time
from urllib.parse import urlsplit


ORIGIN = "https://next.dogeow.com"


def request(base, path, *, token=None, origin=ORIGIN, method="GET"):
    headers = {"Accept": "application/json", "Connection": "close", "Origin": origin}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    if method == "OPTIONS":
        headers["Access-Control-Request-Method"] = "GET"
        headers["Access-Control-Request-Headers"] = "authorization"
    connect = http.client.HTTPSConnection if base.scheme == "https" else http.client.HTTPConnection
    connection = connect(base.hostname, base.port, timeout=10)
    try:
        started = time.perf_counter_ns()
        connection.request(method, path, headers=headers)
        response = connection.getresponse()
        body = response.read()
        elapsed = (time.perf_counter_ns() - started) / 1_000_000
        return response.status, response.getheader("Access-Control-Allow-Origin"), body, elapsed
    finally:
        connection.close()


def normalize(body):
    payload = json.loads(body)
    if isinstance(payload, list) and all("sort_order" in row for row in payload):
        positions = [row["sort_order"] for row in payload]
        if positions != sorted(positions):
            raise AssertionError("列表未按 sort_order 排列")
        payload.sort(key=lambda row: (row["sort_order"], row["id"]))
    for row in payload if isinstance(payload, list) else [payload]:
        if "items" in row:
            row["items"].sort(key=lambda item: item["id"])
    return payload


def contract(bases):
    cases = [
        ("/api/nav/categories", 200, None),
        ("/api/nav/categories?filter%5Bname%5D=github", 200, None),
        ("/api/nav/categories?filter%5Bname%5D=", 200, None),
        ("/api/nav/categories/1", 200, None),
        ("/api/nav/items", 200, None),
        ("/api/nav/items?category_id=1", 200, None),
        ("/api/nav/items?category_id=1&show_all=1", 200, None),
        ("/api/nav/items/1", 200, None),
        ("/api/nav/items/900000", 404, None),
        ("/api/nav/categories/all", 401, None),
    ]
    if admin := os.environ.get("NAV_TEST_ADMIN_TOKEN"):
        cases.extend([
            ("/api/nav/categories/all", 200, admin),
            ("/api/nav/items?category_id=1&show_all=1", 200, admin),
        ])
    if member := os.environ.get("NAV_TEST_MEMBER_TOKEN"):
        cases.append(("/api/nav/categories/all", 403, member))
    if expired := os.environ.get("NAV_TEST_EXPIRED_TOKEN"):
        cases.append(("/api/nav/categories/all", 401, expired))

    for path, expected, token in cases:
        baseline, candidate = (request(base, path, token=token) for base in bases)
        if baseline[:2] != (expected, ORIGIN) or candidate[:2] != (expected, ORIGIN):
            raise AssertionError((path, "状态码或 CORS 不一致", baseline[:2], candidate[:2]))
        if normalize(baseline[2]) != normalize(candidate[2]):
            raise AssertionError((path, "JSON 响应不一致"))

    preflight = request(bases[1], "/api/nav/items", method="OPTIONS")
    if preflight[0] not in (200, 204) or preflight[1] != ORIGIN:
        raise AssertionError(("预检失败", preflight[:2]))
    denied = request(bases[1], "/api/nav/items", origin="https://next.dogeow.com.example.org")
    if denied[1] is not None:
        raise AssertionError(("CORS 允许了其他来源", denied[1]))

    print(json.dumps({"contract_checks": len(cases) + 2}), flush=True)


def measure(bases, path, samples, warmup):
    timings = [[], []]
    for turn in range(warmup + samples):
        # 轮换先后顺序，减小机器当时负载变化对两版的影响。
        for index in (turn % 2, (turn + 1) % 2):
            status, _, _, latency = request(bases[index], path)
            if status != 200:
                raise AssertionError((path, index, status))
            if turn >= warmup:
                timings[index].append(latency)
    result = {"path": path, "samples_per_version": samples}
    for name, elapsed in zip(("php", "rust"), timings):
        result[name] = {
            "p50_ms": round(statistics.median(elapsed), 3),
            "p95_ms": round(sorted(elapsed)[math.ceil(samples * 0.95) - 1], 3),
        }
    print(json.dumps(result), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("php")
    parser.add_argument("rust")
    parser.add_argument("--samples", type=int, default=100)
    parser.add_argument("--warmup", type=int, default=10)
    args = parser.parse_args()
    if args.samples < 1 or args.warmup < 0:
        parser.error("samples 必须为正数，warmup 不能为负数")
    bases = tuple(urlsplit(url) for url in (args.php, args.rust))
    contract(bases)
    for path in ("/api/nav/categories", "/api/nav/items", "/api/nav/items/1"):
        measure(bases, path, args.samples, args.warmup)


if __name__ == "__main__":
    main()
