"""Verify per-agent MCP authentication, tool discovery and job ownership over HTTP."""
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

def rpc(agent, key, method, params, session=None):
    headers={"Content-Type":"application/json", "Authorization":"Bearer "+key,
             "Accept":"application/json, text/event-stream","MCP-Protocol-Version":"2025-06-18"}
    if session:
        headers["Mcp-Session-Id"]=session
    body=dict(jsonrpc="2.0",method=method,params=params)
    if not method.startswith("notifications/"):
        body["id"]=1
    path=f"/agents/{agent}/mcp" if agent else "/mcp"
    req=Request(addr+path, json.dumps(body).encode(),headers=headers)
    try:
        with urlopen(req,timeout=5) as r:
            if r.status==202:
                return None
            for line in r:
                data=line.decode().removeprefix("data: ").strip()
                if data.startswith("{"):
                    msg=json.loads(data)
                    if "id" in msg:
                        return r.headers.get("Mcp-Session-Id"),msg
    except HTTPError as e:
        return e.code
    raise RuntimeError("missing response")

def initialize(name,key):
    return rpc(name,key,"initialize",dict(protocolVersion="2025-06-18",capabilities={},
                                         clientInfo=dict(name="test",version="1")))

binary=Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory() as root:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1",0))
        port=sock.getsockname()[1]
    addr=f"http://127.0.0.1:{port}"
    Path(root,"settings.toml").write_text("""
[mcp]
http=true
auth_token="admin"
[[mcp.agents]]
name="reader"
token="reader-key"
tools=["search","list_jobs","get_job_status"]
[[mcp.agents]]
name="author"
token="author-key"
tools=["list_jobs","get_job_status","get_capabilities"]
""")
    proc=subprocess.Popen([binary,"serve","--profile","clean","--config","settings.toml","--port",str(port)],
        cwd=root,env=dict(os.environ,XYZ_TOOLS="full",XYZ_ALLOW_FETCH="1",XYZ_JOB_DIR=root))
    try:
        for _ in range(100):
            try:
                urlopen(addr+"/healthz",timeout=1).close()
                break
            except OSError:
                time.sleep(.05)
        assert initialize("reader","author-key")==401
        assert initialize("","reader-key")==401
        jid="0"*32
        folder=Path(root,jid)
        folder.mkdir()
        (folder/"state").write_text(json.dumps(dict(owner="author",frontier=[],seen=[],
            depth=0,limit=1,paths=[],index=False,progress=dict(job_id=jid,status="completed",
            processed=1,indexed=0,errors=0,message=""))))
        for name in ("reader","author"):
            key=name+"-key"
            session,_=initialize(name,key)
            assert session
            rpc(name,key,"notifications/initialized",{},session)
            tools=rpc(name,key,"tools/list",{},session)[1]["result"]["tools"]
            names={t["name"] for t in tools}
            assert ("search" in names)==(name=="reader")
            assert "crawl_site" not in names
            def call(tool,**args):
                return rpc(name,key,"tools/call",dict(name=tool,arguments=args),session)[1]["result"]
            assert not call("get_capabilities")["structuredContent"]["direct_fetch"]
            assert len(call("list_jobs")["structuredContent"]["jobs"])==int(name=="author")
            assert bool(call("get_job_status",job_id=jid).get("isError"))==(name=="reader")
        def cli(token, tool, args):
            return subprocess.run([binary,"call",tool,json.dumps(args)], env=dict(os.environ,
                XYZ_SERVER_URL=addr,XYZ_MCP_TOKEN=token),text=True,capture_output=True,timeout=10)
        caps=cli("reader-key","get_capabilities",{})
        assert caps.returncode==0, caps.stderr
        assert sorted(json.loads(caps.stdout)["tools"])==["get_capabilities","get_job_status","list_jobs","search"]
        assert cli("reader-key","get_job_status",{"job_id":jid}).returncode!=0
        assert cli("author-key","get_job_status",{"job_id":jid}).returncode==0
        assert cli("reader-key","crawl_site",{"url":"https://example.org"}).returncode!=0
        assert cli("invalid","get_capabilities",{}).returncode!=0
        def get(path, key):
            try:
                req=Request(addr+path,headers={"Authorization":"Bearer "+key})
                with urlopen(req,timeout=5) as response:
                    return response.status, response.read()
            except HTTPError as error:
                return error.code, None
        for path in ("/api/v1/admin/stats","/stats","/metrics","/api/v1/scrape",
                     "/research", "/api/v1/crawl","/extract", "/map",
                     "/search?q=rust&include_raw_content=true"):
            assert get(path, "reader-key")[0] == 401, path
            assert get(path, "")[0] == 401, path
        assert get("/", "")[0] == 200
        status, payload = get("/api/v1/admin/stats", "admin")
        assert status == 200
        stats = json.loads(payload)
        assert stats["agents"]["reader"]["jobs"] == 0
        assert stats["agents"]["author"]["jobs"] == 1
        assert jid.encode() not in payload and b"author-key" not in payload
        print("per-agent HTTP MCP and CLI/REST isolation OK")
    finally:
        proc.terminate()
        proc.wait(timeout=10)
