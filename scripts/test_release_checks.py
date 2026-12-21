"""隔离外部进程，验证漏测或依赖不可用时完整检查一定失败。"""

import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import release_checks as gate


class ReleaseChecks(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="release test ")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).absolute()
        self.scripts = self.root / "scripts/replay"
        self.baselines = self.root / "perf/baseline"
        for folder in (self.scripts, self.baselines):
            folder.mkdir(parents=True)
        self.app = self.root / "custom target/app"
        self.app.parent.mkdir()
        self.app.touch(mode=0o700)
        self.names = sorted(name + ".json" for name in gate.REQUIRED | {"extra"})
        for name in self.names:
            (self.scripts / name).write_bytes(b"{}")
            (self.baselines / name).write_bytes(b'{"profile":"structural"}')
        self.results = {"pdfium.ok": "ok", "writeback.ok": "ok",
                        "replays.txt": "\n".join(self.names)}
        self.fail = None
        self.compared = []

    def run_command(self, cmd, *, check, env=None, **options):
        self.assertTrue(check)
        if cmd[1] == self.fail:
            raise subprocess.CalledProcessError(1, cmd)
        if cmd[1] == "build":
            item = {"reason": "compiler-artifact", "target": {"name": "app"},
                    "executable": str(self.app)}
            return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(item).encode())
        if cmd[1] == "test":
            self.assertEqual(env["PDF_READER_WRITEBACK_EXE"], str(self.app))
            self.assertEqual(env["PDF_READER_REQUIRE_PDFIUM"], "1")
            for name, data in self.results.items():
                (Path(env["PDF_READER_CHECK_DIR"]) / name).write_text(data, encoding="utf-8")
        else:
            self.assertEqual(cmd[0], self.app)
            if cmd[1] == "--samples":
                self.assertEqual(cmd[2].parent, self.tmp)
            if cmd[1] == "--replay":
                self.assertTrue(cmd[2].is_file())
                self.assertEqual(cmd[3:], ["--compare", self.baselines / cmd[2].name])
                self.compared.append(cmd[2].name)

    def verify(self, **env):
        with tempfile.TemporaryDirectory(dir=self.root) as work:
            self.tmp = Path(work)
            with patch.dict(os.environ, env, clear=True), patch("sys.stdout", io.StringIO()), \
                    patch.object(subprocess, "run", self.run_command):
                gate.check(self.root, self.tmp)

    def test_auto_writer_isolated_samples_and_extra_baseline(self):
        (self.scripts / "preview.pdf.json").write_bytes(b"notes")
        self.verify()
        self.assertEqual(self.compared, self.names)

    def test_missing_or_unrelated_writer(self):
        with self.assertRaisesRegex(ValueError, "PDF_READER_WRITEBACK_EXE"):
            self.verify(PDF_READER_WRITEBACK_EXE="other")
        self.app.unlink()
        with self.assertRaisesRegex(ValueError, "写回程序缺失"):
            self.verify()

    def test_successful_cargo_exit_does_not_prove_tests_ran(self):
        for name in self.results.copy():
            with self.subTest(name=name), patch.dict(self.results):
                self.results.pop(name)
                with self.assertRaises(ValueError):
                    self.verify()

    def test_unregistered_script(self):
        (self.scripts / "new.json").touch()
        with self.assertRaisesRegex(ValueError, "new.json"):
            self.verify()

    def test_missing_pair_or_baseline(self):
        (self.scripts / "ink.json").unlink()
        with self.assertRaisesRegex(ValueError, "缺少回放脚本"):
            self.verify()
        (self.baselines / "ink.json").unlink()
        with self.assertRaisesRegex(ValueError, "缺少预期结构基线"):
            self.verify()

    def test_corrupt_or_timing_baseline(self):
        for data in (b"", b'{"profile":"timing"}'):
            with self.subTest(data=data), self.assertRaisesRegex(ValueError, "结构基线"):
                (self.baselines / "ink.json").write_bytes(data)
                self.verify()

    def test_external_failures_propagate(self):
        for step in ("build", "--selftest", "test", "--samples", "--replay"):
            with self.subTest(step=step):
                self.fail = step
                with self.assertRaises(subprocess.CalledProcessError):
                    self.verify()


if __name__ == "__main__":
    unittest.main()
