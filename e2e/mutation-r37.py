#!/usr/bin/env python3
"""R37 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r37.py <mutation-name>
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
    # P1：请求实例改回 form 匹配，交错响应会错配新图
    "inline_interleaved_form_key": (
        "ui-dist/app.js",
        """    var entry = MBX_INLINE_PREPARE.get(config);""",
        """    var entry = MBX_INLINE_PREPARE.get(mbxComposeForm(detail.elt));""",
        node_test("compose-inline-images.test.mjs"),
    ),
    # P3：提取器退回首个 '>' 截断，alt 内含 > 的大图漏转
    "inline_alt_gt_extract": (
        "ui-dist/app.js",
        """        var end = mbxInlineTagEnd(html, rel, lower);""",
        """        var end = html.indexOf('>', rel) + 1;""",
        node_test("compose-inline-images.test.mjs"),
    ),
    # P3：不清上次成功提示，后续失败仍显示"已转附件"
    "inline_stale_note": (
        "ui-dist/app.js",
        """    var oldNote = document.querySelector('.compose-note-inline');
    if (oldNote) {
        if (typeof oldNote.remove === 'function') oldNote.remove();
        else if (oldNote.parentNode) oldNote.parentNode.removeChild(oldNote);
    }""",
        """    var oldNote = document.querySelector('.compose-note-inline');
    if (false && oldNote) {
        if (typeof oldNote.remove === 'function') oldNote.remove();
        else if (oldNote.parentNode) oldNote.parentNode.removeChild(oldNote);
    }""",
        node_test("compose-inline-images.test.mjs"),
    ),
    # P2：单文件另存退回裸写，guard→write 软链竞态回归
    "single_save_fs_write": (
        "src-tauri/src/mail/mod.rs",
        """    write_dest_replacing(state, &dest, &bytes).map_err(|err| format!("另存失败：{err}"))?;""",
        """    std::fs::write(&dest, &bytes).map_err(|err| format!("另存失败：{err}"))?;""",
        rust_test("r37_single_save_and_exports_use_atomic_replace"),
    ),
    # P2：EML 导出退回裸写
    "export_eml_fs_write": (
        "src-tauri/src/ui/router.rs",
        """        Ok(eml) => match mail::write_dest_replacing(state, &dest, &eml.bytes) {""",
        """        Ok(eml) => match std::fs::write(&dest, &eml.bytes).map_err(|err| err.to_string()) {""",
        rust_test("r37_single_save_and_exports_use_atomic_replace"),
    ),
    # P2：EEXIST 不重试，整批另存中止
    "save_all_eexist_abort": (
        "src-tauri/src/mail/mod.rs",
        """                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && attempt < 7 => {""",
        """                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && attempt < 0 => {""",
        rust_test("r36_save_all_attachments_uses_create_new"),
    ),
    # P2：去重名兜底不查重，create_new 直接 EEXIST
    "unique_fallback_unchecked": (
        "src-tauri/src/mail/mod.rs",
        """    format!("{stem}-{}-{nanos}{ext}", used.len() + 1)""",
        """    format!("{stem}-{}{ext}", used.len() + 1)""",
        rust_test("r37_unique_file_name_fallback_stays_unique"),
    ),
    # P3：编译失败守卫改看 stdout，假 KILL 回归
    "compile_guard_checks_stdout": (
        "e2e/mutation-r29.py",
        """        if killed and any(marker in result.stderr for marker in (""",
        """        if killed and any(marker in result.stdout for marker in (""",
        node_test("mutation-runner-guard.test.mjs"),
    ),
    # P3：MIME 参数参与精确比较，text/html; charset 误判可预览
    "preview_kind_params": (
        "src-tauri/src/mail/mod.rs",
        """fn preview_kind_of(mime: &str, filename: &str) -> &'static str {
    // R37：MIME 参数不得参与精确比较，否则 `text/html; charset=utf-8` 会误判为可预览 text。
    let m = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();""",
        """fn preview_kind_of(mime: &str, filename: &str) -> &'static str {
    // R37 mutation: MIME 参数参与精确比较
    let m = mime.trim().to_ascii_lowercase();""",
        rust_test("r37_preview_kind_ignores_mime_parameters"),
    ),
    # P3：吞掉 encoded-word 与普通文本之间的有意义空格
    "rfc2047_space_dropped": (
        "src-tauri/src/mail/recv.rs",
        """                if leading.chars().all(|c| c.is_ascii_whitespace()) {
                    out.push(' ');
                } else {
                    out.push_str(leading);
                }""",
        """                // R38 mutation: drop significant space""",
        rust_test("decode_subject_joins_adjacent_encoded_words_split_multibyte"),
    ),
}


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in MUTATIONS:
        print("用法: python3 e2e/mutation-r37.py <" + "|".join(MUTATIONS) + ">", file=sys.stderr)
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
