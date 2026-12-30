"""python3 -m unittest discover -s tools"""
import contextlib, io, re, struct, subprocess, sys, unittest
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_exe import ALLOWED, check, network


def program(cet=1, extra=b""):
    """A hardened 64-bit program with one section and no imports, at RVA = file offset."""
    b = bytearray(0x800)
    put = lambda fmt, o, *v: struct.pack_into("<" + fmt, b, o, *v)
    pe, opt = 0x80, 0x80 + 24
    b[:2] = b"MZ"
    put("I", 0x3C, pe)
    b[pe:pe + 4] = b"PE\0\0"
    put("H", pe + 4, 0x8664)
    put("H", pe + 6, 1)  # sections
    put("H", pe + 20, 240)  # size of the optional header
    put("H", pe + 22, 0x22)  # executable, large-address aware
    put("HBB", opt, 0x20B, 14, 44)  # magic, linker version
    base = 0x140000000
    put("Q", opt + 24, base)
    put("H", opt + 70, 0x4160)
    put("I", opt + 108, 16)
    put("8sIIII", opt + 240, b".all", 0x600, 0x200, 0x600, 0x200)
    put("I", opt + 240 + 36, 0x60000020)  # readable executable code
    put("II", opt + 112 + 8 * 5, 0x580, 12)
    put("IIHH", 0x580, 0, 12, 0xA480, 0)  # DIR64 at the guard table pointer
    put("II", opt + 112 + 8 * 10, 0x400, 0x100)  # load configuration
    put("I", 0x400, 0x100)
    put("H", 0x400 + 0x4E, 0x800)
    put("QQI", 0x480, base + 0x500, 2, 0x10000500)
    put("IBIB", 0x500, 0x240, 0, 0x260, 0)  # sorted RVAs, one flag byte per entry
    put("II", opt + 112 + 8 * 6, 0x600, 28)  # debug directory
    put("I", 0x600 + 12, 20)  # extended DLL characteristics
    put("I", 0x600 + 16, 4)  # size of the data
    put("I", 0x600 + 24, 0x700)
    put("I", 0x700, cet)
    return bytes(b) + extra


def problems(b, **options):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        return check(b, **options), out.getvalue()


def network_features(tree):
    prefixes = ("Win32_Networking", "Win32_NetworkManagement", "Win32_System_Com_Urlmon", "Networking", "Web_")
    winapi = {"winhttp", "wininet", "winsock", "winsock2", "ws2def", "ws2ipdef", "ws2tcpip",
              "mswsock", "urlmon", "iphlpapi", "windns", "winnetwk", "lmuse", "lmaccess"}
    blocked = set()
    found = False
    for line in tree.splitlines():
        if line.startswith(("windows v", "windows-sys v", "winapi v")):
            _, features, _ = line.rsplit("@", 2)
            found |= line.startswith("windows v")
            if line.startswith("winapi v"):
                blocked.update(winapi.intersection(features.split(",")))
            else:
                blocked.update(f for f in features.split(",") if f.startswith(prefixes))
    if not found:
        raise ValueError("missing windows features in cargo tree")
    return blocked


class Program(unittest.TestCase):
    def test_a_hardened_program_passes_and_shows_its_linker(self):
        bad, out = problems(program())
        self.assertEqual(bad, [])
        self.assertIn("linker 14.44", out)

    def test_all_dll_characteristics_are_required(self):
        for bit, name in [(0x20, "64-bit ASLR"), (0x40, "ASLR"), (0x100, "DEP"), (0x4000, "Control Flow Guard")]:
            b = bytearray(program())
            struct.pack_into("<H", b, 0x98 + 70, 0x4160 ^ bit)
            self.assertEqual(problems(bytes(b))[0], [name])

    def test_machine_and_base_relocations_are_required(self):
        for offset, fmt, value, why in [
            (0x84, "H", 0, "x64"), (0x84, "H", 0xAA64, "x64"),
            (0x96, "H", 0x23, "relocations"), (0x98 + 112 + 8 * 5, "Q", 0, "relocations"),
            (0x584, "I", 8, "relocations"), (0x588, "H", 0, "relocations"),
            (0x584, "I", 16, "relocations"), (0x588, "H", 0xA7FF, "relocations"),
            (0x588, "H", 0x3480, "relocations"),
        ]:
            with self.subTest(offset=offset, value=value):
                b = bytearray(program())
                struct.pack_into("<" + fmt, b, offset, value)
                self.assertIn(why, str(problems(bytes(b))[0]))

    def test_cfg_requires_instrumentation_and_a_complete_function_table(self):
        for offset, fmt, value in [
            (0x490, "I", 0), (0x490, "I", 0x10000100), (0x490, "I", 0x10000400),
            (0x480, "Q", 0), (0x480, "Q", 0x1400007F7), (0x488, "Q", 0),
            (0x488, "Q", 2**64 - 1), (0x400, "I", 0x90),
            (0x500, "I", 0), (0x505, "I", 0x220), (0x505, "I", 0x800),
            (0x98 + 240 + 36, "I", 0x40000020),
        ]:
            with self.subTest(offset=offset, value=value):
                b = bytearray(program())
                struct.pack_into("<" + fmt, b, offset, value)
                self.assertIn("Control Flow Guard", str(problems(bytes(b))[0]))

    def test_pe_signatures_are_checked(self):
        for offset, replacement in [(0, b"NZ"), (0x80, b"EXE"), (0x98, b"\x0b\x01")]:
            b = bytearray(program())
            b[offset:offset + len(replacement)] = replacement
            self.assertIn("invalid PE", str(problems(bytes(b))[0]))

    def test_load_configuration_requires_both_sizes_and_system_only(self):
        for offset, value in [(0x98 + 112 + 8 * 10 + 4, 0x4F), (0x400, 0x4F), (0x400, 0x101), (0x44E, 0x400)]:
            with self.subTest(offset=offset, value=value):
                b = bytearray(program())
                struct.pack_into("<I", b, offset, value)
                self.assertIn("DependentLoadFlags", problems(bytes(b))[0])

    def test_malformed_headers_and_directories_fail_closed(self):
        opt = 0x98
        debug = opt + 112 + 8 * 6
        load = opt + 112 + 8 * 10
        for offset, value in [
            (0x3C, 0x7FF), (0x80 + 20, 112), (opt + 108, 10), (opt + 108, 17),
            (opt + 240 + 16, 0x200), (opt + 240 + 16, 0x280), (opt + 240 + 16, 0x41B),
            (debug, 0x7FE), (debug + 4, 0), (debug + 4, 27), (debug + 4, 29),
            (debug + 4, 28 * 20), (load, 0x7FF), (load + 4, 0x401), (load, 0),
        ]:
            with self.subTest(offset=offset, value=value):
                b = bytearray(program())
                struct.pack_into("<I", b, offset, value)
                self.assertTrue(problems(bytes(b))[0])
        for length in [0, 0x3F, opt + 10, opt + 240 + 24, 0x61B]:
            with self.subTest(length=length):
                self.assertTrue(problems(program()[:length])[0])

    def test_static_and_delay_imports_are_bounded_and_checked(self):
        for index, size, name in [(1, 20, 12), (13, 32, 4)]:
            def image(dll, length=size * 2, address=0x350):
                b = bytearray(program())
                struct.pack_into("<II", b, 0x98 + 112 + 8 * index, 0x300, length)
                if index == 13:
                    struct.pack_into("<I", b, 0x300, 1)  # delay descriptor uses RVAs
                struct.pack_into("<I", b, 0x300 + name, address)
                b[0x350:0x350 + len(dll)] = dll
                return bytes(b)
            for dll in [b"Kernel32.dll", b"api-ms-win-core-file-l1-1-0.dll", b"api-ms-win-crt-string-l1-1-0.dll"]:
                self.assertEqual(problems(image(dll))[0], [])
            expected = ["shell32.dll is in the static import table"] if index == 1 else []
            self.assertEqual(problems(image(b"SHELL32.dll"))[0], expected)
            for dll in [b"other.dll", b"api-ms-win-unknown.dll", b"\xff.dll", b""]:
                self.assertTrue(problems(image(dll))[0])
            for length in [0, size - 1, size, 0x1000]:
                self.assertTrue(problems(image(b"kernel32.dll", length=length))[0])
            self.assertTrue(problems(image(b"kernel32.dll", address=0x900))[0])
            self.assertTrue(problems(image(b"kernel32.dll", address=0x7FF)[:-1] + b"x")[0])

    def test_mixed_case_tool_and_hook_markers_are_refused(self):
        for word, reason in [("--BeNch", "measuring code"), ("ICacls.exe", "measuring code"), ("FastEdit_Test_AppData", "test hooks")]:
            for enc in ("ascii", "utf-16le"):
                self.assertEqual(problems(program(extra=word.encode(enc)))[0], [reason])

    def test_the_cet_bit_is_required(self):
        self.assertEqual(problems(program(cet=0))[0], ["CETCOMPAT"])

    def test_measurements_require_a_separate_hardened_build(self):
        markers = b"--bench-window\0" + "icacls.exe".encode("utf-16le")
        self.assertTrue(problems(program(extra=markers))[0])
        self.assertEqual(problems(program(extra=markers), bench=True)[0], [])
        self.assertEqual(problems(program(extra=markers, cet=0), bench=True)[0], ["CETCOMPAT"])
        for invalid in (b"", b"icacls", b"--bench", markers + b"FASTEDIT_TEST_APPDATA", markers + b"winhttp.dll"):
            with self.subTest(invalid=invalid):
                self.assertTrue(problems(program(extra=invalid), bench=True)[0])
        for offset, value in [(0x98 + 70, 0), (0x44E, 0)]:
            image = bytearray(program(extra=markers))
            struct.pack_into("<H", image, offset, value)
            self.assertTrue(problems(bytes(image), bench=True)[0])

    def test_bench_option_cannot_be_used_for_the_editor(self):
        with contextlib.redirect_stderr(io.StringIO()) as err, self.assertRaises(SystemExit) as stop:
            import check_exe
            check_exe.main(["--bench", "fastedit.exe"])
        self.assertEqual(stop.exception.code, 2)
        self.assertIn("fastedit-bench.exe", err.getvalue())

    def test_the_cet_data_must_lie_in_the_file(self):
        # (size, pointer): no pointer, too short, past the end, running past the end.
        for size, data in [(4, 0), (3, 0x700), (4, 0x10000), (0x200, 0x700), (4, 0x7FE)]:
            with self.subTest(size=size, data=data):
                b = bytearray(program())
                struct.pack_into("<I", b, 0x600 + 16, size)
                struct.pack_into("<I", b, 0x600 + 24, data)
                # What offset zero holds must not pass for the bit.
                self.assertTrue(b[0] & 1)
                self.assertEqual(problems(bytes(b))[0], ["CETCOMPAT"])

    def test_a_build_with_test_hooks_is_refused(self):
        for code in ["ascii", "utf-16le"]:
            with self.subTest(code=code):
                self.assertEqual(problems(program(extra="FASTEDIT_TEST_APPDATA".encode(code)))[0], ["test hooks"])

    def test_packaged_windows_features_exclude_network_apis(self):
        # Inspect enabled features, including those added by transitive dependencies.
        packages = []
        for flags in ([], ["--features", "bench"]):
            tree = subprocess.check_output(
                ["cargo", "tree", "--locked", "--offline", "--target", "x86_64-pc-windows-msvc",
                 "-p", "fastedit", "--edges", "normal", "--prefix", "none", "--format", "{p}@{f}@", *flags],
                cwd=Path(__file__).resolve().parents[1], text=True, encoding="utf-8", timeout=60)
            self.assertEqual(network_features(tree), set())
            packages.append({line.rsplit("@", 2)[0] for line in tree.splitlines()})
        self.assertEqual(*packages, "the two builds must ship the same dependency licences")
        for api in ["Win32_Networking_WinSock", "Win32_Networking_WinHttp", "Networking_Sockets", "Web_Http",
                    "Win32_System_Com_Urlmon", "Web_Syndication"]:
            with self.subTest(api=api):
                sample = f"windows v1.0.0@Win32_UI@\nwindows-sys v2.0.0@Win32,{api}@ (*)"
                self.assertEqual(network_features(sample), {api})
        for feature in ("winhttp", "winsock2", "wininet", "ws2tcpip", "urlmon"):
            sample = f"windows v1.0.0@Win32_UI@\nwinapi v0.3.9@winbase,{feature}@"
            self.assertEqual(network_features(sample), {feature})
        self.assertEqual(network_features("windows v1.0.0@Win32_UI@\nwinapi v0.3.9@winbase,shellapi@"), set())
        with self.assertRaises(ValueError):
            network_features("sample v1.0.0@Win32_UI@")

    def test_the_windows_library_fixture_covers_non_bootstrap_imports(self):
        script = Path(__file__).with_name("bench-ci.ps1").read_text(encoding="utf-8-sig")
        block = script.split("$names = ", 1)[1].split("foreach ($n in $names)", 1)[0]
        fixtures = {name.lower() + ".dll" for name in re.findall(r"'([^']+)'", block)}
        # Core Windows dependencies already in the process at UI startup.
        bootstrap = {"ntdll.dll", "kernel32.dll", "user32.dll", "gdi32.dll"}
        self.assertEqual(ALLOWED - bootstrap - fixtures, set())

    def test_network_libraries_are_found_with_or_without_extension(self):
        for name in ["ws2_32", "WinHTTP.dll", "dnsapi", "IPHLPAPI", "netapi32", "mpr.dll",
                     "HttpApi", "websocket.DLL", "WLDAP32", "RasApi32.dll", "MsQuic"]:
            for data in [name.encode() + b"\0", (name + "\0").encode("utf-16le")]:
                with self.subTest(data=data):
                    self.assertTrue(network(data))
                    self.assertTrue(problems(program(extra=data))[0])
        self.assertEqual(network(b"mpr\0"), ["mpr"])

    def test_the_full_file_name_is_found_right_after_other_text(self):
        for code in ["ascii", "utf-16le"]:
            with self.subTest(code=code):
                self.assertEqual(network("loadmpr.dll".encode(code)), ["mpr"])

    def test_three_letters_inside_a_word_are_not_a_library(self):
        for data in [b"compress\0", b"ampr\0", b"mprotect", "compr\0".encode("utf-16le")]:
            with self.subTest(data=data):
                self.assertEqual(network(data), [])

    def test_a_bare_name_that_runs_into_other_text_is_not_seen(self):
        # The limit the check states; a change here is a change to what it finds.
        for data in [b"mpr", b"mprnext\0", b"mpr2\0", b"usempr\0", "mpr".encode("utf-16le")]:
            with self.subTest(data=data):
                self.assertEqual(network(data), [])


if __name__ == "__main__":
    unittest.main()
