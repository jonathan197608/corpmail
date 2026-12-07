#!/usr/bin/env python3
"""R43 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r43.py <mutation-name>
每个变异只改一处文件，跑对应测试，期望测试失败（KILL）。
try/finally 自动恢复原文件；恢复后 touch 防陈旧缓存。
退出码：0=KILL，1=ALIVE（护栏失效），2=锚点错误或编译失败（不算 KILL）。
"""
import os
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent


def node_test(name):
    return (".", ["node", "--test", f"e2e/unit/{name}"])


def node_tests(*names):
    return (".", ["node", "--test", *[f"e2e/unit/{n}" for n in names]])


def rust_test(name):
    return ("src-tauri", [
        os.path.expanduser("~/.cargo/bin/cargo"),
        "test", "--lib", "--offline", name, "--", "--test-threads=1",
    ])


# (相对路径, 原文, 变异文, 测试命令[cwd, argv])
MUTATIONS = {
    # P1：控制字符剥除退回旧实现 → `htt\nps://` 等变体绕过代理直连第三方
    "r43_control_char_filter_dropped": (
        "src-tauri/src/mail/mod.rs",
        r"""    let compact: String = v.chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();
    let trimmed = compact.trim();
""",
        r"""    let trimmed = v.trim();
""",
        rust_test("r43_control_chars_in_url_variants_go_through_proxy"),
    ),
    # P1：定时清理不再登记副作用计数 → 迁移 fence 看不到写者，快照取到清理前的库
    "r43_clean_fence_dropped": (
        "src-tauri/src/lib.rs",
        r"""                // R43 P1：与 HTTP 路由 R24 D4 同口径——**先登记副作用，再判冻结**。
                // 旧实现只在轮首判一次 pending：清理事务 + 孤儿扫描可持续数秒，
                // 期间用户从设置页触发迁移，迁移的两道 fence（HTTP / SMTP）都
                // 看不到这个写者，快照取到清理前的库；清理随后提交到旧库，
                // 重启后已永久删除的邮件复活、detached 回退，无任何提示。
                // 登记后迁移会等计数归零才快照，快照必然包含清理结果。
                let side_effect = state.enter_side_effect(true);
                // 复查四 P2-1：冻结期跳过的清理不能等满下一个 24h，解冻后立刻补一轮
                let thaw_pending = if state.migration_pending() {
                    let why = match state.migration_phase() {
                        state::MigrationPhase::Running => "迁移进行中",
                        _ => "迁移待重启",
                    };
                    eprintln!("[clean] {why}，跳过本轮清理");
                    true
                } else {
                    if let Err(err) = clean::run(&state) {
                        eprintln!("[clean] 清理器执行失败：{err}");
                    }
                    false
                };
                // guard 只覆盖本轮清理本身，必须在下面的 24h/30s 等待之前退场，
                // 否则迁移等 side_effect 归零会一直耗到超时而放弃。
                drop(side_effect);
""",
        r"""                // R43 P1：与 HTTP 路由 R24 D4 同口径——**先登记副作用，再判冻结**。
                // 旧实现只在轮首判一次 pending：清理事务 + 孤儿扫描可持续数秒，
                // 期间用户从设置页触发迁移，迁移的两道 fence（HTTP / SMTP）都
                // 看不到这个写者，快照取到清理前的库；清理随后提交到旧库，
                // 重启后已永久删除的邮件复活、detached 回退，无任何提示。
                // 登记后迁移会等计数归零才快照，快照必然包含清理结果。
                // 复查四 P2-1：冻结期跳过的清理不能等满下一个 24h，解冻后立刻补一轮
                let thaw_pending = if state.migration_pending() {
                    let why = match state.migration_phase() {
                        state::MigrationPhase::Running => "迁移进行中",
                        _ => "迁移待重启",
                    };
                    eprintln!("[clean] {why}，跳过本轮清理");
                    true
                } else {
                    if let Err(err) = clean::run(&state) {
                        eprintln!("[clean] 清理器执行失败：{err}");
                    }
                    false
                };
                // guard 只覆盖本轮清理本身，必须在下面的 24h/30s 等待之前退场，
                // 否则迁移等 side_effect 归零会一直耗到超时而放弃。
""",
        rust_test("r43_static_guards_for_migration_fences_and_send_error"),
    ),
    # P2：发送队列装配失败退回静默 return → queued 邮件永不派发且无任何诊断
    "r43_send_worker_error_swallowed": (
        "src-tauri/src/state.rs",
        r"""            Err(err) => {
                eprintln!("[send] 发送队列未能启动：打开数据库失败（{}）：{err}", dir.display());
                self.push_startup_notice(format!(
                    "发送队列未能启动：数据库「{}」暂时无法打开（{err}）。待发邮件会留在队列中，请检查磁盘/权限后重启应用。",
                    dir.display()
                ));
                return;
            }
""",
        r"""            Err(_) => return,
""",
        rust_test("r43_static_guards_for_migration_fences_and_send_error"),
    ),
    # P2：stripComments 不再剥行尾注释 → 注释里的必需形态可伪造等待条件假绿
    "r44_strip_comments_dropped": (
        "e2e/unit/r13-e2e-harness.test.mjs",
        r"""      .replace(/\/\*[\s\S]*?\*\//g, '')
      .replace(/\/\/[^\n]*/g, '');
""",
        r"""      .replace(/\/\*[\s\S]*?\*\//g, '');
""",
        node_test("r13-e2e-harness.test.mjs"),
    ),
    # R44：scheme 白名单被删 → data:/cid: 等非远程形态被误判为可走代理，
    # 一致性测试的 4 个负例必须变红（编译通过，不能判 INVALID）。
    "r44_scheme_whitelist_dropped": (
        "src-tauri/src/mail/mod.rs",
        r"""    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    Some(parsed)
""",
        r"""    Some(parsed)
""",
        rust_test("r43_control_chars_in_url_variants_go_through_proxy"),
    ),
    # R44：共享 guard 不再监听 sendError → 网络错误（无 responseError）时
    # leaving 卡死，撰写页与设置页的行为测试都必须变红。
    "r44_leave_send_error_dropped": (
        "ui-dist/app.js",
        r"""    document.body.addEventListener('htmx:sendError', reset);
    document.addEventListener('invalid', reset, true);
""",
        r"""    document.addEventListener('invalid', reset, true);
""",
        node_tests("r17-compose-leave.test.mjs", "r14-settings-state.test.mjs"),
    ),
    # 首启性能：把 quick_check 退回开库同步路径 → 启动护栏必须变红。
    "perf_quick_check_back_on_open_path": (
        "src-tauri/src/db.rs",
        r"""    // R24 D3 + 首启性能：quick_check 代价与库大小线性相关（实测 5 万封库约 49s），
    // 已从开库关键路径移出，改由 spawn_quick_check 在后台用独立连接跑一次。
    // 开库只做 PRAGMA 与结构迁移，不再全库扫描；后台失败仍写标记供 UI 提示。
    Ok(conn)
""",
        r"""    // 变异：退回开库同步 quick_check（5 万封库 +49s 启动阻塞）
    let _ = quick_check_report(&conn);
    Ok(conn)
""",
        rust_test("startup_quick_check_runs_off_critical_path"),
    ),
    # 首启性能：后台检查退回只读连接 → FTS5 倒排索引校验要写临时表而失败，
    # 陈旧损坏标记无法清除，行为测试必须变红（编译通过）。
    "perf_quick_check_read_only_conn": (
        "src-tauri/src/db.rs",
        r"""    let conn = Connection::open(db_path).map_err(|e| e.to_string())?;
    conn.busy_timeout(std::time::Duration::from_secs(10))
        .map_err(|e| e.to_string())?;
""",
        r"""    let conn = Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| e.to_string())?;
""",
        rust_test("quick_check_background_clears_stale_marker"),
    ),
    # 完整性检查把瞬时写锁误判成损坏 → 用户看到假的「数据可能损坏」横幅。
    "perf_quick_check_lock_misreported_as_corruption": (
        "src-tauri/src/db.rs",
        r"""pub(crate) fn is_lock_contention(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("database is locked")
        || lower.contains("database table is locked")
        || lower.contains("database is busy")
        || lower.contains("sqlite_busy")
        || lower.contains("sqlite_locked")
}
""",
        r"""pub(crate) fn is_lock_contention(err: &str) -> bool {
    let _ = err;
    false
}
""",
        rust_test("quick_check_lock_contention_is_not_corruption"),
    ),
    # 升级版本漏改 MSIX Identity → 安装包版本与应用自报版本不一致。
    "release_version_manifest_desync": (
        "store-assets/msix/AppxManifest.xml",
        '    Version="0.3.1.0"\n',
        '    Version="0.3.0.0"\n',
        rust_test("release_version_consistent_across_manifests"),
    ),
}


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in MUTATIONS:
        print("用法: python3 e2e/mutation-r43.py <" + "|".join(MUTATIONS) + ">", file=sys.stderr)
        return 2
    name = sys.argv[1]
    rel, old, new, (cwd, argv) = MUTATIONS[name]
    path = ROOT / rel
    if not path.exists():
        print(f"变异目标文件不存在（锚点错误）：{rel}", file=sys.stderr)
        return 2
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
        for p in (ROOT / "src-tauri/src").rglob("*.rs"):
            p.touch()
        os.utime(path, None)
        print(f"[restore] {name}: 已恢复 {rel}")


if __name__ == "__main__":
    sys.exit(main())
