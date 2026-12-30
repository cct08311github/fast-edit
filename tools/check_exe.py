"""Check PE flags, import allowlists and known network library names.

Literal name checks in ASCII and UTF-16LE cannot establish runtime behaviour.
"""
import argparse, hashlib, re, struct, sys
from pathlib import Path

ALLOWED = {
    "kernel32.dll", "user32.dll", "gdi32.dll", "shell32.dll", "comdlg32.dll", "comctl32.dll", "imm32.dll", "ole32.dll",
    "advapi32.dll", "ntdll.dll", "d2d1.dll", "dwrite.dll", "version.dll", "psapi.dll", "bcryptprimitives.dll",
    "combase.dll", "oleaut32.dll",
}
# Must not be in the static import table: delay-loaded, or loaded by name.
DEFERRED = {
    "shell32.dll", "comdlg32.dll", "ole32.dll", "oleaut32.dll", "combase.dll", "advapi32.dll", "psapi.dll", "version.dll",
}
# Network libraries, by name without extension, so that one loaded by name is seen too.
# The program uses none of them, so there is no exception to list.
NETWORK = (
    "ws2_32", "wsock32", "mswsock", "winhttp", "winhttpcom", "wininet", "urlmon", "webio",
    "iphlpapi", "dnsapi", "netapi32", "httpapi", "websocket", "wldap32", "rasapi32", "msquic",
)
# Three letters turn up by chance: the full file name anywhere, the bare name only
# as a whole string. Strings in the program may run into each other.
# Limit: a bare "mpr" with a letter, digit or underscore right before or after it,
# or with no NUL after it, is not seen.
MPR = [
    rb"mpr\.dll",
    rb"m\0p\0r\0\.\0d\0l\0l\0",
    rb"(?<![a-z0-9_])mpr\0",
    rb"(?<![a-z0-9_]\0)m\0p\0r\0\0\0",
]


def network(b):
    low = b.lower()
    found = [n for n in NETWORK if n.encode() in low or n.encode("utf-16le") in low]
    return found + (["mpr"] if any(re.search(p, low) for p in MPR) else [])


def check(b, *, bench=False):
    """Prints what it sees and returns what is wrong."""
    try:
        return inspect_pe(b, bench=bench)
    except (ValueError, struct.error) as e:
        return [f"invalid PE: {e}"]


def inspect_pe(b, *, bench=False):
    u16 = lambda o: struct.unpack_from("<H", b, o)[0]
    u32 = lambda o: struct.unpack_from("<I", b, o)[0]
    u64 = lambda o: struct.unpack_from("<Q", b, o)[0]
    pe = u32(0x3C)
    opt = pe + 24
    if b[:2] != b"MZ" or pe < 64 or b[pe:pe + 4] != b"PE\0\0" or u16(opt) != 0x20B:
        raise ValueError("not a 64-bit program")
    if u16(pe + 4) != 0x8664:
        raise ValueError("expected x64 machine")
    header = u16(pe + 20)
    if header < 112 or not 14 <= u32(opt + 108) <= (header - 112) // 8:
        raise ValueError("incomplete data directory table")
    table = opt + header
    count = u16(pe + 6)
    if not 1 <= count <= 96 or table + count * 40 > len(b):
        raise ValueError("invalid section table")
    sections = [struct.unpack_from("<8sIIII", b, table + 40 * i) for i in range(count)]
    for _, _, _, size, raw in sections:
        if size and (raw < table + count * 40 or raw + size > len(b)):
            raise ValueError("invalid section data")

    def at(rva, length, *, executable=False):
        # Both the whole record and anything pointed at by it must be
        # present in the file. Virtual zero-filled tails are not data.
        for i, (_, vsize, va, size, raw) in enumerate(sections):
            end = va + min(vsize or size, size)
            if va <= rva and rva + length <= end:
                if executable and not u32(table + 40 * i + 36) & 0x20000000:
                    raise ValueError("function outside executable section")
                return raw + rva - va, raw + end - va
        raise ValueError(f"bad address {rva:x} or length {length}")

    def directory(index):
        rva, length = struct.unpack_from("<II", b, opt + 112 + 8 * index)
        if not rva and not length:
            return 0, 0
        if not rva or not length:
            raise ValueError(f"incomplete directory {index}")
        return at(rva, length)[0], length

    def imports(index, size, name):
        offset, length = directory(index)
        if not length:
            return
        for o in range(offset, offset + length - size + 1, size):
            if not any(b[o:o + size]):
                return
            if not u32(o + name) or (index == 13 and u32(o) != 1):
                raise ValueError("invalid import descriptor")
            s, end = at(u32(o + name), 1)
            name_end = b.find(b"\0", s, end)
            if name_end <= s:
                raise ValueError("invalid library name")
            yield b[s:name_end].decode("ascii").lower()
        raise ValueError("unterminated import table")

    def relocated():
        # In the x64 images we ship, a non-padding entry fixes a 64-bit address.
        if u16(pe + 22) & 1:  # IMAGE_FILE_RELOCS_STRIPPED
            return False
        offset, length = directory(5)
        limit = offset + length
        found = False
        while offset < limit:
            if limit - offset < 8:
                return False
            page, size = struct.unpack_from("<II", b, offset)
            if page % 4096 or size < 8 or size % 4 or size > limit - offset:
                return False
            for entry in range(offset + 8, offset + size, 2):
                item = u16(entry)
                if item >> 12 == 0:
                    continue
                if item >> 12 != 10:
                    return False
                at(page + (item & 0xFFF), 8)
                found = True
            offset += size
        return found

    def guarded(load, size):
        # PE32+ stores a VA for the table, but sorted RVAs in its entries.
        if size < 0x94 or not 0x94 <= u32(load) <= size:
            return False
        flags = u32(load + 0x90)
        entries = u64(load + 0x88)
        rva = u64(load + 0x80) - u64(opt + 24)
        if flags & 0x500 != 0x500 or not entries or not 0 < rva <= 0xFFFFFFFF:
            return False
        stride = 4 + (flags >> 28)
        start, _ = at(rva, entries * stride)
        previous = 0
        for offset in range(start, start + entries * stride, stride):
            target = u32(offset)
            if target <= previous:
                return False
            at(target, 1, executable=True)
            previous = target
        return True

    bad = []
    try:
        if not relocated():
            bad.append("missing or invalid base relocations")
    except ValueError as e:
        bad.append(f"base relocations: {e}")
    load, length = directory(10)
    flags = u16(opt + 70)
    for bit, what in [(0x20, "64-bit ASLR"), (0x40, "ASLR"), (0x100, "DEP"), (0x4000, "Control Flow Guard")]:
        ok = bool(flags & bit)
        if ok and bit == 0x4000:
            try:
                ok = guarded(load, length)
            except ValueError:
                ok = False
        print("ok     " if ok else "MISSING", what)
        bad += [] if ok else [what]
    # Load configuration: where linked libraries may come from (0x800 = Windows system folder only).
    depends = u16(load + 0x4E) if length >= 0x50 and 0x50 <= u32(load) <= length else 0
    print("ok     " if depends == 0x800 else "MISSING", "system-folder-only libraries")
    bad += [] if depends == 0x800 else ["DependentLoadFlags"]
    low = b.lower()
    for w in ("--bench", "icacls"):
        found = w.encode() in low or w.encode("utf-16le") in low
        if found != bench:
            bad.append(f"missing bench marker {w}" if bench else "measuring code")
    # The variable a test build reads to move the program's state.
    hook = "fastedit_test_appdata"
    bad += ["test hooks"] if hook.encode() in low or hook.encode("utf-16le") in low else []
    # Import descriptors, and delay load descriptors: size of one entry, offset of the name.
    static = set(imports(1, 20, 12))
    delayed = set(imports(13, 32, 4))
    print("static import table:", ", ".join(sorted(static)))
    print("delay import table:", ", ".join(sorted(delayed)))
    found = sorted(static | delayed)
    bad += [n + " is in the static import table" for n in sorted(static & DEFERRED)]
    bad += [n for n in found if n not in ALLOWED and not n.startswith("api-ms-win-")]
    bad += [n for n in found if n.startswith("api-ms-win-") and not n.startswith(("api-ms-win-core-", "api-ms-win-crt-"))]
    bad += ["mentions " + w for w in network(b)]

    # CET shadow stack: an extended flag, kept in the debug directory (type 20).
    debug, length = directory(6)
    if length % 28:
        raise ValueError("incomplete debug directory entry")
    entries = range(debug, debug + length, 28)
    # Its data must be there: a pointer into the file, to four bytes or more.
    cet = any(
        u32(o + 12) == 20 and u32(o + 24) and u32(o + 16) >= 4 and u32(o + 24) + u32(o + 16) <= len(b)
        and u32(u32(o + 24)) & 1
        for o in entries
    )
    print("ok     " if cet else "MISSING", "CET shadow stack")
    bad += [] if cet else ["CETCOMPAT"]
    # The toolchain that built it.
    print(f"linker {b[opt + 2]}.{b[opt + 3]:02}")
    print("size", len(b), "sha256", hashlib.sha256(b).hexdigest())
    return bad


def main(argv):
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("--bench", action="store_true")
    parser.add_argument("program", type=Path)
    args = parser.parse_args(argv)
    if args.bench and args.program.name != "fastedit-bench.exe":
        parser.error("--bench is only for fastedit-bench.exe")
    bad = check(args.program.read_bytes(), bench=args.bench)
    if bad:
        sys.exit("problems: " + ", ".join(bad))


if __name__ == "__main__":
    main(sys.argv[1:])
