---
name: docx
description: "Use this skill whenever the user wants to create, read, edit, or manipulate Word documents (.docx files) or Word templates (.dotx files). Triggers include: any mention of 'Word doc', 'word document', '.docx', '.dotx', or requests to produce professional documents with formatting like tables of contents, headings, page numbers, or letterheads. Also use when extracting or reorganizing content from .docx or .dotx files, inserting or replacing images in documents, performing find-and-replace in Word files, working with tracked changes or comments, or converting content into a polished Word document. If the user asks for a 'report', 'memo', 'letter', 'template', or similar deliverable as a Word or .docx file, use this skill. Do NOT use for PDFs, spreadsheets, Google Docs, or general coding tasks unrelated to document generation."
license: Complete terms in LICENSE.txt
---

# DOCX creation, editing, and analysis

A `.docx` is a ZIP archive of XML files. Choose your approach by task:

| Task | Approach |
|---|---|
| **Create** a new document | Write a `docx` (npm) script — see gotchas below |
| **Edit** an existing document | unpack → edit `word/document.xml` → `zip` (docx-js cannot open existing files) |
| **Read** content | `pandoc -t markdown file.docx` |

> Script paths below are relative to this skill's directory.

## Creating with docx-js — gotchas

`docx` (npm) is **not** bundled with this skill — do not assume it is preinstalled. Probe first: `node -e "require('docx')"`. Only if that fails, install it into this skill's directory (never into the user's workspace), then load it from there — e.g. run the install with the skill directory as cwd (`npm install docx`) and in your script `require('<this skill's directory>/node_modules/docx')`, or set `NODE_PATH` to `<this skill's directory>/node_modules` before running node. The model knows the API; these are the footguns:

- **Page size defaults to A4.** For US Letter set `page: { size: { width: 12240, height: 15840 } }` (DXA; 1440 = 1″).
- **Landscape:** pass portrait dimensions and `orientation: PageOrientation.LANDSCAPE` — docx-js swaps width/height internally.
- **Tables need dual widths:** set `columnWidths` on the table AND `width` on every cell, both in `WidthType.DXA` (PERCENTAGE breaks in Google Docs). Column widths must sum to the table width.
- **Table shading:** use `ShadingType.CLEAR`, never `SOLID` (renders black).
- **Lists:** never insert `•` literally; use a `numbering` config with `LevelFormat.BULLET`.
- **`ImageRun` requires `type:`** (`"png"`, `"jpg"`, …).
- **`PageBreak` must be inside a `Paragraph`.**
- **Never use `\n`** — use separate `Paragraph` elements.
- **Headings:** style every level you use (`title`, `heading1`, `heading2`…) in `styles.default`: `heading1: { run: { font: "Arial", size: 32, bold: true }, paragraph: { spacing: { before: 240, after: 120 }, keepNext: true } }`. Every level needs its own font (even with a document default), `before` and `after` (even if 0) and `keepNext`: the built-in styles set none of them.
- **TOC:** headings must use built-in `HeadingLevel.*`; custom heading styles need `outlineLevel` set or they won't appear.
- **Don't use a table as a horizontal rule** — use a paragraph bottom border instead.
- **Dot-leader / right-aligned-on-same-line:** use `PositionalTab` (`alignment: PositionalTabAlignment.RIGHT`, `leader: PositionalTabLeader.DOT`) inside a `TextRun`, not literal `.` or space padding.

## Verify the output

After writing a `.docx`, verify it. Preferred — render it and look at it:

```bash
python scripts/office/soffice.py --headless --convert-to pdf output.docx
pdftoppm -jpeg -r 100 output.pdf page
ls page-*.jpg   # then Read the images
```

```powershell
python scripts\office\soffice.py --headless --convert-to pdf output.docx
pdftoppm -jpeg -r 100 output.pdf page
Get-ChildItem page-*.jpg   # then Read the images
```

`pdftoppm` zero-pads page numbers to the width of the page count (`page-01.jpg`…`page-12.jpg`).

**On Windows without LibreOffice or Poppler** (the common case on clean user machines; note `soffice` may exist under `Program Files\LibreOffice\program\` even when not on PATH — `scripts/office/soffice.py` probes those locations first): do not skip verification and do not claim you looked at a rendering. Fall back to structural verification instead:

1. `python scripts/office/validate.py output.docx` — XSD and package checks; fix anything it reports. If it fails only on `w:zoom` missing the required `w:percent` attribute (python-docx's default template emits `<w:zoom w:val="bestFit"/>`), re-run with `--auto-repair` — it backfills `w:percent="100"` and rewrites the file.
2. Read the content back from the package to confirm it is present and well-formed, e.g. extract `word/document.xml` with Python's `zipfile` and check your text is in it.
3. State plainly in your reply that visual rendering was unavailable on this machine and verification was structural only.

### Verification workflow

Run the checks in this order:

1. Structural check first: `python scripts/office/validate.py output.docx` (with `--auto-repair` for the `w:zoom` case above), then read the text back from `word/document.xml` and confirm the expected content is present. Text-only corrections end here: extract the updated text and compare it with the intended wording, with no rendering step.
2. Rendering is a separate step from building the document. The export / TOC update runs after the build as its own command with a timeout, and leftover WINWORD/soffice processes are cleared before a timed-out render is retried.
3. First visual pass: a contact sheet of all pages. `python scripts/office/render_qa.py output.docx` renders the pages, writes `contact-*.png` sheets (12 pages each, labeled) and a `summary.json` with the page count and the text length of every page. Sparse pages are where layout defects usually sit — orphaned headings, split tables, stranded captions — so the full-resolution page image is opened for the pages the contact sheet flags.
4. Every defect from the first pass goes into one list (page, defect, fix) and the fixes are applied in a single edit round, followed by a rebuild and re-render. A defect that survives two rounds gets a structural fix — `keep_together`/`keepNext`, allowing the table to break across pages, or a section break — instead of further font-size and spacing tweaks. After two full rebuild/render rounds, whatever remains is listed in the reply.
5. A content-only change (a corrected figure, a reworded sentence) leaves pagination where it was: re-check the affected page and its neighbours instead of re-rendering the whole document page by page.

When you re-pack a `.docx` yourself (see Editing), write a file-only ZIP (no folder entries) — Word has refused a file with folder entries when opened through a cloud co-editing service.

## Editing existing documents

Legacy `.doc` files must be converted first: `python scripts/office/soffice.py --headless --convert-to docx file.doc`.

```bash
python -c "import sys,zipfile; zipfile.ZipFile(sys.argv[1]).extractall('unpacked')" doc.docx   # not unzip, which restores symlinks — docx from external parties is untrusted
python scripts/merge_runs.py unpacked/   # coalesce fragmented runs so text is findable
# edit unpacked/word/document.xml in place — do NOT reformat or pretty-print
python -c "import pathlib,zipfile; src=pathlib.Path('unpacked'); out=pathlib.Path('out.docx'); out.unlink(missing_ok=True); z=zipfile.ZipFile(out,'w',zipfile.ZIP_DEFLATED); [z.write(p, p.relative_to(src).as_posix()) for p in sorted(src.rglob('*')) if p.is_file()]; z.close()"   # re-pack the unpacked files only (no folder entries, no stale parts from a previous out.docx); works identically in pwsh and bash
python scripts/office/validate.py out.docx --original doc.docx   # XSD checks; --auto-repair fixes common issues
# redlining? add --author "<the name you redlined under>" to check every edit is tracked
```

Word splits text across many `<w:r>` runs (revision ids, spell-check markers), so a phrase you can see in the document often doesn't exist as a contiguous string in the XML. `merge_runs.py` merges adjacent identically-formatted runs in `word/document.xml` without changing content or rendering; it also accepts a `.docx` directly (`python scripts/merge_runs.py doc.docx -o merged.docx`).

**Tracked changes:** when redlining, validate with `--author "<the name you redlined under>"` (needs `--original`) — it reports any text you changed without a `<w:ins>`/`<w:del>` around it, which is easy to do by accident and invisible in the accepted view. Wrap runs in `<w:ins>`/`<w:del>` with `w:id`, `w:author`, `w:date` attributes. Inside `<w:del>`, the text element is `<w:delText>`, not `<w:t>`. A deleted paragraph mark (`<w:pPr><w:rPr><w:del w:id=".." w:author=".." w:date=".."/></w:rPr></w:pPr>`) means "merge this paragraph into the next" — so deleting a paragraph outright is that plus a `<w:del>` around every run. The `<w:del/>` must come before the rPr's other children; their order is schema-enforced.

To produce a clean copy with all tracked changes accepted: `python scripts/accept_changes.py in.docx out.docx`.

Accepting a deleted paragraph mark should join that paragraph to the one below it, so a paragraph whose runs are *all* deleted vanishes. Word does this; `accept_changes.py` and `pandoc --track-changes=accept` don't always. Both fail the same way — they strip the deleted text but leave the emptied paragraph behind, which reads as a stray empty bullet when it was auto-numbered:

- `pandoc --track-changes=accept` never joins the paragraphs.
- `accept_changes.py` (LibreOffice) joins them correctly, except when the deleted paragraph is followed by an empty spacer paragraph.

An empty bullet in either view is an artifact of that view, not a defect in the document. Check paragraph deletions in the XML.

## Comments

Comments require six cross-linked files. Use the helper — directory mode when you'll also be editing `document.xml` (saves an unzip/rezip cycle), `.docx`-direct mode otherwise:

```bash
# Against an already-unpacked directory (preferred when also placing markers)
python scripts/comment.py unpacked/ "Fees & expenses cap is too low"
python scripts/comment.py unpacked/ "Agreed" --parent 0

# Against a .docx directly
python scripts/comment.py contract.docx "This cap is too low" -o annotated.docx
```

The script writes `comments.xml`, `commentsExtended.xml`, `commentsIds.xml`, `commentsExtensible.xml`, the relationships, and the content-type overrides. Comment IDs are auto-assigned. It then prints the `<w:commentRangeStart>`/`<w:commentRangeEnd>`/`<w:commentReference>` snippet to add to `word/document.xml` so the comment anchors to specific text — until you place those markers, the comment exists but is not visible.

## Dependencies

`docx` (npm — not bundled: probe with `node -e "require('docx')"`, install into this skill's directory only if it fails, never into the user's workspace) · `pandoc` (optional, for reading content) · LibreOffice (`soffice`, optional — only for rendering/conversion; `scripts/office/soffice.py` also probes the standard Windows install location) · `pdftoppm` (Poppler, optional — visual verification only) · `render_qa.py` bundles render → page images → contact sheet (PyMuPDF or pdftoppm for rasterising, Pillow for the contact sheet)
