#!/usr/bin/env python3
"""Generate the small PDF fixtures used by the document-ingestion tests.

The files are plain one- and two-page PDFs with a Helvetica text layer, so the
tests exercise the bundled `pdf-inspector` path without checking a binary blob
whose provenance nobody can inspect. Run from the repository root:

    python3 scripts/make-pdf-fixtures.py
"""

from pathlib import Path

FIXTURES = Path("tests/fixtures/documents")


def build_pdf(pages_text: list[str]) -> bytes:
    """Assemble a minimal PDF: catalog, page tree, font, and one stream per page."""
    objects: dict[int, bytes] = {}
    page_ids: list[tuple[int, int, str]] = []
    next_id = 3
    font_id = next_id
    next_id += 1
    for text in pages_text:
        page_ids.append((next_id, next_id + 1, text))
        next_id += 2

    objects[1] = b"<< /Type /Catalog /Pages 2 0 R >>"
    kids = " ".join(f"{page_id} 0 R" for page_id, _, _ in page_ids)
    objects[2] = f"<< /Type /Pages /Kids [{kids}] /Count {len(page_ids)} >>".encode()
    objects[font_id] = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"
    for page_id, content_id, text in page_ids:
        objects[page_id] = (
            f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
            f"/Resources << /Font << /F1 {font_id} 0 R >> >> "
            f"/Contents {content_id} 0 R >>"
        ).encode()
        escaped = text.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)")
        stream = f"BT /F1 24 Tf 72 700 Td ({escaped}) Tj ET".encode()
        objects[content_id] = (
            f"<< /Length {len(stream)} >>\nstream\n".encode() + stream + b"\nendstream"
        )

    out = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
    offsets: dict[int, int] = {}
    for object_id in sorted(objects):
        offsets[object_id] = len(out)
        out += f"{object_id} 0 obj\n".encode() + objects[object_id] + b"\nendobj\n"

    xref = len(out)
    size = max(objects) + 1
    out += f"xref\n0 {size}\n".encode()
    out += b"0000000000 65535 f \n"
    for object_id in range(1, size):
        out += f"{offsets[object_id]:010d} 00000 n \n".encode()
    out += f"trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode()
    return bytes(out)


def main() -> None:
    FIXTURES.mkdir(parents=True, exist_ok=True)
    (FIXTURES / "hello.pdf").write_bytes(
        build_pdf(["Hello, PDF from auto-memory!"])
    )
    (FIXTURES / "two-pages.pdf").write_bytes(
        build_pdf(["First page text.", "Second page text."])
    )


if __name__ == "__main__":
    main()
