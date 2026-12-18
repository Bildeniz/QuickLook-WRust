"""Build the P0-02 route inventory locally. No downloads or application launch."""
import csv
import json
import re
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def read(path):
    return (ROOT / path).read_text(encoding="utf-8")


def extensions(path, name):
    block = read(path).split("const " + name + ":", 1)[1].split("];", 1)[0]
    return {"." + s for s in re.findall(r'"([\w.]+)"', block)}


def inventory():
    reference = read("agents.md").split("## Built-in viewer and format inventory", 1)[1]
    table = reference.split("### Image and diagram", 1)[0]
    rows = {}
    for line in table.splitlines():
        fields = line.split("|")
        if len(fields) >= 5 and fields[1].strip().endswith("Viewer"):
            name = fields[1].strip()
            if name != "Viewer":
                rows[name] = fields[3]
    ticks = chr(96)
    blocks = re.findall(ticks * 3 + r"text\s+(.*?)" + ticks * 3, reference, re.S)
    images, syntax = (set(block.split()) for block in blocks[:2])
    if len(images) != 91 or len(syntax) != 302:
        raise ValueError("Review changed reference image and syntax declarations")
    # Some rows also mention exports, aliases excluded by the probe, or fallback formats.
    groups = {"ArchiveViewer": 3, "HtmlViewer": 2, "MarkdownViewer": 5, "TextViewer": 2}
    inputs = {}
    for viewer, body in rows.items():
        fields = re.findall(ticks + "([^" + ticks + "]+)" + ticks, body.split("[")[0])
        inputs[viewer] = {token for value in fields[:groups.get(viewer, 1)]
                          for token in value.split() if token.startswith(".") or token == "Thumbs.db"}
    diagrams = reference.split("The web handler covers", 1)[1].split(" [", 1)[0]
    # Only code spans are extensions. Prose such as draw.io is a product name.
    images.update(token for value in diagrams.split(ticks)[1::2]
                  for token in value.split() if token.startswith("."))
    inputs["ImageViewer"] = images | {".svga", "Lottie JSON", "Excalidraw"}
    inputs["TextSyntax"] = syntax
    inputs["TextViewer"].add("readable prefix")
    inputs["PDFViewer"].add("%PDF signature")
    inputs["DumpViewer"].add("minidump signature")
    inputs["ShellViewer"].add("::{GUID}")
    inputs["MediaInfoViewer"].add("manual metadata")
    inputs["VideoViewer"].add("media stream")
    inputs["InfoPanel"] = {"directory", "fallback"}
    media = read("src/windows/media.rs").split("Some(match ext.as_str()", 1)[1].split("_ if", 1)[0]
    playback = {"." + token for line in media.splitlines()
                for token in re.findall(r'"(\w+)"', line.split("=>")[0])}
    playback.update({"ftyp", "RIFF/WAVE", "ID3", "fLaC", "OggS", "EBML"})
    docs = extensions("src/windows/document.rs", "EXT")
    web = {".html", ".htm", ".mhtml", ".mht", ".url"}
    routes = {
        "InfoPanel": ("info", inputs["InfoPanel"]),
        "ArchiveViewer": ("archive", extensions("src/archive.rs", "FORMATS") | {"Thumbs.db"}),
        "ThumbnailViewer": ("thumbnail", extensions("src/thumbnail.rs", "FORMATS")),
        "ImageViewer": ("image", extensions("src/thumbnail.rs", "IMAGES")),
        "TextViewer": ("text", {".txt", "readable prefix"}),
        "CsvViewer": ("table", {"." + token for token in re.findall(
            r'"(\w+)"', read("src/windows/viewers.rs").split("TABLE => [", 1)[1].split("]", 1)[0])}),
        "MarkdownViewer": ("web", docs - web),
        "HtmlViewer": ("web", docs & web),
        "PDFViewer": ("pdf", {".pdf", "%PDF signature"}),
        "VideoViewer": ("media", playback | {"media stream"}),
        "MediaInfoViewer": ("mediainfo", {"manual metadata"}),
    }
    owners = {
        "P4-01": "InfoPanel ThumbnailViewer", "P4-02": "TextViewer TextSyntax",
        "P4-03": "ImageViewer", "P4-04": "ArchiveViewer", "P4-05": "CsvViewer",
        "P4-06": "HtmlViewer MarkdownViewer", "P4-07": "PDFViewer",
        "P4-08": "VideoViewer MediaInfoViewer", "P5-01": "AppViewer",
        "P5-02": "BinaryViewer PEViewer ELFViewer", "P5-03": "CertViewer",
        "P5-04": "ShellViewer PrefetchViewer", "P5-05": "DbViewer",
        "P5-06": "DumpViewer", "P5-07": "FontViewer", "P5-08": "HelixViewer",
        "P5-09": "MailViewer ChmViewer", "P5-10": "OfficeViewer",
    }
    owner = {v: task for task, names in owners.items() for v in names.split()}
    if inputs.keys() != owner.keys() or not all(inputs.values()):
        raise ValueError(f"Review reference families: {inputs.keys() ^ owner.keys()}")
    builtins = set(re.findall(r'const \w+: &str = "(builtin\.\w+)"', read("src/windows/viewers.rs")))
    if builtins != {"builtin." + v for v, _ in routes.values()}:
        raise ValueError("Review changed built-in catalog")
    paired = {("InfoPanel", "directory"): "VIEWER-FOLDER-01",
              ("InfoPanel", "fallback"): "VIEWER-FALLBACK-01",
              ("TextViewer", ".txt"): "SEL-EXPLORER-01",
              ("ImageViewer", ".bmp"): "VIEWER-IMAGE-01",
              ("ArchiveViewer", ".zip"): "VIEWER-ARCHIVE-01",
              ("CsvViewer", ".csv"): "VIEWER-TABLE-01",
              ("PDFViewer", ".pdf"): "VIEWER-PDF-01"}
    for viewer, tokens in sorted(inputs.items()):
        target, declared = routes.get(viewer, ("", set()))
        for token in sorted(tokens | declared):
            case = paired.get((viewer, token))
            if case:
                state = "Observed content"
            elif viewer == "TextSyntax":
                state = "Syntax unchecked"
                target = "text"
            elif token in declared:
                state = "Candidate"
            elif viewer == "TextViewer":
                state = "Special conversion unchecked"
            else:
                state = "No matching dedicated route"
            yield (viewer, token, "reference" if token in tokens else "Rust declaration",
                   "builtin." + target if target and (token in declared or viewer.startswith("Text")) else "",
                   state, owner[viewer], case or f"{viewer}/{token}")


def validate(items):
    ledger = read("docs/parity.md")
    cases = json.loads(read("scripts/reference-smoke-cases.json"))["cases"]
    for case in cases:
        if ledger.count("\n| " + case["id"] + " |") != 1:
            raise ValueError(f"Missing or duplicate replay case {case['id']}")
    for family, token, _, target, _, task, _ in items:
        if f"\n| {family} |" not in ledger or not task:
            raise ValueError(f"Missing acceptance or owner for {family}/{token}")
        if target and ledger.count(f"\n| {target} |") != 2:
            raise ValueError(f"Check default route and activation case for {target}")
    keys = {(row[0], row[1]) for row in items}
    if len(keys) != len(items) or ("ImageViewer", ".io") in keys:
        raise ValueError("Duplicate or spurious route")
    for struct in ("Settings", "TextSettings"):
        body = read("src/settings.rs").split(f"pub struct {struct} {{", 1)[1].split("}", 1)[0]
        for field in re.findall(r"pub (\w+):", body):
            key = ("text." if struct == "TextSettings" else "") + field
            if field != "text" and f"| {key} " not in ledger:
                raise ValueError(f"Missing preference {key}")
    commands = read("src/protocol.rs").split("pub enum Command {", 1)[1].split("}", 1)[0]
    for command in re.findall(r"^    (\w+)", commands, re.M):
        if f"\n| {command} |" not in ledger:
            raise ValueError(f"Missing command {command}")


if __name__ == "__main__":
    items = list(inventory())
    validate(items)
    path = ROOT / "artifacts" / "parity" / "routes.csv"
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8-sig", newline="") as file:
        writer = csv.writer(file)
        writer.writerow(["Family", "Input", "Source", "Candidate", "Evidence", "Owner", "Case"])
        writer.writerows(items)
    print(path, len(items), Counter(row[4] for row in items))
