"""在独立 PostgreSQL 测试库验证英语学习接口和 PHP 数据兼容。"""

import argparse
import subprocess
from urllib.parse import urlsplit
from uuid import uuid4

from account_todo import Client
from thing_locations import signup


WORD = "/api/word"


def sql(dsn, query):
    return subprocess.run(
        ["psql", dsn, "-At", "-v", "ON_ERROR_STOP=1", "-c", query],
        check=True, text=True, capture_output=True,
    ).stdout.strip()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("php")
    parser.add_argument("rust")
    parser.add_argument("postgres")
    args = parser.parse_args()
    php, rust = Client(args.php), Client(args.rust)
    assert php.url.hostname == rust.url.hostname == urlsplit(args.postgres).hostname == "127.0.0.1"
    prefix = "english-" + uuid4().hex[:10]
    owner = signup(php, prefix)
    other = signup(php, prefix + "-other")
    owner_id = int(rust.request("GET", "/api/user", 200, token=owner)["data"]["id"])
    book = int(sql(args.postgres, f"""
        WITH category AS (
           INSERT INTO word_categories (name, created_at, updated_at)
           VALUES ('{prefix}', '2026-10-15 12:30:00', '2026-10-15 12:30:00') RETURNING id
        ), book AS (
           INSERT INTO word_books (word_category_id, name, created_at, updated_at)
           SELECT id, '{prefix}', '2026-10-15 12:30:00', '2026-10-15 12:30:00' FROM category RETURNING id
        ), level AS (
           INSERT INTO word_education_levels (code, name) VALUES ('cet4', 'CET4')
           ON CONFLICT (code) DO UPDATE SET code = EXCLUDED.code RETURNING id
        ), attached AS (
           INSERT INTO word_book_education_level (word_book_id, education_level_id)
           SELECT book.id, level.id FROM book CROSS JOIN level
        )
        SELECT id FROM book
    """))
    path = f"{WORD}/books/{book}"
    assert php.request("GET", path, 200, token=owner) == rust.request("GET", path, 200, token=owner)
    assert php.request("GET", f"{WORD}/books", 200, token=owner) == rust.request("GET", f"{WORD}/books", 200, token=owner)
    rust.request("GET", path, 401)
    rust.request("GET", f"{WORD}/books/-1", 404, token=owner)

    settings = f"{WORD}/settings"
    initial = rust.request("GET", settings, 200, token=owner)
    assert initial["current_book_id"] is None and initial["daily_new_words"] == 10
    rust.request("PUT", settings, 422, {"daily_new_words": 101}, owner)
    rust.request("PATCH", settings, 422, {"current_book_id": -1}, owner)
    changed = rust.request("PUT", settings, 200, {
        "daily_new_words": 3, "review_multiplier": 2, "is_auto_pronounce": False, "current_book_id": book,
    }, owner)["setting"]
    assert changed["current_book"]["id"] == book and changed["is_auto_pronounce"] is False
    assert php.request("GET", settings, 200, token=owner) == rust.request("GET", settings, 200, token=owner)
    assert rust.request("GET", settings, 200, token=other)["current_book_id"] is None

    content = prefix + "-term"
    create = {
        "content": content, "explanation": "示例释义",
        "example_sentences": [{"en": "An example sentence.", "zh": "示例句。"}],
        "education_level_codes": ["cet4"],
    }
    row = rust.request("POST", f"{WORD}/create", 200, create, owner)["data"]["word"]
    wid = int(row["id"])
    rust.request("POST", f"{WORD}/create", 422, create, owner)
    rust.request("POST", f"{WORD}/create", 200, {"content": prefix + "-bare"}, owner)
    rust.request("PATCH", f"{WORD}/{wid}", 403, {"explanation": "其他用户修改"}, owner)
    sql(args.postgres, f"UPDATE users SET is_admin = true WHERE id = {owner_id}")
    rust.request("PATCH", f"{WORD}/{wid}", 200, {"explanation": "修改释义", "phonetic_us": None}, owner)

    search = f"{WORD}/search/{content}"
    assert php.request("GET", search, 200, token=owner) == rust.request("GET", search, 200, token=owner)
    words = f"{path}/words?filter=all&per_page=1"
    assert php.request("GET", words, 200, token=owner)["data"] == rust.request("GET", words, 200, token=owner)["data"]
    daily = f"{WORD}/daily"
    review = f"{WORD}/review"
    mark = f"{WORD}/mark/{wid}"
    assert php.request("GET", daily, 200, token=owner) == rust.request("GET", daily, 200, token=owner)
    rust.request("POST", mark, 200, {"remembered": False}, owner)
    assert len(rust.request("GET", daily, 200, token=owner)["data"]) == 1
    rust.request("POST", mark, 200, {"remembered": True}, owner)
    assert rust.request("GET", daily, 200, token=owner)["data"] == []
    sql(args.postgres, f"UPDATE user_words SET next_review_at = '2020-01-01' WHERE word_id = {wid} AND user_id = {owner_id}")
    assert php.request("GET", review, 200, token=owner) == rust.request("GET", review, 200, token=owner)
    for _ in range(3):
        rust.request("POST", mark, 200, {"remembered": False}, owner)
    assert rust.request("GET", f"{path}/words?filter=difficult", 200, token=owner)["meta"]["total"] == 1
    assert rust.request("GET", f"{WORD}/fill-blank", 200, token=owner)["data"][0]["id"] == wid
    rust.request("POST", f"{WORD}/simple/{wid}", 200, {}, owner)
    assert rust.request("GET", review, 200, token=owner)["data"] == []
    assert rust.request("GET", f"{path}/words?filter=simple", 200, token=owner)["meta"]["total"] == 1
    assert php.request("GET", f"{WORD}/progress", 200, token=owner) == rust.request("GET", f"{WORD}/progress", 200, token=owner)
    answers = {"answers": [{"word_id": wid, "correct": True}]}
    quiz = f"{WORD}/quiz/estimate"
    assert php.request("POST", quiz, 200, answers, owner) == rust.request("POST", quiz, 200, answers, owner)
    rust.request("POST", quiz, 422, {"answers": answers["answers"] * 2}, owner)

    check = f"{WORD}/check-in"
    now = {"local_date": "2026-08-21"}
    headers = {"X-Idempotency-Key": prefix}
    recorded = rust.request("POST", check, 200, now, owner, extra_headers=headers)
    assert rust.request("POST", check, 200, now, owner, extra_headers=headers) == recorded
    assert rust.request("POST", check, 200, now, other, extra_headers=headers)["check_in"]["id"] != recorded["check_in"]["id"]
    assert rust.request("POST", check, 200, now, owner)["message"] == "今天已经打卡过了"
    for calendar in ("2026/8", "year/2026", "last365"):
        path = f"{WORD}/calendar/{calendar}"
        assert php.request("GET", path, 200, token=owner) == rust.request("GET", path, 200, token=owner)
    assert php.request("GET", f"{WORD}/stats", 200, token=owner) == rust.request("GET", f"{WORD}/stats", 200, token=owner)
    rust.request("POST", f"{WORD}/translate", 422, {"text": "test", "langpair": "bad"}, owner)
    print("单词书、学习、复习、词库权限、移除复习、词汇量估算和打卡契约通过")


if __name__ == "__main__":
    main()
