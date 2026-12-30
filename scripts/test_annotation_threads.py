"""用临时 PDF 验证讨论串返存检查。运行 python3 scripts/test_annotation_threads.py。"""
import json
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest

import pymupdf as mu

checker = runpy.run_path(str(Path(__file__).with_name("check-annotation-threads.py")))
read, compare, ids = (checker[key] for key in ("read", "compare", "IDS"))


class ThreadChecks(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dest = Path(tmp.name) / "returned.pdf"
        self.samples = {k: checker["SAMPLES"] / file for k, file in checker["FILES"].items()}

    def write(self, sample, changes=()):
        with mu.open(self.samples[sample]) as doc:
            refs = {name: ref for ref, _, name in doc[0].annot_xrefs() if name}
            doc.xref_set_key(refs[ids[6]], "Contents", "(Checked)")
            for i, key, value in changes:
                doc.xref_set_key(refs[ids[i-1]], key, value)
            doc.save(self.dest, garbage=4, deflate=True)

    def test_samples_and_roundtrip(self):
        a, b, c = [read(self.samples[k]) for k in "ABC"]
        self.assertEqual(len({a[key].rect for key in ids[1:5]}), 1)
        self.assertEqual(len({b[key].rect for key in ids[1:5]}), 4)
        self.assertEqual([key for key in b if b[key] != c[key]], [ids[3]])
        for key in "ABC":
            source = read(self.samples[key])
            self.assertTrue(compare(source, source)[0], "未修改的原件不能通过")
            self.write(key, [(7, "T", "(Editor)"), (2, "RT", "null")])
            errors, notes = compare(source, read(self.dest))
            self.assertFalse(errors)
            self.assertTrue(notes)
        self.assertIn("上级", compare(b, read(self.dest))[0][0])

    def test_app_written_branches(self):
        source = read(self.samples["D"])
        self.assertEqual(set(source), set(ids))
        self.assertEqual([source[key].parent for key in ids],
                         ["", ids[0], ids[1], ids[2], ids[0], ids[4], ""])
        self.write("D")
        self.assertEqual(compare(source, read(self.dest))[0], [])

    @unittest.skipUnless(os.environ.get("PDF_READER_WRITEBACK_EXE"), "需要指定写回程序")
    def test_batch_and_compact(self):
        """从 D 出发，混合五类同批新父项、已有对象和多级回复。"""
        app = os.environ["PDF_READER_WRITEBACK_EXE"]
        base = self.samples["D"]
        with mu.open(base) as doc:
            refs = {name: ref for ref, _, name in doc[0].annot_xrefs() if name}
        items = []
        expected = {key: entry.parent for key, entry in read(base).items()}

        def add(i, kind, parent=None):
            item = dict(kind=kind, id=i, author="Reviewer", body=f"comment {i}",
                        color=[50, 150, 100], opacity=0.6)
            if kind == "ink":
                item.update(points=[[50, 60], [213, 61], [200, 83]], width=3)
            elif kind == "note":
                item.update(rect=[50, 65, 18, 18])
            else:
                item.update(quads=[[50, 70, 200, 15]])
            if isinstance(parent, str):
                # D 中的原件由一次追加生成，代号均为 0。
                item["reply_to"] = {"num": refs[parent], "gen": 0}
            elif parent is not None:
                item["reply_to"] = {"new": parent}
                parent = f"pd-fr:{parent}"
            expected[f"pd-fr:{i}"] = parent or ""
            items.append(item)

        for i, kind in enumerate(["highlight", "underline", "strike_out", "ink", "note"], 10):
            add(i, kind)
            add(i + 100, "note", i)
            add(i + 200, "note", i + 100)
        for i, name in enumerate(ids, 301):
            add(i, "note", name)
        job = self.dest.with_name("job.json")
        compact = self.dest.with_name("compact.pdf")
        job.write_text(json.dumps(dict(pdf=str(base), output=str(self.dest), incremental=True,
                                       pages=[dict(page=0, annotations=items[::-1])])), encoding="utf-8")
        subprocess.run([app, "--writeback", job], check=True)
        subprocess.run([app, "--compact", self.dest, compact], check=True)
        for file in (self.dest, compact):
            self.assertEqual({key: entry.parent for key, entry in read(file).items()}, expected)

    def test_icon_resize_and_highlight_padding_are_not_moves(self):
        source = read(self.samples["D"])
        self.assertEqual(source[ids[0]].rect, (46, 445, 343, 463))
        self.write("D", [(1, "Rect", "[45 444 344 464]"),
                         (2, "Rect", "[46 439 70 463]"),
                         (3, "Rect", "[46 439 70 463]")])
        errors, notes = compare(source, read(self.dest))
        self.assertFalse(errors)
        self.assertEqual(len(notes), 2)
        self.assertIn("外接矩形", notes[0])
        self.assertIn("02、03", notes[1])
        self.assertIn("24×24", notes[1])

    def test_moves_and_changed_text_ranges_fail_even_if_rect_is_unchanged(self):
        source = read(self.samples["D"])
        for i, key, value, msg in [
                (7, "Rect", "[66 120 84 138]", "左上角"),
                (2, "Rect", "[46 446 64 464]", "左上角"),
                (1, "QuadPoints", "[47 463 343 463 46 445 343 445]", "QuadPoints"),
                (1, "QuadPoints", "[46 463 343 463 46 445 343 445 1 4 3 4 1 2 3 2]", "QuadPoints")]:
            with self.subTest(value=value):
                self.write("D", [(i, key, value)])
                errors, _ = compare(source, read(self.dest))
                self.assertIn(msg, " ".join(errors))
        self.write("D", [(7, "Rect", "[65.5 120 83.5 138]")])
        self.assertEqual(compare(source, read(self.dest)), ([], []))

    def test_missing_or_incomplete_geometry_cannot_pass(self):
        for key, value in [("QuadPoints", "null"), ("QuadPoints", "[1 2 3]"),
                           ("Rect", "[1 2 3]"), ("Rect", "[0 0 0 0]")]:
            with self.subTest(key=key, value=value):
                self.write("D", [(1, key, value)])
                with self.assertRaises(ValueError):
                    read(self.dest)

    def test_changes_are_reported(self):
        source = read(self.samples["C"])
        for field, value, message in [("IRT", "null", "上级"), ("Contents", "(Changed)", "正文"),
                                      ("T", "(Editor)", "作者"), ("NM", "(Other)", "标识")]:
            with self.subTest(field=field):
                self.write("C", [(2, field, value)])
                errors, _ = compare(source, read(self.dest))
                self.assertIn(message, " ".join(errors))

    def test_ambiguous_relationships(self):
        for field, value in [("RT", "/Group"), ("NM", f"({ids[0]})"), ("IRT", "1 0 R")]:
            with self.subTest(field=field):
                self.write("B", [(2, field, value)])
                with self.assertRaises(ValueError):
                    read(self.dest)


if __name__ == "__main__":
    unittest.main()
