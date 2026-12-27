"""python3 -m unittest discover -s tools"""
import sys, tempfile, unittest
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from licences import Problem, choose, data, data_notices, licence_dir, linked_packages, notices, render

ALLOWED = ["MIT", "Apache-2.0", "BSD-3-Clause", "Unicode-3.0", "Unlicense"]
# Scratch folders stay inside the project.
WORK = Path(__file__).resolve().parent.parent / ".work"


def scratch():
    WORK.mkdir(exist_ok=True)
    return tempfile.TemporaryDirectory(dir=WORK)


class Licences(unittest.TestCase):
    def test_one_of_a_choice_and_all_of_a_sum(self):
        self.assertEqual(choose("Apache-2.0 OR MIT", ALLOWED), ["MIT"])
        self.assertEqual(choose("MIT/Apache-2.0", ALLOWED), ["MIT"])
        self.assertEqual(choose("Unlicense OR MIT", ALLOWED), ["MIT"])
        self.assertEqual(choose("(Apache-2.0 OR MIT) AND BSD-3-Clause", ALLOWED), ["MIT", "BSD-3-Clause"])
        self.assertIsNone(choose("GPL-3.0-only", ALLOWED))
        self.assertIsNone(choose("MIT AND GPL-3.0-only", ALLOWED))

    def test_malformed_terms_do_not_hide_after_an_allowed_licence(self):
        for expression in ["MIT missing", "MIT)", "(MIT", "MIT OR", "MIT AND", "MIT WITH", "MIT OR ()", "(MIT) WITH x", "MIT OR AND"]:
            with self.subTest(expression=expression), self.assertRaises(Problem):
                choose(expression, ALLOWED)
        self.assertIsNone(choose("MIT WITH exception", ALLOWED))
        self.assertEqual(choose("MIT WITH exception OR Apache-2.0", ALLOWED), ["Apache-2.0"])

    def test_missing_program_cannot_give_an_empty_list(self):
        with self.assertRaises(Problem):
            linked_packages({"packages": [], "resolve": {"nodes": []}, "workspace_members": []})

    def test_only_what_ends_up_in_the_program_is_listed(self):
        def package(name, kind="lib"):
            return {"id": name, "name": name, "targets": [{"kind": [kind]}]}

        def node(name, *deps):
            return {"id": name, "deps": [{"pkg": p, "dep_kinds": [{"kind": k}]} for p, k in deps]}

        meta = {
            "workspace_members": ["fastedit"],
            "packages": [package("fastedit", "bin"), package("linked"), package("tests"), package("builder"),
                         package("macro", "proc-macro"), package("behind-macro")],
            "resolve": {"nodes": [
                node("fastedit", ("linked", None), ("tests", "dev"), ("builder", "build"), ("macro", None)),
                node("linked"), node("tests"), node("builder"), node("macro", ("behind-macro", None)),
                node("behind-macro"),
            ]},
        }
        self.assertEqual(sorted(p["name"] for p in linked_packages(meta)), ["linked", "macro"])

    def test_only_the_adopted_text_is_taken(self):
        files = {"license-mit": "M\r\n", "LICENSE-APACHE": "A", "COPYRIGHT": "C"}
        self.assertEqual(notices("a 1.0.0", "MIT OR Apache-2.0", files, ALLOWED), (["MIT"], ["M", "C"]))

    def test_a_missing_file_fails_and_names_the_crate(self):
        for files in [{}, {"LICENSE-APACHE": "A"}, {"LICENSE-MIT": " \n"}]:
            with self.assertRaisesRegex(Problem, "a 1.0.0: no licence file for MIT"):
                notices("a 1.0.0", "MIT OR Apache-2.0", files, ALLOWED)
        with self.assertRaisesRegex(Problem, "a 1.0.0.*not allowed"):
            notices("a 1.0.0", "GPL-3.0-only", {"LICENSE": "G"}, ALLOWED)
        with self.assertRaisesRegex(Problem, "a 1.0.0: no licence expression"):
            notices("a 1.0.0", None, {"LICENSE": "x"}, ALLOWED)

    def test_output_does_not_depend_on_order_and_merges_equal_texts(self):
        entries = [("b 1", "d", ["same"]), ("a 1", "d", ["same", "own"])]
        out = render([("s", entries)])
        self.assertEqual(out, render([("s", entries[::-1])]))
        self.assertEqual(out.count("\nsame\n"), 1)
        self.assertIn("[1] a 1、b 1", out)
        self.assertLess(out.index("- a 1"), out.index("- b 1"))

    def test_table_notice_is_required_even_with_a_crate_licence(self):
        with scratch() as d:
            folder = Path(d)
            self.assertEqual(data_notices("other", folder), [])
            notice = folder / "src/unicode_tables/LICENSE-UNICODE"
            notice.parent.mkdir(parents=True)
            for content in [None, "  ", "tables\r\n"]:
                if content is not None:
                    notice.write_text(content, encoding="utf-8")
                if content is None or not content.strip():
                    with self.assertRaisesRegex(Problem, "LICENSE-UNICODE"):
                        data_notices("regex-syntax", folder)
                else:
                    self.assertEqual(data_notices("regex-syntax", folder), ["tables"])

    def test_only_a_pinned_protocol_can_inherit_the_repository_licence(self):
        folder = Path("common/protocol/rust")
        rev = "a" * 40
        url = "git+https://github.com/cct08311github/fast-common"
        p = {"name": "fast-protocol", "license": "MIT", "source": f"{url}?rev={rev}#{rev}"}
        self.assertEqual(licence_dir(p, folder), Path("common"))
        self.assertEqual(licence_dir(dict(p, name="another"), folder), folder)
        for source in [None, url, url + "-other?rev=" + rev + "#" + rev, f"{url}?rev={rev}#" + "b"*40]:
            with self.assertRaises(Problem):
                licence_dir(dict(p, source=source), folder)
        with self.assertRaises(Problem):
            licence_dir(p, Path("common/other/rust"))
        with self.assertRaises(Problem):
            licence_dir(dict(p, license="MIT OR Apache-2.0"), folder)

    def test_data_licences(self):
        with scratch() as d:
            for name, text in [("z.txt", "Z"), ("a.txt", "A"), ("README.md", "no")]:
                (Path(d) / name).write_text(text, encoding="utf-8")
            self.assertEqual([e[0] for e in data(Path(d))], ["a", "z"])
            (Path(d) / "e.txt").write_text("\n", encoding="utf-8")
            with self.assertRaisesRegex(Problem, "e.txt"):
                data(Path(d))
        self.assertEqual(data(Path(d) / "gone"), [])


if __name__ == "__main__":
    unittest.main()
