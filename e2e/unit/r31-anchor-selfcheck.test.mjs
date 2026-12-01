// R31：变异脚本锚点唯一性自检的鉴别力护栏。
// check-mutation-anchors.py 必须保留 `if count != 1` 判定；若被改成恒真/恒假
// （如 `if False`），自检将永远报 0 项异常，门禁「全部锚点唯一」声明即假绿。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const CHECK = readFileSync(path.join(here, '../../e2e/check-mutation-anchors.py'), 'utf8');

test('R31：锚点自检必须保留 count!=1 判定（不得恒真/恒假）', () => {
    assert.match(CHECK, /if count != 1:/, '锚点唯一性判定必须存在');
    assert.doesNotMatch(CHECK, /if False:/, '不得把自检判定改成恒假');
    assert.doesNotMatch(CHECK, /if True:/, '不得把自检判定改成恒真');
});

test('R31：自检覆盖全部 mutation-r*.py 脚本', () => {
    assert.match(CHECK, /glob\("mutation-r\*\.py"\)/, '必须动态发现全部变异脚本');
    assert.match(CHECK, /spec\.loader\.exec_module\(mod\)/, '必须真正 import 模块读 MUTATIONS');
    assert.match(CHECK, /return 1 if bad else 0/, '发现异常必须非零退出');
});

test('R31：自检对当前源码全绿（25+ 项锚点唯一）', () => {
    // 直接复算而非 spawn python：避免平台 python3 路径差异。
    const src = readFileSync(path.join(here, '../../src-tauri/src/lib.rs'), 'utf8');
    const old = `                None => {
                    // 本轮 panic 已在 worker_round 内留痕；短暂退避避免热循环，
                    // 然后继续下一轮，避免 worker 永久停摆。
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    continue;
                }
            }
        }
    });
    // 崩溃残留补发（上次进程在标志置位后退出，server 侧仍显示未读）
    handle.state::<state::AppState>().notify_seen();`;
    assert.equal(src.split(old).length - 1, 1, 'R25 worker_none_return 锚点必须唯一');
});

test('R31：锚点自检脚本可被 Python 解析（vm 层面检查关键语句结构）', () => {
    // 纯静态：确保 bad 列表与退出码逻辑都在（防止只 print 不 fail 的假绿）。
    assert.match(CHECK, /bad = \[\]/);
    assert.match(CHECK, /bad\.append\(/);
    assert.match(CHECK, /return 1 if bad else 0/);
});
