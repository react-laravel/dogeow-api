"""对同一 HTTPS 入口的公开只读 API 采样，记录端到端延迟。"""

import argparse
import http.client
import json
import math
import socket
import statistics
import time
from datetime import datetime, timezone
from urllib.parse import urlsplit


PATHS = (
    "/api/nav/categories",
    "/api/nav/items",
    "/api/nav/items/1",
    "/api/musics",
)


class HTTPSConnection(http.client.HTTPSConnection):
    def __init__(self, hostname, port, connect_ip):
        super().__init__(hostname, port, timeout=5)
        if connect_ip:
            self._create_connection = lambda address, timeout, source: socket.create_connection(
                (connect_ip, address[1]), timeout, source
            )


def benchmark(connection, samples, warmup, rate):
    elapsed = {path: [] for path in PATHS}
    lengths = {path: set() for path in PATHS}
    for turn in range(samples + warmup):
        for path in PATHS[turn % len(PATHS):] + PATHS[:turn % len(PATHS)]:
            started = time.perf_counter()
            connection.request(
                "GET", path, headers={"Accept": "application/json", "Accept-Encoding": "identity"}
            )
            response = connection.getresponse()
            body = response.read()
            seconds = time.perf_counter() - started
            if response.status != 200:
                raise RuntimeError(f"{path} 返回 HTTP {response.status}")
            if not isinstance(json.loads(body), (list, dict)):
                raise RuntimeError(f"{path} 响应数据格式无效")
            if turn >= warmup:
                elapsed[path].append(seconds * 1000)
                lengths[path].add(len(body))
            time.sleep(max(0, 1 / rate - (time.perf_counter() - started)))

    return {
        path: {
            "p50_ms": round(statistics.median(values), 3),
            "p95_ms": round(sorted(values)[math.ceil(samples * 0.95) - 1], 3),
            "response_bytes": sorted(lengths[path]),
        }
        for path, values in elapsed.items()
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("url")
    parser.add_argument("--version", required=True)
    parser.add_argument("--connect-ip")
    parser.add_argument("--samples", type=int, default=120)
    parser.add_argument("--warmup", type=int, default=10)
    parser.add_argument("--rate", type=float, default=12)
    args = parser.parse_args()
    base = urlsplit(args.url)
    if base.scheme != "https" or not base.hostname:
        parser.error("需要 HTTPS 地址")
    if args.samples <= 0 or args.warmup < 0 or not math.isfinite(args.rate) or args.rate <= 0:
        parser.error("采样量和请求速率必须为正数，预热量不得小于零")

    started = datetime.now(timezone.utc)
    connection = HTTPSConnection(base.hostname, base.port, args.connect_ip)
    try:
        results = benchmark(connection, args.samples, args.warmup, args.rate)
    finally:
        connection.close()
    print(json.dumps({
        "version": args.version,
        "started_utc": started.isoformat(),
        "url": args.url,
        "connect_ip": args.connect_ip,
        "samples_per_path": args.samples,
        "warmup_per_path": args.warmup,
        "requests_per_second_limit": args.rate,
        "results": results,
    }, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
