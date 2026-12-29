"""用临时 PDF 验证讨论串返存检查。运行 python3 scripts/test_annotation_threads.py。"""
from pathlib import Path
import runpy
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
