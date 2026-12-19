"""Rebuild a tiny offline index and search it before and after recovery."""
import bz2
from functools import partial
from http.server import HTTPServer, SimpleHTTPRequestHandler
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
from threading import Thread
import time
from urllib.parse import urlencode
from urllib.request import Request, urlopen


def check_rustxng_sdk(origin, headers):
    if sys.version_info < (3, 11):
        return
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "sdk" / "python"))
    try:
        from rustxng import RustXNGClient
    finally:
        sys.path.pop(0)

    expected = "https://en.wikipedia.org/wiki/Recovery"
    with RustXNGClient(origin, headers=headers, timeout=5) as client:
        for mode in ("local", "local_only", "auto"):
            result = client.search("復旧試験", mode=mode, include_evidence=True)
            assert result.results[0].url == expected and result.evidence, result
            assert result.extra["fallback_used"] is False, result
        options = dict(max_queries=1, max_sources=1, depth=1, max_requests=1)
        report = client.research("checkpoint", **options)
        assert not report.llm_used and report.sources[0].url == expected, report
        events = list(client.research_stream("復旧試験", **options))
        assert events[-1]["event"] == "done", events
        assert events[-1]["data"]["sources"][0]["url"] == expected, events


def fixture(root, server):
    directory = root / "fixture"
    directory.mkdir()
    part = directory / "fixture-pages-articles-multistream1.xml-p1p1.bz2"
    article = """<page>
<title>Recovery</title>
<ns>0</ns>
<text>復旧試験 走る is the sample title. A checkpoint saves the current state to support restarting the local index after an interruption.</text>
</page>"""
    part.write_bytes(bz2.compress(article.encode()))
    handler = partial(SimpleHTTPRequestHandler, directory=str(directory))
    with HTTPServer(("127.0.0.1", 0), handler) as http:
        Thread(target=http.serve_forever, daemon=True).start()
        try:
            subprocess.run([server.with_name("rustxng-wikidump"), "--index", root / "index-docs",
                            "--min-bytes", "0", "--base-url", f"http://127.0.0.1:{http.server_port}/"],
                           timeout=15, check=True, env=dict(os.environ, NO_PROXY="127.0.0.1", no_proxy="127.0.0.1"))
        finally:
            http.shutdown()


def search(root, server, *, initialize=False):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    origin = f"http://127.0.0.1:{port}"
    config = root / "settings.private.toml"
    config.write_text('[mcp]\nhttp = true\nauth_token = "local-test"\n')
    proc = subprocess.Popen([server, "serve", "--profile", "clean", "--bind", "127.0.0.1",
                             "--port", str(port), "--config", config], cwd=root,
                            env=dict(os.environ, XYZ_JOB_DIR=str(root / ".xyz-jobs"),
                                      XYZ_TOOLS="full", XYZ_EMBED_MODEL="offline-test",
                                      XYZ_LLM_URL=origin + "/unavailable", XYZ_QDRANT_URL=origin,
                                      NO_PROXY="127.0.0.1", no_proxy="127.0.0.1"))
    try:
        for _ in range(100):
            try:
                urlopen(origin + "/healthz", timeout=1).close()
                break
            except OSError:
                time.sleep(.05)
        headers = {"Content-Type": "application/json", "Authorization": "Bearer local-test"}
        endpoint = origin + "/api/v1/themes"
        if initialize:
            theme = dict(name="資料", keywords=["search"], seeds=["https://example.org"],
                         max_pages=1, max_depth=0, per_host=1)
            body = json.dumps(dict(action="save", theme=theme)).encode()
            urlopen(Request(endpoint, data=body, headers=headers), timeout=5).close()
        with urlopen(Request(endpoint, headers=headers), timeout=5) as response:
            assert json.load(response)[0]["theme"]["name"] == "資料"
        check_rustxng_sdk(origin, headers)
        queries = ["checkpoint", "復旧試験"]
        if os.getenv("XYZ_MECAB_BIN"):
            queries.append("走った")
        for word in queries:
            url = origin + "/api/v1/search?" + urlencode({"mode": "local", "q": word})
            with urlopen(url, timeout=5) as response:
                result = json.load(response)
            assert not result["fallback_used"], result
            assert result["results"][0]["url"] == "https://en.wikipedia.org/wiki/Recovery", result
            # The local server answers 404 for this fixture's embedding endpoint.
            semantic = Request(origin + "/api/v1/tools/semantic_search",
                               data=json.dumps({"query": word}).encode(), headers=headers)
            with urlopen(semantic, timeout=10) as response:
                fallback = json.load(response)
            assert fallback["warning"].startswith("Keyword results only."), fallback
            assert fallback["results"][0]["url"] == result["results"][0]["url"]
    finally:
        proc.terminate()
        proc.wait(timeout=10)


def backup(*args, succeeds=True):
    result = subprocess.run([sys.executable, Path(__file__).with_name("backup.py"), *args],
                            timeout=10, text=True, capture_output=True)
    assert (result.returncode == 0) == succeeds, (args, result.stderr)


def main(server):
    with tempfile.TemporaryDirectory() as tmp:
        source = Path(tmp, "source")
        snapshot = Path(tmp, "snapshot")
        restored = Path(tmp, "restored")
        source.mkdir()
        fixture(source, server)
        search(source, server, initialize=True)
        (source / ".env").write_text("TOKEN=test")
        latest = Path(".xyz-jobs", "themes", "資料", "latest")
        (source / latest).write_text("a" * 32)
        os.utime(source / latest, (1672531200, 1672531200))
        backup("create", source, snapshot)
        backup("verify", snapshot)
        assert not (snapshot / "settings.private.toml").exists()
        assert not (snapshot / ".env").exists()
        backup("restore", snapshot, restored)
        backup("restore", snapshot, restored, succeeds=False)
        assert (restored / latest).stat().st_mtime == 1672531200
        search(restored, server)
        result = subprocess.check_output([server.with_name("rustxng-index"), "search",
                                          "--index", restored / "index-docs", "checkpoint"], text=True)
        assert "1 hits" in result, result
        broken = Path(tmp, "broken")
        (snapshot / "index-docs" / "meta.json").write_text("damaged")
        backup("verify", snapshot, succeeds=False)
        backup("restore", snapshot, broken, succeeds=False)
        (source / "index-docs" / "private").symlink_to(source / ".env")
        backup("create", source, broken, succeeds=False)
        assert not broken.exists()
        print("offline restore and bilingual local search OK")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve())
