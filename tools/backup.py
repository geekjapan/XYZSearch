"""Copy a stopped XYZSearch data directory and check all files with SHA-256."""
import argparse
import hashlib
import json
import os
from pathlib import Path
from contextlib import nullcontext
import stat
import tempfile

ROOTS = {"index-docs", "index-wikipedia", ".xyz-jobs", "jobs"}
MANIFEST = "xyzsearch-sha256.json"


def inventory(root, destination=None):
    """Read actual directory entries only. Manifest strings never become paths."""
    entries = {}

    def visit(path):
        relative = path.relative_to(root)
        target = destination / relative if destination else None
        info = path.lstat()
        if stat.S_ISDIR(info.st_mode):
            entries[str(relative)] = None
            if target:
                target.mkdir(mode=0o700)
            for child in path.iterdir():
                visit(child)
        elif stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and path.parent != root:
            digest = hashlib.sha256()
            output = target.open("xb") if target else nullcontext()
            with output as copy, path.open("rb") as stream:
                for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                    if copy:
                        copy.write(chunk)
                    digest.update(chunk)
            entries[str(relative)] = digest.hexdigest()
            if target:
                os.utime(target, ns=(info.st_atime_ns, info.st_mtime_ns))
        else:
            raise ValueError(f"expected independent regular files and directories in {relative}")

    for path in root.iterdir():
        if path.name in ROOTS:
            visit(path)
    if not any(entries.values()):
        raise ValueError("no XYZSearch data found")
    return entries


def read_manifest(root):
    path = root / MANIFEST
    if not stat.S_ISREG(path.lstat().st_mode) or path.stat().st_nlink != 1:
        raise ValueError("expected a regular manifest")
    return json.loads(path.read_text(encoding="utf-8"))


def run(source, operation, destination=None):
    if source.is_symlink() or not source.is_dir():
        raise ValueError("source must be a directory")
    source = source.resolve()
    expected = None
    if operation != "create":
        expected = read_manifest(source)
        if not isinstance(expected, dict) or inventory(source) != expected:
            raise ValueError("snapshot checksum mismatch")
        if operation == "verify":
            return len(expected)
    if destination.is_symlink() or destination.exists():
        raise ValueError("choose a new destination")
    destination = destination.resolve()
    if source in destination.parents:
        raise ValueError("destination must be outside the source")
    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        staged = Path(temp, "data")
        staged.mkdir(mode=0o700)
        entries = inventory(source, staged)
        if expected is None:
            expected = entries
            (staged / MANIFEST).write_text(json.dumps(entries, sort_keys=True), encoding="utf-8")
        if entries != expected or inventory(staged) != expected:
            raise ValueError("copy checksum mismatch")
        if destination.is_symlink() or destination.exists():
            raise ValueError("destination already exists")
        staged.rename(destination)
    return len(entries)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="operation", required=True)
    for name in ("create", "verify", "restore"):
        command = commands.add_parser(name)
        command.add_argument("source", type=Path)
        if name != "verify":
            command.add_argument("destination", type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    try:
        count = run(**vars(args))
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(f"{args.operation} OK ({count} entries)")


if __name__ == "__main__":
    main()
