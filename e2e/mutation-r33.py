#!/usr/bin/env python3
"""R33 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r33.py <mutation-name>
可用名字：
  send_inflight_no_increment, migration_send_wait_removed,
  send_worker_slot_removed, send_cas_miss_ctx_dropped,
  cid_mime_hardcoded_jpeg, cid_src_case_sensitive,
  failed_start_defers_again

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


# (相对路径, 原文, 变异文, 测试命令[cwd, argv])
MUTATIONS = {
    # P1：worker 置位计数被删 → 迁移永远等不到在途投递
    "send_inflight_no_increment": (
        "src-tauri/src/state.rs",
        """        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let guard = SendGuard(std::sync::Arc::clone(counter));""",
        """        let guard = SendGuard(std::sync::Arc::clone(counter));""",
        rust_test("r33_acquire_send_slot_waits_unfreeze_then_counts"),
    ),
    # P1：migrate_impl 快照前不再等发送 → sending 状态被快照
    "migration_send_wait_removed": (
        "src-tauri/src/state.rs",
        """        if !self.wait_send_idle(MIGRATION_SEND_WAIT) {
            return Err(MIGRATION_SEND_BUSY_MSG.into());
        }""",
        """        if false {
            return Err(MIGRATION_SEND_BUSY_MSG.into());
        }""",
        rust_test("r33_migrate_impl_waits_send_before_snapshot"),
    ),
    # P1：worker 绕过 acquire_send_slot → 冻结前置窗口回归
    "send_worker_slot_removed": (
        "src-tauri/src/state.rs",
        """                let Some(_send_guard) = acquire_send_slot(migration_flag.as_ref(), &send_inflight)
                else {""",
        """                let _send_guard = ();
                if false
                {""",
        rust_test("r33_send_worker_uses_inflight_slot"),
    ),
    # P2：CAS miss 回跳丢列表上下文
    "send_cas_miss_ctx_dropped": (
        "src-tauri/src/ui/router.rs",
        """                Ok(None) => return send_cas_miss_redirect(id, &ctx_qs),""",
        """                Ok(None) => return send_cas_miss_redirect(id, ""),""",
        rust_test("r20_compose_send_cas_miss_shows_fixed_feedback"),
    ),
    # P2：cid 图 MIME 退回硬编码（avif/bmp 破图）
    "cid_mime_hardcoded_jpeg": (
        "src-tauri/src/mail/recv.rs",
        """                if crate::mail::inline_image_mime(&mime) {""",
        """                if mime.contains("png") {""",
        rust_test("r33_cid_inline_uses_real_mime_and_skips_non_whitelisted"),
    ),
    # P2：src 属性匹配退回大小写敏感 → SRC="cid:x" 漏替换
    "cid_src_case_sensitive": (
        "src-tauri/src/mail/recv.rs",
        """        if boundary && &b[i..i + 3] == b"src" {""",
        """        if boundary && &tag.as_bytes()[i..i + 3] == b"src" {""",
        rust_test("r33_cid_inline_accepts_uppercase_and_unquoted_src"),
    ),
    # P2：迁移启动失败又延迟冻结 → 重试误报「进行中」
    "failed_start_defers_again": (
        "src-tauri/src/state.rs",
        """            self.migration_committed
                .store(false, std::sync::atomic::Ordering::SeqCst);
            self.migration_pending
                .store(false, std::sync::atomic::Ordering::SeqCst);
            self.mark_migration_finished();
            return Err(e);""",
        """            self.migration_committed
                .store(false, std::sync::atomic::Ordering::SeqCst);
            self.migration_pending
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.mark_migration_finished();
            return Err(e);""",
        rust_test("r33_failed_migration_start_releases_immediately_for_retry"),
    ),
}


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in MUTATIONS:
        print("用法: python3 e2e/mutation-r33.py <" + "|".join(MUTATIONS) + ">", file=sys.stderr)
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
