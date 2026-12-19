#!/usr/bin/env bash
# Reproduce the local checks before a direct merge into main.
set -euo pipefail
cd "$(dirname "$0")/.."
command -v pdftotext >/dev/null || { echo "Install poppler-utils" >&2; exit 1; }
for tool in curl bzip2; do
  command -v "$tool" >/dev/null || { echo "Install $tool" >&2; exit 1; }
done
cargo fmt --all --check
cargo test --locked
cargo test --locked --lib auto_falls_back_on_timeout_and_unavailable_index -- --ignored
cargo build --locked --bins
export RUST_LOG=error
binary="${CARGO_TARGET_DIR:-target}/debug/xyzsearch"
python3 tools/test_agent.py "$binary"
python3 tools/test_themes.py "$binary"
python3 tools/test_access.py "$binary"
python3 tools/test_v2.py "$binary"
python3 tools/test_compare_firecrawl.py
python3 tools/test_monitor.py "$binary"
python3 tools/test_documents.py "$binary"
python3 tools/test_documents.py "$binary" --missing-python
if command -v tesseract >/dev/null && tesseract --list-langs 2>/dev/null | grep -qx eng; then
  python3 tools/test_documents.py "$binary" --ocr
fi
XYZ_MECAB_BIN="${XYZ_MECAB_BIN:-$(command -v mecab || true)}" python3 tools/test_restore.py "$binary"
if [[ -n "${BROWSER_PYTHON:-}" ]]; then
  "$BROWSER_PYTHON" tools/test_browser.py "$binary"
fi
python3 -m unittest discover -s deploy
if [[ -n "${EXTRACT_PYTHON:-}" ]]; then
  "$EXTRACT_PYTHON" -m unittest discover -s deploy/extractor
fi
if [[ "${LOAD_TEST:-0}" == 1 ]]; then
  cargo test --locked --test integration local_search_100k -- --ignored --nocapture
fi
if [[ -n "${COMPOSE_BIN:-}" ]]; then
  "$COMPOSE_BIN" --profile extraction --profile ai config -q
elif command -v docker >/dev/null; then
  docker compose --profile extraction --profile ai config -q
else
  echo "Skipped Compose validation (set COMPOSE_BIN to a Compose v2 executable)" >&2
fi
