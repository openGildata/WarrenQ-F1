"""
Render a DOCX (or PDF) to per-page images plus a contact sheet, for visual QA.

Usage:
    python scripts/office/render_qa.py output.docx [--out qa] [--dpi 100]
    python scripts/office/render_qa.py output.pdf [--out qa]

Outputs into --out (default: <stem>_qa beside the input):
    page-01.png ... page-NN.png    one image per page
    contact-1.png ...              page thumbnails, 12 pages per sheet
    summary.json                   page count + per-page text length

The same summary is printed to stdout, one line per page, followed by the
list of sparse pages (under 50 characters of text), which is where layout
defects usually sit: orphaned headings, split tables, stranded captions.

Conversion DOCX -> PDF uses LibreOffice through office.soffice when
available and falls back to Word (win32com) on Windows. Page rasterisation
uses PyMuPDF when available, else pdftoppm. The contact sheet needs Pillow;
without it the per-page images and the summary are still produced.
"""

from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
from pathlib import Path

CONTACT_PER_SHEET = 12
SPARSE_CHARS = 50


class _SofficeMissing(Exception):
    """LibreOffice is not installed; the caller may try another converter."""


def _fail(message: str, code: int = 1):
    print(f"Error: {message}", file=sys.stderr)
    sys.exit(code)


def _convert_with_soffice(docx: Path, out_dir: Path, timeout: int) -> Path:
    from soffice import run_soffice

    out_dir.mkdir(parents=True, exist_ok=True)
    try:
        result = run_soffice(
            ["--headless", "--convert-to", "pdf", "--outdir", str(out_dir), str(docx)],
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except FileNotFoundError:
        raise _SofficeMissing() from None
    except subprocess.TimeoutExpired:
        _fail(f"soffice conversion timed out after {timeout}s; check for leftover soffice processes")
    pdf = out_dir / (docx.stem + ".pdf")
    if result.returncode != 0 or not pdf.is_file():
        _fail(f"soffice conversion failed: {(result.stderr or result.stdout or '').strip()[:400]}")
    return pdf


def _convert_with_word(docx: Path, out_dir: Path) -> Path:
    try:
        import win32com.client
    except ImportError:
        _fail("LibreOffice not found and win32com (Word) is not installed; convert the DOCX to PDF first")
    out_dir.mkdir(parents=True, exist_ok=True)
    pdf = out_dir / (docx.stem + ".pdf")
    word = win32com.client.Dispatch("Word.Application")
    try:
        word.Visible = False
        doc = word.Documents.Open(str(docx.resolve()), ReadOnly=True)
        try:
            doc.ExportAsFixedFormat(str(pdf.resolve()), 17)  # 17 = wdExportFormatPDF
        finally:
            doc.Close(False)
    finally:
        word.Quit()
    if not pdf.is_file():
        _fail("Word PDF export produced no file")
    return pdf


def _rasterise(pdf: Path, out_dir: Path, dpi: int):
    """Return (page_files, per_page_char_counts). Counts may be None per page."""
    try:
        import pymupdf
    except ImportError:
        try:
            import fitz as pymupdf  # older name for the same library
        except ImportError:
            pymupdf = None

    if pymupdf is not None:
        doc = pymupdf.open(str(pdf))
        zoom = dpi / 72.0
        matrix = pymupdf.Matrix(zoom, zoom)
        files, counts = [], []
        for index, page in enumerate(doc, start=1):
            out = out_dir / f"page-{index:02d}.png"
            page.get_pixmap(matrix=matrix).save(str(out))
            files.append(out)
            counts.append(len(page.get_text().strip()))
        doc.close()
        return files, counts

    pdftoppm = shutil.which("pdftoppm")
    if pdftoppm is None:
        _fail("no PDF rasteriser found: install PyMuPDF (`pip install pymupdf`) or Poppler (pdftoppm)")
    prefix = out_dir / "page"
    result = subprocess.run(
        [pdftoppm, "-png", "-r", str(dpi), str(pdf), str(prefix)],
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        _fail(f"pdftoppm failed: {(result.stderr or '').strip()[:400]}")
    files = sorted(out_dir.glob("page-*.png"))
    # normalise to page-01.png style
    renamed = []
    for index, f in enumerate(files, start=1):
        target = out_dir / f"page-{index:02d}.png"
        if f != target:
            f.rename(target)
        renamed.append(target)
    return renamed, [None] * len(renamed)


def _contact_sheets(page_files: list[Path], out_dir: Path) -> list[Path]:
    try:
        from PIL import Image, ImageDraw
    except ImportError:
        return []

    cols, thumb_w, pad, label_h = 4, 480, 12, 22
    sheets = []
    for sheet_no, start in enumerate(range(0, len(page_files), CONTACT_PER_SHEET), start=1):
        batch = page_files[start : start + CONTACT_PER_SHEET]
        rows = (len(batch) + cols - 1) // cols
        thumbs = []
        cell_h = 0
        for f in batch:
            img = Image.open(f).convert("RGB")
            h = round(img.height * thumb_w / img.width)
            thumbs.append(img.resize((thumb_w, h)))
            cell_h = max(cell_h, h)
        sheet = Image.new(
            "RGB",
            (cols * (thumb_w + pad) + pad, rows * (cell_h + label_h + pad) + pad),
            "white",
        )
        draw = ImageDraw.Draw(sheet)
        for i, thumb in enumerate(thumbs):
            r, c = divmod(i, cols)
            x = pad + c * (thumb_w + pad)
            y = pad + r * (cell_h + label_h + pad)
            sheet.paste(thumb, (x, y))
            draw.rectangle([x, y, x + thumb_w - 1, y + thumb.height - 1], outline="#999999")
            draw.text((x + 4, y + thumb.height + 4), f"page {start + i + 1}", fill="black")
        out = out_dir / f"contact-{sheet_no}.png"
        sheet.save(out)
        sheets.append(out)
    return sheets


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("input", help="DOCX or PDF file to render")
    parser.add_argument("--out", default=None, help="output directory (default: <stem>_qa beside the input)")
    parser.add_argument("--dpi", type=int, default=100, help="page image resolution (default: 100)")
    parser.add_argument("--timeout", type=int, default=180, help="seconds allowed for the PDF conversion")
    args = parser.parse_args()

    src = Path(args.input)
    if not src.is_file():
        _fail(f"input not found: {src}", code=2)
    if src.suffix.lower() not in (".docx", ".dotx", ".pdf"):
        _fail(f"expected a .docx/.dotx/.pdf file, got: {src}", code=2)

    out_dir = Path(args.out) if args.out else src.with_name(src.stem + "_qa")
    out_dir.mkdir(parents=True, exist_ok=True)

    if src.suffix.lower() == ".pdf":
        pdf = src
    else:
        # soffice first (same helper the rest of this skill uses); systems
        # without LibreOffice fall back to Word PDF export on Windows.
        try:
            pdf = _convert_with_soffice(src, out_dir, args.timeout)
        except _SofficeMissing:
            if sys.platform.startswith("win"):
                pdf = _convert_with_word(src, out_dir)
            else:
                _fail("LibreOffice (soffice) not found; convert the DOCX to PDF first")

    page_files, counts = _rasterise(pdf, out_dir, args.dpi)
    if not page_files:
        _fail("the document rendered to zero pages")

    sheets = _contact_sheets(page_files, out_dir)

    pages = []
    sparse = []
    for index, (f, chars) in enumerate(zip(page_files, counts), start=1):
        pages.append({"page": index, "image": f.name, "chars": chars})
        if chars is not None and chars < SPARSE_CHARS:
            sparse.append(index)

    summary = {
        "input": str(src),
        "pdf": str(pdf),
        "pages": len(page_files),
        "page_details": pages,
        "sparse_pages": sparse,
        "contact_sheets": [s.name for s in sheets],
    }
    (out_dir / "summary.json").write_text(
        json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8"
    )

    print(f"input: {src}")
    print(f"pdf:   {pdf}")
    print(f"pages: {len(page_files)}")
    for detail in pages:
        chars = detail["chars"]
        print(f"  page {detail['page']:>2}: {detail['image']}  chars={chars if chars is not None else '?'}")
    if sparse:
        print(f"sparse pages (<{SPARSE_CHARS} chars): {sparse}")
    for sheet in sheets:
        print(f"contact sheet: {sheet}")
    print(f"summary: {out_dir / 'summary.json'}")


if __name__ == "__main__":
    main()
