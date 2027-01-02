"""加载计时的同轮配对、预热与进程隔离。"""
import contextlib
import importlib.util
import io
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("loading", Path(__file__).with_name("measure-loading.py"))
loading = importlib.util.module_from_spec(spec)
spec.loader.exec_module(loading)


class LoadingMeasurements(unittest.TestCase):
    def test_merge_old_version_before_summarizing(self):
        old = loading.metrics(dict(version=20, index=15, version_cpu=18, index_cpu=12,
                                   version_offcpu=2, index_offcpu=3))
        self.assertEqual(old["version_index"], 35)
        self.assertEqual(old["version_index_cpu"], 30)
        self.assertEqual(old["version_index_offcpu"], 5)
        self.assertEqual(loading.metrics(dict(index=12))["version_index"], 12)

    def test_compare_combined_scan_with_both_old_stages(self):
        old = loading.metrics(dict(backend=55, readback=40, backend_cpu=50, readback_cpu=30))
        new = loading.metrics(dict(pdfium=5, scan=60, match_index=3, search_wait=21,
                                   pdfium_cpu=5, scan_cpu=55, match_index_cpu=2))
        self.assertEqual(old["scan_and_match"], 95)
        self.assertEqual(old["scan_and_match_cpu"], 80)
        self.assertEqual(new["scan_and_match"], 68)
        self.assertEqual(new["scan_and_match_cpu"], 62)

    def test_median_of_paired_changes(self):
        rows = [{"total": x} for x in (1000, 9000, 4500)]
        old = [{"total": x} for x in (2000, 7000, 5000)]
        self.assertEqual(loading.paired(rows, old, "total"), (-0.5, 2))
        with self.assertRaises(ValueError):
            loading.paired(rows[:-1], old, "total")

    def test_warmups_alternation_and_matching_writers(self):
        runs = []

        def build(args, debug, root):
            return root / ("tests" if args[0] == "test" else "app")

        def measure(binary, env, case, *, warmup=False):
            self.assertEqual(env["PDF_READER_WRITEBACK_EXE"], binary.parent / "app")
            runs.append((binary.parent == baseline, warmup))
            yield "idle", {
                "total": 1000 if binary.parent == baseline else 800,
                "scan_and_match": 500 if binary.parent == baseline else 400,
            }

        with tempfile.TemporaryDirectory() as tmp:
            baseline = Path(tmp).resolve()
            probe = Path("crates/app/src/app/load_benchmark.rs")
            (baseline / probe).parent.mkdir(parents=True)
            (baseline / probe).write_bytes((Path(__file__).resolve().parents[1] / probe).read_bytes())
            args = ["measure-loading.py", "--baseline-dir", str(baseline),
                    "--runs", "2", "--cases", "lines2000", "--pause-ms", "250"]
            out = io.StringIO()
            self.addCleanup(os.chdir, Path.cwd())
            with patch.object(loading, "build", build), patch.object(loading, "measure", measure), \
                    patch("sys.argv", args), patch.object(loading.time, "sleep") as pause, \
                    contextlib.redirect_stdout(out):
                loading.main()
            self.assertEqual(pause.call_count, 4)
            pause.assert_called_with(0.25)
            self.assertEqual(runs, [(True, True), (False, True), (True, False),
                                    (False, False), (False, False), (True, False)])
            self.assertIn("median_delta_ms=-0.200 lower=2/2", out.getvalue())
            self.assertIn("metric=scan_and_match median_delta_ms=-0.100 lower=2/2", out.getvalue())


if __name__ == "__main__":
    unittest.main()
