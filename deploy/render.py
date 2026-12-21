"""Render an HTML page checked by the native reader via capture or Firecrawl v2."""
import base64
from contextlib import suppress
import json
import os
from pathlib import Path
import re
import secrets
import sys
import time
import urllib.error
import urllib.request

DOCUMENTS = Path("/run/xyz-render")
RENDER_TIMEOUT_SECONDS = 15


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


class DocumentUnavailable(Exception):
    """A classified document must not trigger the static fallback."""


def raise_for_access(reply):
    status = reply.get("statusCode")
    challenged = reply.get("challenged") is True
    if isinstance(status, int) and (challenged or status in (401, 403, 429, 451)):
        raise DocumentUnavailable(status, challenged)


def post(endpoint, params, max_bytes, key=None, *, firecrawl=False):
    request = urllib.request.Request(endpoint, data=json.dumps(params).encode(),
                                     headers={"Content-Type": "application/json"})
    if firecrawl:
        request.add_header("X-XYZSearch-Firecrawl", "1")
    if key:
        request.add_header("Authorization", "Bearer " + key)
    client = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
    try:
        with client.open(request, timeout=13) as response:
            return json.loads(response.read(max_bytes * 3))
    except urllib.error.HTTPError as error:
        if error.code == 502 and params.get("renderOnly"):
            reply = json.loads(error.read(1024))
            if reply.get("error") == "Document unavailable":
                raise_for_access(reply)
        raise


def reclaim_expired_documents():
    cutoff = time.time() - 2 * RENDER_TIMEOUT_SECONDS
    with os.scandir(DOCUMENTS) as entries:
        for entry in entries:
            with suppress(FileNotFoundError):
                if (re.fullmatch(r"[a-f0-9]{32}", entry.name)
                        and entry.is_file(follow_symlinks=False)
                        and entry.stat(follow_symlinks=False).st_mtime < cutoff):
                    os.unlink(entry.path)


def post_capture(endpoint, params, page):
    headers = page.get("initial_response")
    created = None
    try:
        if (params.get("autoSnapshot") and endpoint == "http://capture:3000/session/scrape"
                and isinstance(headers, dict)):
            with suppress(OSError):
                reclaim_expired_documents()
                path = DOCUMENTS / secrets.token_hex(16)
                fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
                created = path
                with os.fdopen(fd, "w", encoding="utf-8") as stream:
                    json.dump({"url": page["url"], "html": page["html"], "headers": headers},
                              stream, ensure_ascii=False)
                path.chmod(0o644)
                params["initialDocument"] = path.name
        return post(endpoint, params, page["max_bytes"])
    finally:
        if created is not None:
            with suppress(OSError):
                created.unlink()


def render(page, env, metadata=None):
    html = page["html"]
    mode = env.get("XYZ_RENDER", "auto")
    if mode == "off":
        return html
    auto_snapshot = html is not None and mode == "auto"
    # Older callers do not send Rust's decision about readable content.
    if auto_snapshot and not page.get("needs_render"):
        if not re.search(r"<script\b", html, re.I):
            return html
        visible = re.sub(r"<(head|script|style|noscript)\b[^>]*>.*?</\1\s*>", "", html, flags=re.I | re.S)
        if len("".join(re.sub(r"<[^>]*>", "", visible).split())) >= 200:
            return html
    policy = None
    if page.get("check_navigation"):
        print(json.dumps({"type": "navigate"}), flush=True)
        policy = json.loads(sys.stdin.readline())
    if env.get("XYZ_RENDER_URL"):
        endpoint = env["XYZ_RENDER_URL"].rstrip("/") + "/session/scrape"
        params = {"url": page["url"], "owner": "renderer", "renderOnly": True,
                  "actions": [{"type": "wait", "milliseconds": 500}]}
        if policy is not None:
            params["robotsPolicy"] = policy
        if auto_snapshot:
            params["autoSnapshot"] = True
        reply = post_capture(endpoint, params, page)
        raise_for_access(reply)
        if reply["url"] != page["url"] or not 200 <= reply["statusCode"] < 300:
            raise ValueError("Capture did not serve the checked URL")
        if metadata is not None:
            tags = reply.get("xRobotsTag", [])
            if not isinstance(tags, list) or not all(isinstance(tag, str) for tag in tags):
                raise ValueError("Invalid capture robots headers")
            metadata["xRobotsTag"] = tags
            layout = reply.get("layout")
            if isinstance(layout, str) and len(layout) <= min(128 * 1024, page["max_bytes"] // 3):
                metadata["layout"] = layout
        rendered = reply["html"]
    else:
        endpoint = env["FIRECRAWL_URL"].rstrip("/") + "/v2/scrape"
        params = {"url": page["url"], "formats": ["rawHtml"], "timeout": 11000, "maxAge": 0,
                  "onlyMainContent": False, "skipTlsVerification": False}
        if html is not None:
            params["waitFor"] = 500
        reply = post(endpoint, params, page["max_bytes"], env.get("FIRECRAWL_API_KEY"), firecrawl=True)
        raise_for_access(reply.get("data", {}).get("metadata", {}))
        if not reply["success"]:
            raise ValueError("Firecrawl rendering failed")
        if html is None:
            metadata = reply["data"]["metadata"]
            if metadata["url"] != page["url"] or not 200 <= metadata["statusCode"] < 300:
                raise ValueError("Firecrawl did not serve the checked URL")
        rendered = reply["data"]["rawHtml"]
    if not rendered or len(rendered.encode()) > page["max_bytes"]:
        raise ValueError("invalid renderer response")
    return rendered


if __name__ == "__main__":
    try:
        metadata = {"xRobotsTag": []}
        body = render(json.loads(sys.stdin.readline()), os.environ, metadata)
        print(json.dumps({"type": "html", "body": base64.b64encode(body.encode()).decode(),
                          **metadata}))
    except DocumentUnavailable as error:
        print(json.dumps({"type": "blocked", "status_code": error.args[0], "challenged": error.args[1]}))
    except Exception:
        backend = "Capture" if os.environ.get("XYZ_RENDER_URL") else "Firecrawl"
        print(json.dumps({"type": "error", "message": backend + " rendering failed"}))
