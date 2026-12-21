"""Live HTTP checks for the isolated capture container using Playwright's TodoMVC demo."""
import http.client
import json
import sys
import time
import urllib.error
import urllib.request


BASE = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:3100"
DEMO = "https://demo.playwright.dev/todomvc/"


def demo_policy():
    """The direct worker smoke test only supports an unrestricted demo host."""
    connection = http.client.HTTPSConnection("demo.playwright.dev", timeout=10)
    try:
        connection.request("GET", "/robots.txt", headers={"User-Agent": "rustxng"})
        response = connection.getresponse()
        mitigation = response.getheader("cf-mitigated") or ""
        if (
            response.getheader("Content-Range")
            or response.status not in (200, 204, 404, 410)
            or any(value.strip().lower() == "challenge" for value in mitigation.split(","))
        ):
            raise RuntimeError("Could not verify the demo site's robots.txt")
        if response.status == 200:
            content = response.read(500 * 1024 + 1)
            if len(content) > 500 * 1024:
                raise RuntimeError("The demo site's robots.txt is too large")
            for line in content.decode("utf-8-sig").splitlines():
                rule = line.partition("#")[0].strip()
                if not rule:
                    continue
                name, separator, value = rule.partition(":")
                field = name.strip().lower()
                if separator and field in ("user-agent", "allow", "sitemap"):
                    continue
                if separator and field in ("disallow", "crawl-delay") and not value.strip():
                    continue
                raise RuntimeError("The demo host now requires the full Rust policy checker")
    finally:
        connection.close()
    return {"origin": "https://demo.playwright.dev", "rules": [], "delayMs": 0}


def call(operation, status=200, owner="alice", **params):
    if params.get("url") == DEMO and status == 200:
        params["robotsPolicy"] = demo_policy()
    request = urllib.request.Request(
        BASE + "/session/" + operation,
        data=json.dumps(dict(params, owner=owner)).encode(),
        headers={"Content-Type": "application/json"},
    )
    try:
        response = urllib.request.urlopen(request, timeout=40)
    except urllib.error.HTTPError as error:
        response = error
    with response:
        assert response.status == status, (operation, response.status, response.read(200))
        result = json.load(response)
    if status != 200:
        assert result["error"]
    return result


if __name__ == "__main__":
    if "--expiry" in sys.argv[2:]:
        # Run against a worker configured with XYZ_BROWSER_TTL_MS=1000 and MAX_CONCURRENT_PAGES=1.
        first = call("create", url=DEMO)
        call("create", 503, url=DEMO)
        time.sleep(1.5)
        call("interact", 404, id=first["id"], actions=[])
        assert "TodoMVC" in call("scrape", url=DEMO, actions=[])["title"]
        print("Expiry released capacity")
        sys.exit(0)

    call("create", 403, url="http://127.0.0.1/")
    session = call("create", url=DEMO)
    assert session["url"].split("#")[0] == DEMO and "TodoMVC" in session["title"]
    sid = session["id"]
    edit = [
        {"type": "wait", "selector": ".new-todo"},
        {"type": "click", "selector": ".new-todo"},
        {"type": "write", "text": "XYZSearch session"},
        {"type": "press", "key": "Enter"},
        {"type": "wait", "milliseconds": 50},
        {"type": "scroll", "direction": "down"},
        {"type": "scrape"},
    ]
    try:
        call("interact", 404, owner="bob", id=sid, actions=[])
        call("close", 404, owner="bob", id=sid)
        for invalid in [
            [{"type": "evaluate", "script": "0"}],
            [{"type": "wait", "milliseconds": 10000}],
            [{"type": "press", "key": "Meta+Enter"}],
            [{"type": "click", "selector": "input", "files": []}],
            [{"type": "scrape"}] * 13,
        ]:
            call("interact", 400, id=sid, actions=invalid)
        edited = call("interact", id=sid, actions=edit)
        assert edited["id"] == sid and "XYZSearch session" in edited["html"]
        assert "XYZSearch session" in call("interact", id=sid, actions=[])["html"]
        other = call("scrape", owner="", url=DEMO, actions=[])
        assert "id" not in other and "XYZSearch session" not in other["html"]
    finally:
        assert call("close", id=sid)["closed"]
    call("close", 404, id=sid)
    call("interact", 404, id=sid, actions=[])
    single = call("scrape", url=DEMO, actions=edit)
    assert "id" not in single and "XYZSearch session" in single["html"]
    print("Browser sessions, isolation and ephemeral actions passed")
