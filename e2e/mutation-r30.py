#!/usr/bin/env python3
"""R30 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r30.py <mutation-name>
可用名字：
  conf_literal_string_parse, notify_no_retry, status_actions_drop_list_query,
  compose_fail_keeps_flags, refresh_catch_no_seq, migration_done_no_guard

每个变异只改一处生产代码/样式，跑对应测试，期望测试失败（KILL）。
try/finally 自动恢复原文件；恢复后 touch 防陈旧 rlib/缓存。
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


def node_test(path):
    return (".", ["node", "--test", path])


# (相对路径, 原文, 变异文, 测试命令[cwd, argv])
MUTATIONS = {
    "conf_literal_string_parse": (
        "src-tauri/src/conf.rs",
        """fn parse_toml_string_line(line: &str, key: &str) -> Option<String> {
    toml::from_str::<BTreeMap<String, String>>(line.trim())
        .ok()?
        .remove(key)
}""",
        """fn parse_toml_string_line(line: &str, key: &str) -> Option<String> {
    Some(line.trim().strip_prefix(key)?.trim_start().strip_prefix('=')?.trim().trim_matches('"').to_string())
}""",
        rust_test("r30_parse_toml_string_line_handles_windows_literal_and_basic"),
    ),
    "notify_no_retry": (
        "src-tauri/src/notify.rs",
        """        record_retry_failed(&pending);""",
        """        let _ = &pending;""",
        rust_test("r30_notify_requeues_failed_ids_in_production_path"),
    ),
    "status_actions_drop_list_query": (
        "src-tauri/src/templates/email_status.html",
        """                hx-post="/emails/{{ email.id }}/resend{% if status_list_query %}?{{ status_list_query }}{% endif %}\"""",
        """                hx-post="/emails/{{ email.id }}/resend\"""",
        rust_test("r30_status_template_actions_carry_list_query"),
    ),
    "compose_fail_keeps_flags": (
        "ui-dist/app.js",
        """        if (elt.dataset) {
            delete elt.dataset.mbxBodyOk;
            delete elt.dataset.mbxSubjOk;
        }""",
        """        // R30 变异：fail() 不清确认标志""",
        node_test("e2e/unit/compose-confirm.test.mjs"),
    ),
    "refresh_catch_no_seq": (
        "ui-dist/app.js",
        """        if (my !== mbxRefreshSeq) return;
        if (typeof mbxToast === 'function') {""",
        """        if (typeof mbxToast === 'function') {""",
        node_test("e2e/unit/list-refresh.test.mjs"),
    ),
    "migration_done_no_guard": (
        "ui-dist/app.js",
        """    await add('migration-done', function (e) {
        // R30：与 progress 同口径——失败终态后到达的迟到 done 不得把失败
        // 文案覆盖成成功、更不得收起「重试/返回」出口（exit 未生效时是唯一出路）。
        if (mbxMigFailed) return;""",
        """    await add('migration-done', function (e) {""",
        node_test("e2e/unit/migration-modal.test.mjs"),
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
