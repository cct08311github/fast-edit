"""Bind each full-scale Windows measurement to one build and check all three."""
import hashlib
import json
import os
from pathlib import Path
import re
import sys

SHOTS = ("window", "tabs", "planted", "planted-dialog", "after-bench")
RUNS = (1, 2, 3)
TARGETS = 110


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def identity():
    env = os.environ
    values = dict(commit=env["GITHUB_SHA"], build=env["PACKAGE_RUN"],
                  editor=env["EDIT_SHA256"], bench=env["BENCH_SHA256"])
    if (values["build"] != f'{env["GITHUB_RUN_ID"]}-{env["GITHUB_RUN_ATTEMPT"]}'
            or not re.fullmatch(r"[0-9a-f]{40}", values["commit"])
            or not all(re.fullmatch(r"[0-9a-f]{64}", values[k]) for k in ("editor", "bench"))):
        raise ValueError("missing or stale package identity")
    return values


def executables(folder, expected):
    for name, key in (("fastedit.exe", "editor"), ("fastedit-bench.exe", "bench")):
        if digest(folder / name) != expected[key]:
            raise ValueError(f"{name} did not match the package")


def evidence(folder):
    report, = folder.glob("FastEdit-量測結果-*.txt")
    text = report.read_bytes().decode("utf-8-sig")
    lines = text.splitlines()
    if (not re.fullmatch(r"FastEdit \S+ 量測結果", lines[0] if lines else "")
            or lines.count("測試位置：本機磁碟，檔案大小比例 1") != 1
            or not text.endswith("\r\n未量測：0 項\r\n未達標或未完成的項目：0\r\n")
            or sum(s.startswith(("未量測：", "未達標或未完成的項目：")) for s in lines) != 2
            or any(s.startswith("未達  ") for s in lines)
            or sum(s.startswith("達標  ") and bool(s[4:].strip()) for s in lines) != TARGETS):
        raise ValueError("missing, incomplete or unsuccessful measurement")
    files = {report.name: digest(report)}
    for name in SHOTS:
        path = folder / f"{name}.png"
        if not path.is_file():
            raise ValueError(f"missing {name} picture")
        with path.open("rb") as image:
            if image.read(8) != b"\x89PNG\r\n\x1a\n":
                raise ValueError(f"invalid {name} picture")
        files[path.name] = digest(path)
    if {p.name for p in folder.iterdir()} - files.keys() - {"verified.json"}:
        raise ValueError("unexpected measurement output")
    return files


def record(folder, expected, run):
    if run not in RUNS:
        raise ValueError("unknown measurement run")
    return {**expected, "run": run, "files": evidence(folder)}


def seal(folder, programs, expected, run):
    executables(programs, expected)
    result = record(folder, expected, run)
    with (folder / "verified.json").open("x", encoding="utf-8") as f:
        json.dump(result, f, sort_keys=True)


def aggregate(root, expected):
    if set(root.iterdir()) != {root / f"measurements-{run}" for run in RUNS}:
        raise ValueError("expected exactly three measurement artifacts")
    for run in RUNS:
        folder = root / f"measurements-{run}"
        result = json.loads((folder / "verified.json").read_text(encoding="utf-8"))
        if result != record(folder, expected, run):
            raise ValueError(f"measurement {run} does not match this run")


if __name__ == "__main__":
    source = identity()
    if sys.argv[1:] == ["check"]:
        executables(Path("exe"), source)
    elif sys.argv[1:] == ["seal"]:
        seal(Path("out"), Path("exe"), source, int(os.environ["MACHINE"]))
    elif sys.argv[1:] == ["aggregate"]:
        aggregate(Path("runs"), source)
        print(f"{len(RUNS)} runs passed {TARGETS} targets each", source)
    else:
        sys.exit("usage: measurements.py check|seal|aggregate")
