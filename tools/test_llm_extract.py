"""Exercise stdio MCP against public sample pages, a local model fixture and a real schema validator."""
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Thread


URLS = ["https://books.toscrape.com/", "https://quotes.toscrape.com/"]
SCHEMA = {"type": "array", "minItems": 2, "items": {"type": "object", "required": ["name"],
          "properties": {"name": {"type": "string"}}}}


class Chat(BaseHTTPRequestHandler):
    def do_POST(self):
        assert self.path == "/v1/chat/completions"
        assert self.headers["Authorization"] == "Bearer local-only"
        messages = json.loads(self.rfile.read(int(self.headers["Content-Length"])))["messages"]
        body = json.loads(messages[-1]["content"])
        assert body["schema"] == SCHEMA
        pages = body["pages"]
        assert [page["url"] for page in pages] == URLS
        assert "Books to Scrape" in pages[0]["title"] and "Quotes to Scrape" in pages[1]["title"]
        assert "A Light in the Attic" in pages[0]["markdown"]
        assert "Albert Einstein" in pages[1]["markdown"]
        self.server.calls += 1
        result = [{"name": "A Light in the Attic"}, {"name": "Albert Einstein"}]
        if body["prompt"] == "invalid":
            result[1]["name"] = 17
        text = "not JSON" if body["prompt"] == "malformed" else json.dumps(result)
        data = json.dumps({"choices": [{"message": {"content": text}}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(data)


@contextmanager
def client(root, port, *, enabled=True, direct=True):
    config = Path(root, "settings.toml")
    config.write_text(f"""[research]
enabled = {json.dumps(enabled)}
api_key = "local-only"
base_url = "http://127.0.0.1:{port}/v1"
model = "local-fixture"
""")
    binary = Path(sys.argv[1]).resolve()
    command = [binary, "mcp", "--tools", "full", "--profile", "clean", "--config", config]
    env = dict(os.environ, XYZ_ALLOW_FETCH=str(int(direct)), XYZ_JOB_DIR=root,
               XYZ_EXTRACTOR_URL="http://127.0.0.1:8090")
    with subprocess.Popen(command, cwd=root, env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, text=True) as process:
        def send(method, params, i=None):
            msg = dict(jsonrpc="2.0", method=method, params=params)
            if i is not None:
                msg["id"] = i
            print(json.dumps(msg), file=process.stdin, flush=True)
            if i is not None:
                for line in process.stdout:
                    reply = json.loads(line)
                    if reply.get("id") == i:
                        assert "result" in reply, reply
                        return reply["result"]
                raise RuntimeError("MCP exited")

        def call(prompt="names", schema=SCHEMA, urls=URLS):
            args = dict(urls=urls, schema=schema, prompt=prompt)
            return send("tools/call", dict(name="extract_llm", arguments=args), 3)
        try:
            send("initialize", dict(protocolVersion="2025-06-18", capabilities={},
                 clientInfo=dict(name="test", version="1")), 1)
            send("notifications/initialized", {})
            assert "extract_llm" in {t["name"] for t in send("tools/list", {}, 2)["tools"]}
            yield call
        finally:
            process.stdin.close()


with tempfile.TemporaryDirectory() as root, HTTPServer(("127.0.0.1", 0), Chat) as server:
    server.calls = 0
    Thread(target=server.serve_forever, daemon=True).start()
    with client(root, server.server_port, enabled=False) as call:
        assert call()["isError"]
    with client(root, server.server_port, direct=False) as call:
        assert call()["isError"]
    with client(root, server.server_port) as call:
        assert call(schema={"$ref": "https://example.invalid/schema"})["isError"]
        assert call(urls=[URLS[0], "http://127.0.0.1/"])["isError"]
        assert server.calls == 0
        result = call()
        assert not result.get("isError"), result
        result = result["structuredContent"]
        assert result["sources"] == URLS
        assert result["data"][1]["name"] == "Albert Einstein"
        assert call("invalid")["isError"]
        assert call("malformed")["isError"]
        assert server.calls == 3
    server.shutdown()
    print("LLM extraction, nested schemas, source provenance and access checks passed")
