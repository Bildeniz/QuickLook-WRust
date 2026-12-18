"""Stage the pinned non-V8 Windows x64 runtime beside the trial executable."""
import argparse
import hashlib
import io
from pathlib import Path
import tarfile
import urllib.request

URL = "https://github.com/bblanchon/pdfium-binaries/releases/download/chromium/8206/pdfium-win-x64.tgz"
SHA256 = "6b24b1d1247e2471ef90042546ec8500bffc3d6948b03c367bc148e87dd45489"

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--archive", type=Path)
parser.add_argument("--directory", type=Path, default=Path("target/pdf-trial/release"))
args = parser.parse_args()
folder = args.directory / "runtimes/pdfium"
with (args.archive.open("rb") if args.archive else urllib.request.urlopen(URL, timeout=60)) as source:
    data = source.read(4136979)
if hashlib.sha256(data).hexdigest() != SHA256:
    raise SystemExit("Unexpected PDFium archive digest")
with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as package:
    for entry in package:
        if not entry.isfile():
            continue
        if entry.name == "bin/pdfium.dll":
            dest = folder / "pdfium.dll"
        elif entry.name == "LICENSE" or entry.name.startswith("licenses/"):
            dest = folder / entry.name
        else:
            continue
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(package.extractfile(entry).read())
print(folder)
