"""Smoke-test the admin endpoints with a disposable offline instance."""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

binary = Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory() as root:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    addr = f"http://127.0.0.1:{port}"
    Path(root, "settings.toml").write_text('[mcp]\nhttp = true\nauth_token = "test-key"\n')
    server = subprocess.Popen([binary,"--profile","clean","--config","settings.toml",
                               "--port",str(port)], cwd=root, env=dict(os.environ, XYZ_JOB_DIR=root))
    try:
        for _ in range(80):
            try:
                assert "テーマ管理" in urlopen(addr+"/themes").read().decode()
                break
            except OSError:
                time.sleep(.05)
        def api(body=None, key="test-key"):
            req=Request(addr+"/api/v1/themes", json.dumps(body).encode() if body else None,
                        headers={"Content-Type":"application/json","Authorization":"Bearer "+key})
            try:
                return json.load(urlopen(req))
            except HTTPError as e:
                return e.code
        assert api(key="wrong")==401
        assert api()==[]
        theme=dict(name="検索", keywords=["Search"], seeds=["https://example.org"],
                   max_pages=10, max_depth=2, per_host=3)
        assert api(dict(action="save", theme=theme))["keywords"]==["search"]
        assert api(dict(action="save", theme=dict(theme,name="別テーマ")))["name"]=="別テーマ"
        assert api(dict(action="save", theme=dict(theme,name="..")))==400
        assert api(dict(action="save", theme=dict(theme,exclude=["example.org"])))==400
        goal=dict(required_terms=["Rust","借用"],min_pages=2,min_gain_percent=15,low_gain_pages=2)
        scoped=dict(theme,restrict_css="main, article",stop_when=goal)
        assert api(dict(action="save",theme=scoped))["stop_when"]["required_terms"]==["rust","借用"]
        assert api(dict(action="save",theme=dict(scoped,restrict_css="[")))==400
        assert api(dict(action="save",theme=dict(scoped,stop_when=dict(goal,required_terms=[]))))==400
        assert api(dict(action="save",theme=dict(scoped,stop_when=dict(goal,min_gain_percent=101))))==400
        assert api(dict(action="save",theme=dict(theme,include_feeds=True,include_sitemaps=True)))["include_feeds"]
        access=dict(readers=["viewer"],managers=["editor"],origins=["https://blog.example.org"])
        isolated=dict(theme,name="isolated",access=access)
        assert api(dict(action="save",theme=isolated))["access"]==access
        assert api(dict(action="save",theme=dict(theme,name="isolated")))==400
        for value in [None,dict(access,unknown=[]),dict(access,origins=["https://example.org/path"]),
                      dict(access,origins=["http://127.0.0.1"]),dict(access,readers=["invalid name"])]:
            assert api(dict(action="save",theme=dict(isolated,name="bad",access=value))) in (400,422)
        assert len(api())==3
        print("themes OK")
    finally:
        server.terminate()
        server.wait(timeout=10)
