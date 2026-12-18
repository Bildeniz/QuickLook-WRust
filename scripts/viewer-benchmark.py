"""Isolated release diagnostics. Requires Windows, psutil, reportlab and Pillow."""
import ctypes as c
from ctypes import wintypes as w
import json
import math
import os
from pathlib import Path
from email.message import EmailMessage
import statistics
import sys
import subprocess
import tempfile
import time
import wave
import psutil
from reportlab.pdfgen import canvas
from PIL import Image

exe = Path(os.getenv("PREVIEW_EXE", "target/release/rusty-quicklook.exe")).resolve(strict=True)
parent = Path("artifacts/native-smoke")
parent.mkdir(parents=True, exist_ok=True)
root = Path(tempfile.mkdtemp(dir=parent)).resolve()
print(root, flush=True)
muted = os.environ.get("UNMUTED") != "1"
(root / "settings.json").write_text(json.dumps(dict(schema_version=1, show_tray=False, mute_videos=muted)))
env = dict(os.environ, QUICKLOOK_WRUST_DATA_DIR=str(root), QUICKLOOK_WRUST_TRACE="1")
(root / "small.csv").write_text("a,b\n1,2\n")
(root / "large.csv").write_bytes(b'12,"hello, world",345\n' * 1000000)
(root / "test.md").write_text("# Rusty preview\n\nHello **Windows**\n\n~~~rust\nfn main() {}\n~~~")
(root / "four.md").write_bytes((b"# Preview\n\n" + b"Small **Markdown** document.\n\n" * 140)[:4096])
(root / "test.html").write_text("<h1>Offline HTML</h1><script>document.body.remove()</script>")
(root / "test.txt").write_text("Text content\n" * 100)
(root / "broken.pdf").write_bytes(b"BAD")
(root / "bad.mp4").write_bytes(b"not playable")
Image.new("RGB", (220, 160), "blue").save(root / "scan.png")
(root / "test.mermaid").write_text("flowchart LR\n  Input --> Preview\n  Preview --> Close\n")
(root / "test.adoc").write_text("= AsciiDoc\n\n== Notes\n\n[source,rust]\n----\nfn main() {}\n----\n")
(root / "test.rst").write_text("Documentation\n=============\n\n.. code-block:: rust\n\n   fn main() {}\n")
mail = EmailMessage()
mail.set_content('<h1>Offline archive</h1><img src="cid:local">', subtype="html")
mail.add_related((root / "scan.png").read_bytes(), "image", "png", cid="<local>")
(root / "test.mht").write_bytes(mail.as_bytes())
for name, count in [("one.pdf", 1), ("noext", 1), ("long.pdf", 200), ("locked.pdf", 1)]:
    doc = canvas.Canvas(str(root / name), encrypt="sample" if name.startswith("locked") else None)
    for i in range(count):
        doc.setPageRotation(90 if i % 2 else 0)
        doc.setFont("Helvetica", 24)
        doc.drawString(70, 500 if i % 2 else 765, f"Rusty PDF page {i + 1}")
        doc.linkURL("https://example.org", (70, 500, 300, 525) if i % 2 else (70, 765, 300, 790))
        doc.drawImage(str(root / "scan.png"), 70, 300 if i % 2 else 580)
        doc.showPage()
    doc.save()
with wave.open(str(root / "silent.wav"), "wb") as audio:
    audio.setparams((1, 2, 16000, 0, "NONE", "NONE"))
    audio.writeframes(bytes(16000 * 2 * 10))


if any(s in os.environ.get("CASES", "") for s in ("movie.mp4", "movie.webm", "unsupported.mp4", "long-video.mp4")):
    sys.path.append("target/viewer-fixture-tools")
    import imageio_ffmpeg
    ffmpeg = imageio_ffmpeg.get_ffmpeg_exe()
    for ext, codec in [("mp4","libx264"), ("webm","libvpx")]:
        subprocess.run([ffmpeg, "-loglevel", "error", "-f", "lavfi", "-i",
                        "testsrc2=size=480x270:duration=4:rate=10", "-c:v", codec,
                        root / f"movie.{ext}"], check=True, timeout=20)
    if "long-video.mp4" in os.environ.get("CASES", ""):
        subprocess.run([ffmpeg, "-loglevel", "error", "-f", "lavfi", "-i",
                        "testsrc2=size=1280x720:duration=18:rate=24", "-c:v", "libx264",
                        "-preset", "ultrafast", "-crf", "17",root / "long-video.mp4"], check=True, timeout=40)
    (root / "movie.vtt").write_text("WEBVTT\n\n00:00:00.000 --> 00:00:03.000\nLocal subtitle\n")
    (root / "unsupported.mp4").write_bytes(b"bad codec" * 50)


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

    check = os.environ.get("CHECK_UI") == "1"
    observed = {}

    @c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    def visit(hwnd, param):
        pid = w.DWORD()
        cls = c.create_unicode_buffer(100)
        u.GetWindowThreadProcessId(hwnd, c.byref(pid))
        u.GetClassNameW(hwnd, cls, 100)
        if pid.value == host.pid and cls.value == "RustyQuicklook.NativePreview" and u.IsWindowVisible(hwnd):
            observed["parent"] = hwnd
            if name == "small.csv":
                class Gui(c.Structure):
                    _fields_ = [("size",w.DWORD),("flags",w.DWORD),("active",w.HWND),
                                ("focus",w.HWND),("rest",w.HWND*4),("caret",w.RECT)]
                ui = Gui()
                ui.size = c.sizeof(ui)
                u.GetGUIThreadInfo(u.GetWindowThreadProcessId(hwnd, None), c.byref(ui))
                observed["grid"] = u.GetForegroundWindow()==hwnd and ui.focus==u.GetDlgItem(hwnd,60)
                print("CSV foreground", u.GetForegroundWindow()==hwnd,
                      "grid focus", ui.focus==u.GetDlgItem(hwnd,60), flush=True)
            if name in ("one.pdf", "long.pdf", "noext", "scan.png", "rotated-page"):
                art = u.GetDlgItem(hwnd, 12)
                if art and u.IsWindowVisible(art):
                    hwnd = art
                else:
                    print("Missing canvas", name, flush=True)
            rect = w.RECT()
            u.GetClientRect(hwnd, c.byref(rect))
            x, y = rect.right, rect.bottom
            dc = w.HDC(u.GetDC(hwnd))
            mem = w.HDC(g.CreateCompatibleDC(dc))
            bmp = w.HBITMAP(g.CreateCompatibleBitmap(dc, x, y))
            old = w.HANDLE(g.SelectObject(mem, bmp))
            pdf_page = name in ("one.pdf", "long.pdf", "noext", "rotated-page")
            # The owner-drawn child can print only its background via PW_RENDERFULLCONTENT.
            # Sample its own displayed client DC instead, excluding other apps.
            if pdf_page:
                observed["center"] = g.GetPixel(dc, x//2, y//2)
                drawn = g.BitBlt(mem, 0, 0, x, y, dc, 0, 0, 0x00CC0020)
            else:
                drawn = u.PrintWindow(hwnd, mem, 3)
            if drawn:
                g.GdiFlush()
                if name in ("one.pdf", "long.pdf", "noext"):
                    print("PDF center", name, hex(observed["center"]), flush=True)
                g.SelectObject(mem, old)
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
    if check and name == "small.csv":
        assert observed.get("grid"), "CSV failed to take keyboard focus"
    if check and name in ("one.pdf","long.pdf","noext"):
        with Image.open(root / (name + ".png")) as pdf:
            counts = pdf.getcolors(pdf.width*pdf.height)
            assert sum(n for n,(r,g,b) in counts if b>195 and r<50 and g<50)>1200, name
            assert pdf.getpixel((pdf.width//2, pdf.height//2)) == (255,255,255), name
        if name=="long.pdf":
            before = len(events())
            u.PostMessageW(observed["parent"], 0x100, 0x22, 1)  # PgDn to this test window
            for _ in range(100):
                if any(e["event"] == "content_committed" for e in events()[before:]):
                    break
                time.sleep(.03)
            else:
                raise AssertionError("Page navigation did not commit")
            capture("rotated-page")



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
        cpu = host.cpu_times()
        samples = []
        for i in range(int(os.environ.get("RUNS", "1"))):
            mark = len(events()) if trace.exists() else 0
            command("--invoke", Path(os.getenv("FIXTURES", root)) / name)
            need = "content_committed"
            if name == "unsupported.mp4":
                need = "media_failed"
            elif name == "silent.wav":
                need = "media_ready"
            elif name in ("movie.mp4", "movie.webm", "long-video.mp4"):
                need = "playing_muted" if muted else "playing"
            elif name.endswith((".html", ".mermaid", ".adoc", ".rst", ".mht")) or name == "locked.pdf":
                need = "navigation_completed"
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
            if not i and name in ("one.pdf", "long.pdf", "noext") and "EXPECT_PDFIUM" in os.environ:
                loaded = any(Path(m.path).name.lower() == "pdfium.dll"
                             for child in host.children(recursive=True) for m in child.memory_maps())
                assert loaded == (os.environ["EXPECT_PDFIUM"] == "1"), (name, loaded)
            if not i:
                capture(name)
            if end and name == "long-video.mp4":
                for _ in range(250):
                    stages = [e["event"] for e in events()[mark:]]
                    if "playback_ended" in stages or "media_failed" in stages:
                        break
                    time.sleep(.1)
                assert "playback_ended" in stages and "media_failed" not in stages, stages
                print("Playback completed", (root/name).stat().st_size, "bytes")
            command("--close")
            if not end:
                raise AssertionError(f"No {need} for {name}")
        if len(times) > 1:
            warm = sorted(times[1:])
            print("first / repeat median / repeat p95", times[0], statistics.median(warm),
                  warm[math.ceil(len(warm)*.95)-1], flush=True)
        cost = host.cpu_times()
        print("Host CPU ms/run", round(1000*(cost.user+cost.system-cpu.user-cpu.system)/len(times), 2))
        if times:
            print(name, need, times, "median", statistics.median(times), "p95", sorted(times)[math.ceil(len(times)*.95)-1], "max sampled", max(samples), flush=True)
    # Interrupt an in-flight WebView and reject late completions.
    for name in ("long.pdf", "test.md", "locked.pdf", "silent.wav"):
        command("--invoke", root / name)
        command("--close")
    command("--invoke", root / "test.txt")
    time.sleep(.8)
    capture("recovery")
    command("--close")
    time.sleep(5)
    print("after close", memory(), flush=True)
    assert process.poll() is None
    if len(host.children(recursive=True)):
        raise AssertionError("Live child after 5 seconds")
finally:
    if process.poll() is None:
        command("--quit")
        process.wait(8)
