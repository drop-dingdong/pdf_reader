"""完整检查。只有本次运行完成真实读写与回放后，才接受 cargo test 的成功结果。"""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


# 只扫描目录会漏掉被误删的基线。新加入的结构基线也一律比较。
REQUIRED = {
    "annotate_zoom", "click_link", "drag_pan", "ink", "ink_many",
    "page_walk", "start_high", "tiling_800", "undo_redo", "whole_pages",
}


def build_app():
    build = subprocess.run(
        ["cargo", "build", "--offline", "-p", "app", "--bin", "app",
         "--message-format=json-render-diagnostics"],
        check=True, stdout=subprocess.PIPE,
    )
    # 使用 Cargo 返回的实际路径，兼容 CARGO_TARGET_DIR、目标三元组和 .exe。
    for line in build.stdout.splitlines():
        item = json.loads(line)
        if (item["reason"] == "compiler-artifact" and item["target"]["name"] == "app"
                and item.get("executable")):
            app = Path(item["executable"]).absolute()
            if not app.is_file() or not os.access(app, os.X_OK):
                raise ValueError(f"写回程序缺失或不可执行 {app}")
            override = os.environ.get("PDF_READER_WRITEBACK_EXE")
            if override and Path(override).resolve() != app.resolve():
                raise ValueError(f"PDF_READER_WRITEBACK_EXE 与本次构建的 {app} 不同，请取消设置")
            return app
    raise ValueError("Cargo 未返回 app 写回程序")


def check_results(tmp, scripts):
    for name, purpose in [("pdfium.ok", "PDFium 读页与文本提取"),
                          ("writeback.ok", "真实写回、回滚、重试与重开核对")]:
        result = tmp / name
        if not result.is_file() or result.read_bytes() != b"ok":
            raise ValueError(f"未完成{purpose}，请检查测试依赖与过滤条件")
        print(f"已验证{purpose}", flush=True)

    report = tmp / "replays.txt"
    if not report.is_file():
        raise ValueError("未执行整组回放")
    ran = report.read_text(encoding="utf-8").splitlines()
    if not ran or sorted(ran) != sorted(scripts):
        raise ValueError(f"回放与脚本目录不一致，漏跑 {sorted(scripts - set(ran))}，"
                         f"多余 {sorted(set(ran) - scripts)}，请检查重复项与 CASES")
    print(f"回放完成 {len(ran)} 项", flush=True)


def check(root, tmp):
    replay = root / "scripts/replay"
    # 同目录可能存在手动回放生成的 .pdf.json、备份和旧 .annot.json。
    scripts = {p.name for p in replay.glob("*.json")
               if not p.match("*.pdf*.json") and not p.match("*.annot.json")}
    baselines = sorted((root / "perf/baseline").glob("*.json"))
    missing = REQUIRED - {p.stem for p in baselines}
    if missing:
        raise ValueError(f"缺少预期结构基线 {sorted(missing)}")
    for path in baselines:
        if path.name not in scripts:
            raise ValueError(f"缺少回放脚本 {path.name}")
        try:
            baseline = json.loads(path.read_bytes())
        except ValueError as error:
            raise ValueError(f"结构基线损坏 {path} {error}") from error
        if not isinstance(baseline, dict) or baseline.get("profile") != "structural":
            raise ValueError(f"不是结构基线 {path}")

    app = build_app()
    print(f"写回程序 {app}", flush=True)
    env = os.environ.copy()
    # cargo test 的工作目录是各 crate，必须让它们使用同一份用户指定的库。
    if env.get("PDFIUM_PATH"):
        env["PDFIUM_PATH"] = os.path.abspath(env["PDFIUM_PATH"])
    subprocess.run([app, "--selftest"], check=True, env=env)
    subprocess.run(
        ["cargo", "test", "--workspace", "--offline"], check=True,
        env=dict(env, PDF_READER_WRITEBACK_EXE=str(app), PDF_READER_REQUIRE_PDFIUM="1",
                 PDF_READER_CHECK_DIR=str(tmp)),
    )
    check_results(tmp, scripts)

    # 不修改开发者的样本和笔记，也不允许上次生成的文件掩盖样本生成失败。
    samples = tmp / "samples"
    samples.mkdir()
    subprocess.run([app, "--samples", samples], check=True, env=env)
    for path in baselines:
        script = samples / path.name
        shutil.copyfile(replay / path.name, script)
        subprocess.run([app, "--replay", script, "--compare", path], check=True, env=env)
    print(f"结构基线比较通过 {len(baselines)} 项")


if __name__ == "__main__":
    try:
        with tempfile.TemporaryDirectory(prefix="pdf-check-") as directory:
            check(Path.cwd(), Path(directory).absolute())
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"发布检查失败 {error}")
