#!/usr/bin/env python3
"""R27 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r27.py <mutation-name>
可用名字：
  workers_before_unfreeze, bootstrap_error_not_cleared, retry_button_plain,
  select_all_outside_menu, context_menu_enabled

每个变异只改一处生产代码，跑对应测试，期望测试失败（KILL）。
脚本用 try/finally 自动恢复原文件；恢复后 touch 源文件防陈旧 rlib。
"""
import os
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
CARGO = os.path.expanduser("~/.cargo/bin/cargo")

# (相对路径, 原文, 变异文, 测试命令[cwd, argv])
MUTATIONS = {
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
            spawn_seen_worker(app.clone());""",
        """            spawn_fetch_scheduler(app.clone());
            spawn_clean_scheduler(app.clone());
            spawn_send_scheduler(app.clone());
            spawn_seen_worker(app.clone());
            app.state::<state::AppState>().finish_bootstrap();""",
        ("src-tauri", [CARGO, "test", "--lib", "--offline",
                       "r27_background_workers_start_after_bootstrap_unfreeze",
                       "--", "--test-threads=1"]),
    ),
    "bootstrap_error_not_cleared": (
        "src-tauri/src/state.rs",
        """        // R27 兜底：启动期若已有 worker/协议回调在冻结窗口内写过迁移拦截文案，
        // 解冻时一并清掉，避免用户一进应用就看到与当前状态矛盾的假报错。
        // 只在本次确实持有 bootstrap 冻结时清；真实迁移（非启动冻结）留下的
        // 错误不得被误删。
        if BOOTSTRAP_FREEZE.load(std::sync::atomic::Ordering::SeqCst) {
            let mut s = self
                .fetch_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if s.last_error == MIGRATION_RUNNING_FETCH_MSG
                || s.last_error == MIGRATION_PENDING_MSG
            {
                s.last_error.clear();
                s.just_finished = false;
            }
        }
""",
        "",
        ("src-tauri", [CARGO, "test", "--lib", "--offline",
                       "r27_finish_bootstrap_clears_stale_migration_fetch_error",
                       "--", "--test-threads=1"]),
    ),
    "retry_button_plain": (
        "src-tauri/src/templates/fetch_status.html",
        """class="btn small fs-retry" hx-get="/emails/fetch\"""",
        """class="fs-retry" hx-get="/emails/fetch\"""",
        ("src-tauri", [CARGO, "test", "--lib", "--offline",
                       "r27_fetch_status_retry_uses_shared_button_style",
                       "--", "--test-threads=1"]),
    ),
    "select_all_outside_menu": (
        "src-tauri/src/templates/mail_list.html",
        """                    {# 跨页「选择全部 N 封」统一放批量操作菜单内：三视图同位置，
                       选中后文案较长，留在行内会把顶栏挤换行 #}
                    <a href="#" id="ba-select-all" hidden></a>
                    {% if folder == 'inbox' %}
                    <button type="button" data-batch="read">标已读</button>
                    <button type="button" data-batch="unread">标未读</button>
                    {% endif %}
                    <button type="button" data-batch="star">{{ ic.icon('star-fill') }} 置顶</button>
                    <button type="button" data-batch="unstar">{{ ic.icon('star') }} 取消置顶</button>
                </div>
            </div>
            <button type="button" class="btn small" id="ba-clear">清空选择</button>""",
        """                    {# 旧位置：仅 inbox 在菜单内 #}
                    {% if folder == 'inbox' %}<a href="#" id="ba-select-all" hidden></a>{% endif %}
                    {% if folder == 'inbox' %}
                    <button type="button" data-batch="read">标已读</button>
                    <button type="button" data-batch="unread">标未读</button>
                    {% endif %}
                    <button type="button" data-batch="star">{{ ic.icon('star-fill') }} 置顶</button>
                    <button type="button" data-batch="unstar">{{ ic.icon('star') }} 取消置顶</button>
                </div>
            </div>
            <button type="button" class="btn small" id="ba-clear">清空选择</button>
            {% if folder != 'inbox' %}
            <a href="#" id="ba-select-all" class="btn small" hidden></a>
            {% endif %}""",
        ("src-tauri", [CARGO, "test", "--lib", "--offline",
                       "r27_select_all_entry_unified_inside_batch_menu",
                       "--", "--test-threads=1"]),
    ),
    "context_menu_enabled": (
        "src-tauri/src/lib.rs",
        """                .initialization_script_for_all_frames(
                    "document.addEventListener('contextmenu', function (e) { e.preventDefault(); });",
                )
""",
        "",
        ("src-tauri", [CARGO, "test", "--lib", "--offline",
                       "r27_webview_context_menu_disabled",
                       "--", "--test-threads=1"]),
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
