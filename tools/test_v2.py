"""Exercise the XYZSearch v2 compatibility layer on a disposable HTTP server."""
from contextlib import contextmanager
from http.client import HTTPConnection, parse_headers
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import time
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlsplit
from urllib.request import Request, urlopen
from test_restore import fixture

EXCHANGE_REQUESTS = Path(__file__).resolve().parents[1] / "deploy/cutover/testdata/exchange-requests.jsonl"


def request(path, data=None, *, token="admin", method=None, status=200, marked=False):
    url = path if path.startswith((base + "/v2/", base + "/v1/")) else base + "/v2/" + path
    body = data if data is None or isinstance(data, bytes) else json.dumps(data).encode()
    req = Request(url, body, {"Content-Type": "application/json",
                              "Authorization": "Bearer " + token}, method=method)
    if marked:
        req.add_header("X-XYZSearch-Firecrawl", "1")
    try:
        resp = urlopen(req, timeout=65)
    except HTTPError as error:
        resp = error
    with resp:
        payload = resp.read()
        assert resp.status == status, (path, resp.status, payload[:300])
        result = json.loads(payload)
        assert result["success"] == (status == 200), result
        return result


def check_search_deadline(query):
    body = json.dumps(dict(query, timeout=1)).encode()
    conn = HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        conn.request("POST", "/v2/search", headers={
            "Authorization": "Bearer reader", "Content-Type": "application/json",
            "Content-Length": str(len(body)), "Expect": "100-continue"})
        # Hyper sends 100 Continue when the handler starts reading the body.
        with conn.sock.makefile("rb") as interim:
            assert interim.readline().split()[1] == b"100"
            parse_headers(interim)
        time.sleep(.02)
        conn.send(body)
        with conn.getresponse() as resp:
            result = json.load(resp)
            assert resp.status == 504 and result["success"] is False and result["error"], result
    finally:
        conn.close()


def check_sdk_search():
    from firecrawl import Firecrawl

    # The SDK serializes source names as objects. Use the disposable local index.
    client = Firecrawl(api_key="reader", api_url=base, max_retries=1)
    result = client.search("checkpoint", limit=2, sources=["web"])
    assert result.web and result.web[0].url.endswith("/wiki/Recovery")
    print("Firecrawl SDK search OK")


def reader_searches():
    req = Request(base + "/api/v1/admin/stats", headers={"Authorization": "Bearer admin"})
    with urlopen(req, timeout=5) as resp:
        return json.load(resp)["agents"]["reader"]["searches"]


def check_search_permissions(query):
    # A late denial must not leave the caller's first search running.
    before = reader_searches()
    positional = ["checkpoint", 2, 15000, "local", "en", "US", False, False, False,
                  {}, [], [], ["web"], None, None]
    for invalid in (positional, positional[:-2], dict(query, sources=["web", "unsupported"])):
        request("search", invalid, token="reader", status=422)
        assert reader_searches() == before, "partial search on invalid request"
    request("search", dict(query, sources=["web", "news"]), token="reader", status=400)
    assert reader_searches() == before, "partial search before news denial"
    for term in ("checkpoint", "unindexedtestxyz"):
        for fmt in ("markdown", {"type": "markdown"}):
            req = dict(query, query=term, scrapeOptions={"formats": [fmt]})
            request("search", req, token="reader", status=400)
            assert reader_searches() == before, "partial search before Markdown denial"


def check_exchange_refusal(query):
    before = reader_searches()
    expected = {"success": False, "error": "Exchange is not enabled for this team."}
    mixed = dict(query, sources=["web", "alexandria"])
    sdk = dict(query, sources=[{"type": "web"}, {"type": "alexandria"}], domainTools=True,
               toolDetail="compact", ignoreInvalidURLs=False, enrichment=False)
    for body in (sdk, mixed, dict(mixed, domainTools=False)):
        assert request("search", body, token="reader", status=403) == expected
        assert reader_searches() == before, "search ran before the Exchange refusal"
    markdown = dict(sdk, scrapeOptions={"formats": [{"type": "markdown"}]})
    assert request("search", markdown, status=403) == expected
    request("search", sdk, token="invalid", status=401)
    request("search", markdown, token="reader", status=400)
    news = dict(mixed, sources=["web", "news", "alexandria"])
    request("search", news, token="reader", status=400)
    assert request("search", news, status=403) == expected
    all_sources = ["web", "images", "news", "alexandria"]
    assert request("search", dict(sdk, sources=all_sources), status=403) == expected
    for invalid in (dict(query=" "), dict(limit=11), dict(mode="bad"), dict(lang="bogus"),
                    dict(domainTools=None), dict(highlights=True), dict(sources=["alexandria"]),
                    dict(origin={}), dict(integration=[]),
                    dict(sources=["web", "alexandria", "alexandria"]),
                    dict(sources=["web", "web", "alexandria"]),
                    dict(sources=["web", "alexandria", "other"]),
                    dict(sources=["web", {"type": "alexandria"}]),
                    dict(sources=[{"type": "web"}, {"type": "alexandria", "extra": 1}]),
                    dict(scrapeOptions={"skipTlsVerification": True})):
        request("search", dict(sdk, **invalid), status=422)
    request("search", br'{"query":"q","sources":["web","alexandria"],"domainTools":true,"domainT\u006fols":false}', status=422)
    failures = []
    for case in map(json.loads, EXCHANGE_REQUESTS.read_text().splitlines()):
        try:
            result = request("search", case["body"].encode(), status=case["primary"])
            assert (result == expected) == (case["primary"] == 403), result
        except AssertionError as error:
            failures.append((case["name"], str(error)))
    assert not failures, failures
    assert reader_searches() == before


def check_ordinary_domain_tools(query):
    # Without Exchange, the option remains an ordinary deserialization error.
    prefix = "Failed to deserialize the JSON body into the target type: "
    for extra in ({}, {"sources": ["web"]}, {"origin": "cli"}):
        error = request("search", dict(query, domainTools=True, **extra), status=422)["error"]
        assert error.startswith(prefix + "domainTools: Unsupported non-default option at line 1 column "), error

    # Page options are still checked before unknown source names.
    unknown = dict(query, sources=["web", "unsupported"], scrapeOptions={})
    assert request("search", unknown, status=422)["error"] == "scrapeOptions requires web as the sole source"


def check_ignored_tracking(query):
    # Ordinary direct searches ignore tracking fields, whatever their value.
    want = request("search", query, token="reader")["data"]
    body = json.dumps(query)[:-1]
    for value in ("null", "1e999", r'"\ud800"', '{"a":1,"a":2}', "[]"):
        raw = f'{body},"origin":{value},"integration":{value}}}'
        assert request("search", raw.encode(), token="reader")["data"] == want, value


class SearxngStub(BaseHTTPRequestHandler):
    """Record each query and return the reply set by the test."""

    def do_GET(self):
        url = urlsplit(self.path)
        self.server.queries.append((url.path, parse_qs(url.query), dict(self.headers)))
        status, reply = self.server.reply
        self.send_response(status)
        if status == 302:
            self.send_header("Location", "/elsewhere")
        self.end_headers()
        self.wfile.write(reply if isinstance(reply, bytes) else json.dumps(reply).encode())

    def log_message(self, *args):
        pass


def check_recent_search(searxng):
    # No publication date is stored locally. A term found in the local index
    # must still come from SearXNG when tbs is set.
    query = dict(query="checkpoint", limit=2, tbs="qdr:w")
    hits = [dict(url=f"https://example.org/{i}", title=f"T{i}", content=f"C{i}", engine="x") for i in range(3)]
    hits.insert(1, dict(url="javascript:alert(1)", title="bad", content=None))
    searxng.reply = 200, dict(results=hits, unresponsive_engines=[])
    result = request("search", query, token="reader")
    assert result["data"] == {"web": [
        dict(url="https://example.org/0", title="T0", description="C0", position=1),
        dict(url="https://example.org/1", title="T1", description="C1", position=2)]}, result
    assert result["fallbackUsed"] is True and result["creditsUsed"] == 0
    (path, sent, headers), = searxng.queries
    assert path == "/search"
    assert sent == dict(q=["checkpoint"], format=["json"], time_range=["week"]), sent
    assert "Authorization" not in headers, headers
    searxng.queries.clear()
    assert reader_searches() == 1, "the search was not counted"
    request("search", dict(query, lang="ja_JP"), token="reader")
    assert searxng.queries.pop()[1]["language"] == ["ja-JP"]

    for tbs, period in (("qdr:d", "day"), ("qdr:m", "month"), ("qdr:y", "year")):
        body = dict(query, tbs=tbs, mode="external", lang="JA", country="JP", sources=[{"type": "web"}],
                    includeDomains=[], excludeDomains=[])
        assert request("search", body, token="reader")["fallbackUsed"] is False
        sent = searxng.queries.pop()[1]
        assert sent["time_range"] == [period] and sent["language"] == ["ja-JP"], sent

    for bad in (dict(tbs="qdr:h"), dict(tbs="qdr:w2"), dict(tbs="week"), dict(tbs=""), dict(tbs=None),
                dict(mode="local"), dict(mode="local_only"), dict(mode="hybrid"), dict(mode="local_first"),
                dict(sources=["news"]), dict(sources=["web", "news"]), dict(scrapeOptions={}),
                dict(includeDomains=["example.org"]), dict(excludeDomains=["example.org"]),
                dict(query="!local_index checkpoint"), dict(query="!wikipedia_index checkpoint"),
                dict(limit=11), dict(query=" "), dict(lang="bogus")):
        request("search", dict(query, **bad), status=422)
    request("search", query, token="invalid", status=401)
    request("search", dict(query, sources=["web", "alexandria"]), token="reader", status=403)
    assert not searxng.queries, searxng.queries

    # Losing the upstream must not look like a search without matches.
    blocked = [["google cse", "CAPTCHA"]]
    for reply in ((500, {}), (302, b""), (200, b"not json"), (200, {}), (200, b" " * (3 << 20)),
                  (200, dict(results=[], unresponsive_engines=blocked))):
        searxng.reply = reply
        error = request("search", query, token="reader", status=502)["error"]
        assert error == "Date-limited search is unavailable", error
        assert len(searxng.queries) == 1, "the request was repeated"
        searxng.queries.clear()
    searxng.reply = 200, dict(results=[], unresponsive_engines=[])
    assert request("search", query, token="reader")["data"] == {"web": []}
    searxng.reply = 200, dict(results=hits, unresponsive_engines=blocked)
    assert len(request("search", query, token="reader")["data"]["web"]) == 2
    searxng.queries.clear()
    searxng.server_close()
    searxng.shutdown()
    request("search", query, token="reader", status=502)


def check_recent_stays_local(searxng):
    # A server pinned to local data must refuse even an explicit external mode.
    searxng.queries.clear()
    for extra in ({}, {"mode": "auto"}, {"mode": "external"}):
        request("search", dict(query="checkpoint", tbs="qdr:w", **extra), token="reader", status=422)
    assert not searxng.queries, searxng.queries


def check():
    request("search", {"query": "fixture"}, marked=True, status=508)
    request("scrape", {"url": "https://example.org/"}, marked=True, status=508)
    query = dict(query="checkpoint", mode="local", limit=2, sources=["web"])
    request("search", query, token="invalid", status=401)
    if "--firecrawl-sdk" in sys.argv[2:]:
        check_sdk_search()
    check_search_permissions(query)
    check_exchange_refusal(query)
    check_ordinary_domain_tools(query)
    check_ignored_tracking(query)
    before = reader_searches()
    result = request("search", query, token="reader")
    assert reader_searches() == before + 1
    assert result["data"]["web"][0]["url"].endswith("/wiki/Recovery") and result["creditsUsed"] == 0
    check_search_deadline(query)
    timed = request("search", dict(query, timeout=15000), token="reader")
    assert timed["data"]["web"] == result["data"]["web"] and not timed["fallbackUsed"], timed
    for timeout in (0, -1, 300001, 1.5, "15000", True, None):
        request("search", dict(query, timeout=timeout), status=422)
    request("search", dict(query, scrapeOptions={"timeout":15000}), status=422)
    assert request("search", dict(query, lang="en", country="US"))["data"]["web"]
    for mode in ("local", "local_only", "auto"):
        mixed = request("search", dict(query, mode=mode, sources=["web", "news", "images"]))
        assert mixed["data"]["web"] == result["data"]["web"], mixed
        assert mixed["data"]["news"] == mixed["data"]["images"] == [], mixed
        assert mixed["fallbackUsed"] is False, mixed
    typed = dict(query, sources=[{"type": "web"}], origin="python-sdk@4.63.0", integration="test")
    cli = dict(query, sources=[{"type": "web"}], ignoreInvalidURLs=False,
               toolDetail="compact", domainTools=False, enrichment=False)
    assert request("search", cli, token="reader")["data"] == result["data"]
    tracked = dict(cli, origin={"ignored": True}, integration=[])
    assert request("search", tracked, token="reader")["data"] == result["data"]
    assert request("search", dict(typed, scrapeOptions={}), token="reader")["data"] == result["data"]
    assert request("search", dict(typed, sources=[{"type": "web"}] * 2))["data"] == result["data"]
    objects = [{"type": name} for name in ("images", "news", "web")]
    assert request("search", dict(typed, sources=objects))["data"] == mixed["data"]
    request("search", dict(query, sources=["news"]), token="reader", status=400)
    request("search", dict(typed, sources=[{"type": "news"}]), token="reader", status=400)
    for sources in (None, [], [None], {}, [{}], [["web"]], {"type": "web"}, [{"type": None}],
                    [{"type": "Web"}], [{"Type": "web"}], [{"type": "web", "Type": "news"}],
                    [{"type": "web", "tbs": "qdr:d"}], [{"type": "news", "filters": []}],
                    [{"type": "web"}, "images"], ["news", {"type": "web"}], objects * 2,
                    ["news", "other"], [{"type": "news"}, {"type": "other"}]):
        request("search", dict(query, sources=sources), token="reader", status=422)
    for sources in (objects, [{"type": "news"}], [{"type": "web"}] * 2):
        request("search", dict(query, sources=sources, scrapeOptions={}), status=422)
    for body in (br'{"query":"q","mode":"local","sources":[{"type":"news","type":"web"}]}',
                 br'{"query":"q","mode":"local","scrapeOptions":{"formats":[{"type":"html","ty\u0070e":"markdown"}]}}',
                 br'{"query":"q","mode":"local","enrichment":true,"enrichm\u0065nt":false}',
                 br'{"query":"q","mode":"local","sources":[{"type":"web","ty\u0070e":"web"}]}',
                 br'{"query":"q","mode":"local","sources":null,"sourc\u0065s":["web"]}'):
        assert request("search", body, status=422)["error"]
    request("search", dict(query, unsupported=True), status=422)
    request("search", dict(query, scrapeOptions={"formats":["unsupported"]}), status=422)
    request("extract", dict(urls=["https://example.org/"], prompt="title", schema={}), token="reader", status=400)
    request("agent", dict(urls=["https://example.org/"], prompt="title"), token="reader", status=400)
    public = "https://books.toscrape.com/"
    private = "http://127.0.0.1/"
    legacy = base + "/v1/scrape"
    request(legacy, dict(url=public), token="invalid", status=401)
    request(legacy, dict(url=public), token="reader", status=400)
    request(legacy, dict(url=private), status=422)
    sdk = dict(onlyMainContent=True, removeBase64Images=True, fastMode=False,
               blockAds=True, storeInCache=True, maxAge=14400000,
               formats=["markdown"], mobile=False)
    defaults = dict(query, ignoreInvalidURLs=False, asyncScraping=False, highlights=False)
    options = dict(sdk, skipTlsVerification=False, waitFor=0, actions=[])
    for search in (dict(query, scrapeOptions={}), dict(query, scrapeOptions={"formats": []}),
                   defaults, dict(defaults, scrapeOptions=dict(options, formats=[]))):
        plain = request("search", search, token="reader")
        assert plain["data"]["web"] == result["data"]["web"] and not plain["fallbackUsed"], plain
    request("search", dict(defaults, scrapeOptions=options), token="reader", status=400)
    request("search", dict(defaults, sources=["web", "news"], scrapeOptions={}), status=422)
    for key in ("ignoreInvalidURLs", "asyncScraping", "highlights", "domainTools", "enrichment"):
        for value in (True, None, 0, "false"):
            error = request("search", dict(query, **{key: value}), status=422)["error"]
            assert key in error and "scrape option" not in error.lower(), error
    for value in ("full", "Compact", None, False, {"compact": None}):
        request("search", dict(query, toolDetail=value), status=422)
    request("search", dict(query, alexandria=False), status=422)
    markdown = {"type": "markdown"}
    for formats in ([None], [["markdown"]], [{"type": "html"}], [dict(markdown, extra=False)],
                    ["markdown", markdown], [markdown, markdown], [{"Type": "markdown"}]):
        request("search", dict(query, scrapeOptions={"formats": formats}), token="reader", status=422)
    request("scrape", dict(url=public, formats=[markdown]), token="reader", status=422)
    for opts in (None, [], dict(onlyMainContent=None), dict(actions=[{"type": "click"}]),
                 dict(actions=None), dict(waitFor=1), dict(unknown=False),
                 dict(waitFor=None), dict(waitFor="0"), dict(waitFor=False),
                 dict(formats=["markdown", "markdown"]), dict(skipTlsVerification=True),
                 dict(skipTlsVerification=None), dict(formats=None), dict(onlyMainContent=False)):
        request("search", dict(query, scrapeOptions=opts), token="reader", status=422)
    request("scrape", dict(sdk, url=public), token="reader", status=400)
    request("scrape", dict(sdk, url=public, storeInCache=False), token="reader", status=400)
    empty = dict(query, query="unindexedtestxyz", scrapeOptions=sdk)
    assert request("search", empty)["data"]["web"] == []
    assert request("search", dict(empty, timeout=300000))["data"]["web"] == []
    for key in ("removeBase64Images", "fastMode", "blockAds", "mobile"):
        changed = dict(sdk, **{key: not sdk[key]})
        request("scrape", dict(changed, url=public), token="reader", status=422)
        request("search", dict(empty, scrapeOptions=changed), status=422)
    render = dict(url=public, formats=["rawHtml"], onlyMainContent=False,
                  timeout=11000, maxAge=0, skipTlsVerification=False)
    request("scrape", render, token="reader", status=400)
    for forbidden in [dict(maxAge=-1), dict(timeout=0), dict(skipTlsVerification=True)]:
        request("scrape", dict(render, **forbidden), status=422)
    request("scrape", dict(url=public), token="reader", status=400)
    request("scrape", dict(url=public, unknown=True), status=422)
    request("scrape", dict(url=private), status=422)
    request("browser", dict(url=public), token="reader", status=400)
    request("browser/id/execute", dict(code="example"), status=422)
    request("map", dict(url=public), token="reader", status=400)
    request("map", dict(url=public, ignoreQueryParameters=False, origin="cli", integration="test"),
            token="reader", status=400)
    request("map", [public, 5, "", "include", False, False, "local", False, True, None, None],
            token="reader", status=422)
    for value in (True, None, 0, "false"):
        error = request("map", dict(url=public, ignoreQueryParameters=value), token="reader", status=422)["error"]
        assert "ignoreQueryParameters" in error and "scrape option" not in error.lower(), error
    duplicate = br'{"url":"https://example.org","ignoreQueryParameters":true,"ignoreQuery\u0050arameters":false}'
    assert request("map", duplicate, token="reader", status=422)["error"]
    request("crawl", dict(url=private), status=422)
    request("batch/scrape", dict(urls=[private]), status=422)
    request("crawl", dict(url=public, ignoreRobotsTxt=True), status=422)
    request("batch/scrape", dict(urls=[public], formats=["html"]), status=422)
    request("scrape", dict(url=public, formats=[]), token="reader", status=422)
    request("batch/scrape", dict(urls=[public], waitFor=0), token="reader", status=422)
    request("crawl", dict(url=public, scrapeOptions={"skipTlsVerification": False}), token="reader", status=422)

    # A completed owner-bound checkpoint makes pagination deterministic offline.
    job = "1" * 32
    folder = Path(root, job)
    folder.mkdir()
    (folder/"state").write_text(json.dumps(dict(owner="",frontier=[],seen=[],depth=0,limit=2,
        paths=[],index=False,progress=dict(job_id=job,status="completed",processed=2,indexed=0,
        errors=0,message=""))))
    for i in range(2):
        (folder/str(i)).write_text(json.dumps(dict(url=public+str(i),markdown=f"Book {i}",status="ok")))
    request("crawl/" + job, token="reader", status=422)
    result = request("crawl/" + job + "?limit=1")
    assert result["status"] == "completed" and result["completed"] == 2
    assert not {"createdAt", "completedAt", "duration"}.intersection(result)
    assert result["data"][0]["markdown"] == "Book 0"
    page = request(result["next"])
    assert page["data"][0]["metadata"]["sourceURL"] == public+"1" and "next" not in page
    state = json.loads((folder / "state").read_text())
    state["progress"].update(created_at_ms=1704067200331, completed_at_ms=1704067200991)
    (folder / "state").write_text(json.dumps(state))
    for path in ("crawl", "batch/scrape"):
        timed = request(f"{path}/{job}?limit=1")
        for part in (timed, request(timed["next"])):
            assert part["createdAt"] == "2024-01-01T00:00:00.331Z"
            assert part["completedAt"] == "2024-01-01T00:00:00.991Z"
            assert part["duration"] == 0.66
        request(f"{path}/{job}", token="reader", status=422)
    request("crawl/" + job, method="DELETE")
    if "--live" in sys.argv:
        assert "A Light in the Attic" in request("scrape", dict(sdk, url=public))["data"]["markdown"]
        raw = request("scrape", render)["data"]
        assert "A Light in the Attic" in raw["rawHtml"]
        metadata = raw["metadata"]
        assert metadata["url"] == public and metadata["statusCode"] == 200
        assert metadata["contentType"].lower().startswith("text/html")
        waited = request("scrape", dict(render, waitFor=50))["data"]
        assert "A Light in the Attic" in waited["rawHtml"]
        assert waited["metadata"]["statusCode"] == 200
        assert waited["metadata"]["contentType"].lower().startswith("text/html")
        old = request(legacy, dict(url=public, maxAge=3600000))["data"]
        assert "A Light in the Attic" in old["markdown"]
        assert metadata["scrapeId"] and metadata["scrapeId"] != old["metadata"]["scrapeId"]
        request("scrape", dict(render, timeout=1), status=504)
        page = request("scrape", dict(url=public, formats=["markdown","rawHtml","links"]))["data"]
        assert "A Light in the Attic" in page["markdown"] and "<html" in page["rawHtml"]
        assert page["metadata"]["sourceURL"] == public and len(page["links"]) > 1
        mapped = request("map", dict(url=public,limit=4))
        assert len(mapped["links"]) == 4 and mapped["links"][0]["url"].startswith(public)
        for path, args in [("crawl",dict(url=public,limit=1,maxDiscoveryDepth=0)),
                           ("batch/scrape",dict(urls=[public],formats=["markdown"]))]:
            job = request(path,args)
            assert job["url"] == base+"/v2/"+path+"/"+job["id"]
            for _ in range(50):
                result = request(job["url"])
                if result["status"] != "scraping":
                    break
                time.sleep(.4)
            assert result["status"] == "completed", result
            assert result["completedAt"] >= result["createdAt"] and result["duration"] >= 0
            assert "A Light in the Attic" in result["data"][0]["markdown"]
        if os.getenv("XYZ_BROWSER_URL"):
            actions = [{"type":"click","selector":"li.next a"}]
            data = request("scrape", dict(url=public,actions=actions))["data"]
            assert "page-2" in data["metadata"]["url"], data
            sid = request("scrape", dict(url=public,keepSession=True))["data"]["metadata"]["scrapeId"]
            path = f"scrape/{sid}/interact"
            try:
                assert "page-2" in request(path, dict(actions=actions))["data"]["url"]
            finally:
                request(path,method="DELETE")
            request(path, dict(actions=[]),status=422)


SETTINGS = """
[server]
base_url="{base}"
[mcp]
auth_token="admin"
[[mcp.agents]]
name="reader"
token="reader"
tools=["search","get_job_status","get_job_results"]
"""
# An unused external engine, so that the server is not local-only.
ENGINE = """
[[engines]]
name="unused"
engine="json_engine"
shortcut="unused"
categories=["general"]
search_url="http://127.0.0.1:1/?q={query}"
results_query="results"
url_query="url"
title_query="title"
"""


@contextmanager
def server(root, searxng, extra=""):
    Path(root, "settings.toml").write_text(SETTINGS.format(base=base) + extra)
    proc = subprocess.Popen([Path(sys.argv[1]).resolve(), "serve", "--profile", "clean",
                             "--config", "settings.toml", "--port", str(port)],
                            cwd=root, env=dict(os.environ, XYZ_TOOLS="full", XYZ_ALLOW_FETCH="1",
                                               XYZ_JOB_DIR=root, XYZ_MCP_TOKEN="admin",
                                               XYZ_SEARXNG_URL=f"http://127.0.0.1:{searxng.server_port}/"))
    try:
        for _ in range(100):
            try:
                urlopen(base + "/healthz", timeout=1).close()
                break
            except OSError:
                time.sleep(.05)
        yield
    finally:
        proc.terminate()
        proc.wait(timeout=10)


with tempfile.TemporaryDirectory() as root, socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    base = f"http://127.0.0.1:{port}"
    Path(root, "settings.toml").write_text(SETTINGS.format(base=base))
    fixture(Path(root), Path(sys.argv[1]).resolve())
    searxng = ThreadingHTTPServer(("127.0.0.1", 0), SearxngStub)
    searxng.queries, searxng.reply = [], (500, {})
    threading.Thread(target=searxng.serve_forever, args=(.02,), daemon=True).start()
    with server(root, searxng):
        check()
        check_recent_stays_local(searxng)
    with server(root, searxng, '[search]\nmode="local_only"\n' + ENGINE):
        check_recent_stays_local(searxng)
    with server(root, searxng, ENGINE):
        check_recent_search(searxng)
    print("v2 compatibility OK")
