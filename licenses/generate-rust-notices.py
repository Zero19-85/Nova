"""Regenerate the licence notices of every Rust crate compiled into Nova's and
Echo's shipped binaries:

  licenses/RUST_CRATES_HOST.md  nova-server.exe + nova-relay.exe (x64 Windows),
                                shipped by the Nova installer
  licenses/RUST_CRATES_ECHO.md  the Echo Android library and echo_xbox.dll

Run from the repository root before a release (dependencies change):

    python licenses/generate-rust-notices.py

For each file it walks `cargo metadata` from that product's crates through
normal dependencies only (dev- and build-dependencies never ship), reads each crate's
own LICENSE / COPYING / NOTICE files from the Cargo registry, and writes:

  * one entry per crate: version, SPDX expression, repository, copyright lines
  * every distinct licence text once, with the crates it covers
  * Apache NOTICE files verbatim, as Apache-2.0 section 4(d) requires

The host list is resolved for x86_64-pc-windows-msvc alone. The Echo list
covers both client platforms at once, a superset for either app.
"""
import hashlib
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
# (output file, title, the shipped binaries' crates, target platform or None)
PRODUCTS = [
    ("RUST_CRATES_HOST.md", "the Nova host",
     "`nova-server.exe` and `nova-relay.exe`", ["nova-server", "nova-relay"], "x86_64-pc-windows-msvc"),
    ("RUST_CRATES_ECHO.md", "the Echo clients",
     "the Echo Android library and `echo_xbox.dll`", ["echo-android", "echo-xbox"], None),
]
LICENSE_FILE = re.compile(r"^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE)", re.I)
# Template lines in licence texts, not anyone's actual copyright.
TEMPLATE = re.compile(r"\[yyyy\]|\{yyyy\}|<year>|\[name of copyright owner\]|copyright notice", re.I)


def metadata(platform):
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked"]
    if platform:
        cmd += ["--filter-platform", platform]
    out = subprocess.run(cmd, cwd=ROOT, check=True, capture_output=True).stdout
    return json.loads(out)


def shipped_packages(meta, root_names):
    members = set(meta["workspace_members"])
    pkgs = {p["id"]: p for p in meta["packages"]}
    roots = [i for i in members if pkgs[i]["name"] in root_names]
    if len(roots) != len(root_names):
        raise SystemExit(f"workspace is missing one of {root_names}")
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    seen, stack = set(), list(roots)
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        for dep in nodes[pid]["deps"]:
            if any(k["kind"] is None for k in dep["dep_kinds"]):
                stack.append(dep["pkg"])
    return sorted((pkgs[i] for i in seen - members), key=lambda p: (p["name"], p["version"]))


def read(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        return f.read().replace("\r\n", "\n").strip()


def normalise(text):
    """A licence body with its copyright lines removed, for de-duplication."""
    body = [l for l in text.splitlines() if not re.match(r"\s*(copyright|\(c\)|©)", l, re.I)]
    return re.sub(r"\s+", " ", "\n".join(body)).strip().lower()


def main():
    for out_name, title, binaries, roots, platform in PRODUCTS:
        write_product(out_name, title, binaries, roots, platform)


def write_product(out_name, title, binaries, roots, platform):
    out_path = os.path.join(ROOT, "licenses", out_name)
    crates = shipped_packages(metadata(platform), roots)
    texts = {}      # hash -> (text, [crate labels])
    notices = []    # (label, text)
    entries = []

    for p in crates:
        label = f"{p['name']} {p['version']}"
        cdir = os.path.dirname(p["manifest_path"])
        files = sorted(f for f in os.listdir(cdir)
                       if LICENSE_FILE.match(f) and os.path.isfile(os.path.join(cdir, f)))
        if p.get("license_file"):
            lf = os.path.normpath(os.path.join(cdir, p["license_file"]))
            if os.path.isfile(lf) and os.path.basename(lf) not in files:
                files.append(os.path.relpath(lf, cdir))
        copyrights = []
        for f in files:
            text = read(os.path.join(cdir, f))
            if f.upper().startswith("NOTICE"):
                notices.append((label, text))
                continue
            for line in text.splitlines():
                s = line.strip()
                if re.match(r"(copyright|\(c\)|©)\s", s, re.I) and not TEMPLATE.search(s):
                    if s not in copyrights:
                        copyrights.append(s)
            key = hashlib.sha256(normalise(text).encode()).hexdigest()
            texts.setdefault(key, (text, []))[1].append(label)
        if not copyrights and p.get("authors"):
            copyrights = ["Authors: " + ", ".join(p["authors"])]
        entries.append((label, p.get("license") or "see licence file", p.get("repository") or "",
                        copyrights, bool(files)))

    lines = [
        f"# Rust crates in {title}",
        "",
        "Generated by `licenses/generate-rust-notices.py` from `Cargo.lock`. Do not edit by hand;",
        "re-run the script when dependencies change.",
        "",
        f"{len(entries)} crates are compiled into {binaries}. Each is listed with its",
        "licence and copyright holders; the full licence texts follow.",
        "",
        "## Crates",
        "",
    ]
    for label, lic, repo, cr, has_file in entries:
        lines.append(f"### {label}")
        lines.append(f"- Licence: `{lic}`" + ("" if has_file else " (the crate ships no licence file; the standard text below applies)"))
        if repo:
            lines.append(f"- Source: <{repo}>")
        for c in cr:
            lines.append(f"- {c}")
        lines.append("")

    lines += ["## Licence texts", ""]
    for i, (text, users) in enumerate(sorted(texts.values(), key=lambda t: -len(t[1])), 1):
        shown = ", ".join(users[:12]) + (f", and {len(users) - 12} more" if len(users) > 12 else "")
        lines += [f"### Text {i}", "", f"Used by: {shown}", "", "```text", text, "```", ""]

    if notices:
        lines += ["## NOTICE files", ""]
        for label, text in notices:
            lines += [f"### {label}", "", "```text", text, "```", ""]

    with open(out_path, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(lines))
    print(f"wrote {out_path}: {len(entries)} crates, {len(texts)} distinct licence texts, {len(notices)} NOTICE files")


if __name__ == "__main__":
    sys.exit(main())
