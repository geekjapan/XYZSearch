"""Open a single authenticated HTTP MCP session for end-to-end tests."""
import json
from urllib.request import Request, build_opener, ProxyHandler


def mcp_client(origin, token, *, required=None):
    opener = build_opener(ProxyHandler({}))
    headers = {"Accept": "application/json, text/event-stream", "Content-Type": "application/json",
               "MCP-Protocol-Version": "2025-06-18",
               "Authorization": "Bearer " + token}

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
    if required is None:
        required = {"search","crawl_site","deep_research","read_page","extract_rows"}
    assert required <= names

    def call(name, **arguments):
        reply = send("tools/call", dict(name=name, arguments=arguments))
        assert not reply.get("isError"), reply
        return reply["structuredContent"]

    return call
