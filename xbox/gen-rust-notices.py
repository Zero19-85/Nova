"""Generate the third-party notices for the Rust bridge (echo_xbox.dll).

    python xbox/gen-rust-notices.py

Writes xbox/EchoXbox/Assets/Licenses/Rust-crates.txt, which the app's About
and licenses screen shows and the package ships. Re-run it whenever
Cargo.lock changes.

What counts: every crate echo-xbox links into the DLL on the console target
(x86_64-pc-windows-msvc, what build-bridge.ps1 builds). Dependencies reached
only through build or dev edges are left out (build scripts and tests do not
ship). Proc-macro crates are kept: they generate code that does. Workspace
crates are Nova's own and are left out.

Each crate's licence files are read from its own package directory, so the
copyright lines are the crate's own. Identical texts are printed once, with
every crate that carries them listed above. A crate offered under a choice
that includes MIT ("MIT OR Apache-2.0") is used under MIT, so only its MIT
file is printed.
"""

import json
import re
import os
import subprocess
import sys
from collections import OrderedDict

TARGET = "x86_64-pc-windows-msvc"
ROOT_CRATE = "echo-xbox"
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(REPO, "xbox", "EchoXbox", "Assets", "Licenses", "Rust-crates.txt")
LICENSE_PREFIXES = ("license", "licence", "copying", "notice", "unlicense", "copyright")


def metadata():
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked",
         "--filter-platform", TARGET],
        cwd=REPO, check=True, capture_output=True, text=True, encoding="utf-8",
    ).stdout
    return json.loads(out)


def shipped_packages(meta):
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    workspace = set(meta["workspace_members"])
    root = next(i for i in workspace if packages[i]["name"] == ROOT_CRATE)

    seen, stack = {root}, [root]
    while stack:
        for dep in nodes[stack.pop()]["deps"]:
            kinds = {k["kind"] for k in dep["dep_kinds"]}
            if kinds <= {"build", "dev"}:   # None = normal dependency
                continue
            if dep["pkg"] not in seen:
                seen.add(dep["pkg"])
                stack.append(dep["pkg"])
    return sorted(
        (packages[i] for i in seen if i not in workspace),
        key=lambda p: (p["name"].lower(), p["version"]),
    )


def mit_is_an_option(expr):
    """True for a pure choice that offers MIT ("MIT OR Apache-2.0", "MIT/Apache-2.0")."""
    if not expr or "AND" in expr or "(" in expr:
        return False
    options = [o.strip() for o in re.split(r"\s+OR\s+|/", expr)]
    return "MIT" in options


def licence_texts(pkg):
    folder = os.path.dirname(pkg["manifest_path"])
    files = []
    for name in sorted(os.listdir(folder)):
        path = os.path.join(folder, name)
        if os.path.isfile(path) and name.lower().startswith(LICENSE_PREFIXES):
            files.append(path)
    # A crate offered under "MIT OR Apache-2.0" is used here under MIT, the
    # licensee's choice: its MIT file carries the crate's own copyright line,
    # and shipping both texts for ~150 crates would only repeat Apache-2.0.
    if mit_is_an_option(pkg.get("license")):
        mit = [f for f in files if "mit" in os.path.basename(f).lower()]
        if mit:
            files = mit
    if pkg.get("license_file"):
        extra = os.path.join(folder, pkg["license_file"])
        if os.path.isfile(extra) and extra not in files:
            files.append(extra)
    texts = []
    for path in files:
        with open(path, encoding="utf-8", errors="replace") as f:
            body = f.read().replace("\r\n", "\n").strip()
        if body:
            texts.append(body)
    return texts


def main():
    packages = shipped_packages(metadata())
    by_text = OrderedDict()          # normalised text -> (text, [crate labels])
    missing = []
    for pkg in packages:
        label = f"{pkg['name']} {pkg['version']}"
        texts = licence_texts(pkg)
        if not texts:
            missing.append(pkg)
        for text in texts:
            # Compared with whitespace collapsed: the same licence re-wrapped
            # or re-indented by another project is still the same text.
            key = " ".join(text.split())
            by_text.setdefault(key, (text, []))[1].append(label)

    lines = [
        "Rust libraries",
        "==============",
        "",
        "Echo for Xbox's networking, pairing, encryption and stream handling run in",
        "echo_xbox.dll, built from Nova's Rust code. These third-party crates are",
        "compiled into it. Their licences follow, each text once, with the crates",
        "that carry it. A crate offered under a choice that includes MIT",
        "(\"MIT OR Apache-2.0\") is used under MIT, so only its MIT text is shown.",
        "",
        f"{len(packages)} crates:",
        "",
    ]
    width = max(len(f"{p['name']} {p['version']}") for p in packages)
    for pkg in packages:
        label = f"{pkg['name']} {pkg['version']}"
        lines.append(f"  {label.ljust(width)}  {pkg.get('license') or 'see text below'}")
    for pkg in missing:
        # No licence file in the published crate: its declared SPDX licence
        # is all there is, and the standard text for it appears below via
        # another crate whenever one carries it.
        lines.append("")
        lines.append(f"Note: {pkg['name']} {pkg['version']} ships no licence file; "
                     f"it is distributed under {pkg.get('license')}.")
    for text, crates in by_text.values():
        lines += ["", "", "-" * 78, "Used by: " + ", ".join(crates), "-" * 78, "", text]

    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(lines) + "\n")
    print(f"{len(packages)} crates, {len(by_text)} distinct texts, "
          f"{len(missing)} without a licence file -> {OUT} "
          f"({os.path.getsize(OUT) // 1024} KB)")
    for pkg in missing:
        print(f"  no licence file: {pkg['name']} {pkg['version']} ({pkg.get('license')})")


if __name__ == "__main__":
    sys.exit(main())
