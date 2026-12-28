"""python3 -m unittest discover -s tools"""
import contextlib, io, struct, sys, unittest
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_exe import check, network


def program(cet=1, extra=b""):
    """A hardened 64-bit program with one section and no imports, at RVA = file offset."""
    b = bytearray(0x800)
    put = lambda fmt, o, *v: struct.pack_into("<" + fmt, b, o, *v)
    pe, opt = 0x80, 0x80 + 24
    put("I", 0x3C, pe)
    b[pe:pe + 4] = b"PE\0\0"
    put("H", pe + 6, 1)  # sections
    put("H", pe + 20, 240)  # size of the optional header
    put("HBB", opt, 0x20B, 14, 44)  # magic, linker version
    put("H", opt + 70, 0x4160)
    put("8sIIII", opt + 240, b".all", 0x800, 0, 0x800, 0)
    put("II", opt + 112 + 8 * 10, 0x400, 0x100)  # load configuration
    put("H", 0x400 + 0x4E, 0x800)
    put("II", opt + 112 + 8 * 6, 0x600, 28)  # debug directory
    put("I", 0x600 + 12, 20)  # extended DLL characteristics
    put("I", 0x600 + 16, 4)  # size of the data
    put("I", 0x600 + 24, 0x700)
    put("I", 0x700, cet)
    return bytes(b) + extra


def problems(b):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        return check(b), out.getvalue()


class Program(unittest.TestCase):
    def test_a_hardened_program_passes_and_shows_its_linker(self):
        bad, out = problems(program())
        self.assertEqual(bad, [])
        self.assertIn("linker 14.44", out)

    def test_the_cet_bit_is_required(self):
        self.assertEqual(problems(program(cet=0))[0], ["CETCOMPAT"])

    def test_the_cet_data_must_lie_in_the_file(self):
        # (size, pointer): no pointer, too short, past the end, running past the end.
        for size, data in [(4, 0), (3, 0x700), (4, 0x10000), (0x200, 0x700), (4, 0x7FE)]:
            with self.subTest(size=size, data=data):
                b = bytearray(program())
                struct.pack_into("<I", b, 0x600 + 16, size)
                struct.pack_into("<I", b, 0x600 + 24, data)
                # What offset zero holds must not pass for the bit.
                b[0] = 1
                self.assertEqual(problems(bytes(b))[0], ["CETCOMPAT"])

    def test_a_build_with_test_hooks_is_refused(self):
        for code in ["ascii", "utf-16le"]:
            with self.subTest(code=code):
                self.assertEqual(problems(program(extra="FASTEDIT_TEST_APPDATA".encode(code)))[0], ["test hooks"])

    def test_network_libraries_are_found_with_or_without_extension(self):
        for name in ["ws2_32", "WinHTTP.dll", "dnsapi", "IPHLPAPI", "netapi32", "mpr.dll"]:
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
