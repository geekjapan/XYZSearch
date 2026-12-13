#!/usr/bin/env bash
# Run only against disposable workers. See docs/scenarios.md.
set -euo pipefail
cd "$(dirname "$0")/.."
binary="${CARGO_TARGET_DIR:-target}/debug/xyzsearch"
[[ -x "$binary" && -x "$(dirname "$binary")/rustxng-wikidump" ]] || {
  echo 'Run cargo build --locked --bins first' >&2
  exit 1
}
export XYZ_BROWSER_URL="${XYZ_BROWSER_URL:-http://127.0.0.1:3100}"
short="${XYZ_TEST_EXPIRY_URL:-http://127.0.0.1:3101}"
export RUST_LOG="${RUST_LOG:-error}"
unset PYTHONOPTIMIZE XYZ_MCP_TOKEN XYZ_ALLOW_INDEX XYZ_WEBHOOK_URL
# The browser worker has no health route. A 404 on / still means HTTP is ready.
probe=(curl --silent --show-error --retry 10 --retry-all-errors --retry-delay 1 --max-time 3)
for url in "$XYZ_BROWSER_URL" "$short"; do
  "${probe[@]}" "$url/" >/dev/null
done
"${probe[@]}" --fail --json '{"schema":{}}' http://127.0.0.1:8090/validate >/dev/null

failed=()
run_suite() {
  echo "== $*"
  python3 "tools/$1.py" "${@:2}" || failed+=("$1")
}
run_suite test_browser_backend "$short" --expiry
run_suite test_browser_backend "$XYZ_BROWSER_URL"
run_suite test_interact "$binary"
run_suite test_v2 "$binary" --live
run_suite test_llm_extract "$binary"
run_suite test_monitor "$binary" --live
run_suite test_web_agent "$binary"
run_suite test_workflows "$binary"
if (( ${#failed[@]} )); then
  echo "Failed suites: ${failed[*]}" >&2
  exit 1
fi
