#!/usr/bin/env python3
"""R40 变异验证脚本（落盘，禁止与全量门禁并行）。

用法：python3 e2e/mutation-r40.py <mutation-name>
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


WAIT_AND_IDLE = """    await browser.waitUntil(
      async () => browser.execute(() => {
        const el = document.getElementById('fetch-status')
        return !!(el?.querySelector('.fs-err') || el?.querySelector('.fs-new') || el?.querySelector('.fs-dim'))
      }),
      { timeout: 10000, timeoutMsg: '空闲态未挂载 fs-err/fs-new/fs-dim 阶段节点' },
    )
    const idle = await browser.execute(() => {
      const el = document.getElementById('fetch-status')
      return {
        text: el?.textContent ?? '',
        hasErr: !!el?.querySelector('.fs-err'),
        hasNew: !!el?.querySelector('.fs-new'),
        hasDim: !!el?.querySelector('.fs-dim'),
      }
    })
"""

IDLE_THEN_WAIT = """    const idle = await browser.execute(() => {
      const el = document.getElementById('fetch-status')
      return {
        text: el?.textContent ?? '',
        hasErr: !!el?.querySelector('.fs-err'),
        hasNew: !!el?.querySelector('.fs-new'),
        hasDim: !!el?.querySelector('.fs-dim'),
      }
    })
    await browser.waitUntil(
      async () => browser.execute(() => {
        const el = document.getElementById('fetch-status')
        return !!(el?.querySelector('.fs-err') || el?.querySelector('.fs-new') || el?.querySelector('.fs-dim'))
      }),
      { timeout: 10000, timeoutMsg: '空闲态未挂载 fs-err/fs-new/fs-dim 阶段节点' },
    )
"""

LANDING_BLOCK = """                    if (ok && typeof mbxLandInlinePreparation === 'function') {
                        var iconfig = info && info.requestConfig;
                        if (mbxLandInlinePreparation(iconfig, xhr, true) && iconfig) {
                            iconfig.__mbxInlineLanded = true;
                            inflight.inlineLanded = true;
                        }
                    }
"""
# 移回 draft_id 分支内时缩进加一级，且 ok 已由外层分支保证。
LANDING_INNER = "\n".join(
    ("    " + line if line.strip() else line)
    for line in LANDING_BLOCK.rstrip("\n").replace(
        "if (ok && typeof", "if (typeof"
    ).split("\n")
) + "\n"

# (相对路径, 原文, 变异文, 测试命令[cwd, argv])
MUTATIONS = {
    # P2：Windows 权限继承 cfg 守卫删除 → 只读 tmp 残留邮件正文
    "r40_windows_cfg_guard_dropped": (
        "src-tauri/src/mail/mod.rs",
        """                #[cfg(not(windows))]
""",
        "",
        rust_test("r40_windows_perm_inherit_guard"),
    ),
    # P2：chmod 失败重新吞掉 → 静默放宽隐私文件权限
    "r40_chmod_error_swallowed": (
        "src-tauri/src/mail/mod.rs",
        """                    && let Err(err) = std::fs::set_permissions(&tmp, md.permissions())
                {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(err);
                }
""",
        """                {
                    let _ = std::fs::set_permissions(&tmp, md.permissions());
                }
""",
        rust_test("r40_windows_perm_inherit_guard"),
    ),
    # P2：idle 取样移到 fs-* 等待之前 → 读首帧旧 DOM 假红
    "r40_e2e_idle_sample_before_wait": (
        "e2e/specs/03-settings.spec.mjs",
        WAIT_AND_IDLE,
        IDLE_THEN_WAIT,
        node_test("r13-e2e-harness.test.mjs"),
    ),
    # P2：等待条件改成 return true + 死字符串 → 恒真 no-op 等待
    "r40_e2e_wait_noop": (
        "e2e/specs/03-settings.spec.mjs",
        """        const el = document.getElementById('fetch-status')
        return !!(el?.querySelector('.fs-err') || el?.querySelector('.fs-new') || el?.querySelector('.fs-dim'))
""",
        """        const stageNames = 'fs-err fs-new fs-dim'
        return true
""",
        node_test("r13-e2e-harness.test.mjs"),
    ),
    # P3：提前落地塞回 draft_id 分支 → 异常成功响应补发重复注入大图
    "r40_autosave_landing_requires_draft_id": (
        "ui-dist/app.js",
        LANDING_BLOCK + """                    var res = null;
                    if (ok) {
                        try { res = JSON.parse(xhr.responseText); } catch (e) { res = null; }
                    }
                    if (ok && res && res.ok && res.draft_id > 0) {
""",
        """                    var res = null;
                    if (ok) {
                        try { res = JSON.parse(xhr.responseText); } catch (e) { res = null; }
                    }
                    if (ok && res && res.ok && res.draft_id > 0) {
""" + LANDING_INNER,
        node_test("r39-autosave-inline-race.test.mjs"),
    ),
    # P2：B12 去掉筛选结果等待 → ui:// 首帧旧 DOM 假红
    "r40_e2e_b12_wait_dropped": (
        "e2e/specs/04-list.spec.mjs",
        """    await browser.waitUntil(
      async () => {
        const filtered = await $$('.mail-row')
        return filtered.length === 1 && (await subjectOf(filtered[0])).includes('欢迎使用')
      },
      { timeoutMsg: 'from=张伟 筛选未生效，仍读旧 DOM' },
    )
""",
        "",
        node_test("r13-e2e-harness.test.mjs"),
    ),
    # R41 P2：补发继承「已落地」标记删除 → 补发 afterRequest 清掉刚建提示
    # （目标改为已跟踪的 app.js；.workbuddy 审计文档不该成为门禁依赖）
    "r41_inline_landed_token_dropped": (
        "ui-dist/app.js",
        """                if (inflight.inlineLanded) MBX_AUTOSAVE_NEXT_INLINE_LANDED = true;
""",
        "",
        node_test("r39-autosave-inline-race.test.mjs"),
    ),
}


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in MUTATIONS:
        print("用法: python3 e2e/mutation-r40.py <" + "|".join(MUTATIONS) + ">", file=sys.stderr)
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
