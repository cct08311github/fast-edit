"""Synthetic fixtures for the three-run acceptance check."""
from pathlib import Path
import sys
import tempfile
import unittest
from collections import Counter
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import measurements as check


def sample():
    # Fill every declared target with a successful synthetic observation.
    rows = ["FastEdit 0.1.0.0 量測結果", "測試位置：本機磁碟，檔案大小比例 1"]
    group = ""
    for (title, mode), targets in check.catalog().items():
        if title != group:
            rows.append(f"== {title} ==")
            group = title
        if mode:
            rows.append(mode + "：")
        rows.extend("達標  " + target.format(value="1.0", frames=997, parked=79, reloaded=100)
                    for target in targets)
    return "\r\n".join(rows + ["未量測：0 項", "未達標或未完成的項目：0", ""])


class Measurements(unittest.TestCase):
    def setUp(self):
        work = Path(__file__).resolve().parents[1] / ".work"
        work.mkdir(exist_ok=True)
        temp = tempfile.TemporaryDirectory(dir=work)
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.exe = self.root / "exe"
        self.exe.mkdir()
        for program in ("fastedit.exe", "fastedit-bench.exe"):
            (self.exe / program).write_bytes(program.encode())
        self.identity = {"commit": "a" * 40, "build": "42-1",
                         "editor": check.digest(self.exe / "fastedit.exe"),
                         "bench": check.digest(self.exe / "fastedit-bench.exe")}
        self.runs = self.root / "runs"
        self.report = "FastEdit-量測結果-24.txt"
        self.text = sample()
        for i in (1, 2, 3):
            folder = self.runs / f"measurements-{i}"
            folder.mkdir(parents=True)
            (folder / self.report).write_bytes(self.text.encode())
            for image in ("window", "tabs", "planted", "planted-dialog", "after-bench"):
                (folder / (image + ".png")).write_bytes(b"\x89PNG\r\n\x1a\n" + image.encode())
            check.seal(folder, self.exe, self.identity, i)
        self.one = self.runs / "measurements-1"

    def test_reject_missing_or_reused_outputs(self):
        env = dict(GITHUB_SHA="a" * 40, GITHUB_RUN_ID="42", GITHUB_RUN_ATTEMPT="1",
                   EDIT_SHA256=self.identity["editor"], BENCH_SHA256=self.identity["bench"],
                   PACKAGE_RUN="42-1")
        with patch.dict("os.environ", env):
            self.assertEqual(check.identity(), self.identity)
        for field, value in (("GITHUB_SHA", "stale"), ("PACKAGE_RUN", "43-1"), ("BENCH_SHA256", ""),
                             ("EDIT_SHA256", "0"), ("GITHUB_RUN_ATTEMPT", "2")):
            with patch.dict("os.environ", {**env, field: value}), self.assertRaises(ValueError):
                check.identity()
        with self.assertRaises(FileExistsError):
            check.seal(self.one, self.exe, self.identity, 1)

    def test_complete_and_missing_sets(self):
        check.aggregate(self.runs, self.identity)
        for stale in ({"commit": "b" * 40}, {"build": "42-2"}, {"bench": "c" * 64}, {"editor": ""}):
            with self.subTest(stale=stale), self.assertRaises(ValueError):
                check.aggregate(self.runs, {**self.identity, **stale})
        self.one.rename(self.runs / "measurements-4")
        with self.assertRaises(ValueError):
            check.aggregate(self.runs, self.identity)

    def test_one_record_cannot_stand_in_for_two_runners(self):
        (self.one / "verified.json").write_bytes((self.runs / "measurements-2/verified.json").read_bytes())
        with self.assertRaises(ValueError):
            check.aggregate(self.runs, self.identity)

    def test_require_both_matching_executables(self):
        for program in ("fastedit.exe", "fastedit-bench.exe"):
            path = self.exe / program
            before = path.read_bytes()
            path.write_bytes(before + b"changed")
            with self.subTest(program=program), self.assertRaises(ValueError):
                check.executables(self.exe, self.identity)
            path.write_bytes(before)

    def test_reject_failed_missing_duplicate_or_unmeasured_results(self):
        footer = "未達標或未完成的項目：0\r\n"
        for text in ("", footer, self.text + footer, self.text + "stale", self.text[:-4],
                     self.text.replace("：0 項", "：1 項"), self.text.replace("：0\r", "：1\r"),
                     self.text.replace("達標  ", "未達  ", 1), self.text.replace("達標  內容正確\r\n", "", 1),
                     self.text.replace("本機", "網路"), self.text.replace("比例 1", "比例 0.1"),
                     self.text + self.text):
            (self.one / self.report).write_bytes(text.encode())
            with self.subTest(tail=text[-46:]), self.assertRaises(ValueError):
                check.evidence(self.one)
        (self.one / self.report).write_bytes(self.text.replace("1.0 毫秒", "1.5 毫秒").encode())
        with self.assertRaises(ValueError):
            check.aggregate(self.runs, self.identity)
        (self.one / "FastEdit-量測結果-7.txt").write_bytes(self.text.encode())
        with self.assertRaises(ValueError):
            check.evidence(self.one)

    def test_check_names_modes_units_and_limits_even_when_all_110_lines_pass(self):
        rows = self.text.splitlines()
        counts = Counter(s for s in rows if s.startswith("達標  "))
        self.assertEqual(sum(counts.values()), 110)
        self.assertEqual(counts["達標  大視窗工作集：1.0 MiB（目標 150 以內）"], 4)
        self.assertEqual(counts["達標  前景內容與選取位置正確"], 1)
        for before, after in [
                ("內容正確", "沒有留下暫存檔"), ("存取權限不變", "其他檢查"),
                ("一般記錄檔，顯示卡：", "一般記錄檔，軟體："),
                ("UTF-16 記錄檔", "Big5 記錄檔"), ("MiB", "MB"),
                ("目標 16 以內", "目標 18 以內"), ("1.0 毫秒", "301 毫秒"),
                ("1.0 毫秒", "NaN 毫秒"), ("1.0 毫秒", "-1 毫秒"),
                ("997 個畫面", "99 個畫面"), ("997 個畫面", "1001 個畫面"),
                ("已釋放 79", "已釋放 78"), ("重讀 100", "重讀 78"), ("重讀 100", "重讀 101")]:
            changed = self.text.replace(before, after, 1)
            self.assertNotEqual(self.text, changed)
            self.assertEqual(changed.count("達標  "), 110)
            (self.one / self.report).write_bytes(changed.encode())
            with self.subTest(change=(before, after)), self.assertRaises(ValueError):
                check.record(self.one, self.identity, 1)
        for frames in [100, 1000]:
            varied = self.text.replace("997 個畫面", f"{frames} 個畫面").replace("重讀 100", "重讀 79")
            (self.one / self.report).write_bytes(varied.encode())
            self.assertEqual(len(check.evidence(self.one)), 6)

    def test_reject_changed_or_missing_image(self):
        path = self.one / "tabs.png"
        path.write_bytes(path.read_bytes() + b"new")
        with self.assertRaises(ValueError):
            check.aggregate(self.runs, self.identity)
        path.rename(self.one / "unrelated.png")
        with self.assertRaises(ValueError):
            check.evidence(self.one)
