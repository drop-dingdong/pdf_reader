#!/usr/bin/env bash
# 本地/CI 统一门禁。用法：./scripts/check.sh
#
# 完整检查需要 PDFium，局部开发可以直接使用 cargo test。
set -euo pipefail
cd "$(dirname "$0")/.."

echo "== cargo fmt --check =="
cargo fmt --all -- --check

echo "== cargo clippy -D warnings =="
cargo clippy --workspace --all-targets --offline -- -D warnings

echo "== 发布检查脚本自测 =="
python3 -B scripts/test_release_checks.py
python3 -B scripts/test_measure_loading.py

echo "== PDFium、工作区测试、真实写回与回放基线 =="
python3 -B scripts/release_checks.py

echo "== PowerShell UTF-8 BOM =="
for f in scripts/*.ps1; do
  bom="$(head -c 3 "$f" | od -An -tx1 | tr -d ' \n')"
  if [ "$bom" != "efbbbf" ]; then
    echo "缺少 UTF-8 BOM：$f（Windows PowerShell 5.1 会按本地代码页读中文）" >&2
    exit 1
  fi
done

echo "== 文档链接 =="
./scripts/check-docs.sh

echo "全部检查通过"
