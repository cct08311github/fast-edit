"""Writes THIRD-PARTY-LICENSES.txt; with --check fails if the committed file is not what would be written.

Needs the crates fetched (`cargo fetch --locked`). Covers what ends up in fastedit.exe:
  * normal dependencies for x86_64-pc-windows-msvc. Development and build dependencies are left out.
  * procedural macros: the code a macro writes is compiled into the program, so the macro crate
    itself is listed; what the macro only runs with while compiling (syn, quote, ...) is not.
  * the Rust standard library, from the notices that come with the toolchain.
  * top-level data licences in licenses/ (except README.md); reject hidden or nested entries.
"""
import argparse, html, json, os, re, subprocess, sys, tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "THIRD-PARTY-LICENSES.txt"
TARGET = "x86_64-pc-windows-msvc"
PROGRAM = "fastedit"
# Crates from crates.io inside the standard library of the Windows target: the ones that have
# a library file in that target's toolchain. A crate in neither list stops the run, so that a
# new toolchain is looked at again.
STD_LINKED = {"cfg-if", "hashbrown", "rustc-demangle"}
STD_ELSEWHERE = {
    "cc", "dlmalloc", "foldhash", "fortanix-sgx-abi", "getopts", "gimli", "hermit-abi", "libc", "moto-rt", "r-efi",
    "r-efi-alloc", "rand", "rand_core", "rand_xorshift", "rustc-literal-escaper", "shlex", "unwinding", "vex-sdk",
    "wasip1", "wasip2", "wasip3", "wit-bindgen",
}
# Licence files of a crate, by licence.
FILES = {
    "MIT": ["license-mit", "license-mit.txt", "license-mit.md"],
    "Apache-2.0": ["license-apache", "license-apache-2.0", "license-apache.txt", "license-apache.md"],
    "BSD-3-Clause": ["license-bsd", "license-bsd-3-clause"],
    "Unicode-3.0": ["license-unicode", "unicode-license"],
    "Unlicense": ["unlicense"],
}
# Where a crate names a licence file in its own way.
OWN_FILES = {("encoding_rs", "BSD-3-Clause"): "license-whatwg"}
# Accepted when a crate has one licence only.
SINGLE = ["license", "license.txt", "license.md"]
NOTICE_PREFIXES = ("copyright", "notice")
NOTICE_NAME = re.compile(r"(?:^|[._ -])(?:unlicen[cs]e|licen[cs]e|copying|notices?|copyright)", re.I)
# Exactly these two pinned wrappers explain the declared choice, with no
# additional terms. Keep the selected full text and recheck any change.
CHOICE_ONLY = {"aho-corasick 1.1.5", "memchr 2.8.4"}
CHOICE_TEXT = ("This project is dual-licensed under the Unlicense and MIT licenses.\n\n"
               "You may use this code under the terms of either license.")


class Problem(Exception):
    pass


def clean(text):
    """One form for the same text, whatever its line ends."""
    lines = [line.rstrip() for line in text.replace("\r\n", "\n").replace("\r", "\n").lstrip("\ufeff").split("\n")]
    return "\n".join(lines).strip("\n")


def choose(expression, allowed):
    """The licences to comply with, taking the earliest allowed one of each choice; None if there is none."""
    tokens = re.findall(r"\(|\)|/|[^\s()/]+", expression)

    def either():
        options = [both()]
        while tokens and tokens[0] in ("OR", "/"):
            tokens.pop(0)
            options.append(both())
        usable = [o for o in options if o is not None]
        return min(usable, key=lambda o: sorted(map(allowed.index, o), reverse=True)) if usable else None

    def both():
        parts = [one()]
        while tokens and tokens[0] == "AND":
            tokens.pop(0)
            parts.append(one())
        return None if None in parts else list(dict.fromkeys(x for p in parts for x in p))

    def malformed():
        raise Problem(f"invalid licence expression: {expression!r}")

    def identifier():
        if not tokens or tokens[0] in ("(", ")", "/", "OR", "AND", "WITH"):
            malformed()
        return tokens.pop(0)

    def one():
        if tokens and tokens[0] == "(":
            tokens.pop(0)
            inner = either()
            if not tokens or tokens.pop(0) != ")":
                malformed()
            return inner
        t = identifier()
        if tokens and tokens[0] == "WITH":
            tokens.pop(0)
            identifier()
            return None
        return [t] if t in allowed else None

    result = either()
    if tokens:
        malformed()
    return result


def notices(name, expression, files, allowed):
    """(adopted licences, texts) of one crate. `files` maps file names to their text."""
    if not expression:
        raise Problem(f"{name}: no licence expression")
    adopted = choose(expression, allowed)
    if adopted is None:
        raise Problem(f"{name}: licence '{expression}' is not allowed by deny.toml")
    # Only declared alternatives may be omitted. A second file for an
    # option, even a case-only variant, needs a deliberate decision.
    choices = {}
    for licence in set(re.findall(r"[\w.-]+", expression)) - {"AND", "OR", "WITH"}:
        own = OWN_FILES.get((name.split()[0], licence))
        names = [own] if own else FILES.get(licence, [])
        if expression == licence:
            names = names + SINGLE
        for filename in names:
            choices[filename] = licence

    sources, attributions = {}, []
    for n in sorted(files, key=lambda n: (n.lower(), n)):
        text = clean(files[n])
        if n.lower().startswith(NOTICE_PREFIXES):
            if text:
                attributions.append(text)
            continue
        if (n == "COPYING" and name in CHOICE_ONLY and expression == "Unlicense OR MIT"
                and text == CHOICE_TEXT):
            continue
        licence = choices.get(n.lower())
        if licence is None or licence in sources:
            raise Problem(f"{name}: review additional notice {n}")
        sources[licence] = text
    for licence in adopted:
        if not sources.get(licence):
            raise Problem(f"{name}: no licence file for {licence}")
    return adopted, [sources[licence] for licence in adopted] + attributions


def render(sections):
    """`sections` is [(title, [(name, description, texts)])]; equal texts are written once."""
    numbers, users, listing = {}, [], []
    for title, entries in sections:
        listing += ["", f"## {title}", ""]
        for name, description, texts in sorted(entries, key=lambda e: e[0]):
            used = []
            for text in texts:
                if text not in numbers:
                    numbers[text] = len(numbers) + 1
                    users.append([])
                n = numbers[text]
                if name not in users[n - 1]:
                    users[n - 1].append(name)
                if n not in used:
                    used.append(n)
            refs = "".join(f"[{n}]" for n in used)
            listing.append(f"- {name}：{description}　全文 {refs}")
    out = [
        "FastEdit 第三方授權",
        "",
        "本檔由 tools/licences.py 產生，請勿手動修改。",
        "列出內含於 fastedit.exe 的第三方元件與資料。可選擇授權的元件，只附採用的那一份。",
        "FastEdit 本身採用 MIT 授權，見 LICENSE。",
    ] + listing + ["", "## 授權全文"]
    for text, n in numbers.items():
        out += ["", "=" * 78, f"[{n}] {'、'.join(users[n - 1])}", "=" * 78, "", text]
    return "\n".join(out) + "\n"


def run(*args):
    return subprocess.run(args, cwd=ROOT, check=True, capture_output=True, encoding="utf-8").stdout


def linked_packages(meta):
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    start = [i for i in meta["workspace_members"] if packages[i]["name"] == PROGRAM]
    if len(start) != 1:
        raise Problem(f"expected one workspace package named {PROGRAM}")
    seen, todo = set(), list(start)
    while todo:
        i = todo.pop()
        if i in seen:
            continue
        seen.add(i)
        if any("proc-macro" in t["kind"] for t in packages[i]["targets"]):
            continue
        todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    return [packages[i] for i in seen - set(meta["workspace_members"])]


def read_notice(path, label):
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, UnicodeError) as e:
        raise Problem(f"{label}: cannot read UTF-8 text ({type(e).__name__})") from e


def data_notices(package, folder):
    """Extra terms attached to data shipped inside a dependency."""
    relative = "src/unicode_tables/LICENSE-UNICODE" if package == "regex-syntax" else None

    def unreadable(error):
        raise Problem(f"{package}: cannot inspect package ({type(error).__name__})") from error

    # Top-level licence choices are checked separately. Require an explicit
    # decision for new terms in e.g. generated tables and vendored sources.
    for root, dirs, files in os.walk(folder, onerror=unreadable):
        for name in dirs + files:
            path = Path(root) / name
            if path.is_symlink() or (hasattr(path, "is_junction") and path.is_junction()):
                raise Problem(f"{package}: unexpected link {path.relative_to(folder).as_posix()}")
        for name in dirs:
            if NOTICE_NAME.search(name):
                entry = (Path(root) / name).relative_to(folder).as_posix()
                # This is the Win32 API namespace. Continue walking its
                # contents, so any actual additional terms are checked.
                if package in {"windows", "windows-sys"} and entry == "src/Windows/Win32/Security/LicenseProtection":
                    continue
                raise Problem(f"{package}: review additional notice directory {entry}")
        if Path(root) == folder:
            continue
        for name in files:
            if not NOTICE_NAME.search(name):
                continue
            entry = (Path(root) / name).relative_to(folder).as_posix()
            if entry != relative:
                raise Problem(f"{package}: review additional notice {entry}")
    if relative is None:
        return []
    path = folder / relative
    if not path.is_file() or not (text := clean(read_notice(path, f"{package}: {relative}"))):
        raise Problem(f"{package}: missing or empty {relative}")
    return [text]


def licence_dir(package, folder):
    """Only the pinned, first-party protocol inherits its repository licence."""
    if package["name"] != "fast-protocol":
        return folder
    git = "git+https://github.com/cct08311github/fast-common"
    if (not re.fullmatch(re.escape(git) + r"\?rev=([0-9a-f]{40})#\1", package["source"] or "")
            or folder.parts[-2:] != ("protocol", "rust") or package["license"] != "MIT"):
        raise Problem("fast-protocol: expected the shared repository at a pinned revision")
    return folder.parent.parent


def package_notices(package, folder):
    root = licence_dir(package, folder)
    files = {}
    for directory in ([folder, root] if folder != root else [folder]):
        for path in directory.iterdir():
            if not NOTICE_NAME.search(path.name):
                continue
            label = f"{package['name']} {package['version']}"
            if (directory != root or path.is_symlink() or not path.is_file()
                    or (hasattr(path, "is_junction") and path.is_junction())):
                raise Problem(f"{label}: review additional notice {path.name}")
            files[path.name] = read_notice(path, f"{label}: {path.name}")
    return files


def crates(allowed):
    args = ("cargo", "metadata", "--locked", "--offline", "--format-version", "1", "--filter-platform", TARGET)
    packages = linked_packages(json.loads(run(*args)))
    bench = linked_packages(json.loads(run(*args, "--features", "fastedit/bench")))
    if {p["id"] for p in packages} != {p["id"] for p in bench}:
        raise Problem("bench and editor dependencies differ; verify both licence lists")
    entries = []
    for p in packages:
        folder = Path(p["manifest_path"]).parent
        extra = data_notices(p["name"], folder)
        files = package_notices(p, folder)
        name = f"{p['name']} {p['version']}"
        adopted, texts = notices(name, p["license"], files, allowed)
        texts.extend(extra)
        macro = "（程序巨集）" if any("proc-macro" in t["kind"] for t in p["targets"]) else ""
        entries.append((name, f"授權標示 {p['license']}，採用 {' 與 '.join(adopted)}{macro}", texts))
    return entries


def standard_library(allowed):
    docs = Path(run("rustc", "--print", "sysroot").strip()) / "share" / "doc" / "rust"
    try:
        page = (docs / "COPYRIGHT-library.html").read_text(encoding="utf-8")
        inside, outside = page.split('<h2 id="out-of-tree-dependencies">')
    except (OSError, ValueError) as e:
        raise Problem(f"standard library: the toolchain's notices cannot be read ({e})")
    def field(block, pattern, name):
        match = re.search(pattern, block, re.S)
        if not match or not match[1].strip():
            raise Problem(f"standard library: missing or malformed {name}")
        return html.unescape(match[1])

    def licence_text(licence):
        try:
            text = clean((docs / "licenses" / f"{licence}.txt").read_text(encoding="utf-8"))
        except (OSError, UnicodeError) as e:
            raise Problem(f"standard library: cannot read {licence} ({e})") from e
        if not text:
            raise Problem(f"standard library: empty {licence}")
        return text

    # Apache-2.0 first: the toolchain's MIT text is a blank form without a copyright line.
    order = sorted(allowed, key=lambda x: x != "Apache-2.0")
    entries = []
    root_seen = False
    for block in inside.split("<b>File/Directory:</b>")[1:]:
        path = field(block, r"<code>([^<]*)</code>", "file or directory")
        root_seen |= path == "."
        if "fuchsia" in path:  # not compiled for Windows
            continue
        expression = field(block, r"<b>License:</b>\s*([^<]*)</p>", "licence")
        owners = [html.unescape(o) for o in re.findall(r"<b>Copyright:</b>\s*(.*?)</p>", block, re.S)]
        if not owners or any(not o.strip() for o in owners):
            raise Problem(f"standard library: missing copyright for {path}")
        adopted = choose(expression, order)
        if adopted is None:
            raise Problem(f"standard library {path}: licence '{expression}' is not allowed by deny.toml")
        texts = [licence_text(x) for x in adopted]
        name = "Rust 標準函式庫" if path == "." else f"Rust 標準函式庫 {path}"
        description = f"授權標示 {expression}，採用 {' 與 '.join(adopted)}；Copyright {'; '.join(owners)}"
        entries.append((name, description, texts))
    if not root_seen:
        raise Problem("standard library: missing root notice")
    missing = set(STD_LINKED)
    for block in outside.split("<h3>")[1:]:
        title = field(block, r"📦\s*([^<]*)</h3>", "crate title")
        match = re.fullmatch(r"(.+?)-(\d+\.\d+\.\d+(?:[-+][\w.+-]+)?)", title)
        if not match:
            raise Problem(f"standard library: invalid crate title {title}")
        crate, version = match.groups()
        if crate in STD_ELSEWHERE:
            continue
        if crate not in STD_LINKED:
            raise Problem(f"standard library: unknown crate {title}; add it to STD_LINKED or STD_ELSEWHERE")
        missing.discard(crate)
        expression = field(block, r"<b>License:</b>\s*([^<]*)</p>", "licence")
        files = {f: html.unescape(t) for f, t in re.findall(r"<summary><code>(.*?)</code></summary>\s*<pre>(.*?)</pre>", block, re.S)}
        name = f"{crate} {version}（標準函式庫）"
        adopted, texts = notices(name, expression, files, allowed)
        entries.append((name, f"授權標示 {expression}，採用 {' 與 '.join(adopted)}", texts))
    if missing or not entries:
        raise Problem(f"standard library: expected notices are missing {sorted(missing)}")
    return entries


def data(folder):
    entries = []
    if folder.is_symlink() or not folder.is_dir():
        raise Problem("licenses: expected a directory")
    try:
        files = sorted(folder.iterdir(), key=lambda f: f.name)
    except OSError as e:
        raise Problem("licenses: cannot list files") from e
    for f in files:
        if f.name.startswith(".") or f.is_symlink() or not f.is_file():
            raise Problem(f"licenses/{f.name}: expected a non-hidden regular file at the top level")
        if f.name == "README.md":
            continue
        text = clean(read_notice(f, f"licenses/{f.name}"))
        if not text:
            raise Problem(f"licenses/{f.name}: empty")
        entries.append((f.stem, f"licenses/{f.name}", [text]))
    return entries


def generate():
    allowed = tomllib.loads((ROOT / "deny.toml").read_text(encoding="utf-8"))["licenses"]["allow"]
    sections = [("Rust 套件", crates(allowed)), ("Rust 標準函式庫", standard_library(allowed))]
    extra = data(ROOT / "licenses")
    if extra:
        sections.append(("資料", extra))
    return render(sections).encode("utf-8")


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args(argv)
    if argv and not args.check:
        parser.error("omit all arguments to write the licence file")
    try:
        text = generate()
    except Problem as e:
        sys.exit(f"licences: {e}")
    except (OSError, ValueError, KeyError, TypeError) as e:
        sys.exit(f"licences: invalid or unreadable input ({type(e).__name__})")
    except subprocess.CalledProcessError as e:
        sys.exit(f"licences: {' '.join(e.cmd)} failed\n{e.stderr}")
    if args.check:
        if not OUTPUT.is_file() or OUTPUT.read_bytes() != text:
            sys.exit(f"licences: {OUTPUT.name} is out of date; run python3 tools/licences.py and commit it")
        print("ok     ", OUTPUT.name, len(text), "bytes")
    else:
        OUTPUT.write_bytes(text)
        print("wrote  ", OUTPUT.name, len(text), "bytes")


if __name__ == "__main__":
    main(sys.argv[1:])
