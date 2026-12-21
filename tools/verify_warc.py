# SPDX-License-Identifier: AGPL-3.0-or-later
"""Exercise the local WARC command using synthetic and approved distribution data."""
import argparse
from datetime import datetime, timedelta, timezone
import gzip
import hashlib
import json
import math
from pathlib import Path
import statistics
import subprocess
import tempfile
import time
from zipfile import ZipFile

from python_docs import Article


def synthetic():
    now = datetime.now(timezone.utc)
    for name, html in [
        ("guide", "<article><h1>Guide</h1><p>JSON stores structured data.</p></article>"),
        ("data", "<article><p><a href='/JSON'>データの形式</a></p></article>"),
    ]:
        yield {
            "url": "https://example.org/" + name,
            "origin": {
                "kind": "http", "status": 200, "robots_allowed": True,
                "headers": [["Content-Type", "text/html"], ["X-Ignored", "OMITTED-HEADER"]],
            },
            "fetched_at": now.isoformat(),
            "rights": "owned",
            "retain_until": (now + timedelta(minutes=10)).isoformat(),
            "body": html,
        }


def python_manuals(args):
    # Check the original two approved ZIP members against the existing conversion.
    with (args.python_dir / "python.jsonl").open(encoding="utf-8") as stream:
        pages = {}
        for line in stream:
            doc = json.loads(line)
            if doc["url"].endswith("/library/json.html"):
                pages[doc["lang"]] = doc
    for lang in ("en", "ja"):
        page = pages[lang]
        source = args.python_dir / (lang + ".zip")
        if source.stat().st_size > 80 * 1024 * 1024:
            raise ValueError("unexpected ZIP size")
        with ZipFile(source) as archive:
            path = "library/json.html"
            info = archive.getinfo("python-3.15-docs-html/" + path)
            if info.file_size > 2 * 1024 * 1024 or Article().extract(archive.read(info), lang, path) != page:
                raise ValueError("unverified JSON manual conversion")
        with source.open("rb") as stream:
            checksum = hashlib.file_digest(stream, "sha256").hexdigest()
        yield {
            "url": page["url"],
            "origin": {
                "kind": "distribution",
                "url": page["url"].replace(path, "archives/python-3.15-docs-html.zip"),
                "sha256": checksum,
                "media_type": "text/plain",
            },
            "fetched_at": args.fetched_at,
            "rights": "licensed",
            "retain_until": args.retain_until,
            "body": page["body"],
        }


def check_warc(path, rows):
    from warcio.archiveiterator import ArchiveIterator

    expected = ["metadata", *("response" if row["origin"]["kind"] == "http" else "resource" for row in rows)]
    actual = []
    with path.open("rb") as stream:
        for record in ArchiveIterator(stream, check_digests="raise"):
            payload = record.content_stream().read()
            if record.digest_checker.passed is not True:
                raise ValueError("record digest validation failed")
            if actual and payload != rows[len(actual)-1]["body"].encode():
                raise ValueError("payload differs from approved input")
            actual.append(record.rec_type)
    if actual != expected:
        raise ValueError("unexpected record type or count")
    return len(actual)


def exercise(args, rows, root):
    binary = args.binary.resolve()
    vault = root / "archive"
    trace = root / "network.trace"

    def invoke(action, *values, raw=None, prefix=(), reject=False):
        result = subprocess.run(
            [*prefix, binary, "warc", action, vault, *values],
            cwd=root, env={"PATH": "/usr/bin:/bin"}, input=raw or b"",
            capture_output=True, timeout=20,
        )
        if reject:
            if result.returncode != 1 or result.stdout or b"WARC" not in result.stderr:
                raise ValueError("archive damage was not rejected cleanly")
            return None
        result.check_returncode()
        return json.loads(result.stdout)

    inputs = json.dumps(rows, ensure_ascii=False).encode()
    saved = invoke("record", "--allow-storage", "text-v1", "JSON", raw=inputs)
    key = saved["id"]
    (path,) = vault.iterdir()
    packed = path.read_bytes()
    expanded = gzip.decompress(packed)
    if b"OMITTED-HEADER" in expanded:
        raise ValueError("header leak")
    view = invoke("inspect", key)
    if len(view["records"]) != len(rows):
        raise ValueError("incomplete archive")
    report = {"records": len(rows), "body_bytes": sum(len(row["body"].encode()) for row in rows),
              "warc_bytes": len(expanded), "gzip_bytes": len(packed)}
    if args.warcio:
        report["verified_warc_records"] = check_warc(path, rows)
    for version in ("text-v1", "markdown-v1"):
        def replay(prefix=()):
            return invoke("replay", key, version, "JSON", prefix=prefix)
        before = replay()
        if version == "text-v1" and before["changes"]:
            raise ValueError("same-version difference")
        if version == "markdown-v1" and len(rows) > 2:
            for key_name in ("text_digest", "rank", "quote"):
                if not any(key_name in row for row in before["changes"]):
                    raise ValueError(f"missing expected {key_name} change")
        durations = []
        for _ in range(args.samples):
            start = time.perf_counter_ns()
            rerun = replay()
            durations.append((time.perf_counter_ns() - start) / 1e6)
            if rerun != before:
                raise ValueError("unstable replay")
        durations.sort()
        measurement = {
            "changed_records": len(before["changes"]),
            "median_ms": round(statistics.median(durations), 3),
            "p95_ms": round(durations[math.ceil(args.samples * .95)-1], 3),
        }
        if args.trace:
            replay(["strace", "-f", "-qq", "-e", "trace=%network", "-o", trace])
            if trace.read_bytes():
                raise ValueError("unexpected network syscall")
            measurement["network_calls"] = 0
            rss = root / "rss"
            replay(["/usr/bin/time", "-f", "%M", "-o", rss])
            measurement["max_rss_kib"] = int(rss.read_text())
        report[version] = measurement
    if path.read_bytes() != packed:
        raise ValueError("replay changed the archive")
    path.write_bytes(packed[:-1])
    invoke("replay", key, "text-v1", "JSON", reject=True)
    if not invoke("delete", key)["deleted"] or list(vault.iterdir()):
        raise ValueError("failed to delete damaged archive")
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--allow-storage", action="store_true", required=True)
    parser.add_argument("--samples", type=int, default=20)
    parser.add_argument("--trace", action="store_true", help="Requires strace and GNU time")
    parser.add_argument("--warcio", action="store_true", help="Check with the optional warcio package")
    parser.add_argument("--python-dir", type=Path, help="Approved Python 3.15 ZIPs and python.jsonl")
    parser.add_argument("--fetched-at", help="RFC 3339 time of the two distribution downloads")
    parser.add_argument("--retain-until", help="RFC 3339 limit approved for both manuals")
    args = parser.parse_args()
    if args.python_dir and not (args.fetched_at and args.retain_until):
        parser.error("supply --fetched-at and --retain-until for approved manuals")
    if not 1 <= args.samples <= 1000:
        parser.error("expected 1 to 1000 samples")
    rows = list(synthetic())
    if args.python_dir:
        rows.extend(python_manuals(args))
    with tempfile.TemporaryDirectory() as work:
        print(json.dumps(exercise(args, rows, Path(work)), indent=2))


if __name__ == "__main__":
    main()
