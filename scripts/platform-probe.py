"""Inspect a local Windows build without launching it. Python 3.10+, no packages."""
import argparse
import ctypes as c
from ctypes import wintypes as w
import hashlib
import json
from pathlib import Path
import struct
import sys
import winreg
from xml.etree import ElementTree


def machine(path):
    with path.open("rb") as file:
        if file.read(2) != b"MZ":
            raise ValueError(f"Invalid DOS header in {path.name}")
        file.seek(60)
        file.seek(struct.unpack("<I", file.read(4))[0])
        if file.read(4) != b"PE\0\0":
            raise ValueError(f"Invalid PE header in {path.name}")
        code = struct.unpack("<H", file.read(2))[0]
        return {0x14C: "x86", 0x8664: "x64", 0xAA64: "ARM64"}.get(code, hex(code))


def manifest(path):
    kernel = c.WinDLL("kernel32", use_last_error=True)

    def bind(name, result, *args):
        fn = getattr(kernel, name)
        fn.argtypes = args
        fn.restype = result
        return fn

    load = bind("LoadLibraryExW", w.HMODULE, w.LPCWSTR, w.HANDLE, w.DWORD)
    find = bind("FindResourceW", w.HANDLE, w.HMODULE, c.c_void_p, c.c_void_p)
    size = bind("SizeofResource", w.DWORD, w.HMODULE, w.HANDLE)
    resource = bind("LoadResource", w.HANDLE, w.HMODULE, w.HANDLE)
    lock = bind("LockResource", c.c_void_p, w.HANDLE)
    free = bind("FreeLibrary", w.BOOL, w.HMODULE)
    # LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE
    module = load(str(path), None, 0x22)
    if not module:
        raise c.WinError(c.get_last_error())
    try:
        entry = find(module, 1, 24)  # executable manifest
        if not entry:
            raise c.WinError(c.get_last_error())
        length = size(module, entry)
        data = resource(module, entry)
        ptr = lock(data) if data else None
        if not ptr or not 0 < length < 1024 * 1024:
            raise ValueError("Invalid manifest resource")
        xml = ElementTree.fromstring(c.string_at(ptr, length).rstrip(b"\0"))
        result = dict(xml.find(".//{*}requestedExecutionLevel").attrib)
        for key in ("dpiAwareness", "longPathAware"):
            result[key] = xml.findtext(".//{*}" + key)
        return result
    finally:
        free(module)


def webview():
    key = r"SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
    for name, hive in (("user", winreg.HKEY_CURRENT_USER), ("machine", winreg.HKEY_LOCAL_MACHINE)):
        try:
            with winreg.OpenKey(hive, key, 0, winreg.KEY_READ | winreg.KEY_WOW64_32KEY) as handle:
                yield name, winreg.QueryValueEx(handle, "pv")[0]
        except FileNotFoundError:
            continue


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", type=Path,
                        default=Path(__file__).resolve().parents[1] / "target/release")
    parser.add_argument("--require-pdfium", action="store_true")
    args = parser.parse_args()
    directory = args.directory.resolve()
    host = directory / "rusty-quicklook.exe"
    helper = directory / "rusty-quicklook-thumbnail.exe"
    dll = directory / "runtimes/pdfium/pdfium.dll"
    expected = "6cf559f7cfc9b780802a2416494b3b3043f67be8e09b08037a3b35e6a7002f8b"
    shell = c.WinDLL("shell32")
    explorer = c.create_unicode_buffer(32768)
    if not c.windll.kernel32.GetWindowsDirectoryW(explorer, len(explorer)):
        raise c.WinError()
    policy = manifest(host)
    arch = machine(host)
    worker = machine(helper)
    pdf = "absent"
    if dll.is_file():
        valid = (arch == "x64" and dll.stat().st_size == 8073216
                 and hashlib.sha256(dll.read_bytes()).hexdigest() == expected)
        pdf = machine(dll) if valid else "unverified"
    print(json.dumps(dict(build=sys.getwindowsversion().build,
                          admin_token=bool(shell.IsUserAnAdmin()),
                          explorer_file=machine(Path(explorer.value) / "explorer.exe"),
                          host=arch, helper=worker, manifest=policy,
                          pdfium=pdf, webview_registration=dict(webview())), indent=2))
    if arch != worker or arch not in ("x64", "ARM64"):
        raise SystemExit("Unexpected host or helper architecture")
    if any(policy.get(k) != v for k, v in {
        "level": "asInvoker", "uiAccess": "false",
        "dpiAwareness": "PerMonitorV2", "longPathAware": "true"
    }.items()):
        raise SystemExit("Unexpected executable manifest")
    if pdf == "unverified" or (args.require_pdfium and pdf != arch):
        raise SystemExit("Missing or incompatible PDFium runtime")


if __name__ == "__main__":
    main()
