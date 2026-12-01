#!/usr/bin/env python3
"""R31 门禁：所有变异脚本的 old 锚点必须在当前源码中恰好出现一次。

背景：R25 的 worker_none_return old 曾在 lib.rs 命中 4 次（四个 worker 的
None 分支同形），脚本 `count != 1 → exit 2` 让它永久既不 KILL 也不 ALIVE，
而门禁汇总仍把「4/5 全 KILL」写进终值——变异基建假绿。

本脚本只读：动态 import 每个 mutation-r*.py 的 MUTATIONS，对每项 old 在
目标文件里 count()，任何 != 1 即 fail（exit 1）。可单测/门禁钉死。
"""
import importlib.util
import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPTS = sorted((ROOT / "e2e").glob("mutation-r*.py"))


def main():
    if not SCRIPTS:
        print("未找到任何 mutation-r*.py", file=sys.stderr)
        return 1
    total = 0
    bad = []
    for script in SCRIPTS:
        spec = importlib.util.spec_from_file_location(script.stem, script)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        for name, (rel, old, _new, _cmd) in mod.MUTATIONS.items():
            total += 1
            path = ROOT / rel
            if not path.exists():
                bad.append(f"{script.name}:{name}: 目标文件不存在 {rel}")
                continue
            count = path.read_text(encoding="utf-8").count(old)
            if count != 1:
                bad.append(f"{script.name}:{name}: {rel} 锚点应唯一，实际 {count} 处")
    print(f"[check-mutation-anchors] {total} 项，异常 {len(bad)} 项")
    for line in bad:
        print(f"  - {line}", file=sys.stderr)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
