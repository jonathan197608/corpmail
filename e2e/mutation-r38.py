#!/usr/bin/env python3
"""R38 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r38.py <mutation-name>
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
    # P1：暂存键退回 detail.xhr（真实 htmx configRequest 无 xhr → 整链失效）
    "inline_config_key_xhr": (
        "ui-dist/app.js",
        """        mbxRememberInlinePreparation(detail, prepared);""",
        """        mbxRememberInlinePreparation(detail.xhr, prepared);""",
        node_test("compose-inline-images.test.mjs"),
    ),
    # P1：afterRequest 取回键退回 xhr（不再认 requestConfig）
    "inline_apply_key_xhr": (
        "ui-dist/app.js",
        """    var config = detail.requestConfig;
    if (!config || !MBX_INLINE_PREPARE.has(config)) return;""",
        """    var config = detail.xhr;
    if (!config || !MBX_INLINE_PREPARE.has(config)) return;""",
        node_test("compose-inline-images.test.mjs"),
    ),
    # P3：旧提示清除挪回匹配之后，无图请求残留旧提示
    "inline_stale_note_late_clear": (
        "ui-dist/app.js",
        """    var oldNote = document.querySelector('.compose-note-inline');
    if (oldNote) {
        if (typeof oldNote.remove === 'function') oldNote.remove();""",
        """    var oldNote = null;
    if (oldNote) {
        if (typeof oldNote.remove === 'function') oldNote.remove();""",
        node_test("compose-inline-images.test.mjs"),
    ),
    # P2：Windows 上标设备名退回只认 ASCII 数字
    "os_safe_name_superscript_dropped": (
        "src-tauri/src/mail/mod.rs",
        """            matches!(
                (chars.next(), chars.next()),
                (Some('1'..='9' | '\\u{00b9}' | '\\u{00b2}' | '\\u{00b3}'), None)
            )""",
        """            matches!(
                (chars.next(), chars.next()),
                (Some('1'..='9'), None)
            )""",
        rust_test("r38_os_safe_name_windows_superscript_device_names"),
    ),
    # P3：From 重解码退回 split('<').next() 截断显示名内部 <
    "from_name_split_lt": (
        "src-tauri/src/mail/recv.rs",
        """                mailparse::addrparse(&decoded)
                    .ok()
                    .and_then(|list| list.extract_single_info())
                    .map(|i| i.display_name.unwrap_or_default())
                    .filter(|v| !v.is_empty() && v != &from_name)""",
        """                decoded
                    .split('<')
                    .next()
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty() && v != &from_name)""",
        rust_test("r38_from_name_with_angle_bracket_is_not_truncated"),
    ),
    # P3：Unicode 空白退回无条件 ASCII 空格
    "unicode_space_forced_ascii": (
        "src-tauri/src/mail/recv.rs",
        """                if leading.chars().all(|c| c.is_ascii_whitespace()) {
                    out.push(' ');
                } else {
                    out.push_str(leading);
                }""",
        """                out.push(' ');""",
        rust_test("r38_encoded_word_unicode_space_preserved"),
    ),
}


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in MUTATIONS:
        print("用法: python3 e2e/mutation-r38.py <" + "|".join(MUTATIONS) + ">", file=sys.stderr)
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
