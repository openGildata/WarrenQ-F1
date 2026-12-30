import os
import sys

convert_from_path = None


def _import_pdf2image():
    global convert_from_path
    if convert_from_path is None:
        try:
            from pdf2image import convert_from_path as _convert_from_path
        except ImportError as exc:
            raise SystemExit(
                "pdf2image is required but not installed. Install it with: "
                "python -m pip install pdf2image (Poppler's pdftoppm must also be on PATH)"
            ) from exc
        convert_from_path = _convert_from_path
    return convert_from_path




def convert(pdf_path, output_dir, max_dim=1000):
    _import_pdf2image()
    images = convert_from_path(pdf_path, dpi=200)

    for i, image in enumerate(images):
        width, height = image.size
        if width > max_dim or height > max_dim:
            scale_factor = min(max_dim / width, max_dim / height)
            new_width = int(width * scale_factor)
            new_height = int(height * scale_factor)
            image = image.resize((new_width, new_height))
        
        image_path = os.path.join(output_dir, f"page_{i+1}.png")
        image.save(image_path)
        print(f"Saved page {i+1} as {image_path} (size: {image.size})")

    print(f"Converted {len(images)} pages to PNG images")


if __name__ == "__main__":
    if len(sys.argv) == 2 and sys.argv[1] in ("-h", "--help"):
        print("Usage: convert_pdf_to_images.py [input pdf] [output directory]")
        sys.exit(0)
    if len(sys.argv) != 3:
        print("Usage: convert_pdf_to_images.py [input pdf] [output directory]")
        sys.exit(1)
    pdf_path = sys.argv[1]
    output_directory = sys.argv[2]
    convert(pdf_path, output_directory)
