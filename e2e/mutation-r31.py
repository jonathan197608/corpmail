#!/usr/bin/env python3
"""R31 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r31.py <mutation-name>
可用名字：
  htmx_confirm_no_skip, side_refresh_no_seq, side_refresh_stale_toast,
  preview_avif_not_allowed, anchor_selfcheck_blind

每个变异只改一处生产代码/脚本，跑对应测试，期望测试失败（KILL）。
try/finally 自动恢复原文件；恢复后 touch 防陈旧 rlib/缓存。
退出码：0=KILL，1=ALIVE（护栏失效），2=锚点错误（参数或 count!=1）。
"""
import os
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
CARGO = os.path.expanduser("~/.cargo/bin/cargo")


def rust_test(name):
    return ("src-tauri", [CARGO, "test", "--lib", "--offline", name,
                          "--", "--test-threads=1"])


def node_test(path):
    return (".", ["node", "--test", path])


# (相对路径, 原文, 变异文, 测试命令[cwd, argv])
MUTATIONS = {
    # P1：issue(true) → issue()，页面模态确认后再弹原生 confirm。
    "htmx_confirm_no_skip": (
        "ui-dist/app.js",
        """        if (issue) issue(true);""",
        """        if (issue) issue();""",
        node_test("e2e/unit/htmx-confirm.test.mjs"),
    ),
    # P2：侧栏刷新去掉独立序号头 → beforeSwap 无代次可判，迟到响应覆盖新计数。
    "side_refresh_no_seq": (
        "ui-dist/app.js",
        """        var my = ++mbxSideRefreshSeq;
        var headers = {};
        headers[MBX_SIDE_SEQ_HEADER] = String(my);""",
        """        var my = 0;
        var headers = {};""",
        node_test("e2e/unit/side-refresh.test.mjs"),
    ),
    # P2：侧栏 catch 去掉代次守卫 → 过期失败弹 toast 覆盖新结果。
    "side_refresh_stale_toast": (
        "ui-dist/app.js",
        """            // 过期请求的失败不得覆盖新侧栏结果
            if (my !== mbxSideRefreshSeq) return;
            if (typeof mbxToast === 'function') mbxToast('侧栏刷新失败', 'err', 6000);""",
        """            // 过期请求的失败不得覆盖新侧栏结果
            if (typeof mbxToast === 'function') mbxToast('侧栏刷新失败', 'err', 6000);""",
        node_test("e2e/unit/side-refresh.test.mjs"),
    ),
    # P2：附件白名单回退到不含 avif 的旧口径 → 测试必须 FAIL。
    "preview_avif_not_allowed": (
        "src-tauri/src/mail/mod.rs",
        """        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp" | "image/avif"
    )""",
        """        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp"
    )""",
        rust_test("r31_attachment_view_inlines_avif_and_rejects_non_whitelist_images"),
    ),
    # P2：锚点自检鉴别力——把 count!=1 判定改成恒假（if False），
    # r31-anchor-selfcheck.test.mjs 静态断言该判定仍在，故变异后测试 FAIL = KILL。
    "anchor_selfcheck_blind": (
        "e2e/check-mutation-anchors.py",
        """            if count != 1:
                bad.append(f"{script.name}:{name}: {rel} 锚点应唯一，实际 {count} 处")""",
        """            if False:
                bad.append(f"{script.name}:{name}: {rel} 锚点应唯一，实际 {count} 处")""",
        (".", ["node", "--test", "e2e/unit/r31-anchor-selfcheck.test.mjs"]),
    ),
}


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in MUTATIONS:
        print(f"用法: {sys.argv[0]} <{'|'.join(MUTATIONS)}>", file=sys.stderr)
        return 2
    name = sys.argv[1]
    rel, old, new, (cwd, argv) = MUTATIONS[name]
    path = ROOT / rel
    original = path.read_text(encoding="utf-8")
    count = original.count(old)
    if count != 1:
        print(f"变异锚点必须唯一，实际 {count} 处: {rel}", file=sys.stderr)
        return 2
    try:
        path.write_text(original.replace(old, new, 1), encoding="utf-8")
        print(f"[mutate] {name}: 已改 {rel}")
        result = subprocess.run(argv, cwd=ROOT / cwd, capture_output=True, text=True)
        output = result.stdout + result.stderr
        killed = result.returncode != 0
        if killed and any(marker in result.stderr for marker in (
            "could not compile", "\nerror[E", "failed to run custom build command",
            "linking with", "error: could not find native static library",
        )):
            print(f"[result] {name}: INVALID（编译失败不算 KILL）", file=sys.stderr)
            print(output[-2000:], file=sys.stderr)
            return 2
        print(f"[result] {name}: {'KILL' if killed else 'ALIVE'} (exit={result.returncode})")
        if not killed:
            print(output[-2000:], file=sys.stderr)
        return 0 if killed else 1
    finally:
        path.write_text(original, encoding="utf-8")
        # 防陈旧 rlib：Rust 源文件变异后需 touch，否则 cargo 可能复用旧产物
        if rel.endswith(".rs"):
            for p in (ROOT / "src-tauri/src").rglob("*.rs"):
                p.touch()
        print(f"[restore] {name}: 已恢复 {rel}")


if __name__ == "__main__":
    sys.exit(main())
