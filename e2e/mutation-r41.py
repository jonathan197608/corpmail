#!/usr/bin/env python3
"""R41 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r41.py <mutation-name>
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


WAIT_AND_ASSERT = """    await browser.waitUntil(
      async () => {
        const filtered = await $$('.mail-row')
        return filtered.length === 1 && (await subjectOf(filtered[0])).includes('欢迎使用')
      },
      { timeoutMsg: 'from=张伟 筛选未生效，仍读旧 DOM' },
    )
    const rows = await $$('.mail-row')
    expect(rows.length).toBe(1)
"""

ASSERT_AND_WAIT = """    const rows = await $$('.mail-row')
    expect(rows.length).toBe(1)
    await browser.waitUntil(
      async () => {
        const filtered = await $$('.mail-row')
        return filtered.length === 1 && (await subjectOf(filtered[0])).includes('欢迎使用')
      },
      { timeoutMsg: 'from=张伟 筛选未生效，仍读旧 DOM' },
    )
"""

# (相对路径, 原文, 变异文, 测试命令[cwd, argv])
MUTATIONS = {
    # P2：协议相对 URL 不再规范化为 https → 直连第三方、绕过代理 SSRF 校验
    "r41_protocol_relative_url_passthrough": (
        "src-tauri/src/mail/mod.rs",
        # R44 收敛：协议相对绝对化移到 canonical_remote_url 的 absolute 构造，
        # 旧函数体锚点已不存在；变异改为「不再绝对化」，同一行为测试须 KILL。
        """    let absolute = if t.starts_with("//") { format!("https:{t}") } else { t };
""",
        """    let absolute = t;
""",
        rust_test("r41_protocol_relative_remote_images_go_through_proxy"),
    ),
    # P2：view 端点不按扩展名推断 MIME → octet-stream + pic.png 破图
    "r41_view_ext_mime_dropped": (
        "src-tauri/src/ui/router.rs",
        """                        Some(inferred) => (inferred.to_string(), true),
""",
        """                        Some(_) => ("application/octet-stream".to_string(), false),
""",
        rust_test("r41_attachment_view_infers_image_mime_from_filename_when_header_is_octet_stream"),
    ),
    # P2：畸形 encoded-word 整头否决 → 好词前缀退化为 U+FFFD
    "r41_malformed_word_rejects_header": (
        "src-tauri/src/mail/recv.rs",
        """                    rest = after_word;
                    continue;
""",
        """                    return None;
""",
        rust_test("r41_malformed_encoded_word_keeps_good_prefix"),
    ),
    # P2：B12 筛选结果等待移到断言之后 → 护栏须拦住顺序倒置
    "r41_b12_guard_reordered": (
        "e2e/specs/04-list.spec.mjs",
        WAIT_AND_ASSERT,
        ASSERT_AND_WAIT,
        node_test("r13-e2e-harness.test.mjs"),
    ),
    # P2：收件状态条等待条件改死字符串 + 恒真返回 → 护栏须拦住
    "r41_r38_guard_dead_string": (
        "e2e/specs/03-settings.spec.mjs",
        """        const el = document.getElementById('fetch-status')
        return !!(el?.querySelector('.fs-err') || el?.querySelector('.fs-new') || el?.querySelector('.fs-dim'))
""",
        """        const s = "querySelector('.fs-err') querySelector('.fs-new') querySelector('.fs-dim')"
        return s.length > 0
""",
        node_test("r13-e2e-harness.test.mjs"),
    ),
}


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in MUTATIONS:
        print("用法: python3 e2e/mutation-r41.py <" + "|".join(MUTATIONS) + ">", file=sys.stderr)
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
