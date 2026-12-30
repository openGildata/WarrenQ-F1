"""Accept all tracked changes in a DOCX file using LibreOffice.

Requires LibreOffice (soffice) to be installed.
"""

import argparse
import logging
import shutil
import subprocess
import tempfile
from pathlib import Path

from office.soffice import find_soffice, get_soffice_env

logger = logging.getLogger(__name__)

LIBREOFFICE_PROFILE = Path(tempfile.gettempdir()) / "libreoffice_docx_profile"
MACRO_DIR = LIBREOFFICE_PROFILE / "user" / "basic" / "Standard"
LIBREOFFICE_NOT_FOUND = (
    "Error: LibreOffice (soffice) not found on PATH or in the standard "
    "Windows install location (Program Files\\LibreOffice\\program); "
    "install LibreOffice to accept tracked changes"
)

ACCEPT_CHANGES_MACRO = """<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE script:module PUBLIC "-//OpenOffice.org//DTD OfficeDocument 1.0//EN" "module.dtd">
<script:module xmlns:script="http://openoffice.org/2000/script" script:name="Module1" script:language="StarBasic">
    Sub AcceptAllTrackedChanges()
        Dim document As Object
        Dim dispatcher As Object

        document = ThisComponent.CurrentController.Frame
        dispatcher = createUnoService("com.sun.star.frame.DispatchHelper")

        dispatcher.executeDispatch(document, ".uno:AcceptAllTrackedChanges", "", 0, Array())
        ThisComponent.store()
        ThisComponent.close(True)
    End Sub
</script:module>"""


def accept_changes(
    input_file: str,
    output_file: str,
) -> tuple[None, str]:
    input_path = Path(input_file)
    output_path = Path(output_file)

    if not input_path.exists():
        return None, f"Error: Input file not found: {input_file}"

    if not input_path.suffix.lower() == ".docx":
        return None, f"Error: Input file is not a DOCX file: {input_file}"

    # Probe LibreOffice before creating any output, so a missing install
    # cannot leave a misleading half-processed copy behind.
    soffice = find_soffice()
    if shutil.which(soffice) is None and not Path(soffice).is_file():
        return None, LIBREOFFICE_NOT_FOUND

    existed_before = output_path.exists()
    same_file = False
    try:
        same_file = output_path.resolve() == input_path.resolve()
    except OSError:
        same_file = False

    def discard_output() -> None:
        if not existed_before and not same_file:
            output_path.unlink(missing_ok=True)

    try:
        output_path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(input_path, output_path)
    except Exception as e:
        discard_output()
        return None, f"Error: Failed to copy input file to output location: {e}"

    if not _setup_libreoffice_macro(soffice):
        discard_output()
        return None, "Error: Failed to setup LibreOffice macro"

    cmd = [
        soffice,
        "--headless",
        f"-env:UserInstallation={LIBREOFFICE_PROFILE.as_uri()}",
        "--norestore",
        "vnd.sun.star.script:Standard.Module1.AcceptAllTrackedChanges?language=Basic&location=application",
        str(output_path.absolute()),
    ]

    try:
        result = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
            env=get_soffice_env(),
        )
    except FileNotFoundError:
        discard_output()
        return None, LIBREOFFICE_NOT_FOUND
    except subprocess.TimeoutExpired:
        discard_output()
        return (
            None,
            f"Error: LibreOffice timed out after 30s; tracked changes may not have been accepted: {input_file} -> {output_file}",
        )
    except OSError as e:
        discard_output()
        return None, f"Error: Failed to run LibreOffice: {e}"

    if result.returncode != 0:
        discard_output()
        return None, f"Error: LibreOffice failed: {result.stderr}"

    return (
        None,
        f"Successfully accepted all tracked changes: {input_file} -> {output_file}",
    )


def _setup_libreoffice_macro(soffice: str) -> bool:
    macro_dir = Path(MACRO_DIR)
    macro_file = macro_dir / "Module1.xba"

    try:
        if macro_file.exists() and "AcceptAllTrackedChanges" in macro_file.read_text():
            return True
    except OSError:
        pass

    if not macro_dir.exists():
        try:
            subprocess.run(
                [
                    soffice,
                    "--headless",
                    f"-env:UserInstallation={LIBREOFFICE_PROFILE.as_uri()}",
                    "--terminate_after_init",
                ],
                capture_output=True,
                timeout=10,
                check=False,
                env=get_soffice_env(),
            )
        except (FileNotFoundError, OSError, subprocess.TimeoutExpired) as e:
            logger.warning(f"Failed to setup LibreOffice macro: {e}")
            return False
        macro_dir.mkdir(parents=True, exist_ok=True)

    try:
        macro_file.write_text(ACCEPT_CHANGES_MACRO)
        return True
    except Exception as e:
        logger.warning(f"Failed to setup LibreOffice macro: {e}")
        return False


if __name__ == "__main__":
    parser = argparse.ArgumentParser(
        description="Accept all tracked changes in a DOCX file"
    )
    parser.add_argument("input_file", help="Input DOCX file with tracked changes")
    parser.add_argument(
        "output_file", help="Output DOCX file (clean, no tracked changes)"
    )
    args = parser.parse_args()

    _, message = accept_changes(args.input_file, args.output_file)
    print(message)

    if "Error" in message:
        raise SystemExit(1)
