"""Test public document tools with synthetic Office files and an image-only PDF."""
import base64
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import zipfile
import zlib


def office(parts):
    data = io.BytesIO()
    with zipfile.ZipFile(data, "w", zipfile.ZIP_DEFLATED) as archive:
        for name, xml in parts.items():
            archive.writestr(name, xml)
    return data.getvalue()


def pdf(objects):
    output = b"%PDF-1.4\n"
    offsets = []
    for i, obj in enumerate(objects, 1):
        offsets.append(len(output))
        output += f"{i} 0 obj\n".encode() + obj + b"\nendobj\n"
    start = len(output)
    output += f"xref\n0 {len(objects)+1}\n0000000000 65535 f \n".encode()
    for offset in offsets:
        output += f"{offset:010d} 00000 n \n".encode()
    return output + f"trailer\n<< /Size {len(objects)+1} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n".encode()


def stream(data, fields=b""):
    return b"<< " + fields + b" /Length %d >>\nstream\n" % len(data) + data + b"\nendstream"


def scan():
    common = [b"<< /Type /Catalog /Pages 2 0 R >>",
              b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>"]
    page = b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 150] /Contents 4 0 R /Resources "
    text = pdf(common + [page + b"<< /Font << /F 5 0 R >> >> >>",
                         stream(b"BT /F 44 Tf 60 68 Td (DOCUMENT TEST) Tj ET"),
                         b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"])
    raw = subprocess.check_output(["pdftoppm", "-gray", "-r", "72", "-singlefile", "-"], input=text)
    pixels = raw.split(b"\n", 3)[3]
    assert len(pixels) == 600 * 150
    return pdf(common + [page + b"<< /XObject << /Im 5 0 R >> >> >>",
                         stream(b"q 600 0 0 150 0 0 cm /Im Do Q"),
                         stream(zlib.compress(pixels), b"/Type /XObject /Subtype /Image /Width 600 /Height 150 "
                                b"/ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode")])


def rpc(method, params, number=None):
    msg = dict(method=method, jsonrpc="2.0", params=params)
    if number:
        msg["id"] = number
    print(json.dumps(msg), file=process.stdin, flush=True)
    if number:
        for line in process.stdout:
            reply = json.loads(line)
            if reply.get("id") == number:
                assert "result" in reply, reply
                return reply["result"]
        raise RuntimeError("MCP exited")


def parse(content=None, fail=False, **args):
    if content is not None:
        args["data_base64"] = base64.b64encode(content).decode()
    reply = rpc("tools/call", dict(name="parse_document", arguments=args), 2)
    assert bool(reply.get("isError")) == fail, str(reply)[:300]
    if not fail:
        return reply["structuredContent"]


with tempfile.TemporaryDirectory() as root, subprocess.Popen(
        [Path(sys.argv[1]).resolve(), "mcp", "--profile", "clean", "--tools", "full"],
        cwd=root, env=dict(os.environ, XYZ_ALLOW_FETCH="1", XYZ_JOB_DIR=root,
                           PATH=root if "--missing-python" in sys.argv else os.environ["PATH"]),
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as process:
    try:
        rpc("initialize", dict(protocolVersion="2025-06-18", capabilities={},
                               clientInfo=dict(name="documents", version="1")), 1)
        rpc("notifications/initialized", {})
        doc = office({"word/document.xml": "<document><p><r><t>日本語</t></r></p></document>"})
        if "--missing-python" in sys.argv:
            parse(doc, fail=True)
            print("Missing document reader refused")
            sys.exit(0)
        assert parse(doc)["markdown"] == "日本語"
        sheet = office({"xl/sharedStrings.xml": "<sst><si><t>Title</t></si></sst>",
                        "xl/worksheets/sheet1.xml": '<s><row><c t="s"><v>0</v></c><c><v>45</v></c></row></s>'})
        assert "Title\t45" in parse(sheet)["markdown"]
        slides = office({f"ppt/slides/slide{i}.xml": f"<s><p><t>Slide {i}</t></p></s>" for i in [10, 2]})
        assert parse(slides)["markdown"] == "Slide 2\n\nSlide 10"
        parse(office({"word/document.xml": "<p>" + "x"*8_500_000 + "</p>"}), fail=True)
        parse(b"PK-corrupt", fail=True)
        parse(url="http://127.0.0.1/", fail=True)
        if "--ocr" in sys.argv:
            image = scan()
            page = parse(image, language="eng")
            assert "DOCUMENT TEST" in page["markdown"] and page["ocr_pages"] == [1], page
            parse(image, ocr="never", fail=True)
        if "--japanese" in sys.argv:
            from PIL import Image, ImageDraw, ImageFont
            image = Image.new("RGB", (1200, 300), "white")
            font = ImageFont.truetype("/usr/share/fonts/opentype/noto/NotoSerifCJK-Bold.ttc", 90)
            ImageDraw.Draw(image).text((110, 70), "日本語の検索試験", fill="black", font=font)
            output = io.BytesIO()
            image.save(output, format="PDF")
            page = parse(output.getvalue(), language="jpn")
            assert "".join(page["markdown"].split()) == "日本語の検索試験", page
            print(page["markdown"])
        print("Document parsing passed", sys.argv[2:])
    finally:
        process.stdin.close()
