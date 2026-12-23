"""Takes the decoders and their licenses out of the downloaded packages.

Usage: python collect.py FOLDER_WITH_PACKAGES OUTPUT_FOLDER
"""

import sys
import zipfile
from pathlib import Path, PurePosixPath

# HEIC photos need all of the "lib" files. The other one reads videos.
WANTED = ("opencv_videoio_ffmpeg", "libheif-", "libde265-", "libx265-", "libstdc++-", "libgcc_s_seh-", "libwinpthread-")


def main() -> None:
    packages, output = Path(sys.argv[1]), Path(sys.argv[2])
    output.mkdir(parents=True, exist_ok=True)
    for old in output.iterdir():
        old.unlink()
    found, licenses = set(), []
    for package in sorted(packages.glob("*.whl")):
        with zipfile.ZipFile(package) as files:
            for entry in sorted(files.namelist()):
                name = PurePosixPath(entry).name
                kind = next((start for start in WANTED if name.startswith(start)), None)
                if kind and name.endswith(".dll"):
                    (output / name).write_bytes(files.read(entry))
                    found.add(kind)
                elif ".dist-info/" in entry and name.upper().startswith("LICENSE") and not entry.endswith("/"):
                    text = files.read(entry).decode("utf-8", "replace")
                    licenses.append(f"{package.name}: {name}\n{'=' * 70}\n{text}\n")
    missing = [kind for kind in WANTED if kind not in found]
    if missing or not licenses:
        sys.exit(f"Not in the packages: {missing or 'licenses'}")
    (output / "LICENSES.txt").write_text("\n".join(licenses), encoding="utf-8")


main()
