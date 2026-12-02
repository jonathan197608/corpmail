#!/usr/bin/env python3
"""R25 变异验证脚本（落盘，修复 R24 /tmp 脚本未入库问题）。

用法：python3 e2e/mutation-r25.py <mutation-name>
可用名字：worker_none_return, startup_double_load, autosave_handler_error, undo_expired_guard

每个变异只改一处生产代码，跑对应测试，期望测试失败（KILL）。
脚本用 try/finally 自动恢复原文件；恢复后 touch 源文件防陈旧 rlib。
禁止与全量门禁并行（曾因临时改坏生产代码导致假失败）。
"""
import os
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
CARGO = os.path.expanduser("~/.cargo/bin/cargo")

# (相对路径, 原文, 变异文, 测试命令[cwd, argv])
MUTATIONS = {
    # R31：四个 worker 的 None 分支本身完全同形，旧锚点 count=4 → 永久 exit 2，
    # 「4/5 KILL」声明不实。收窄到 seen worker（尾部 notify_seen() 唯一），
    # 护栏测试遍历四个 worker，改 seen 一处即足以验证鉴别力。不放宽 count!=1。
    "worker_none_return": (
        "src-tauri/src/lib.rs",
        """                None => {
                    // 本轮 panic 已在 worker_round 内留痕；短暂退避避免热循环，
                    // 然后继续下一轮，避免 worker 永久停摆。
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    continue;
                }
            }
        }
    });
    // 崩溃残留补发（上次进程在标志置位后退出，server 侧仍显示未读）
    handle.state::<state::AppState>().notify_seen();""",
        """                None => return,
            }
        }
    });
    // 崩溃残留补发（上次进程在标志置位后退出，server 侧仍显示未读）
    handle.state::<state::AppState>().notify_seen();""",
        ("src-tauri", [CARGO, "test", "--lib", "--offline",
                       "r24_all_background_workers_wrap_panic", "--", "--test-threads=1"]),
    ),
    "startup_double_load": (
        "src-tauri/src/lib.rs",
        """            let (conf_map, recovered_from_broken) = match conf::load_with_status(anchor) {
                Ok(v) => v,
                // R29：闭包内只返回纯 Err，弹框统一由调用方（后台线程 / e2e 同步分支）
                // 做一次。R28 曾在此直接 startup_fatal，后台 Err 分支又弹一次，同一
                // 错误连出两个原生对话框，用户要点两次「确定」才退出。
                Err(e) => return Err(e.into()),
            };""",
        """            let conf_map = crate::conf::load(anchor).unwrap_or_default();
            let recovered_from_broken = false;""",
        ("src-tauri", [CARGO, "test", "--lib", "--offline",
                       "r25_startup_loads_config_once_and_threads_it_through", "--", "--test-threads=1"]),
    ),
    "autosave_handler_error": (
        "ui-dist/app.js",
        """                    finish({
                        ok: ok,
                        status: xhr ? xhr.status : 0,
                        skipped: skipped,
                        error: mbxAutosaveErrorFromXhr(xhr)
                    });""",
        """                    finish({ ok: ok, status: xhr ? xhr.status : 0, skipped: skipped });""",
        (".", ["node", "--test", "e2e/unit/r25-autosave-error-order.test.mjs"]),
    ),
    "undo_expired_guard": (
        "src-tauri/src/ui/router.rs",
        """            let left = scheduled_at.saturating_sub(mail::now_epoch());
            left > 0 && left <= UNDO_SEND_SECS""",
        """            scheduled_at.saturating_sub(mail::now_epoch()) <= UNDO_SEND_SECS""",
        ("src-tauri", [CARGO, "test", "--lib", "--offline",
                       "r25_expired_schedule_autosave_still_allowed", "--", "--test-threads=1"]),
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
