"""Local Windows diagnostic. Commit time is not a screen-paint measurement."""
import json
import os
from pathlib import Path
import statistics
import struct
import subprocess
import tempfile
import time
import zipfile
import zlib


def png(index):
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

    header = struct.pack(">IIBBBBB", 1280, 720, 8, 2, 0, 0, 0)
    rows = (b"\0" + bytes([index, 128, 160]) * 1280) * 720
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def main():
    exe = Path("target/release/rusty-quicklook.exe").resolve(strict=True)
    parent = Path("artifacts/native-smoke")
    parent.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(dir=parent)).resolve()
    print(root)
    for i in range(11):
        (root / f"{i}.png").write_bytes(png(i))
    with zipfile.ZipFile(root / "a.zip", "w") as archive:
        for i in range(250):
            archive.writestr(f"folder/{i}.txt", "Hello")
    (root / "a.txt").write_text("Hello world\n" * 500)
    (root / "settings.json").write_text('{"schema_version":1,"show_tray":false}')
    env = dict(os.environ, QUICKLOOK_WRUST_DATA_DIR=str(root), QUICKLOOK_WRUST_TRACE="1")

    def command(*args):
        subprocess.run([exe, *args], env=env, check=True, timeout=10)

    process = subprocess.Popen([exe], env=env)
    try:
        time.sleep(.6)
        if process.poll() is not None:
            raise RuntimeError("Isolated host failed to start")
        trace = root / "preview-trace.jsonl"
        n = 0
        for group, paths in [("unique", [f"{i}.png" for i in range(11)]),
                             ("repeat", ["0.png"] * 10), ("zip", ["a.zip"] * 11),
                             ("text", ["a.txt"] * 11)]:
            values = []
            for file in paths:
                command("--invoke", root / file)
                n += 1
                for _ in range(600):
                    events = [json.loads(line) for line in trace.read_bytes().split(b"\n")[:-1]]
                    rows = [e for e in events if e["event"] == "content_committed"]
                    if len(rows) >= n:
                        break
                    time.sleep(.015)
                else:
                    raise TimeoutError(file)
                end = rows[n - 1]
                start = next(e for e in events if e["event"] == "preview_visible"
                             and e["window"] == end["window"] and e["generation"] == end["generation"])
                values.append(round((end["duration_us"] - start["duration_us"]) / 1000, 1))
                command("--close")
            print(group, values, "median last 10 (ms)", statistics.median(values[-10:]), flush=True)
    finally:
        if process.poll() is None:
            command("--quit")
            process.wait(6)


if __name__ == "__main__":
    main()
