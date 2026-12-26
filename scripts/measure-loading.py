"""独立进程测量文档切换。原始计时以微秒输出，最后按列给出毫秒中位数。"""
import argparse
from collections import defaultdict
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import sys

CASES = ("small", "notes100", "lines120", "text500", "large500", "lines2000")
TEST = "app::load_benchmark::document_loading"


def build(args, debug):
    cmd = ["cargo", *args, "-p", "app", "--offline", "--locked",
           "--message-format=json-render-diagnostics"]
    if not debug:
        cmd.append("--release")
    output = subprocess.check_output(cmd)
    for line in output.splitlines():
        item = json.loads(line)
        if (item["reason"] == "compiler-artifact" and item["target"]["name"] == "app"
                and item.get("executable")):
            return item["executable"]
    sys.exit(f"未找到构建产物 {cmd}")


def measure(binary, env, case):
    output = subprocess.check_output(
        [binary, "--ignored", "--exact", TEST, "--nocapture"],
        env=dict(env, LOAD_CASE=case), text=True,
    )
    expected = {"first", "idle", "save"}
    if case == "text500":
        expected.update(["search", "render", "both"])
    for line in output.splitlines():
        if line.startswith(("SAMPLE ", "TASK ", "LOAD ")):
            print(line, flush=True)
        if line.startswith("LOAD "):
            fields = dict(pair.split("=") for pair in line.split()[1:])
            action = fields.pop("action")
            if fields.pop("case") != case or action not in expected:
                sys.exit(f"意外计时结果 {line}")
            expected.remove(action)
            yield action, {name: int(value) for name, value in fields.items()}
    if expected:
        sys.exit(f"{case} 缺少计时结果 {sorted(expected)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--debug", action="store_true", help="改测本地开发构建")
    parser.add_argument("--runs", type=int, default=7, help="每个样本启动的独立进程数")
    parser.add_argument("--cases", nargs="+", choices=CASES, default=CASES)
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs 必须为正整数")
    os.chdir(Path(__file__).resolve().parents[1])
    env = os.environ.copy()
    env.pop("CHECK_PDF_FILE", None)
    env["PDF_READER_WRITEBACK_EXE"] = build(["build", "--bin", "app"], args.debug)
    binary = build(["test", "--lib", "--no-run"], args.debug)
    groups = defaultdict(list)
    for run in range(args.runs):
        print(f"RUN {run + 1} profile={'debug' if args.debug else 'release'}")
        for case in args.cases:
            for action, elapsed in measure(binary, env, case):
                groups[case, action].append(elapsed)

    for (case, action), rows in groups.items():
        fields = " ".join(
            f"{name}={median(row[name] for row in rows) / 1000:.3f}" for name in rows[0]
        )
        print(f"MEDIAN_MS case={case} action={action} {fields}")


if __name__ == "__main__":
    main()
