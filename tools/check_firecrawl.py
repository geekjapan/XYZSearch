"""Optional live comparison for issues 14-19. Run against an isolated, seeded instance."""
import argparse
import base64
import json
import os
import re
import time
import unicodedata
from pathlib import Path
from statistics import median
from urllib.parse import unquote, urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

QUOTES = "https://quotes.toscrape.com/"
BOOKS = "https://books.toscrape.com/"
JS = QUOTES + "js/"
AUTHORS = ["Albert Einstein", "J.K. Rowling", "Marilyn Monroe"]
TITLES = ["A Light in the Attic", "Tipping the Velvet", "Soumission"]
QUERIES = [
    ("Python チュートリアル", "docs.python.org/ja/3/tutorial"),
    ("The Rust Programming Language", "doc.rust-lang.org/book"),
    ("JavaScript ガイド", "developer.mozilla.org/ja/docs/Web/JavaScript/Guide"),
    ("Information retrieval Wikipedia", "en.wikipedia.org/wiki/Information_retrieval"),
    ("Rust プログラミング言語", "rust-lang.org/ja"),
    ("Python tutorial", "docs.python.org/3/tutorial"),
    ("情報検索 Wikipedia", "ja.wikipedia.org/wiki/情報検索"),
    ("JavaScript Guide", "developer.mozilla.org/en-US/docs/Web/JavaScript/Guide"),
    ("Docker Compose 入門", "docs.docker.com"),
    ("Kubernetes documentation", "kubernetes.io/docs"),
]


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def client(endpoint, token, prefix):
    opener = build_opener(ProxyHandler({}), NoRedirect())

    def post(tool, **kwargs):
        headers = {"Content-Type": "application/json"}
        if token:
            headers["Authorization"] = f"Bearer {token}"
        request = Request(endpoint.rstrip("/") + prefix + tool, json.dumps(kwargs).encode(), headers)
        with opener.open(request, timeout=45) as response:
            return json.load(response)

    return post


def rank(query, target, data):
    expected = urlsplit("https://" + target)
    urls = [hit["url"] for hit in data["results"][:5]]
    for i, url in enumerate(urls, 1):
        parsed = urlsplit(url)
        path = unquote(parsed.path).rstrip("/") + "/"
        if parsed.hostname == expected.hostname and path.startswith(expected.path + "/"):
            break
    else:
        i = 0
    return dict(query=query, rank=i, count=len(urls), lang=data.get("lang"),
                country=data.get("country"), fallback=data.get("fallback_used"))


def check_text(markdown, markers):
    def norm(text):
        return re.sub(r"[^\w]", "", unicodedata.normalize("NFKC", text).lower())
    text = norm(markdown)
    return dict(chars=len(markdown), matched=sum(norm(word) in text for word in markers))


def crawl(call):
    job = call("crawl_site", url=BOOKS, max_pages=3, max_depth=1, index=False)
    for _ in range(180):
        time.sleep(.4)
        job = call("get_job_status", job_id=job["job_id"])
        if job["status"] not in ("running", "queued"):
            break
    pages = [call("get_job_results", job_id=job["job_id"], cursor=i)["page"]
             for i in range(job["processed"])]
    return dict(status=job["status"], processed=job["processed"], unique=job["unique_bodies"],
                duplicates=job["duplicates"], urls=[p["requested_url"] for p in pages],
                aliases=[p["duplicate_of"] for p in pages if p.get("duplicate_of")])


def screenshot(call):
    result = call("get_screenshot", url=QUOTES)
    image = result["data"][0]
    assert result["source"] == QUOTES
    assert image["screenshot"].startswith("data:image/jpeg;base64,")
    data = base64.b64decode(image["screenshot"].split(",", 1)[1], validate=True)
    assert data.startswith(b"\xff\xd8") and data.endswith(b"\xff\xd9")
    return dict(width=image["width"], height=image["height"], size=len(data))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="New JSONL file")
    parser.add_argument("--capture", action="store_true", help="Check the dedicated capture service")
    options = parser.parse_args()
    call = client(os.environ["XYZ_SERVER_URL"], os.environ["XYZ_MCP_TOKEN"], "/api/v1/tools/")
    firecrawl = client(os.environ["FIRECRAWL_URL"], os.getenv("FIRECRAWL_API_KEY"), "/v2/")
    runs = []
    with options.output.open("x") as out:
        def measure(name, fn):
            start = time.perf_counter()
            try:
                metrics = fn()
            except (OSError, KeyError, ValueError) as exc:
                metrics = {"error": type(exc).__name__}
            elapsed = round((time.perf_counter() - start) * 1000, 2)
            sample = dict(name=name, ms=elapsed, **metrics)
            print(json.dumps(sample, ensure_ascii=False), file=out, flush=True)
            runs.append(sample)
            return sample

        for query, target in QUERIES:
            measure("local", lambda: rank(query, target, call("search", query=query, mode="local")))
        for trial in range(3):
            for url, markers in [(BOOKS, TITLES), (JS, AUTHORS)]:
                def native():
                    return call("scrape_page", url=url, formats="markdown", max_chars=20000)

                def direct():
                    return firecrawl("scrape", url=url, formats=["markdown"], maxAge=0)["data"]

                tasks = [("xyz", native), ("firecrawl", direct)]
                for server, fetch in tasks[::1 if trial % 2 == 0 else -1]:
                    name = server + ("_books" if url == BOOKS else "_js")
                    measure(name, lambda: check_text(fetch()["markdown"], markers))
                    time.sleep(.5)
        measure("crawl", lambda: crawl(call))
        if options.capture:
            measure("capture", lambda: screenshot(call))
        for i, (query, target) in enumerate(QUERIES):
            for enabled in [bool(i % 2), not bool(i % 2)]:
                name = "regional" if enabled else "default"
                measure(name, lambda: rank(query, target, call(
                    "search_firecrawl", query=query, limit=5, auto_locale=enabled)))
                time.sleep(1.1)
    for name in dict.fromkeys(r["name"] for r in runs):
        rows = [r for r in runs if r["name"] == name]
        print(name, len(rows), "requests, p50", round(median(r["ms"] for r in rows), 2), "ms")
    assert not any("error" in r for r in runs), "inspect failed requests in the JSONL"
    assert all(r["matched"] == 3 for r in runs if r["name"] in ("xyz_books", "xyz_js"))
    assert all(r["rank"] and not r["fallback"] for r in runs
               if r["name"] == "local" and r["query"].startswith("Python"))
    job = next(r for r in runs if r["name"] == "crawl")
    assert job["status"] == "completed" and job["processed"] == 3
    assert job["unique"] == 2 and job["duplicates"] == 1 and job["aliases"] == [BOOKS]
    for r in runs:
        if r["name"] == "regional":
            expected = ("ja", "JP") if re.search("[ぁ-ヿ一-鿿]", r["query"]) else ("en", "US")
            assert (r["lang"], r["country"]) == expected
        if r["name"] == "default":
            assert not r["lang"] and not r["country"]


if __name__ == "__main__":
    main()
