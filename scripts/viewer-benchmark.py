"""Isolated release diagnostics. Requires Windows, psutil, reportlab and Pillow."""
import ctypes as c
from ctypes import wintypes as w
import json
import math
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time
import wave
import psutil
from reportlab.pdfgen import canvas
from PIL import Image

exe = Path("target/release/rusty-quicklook.exe").resolve(strict=True)
parent = Path("artifacts/native-smoke")
parent.mkdir(parents=True, exist_ok=True)
root = Path(tempfile.mkdtemp(dir=parent)).resolve()
print(root, flush=True)
(root / "settings.json").write_text('{"schema_version":1,"show_tray":false}')
env = dict(os.environ, QUICKLOOK_WRUST_DATA_DIR=str(root), QUICKLOOK_WRUST_TRACE="1")
(root / "small.csv").write_text("a,b\n1,2\n")
(root / "large.csv").write_bytes(b'12,"hello, world",345\n' * 1000000)
(root / "test.md").write_text("# Rusty preview\n\nHello **Windows**\n\n~~~rust\nfn main() {}\n~~~")
(root / "test.html").write_text("<h1>Offline HTML</h1><script>document.body.remove()</script>")
(root / "test.txt").write_text("Text content\n" * 100)
(root / "broken.pdf").write_bytes(b"BAD")
(root / "bad.mp4").write_bytes(b"not playable")
Image.new("RGB", (220, 160), "blue").save(root / "scan.png")
for name, count in [("one.pdf", 1), ("noext", 1), ("long.pdf", 200), ("locked.pdf", 1)]:
    doc = canvas.Canvas(str(root / name), encrypt="sample" if name.startswith("locked") else None)
    for i in range(count):
        doc.setPageRotation(90 if i % 2 else 0)
        doc.setFont("Helvetica", 24)
        doc.drawString(70, 765, f"Rusty PDF page {i + 1}")
        doc.linkURL("https://example.org", (70, 765, 300, 790))
        doc.drawImage(str(root / "scan.png"), 70, 580)
        doc.showPage()
    doc.save()
with wave.open(str(root / "silent.wav"), "wb") as audio:
    audio.setparams((1, 2, 16000, 0, "NONE", "NONE"))
    audio.writeframes(bytes(16000 * 2 * 10))


def command(*args):
    subprocess.run([exe, *args], env=env, check=True, timeout=10)


def memory():
    private = working = 0
    tree = [host] + host.children(recursive=True)
    for p in tree:
        try:
            m = p.memory_info()
            private += m.private
            working += m.rss
        except (psutil.NoSuchProcess, psutil.AccessDenied):
            continue
    return round(private / 2**20, 2), round(working / 2**20, 2), len(tree)


def capture(name):
    # Capture only this diagnostic host's own preview window.
    u = c.WinDLL("user32")
    g = c.WinDLL("gdi32")
    for fn in (u.GetDC, g.CreateCompatibleDC, g.CreateCompatibleBitmap, g.SelectObject):
        fn.restype = c.c_void_p

    @c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    def visit(hwnd, param):
        pid = w.DWORD()
        cls = c.create_unicode_buffer(100)
        u.GetWindowThreadProcessId(hwnd, c.byref(pid))
        u.GetClassNameW(hwnd, cls, 100)
        if pid.value == host.pid and cls.value == "RustyQuicklook.NativePreview" and u.IsWindowVisible(hwnd):
            rect = w.RECT()
            u.GetClientRect(hwnd, c.byref(rect))
            x, y = rect.right, rect.bottom
            dc = w.HDC(u.GetDC(hwnd))
            mem = w.HDC(g.CreateCompatibleDC(dc))
            bmp = w.HBITMAP(g.CreateCompatibleBitmap(dc, x, y))
            old = w.HANDLE(g.SelectObject(mem, bmp))
            if u.PrintWindow(hwnd, mem, 3):
                raw = c.create_string_buffer(x*y*4)
                g.GetBitmapBits(bmp, len(raw), raw)
                img = Image.frombytes("RGB", (x,y), raw.raw, "raw", "BGRX")
                img.thumbnail((490, 340))
                img.save(root / (name + ".png"))
            g.SelectObject(mem, old)
            g.DeleteObject(bmp)
            g.DeleteDC(mem)
            u.ReleaseDC(hwnd, dc)
        return True
    u.EnumWindows(visit, 0)


def events():
    return [json.loads(line) for line in trace.read_bytes().split(b"\n")[:-1]]


process = subprocess.Popen([exe], env=env)
host = psutil.Process(process.pid)
trace = root / "preview-trace.jsonl"
try:
    time.sleep(.8)
    assert process.poll() is None
    print("private MiB, summed RSS MiB, processes", memory(), flush=True)
    for name in os.environ.get("CASES", "small.csv large.csv test.md test.html one.pdf noext long.pdf locked.pdf broken.pdf").split():
        times = []
        samples = []
        for i in range(int(os.environ.get("RUNS", "1"))):
            mark = len(events()) if trace.exists() else 0
            command("--invoke", root / name)
            need = "navigation_completed" if name.endswith((".html",".md",".pdf",".wav",".mp4",".webm")) and name not in ["broken.pdf","bad.mp4"] or name == "noext" else "content_committed"
            for _ in range(300):
                items = events()[mark:]
                end = next((e for e in items if e["event"] == need), None)
                if end:
                    break
                time.sleep(.02)
            if end:
                start = next(e for e in items if e["event"] == "preview_visible")
                times.append(round((end["duration_us"] - start["duration_us"]) / 1000, 1))
            else:
                print("MISSING", name, [e["event"] for e in items], flush=True)
            time.sleep(.8 if not i else .12)
            samples.append(memory())
            if not i:
                capture(name)
            command("--close")
            if not end:
                break
        if times:
            print(name, need, times, "median", statistics.median(times), "p95", sorted(times)[math.ceil(len(times)*.95)-1], "max sampled", max(samples), flush=True)
    time.sleep(5)
    print("after close", memory(), flush=True)
finally:
    if process.poll() is None:
        command("--quit")
        process.wait(8)
