#!/usr/bin/env python3
"""R32 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r32.py <mutation-name>
可用名字：
  unavailable_redirect_drop_ctx, rfc2231_continuation_removed,
  oob_count_without_sub, side_data_folder_ignored, side_frame_whitelist_narrow,
  sfield_guard_loose

每个变异只改一处生产代码/护栏，跑对应测试，期望测试失败（KILL）。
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
    # P1：redirect_compose 丢 ctx_qs → 回撰写页确认时筛选页码全丢
    "unavailable_redirect_drop_ctx": (
        "src-tauri/src/ui/router.rs",
        """fn redirect_compose(draft_id: i64, error: &str, ctx_qs: &str) -> Resp {
    let url = format!("/compose?draft_id={draft_id}&error={}", urlencode(error));
    Resp::hx_redirect(&append_list_query(&url, ctx_qs))""",
        """fn redirect_compose(draft_id: i64, error: &str, ctx_qs: &str) -> Resp {
    let url = format!("/compose?draft_id={draft_id}&error={}", urlencode(error));
    Resp::hx_redirect(&url)""",
        rust_test("r32_unavailable_attachment_redirect_keeps_list_context"),
    ),
    # P2：continuation 解码不接入调用链 → 双写回退名占位
    "rfc2231_continuation_removed": (
        "src-tauri/src/mail/recv.rs",
        """        let filename = decode_ext_param_continuation(cd_raw, "filename")
            .or_else(|| decode_ext_param_continuation(ct_raw, "name"))""",
        """        let filename = None::<String>
            .or_else(|| decode_ext_param_continuation(ct_raw, "name"))""",
        rust_test("r32_rfc2231_continuation_wins_over_ascii_fallback"),
    ),
    # P2：OOB 计数丢 class=sub → 样式漂移
    "oob_count_without_sub": (
        "src-tauri/src/ui/router.rs",
        """format!("<span class=\\\"sub\\\" id=\\\"mail-count\\\" hx-swap-oob=\\\"outerHTML\\\">共 {total} 封</span>")""",
        """format!("<span id=\\\"mail-count\\\" hx-swap-oob=\\\"outerHTML\\\">共 {total} 封</span>")""",
        rust_test("list_rows_fragment_keeps_search_state"),
    ),
    # P2：JS 忽略 data-folder → 设置/联系人页刷新回落 inbox
    "side_data_folder_ignored": (
        "ui-dist/app.js",
        """    let folder = side ? side.getAttribute('data-folder') : null;""",
        """    let folder = null;""",
        node_test("e2e/unit/side-refresh.test.mjs"),
    ),
    # P2：后端白名单缩回三值 → settings 被吞成 inbox
    "side_frame_whitelist_narrow": (
        "src-tauri/src/ui/router.rs",
        """        Some(f @ ("sent" | "draft" | "inbox" | "contacts" | "settings" | "compose")) => {""",
        """        Some(f @ ("sent" | "draft" | "inbox" | "contacts")) => {""",
        rust_test("r32_side_frame_keeps_non_folder_highlight"),
    ),
    # P2：生产模板丢一个 sfield class → 静态精确计数护栏必须 FAIL
    "sfield_guard_loose": (
        "src-tauri/src/templates/settings_pane_receive.html",
        """        <div class="sfield">
            <label for="recv-test-password">""",
        """        <div class="sfield-broken">
            <label for="recv-test-password">""",
        node_test("e2e/unit/r13-e2e-harness.test.mjs"),
    ),
}


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in MUTATIONS:
        print("用法: python3 e2e/mutation-r32.py <" + "|".join(MUTATIONS) + ">", file=sys.stderr)
        return 2
    name = sys.argv[1]
    rel, old, new, (cwd, argv) = MUTATIONS[name]
    path = ROOT / rel
    original = path.read_text(encoding="utf-8")
    count = original.count(old)
    if count != 1:
        print(f"锚点应恰好出现 1 次，实际 {count}: {rel}", file=sys.stderr)
        return 2
    try:
        path.write_text(original.replace(old, new, 1), encoding="utf-8")
        # 模板经 include_str! 编译期嵌入（templates.rs），改 .html 后须 touch
        # templates.rs 触发重编译，否则 cargo 复用旧嵌入内容 → 假绿。
        if rel.endswith(".html"):
            (ROOT / "src-tauri/src/templates.rs").touch()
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
        if rel.endswith(".rs"):
            for p in (ROOT / "src-tauri/src").rglob("*.rs"):
                p.touch()
        if rel.endswith(".html"):
            (ROOT / "src-tauri/src/templates.rs").touch()
        print(f"[restore] {name}: 已恢复 {rel}")


if __name__ == "__main__":
    sys.exit(main())
