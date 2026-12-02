#!/usr/bin/env python3
"""R34 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r34.py <mutation-name>
可用名字：
  send_wait_after_fence, cid_quote_gt_truncated,
  cid_image_alias_dropped, rfc2047_mixed_gives_up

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


# (相对路径, 原文, 变异文, 测试命令[cwd, argv])
MUTATIONS = {
    # P1：把发送等待挪回二次确认之后（R33 的时序回归）
    "send_wait_after_fence": (
        "src-tauri/src/state.rs",
        """        if !self.wait_send_idle(MIGRATION_SEND_WAIT) {
            return Err(MIGRATION_SEND_BUSY_MSG.into());
        }
        if !self.migration_pending()
            || self
                .migration_committed
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(MIGRATION_CANCELLED_MSG.into());
        }""",
        """        if !self.migration_pending()
            || self
                .migration_committed
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(MIGRATION_CANCELLED_MSG.into());
        }
        if !self.wait_send_idle(MIGRATION_SEND_WAIT) {
            return Err(MIGRATION_SEND_BUSY_MSG.into());
        }""",
        rust_test("r24_migrate_impl_fences_http_idle_twice_before_snapshot"),
    ),
    # P2：标签定位退回首个 `>`，引号内的 > 截断 src
    "cid_quote_gt_truncated": (
        "src-tauri/src/mail/recv.rs",
        """        let mut quote: Option<char> = None;
        let mut tag_end = lower.len();
        for (i, ch) in lower[after..].char_indices() {
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => {}
                None if ch == '"' || ch == '\\'' => quote = Some(ch),
                None if ch == '>' => {
                    tag_end = after + i + 1;
                    break;
                }
                _ => {}
            }
        }""",
        """        let tag_end = lower[after..]
            .find('>')
            .map(|p| after + p + 1)
            .unwrap_or(lower.len());""",
        rust_test("r33_cid_inline_accepts_uppercase_and_unquoted_src"),
    ),
    # P2：不再识别 `<image>` legacy alias
    "cid_image_alias_dropped": (
        "src-tauri/src/mail/recv.rs",
        """        let rel = match (lower[cursor..].find("<img"), lower[cursor..].find("<image")) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };""",
        """        let rel = lower[cursor..].find("<img");""",
        rust_test("r33_cid_inline_accepts_uppercase_and_unquoted_src"),
    ),
    # P2：混合普通文本时退回整体放弃合并，跨词字节乱码回归
    "rfc2047_mixed_gives_up": (
        "src-tauri/src/mail/recv.rs",
        """        } else {
            // 普通文本：先结算当前词组，再原样保留这段文本""",
        """        } else {
            return None;
            // 普通文本：先结算当前词组，再原样保留这段文本""",
        rust_test("decode_subject_joins_adjacent_encoded_words_split_multibyte"),
    ),
}


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in MUTATIONS:
        print("用法: python3 e2e/mutation-r34.py <" + "|".join(MUTATIONS) + ">", file=sys.stderr)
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
