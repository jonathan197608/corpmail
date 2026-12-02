#!/usr/bin/env python3
"""R36 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r36.py <mutation-name>
可用名字：
  inline_inflight_duplicate_attachment, navigate_compile_error_regression,
  save_all_create_new_removed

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


# (相对路径, 原文, 变异文, 测试命令[cwd, argv])
MUTATIONS = {
    # P2：在途编辑时整段跳过替换，原图留在编辑器 → autosave 补发重复落附件
    "inline_inflight_duplicate_attachment": (
        "ui-dist/app.js",
        """    var next = mbxDropKnownInlineImages(current, entry.prepared.converted);""",
        """    var next = current;""",
        node_test("compose-inline-images.test.mjs"),
    ),
    # P2：R29 变异退回 &String 编译失败形态，守卫必须拒绝
    "navigate_compile_error_regression": (
        "e2e/mutation-r29.py",
        """                        let boot_url: tauri::Url = format!("{APP_URL}__boot").parse().expect("入口 URL 恒合法");""",
        """                        if let Err(err) = window.navigate(&format!("{APP_URL}__boot")) {""",
        node_test("mutation-runner-guard.test.mjs"),
    ),
    # P2：guard 后退回 std::fs::write 语义，竞态软链可写穿/覆盖目录项
    "save_all_create_new_removed": (
        "src-tauri/src/mail/mod.rs",
        """            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)""",
        """            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&target)""",
        ("src-tauri", [
            os.path.expanduser("~/.cargo/bin/cargo"),
            "test", "--lib", "--offline", "r36_save_all_attachments_uses_create_new",
            "--", "--test-threads=1",
        ]),
    ),
}


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in MUTATIONS:
        print("用法: python3 e2e/mutation-r36.py <" + "|".join(MUTATIONS) + ">", file=sys.stderr)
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
        if killed and ("could not compile" in result.stderr or "\nerror[E" in result.stderr):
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
        else:
            os.utime(path, None)
        print(f"[restore] {name}: 已恢复 {rel}")


if __name__ == "__main__":
    sys.exit(main())
