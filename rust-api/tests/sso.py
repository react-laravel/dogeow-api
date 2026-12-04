"""检查两个测试服务共用 Redis 后的 SSO 票据和一次性兑换。"""

import argparse
from base64 import urlsafe_b64encode
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
from urllib.parse import parse_qs, urlsplit
from uuid import uuid4

from account_todo import Client, PASSWORD


ISSUE = "/api/auth/sso/ticket"
EXCHANGE = "/api/auth/sso/exchange"
GRAPHS = "/api/knowledge-graphs"
WORDS = "/api/ai-translate/words"
MIND = "https://mind.dogeow.com/app?view=board"
VERIFIER = "fixture-verifier-" + "x" * 40
CHALLENGE = urlsafe_b64encode(sha256(VERIFIER.encode()).digest()).decode().rstrip("=")
SECRET = {"X-SSO-Client-Secret": "game-test-fixture"}


def ticket(service, token, client, return_to, challenge=None):
    body = {"client": client, "return_to": return_to}
    if challenge:
        body["code_challenge"] = challenge
    payload = service.request("POST", ISSUE, 200, body, token)["data"]
    redirect = urlsplit(payload["redirect_url"])
    query = parse_qs(redirect.query)
    assert query["return_to"] == [return_to]
    assert len(query["ticket"][0]) == 64
    return query["ticket"][0], redirect


def graph_contract(php, rust, token):
    php.request("GET", GRAPHS, 401)
    rust.request("GET", GRAPHS, 401)
    graph = {"nodes": [{"id": "origin", "name": "起点"}], "edges": []}
    created = rust.request("POST", GRAPHS, 201, {"name": "共享图谱", "data": graph}, token)["graph"]
    path = f"{GRAPHS}/{created['id']}"
    from_php = php.request("GET", path, 200, token=token)
    assert from_php["data"] == graph and "user_id" not in from_php
    rust.request("PUT", path, 200, {"name": "更新名称", "description": None}, token)
    assert php.request("GET", path, 200, token=token)["data"] == graph
    other = php.request("POST", "/api/register", 201, {
        "name": "Other graph user", "email": f"sso-{uuid4().hex[:12]}@example.test",
        "password": PASSWORD, "password_confirmation": PASSWORD,
    })["data"]["token"]
    assert rust.request("GET", GRAPHS, 200, token=other) == []
    rust.request("GET", path, 403, token=other)
    rust.request("PUT", path, 403, {"name": "越权修改"}, other)
    rust.request("DELETE", path, 403, token=other)
    rust.request("DELETE", path, 200, token=token)
    php.request("GET", path, 404, token=token)


def word_contract(php, rust, token):
    assert rust.request("GET", WORDS, 200, token=token)["data"] == {
        "known": [], "studying": [], "revision": 0, "synced_at": None,
    }
    from_php = php.request("PUT", WORDS, 200, {
        "known": {"apple": {"addedAt": 1000}},
    }, token)["data"]
    assert from_php["revision"] == 2
    result = rust.request("POST", f"{WORDS}/sync", 200, {
        "studying": {"apple": {"addedAt": 1000, "level": 9, "lastReviewedAt": 2000, "lastAction": "remember"}},
        "known": {" Pear ": {"addedAt": 1500}, "3in": {"addedAt": 1300}},
        "client_revision": 2,
    }, token)["data"]
    assert result["revision"] == 3 and result["known"] == {"pear": {"addedAt": 1500}}
    assert result["studying"]["apple"]["level"] == 5
    assert result == php.request("GET", WORDS, 200, token=token)["data"]

    def merge(word):
        rust.request("POST", f"{WORDS}/sync", 200, {
            "known": {word: {"addedAt": 3000}}, "client_revision": 3,
        }, token)

    with ThreadPoolExecutor(max_workers=2) as pool:
        list(pool.map(merge, ("kiwi", "banana")))
    current = rust.request("GET", WORDS, 200, token=token)["data"]
    assert current["revision"] == 5 and set(current["known"]) == {"pear", "kiwi", "banana"}
    assert rust.request("PUT", WORDS, 200, {"known": {}, "studying": {}}, token)["data"]["known"] == []


def main():
    arguments = argparse.ArgumentParser(description=__doc__)
    arguments.add_argument("php")
    arguments.add_argument("rust")
    urls = arguments.parse_args()
    php, rust = Client(urls.php), Client(urls.rust)
    user = php.request("POST", "/api/register", 201, {
        "name": "SSO fixture", "email": f"sso-{uuid4().hex[:12]}@example.test",
        "password": PASSWORD, "password_confirmation": PASSWORD,
    })["data"]
    token = user["token"]
    graph_token = None
    for issuer, redeemer in ((php, rust), (rust, php)):
        signed, redirect = ticket(issuer, token, "knowledge-graph", MIND, CHALLENGE)
        assert redirect.hostname == "mind.dogeow.com"
        body = {"client": "knowledge-graph", "ticket": signed, "code_verifier": VERIFIER}
        response = redeemer.request("POST", EXCHANGE, 200, body)["data"]
        assert response["identity"]["id"] == user["user"]["id"]
        assert php.request("GET", "/api/user", 200, token=response["token"])["data"]["id"] == user["user"]["id"]
        graph_token = response["token"]
        issuer.request("POST", EXCHANGE, 401, body)

    for bad in ("https://outside.example.test", "https://mind.dogeow.com:444"):
        rust.request("POST", ISSUE, 422, {
            "client": "knowledge-graph", "return_to": bad, "code_challenge": CHALLENGE,
        }, token)
    rust.request("POST", ISSUE, 422, {"client": "knowledge-graph", "return_to": MIND}, token)
    rust.request("POST", ISSUE, 403, {"client": "mysql-compare", "return_to": "https://mysql-compare.dogeow.com"}, token)

    game, _ = ticket(rust, token, "game", "https://game.dogeow.com/")
    body = {"client": "game", "ticket": game}
    rust.request("POST", EXCHANGE, 401, body)
    assert "token" not in rust.request("POST", EXCHANGE, 200, body, extra_headers=SECRET)["data"]

    direct, redirect = ticket(rust, token, "ai-translate", "https://fixture.chromiumapp.org/callback#section", CHALLENGE)
    assert redirect.hostname == "fixture.chromiumapp.org" and redirect.fragment == "section"
    body = {"client": "ai-translate", "ticket": direct, "code_verifier": VERIFIER}

    def race(_):
        try:
            return rust.request("POST", EXCHANGE, 200, body)["data"]["token"]
        except AssertionError as error:
            assert error.args[0][3] == 401, error
            return None

    with ThreadPoolExecutor(max_workers=8) as pool:
        issued = [token for token in pool.map(race, range(8)) if token]
        assert len(issued) == 1
    graph_contract(php, rust, graph_token)
    word_contract(php, rust, issued[0])
    print("PHP/Rust 票据互换、PKCE、并发单次兑换、图谱归属和单词同步均通过")


if __name__ == "__main__":
    main()
