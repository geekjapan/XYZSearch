"""RustXNG page renderer protocol to Firecrawl v2. Input URLs already passed the native page reader."""
import base64
import json
import os
import re
import sys
import urllib.request


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def render(page, env):
    html = page["html"]
    mode = env.get("XYZ_RENDER", "auto")
    if mode == "off":
        return html
    if html is not None and mode == "auto":
        if not re.search(r"<script\b", html, re.I):
            return html
        visible = re.sub(r"<(head|script|style|noscript)\b[^>]*>.*?</\1\s*>", "", html, flags=re.I | re.S)
        if len("".join(re.sub(r"<[^>]*>", "", visible).split())) >= 200:
            return html
    endpoint = env["FIRECRAWL_URL"].rstrip("/") + "/v2/scrape"
    params = {"url": page["url"], "formats": ["rawHtml"], "timeout": 11000,
              "onlyMainContent": False, "skipTlsVerification": False}
    if html is None:
        params["maxAge"] = 0
    else:
        params["waitFor"] = 500
    request = urllib.request.Request(endpoint, data=json.dumps(params).encode(),
                                     headers={"Content-Type": "application/json"})
    if env.get("FIRECRAWL_API_KEY"):
        request.add_header("Authorization", "Bearer " + env["FIRECRAWL_API_KEY"])
    client = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
    with client.open(request, timeout=13) as response:
        reply = json.loads(response.read(page["max_bytes"] * 3))
    if html is None:
        metadata = reply["data"]["metadata"]
        if metadata["url"] != page["url"] or not 200 <= metadata["statusCode"] < 300:
            raise ValueError("Firecrawl did not serve the checked URL")
    rendered = reply["data"]["rawHtml"]
    if not reply["success"] or not rendered or len(rendered.encode()) > page["max_bytes"]:
        raise ValueError("invalid Firecrawl response")
    return rendered


if __name__ == "__main__":
    try:
        body = render(json.loads(sys.stdin.readline()), os.environ)
        print(json.dumps({"type": "html", "body": base64.b64encode(body.encode()).decode()}))
    except Exception:
        print(json.dumps({"type": "error", "message": "Firecrawl rendering failed"}))
