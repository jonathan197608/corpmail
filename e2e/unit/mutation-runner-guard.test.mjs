// R36：变异脚本曾把「编译失败 exit 101」当 KILL——R29 的
// navigate_prod_removed 用 &format! 传给收 Url 值的 navigate，根本没跑到测试。
// 本测试静态钉死所有变异脚本都有编译失败拒绝守卫，并钉死 R29 变异构造 Url。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const E2E = path.join(here, '..');

test('所有变异脚本都拒绝把编译失败算作 KILL', () => {
    const scripts = readdirSync(E2E).filter((n) => /^mutation-r\d+\.py$/.test(n));
    assert.ok(scripts.length >= 11, `应覆盖已落库变异脚本，实际 ${scripts.length}`);
    for (const name of scripts) {
        const src = readFileSync(path.join(E2E, name), 'utf8');
        assert.match(
            src,
            /if killed and any\(marker in result\.stderr for marker in \(/,
            `${name} 必须在 killed 分支检查 result.stderr，不能只看 stdout`,
        );
        assert.match(src, /"could not compile"/, `${name} 缺少编译错误识别`);
        assert.match(
            src,
            /"failed to run custom build command"/,
            `${name} 缺少 build-script 失败识别`,
        );
        assert.match(src, /"linking with"/, `${name} 缺少链接失败识别`);
        assert.match(src, /INVALID（编译失败不算 KILL）/, `${name} 缺少 INVALID 出口`);
        assert.match(src, /return 2/, `${name} 的 INVALID 必须以 2 退出`);
    }
});

test('R29 navigate_prod_removed 变异先解析成 tauri::Url，不用 &format!', () => {
    const src = readFileSync(path.join(E2E, 'mutation-r29.py'), 'utf8');
    assert.match(
        src,
        /let boot_url: tauri::Url = format!\("\{APP_URL\}__boot"\)\.parse\(\)/,
        '变异必须是编译通过的 boot 页回归',
    );
    assert.doesNotMatch(src, /window\.navigate\(&format!/, '&String 不能传给收 Url 值的 navigate');
});
