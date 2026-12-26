#!/usr/bin/env python3
"""Prints the licences of all libraries in the program.

Most of them ask that their text goes with every copy of a built program.
Usage: third-party.py [target], for example x86_64-unknown-linux-gnu
"""
import json, pathlib, subprocess, sys

command = ["cargo", "metadata", "--format-version=1", "--locked"]
if len(sys.argv) > 1:
    command += ["--filter-platform", sys.argv[1]]
# Windows would take the code page of the country.
sys.stdout.reconfigure(encoding="utf-8")
meta = json.loads(subprocess.run(command, check=True, stdout=subprocess.PIPE).stdout)
packages = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}

# What the program is linked with; not what only builds or tests it.
todo = [p["id"] for p in meta["packages"] if p["name"] == "uc-app"]
used = set()
while todo:
    i = todo.pop()
    if i not in used:
        used.add(i)
        todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]

print("Ultimate Commander contains these libraries. The texts of their licences follow.\n")
texts = {}
for p in sorted((packages[i] for i in used if packages[i]["source"]), key=lambda p: (p["name"], p["version"])):
    name = f"{p['name']} {p['version']}"
    print(f"{name}: {p['license'] or 'see below'}, {p['repository'] or 'https://crates.io/crates/' + p['name']}")
    for f in sorted(pathlib.Path(p["manifest_path"]).parent.iterdir()):
        if f.is_file() and f.name.lower().startswith(("licen", "copying", "copyright", "notice", "unlicense")):
            texts.setdefault(f.read_text(encoding="utf-8", errors="replace").strip(), []).append(name)
for text, names in texts.items():
    print("\n" + "=" * 78 + "\n" + ", ".join(dict.fromkeys(names)) + "\n" + "-" * 78 + "\n" + text)
