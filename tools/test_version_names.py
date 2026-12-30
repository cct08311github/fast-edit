"""Verify the step 5 fixtures and their documentation, not a product matcher."""

import itertools
import json
from pathlib import Path
import unittest


DOCS = Path(__file__).resolve().parents[1] / "docs"


class VersionNames(unittest.TestCase):
    def setUp(self):
        self.data = json.loads((DOCS / "version-names.json").read_text(encoding="utf-8"))
        self.pairs = {}
        ids = set()
        for case in self.data["cases"] + self.data["supplementary"]:
            self.assertNotIn(case["id"], ids)
            ids.add(case["id"])
            self.assertIn(case["expect"], {"same", "different", "possible"})
            for pair in ((case["a"], case["b"]), (case["b"], case["a"])):
                self.assertNotIn(pair, self.pairs)
                self.pairs[pair] = case["expect"]

    def test_table_matches_the_machine_readable_pairs(self):
        self.assertEqual(len(self.data["cases"]), 65)
        cases = self.data["supplementary"]
        self.assertEqual([case["id"] for case in cases], [f"fe{i:02d}" for i in range(1, 24)])
        doc = (DOCS / "工作情境驗收.md").read_text(encoding="utf-8")
        self.assertIn(f"共用的 65 例和 {len(cases)} 筆補充案例", doc)
        table = doc.split("| 檔名 A | 檔名 B | 預期 | 依據 |\n", 1)[1].split("\n\n", 1)[0]
        self.assertEqual(
            table.splitlines()[1:],
            ["| `{a}` | `{b}` | `{expect}` | {why} |".format(**c) for c in cases],
        )

    def test_rule_boundaries_in_both_orders(self):
        for a, b, expected in [
            ("對帳程序_8.sql", "對帳程序_1_8.sql", "possible"),
            ("附件_1.docx", "附件_2.docx", "different"),
            ("報表.sql", "報表(PROD).sql", "different"),
            ("年度計畫.docx", "年度計畫_2026.docx", "possible"),
        ]:
            for pair in ((a, b), (b, a)):
                with self.subTest(pair=pair):
                    self.assertEqual(self.pairs.get(pair), expected)

    def test_groups_use_only_same_edges_in_every_input_order(self):
        self.assertEqual(len(self.data["groups"]), 3)
        for group in self.data["groups"]:
            names = group["files"]
            self.assertEqual(len(names), 3)
            expected = group["components"]
            self.assertEqual(sorted(itertools.chain.from_iterable(expected)), list(range(3)))
            for order in itertools.permutations(range(3)):
                parts = [{i} for i in order]
                for i, j in itertools.combinations(order, 2):
                    if self.pairs[names[i], names[j]] == "same":
                        left = next(c for c in parts if i in c)
                        right = next(c for c in parts if j in c)
                        if left is not right:
                            parts.remove(right)
                            left.update(right)
                self.assertEqual(sorted(map(sorted, parts)), expected)
