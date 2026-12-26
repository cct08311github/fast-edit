"""Fails unless the program is hardened, links only known Windows libraries, and has no network ones."""
import hashlib, struct, sys

ALLOWED = {
    "kernel32.dll", "user32.dll", "gdi32.dll", "shell32.dll", "comdlg32.dll", "comctl32.dll", "imm32.dll", "ole32.dll",
    "advapi32.dll", "ntdll.dll", "d2d1.dll", "dwrite.dll", "version.dll", "psapi.dll", "bcryptprimitives.dll",
    "combase.dll", "oleaut32.dll", "crypt32.dll",
}
# Must not be in the static import table: delay-loaded, or loaded by name.
DEFERRED = {
    "shell32.dll", "comdlg32.dll", "ole32.dll", "oleaut32.dll", "combase.dll", "advapi32.dll", "psapi.dll", "version.dll", "crypt32.dll",
}
b = open(sys.argv[1], "rb").read()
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
        library = b[s:b.index(b"\0", s)].decode().lower()
        # Only the hash API is needed. Reject any other delayed import from this
        # library, including by ordinal. A static import is rejected below.
        if directory == 13 and library == "crypt32.dll":
            table = at(u32(o + 16))
            names = []
            while (entry := struct.unpack_from("<Q", b, table)[0]):
                if entry >> 63:
                    sys.exit("unexpected crypt32 ordinal")
                start = at(entry) + 2
                names.append(b[start:b.index(b"\0", start)])
                table += 8
            if names != [b"CryptHashCertificate2"]:
                sys.exit("unexpected crypt32 imports")
        yield library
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
# Import descriptors, and delay load descriptors: size of one entry, offset of the name.
static = set(imports(1, 20, 12))
delayed = set(imports(13, 32, 4))
print("static import table:", ", ".join(sorted(static)))
print("delay import table:", ", ".join(sorted(delayed)))
found = sorted(static | delayed)
bad += [n + " is in the static import table" for n in sorted(static & DEFERRED)]
bad += [n for n in found if n not in ALLOWED and not n.startswith("api-ms-win-")]
bad += [n for n in found if n.startswith("api-ms-win-") and not n.startswith(("api-ms-win-core-", "api-ms-win-crt-"))]
for w in ("ws2_32.dll", "winhttp.dll", "wininet.dll", "urlmon.dll"):
    if w in b.lower().decode("latin1") or w.encode("utf-16le") in b.lower():
        bad.append("mentions " + w)
print("size", len(b), "sha256", hashlib.sha256(b).hexdigest())
if bad:
    sys.exit("problems: " + ", ".join(bad))
