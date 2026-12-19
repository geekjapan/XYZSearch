"""Exercise persisted monitors over REST. Use --live to establish a public baseline."""
import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("binary", type=Path)
parser.add_argument("--live", action="store_true", help="Check the public page at example.org")
parser.add_argument("--previous-binary", type=Path, help="Create the monitor using this earlier build")
args = parser.parse_args()
binary = args.binary.resolve()
previous = args.previous_binary.resolve() if args.previous_binary else binary
live = args.live


def call(name, token="reader", expected=200, **params):
    request = Request(f"{origin}/api/v1/tools/monitor_{name}", json.dumps(params).encode(),
                      {"Authorization": "Bearer " + token, "Content-Type": "application/json"})
    try:
        response = urlopen(request, timeout=50)
    except HTTPError as error:
        response = error
    with response:
        result = json.load(response)
        assert response.status == expected, (response.status, result)
        return result


with tempfile.TemporaryDirectory() as root:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        origin = f"http://127.0.0.1:{s.getsockname()[1]}"
    config = Path(root, "settings.toml")
    config.write_text("""
[mcp]
auth_token="admin"
[[mcp.agents]]
name="reader"
token="reader"
fetch=true
tools=["monitor_create","monitor_list","monitor_check","monitor_history","monitor_stop"]
[[mcp.agents]]
name="restricted"
token="restricted"
tools=["monitor_create"]
""")
    enabled = config.read_text()
    for run in range(4 if live else 2):
        config.write_text(enabled.replace("fetch=true", "fetch=false") if run == 2 else enabled)
        executable = previous if run == 0 else binary
        proc = subprocess.Popen([executable, "serve", "--profile", "clean", "--config", config,
                                 "--port", origin.split(":")[-1]], cwd=root,
                                env=dict(os.environ, XYZ_ALLOW_FETCH="1", XYZ_TOOLS="full",
                                         XYZ_JOB_DIR=root, XYZ_WEBHOOK_URL=""))
        try:
            for _ in range(100):
                try:
                    urlopen(origin + "/healthz", timeout=1).close()
                    break
                except OSError:
                    time.sleep(.05)
            urls = ["https://example.org/"]
            if run == 0:
                assert call("list")["monitors"] == []
                call("create", token="restricted", expected=422, urls=urls)
                call("create", expected=422, urls=["http://127.0.0.1/"])
                call("create", expected=422, urls=urls, webhook_url="http://127.0.0.1/")
                call("create", expected=422, urls=urls, interval_seconds=1)
                created = call("create", urls=urls, interval_seconds=0)
                key = {"monitor_id": created["monitor_id"]}
                assert call("list", token="admin")["monitors"] == []
                call("history", token="admin", expected=422, **key)
                if live:
                    assert call("check", **key)["status"] == "baseline"
            elif run == 1:
                assert call("list")["monitors"][0]["monitor_id"] == key["monitor_id"]
                if live:
                    assert call("check", **key)["status"] == "unchanged"
                assert not call("stop", **key)["active"]
                call("check", expected=422, **key)
                assert call("history", **key)["changes"] == []
                if live:
                    scheduled = call("create", urls=urls, interval_seconds=60)
                    identifier = {"monitor_id": scheduled["monitor_id"]}
            elif run == 2:
                call("check", expected=422, **identifier)
                assert call("history", **identifier)["monitor"]["last_checked"] is None
            else:
                for _ in range(100):
                    summary = call("history", **identifier)["monitor"]
                    if summary["last_checked"] is not None:
                        break
                    time.sleep(.2)
                assert summary["status"] == "baseline", summary
                assert summary["next_check"] - summary["last_checked"] == 60
                assert not call("stop", **identifier)["active"]
        finally:
            proc.terminate()
            proc.wait()
print("Monitor persistence, permissions and stop passed")
