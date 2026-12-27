"""Fails unless the program is hardened, links only known Windows libraries, and has no network ones."""
import hashlib, re, struct, sys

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
    "iphlpapi", "dnsapi", "netapi32",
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


def check(b):
    """Prints what it sees and returns what is wrong."""
    u16 = lambda o: struct.unpack_from("<H", b, o)[0]
    u32 = lambda o: struct.unpack_from("<I", b, o)[0]
    pe = u32(0x3C)
    opt = pe + 24
    assert b[pe:pe + 4] == b"PE\0\0" and u16(opt) == 0x20B, "not a 64-bit program"
    sections = [struct.unpack_from("<8sIIII", b, opt + u16(pe + 20) + 40 * i) for i in range(u16(pe + 6))]


    def at(rva):
        for _, vsize, va, size, raw in sections:
            if va <= rva < va + max(vsize, size):
                return raw + rva - va
        raise SystemExit(f"bad address {rva:x}")


    def imports(directory, size, name):
        rva = u32(opt + 112 + 8 * directory)
        o = at(rva) if rva else None
        while o and u32(o + name):
            s = at(u32(o + name))
            yield b[s:b.index(b"\0", s)].decode().lower()
            o += size


    bad = []
    flags = u16(opt + 70)
    for bit, what in [(0x20, "64-bit ASLR"), (0x40, "ASLR"), (0x100, "DEP"), (0x4000, "Control Flow Guard")]:
        ok = bool(flags & bit)
        print("ok     " if ok else "MISSING", what)
        bad += [] if ok else [what]
    # Load configuration: where linked libraries may come from (0x800 = Windows system folder only).
    load = u32(opt + 112 + 8 * 10)
    depends = u16(at(load) + 0x4E) if load else 0
    print("ok     " if depends == 0x800 else "MISSING", "system-folder-only libraries")
    bad += [] if depends == 0x800 else ["DependentLoadFlags"]
    for w in (b"--bench", b"icacls"):
        bad += ["measuring code"] if w in b or w.decode().encode("utf-16le") in b else []
    # The variable a test build reads to move the program's state.
    hook = "FASTEDIT_TEST_APPDATA"
    bad += ["test hooks"] if hook.encode() in b or hook.encode("utf-16le") in b else []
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
    rva, length = u32(opt + 112 + 8 * 6), u32(opt + 112 + 8 * 6 + 4)
    entries = range(at(rva), at(rva) + length, 28) if rva else []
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


if __name__ == "__main__":
    bad = check(open(sys.argv[1], "rb").read())
    if bad:
        sys.exit("problems: " + ", ".join(bad))
