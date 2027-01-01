"""Writes the licences of all Rust packages built into the program to assets/LICENSES.txt, those of the server to
server/LICENSES.txt, those of its manager to server/manager/LICENSES.txt.
Run it after every change to Cargo.lock, a test checks that.

    python tools/licenses.py

Where there is a choice, MIT applies, otherwise Apache-2.0. Frameject names the licences of its font and renderer itself,
the ones of noVNC come from vendor/novnc.
"""
import hashlib
import json
import os
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO = Path(os.environ["USERPROFILE"]) / ".cargo/bin/cargo.exe"
WINDOWS = "x86_64-pc-windows-msvc"
LINUX = "x86_64-unknown-linux-gnu"
OWN = {"remoteject", "remoteject-server", "remoteject-server-manager", "transfer-core", "frameject"}
# The crates come without a licence file, the text is the one of https://github.com/wravery/webview2-rs
WEBVIEW2 = "MIT License\n\nCopyright (c) 2021 Bill Avery\n\n" + (ROOT / "vendor/tiny_http/LICENSE-MIT").read_text(encoding="utf-8").replace("\r\n", "\n").split("\n\n", 1)[1].strip()
NOVNC = "HERKUNFT.txt", "LICENSE.txt", "AUTHORS", "docs/LICENSE.MPL-2.0", "docs/LICENSE.BSD-2-Clause", "docs/LICENSE.BSD-3-Clause", "vendor/pako/LICENSE"


def built_in(meta, root):
    """Packages that end up in the program: no build or test dependencies."""
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    todo, seen = [p["id"] for p in meta["packages"] if p["name"] == root], set()
    while todo:
        i = todo.pop()
        if i in seen:
            continue
        seen.add(i)
        todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    return sorted((p for p in meta["packages"] if p["id"] in seen and p["name"] not in OWN), key=lambda p: (p["name"], p["version"]))


def texts(package):
    """Licence texts of a package, the simplest one if there is a choice."""
    folder = Path(package["manifest_path"]).parent
    files = sorted(f for f in folder.iterdir() if f.is_file() and re.match(r"(licen[sc]e|copying|unlicense|notice)", f.name, re.I))
    expression = package["license"] or ""
    if " AND " not in expression and len(files) > 1:
        for wanted in ("mit", "apache", "zlib", "bsl", "bsd"):
            hit = [f for f in files if wanted in f.name.lower()]
            if hit:
                files = hit[:1] + [f for f in files if f.name.lower().startswith("notice")]
                break
    files += sorted(folder.glob("fonts/*.txt"))  # fonts of egui
    return [f.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip() for f in files]


def stamp():
    """Fingerprint of all packages in Cargo.lock, see the test in crates/gui/src/main.rs."""
    found = re.findall(r'^name = "(.+)"\nversion = "(.+)"', (ROOT / "Cargo.lock").read_text().replace("\r\n", "\n"), re.M)
    return hashlib.sha256("".join(f"{n} {v}\n" for n, v in found if n not in OWN).encode()).hexdigest()


def write(root, targets, path, extra=()):
    packages = {}
    for target in targets:
        raw = subprocess.run([CARGO, "metadata", "--format-version", "1", "--locked", "--filter-platform", target], cwd=ROOT, capture_output=True, check=True).stdout
        packages |= {p["id"]: p for p in built_in(json.loads(raw), root)}
    packages = sorted(packages.values(), key=lambda p: (p["name"], p["version"]))
    groups, missing = defaultdict(list), []
    for p in packages:
        found = [WEBVIEW2] if p["name"].startswith("webview2-com") else texts(p)
        if not found:
            missing.append(p)
        for t in found:
            groups[t].append(p)
    unknown = [p["name"] for p in missing if "Apache-2.0" not in (p["license"] or "") and p["name"] != "clipboard-win"]
    if unknown:
        sys.exit(f"No licence text: {', '.join(unknown)}")
    out = list(extra) + ["# Rust packages\n\nThese packages are built into the program, their texts follow below:"]
    out.append("\n".join(f"{p['name']} {p['version']}: {p['license']}, {p['repository'] or 'https://crates.io/crates/' + p['name']}" for p in packages))
    if missing:
        out.append("Without a license file of their own. Apache-2.0 applies, for clipboard-win BSL-1.0, the texts are below:\n\n" + "\n".join(f"{p['name']} {p['version']}" + (f", {', '.join(p['authors'])}" if p["authors"] else "") for p in missing))
    for text, users in sorted(groups.items(), key=lambda g: (-len(g[1]), g[1][0]["name"])):
        out.append("# " + ", ".join(sorted({p["name"] for p in users})) + "\n\n" + text)
    (ROOT / path).write_text("\n\n".join(out) + "\n\n", encoding="utf-8", newline="\n")
    print(f"{path}: {len(packages)} packages, {len(groups)} texts, without a file: {', '.join(p['name'] + ' (' + str(p['license']) + ')' for p in missing) or 'none'}")


def main():
    novnc = "# noVNC\n\n" + "\n\n".join(f"==== {f} ====\n\n" + (ROOT / "vendor/novnc" / f).read_text(encoding="utf-8").replace("\r\n", "\n").strip() for f in NOVNC)
    write("remoteject", [WINDOWS], "assets/LICENSES.txt", [novnc])
    write("remoteject-server", [WINDOWS, LINUX], "server/LICENSES.txt")
    write("remoteject-server-manager", [WINDOWS], "server/manager/LICENSES.txt")
    (ROOT / "tools/licenses.stamp").write_text(stamp() + "\n", newline="\n")


if __name__ == "__main__":
    sys.exit(main())
