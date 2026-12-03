#!/usr/bin/env python3
"""R39 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r39.py <mutation-name>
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
    # P1：cid 图 UTF-8 字节切片退回 str 切片（emoji 属性 panic）
    "cid_src_byte_slice_panic": (
        "src-tauri/src/mail/recv.rs",
        """        if boundary && &b[i..i + 3] == b"src" {""",
        """        if boundary && &lower[i..i + 3] == "src" {""",
        rust_test("r39_cid_src_with_multibyte_attr_no_panic"),
    ),
    # P1：落盘权限继承删除（覆盖 chmod 600 后变 644）
    "replace_perm_inherit_dropped": (
        "src-tauri/src/mail/mod.rs",
        """                #[cfg(not(windows))]
                if let Ok(md) = std::fs::symlink_metadata(path)
                    && md.is_file()
                    && let Err(err) = std::fs::set_permissions(&tmp, md.permissions())
                {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(err);
                }
""",
        "",
        rust_test("r39_write_replace_at_preserves_target_permissions"),
    ),
    # P1：sync_all 删除（掉电半截成品）
    "write_new_at_sync_dropped": (
        "src-tauri/src/mail/mod.rs",
        """    if let Err(err) = file.sync_all() {
        let _ = std::fs::remove_file(path);
        return Err(err);
    }
""",
        "",
        rust_test("r37_write_new_at_uses_create_new"),
    ),
    # P2：autosave handler 提前落地删除 → 补发重复注入大图
    "autosave_handler_landing_dropped": (
        "ui-dist/app.js",
        """                    if (ok && typeof mbxLandInlinePreparation === 'function') {
                        var iconfig = info && info.requestConfig;
                        if (mbxLandInlinePreparation(iconfig, xhr, true) && iconfig) {
                            iconfig.__mbxInlineLanded = true;
                            inflight.inlineLanded = true;
                        }
                    }
""",
        "",
        node_test("r39-autosave-inline-race.test.mjs"),
    ),
    # P2：afterRequest 的已落地 no-op 删除 → 提示被同请求后半段清掉
    "inline_landed_noop_dropped": (
        "ui-dist/app.js",
        """    if (config && config.__mbxInlineLanded) return;""",
        """    if (false && config && config.__mbxInlineLanded) return;""",
        node_test("r39-autosave-inline-race.test.mjs"),
    ),
    # P2：RFC2231 extended 标志被忽略 → 普通 continuation 单引号误判
    "rfc2231_plain_quote_misparsed": (
        "src-tauri/src/mail/recv.rs",
        """        if pos == 0 && *extended && val.contains('\\'') {""",
        """        if pos == 0 && val.contains('\\'') {""",
        rust_test("r39_rfc2231_plain_continuation_literal_apostrophe"),
    ),
    # P3：相邻 encoded-word 之间的 Unicode 空白退回丢弃
    "adjacent_word_unicode_space_dropped": (
        "src-tauri/src/mail/recv.rs",
        """                if !adjacent_word || !ascii_only {""",
        """                if !adjacent_word {""",
        rust_test("r39_adjacent_encoded_words_unicode_space_preserved"),
    ),
}


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in MUTATIONS:
        print("用法: python3 e2e/mutation-r39.py <" + "|".join(MUTATIONS) + ">", file=sys.stderr)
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
        for p in (ROOT / "src-tauri/src").rglob("*.rs"):
            p.touch()
        os.utime(path, None)
        print(f"[restore] {name}: 已恢复 {rel}")


if __name__ == "__main__":
    sys.exit(main())
