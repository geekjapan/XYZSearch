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
if [[ "${DB_ENGINES:-0}" == 1 ]]; then
  cargo test --locked --features db-engines
fi
if [[ "${FIREFOX_TEST:-0}" == 1 ]]; then
  (cd tools/page-renderer && npm test)
  cargo test --locked --test source_resolution rendered_noindex_is_not_cached -- --ignored
  cargo test --locked --lib mcp::recent::policy_tests::access::rendered_routes_share_a_session -- --ignored --exact --nocapture
  cargo test --locked --test rendered_pages --test scrape_api -- --ignored --test-threads=1
  cargo test --locked --test access_pages -- --ignored --exact visibility_uses_computed_styles_without_rewriting_a_rendered_snapshot
fi
cargo test --locked --lib auto_falls_back_on_timeout_and_unavailable_index -- --ignored
if [[ -n "${FIRECRAWL_SDK_PYTHON:-}" ]]; then
  "$FIRECRAWL_SDK_PYTHON" tools/test_sdk_trial.py
  cargo test --locked --test sdk_lifecycle python_sdk_lifecycle -- --ignored --nocapture
fi
cargo build --locked --bins
export RUST_LOG=error
binary="${CARGO_TARGET_DIR:-target}/debug/xyzsearch"
python3 tools/test_agent.py "$binary"
python3 tools/test_mcp_interop.py --binary "$binary"
if python3 -c 'import sys; sys.exit(sys.version_info < (3, 11))'; then
  python3 -m unittest discover -s sdk/python/tests
  for source in manual developer system php dotnet boost rustdoc; do
    python3 "tools/test_${source}_archives.py"
  done
  python3 -m unittest discover -s tools -p 'test_scale*.py'
  python3 tools/test_exercise_retirement.py
  cargo test --locked --example revisit
  if python3 -c 'import numpy, usearch.index' 2>/dev/null; then
    python3 tools/test_local_vectors.py
  fi
  python3 tools/test_index_standby.py "$(dirname "$binary")/rustxng-index"
else
  echo "Skipped Python SDK checks (requires Python 3.11+)" >&2
fi
if python3 -c 'import yaml' 2>/dev/null; then
  python3 tools/test_openapi.py
  python3 tools/test_generate_clients.py
else
  echo "Skipped OpenAPI checks (install PyYAML)" >&2
fi
if [[ "${TYPESCRIPT_TEST:-0}" == 1 ]]; then
  (cd sdk/typescript && npm run typecheck && npm test)
fi
python3 tools/test_themes.py "$binary"
python3 tools/test_browser_policy.py
python3 tools/test_access.py "$binary"
if [[ -n "${FIRECRAWL_SDK_PYTHON:-}" ]]; then
  "$FIRECRAWL_SDK_PYTHON" tools/test_v2.py "$binary" --firecrawl-sdk
else
  python3 tools/test_v2.py "$binary"
fi
python3 tools/test_compare_firecrawl.py
python3 -m unittest discover -s tools -p test_measure_latency.py
python3 tools/test_retirement.py
python3 tools/test_evaluate_search.py
python3 tools/test_quality_gate.py
python3 tools/test_eval_extended.py
python3 tools/test_eval_vectors.py
python3 tools/test_vector_search.py "$binary"
python3 tools/test_python_docs.py
python3 tools/test_measure_routes.py
python3 tools/test_archive_policy.py
python3 tools/test_python_archives.py
python3 tools/test_index_update.py "$(dirname "$binary")/rustxng-index"
python3 tools/test_index_release.py "$(dirname "$binary")/rustxng-index"
if command -v go >/dev/null; then
  (cd deploy/cutover && go test ./... && go vet ./...)
else
  echo "Skipped optional cutover proxy checks (requires Go 1.23+)" >&2
fi
if [[ "${CAPTURE_TEST:-0}" == 1 ]]; then
  NODE_PATH="${NODE_PATH:-$PWD/tools/page-renderer/node_modules}" node --test deploy/capture/sessions.test.cjs deploy/capture/accessibility.test.cjs
  NODE_PATH="${NODE_PATH:-$PWD/tools/page-renderer/node_modules}" cargo test --locked --test admin_dashboard -- --ignored --exact files::render_admin_dashboard --nocapture
fi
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
validate_compose() {
  XYZ_IMAGE=local-test XYZ_REPORT_SHA256=check XYZ_UID=1000 XYZ_GID=1000 XYZ_CODE="$PWD" XYZ_BIN_DIR=/tmp/bin \
    XYZ_PREVIOUS=/tmp/prior XYZ_SELECTION=/tmp/selection XYZ_OUTPUT=/tmp/output \
    "$@" -f deploy/trial/scale.yaml config -q
  "$@" --profile extraction --profile ai config -q
  XYZ_RELEASE=check XYZ_LIVE_SETTINGS=/tmp/xyzsearch.toml XYZ_PUBLIC_ORIGIN=http://127.0.0.1:18081 \
    "$@" -f compose.yaml -f deploy/cutover/azure.yaml --profile extraction config -q
}
if [[ -n "${COMPOSE_BIN:-}" ]]; then
  validate_compose "$COMPOSE_BIN"
elif command -v docker >/dev/null; then
  validate_compose docker compose
else
  echo "Skipped Compose validation (set COMPOSE_BIN to a Compose v2 executable)" >&2
fi
