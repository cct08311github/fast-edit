"""Packs the download of FastEdit:
  pack.py <folder with files> <output folder>

Writes FastEdit-<version>-win-x64.zip with every file of the folder under FastEdit/, its .sha256, version.txt and a
copy of tools/release-notes.md. The notes must be headed '## 尚未發佈' or with the version of
.cargo/config.toml (four parts, the first three as in Cargo.toml).
The same input and compression tools give the same bytes.
"""
import hashlib
import io
import pathlib
import re
import sys
import tomllib
import zipfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
FOLDER = "FastEdit/"
PROGRAM = "fastedit.exe"


def version():
    """The released version: four parts, the first three as in Cargo.toml."""
    try:
        config, cargo = (tomllib.loads((ROOT / name).read_text(encoding="utf-8"))
                         for name in (".cargo/config.toml", "Cargo.toml"))
        found = config["env"]["FAST_VERSION"]["value"]
        three = cargo["workspace"]["package"]["version"]
    except (OSError, ValueError, KeyError, TypeError):
        sys.exit("not packed: no version in .cargo/config.toml or Cargo.toml")
    part = r"(0|[1-9][0-9]*)"
    if (not isinstance(found, str) or not re.fullmatch(rf"{part}(\.{part}){{3}}", found)
            or any(int(number) > 65535 for number in found.split("."))):
        sys.exit("not packed: FAST_VERSION is not A.B.C.D with parts up to 65535")
    if found.rsplit(".", 1)[0] != three:
        sys.exit(f"not packed: FAST_VERSION {found} does not begin with the version in Cargo.toml, {three}")
    return found


def notes(release):
    """The release notes, if their first line is one the release job accepts."""
    try:
        data = (ROOT / "tools" / "release-notes.md").read_bytes()
        # Not utf-8-sig: the release job would not accept a byte order mark either.
        title = data.split(b"\n", 1)[0].removesuffix(b"\r").decode("utf-8")
    except (OSError, ValueError):
        sys.exit("not packed: unreadable tools/release-notes.md")
    if title != "## 尚未發佈" and not re.fullmatch(rf"## {re.escape(release)}(\u3000.*)?", title):
        sys.exit(f"not packed: the release notes are headed {title!r}, not version {release}")
    return data


def pack(files):
    packed = io.BytesIO()
    with zipfile.ZipFile(packed, "w") as archive:
        for name, content in sorted(files):
            # Keep file dates and host-specific attributes out of comparisons.
            info = zipfile.ZipInfo(FOLDER + name, (2020, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.create_system = 0
            archive.writestr(info, content, compresslevel=9)
    return packed.getvalue()


def main(arguments):
    if len(arguments) != 2:
        sys.exit(__doc__)
    source, to = map(pathlib.Path, arguments)
    release = version()
    text = notes(release)
    if not source.is_dir():
        sys.exit("not packed: the folder with files is missing")
    found = list(source.iterdir())
    for path in found:
        if path.is_symlink() or not path.is_file():
            sys.exit(f"not packed: {path.name!r} is not a plain file")
    if PROGRAM not in (path.name for path in found):
        sys.exit(f"not packed: {PROGRAM} is missing")
    # Those of an earlier run would go into the upload with these.
    if to.exists() and (not to.is_dir() or any(to.iterdir())):
        sys.exit("not packed: the output folder is in use")
    data = pack([(path.name, path.read_bytes()) for path in found])
    to.mkdir(parents=True, exist_ok=True)
    name = f"FastEdit-{release}-win-x64.zip"
    (to / name).write_bytes(data)
    digest = hashlib.sha256(data).hexdigest()
    (to / (name + ".sha256")).write_bytes(f"{digest}  {name}\n".encode("ascii"))
    (to / "version.txt").write_bytes(f"{release}\n".encode("ascii"))
    (to / "release-notes.md").write_bytes(text)
    print(f"{name}  {digest}")


if __name__ == "__main__":
    main(sys.argv[1:])
