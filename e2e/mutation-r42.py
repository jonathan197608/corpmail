#!/usr/bin/env python3
"""R42 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r42.py <mutation-name>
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


def rust_test(name):
    return ("src-tauri", [
        os.path.expanduser("~/.cargo/bin/cargo"),
        "test", "--lib", "--offline", name, "--", "--test-threads=1",
    ])


# (相对路径, 原文, 变异文, 测试命令[cwd, argv])
MUTATIONS = {
    # P1：反斜杠归一删除 → 变体 URL 直连第三方、绕过代理 SSRF
    "r42_backslash_normalization_dropped": (
        "src-tauri/src/mail/mod.rs",
        """    let t = trimmed.replace('\\\\', "/");
""",
        """    let t = trimmed.to_string();
""",
        rust_test("r42_backslash_url_variants_go_through_proxy"),
    ),
    # P1：迁移目标校验退回 exists() → 悬空软链穿透 VACUUM 写到外部
    "r42_migration_symlink_guard_dropped": (
        "src-tauri/src/state.rs",
        """    if std::fs::symlink_metadata(dest_path.join("corpmail.db")).is_ok() {
        return Err("目标目录已存在 corpmail.db，请选择空目录".into());
    }
""",
        """    if dest_path.join("corpmail.db").exists() {
        return Err("目标目录已存在 corpmail.db，请选择空目录".into());
    }
""",
        rust_test("r42_migration_target_rejects_symlinks_with_symlink_metadata"),
    ),
    # P2：keychain 写成功但清旧密文失败时不同步缓存 → 本会话持续用旧密码
    "r42_keychain_cache_stale": (
        "src-tauri/src/secrets.rs",
        """        cache_put(account, GetResult::Keychain(password.to_string()));
        return Err(format!("写入 keychain 成功，但清理本地旧密码失败：{e}"));
""",
        """        return Err(format!("写入 keychain 成功，但清理本地旧密码失败：{e}"));
""",
        rust_test("keychain_recovery_reports_purge_failure"),
    ),
    # P3：附件落盘缺 fsync → 掉电留下元数据在、内容空的附件
    "r42_attachment_fsync_dropped": (
        "src-tauri/src/mail/mod.rs",
        """            file.sync_all()
                .map_err(|err| format!("附件刷盘失败：{err}"))?;
""",
        "",
        rust_test("r42_attachment_ingest_fsyncs_before_commit"),
    ),
    # P3：坏词组结算退回整头否决 → 畸形词夹跨字节组时整头乱码
    "r42_lossy_group_flush_dropped": (
        "src-tauri/src/mail/recv.rs",
        """                    let had_group = group.is_some();
                    push_group_lossy(group.take(), &mut out, &mut merged);
                    if had_group {
                        merged = true;
                    }
""",
        """                    if let Some((gcs, _, gpayload, count)) = group.take() {
                        out.push_str(&decode_payload(&gcs, &gpayload)?);
                        merged |= count >= 2;
                    }
""",
        rust_test("r42_malformed_word_between_split_utf8_words_keeps_header"),
    ),
    # P2：补发递归不继承已落地标记 → 第三跳 afterRequest 清掉提示
    "r42_inline_landed_inheritance_dropped": (
        "ui-dist/app.js",
        """                mbxAutosaveRequest(form, doc, htx, timeoutMs, inflight.inlineLanded).then(resolve);
""",
        """                mbxAutosaveRequest(form, doc, htx, timeoutMs).then(resolve);
""",
        node_test("r39-autosave-inline-race.test.mjs"),
    ),
    # P3：B12 等待体换成「必需模式塞进字符串 + 恒真 return」→ 静态护栏须拦
    "r42_b12_literal_forgery_guard_dropped": (
        "e2e/specs/04-list.spec.mjs",
        """        const filtered = await $$('.mail-row')
        return filtered.length === 1 && (await subjectOf(filtered[0])).includes('欢迎使用')
""",
        """        const hint = "$$('.mail-row') subjectOf( length === 1 欢迎使用"
        return hint.length > 0
""",
        node_test("r13-e2e-harness.test.mjs"),
    ),
    # P3：身份判定只读 d.path → 真实 htmx 下永不 settle（静态护栏须拦）
    "r42_pathinfo_guard_dropped": (
        "e2e/unit/r39-autosave-inline-race.test.mjs",
        """        /d\\.pathInfo && d\\.pathInfo\\.requestPath/,
""",
        """        /d\\.pathInfo && d\\.NEVER_MATCH/,
""",
        node_test("r39-autosave-inline-race.test.mjs"),
    ),
}


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in MUTATIONS:
        print("用法: python3 e2e/mutation-r42.py <" + "|".join(MUTATIONS) + ">", file=sys.stderr)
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
