#!/usr/bin/env python3
"""R28 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r28.py <mutation-name>
可用名字：
  boot_state_unwrap, boot_page_removed, boot_url_removed,
  startup_log_removed, workers_before_unfreeze

每个变异只改一处生产代码，跑对应测试，期望测试失败（KILL）。
脚本用 try/finally 自动恢复原文件；恢复后 touch 源文件防陈旧 rlib。
"""
import os
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
CARGO = os.path.expanduser("~/.cargo/bin/cargo")

TEST_R28_BOOT = ("src-tauri", [CARGO, "test", "--lib", "--offline",
                               "r28_boot_page_served_before_state_ready",
                               "--", "--test-threads=1"])
TEST_R28_WINDOW = ("src-tauri", [CARGO, "test", "--lib", "--offline",
                                 "r28_window_shown_before_state_assembly_and_navigate",
                                 "--", "--test-threads=1"])
TEST_R28_LOG = ("src-tauri", [CARGO, "test", "--lib", "--offline",
                              "r28_startup_stages_written_to_log_file",
                              "--", "--test-threads=1"])
TEST_R27_WORKERS = ("src-tauri", [CARGO, "test", "--lib", "--offline",
                                  "r27_background_workers_start_after_bootstrap_unfreeze",
                                  "--", "--test-threads=1"])

# (相对路径, 原文, 变异文, 测试命令[cwd, argv])
MUTATIONS = {
    "boot_state_unwrap": (
        "src-tauri/src/lib.rs",
        "let state = match app.try_state::<state::AppState>() {",
        "let state = match Some(app.state::<state::AppState>()) {",
        TEST_R28_BOOT,
    ),
    "boot_page_removed": (
        "src-tauri/src/lib.rs",
        "return ui::to_http_response(ui::Resp::boot_page());",
        "return ui::to_http_response(ui::Resp::not_ready());",
        TEST_R28_BOOT,
    ),
    "boot_url_removed": (
        "src-tauri/src/lib.rs",
        'format!("{APP_URL}__boot")',
        'format!("{APP_URL}")',
        TEST_R28_WINDOW,
    ),
    "startup_log_removed": (
        "src-tauri/src/lib.rs",
        "startup_log_reset(&anchor);\n",
        "",
        TEST_R28_LOG,
    ),
    "workers_before_unfreeze": (
        "src-tauri/src/lib.rs",
        """            app.state::<state::AppState>().finish_bootstrap();
            startup_log(anchor, started, "bootstrap: unfrozen");

            // M4 收件调度 + M5 清理器 + M4-2 定时发送调度：常驻线程
            // （每轮重读设置，改参数即时生效）。
            spawn_fetch_scheduler(app.clone());
            spawn_clean_scheduler(app.clone());
            spawn_send_scheduler(app.clone());
            // 已读回写 worker：合并窗口 + 单次连接批量 STORE（替代每封一次登录）
            spawn_seen_worker(app.clone());
            startup_log(anchor, started, "bootstrap: workers spawned");""",
        """            // M4 收件调度 + M5 清理器 + M4-2 定时发送调度：常驻线程
            // （每轮重读设置，改参数即时生效）。
            spawn_fetch_scheduler(app.clone());
            spawn_clean_scheduler(app.clone());
            spawn_send_scheduler(app.clone());
            // 已读回写 worker：合并窗口 + 单次连接批量 STORE（替代每封一次登录）
            spawn_seen_worker(app.clone());
            app.state::<state::AppState>().finish_bootstrap();
            startup_log(anchor, started, "bootstrap: unfrozen");
            startup_log(anchor, started, "bootstrap: workers spawned");""",
        TEST_R27_WORKERS,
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
