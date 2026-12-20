"""Generate a private TOML overlay and start XYZSearch."""
import json
import os
from pathlib import Path
import sys
import tempfile


def config(env, *, renderer_python=sys.executable):
    settings = {
        "search": {
            "autocomplete": "",
            "embedding_url": env.get("XYZ_LLM_URL", "") if env.get("XYZ_EMBED_MODEL") else "",
            "embedding_model": env.get("XYZ_EMBED_MODEL", ""),
            "local_index_path": "/data/index-docs",
            "wikipedia_index_path": "/data/index-wikipedia",
            "page_renderer_command": [] if env.get("XYZ_RENDER") == "off" else
            [renderer_python, "/app/render.py"],
            "page_renderer_fallback": "static",
        },
        "mcp": {"http": True, "auth_token": env.get("XYZ_MCP_TOKEN", "")},
    }
    if env.get("XYZ_LLM_MODEL"):
        settings["research"] = {
            "enabled": True,
            "base_url": env["XYZ_LLM_URL"],
            "api_key": env["XYZ_LLM_KEY"],
            "model": env["XYZ_LLM_MODEL"],
        }
    for table, fields in settings.items():
        yield f"[{table}]"
        for key, value in fields.items():
            yield f"{key} = {json.dumps(value, ensure_ascii=False)}"


if __name__ == "__main__":
    path = Path(tempfile.gettempdir()) / "xyzsearch.toml"
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as f:
        print(*config(os.environ), sep="\n", file=f)
    os.replace(f.name, path)
    os.environ["SEARXNG_SETTINGS_PATH"] = str(path)
    os.execvp("xyzsearch", ["xyzsearch", *sys.argv[1:]])
