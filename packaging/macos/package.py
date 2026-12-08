#!/usr/bin/env python3
"""Builds Blotter.app: the executable with the GStreamer libraries and
plugins it needs, so nothing else has to be installed.

    python3 package.py <blotter> <GStreamer root> <version> <output folder>

The GStreamer root is the official framework's, normally
/Library/Frameworks/GStreamer.framework/Versions/1.0. Libraries are found
by following the load commands of the executable and the plugins, so only
what is used is copied. Every library lands in Contents/Frameworks and is
found through @rpath; nothing may point at the installed framework.

The app is ad-hoc signed (Apple Silicon runs nothing unsigned), not signed
with a Developer ID: macOS asks before opening it the first time.
"""

import plistlib
import shutil
import subprocess
import sys
from pathlib import Path

# The plugins video playback and cameras need
# (lib/gstreamer-1.0/libgst<name>.dylib). Keep in step with
# packaging/windows/package.py, apart from the camera plugin.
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
    "applemedia",  # cameras and capture cards (avfvideosrc)
    "videotestsrc",  # the test camera, for smoke tests
]

HERE = Path(__file__).resolve().parent
ICON_SVG = HERE.parent / "linux" / "io.github.greenjon.blotter.svg"


def run(*args: str) -> str:
    done = subprocess.run(args, capture_output=True, text=True)
    if done.returncode != 0:
        raise SystemExit(f"{' '.join(args)} failed ({done.returncode}):\n{done.stderr}{done.stdout}")
    return done.stdout


def install_name(path: Path) -> str | None:
    lines = run("otool", "-D", str(path)).splitlines()
    return lines[1].strip() if len(lines) > 1 else None


def dependencies(path: Path) -> list[str]:
    """The libraries `path` loads (all architectures), without itself."""
    own = install_name(path)
    deps = []
    for line in run("otool", "-L", str(path)).splitlines():
        if not line.startswith("\t"):
            continue
        dep = line.strip().split(" (compatibility")[0]
        if dep != own and dep not in deps:
            deps.append(dep)
    return deps


def rpaths(path: Path) -> list[str]:
    out, lines = [], run("otool", "-l", str(path)).splitlines()
    for i, line in enumerate(lines):
        if line.strip() == "cmd LC_RPATH":
            for follow in lines[i + 1 : i + 4]:
                follow = follow.strip()
                if follow.startswith("path "):
                    path_value = follow[len("path ") :].split(" (offset")[0]
                    if path_value not in out:
                        out.append(path_value)
    return out


def resolve(dep: str, root: Path, origin: Path) -> Path | None:
    """The GStreamer file `dep` names, or None for a system library."""
    if dep.startswith("@rpath/"):
        rest = dep[len("@rpath/") :]
        for candidate in (root / rest, root / "lib" / Path(rest).name):
            if candidate.is_file():
                return candidate
        raise SystemExit(f"{origin.name}: cannot find {dep} in {root}")
    if dep.startswith("@loader_path/"):
        candidate = (origin.parent / dep[len("@loader_path/") :]).resolve()
        return candidate if candidate.is_file() else None
    if "GStreamer.framework" in dep:
        rest = dep.split("/Versions/1.0/", 1)[-1]
        return root / rest
    return None


def make_icon(resources: Path) -> str | None:
    """Blotter.icns from the SVG icon, if rsvg-convert is installed."""
    if not shutil.which("rsvg-convert"):
        print("rsvg-convert not found: the app gets no icon", file=sys.stderr)
        return None
    iconset = resources / "Blotter.iconset"
    iconset.mkdir()
    for size in (16, 32, 128, 256, 512):
        for scale in (1, 2):
            suffix = "" if scale == 1 else "@2x"
            px = size * scale
            run(
                "rsvg-convert", "-w", str(px), "-h", str(px), str(ICON_SVG),
                "-o", str(iconset / f"icon_{size}x{size}{suffix}.png"),
            )
    run("iconutil", "-c", "icns", str(iconset), "-o", str(resources / "Blotter.icns"))
    shutil.rmtree(iconset)
    return "Blotter.icns"


def main() -> int:
    if len(sys.argv) != 5:
        print(__doc__, file=sys.stderr)
        return 2
    exe, root, version, out = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3], Path(sys.argv[4])
    app = out / "Blotter.app"
    if app.exists():
        shutil.rmtree(app)
    contents = app / "Contents"
    macos, frameworks, resources = contents / "MacOS", contents / "Frameworks", contents / "Resources"
    # Directly in PlugIns: codesign takes any folder inside Frameworks
    # for a malformed bundle.
    plugin_dir = contents / "PlugIns"
    for d in (macos, frameworks, plugin_dir, resources):
        d.mkdir(parents=True)

    # (bundled copy, original, rpath to set)
    todo: list[tuple[Path, Path, str]] = []

    def add(src: Path, dest: Path, rpath: str) -> None:
        shutil.copy2(src, dest)
        dest.chmod(0o755)
        todo.append((dest, src, rpath))

    add(exe, macos / "blotter", "@executable_path/../Frameworks")
    scanner = root / "libexec" / "gstreamer-1.0" / "gst-plugin-scanner"
    add(scanner, macos / "gst-plugin-scanner", "@executable_path/../Frameworks")
    missing = []
    for name in PLUGINS:
        src = root / "lib" / "gstreamer-1.0" / f"libgst{name}.dylib"
        if src.is_file():
            add(src, plugin_dir / src.name, "@loader_path/../Frameworks")
        else:
            missing.append(src.name)
    if missing:
        print(f"missing plugins: {', '.join(missing)}", file=sys.stderr)
        return 1

    copied: dict[str, Path] = {}
    done = 0
    while done < len(todo):
        dest, src, rpath = todo[done]
        done += 1
        if dest.parent == frameworks:
            run("install_name_tool", "-id", f"@rpath/{dest.name}", str(dest))
        for dep in dependencies(dest):
            origin = resolve(dep, root, src)
            if origin is None:
                continue
            name = origin.name
            if name not in copied:
                copied[name] = frameworks / name
                add(origin, frameworks / name, "@loader_path")
            new = f"@rpath/{name}"
            if dep != new:
                run("install_name_tool", "-change", dep, new, str(dest))
        for old in rpaths(dest):
            run("install_name_tool", "-delete_rpath", old, str(dest))
        run("install_name_tool", "-add_rpath", rpath, str(dest))

    # Nothing may still point at the installed framework.
    leftovers = [
        f"{f.relative_to(app)}: {dep}"
        for f, _, _ in todo
        for dep in dependencies(f) + rpaths(f)
        if "GStreamer.framework" in dep or dep.startswith("/Library/")
    ]
    if leftovers:
        print("still pointing outside the app:\n  " + "\n  ".join(leftovers), file=sys.stderr)
        return 1

    icon = make_icon(resources)
    info = {
        "CFBundleName": "Blotter",
        "CFBundleDisplayName": "Blotter",
        "CFBundleIdentifier": "io.github.greenjon.blotter",
        "CFBundleExecutable": "blotter",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": version,
        "CFBundleVersion": version,
        "LSMinimumSystemVersion": "11.0",
        "NSHighResolutionCapable": True,
        "LSApplicationCategoryType": "public.app-category.video",
        "NSLocalNetworkUsageDescription": "Blotter listens for OSC and the phone remote on the local network.",
        # Without it, macOS ends the app when it opens a camera.
        "NSCameraUsageDescription": "Blotter shows cameras and capture cards on the surfaces you map.",
        "NSHumanReadableCopyright": "GPL-3.0-or-later",
    }
    if icon:
        info["CFBundleIconFile"] = icon
    with open(contents / "Info.plist", "wb") as f:
        plistlib.dump(info, f)

    # Changing load commands breaks signatures: sign every file again
    # (ad hoc), inside first, then the app, which signs the main executable.
    main_exe = macos / "blotter"
    for f, _, _ in reversed(todo):
        if f != main_exe:
            run("codesign", "--force", "--sign", "-", str(f))
    run("codesign", "--force", "--sign", "-", str(app))
    run("codesign", "--verify", "--strict", "--verbose=2", str(app))

    libs = len(copied)
    size = sum(f.stat().st_size for f in app.rglob("*") if f.is_file()) / 1e6
    print(f"{app}: {len(PLUGINS)} plugins, {libs} libraries, {size:.0f} MB")
    return 0


if __name__ == "__main__":
    sys.exit(main())
