"""Run a local decision fixture against real Chromium through authenticated XYZSearch tools."""
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
from threading import Thread
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen


BOOKS = "https://books.toscrape.com/"
TRAVEL = BOOKS + "catalogue/category/books/travel_2/index.html"
DEMO = "https://demo.playwright.dev/todomvc/"


class Model(BaseHTTPRequestHandler):
    def do_POST(self):
        assert self.path == "/v1/chat/completions"
        assert self.headers["Authorization"] == "Bearer fixture"
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert body["response_format"]["type"] == "json_schema"
        variants = body["response_format"]["json_schema"]["schema"]["oneOf"]
        assert all(v["additionalProperties"] is False for v in variants)
        assert 1 <= body["max_tokens"] <= 1024
        messages = body["messages"]
        assert "untrusted" in messages[0]["content"]
        assert "session_id" not in messages[1]["content"]
        request = json.loads(messages[1]["content"])
        page = request["page"]
        self.server.calls.append(page["url"])
        goal = request["goal"]
        evidence = page["evidence"]
        assert "markdown" not in page and len(evidence) <= 12
        assert sum(len(e["text"]) for e in evidence) <= 2400
        allowed = variants[0]["properties"]["evidence_id"]["enum"]
        assert allowed == [e["id"] for e in evidence]
        finish = {"action": "finish", "evidence_id": allowed[0]}
        if goal == "invalid":
            decision = {"action": "execute", "code": "0"}
        elif goal in ("repeat", "loop"):
            if request["actions_remaining"] == 0:
                assert not page["controls"]
                decision = {"action": "abstain"}
            else:
                decision = {"action": "scroll", "direction": "up" if request["steps"] else "down"}
        elif goal in ("bad id", "wrong answer", "repair"):
            if request.get("retry"):
                assert not page["controls"] and len(evidence) <= 5
                decision = finish if goal == "repair" else dict(finish, evidence_id=999999)
            elif goal == "bad id":
                decision = dict(finish, evidence_id=999999)
            else:
                decision = dict(finish, answer="Unrelated text XYZSearch")
        elif page["url"] == BOOKS and not request["steps"]:
            decision = {"action": "wait"}
        elif page["url"] == BOOKS:
            assert any("A Light in the Attic" in e["text"] for e in evidence)
            assert [c["label"] for c in page["controls"]] == ["Travel"]
            link = page["controls"][0]
            decision = {"action": "click", "control": link["control"]}
        elif page["url"] == TRAVEL:
            heading = next(e for e in evidence if e["kind"] == "heading")
            decision = dict(finish, evidence_id=heading["id"])
        else:
            assert page["url"].startswith(DEMO)
            decision = {"action": "write", "control": 0, "text": "private"}
        body = json.dumps({"choices": [{"message": {"content": json.dumps(decision)}}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(body)


def invoke(goal, *, url=BOOKS, limit=3, path="/api/v1/tools/browser_agent",
           status=200, token="admin"):
    args = (dict(urls=[url], prompt=goal, maxSteps=limit) if path == "/v2/agent"
            else dict(url=url, goal=goal, max_steps=limit))
    req = Request(base + path, json.dumps(args).encode(),
                  {"Content-Type": "application/json", "Authorization": "Bearer " + token})
    try:
        res = urlopen(req, timeout=140)
    except HTTPError as error:
        res = error
    with res:
        result = json.load(res)
        assert res.status == status, (res.status, str(result)[:500])
        return result


def check():
    invoke("Travel", token="restricted", status=422)
    invoke("Travel", url="http://127.0.0.1/", status=422)
    invoke("Travel", limit=0, status=422)
    assert not model.calls
    result = invoke("Select Travel on the homepage", path="/v2/agent")["data"]
    assert result["status"] == "completed" and result["answer"] == "Travel", result
    assert result["sources"] == [BOOKS, TRAVEL] and model.calls == [BOOKS, BOOKS, TRAVEL], result
    assert result["quote"] == "Travel" and len(result["steps"]) == 2
    assert result["evidence_id"] == result["evidence"][0]["id"]
    assert "session_id" not in result
    result = invoke("repeat", limit=1)
    assert result["status"] == "step_limit" and len(result["steps"]) == 1
    result = invoke("loop", limit=6)
    assert result["status"] == "unverified" and len(result["steps"]) == 1, result
    for goal in ("bad id", "wrong answer"):
        result = invoke(goal)
        assert result["status"] == "unverified" and result["model_calls"] == 2, result
        assert result["evidence"] and result["answer"] is None and result["quote"] is None
    result = invoke("repair")
    assert result["status"] == "completed" and result["model_calls"] == 2, result
    assert result["answer"] == result["quote"] == result["evidence"][0]["text"]
    calls = len(model.calls)
    result = invoke("このページのタイトルを教えてください", url="https://example.org/")
    assert result["answer"] == result["quote"] == "Example Domain" and result["model_calls"] == 0
    result = invoke("Travel カテゴリーを開き、最初の書籍名を引用してください", limit=1)
    assert result["source_url"] == TRAVEL and len(result["steps"]) == 1
    assert result["answer"] == result["quote"] == "It's Only the Himalayas", result
    assert result["model_calls"] == 0 and len(model.calls) == calls
    invoke("write", url=DEMO, status=422)
    invoke("invalid", status=422)
    assert invoke("Travel")["answer"] == "Travel"
    print("Browser agent passed navigation, evidence, limits, refusal and cleanup")


binary = Path(sys.argv[1]).resolve()
assert os.getenv("XYZ_BROWSER_URL")
with tempfile.TemporaryDirectory() as root, HTTPServer(("127.0.0.1", 0), Model) as model:
    model.calls = []
    Thread(target=model.serve_forever, daemon=True).start()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    base = f"http://127.0.0.1:{port}"
    Path(root, "settings.toml").write_text(f"""
[research]
enabled=true
base_url="http://127.0.0.1:{model.server_port}/v1"
api_key="fixture"
model="fixture"
[mcp]
http=true
auth_token="admin"
[[mcp.agents]]
name="restricted"
token="restricted"
fetch=true
tools=["browser_agent","browser_create","browser_close"]
""")
    server = subprocess.Popen([binary, "serve", "--profile", "clean", "--config", "settings.toml",
                               "--port", str(port)], cwd=root,
                              env=dict(os.environ, XYZ_ALLOW_FETCH="1", XYZ_TOOLS="full", XYZ_JOB_DIR=root))
    try:
        for _ in range(100):
            try:
                urlopen(base + "/healthz", timeout=1).close()
                break
            except OSError:
                time.sleep(.05)
        check()
    finally:
        server.terminate()
        server.wait()
