#!/usr/bin/env bash
# 唯一门禁入口：本地、pre-push hook、CI 都调它，不要各自拼命令。
#
# 报告写在 target 目录下的 agent-gate/last.tsv，一行一步：
#   UTC 时间 / 步骤名 / 退出码 / 耗时
# 交接时贴这个路径，比"我跑过了"可核。
set -uo pipefail

# 本机 Windows 执行策略拒绝 target/ 下的可执行文件（exit 5），
# 测试与基准二进制因此跑不起来。把 target 目录挪到工作区外即可绕开，
# 已实测：该目录下 199 条测试全绿。
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/media-box-target}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1

REPORT="$CARGO_TARGET_DIR/agent-gate/last.tsv"
mkdir -p "$(dirname "$REPORT")"
: > "$REPORT"

fail=0
step() { # step <名字> <命令...>
    local name="$1"
    shift
    local start end code
    start=$(date +%s)
    echo "== $name"
    "$@"
    code=$?
    end=$(date +%s)
    printf '%s\t%s\t%s\t%ss\n' "$(date -u +%FT%TZ)" "$name" "$code" "$((end - start))" >> "$REPORT"
    if [ "$code" -ne 0 ]; then
        fail=1
        echo "!! $name 失败 (exit $code)"
    fi
}

# 静态层：风格、lint、双向编译。
step fmt cargo fmt --all --check
# scripts/ 不在任何 crate 里，cargo fmt 管不到，单独看格式。
step fmt-check rustfmt --check --edition 2024 scripts/check.rs
# -D warnings 是本门禁的核心：仓库 lint 配置很严，但 warn 不影响退出码。
step clippy cargo clippy --all-targets -- -D warnings
step check cargo check --all-targets
# hotpath feature 两侧都要能编译（基准依赖其 Criterion 适配层）。
step check-alloc cargo check --all-targets --features hotpath-alloc

# 运行层：全部测试，不需要 ffmpeg。
step test cargo test

# 机器可校验的散文：文档契约与结构契约。
# 检查器是单文件 Rust（scripts/check.rs），这里现编现跑，不占 workspace 成员。
CHECK_BIN="$CARGO_TARGET_DIR/agent-gate/check"
build_checker() {
    rustc --edition 2024 -O scripts/check.rs -o "$CHECK_BIN"
}
step checker build_checker
step docs "$CHECK_BIN" docs
step shapes "$CHECK_BIN" shapes

echo
if [ "$fail" -ne 0 ]; then
    echo "GATE FAIL — 报告: $REPORT"
    exit 1
fi
echo "GATE PASS — 报告: $REPORT"
