"""Create the private settings file for a new Firecrawl migration."""
import argparse
import json
import os
from pathlib import Path
import secrets
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from start import config


def token():
    return "xyz_" + secrets.token_hex(32)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("path", type=Path)
    parser.add_argument("hosts", nargs="+", help="Allowed MCP Host authorities including ports")
    args = parser.parse_args()
    search = ["search", "search_news", "search_images"]
    # waitFor uses a temporary browser. The gateway never translates actions or session IDs.
    stateless = search + ["map_site", "scrape_page", "interact"]
    agent = stateless + [
        "read_page", "search_and_read", "deep_research", "research", "extract_rows",
        "get_screenshot", "browser_create", "browser_close", "browser_agent",
        "crawl_site", "batch_scrape", "get_job_status", "get_job_results", "cancel_job",
        "list_jobs", "extract_llm",
    ]
    lines = list(config({"XYZ_MCP_TOKEN": token()}, renderer_python="/usr/bin/python3"))
    lines += [f"allowed_hosts = {json.dumps(args.hosts)}",
              "[outgoing]", "keepalive_expiry = 60.0", "[server]",
              f'secret_key = "{secrets.token_hex(32)}"']
    for name, tools in [("reader", search), ("compat", stateless), ("agent", agent)]:
        lines += ["[[mcp.agents]]", f'name = "{name}"', f'token = "{token()}"',
                  f"tools = {json.dumps(tools)}", "fetch = " + json.dumps(name != "reader")]
    # A redeploy must never rotate the credentials used by live clients.
    with os.fdopen(os.open(args.path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as f:
        print(*lines, sep="\n", file=f)


if __name__ == "__main__":
    main()
