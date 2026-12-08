#!/usr/bin/env python3
"""Builds the Windows package: blotter.exe in a folder with the GStreamer
libraries and plugins it needs, so nothing else has to be installed.

    python package.py <blotter.exe> <GStreamer root> <output folder>

The GStreamer root is the MSVC install, such as
C:\\gstreamer\\1.0\\msvc_x86_64. Libraries are found by following the DLL
imports of the executable and the plugins, so only what is used is copied.
Needs `pefile` (pip install pefile).
"""

import os
import shutil
import sys
from pathlib import Path

import pefile

# The plugins video playback needs (lib/gstreamer-1.0/gst<name>.dll).
PLUGINS = [
    "coreelements",  # filesrc, queue, ...
    "typefindfunctions",  # file type detection
    "playback",  # playbin, decodebin
    "app",  # appsink
    "videoconvertscale",  # videoconvert
    "isomp4",  # MP4 / MOV
    "matroska",  # MKV / WebM
    "videoparsersbad",  # h264parse, h265parse, ...
    "libav",  # FFmpeg decoders: H.264, HEVC, ProRes, VP8/9, ...
    "vpx",  # VP8 / VP9
    "mediafoundation",  # cameras and capture cards (mfvideosrc)
    "videotestsrc",  # the test camera, for smoke tests
]

# Microsoft's C++ runtime, which may be shipped next to the app.
VC_RUNTIME = ("vcruntime140", "msvcp140", "concrt140")

HERE = Path(__file__).resolve().parent


def imports(path: Path) -> list[str]:
    pe = pefile.PE(str(path), fast_load=True)
    pe.parse_data_directories(
        directories=[
            pefile.DIRECTORY_ENTRY["IMAGE_DIRECTORY_ENTRY_IMPORT"],
            pefile.DIRECTORY_ENTRY["IMAGE_DIRECTORY_ENTRY_DELAY_IMPORT"],
        ]
    )
    names = [
        entry.dll.decode()
        for attr in ("DIRECTORY_ENTRY_IMPORT", "DIRECTORY_ENTRY_DELAY_IMPORT")
        for entry in getattr(pe, attr, [])
    ]
    pe.close()
    return names


def main() -> int:
    if len(sys.argv) != 4:
        print(__doc__, file=sys.stderr)
        return 2
    exe, root, out = (Path(a) for a in sys.argv[1:])
    if out.exists():
        shutil.rmtree(out)
    (out / "gstreamer-1.0").mkdir(parents=True)

    gst_bin = root / "bin"
    system32 = Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32"
    available = {p.name.lower(): p for p in gst_bin.glob("*.dll")}

    todo = [Path(shutil.copy2(exe, out))]
    missing = []
    for name in PLUGINS:
        src = root / "lib" / "gstreamer-1.0" / f"gst{name}.dll"
        if src.is_file():
            todo.append(Path(shutil.copy2(src, out / "gstreamer-1.0")))
        else:
            missing.append(src.name)
    if missing:
        print(f"missing plugins: {', '.join(missing)}", file=sys.stderr)
        return 1

    scanner = root / "libexec" / "gstreamer-1.0" / "gst-plugin-scanner.exe"
    if scanner.is_file():
        todo.append(Path(shutil.copy2(scanner, out)))
    else:
        print(f"warning: no {scanner}; plugins will be scanned in-process")

    seen = set()
    while todo:
        for dll in imports(todo.pop()):
            key = dll.lower()
            if key in seen:
                continue
            seen.add(key)
            if key in available:
                todo.append(Path(shutil.copy2(available[key], out)))
            elif key.startswith(VC_RUNTIME) and (system32 / dll).is_file():
                shutil.copy2(system32 / dll, out)
            # Anything else is part of Windows.

    shutil.copy2(HERE / "README.txt", out)
    shutil.copy2(HERE.parent.parent / "LICENSE", out / "LICENSE.txt")

    files = [p for p in out.rglob("*") if p.is_file()]
    size = sum(p.stat().st_size for p in files)
    print(f"{out}: {len(files)} files, {size / 1e6:.0f} MB")
    for p in sorted(files):
        print(f"  {p.relative_to(out)}  {p.stat().st_size / 1e6:.1f} MB")
    return 0


if __name__ == "__main__":
    sys.exit(main())
