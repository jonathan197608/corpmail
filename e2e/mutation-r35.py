#!/usr/bin/env python3
"""R35 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r35.py <mutation-name>
可用名字：
  inline_sethtml_in_config, inline_success_guard_removed,
  side_frame_running_dropped, send_shutdown_guard_removed,
  save_all_symlink_write_through, export_ui_dest_param_renamed

每个变异只改一处生产代码，跑对应测试，期望测试失败（KILL）。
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


def node_test(name):
    return (".", ["node", "--test", f"e2e/unit/{name}"])


# (相对路径, 原文, 变异文, 测试命令[cwd, argv])
MUTATIONS = {
    # P1：把不可逆 setHtml 搬回可取消的 configRequest 阶段
    "inline_sethtml_in_config": (
        "ui-dist/app.js",
        """        var prepared = mbxPrepareInlineImages();
        mbxRememberInlinePreparation(detail.xhr, prepared);""",
        """        var prepared = mbxPrepareInlineImages();
        mbxEditor.setHtml(prepared.html);
        mbxRememberInlinePreparation(detail.xhr, prepared);""",
        node_test("compose-inline-images.test.mjs"),
    ),
    # P1：后端失败也替换编辑器，图片没落附件先丢
    "inline_success_guard_removed": (
        "ui-dist/app.js",
        """    if (!mbxInlineWriteSucceeded(xhr)) return;""",
        """    if (false && !mbxInlineWriteSucceeded(xhr)) return;""",
        node_test("compose-inline-images.test.mjs"),
    ),
    # P2：侧栏占位状态条不再继承收件中，用户一刷新就误放开按钮
    "side_frame_running_dropped": (
        "src-tauri/src/templates/side.html",
        """         data-running="{{ 'true' if frame.fetch_running else 'false' }}\"""",
        """         data-running="false\"""",
        rust_test("r35_side_frame_keeps_fetch_running_disable_state"),
    ),
    # P2：置位计数后不再二次确认退出位，退出中仍发起 SMTP 投递。
    # 不删循环入口的 shutdown 检查——那会让循环永久重来（超时不叫 KILL）。
    "send_shutdown_guard_removed": (
        "src-tauri/src/state.rs",
        """        if !flag.load(std::sync::atomic::Ordering::SeqCst) && !shutdown() {
            return Some(guard);
        }""",
        """        if !flag.load(std::sync::atomic::Ordering::SeqCst) {
            return Some(guard);
        }""",
        rust_test("r35_acquire_send_slot_rechecks_shutdown_after_counter"),
    ),
    # P2：悬空软链重新按 exists() 判可用，写穿目录外
    "save_all_symlink_write_through": (
        "src-tauri/src/mail/mod.rs",
        """        used.iter().any(|u| u == name) || std::fs::symlink_metadata(dir.join(name)).is_ok()""",
        """        used.iter().any(|u| u == name) || dir.join(name).exists()""",
        rust_test("r35_save_all_attachments_does_not_follow_dangling_symlink"),
    ),
    # P2：前端导出 UI 参数名写错，后端收不到 dest
    "export_ui_dest_param_renamed": (
        "ui-dist/app.js",
        """        await htmx.ajax('POST', `/emails/${emailId}/export-eml`, {
            target: '#toast',
            swap: 'innerHTML',
            values: { dest }
        });""",
        """        await htmx.ajax('POST', `/emails/${emailId}/export-eml`, {
            target: '#toast',
            swap: 'innerHTML',
            values: { path: dest }
        });""",
        node_test("export-ui.test.mjs"),
    ),
}


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in MUTATIONS:
        print("用法: python3 e2e/mutation-r35.py <" + "|".join(MUTATIONS) + ">", file=sys.stderr)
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
        print(f"[restore] {name}: 已恢复 {rel}")


if __name__ == "__main__":
    sys.exit(main())
