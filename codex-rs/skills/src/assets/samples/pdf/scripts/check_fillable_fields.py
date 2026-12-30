import sys

PdfReader = None


def _import_pypdf():
    global PdfReader
    if PdfReader is None:
        try:
            from pypdf import PdfReader as _PdfReader
        except ImportError as exc:
            raise SystemExit(
                "pypdf is required but not installed. Install it with: "
                "python -m pip install pypdf"
            ) from exc
        PdfReader = _PdfReader
    return PdfReader


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    if argv and argv[0] in ("-h", "--help"):
        print("Usage: check_fillable_fields.py [input pdf]")
        return 0
    if len(argv) != 1:
        print("Usage: check_fillable_fields.py [input pdf]", file=sys.stderr)
        return 1
    reader = _import_pypdf()(argv[0])
    if reader.get_fields():
        print("This PDF has fillable form fields")
    else:
        print("This PDF does not have fillable form fields; you will need to visually determine where to enter data")
    return 0


if __name__ == "__main__":
    sys.exit(main())
