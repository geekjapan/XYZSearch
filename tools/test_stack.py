"""Run against a disposable server containing the retained local_search_100k index."""
import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
import json
import os
from time import perf_counter, sleep
from urllib.parse import urlencode
from urllib.request import Request, build_opener, ProxyHandler

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--port", type=int, default=8080)
parser.add_argument("--firecrawl", action="store_true",
                    help="Check self-hosted search, public JS rendering and external fallback")
parser.add_argument("--extract", action="store_true",
                    help="Check CSS extraction on the public JS page through the local worker")
parser.add_argument("--vectors", action="store_true",
                    help="Crawl the public test page into the disposable index and verify semantic recall")
parser.add_argument("--report", action="store_true",
                    help="Check cited generation with a configured model after the vector test crawl")
args = parser.parse_args()
origin = f"http://127.0.0.1:{args.port}"
opener = build_opener(ProxyHandler({}))


def request(path, payload=None, *, tools=False, service=origin):
    headers = {}
    data = None
    if payload is not None:
        headers["Content-Type"] = "application/json"
        data = json.dumps(payload).encode()
    if tools:
        headers["Authorization"] = "Bearer " + os.environ["XYZ_MCP_TOKEN"]
    with opener.open(Request(service + path, data, headers), timeout=60) as response:
        return json.load(response)


def mcp_client():
    headers = {"Accept": "application/json, text/event-stream", "Content-Type": "application/json",
               "MCP-Protocol-Version": "2025-06-18",
               "Authorization": "Bearer " + os.environ["XYZ_MCP_TOKEN"]}

    def send(method, params):
        body = dict(jsonrpc="2.0", method=method, params=params)
        if not method.startswith("notifications/"):
            body["id"] = 1
        req = Request(origin + "/mcp", json.dumps(body).encode(), headers)
        with opener.open(req, timeout=180) as response:
            if response.status == 202:
                return
            if method == "initialize":
                headers["Mcp-Session-Id"] = response.headers["Mcp-Session-Id"]
            for line in response:
                text = line.decode().removeprefix("data: ").strip()
                if text.startswith("{"):
                    reply = json.loads(text)
                    if "id" in reply:
                        assert "result" in reply, reply
                        return reply["result"]
        raise RuntimeError("Missing MCP response")

    send("initialize", dict(protocolVersion="2025-06-18", capabilities={},
                            clientInfo={"name":"xyzsearch-check", "version":"1"}))
    send("notifications/initialized", {})
    names = {t["name"] for t in send("tools/list", {})["tools"]}
    assert {"search","crawl_site","deep_research","read_page","extract_rows"} <= names

    def call(name, **arguments):
        reply = send("tools/call", dict(name=name, arguments=arguments))
        assert not reply.get("isError"), reply
        return reply["structuredContent"]

    return call


def query(i):
    return ("検索" if i % 2 == 0 else "retrieval") + f" topic{i}"


def timed_search(i):
    path = "/api/v1/search?" + urlencode({"mode": "local", "q": query(i)})
    start = perf_counter()
    result = request(path)
    elapsed = (perf_counter() - start) * 1000
    assert not result["fallback_used"], result
    first = result["results"][0]
    assert first["url"].startswith("https://d") and ".test/article/" in first["url"], first
    assert f"topic{i}" in first["title"].split(), first
    return elapsed


with ThreadPoolExecutor(max_workers=5) as pool:
    samples = sorted(pool.map(timed_search, range(100)))
print(f"100 requests, concurrency 5, p50 {samples[49]:.2f} ms p95 {samples[94]:.2f} ms", flush=True)
assert samples[94] < 500
if args.firecrawl or args.extract or args.vectors or args.report:
    call = mcp_client()
    url = "https://quotes.toscrape.com/js/"
if args.firecrawl:
    target = query(7)
    local = request("/api/v1/tools/search", {"query": target, "mode": "local"}, tools=True)
    assert not local["fallback_used"] and local["results"]
    api = "http://127.0.0.1:3002"
    reply = request("/v2/search", {"query": target, "limit": 3}, service=api)
    assert reply.get("success") and reply["data"]["web"], reply
    expected = {item["url"] for item in local["results"]}
    assert reply["data"]["web"][0]["url"] in expected, reply
    print("Firecrawl to XYZSearch local index OK", flush=True)
    assert call("search", query=target, mode="local")["results"][0]["url"] in expected
    page = call("read_page", url=url)
    assert "Albert Einstein" in page["text"], page["text"][:200]
    print("XYZSearch to Firecrawl JS page OK", flush=True)
    external = request("/api/v1/search?q=rustlang.org&mode=auto")
    assert external["fallback_used"] and external["results"], external
    public = request("/v2/search", {"query": "rustlang.org", "limit": 3}, service=api)
    hits = public["data"]["web"]
    assert hits and ".test/article/" not in hits[0]["url"], hits
    print("External fallback on both services OK", flush=True)
    capture = call("get_screenshot", url=url)
    assert capture["source"] == url
    image = capture["data"][0]["screenshot"]
    assert image.startswith("data:image/jpeg;base64,")
    assert base64.b64decode(image.split(",",1)[1],validate=True).startswith(b"\xff\xd8\xff")
    print("Playwright screenshot OK", flush=True)

if args.extract:
    data = call("extract_rows", url=url, syntax="css", selector=".quote",
                fields={"author":"small.author"}, schema={"required":["author"]})
    assert data["rows"][0]["values"]["author"] == "Albert Einstein", data
    print("MCP browser rendering and row extraction OK")
if args.vectors:
    job = call("crawl_site", url=url, max_depth=0, max_pages=1, index=True)
    for _ in range(120):
        job = call("get_job_status", job_id=job["job_id"])
        if job["status"] not in ("queued", "running"):
            break
        sleep(.5)
    assert job["status"] == "completed" and job["indexed"] == 1 and not job["message"], job
    concept = "philosophical wisdom of physicists"
    assert not call("search", query=concept, mode="local")["results"]
    semantic = call("semantic_search", query=concept)
    assert not semantic.get("warning") and semantic["results"][0]["url"] == url, semantic
    print("MCP crawl, local embeddings and Qdrant recall OK")

if args.report:
    report = call("deep_research", question="What did Albert Einstein say about thinking?",
                  mode="auto", output="report", max_queries=1, max_sources=1)["data"][0]
    assert report["sources"][0]["url"] == url and not report["fallback_used"]
    assert report["llm_used"] and report["report"], "Model did not supply valid cited text"
    text, bibliography = report["report"].split("## Sources")
    assert "[1]" in text and url in bibliography
    print("Cited report OK")
