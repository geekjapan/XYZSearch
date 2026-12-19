"""Exercise the shipped stdio binary without contacting any web provider."""
import json, os, subprocess, sys, tempfile
from pathlib import Path

def send(method, params, i=None):
    msg = dict(jsonrpc="2.0", method=method, params=params)
    if i is not None:
        msg["id"] = i
    print(json.dumps(msg), file=client.stdin, flush=True)
    if i is not None:
        for line in client.stdout:
            answer = json.loads(line)
            if answer.get("id") == i:
                assert "result" in answer, answer
                return answer["result"]
        raise RuntimeError("MCP exited")

def call(name, **args):
    return send("tools/call", dict(name=name, arguments=args), 3)

with tempfile.TemporaryDirectory() as tmp:
    binary = Path(sys.argv[1]).resolve()
    for permitted in ("0", "1"):
        with subprocess.Popen([binary, "mcp", "--profile", "clean", "--tools", "full"],
                env=dict(os.environ, XYZ_ALLOW_FETCH=permitted, XYZ_JOB_DIR=tmp,
                         XYZ_X_BEARER_TOKEN="", XYZ_REDDIT_TOKEN="", XYZ_YOUTUBE_API_KEY=""),
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as client:
            send("initialize", dict(protocolVersion="2025-06-18", capabilities={},
                clientInfo=dict(name="test",version="1")), 1)
            send("notifications/initialized", {})
            names = {t["name"] for t in send("tools/list", {}, 2)["tools"]}
            print(sorted(names))
            assert {"search","search_maps","search_and_read","crawl_site","batch_scrape","get_job_results"} <= names
            assert call("crawl_site",url="http://127.0.0.1/")["isError"]
            assert call("get_job_results",job_id="../../etc/passwd")["isError"]
            if permitted == "0":
                assert call("crawl_site",url="https://example.org")["isError"]
            sources = ["reddit", "youtube", "x", "web", "news", "github", "hackernews"]
            report = call("research_sources", query="Rust", mode="external",
                          sources=sources)["structuredContent"]
            assert report["insufficient_period"] and not report["timeline"]
            for source in sources:
                assert report["comparison"][source]["warning"] == "external_disabled", report
            client.stdin.close()
    with subprocess.Popen([binary, "mcp", "--tools", "full"], cwd=tmp,
            env=dict(os.environ, XYZ_X_BEARER_TOKEN="", XYZ_REDDIT_TOKEN="", XYZ_YOUTUBE_API_KEY=""),
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as client:
        send("initialize", dict(protocolVersion="2025-06-18", capabilities={},
            clientInfo=dict(name="test", version="1")), 1)
        send("notifications/initialized", {})
        sources = ["reddit", "youtube", "x"]
        report = call("research_sources", query="Rust", mode="external", sources=sources)["structuredContent"]
        for source in sources:
            assert report["comparison"][source]["warning"] == "missing_credentials", report
        client.stdin.close()
