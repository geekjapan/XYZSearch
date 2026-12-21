# SPDX-License-Identifier: AGPL-3.0-or-later
"""Compare the worker and an optional, separately compiled upstream probe on synthetic rows."""
import argparse
from importlib.util import module_from_spec, spec_from_file_location
import json
import math
from pathlib import Path
import subprocess
import sys
import time

ROW, FIELD = "article.card", "b.sale"


def card(fields, sku="T42", style="card", name="茶葉"):
    return f'<article class="{style}" data-sku="{sku}"><h2>{name}</h2>{fields}</article>'


def price(value="¥250", style="updated"):
    return f'<b class="{style}" itemprop="price">{value}</b>'


BEFORE = card(price("¥210", "sale"))
OTHER = card(price("¥900", "sale"), "N71", "other", "関連商品")
CASES = [
    ("unchanged", BEFORE, "¥210"),
    ("class", card(price()), "¥250"),
    ("nested", card(f"<div>{price()}</div>"), "¥250"),
    ("similar-added", OTHER + card(price()), "¥250"),
    ("row-moved", OTHER + card(price(), style="product"), "¥250"),
    ("removed", card(""), None),
    ("row-removed", OTHER, None),
    ("embedded-item", card(OTHER), None),
    ("different-role", card('<b itemprop="tax">¥210</b>'), None),
    ("tie", card(f"<div>{price()}</div><div>{price('¥199')}</div>"), None),
    ("near-tie", card(price() + price("¥209")), None),
    ("wrong-type", card(price("Unavailable")), None),
]


def run_python(extract, adaptive, samples):
    args = dict(syntax="css", selector=ROW, fields={"price":FIELD}, schema={})
    if adaptive:
        args["model"] = extract(**args, html=BEFORE, capture=True)["model"]
    for _, page, _ in CASES:
        def run():
            rows = extract(**args, html=page)["rows"]
            return rows[0]["values"]["price"] if len(rows) == 1 else None

        expected = run()
        timings, cpu = [], []
        for _ in range(samples):
            cpu_start = time.process_time_ns()
            start = time.perf_counter_ns()
            value = run()
            timings.append(time.perf_counter_ns() - start)
            cpu.append(time.process_time_ns() - cpu_start)
            assert value == expected
        yield {"value":expected, "ns":timings, "cpu":cpu}


def run_upstream(binary, samples):
    data = dict(before=BEFORE, row=ROW, field=FIELD, pages=[page for _, page, _ in CASES], samples=samples)
    result = subprocess.run([binary.resolve()], input=json.dumps(data), text=True,
                            stdout=subprocess.PIPE, check=True, timeout=60, env={})
    return [json.loads(line) for line in result.stdout.splitlines()]


def p95(timings):
    return sorted(timings)[math.ceil(len(timings)*.95)-1] / 1000


def summary(name, records):
    recovered = held = errors = 0
    times, cpu = [], []
    for (case, _, target), record in zip(CASES, records, strict=True):
        found = record["value"]
        state = "held" if found is None else "correct" if found == target else "wrong"
        recovered += case != "unchanged" and state == "correct"
        held += found is None
        errors += state == "wrong"
        times.extend(record["ns"])
        cpu.extend(record.get("cpu", []))
        print(f"{name:10} {case:15} {state:7} p95_us={p95(record['ns']):.1f}")
        if name == "plain":
            assert state != "wrong", case
        if name == "adaptive":
            assert found == target, case
    process = f" cpu_p95_us={p95(cpu):.1f}" if cpu else ""
    print(f"{name:10} recovered={recovered}/4 held={held}/{len(CASES)} "
          f"wrong={errors} p95_us={p95(times):.1f}{process}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--samples", type=int, default=50)
    parser.add_argument("--upstream", type=Path, help="Binary compiled from upstream.rs.")
    parser.add_argument("--baseline", type=Path, help="Trusted local copy of the earlier worker.py.")
    args = parser.parse_args()
    if args.samples < 1:
        parser.error("expected positive samples")
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "deploy/extractor"))
    import worker

    if args.baseline:
        spec = spec_from_file_location("baseline", args.baseline)
        baseline = module_from_spec(spec)
        spec.loader.exec_module(baseline)
        summary("baseline", run_python(baseline.extract, False, args.samples))
    summary("plain", run_python(worker.extract, False, args.samples))
    summary("adaptive", run_python(worker.extract, True, args.samples))
    if args.upstream:
        summary("upstream", run_upstream(args.upstream, args.samples))
