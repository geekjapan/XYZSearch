"""Bounded PDF and OOXML reader. Input is bytes on stdin, never a path."""
import io
import json
import re
import resource
import subprocess
import sys
import xml.etree.ElementTree as ET
import zipfile


def read_xml(archive, path):
    info = archive.getinfo(path)
    if info.file_size > 8_000_000:
        raise ValueError("XML part too large")
    data = archive.read(info)
    if b"\x00" in data or b"<!DOCTYPE" in data or b"<!ENTITY" in data:
        raise ValueError("Unsafe XML")
    root = ET.fromstring(data)
    for element in root.iter():
        element.tag = element.tag.rsplit("}", 1)[-1]
    return root


def paragraphs(root):
    for para in root.iter("p"):
        yield "".join(part.text or "" for part in para.iter("t"))


def rows(root, strings):
    for row in root.iter("row"):
        cells = []
        for cell in row.findall("c"):
            value = cell.findtext("v", "")
            if cell.get("t") == "s":
                index = int(value)
                if not 0 <= index < len(strings):
                    raise ValueError("Invalid string index")
                value = strings[index]
            if cell.get("t") == "inlineStr":
                value = "".join(node.text or "" for node in cell.iter("t"))
            # Sparse cells retain their column positions in TSV.
            ref = re.fullmatch(r"([A-Z]{1,3})[0-9]+", cell.get("r", ""))
            if ref:
                column = 0
                for char in ref.group(1):
                    column = column * 26 + ord(char) - 64
                cells.extend([""] * max(0, column - 1 - len(cells)))
            cells.append(value)
        yield "\t".join(cells)


def office(data):
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        files = archive.infolist()
        if len(files) > 2048 or sum(f.file_size for f in files) > 32_000_000:
            raise ValueError("Expanded document too large")
        if "word/document.xml" in archive.namelist():
            yield "docx", 1, paragraphs(read_xml(archive, "word/document.xml")), False
            return
        for kind, pattern in [("xlsx", r"xl/worksheets/sheet(\d+)\.xml"),
                              ("pptx", r"ppt/slides/slide(\d+)\.xml")]:
            parts = sorted((int(m.group(1)), m.group(0)) for f in files
                           if (m := re.fullmatch(pattern, f.filename)))
            if not parts:
                continue
            strings = []
            if kind == "xlsx" and "xl/sharedStrings.xml" in archive.namelist():
                table = read_xml(archive, "xl/sharedStrings.xml")
                strings = ["".join(t.text or "" for t in si.iter("t")) for si in table.iter("si")]
            for index, (_, name) in enumerate(parts, 1):
                root = read_xml(archive, name)
                yield kind, index, rows(root, strings) if kind == "xlsx" else paragraphs(root), False
            return
        raise ValueError("Expected docx, xlsx or pptx")


def run(args, content):
    return subprocess.run(args, input=content, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                          timeout=10, check=True).stdout


def pdf(data, mode, language):
    info = run(["pdfinfo", "-"], data).decode("utf-8", "replace")
    count = int(re.search(r"(?m)^Pages:\s+(\d+)", info).group(1))
    for page in range(1, count+1):
        if page > 10:
            yield "pdf", page, [], False
            return
        bounds = ["-f", str(page), "-l", str(page)]
        text = ""
        if mode != "always":
            text = run(["pdftotext", *bounds, "-enc", "UTF-8", "-", "-"], data).decode().strip()
        scanned = not text and mode != "never"
        if scanned:
            image = run(["pdftoppm", *bounds, "-singlefile", "-gray", "-scale-to", "2500", "-"], data)
            text = run(["tesseract", "stdin", "stdout", "-l", language], image).decode().strip()
        yield "pdf", page, [text], scanned


def parse(data, mode, language):
    parts = pdf(data, mode, language) if data.startswith(b"%PDF-") else office(data)
    blocks = []
    scanned = []
    budget = 20000
    truncated = False
    for kind, index, lines, used_ocr in parts:
        if index > (10 if kind == "pdf" else 100):
            truncated = True
            break
        block = []
        for line in lines:
            if not line.strip():
                continue
            if len(line) > budget:
                truncated = True
            block.append(line[:budget])
            budget = max(0, budget - len(line) - 1)
            if not budget:
                truncated = True
                break
        blocks.append({"number": index, "text": "\n".join(block)})
        if used_ocr:
            scanned.append(index)
        if truncated:
            break
    if not any(b["text"].strip() for b in blocks):
        raise ValueError("No text")
    return dict(format=kind, blocks=blocks, ocr_pages=scanned, truncated=truncated)


if __name__ == "__main__":
    resource.setrlimit(resource.RLIMIT_AS, (512 << 20, 512 << 20))
    resource.setrlimit(resource.RLIMIT_CPU, (20, 20))
    resource.setrlimit(resource.RLIMIT_FSIZE, (16 << 20, 16 << 20))
    try:
        print(json.dumps(parse(sys.stdin.buffer.read(), *sys.argv[1:]), ensure_ascii=False))
    except FileNotFoundError as e:
        print(json.dumps({"error": "Missing program: " + e.filename}))
    except Exception:
        print(json.dumps({"error": "Unreadable or oversized document, no text, or missing OCR language"}))
