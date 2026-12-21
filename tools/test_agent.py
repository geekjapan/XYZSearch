"""Check the shipped MCP binary offline, with an optional public sample."""
import argparse
import json
import os
import subprocess
import tempfile
import time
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
                # Do not include tool content, headers or user data in failure logs.
                assert "result" in answer, "MCP request failed"
                return answer["result"]
        raise RuntimeError("MCP exited")

def call(name, **args):
    return send("tools/call", dict(name=name, arguments=args), 3)

def check_public_sample(permitted):
    sample = "https://example.com/"
    started = time.monotonic()
    result = call("resolve_source", input=sample)["structuredContent"]
    elapsed = round((time.monotonic() - started) * 1000)
    if not permitted:
        assert result["scope"] == "unavailable"
        assert result["error_kind"] == "fetch_required"
        assert not result.get("source_url") and not result.get("text")
        print(f"public sample search_only scope=unavailable reason=fetch_required mcp_calls=1 elapsed_ms={elapsed}")
        return
    if result["scope"] != "body":
        # Only the reader's classification is safe to report.
        kind = result.get("error_kind")
        reason = kind if kind in {"robots", "fetch", "challenge", "login_required", "rate_limited",
                                  "not_found", "timeout", "access_denied", "body", "upstream"} else "unknown"
        raise AssertionError(f"public sample unavailable reason={reason} elapsed_ms={elapsed}")
    assert result["discovery_url"] == result["source_url"] == sample
    assert result["retrieved_at"] and result["text"].strip()
    assert result["source_kind"] == "page" and result["error_kind"] is None
    print(f"public sample fetch scope=body attribution=verified mcp_calls=1 elapsed_ms={elapsed}")


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("binary", type=Path)
parser.add_argument("--public-sample", action="store_true",
                    help="Read the fixed example.com home page once through the MCP reader.")
args = parser.parse_args()
with tempfile.TemporaryDirectory() as tmp:
    binary = args.binary.resolve()
    # Keep credentials, paid-provider flags, hooks and local settings out of this process.
    env = {"PATH": os.defpath, "HOME": tmp, "XYZ_JOB_DIR": tmp, "RUST_LOG": "off"}
    for permitted in ("0", "1"):
        with subprocess.Popen([binary, "mcp", "--profile", "clean", "--tools", "full"],
                cwd=tmp, env=dict(env, XYZ_ALLOW_FETCH=permitted),
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as client:
            send("initialize", dict(protocolVersion="2025-06-18", capabilities={},
                clientInfo=dict(name="test",version="1")), 1)
            send("notifications/initialized", {})
            names = {t["name"] for t in send("tools/list", {}, 2)["tools"]}
            assert "resolve_source" in names
            caps = call("get_capabilities")["structuredContent"]
            assert caps["direct_fetch"] == (permitted == "1")
            if args.public_sample:
                check_public_sample(permitted == "1")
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
                assert report["comparison"][source]["warning"] == "external_disabled"
                assert report["comparison"][source]["requests"] == 0
            client.stdin.close()
    with subprocess.Popen([binary, "mcp", "--tools", "full"], cwd=tmp,
            env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as client:
        send("initialize", dict(protocolVersion="2025-06-18", capabilities={},
            clientInfo=dict(name="test", version="1")), 1)
        send("notifications/initialized", {})
        sources = ["reddit", "youtube", "x"]
        report = call("research_sources", query="Rust", mode="external", sources=sources)["structuredContent"]
        for source in sources:
            assert report["comparison"][source]["warning"] == "missing_credentials"
            assert report["comparison"][source]["requests"] == 0
            elapsed = report["comparison"][source]["elapsed_ms"]
            assert type(elapsed) is int and elapsed >= 0
            print(f"official {source} unverified reason=missing_credentials requests=0 elapsed_ms={elapsed}")
        client.stdin.close()
