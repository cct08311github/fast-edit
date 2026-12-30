"""python3 -m unittest discover -s tools"""
import contextlib, hashlib, io, sys, tempfile, unittest, zipfile
from pathlib import Path
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import pack

# Scratch folders stay inside the project.
WORK = Path(__file__).resolve().parent.parent / ".work"
ZIP = "FastEdit-1.2.3.4-win-x64.zip"


class Pack(unittest.TestCase):
    def setUp(self):
        WORK.mkdir(exist_ok=True)
        scratch = tempfile.TemporaryDirectory(dir=WORK)
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        (self.root / "tools").mkdir()
        (self.root / "Cargo.toml").write_text('[workspace.package]\nversion = "1.2.3"\n', encoding="utf-8")
        (self.root / ".cargo").mkdir()
        self.number("1.2.3.4")
        self.source = self.root / "dist"
        self.source.mkdir()
        (self.source / "fastedit.exe").write_bytes(b"program")
        (self.source / "LICENSE").write_bytes(b"licence")
        (self.source / "診斷日誌.txt").write_bytes(b"log")
        self.notes("## 尚未發佈\n\ntext\n")

    def notes(self, text):
        (self.root / "tools" / "release-notes.md").write_bytes(text.encode("utf-8"))

    def number(self, version):
        text = f'[env]\nFAST_VERSION = {{ value = "{version}", force = true }}\n'
        (self.root / ".cargo" / "config.toml").write_text(text, encoding="utf-8")

    def run_pack(self, to="release"):
        with patch.object(pack, "ROOT", self.root), contextlib.redirect_stdout(io.StringIO()):
            pack.main([str(self.source), str(self.root / to)])
        return self.root / to

    def refused(self, message):
        with self.assertRaisesRegex(SystemExit, message):
            self.run_pack()
        self.assertFalse((self.root / "release" / ZIP).exists())

    def test_the_download_holds_every_file_and_matches_its_hash(self):
        out = self.run_pack()
        self.assertEqual(sorted(p.name for p in out.iterdir()), [ZIP, ZIP + ".sha256", "release-notes.md", "version.txt"])
        data = (out / ZIP).read_bytes()
        with zipfile.ZipFile(out / ZIP) as archive:
            self.assertEqual(archive.namelist(), ["FastEdit/LICENSE", "FastEdit/fastedit.exe", "FastEdit/診斷日誌.txt"])
            self.assertEqual(archive.read("FastEdit/fastedit.exe"), b"program")
            self.assertEqual({i.date_time for i in archive.infolist()}, {(2020, 1, 1, 0, 0, 0)})
        self.assertEqual((out / (ZIP + ".sha256")).read_bytes(), f"{hashlib.sha256(data).hexdigest()}  {ZIP}\n".encode())
        self.assertEqual((out / "version.txt").read_bytes(), b"1.2.3.4\n")
        self.assertEqual((out / "release-notes.md").read_bytes(), "## 尚未發佈\n\ntext\n".encode("utf-8"))
        self.assertEqual((self.run_pack("again") / ZIP).read_bytes(), data)

    def test_a_heading_with_the_version_with_or_without_a_title(self):
        for number, text in enumerate(["## 1.2.3.4\n", "## 1.2.3.4\r\ntext\r\n", "## 1.2.3.4\u3000標題\n", "## 尚未發佈"]):
            with self.subTest(text=text):
                self.notes(text)
                self.assertTrue((self.run_pack(f"out{number}") / ZIP).is_file())

    def test_any_other_heading_is_refused(self):
        for text in ["## 1.2.3\n", "## 1.2.3.5\n", "## 1.2.3.40\n", "## 1.2.3.4 title\n", "\ufeff## 1.2.3.4\n", "## 尚未發佈 \n", "# 1.2.3\n", ""]:
            with self.subTest(text=text):
                self.notes(text)
                self.refused("release notes")

    def test_the_version_has_four_parts(self):
        for version in ["1.2.3", "1.2.3.4.5", "1.2.3.04", "1.2.3.65536", "1.2.3.x"]:
            with self.subTest(version=version):
                self.number(version)
                self.refused("not A.B.C.D")

    def test_the_version_begins_as_in_cargo(self):
        self.number("1.2.4.0")
        self.refused("does not begin with")

    def test_a_missing_version_file_is_refused(self):
        (self.root / ".cargo" / "config.toml").unlink()
        self.refused("no version in")

    def test_the_program_must_be_there(self):
        (self.source / "fastedit.exe").unlink()
        self.refused("fastedit.exe is missing")

    def test_a_folder_in_the_input_is_refused(self):
        (self.source / "extra").mkdir()
        self.refused("not a plain file")

    def test_a_used_output_folder_is_refused(self):
        out = self.root / "release"
        out.mkdir()
        (out / "old.zip").write_bytes(b"old")
        self.refused("output folder is in use")
        self.assertEqual([p.name for p in out.iterdir()], ["old.zip"])


if __name__ == "__main__":
    unittest.main()
