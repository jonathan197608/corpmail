#!/usr/bin/env python3
"""R29 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r29.py <mutation-name>
可用名字：
  bootstrap_no_catch, double_dialog, select_all_hidden_uncovered,
  boot_path_mismatch, navigate_prod_removed

每个变异只改一处生产代码/样式，跑对应测试，期望测试失败（KILL）。
try/finally 自动恢复原文件；恢复后 touch 防陈旧 rlib/缓存。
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


# (相对路径, 原文, 变异文, 测试命令[cwd, argv])
MUTATIONS = {
    "bootstrap_no_catch": (
        "src-tauri/src/lib.rs",
        """                    let outcome = std::panic::catch_unwind(
                        std::panic::AssertUnwindSafe(bootstrap),
                    );
                    let failure = match outcome {
                        Ok(Ok(())) => None,
                        Ok(Err(err)) => Some(format!("{err}")),
                        Err(payload) => Some(format!(
                            "启动线程异常中止（{}）",
                            panic_text(payload.as_ref())
                        )),
                    };""",
        """                    let failure = match bootstrap() {
                        Ok(()) => None,
                        Err(err) => Some(format!("{err}")),
                    };""",
        rust_test("r29_bootstrap_thread_catches_panic"),
    ),
    "double_dialog": (
        "src-tauri/src/lib.rs",
        """                Err(e) => return Err(e.into()),""",
        """                Err(e) => { startup_fatal(app, &e); return Err(e.into()); },""",
        rust_test("r29_startup_fatal_shows_dialog_only_once"),
    ),
    "select_all_hidden_uncovered": (
        "ui-dist/app.css",
        """.topbar .split-menu a[hidden],
.topbar .split-menu button[hidden] {
    display: none;
}""",
        """.topbar .split-menu a[hidden],
.topbar .split-menu button[hidden] {
    display: flex;
}""",
        rust_test("r29_split_menu_hidden_link_is_really_hidden"),
    ),
    "boot_path_mismatch": (
        "src-tauri/src/lib.rs",
        """if boot_req.path == "/__boot" {""",
        """if boot_req.path == "/boot" {""",
        rust_test("r28_boot_page_served_before_state_ready"),
    ),
    # R35：旧变异用 url.clone() 是语义等价改写，只因静态字符串守卫才 KILL。
    # R36：第一次改成 navigate(&format!(...)) 虽是行为回归，却因 WebviewWindow::
    # navigate 收 Url 值而编译失败（exit 101 被旧脚本当 KILL，仍是假 KILL）。
    # 现先解析成 Url 再跳 boot 页：编译通过、行为真实错误、静态锚点消失。
    "navigate_prod_removed": (
        "src-tauri/src/lib.rs",
        """                        if let Err(err) = window.navigate(url) {""",
        """                        let boot_url: tauri::Url = format!("{APP_URL}__boot").parse().expect("入口 URL 恒合法");
                        if let Err(err) = window.navigate(boot_url) {""",
        rust_test("r28_window_shown_before_state_assembly_and_navigate"),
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
        os.utime(path, None)
        print(f"[restore] {rel} 已恢复并 touch")


if __name__ == "__main__":
    sys.exit(main())
