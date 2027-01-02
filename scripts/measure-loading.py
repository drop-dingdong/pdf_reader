"""独立进程测量文档切换。原始计时以微秒输出，最后按列给出毫秒中位数。"""
import argparse
from collections import defaultdict
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import sys
import time

CASES = ("small", "notes100", "lines120", "text500", "large500", "lines2000", "links2000")
TEST = "app::load_benchmark::document_loading"


def build(args, debug, root):
    cmd = ["cargo", *args, "-p", "app", "--offline", "--locked",
           "--message-format=json-render-diagnostics"]
    if not debug:
        cmd.append("--release")
    output = subprocess.check_output(cmd, cwd=root)
    for line in output.splitlines():
        item = json.loads(line)
        if (item["reason"] == "compiler-artifact" and item["target"]["name"] == "app"
                and item.get("executable")):
            return item["executable"]
    sys.exit(f"未找到构建产物 {cmd}")


def measure(binary, env, case, *, warmup=False):
    output = subprocess.check_output(
        [binary, "--ignored", "--exact", TEST, "--nocapture"],
        env=dict(env, LOAD_CASE=case), text=True,
    )
    expected = {"first", "idle", "save"}
    if case == "text500":
        expected.update(["search", "render", "both"])
    for line in output.splitlines():
        # 单核 libtest 可能在 SAMPLE 前输出测试名。
        if "SAMPLE case=" in line:
            line = line[line.index("SAMPLE case="):]
        if not warmup and line.startswith(("SAMPLE ", "TASK ", "LOAD ")):
            print(line, flush=True)
        if line.startswith("LOAD "):
            fields = dict(pair.split("=") for pair in line.split()[1:])
            action = fields.pop("action")
            if fields.pop("case") != case or action not in expected:
                sys.exit(f"意外计时结果 {line}")
            expected.remove(action)
            yield action, metrics({name: int(value) for name, value in fields.items()})
    if expected:
        sys.exit(f"{case} 缺少计时结果 {sorted(expected)}")


def metrics(row):
    # 旧实现有独立的 version 阶段。每次先合并，再对多轮取中位数。
    for suffix in ("", "_cpu", "_offcpu"):
        key = "index" + suffix
        if key in row:
            row["version_index" + suffix] = row[key] + row.get("version" + suffix, 0)
        # 合并扫描前 backend 包含 PDFium 打开，readback 包含注释索引匹配。
        parts = ("pdfium", "scan", "match_index") if "scan" in row else ("backend", "readback")
        if all(part + suffix in row for part in parts):
            row["scan_and_match" + suffix] = sum(row[part + suffix] for part in parts)
    return row


def paired(rows, baseline, key):
    """相同轮次的差，负数表示当前版更快。"""
    if len(rows) != len(baseline) or not rows:
        raise ValueError("缺少配对样本")
    diffs = [new[key] - old[key] for new, old in zip(rows, baseline)]
    return median(diffs) / 1000, sum(d < 0 for d in diffs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--debug", action="store_true", help="改测本地开发构建")
    parser.add_argument("--runs", type=int, default=7, help="每个样本启动的独立进程数")
    parser.add_argument("--cases", nargs="+", choices=CASES, default=CASES)
    parser.add_argument("--baseline-dir", type=Path, help="含同一计时代码的本地基准仓库，逐轮交换运行顺序")
    parser.add_argument("--pause-ms", type=int, default=0, help="每次正式启动前的空闲毫秒数，不计入测量")
    args = parser.parse_args()
    if args.pause_ms < 0:
        parser.error("--pause-ms 不能为负数")
    if args.runs < 1:
        parser.error("--runs 必须为正整数")
    if len(args.cases) != len(set(args.cases)):
        parser.error("--cases 不能重复指定同一样本")
    root = Path(__file__).resolve().parents[1]
    roots = {"current": root}
    if args.baseline_dir:
        baseline = args.baseline_dir.resolve()
        probe = Path("crates/app/src/app/load_benchmark.rs")
        if baseline == root or not (baseline / probe).is_file():
            parser.error("--baseline-dir 必须是另一份本地工作区")
        if (baseline / probe).read_bytes() != (root / probe).read_bytes():
            parser.error("两版必须使用相同的 load_benchmark.rs，见 docs/testing.md 第 15 节")
        roots = {"baseline": baseline, **roots}
    os.chdir(root)
    builds = {}
    for label, directory in roots.items():
        env = os.environ.copy()
        env.pop("CHECK_PDF_FILE", None)
        env["PDF_READER_WRITEBACK_EXE"] = build(["build", "--bin", "app"], args.debug, directory)
        binary = build(["test", "--lib", "--no-run"], args.debug, directory)
        builds[label] = (binary, env)
    if args.baseline_dir:
        old, new = builds.values()
        if old[0] == new[0] or old[1]["PDF_READER_WRITEBACK_EXE"] == new[1]["PDF_READER_WRITEBACK_EXE"]:
            parser.error("两版需要不同的 Cargo 输出目录")
        for case in args.cases:
            for binary, env in builds.values():
                list(measure(binary, env, case, warmup=True))
    groups = defaultdict(list)
    for run in range(args.runs):
        order = list(builds)
        if run % 2:
            order.reverse()
        for case in args.cases:
            for label in order:
                if args.pause_ms:
                    time.sleep(args.pause_ms / 1000)
                print(f"RUN {run + 1} profile={'debug' if args.debug else 'release'} "
                      f"build={label} case={case}", flush=True)
                for action, elapsed in measure(*builds[label], case):
                    groups[label, case, action].append(elapsed)

    for (label, case, action), rows in groups.items():
        fields = " ".join(
            f"{name}={median(row[name] for row in rows) / 1000:.3f}" for name in rows[0]
        )
        tag = f"build={label} " if args.baseline_dir else ""
        print(f"MEDIAN_MS {tag}case={case} action={action} {fields}")
        if args.baseline_dir and label == "current":
            baseline = groups["baseline", case, action]
            for key in ("total", "total_cpu", "total_offcpu", "scan_and_match", "scan_and_match_cpu",
                        "version_index", "smoke", "reopen", "writer_child_cpu"):
                if key in rows[0]:
                    delta, faster = paired(rows, baseline, key)
                    print(f"PAIRED case={case} action={action} metric={key} "
                          f"median_delta_ms={delta:.3f} lower={faster}/{len(rows)}")


if __name__ == "__main__":
    main()
