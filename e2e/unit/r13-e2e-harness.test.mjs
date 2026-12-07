// 第十三轮 E2E 护栏：fail-open 修复（mock 进程泄漏、恒真 wait、stale DOM）
// 用静态结构断言钉死——这些是 wdio 配置/spec 层，无法用 vm 桩执行。
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, '..', '..');
const read = (p) => readFileSync(join(root, p), 'utf8');
// R44 收敛：源码归一化收敛为两个单一职责函数，取代 R42/R43 逐处打补丁。
// stripComments —— 形态断言用：先给字面量打掩码（保住字符串里的 `https://`
// 不被误当注释起点），再剥块注释与行尾 //，最后还原字面量原文，这样
// `.fs-err` / `.mail-row` 等选择器参数仍可做形态断言。
// normalizeSource —— 真实调用计数用：在 stripComments 基础上再剥字面量，
// 堵「必需形态塞进死字符串 + 恒真等待」伪造。两处护栏统一调用，不再各自
// 内联剥注释（R42 :210/:251 与 R43 stripLiterals 三份逻辑分叉）。
const LITERAL = /'(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*"|`(?:\\.|[^`\\])*`/g;
const stripComments = (s) => {
    const literals = [];
    const masked = s.replace(LITERAL, (m) => {
        literals.push(m);
        return `\u0000${literals.length - 1}\u0000`;
    });
    const cleaned = masked
      .replace(/\/\*[\s\S]*?\*\//g, '')
      .replace(/\/\/[^\n]*/g, '');
    return cleaned.replace(/\u0000(\d+)\u0000/g, (_, i) => literals[Number(i)]);
};
const normalizeSource = (s) => stripComments(s).replace(LITERAL, "''");

// 纯函数单测：三种伪造通道（行尾注释 / 块注释 / 死字符串）都不得留下伪调用，
// 且真实调用与字面参数必须保留。删任一剥离步骤都须变红。
test('R44 源码归一化：注释与字面量伪造均不得留下伪调用', () => {
    const cases = [
        ['行尾注释', "const ok = true; // $$('.mail-row') subjectOf(x) length === 1\nreturn ok > 0;", true],
        ['块注释', "const ok = true; /* $$('.mail-row') subjectOf(x) */\nreturn ok > 0;", true],
        ['死字符串', 'const ok = "$$(\'.mail-row\') subjectOf(x)";\nreturn ok.length > 0;', false],
    ];
    for (const [label, src, keepLiteralFree] of cases) {
        const comments = stripComments(src);
        const calls = normalizeSource(src);
        assert.match(comments, /const ok =/, `${label}: 注释前的真实代码必须保留`);
        if (keepLiteralFree) {
            assert.doesNotMatch(comments, /\$\$\(/, `${label}: 形态断言文本不得含伪调用`);
            assert.doesNotMatch(comments, /subjectOf\(/, `${label}: 形态断言文本不得含伪调用`);
            assert.doesNotMatch(comments, /length === 1/, `${label}: 伪条件必须被剥掉`);
        }
        assert.doesNotMatch(calls, /\$\$\(/, `${label}: 真实调用文本不得含伪调用`);
        assert.doesNotMatch(calls, /subjectOf\(/, `${label}: 真实调用文本不得含伪调用`);
    }
    // 形态断言仍保留真实调用与字面参数（不能靠全剥字面量蒙混）
    const real = "const rows = $$('.mail-row'); subjectOf(rows[0]);";
    assert.match(stripComments(real), /\$\$\('\.mail-row'\)/, '真实调用及字面参数须保留');
    assert.match(normalizeSource(real), /\$\$\(/, '归一化后真实调用仍存在');
});

test('onComplete 必须 await mock 清理，不能动态 import().then() 后同步返回', () => {
    const src = read('e2e/wdio.conf.mjs');
    const at = src.indexOf('onComplete:');
    assert.ok(at >= 0, 'onComplete 钩子存在');
    const body = src.slice(at, src.indexOf('\n  },', at));
    // 先剥注释行：旧护栏只认字符序列，注释掉真实代码仍能绿。
    const code = body.split('\n').filter((l) => !l.trimStart().startsWith('//')).join('\n');
    assert.match(code, /async function/, '钩子须 async，wdio 才会等 Promise');
    assert.match(
      code,
      /const \{ stopMock \} = await import\('\.\/support\/mock\.mjs'\)[ \t]*\r?\n[ \t]*stopMock\(\);?/,
      '须 await 动态导入后紧跟 stopMock();（wdio 才会等待清理落地）',
    );
    assert.doesNotMatch(code, /\.then\s*\(/, '不得用 .then() 回调形态（无论回调怎么写，同步返回都不会被等待）');
});

test('B9 侧栏未读角标断言不得含「0 封新」恒真兜底', () => {
    const src = read('e2e/specs/04-list.spec.mjs');
    const at = src.indexOf("await shot('侧栏-未读角标')");
    assert.ok(at >= 0, 'B9 用例存在');
    const before = src.slice(Math.max(0, at - 700), at);
    assert.doesNotMatch(before, /includes\('0 封新'\)/, '与角标无关的兜底会让 wait 恒真');
    assert.match(before, /\.side \.unread-chip/, '须等角标本身');
    assert.match(before, /toBeGreaterThan\(0\)/, '须断言数值 > 0，不能只等元素存在');
});

test('T2 六 pane 几何循环须有 stale-DOM 守卫（旧 pane 首帧）', () => {
    const src = read('e2e/specs/03-settings.spec.mjs');
    const loop = src.indexOf("for (const tab of ['send', 'receive', 'sync', 'storage', 'templates', 'about'])");
    assert.ok(loop >= 0, 'T2 六 tab 循环存在');
    const body = src.slice(loop, src.indexOf('widths.push', loop));
    assert.match(body, /\.settings-tabs \.stab\.on/, '须等目标 tab 高亮，证明新 DOM 已挂载');
    assert.match(body, /tabLabels\[tab\]/, '须按 tab 断对应文案，不能只断元素存在');
});

test('R30 06 spec 每处 waitBoot 后须有目标页特征守卫', () => {
    // waitBoot() 只是「#boot 不存在」的负向断言，ui:// 导航首帧可能仍是旧 DOM。
    const lines = read('e2e/specs/06-contacts-templates.spec.mjs').split('\n');
    const spots = lines
        .map((line, i) => (line.includes('await waitBoot()') ? i : -1))
        .filter((i) => i >= 0);
    // R31：旧阈值 >=8 而实际 14 处，删 6 处守卫仍全绿；改精确计数。
    assert.equal(spots.length, 14, '06 spec 的 waitBoot 守卫点数量必须精确（防批量删除假绿）');
    for (const i of spots) {
        const after = lines.slice(i + 1, i + 4).join('\n');
        assert.match(
            after,
            /waitText|waitPaneVisible|waitRows/,
            `第 ${i + 1} 行 waitBoot 后 3 行内必须有目标页守卫（实际：${after.trim()}）`,
        );
    }
});

test('R31 README 与 build-windows.sh 的 windows clippy 参数集合须一致', () => {
    const flags = (line) =>
        ['--all-targets', '--offline', '--target', 'x86_64-pc-windows-gnu', '-D warnings']
            .filter((f) => line.includes(f));
    const readme = read('README.md')
        .split('\n')
        .find((l) => l.includes('x86_64-pc-windows-gnu') && l.includes('clippy'));
    const script = read('scripts/build-windows.sh')
        .split('\n')
        .find((l) => l.trimStart().startsWith('cargo clippy') && l.includes('windows-gnu'));
    assert.ok(readme, 'README 须有 windows clippy 门禁行');
    assert.ok(script, 'build-windows.sh 须有 windows clippy 门禁行');
    assert.deepEqual(flags(script), flags(readme),
        '脚本与 README 的 clippy 参数集合必须一致（含 --offline）');
});

test('R31 95-migration 与 phase2/08 的 goto 后必须有目标页特征守卫', () => {
    // waitBoot() 只断 #boot 不存在；ui:// 首帧可能是旧 DOM。这两处读 DOM
    // 的断言主体是负向/空集（move?null、opts=[]），错页时恒真/假红。
    const cases = [
        ['e2e/specs/95-migration.spec.mjs', "await goto('/settings/storage')", "waitText('#settings-pane'", 1],
        // 冻结期 /compose 走 migration_compose.html，h1 是「撰写邮件」
        ['e2e/specs/95-migration.spec.mjs', "await goto('/compose')", "waitText('h1', '撰写邮件')", 1],
        ['e2e/specs/phase2/08-reuse-adopt.spec.mjs', "await goto('/compose')", "waitText('h1', '撰写新邮件')", 1],
    ];
    for (const [file, gotoLine, guard, expected] of cases) {
        const lines = read(file).split('\n');
        const spots = lines
            .map((line, i) => (line.trim() === gotoLine ? i : -1))
            .filter((i) => i >= 0);
        assert.equal(spots.length, expected, `${file} 的 ${gotoLine} 应恰好 ${expected} 处`);
        for (const i of spots) {
            const after = lines.slice(i + 1, i + 5).join('\n');
            assert.ok(
                after.includes(guard),
                `${file}:${i + 1} 的 goto 后 4 行内必须出现 ${guard}（实际：${after.trim()}）`,
            );
        }
    }
});

test('R32 README 门禁须含变异锚点自检命令', () => {
    const readme = read('README.md');
    const gate = readme.slice(readme.indexOf('### 本地门禁'), readme.indexOf('E2E 三个阶段'));
    assert.match(gate, /python3 e2e\/check-mutation-anchors\.py/,
        '本地门禁代码块须先跑锚点唯一性自检');
    assert.match(gate, /exit 1=锚点漂移/, '须注明 exit 1 的含义，避免把锚点错误当 KILL');
});

test('R32 CHANGELOG 首个版本块不得早于素材定稿日期冒充已首发', () => {
    const changelog = read('CHANGELOG.md');
    const first = changelog.match(/## \[([^\]]+)\] - (\S+)/);
    assert.ok(first, 'CHANGELOG 须有版本块');
    assert.notEqual(first[2], '2026-11-25', '首个版本块日期不得早于核心修复，写成 11-25 属冒充首发');
});

test('R32 E2b 须等服务端「已保存」并二次从服务端读，不得只等本地输入值', () => {
    const src = read('e2e/specs/03-settings.spec.mjs');
    const at = src.indexOf("it('E2b 同步间隔保存回显");
    assert.ok(at >= 0, 'E2b 用例存在');
    const body = src.slice(at, src.indexOf("\n  })", at));
    assert.match(body, /waitText\('#settings-pane \.test-result\.ok', '已保存'/,
        '须等服务端保存标记，证明 POST+swap 发生');
    assert.match(body, /goto\('\/settings\/sync'\)[\s\S]*waitPaneVisible\(\)/,
        '须二次 goto 并等 pane 挂载后从服务端读值');
    assert.doesNotMatch(body, /waitUntil\(\s*async \(\) => \(await \$\('input\[name="sync_interval_min"\]'\)\.getValue\(\)\) === '5'/,
        '不得再用 setValue 后等同一 getValue 的恒真断言');
});

test('R32 收信页模板 .sfield 字段数须精确为 4（防护栏阈值过松）', () => {
    const src = read('src-tauri/src/templates/settings_pane_receive.html');
    const count = (src.match(/class="sfield"/g) || []).length;
    assert.equal(count, 4, '收信页须恰好 4 个 .sfield 字段（R32 起精确计数）');
});

test('R37 waitSort 必须同时校验排序值与首行特征，防止同值导航读旧 DOM', () => {
    const src = read('e2e/specs/04-list.spec.mjs');
    const start = src.indexOf('async function waitSort');
    assert.ok(start >= 0, 'waitSort 必须存在');
    const fn = src.slice(start, src.indexOf('/** 列表顶栏', start));
    assert.match(fn, /select\[name="sort"\]/, '须校验排序值');
    assert.match(fn, /\.mail-row \.mr-subject/, '须校验首行主题');
    assert.match(fn, /firstSubject/, '首行特征必须由调用方传入');
    const b7 = src.slice(src.indexOf("it('B7"), src.indexOf("it('B8"));
    assert.match(b7, /waitSort\('date_asc', '欢迎使用'\)/);
    assert.match(b7, /waitSort\('subject_asc', '会议纪要'\)/);
});

test('R23 T2 第二组几何循环与 templates 块也须有 stale-DOM 守卫', () => {
    const src = read('e2e/specs/03-settings.spec.mjs');
    // 第二组 receive/sync 循环
    const loop = src.indexOf("for (const tab of ['receive', 'sync'])");
    assert.ok(loop >= 0, '第二组几何循环存在');
    const body = src.slice(loop, src.indexOf('paneMetrics[tab]', loop));
    assert.match(body, /\.settings-tabs \.stab\.on/, '第二组须等目标 tab 高亮');
    assert.match(body, /tabLabels\[tab\]/, '第二组须按 tab 断文案');
    // templates 块
    const tpl = src.indexOf("await goto('/settings/templates')");
    assert.ok(tpl >= 0, 'templates 块存在');
    const tplBody = src.slice(tpl, src.indexOf('const tpl =', tpl));
    assert.match(tplBody, /\.settings-tabs \.stab\.on/, 'templates 块须等 tab 高亮');
    assert.match(tplBody, /tabLabels\.templates/, 'templates 块须断 templates 文案');
});

test('R38 收件状态条空闲阶段节点必须先等挂载再断言，避免 outerHTML 换入假红', () => {
    const src = read('e2e/specs/03-settings.spec.mjs');
    const mark = "it('收取新邮件：状态条完成";
    const start = src.indexOf(mark);
    assert.ok(start >= 0, '收件状态条用例必须存在');
    const block = src.slice(start, src.indexOf("await shot('收件状态条-回到空闲')", start));
    const assertAt = block.indexOf('expect(idle.hasErr || idle.hasNew || idle.hasDim)');
    assert.ok(assertAt >= 0, '阶段形态正向断言必须存在');
    const idleAt = block.indexOf('const idle = await browser.execute');
    assert.ok(idleAt >= 0, 'idle 取样必须存在');
    const before = block.slice(0, assertAt);
    // R44：统一走 stripComments（R39/R40/R41 三处内联剥离已收敛），
    // 注释里伪造 waitUntil/fs-* 不得满足护栏；字面量不参与 DOM 查询匹配，
    // 故下面要求带接收者 el?.querySelector 形态并由 normalizeSource 计数。
    const code = stripComments(before);
    // 用例里有两个 waitUntil：先等 running=false，再等 fs-* 节点挂载。
    // 必须检查**最后那个**（紧邻 idle 断言），否则第一个的 running=false
    // 会让「覆盖三种形态」误判。从 after 反向找 waitUntil。
    const waits = [...code.matchAll(/waitUntil\(\s*async \(\) => browser\.execute/g)];
    assert.ok(waits.length > 0, '断言前必须 waitUntil 等 fs-* 节点挂载，不能读首帧旧 DOM');
    const waitAt = waits[waits.length - 1].index;
    assert.ok(code.indexOf('const idle = await browser.execute') > waitAt, 'idle 取样必须在 fs-* 等待之后，不能读首帧旧 DOM');
    // 只看 waitUntil 的 callback 体（到 timeoutMsg 之前）；timeoutMsg 字符串
    // 本身就含 fs-err/fs-new/fs-dim，不能拿来满足「等待条件覆盖三种形态」。
    const tmAt = code.indexOf('timeoutMsg', waitAt);
    const callback = code.slice(waitAt, tmAt >= 0 ? tmAt : code.length);
    assert.match(callback, /fs-err.*fs-new.*fs-dim/s, 'waitUntil 等待条件必须覆盖三种空闲阶段形态，不能只靠 timeoutMsg 文案');
    for (const kind of ['err', 'new', 'dim']) {
      assert.match(
        callback,
        new RegExp("el\\?\\.querySelector\\(\\s*['\"]\\.fs-" + kind + "['\"]\\s*\\)"),
        `等待条件必须真正查询 .fs-${kind} 节点，不能留死字符串`,
      );
    }
    assert.doesNotMatch(callback, /return\s+true\s*[,;]?/, '等待条件不得恒真');
    assert.doesNotMatch(callback, /dataset\.running\s*===\s*['"]false['"]/, '不得用 running=false 的 no-op 等待替代 fs-* 节点挂载');
    // R42 P3：字面量里的 `el?.querySelector('.fs-*')` 不是真实调用。剥掉
    // 字符串/模板字面量后必须仍有 3 次真实 querySelector 调用，否则可把
    // 全部形态塞进一个字符串 + `return probe.length > 0` 伪造通过。
    const calls = normalizeSource(callback);
    assert.equal(
        (calls.match(/querySelector\(/g) || []).length >= 3,
        true,
        '等待条件必须有 3 次真实 querySelector 调用，不能把形态塞进字符串字面量',
    );
});

test('R40/R41 B12 发件人检索须在断言前等筛选结果本身出现，不能读 ui:// 首帧旧 DOM', () => {
    const src = read('e2e/specs/04-list.spec.mjs');
    const start = src.indexOf("it('B12 高级检索·发件人");
    assert.ok(start >= 0, 'B12 用例存在');
    const end = src.indexOf("it('B13", start);
    const body = src.slice(start, end > 0 ? end : src.length);
    const code = stripComments(body);
    const waitAt = code.indexOf('waitUntil(');
    assert.ok(waitAt >= 0, 'B12 须等筛选结果挂载，不能只靠 waitBoot 负向断言');
    const assertAt = code.indexOf('expect(rows.length)');
    assert.ok(assertAt > waitAt, '筛选结果等待必须在行数断言之前');
    const waitBody = code.slice(waitAt, assertAt);
    assert.match(waitBody, /\$\$\('\.mail-row'\)/, '等待 callback 须真正查询 .mail-row');
    assert.match(waitBody, /subjectOf\(/, '等待 callback 须检查目标主题');
    assert.match(waitBody, /length === 1/, 'B12 须等筛选后的行数');
    assert.match(waitBody, /欢迎使用/, 'B12 须等目标邮件主题，避免读到上一页 3 行旧 DOM');
    // R42 P3：把 `$$('.mail-row')`/`subjectOf`/`length === 1` 全塞进字符串
    // 再 `return hint.length > 0` 也能过上面的正则。剥掉字面量后必须仍有
    // 真实的 $$ 与 subjectOf 调用。
    const calls = normalizeSource(waitBody);
    assert.match(calls, /\$\$\(\s*['"][^'"]*['"]\s*\)/, 'B12 等待须有真实 $$ 调用，不能塞进字符串');
    assert.match(calls, /subjectOf\(\s*[^)]+\)/, 'B12 等待须有真实 subjectOf 调用，不能塞进字符串');
});

test('R40/R41 大图提前落地判据不得绑 draft_id，补发须继承已落地标记', () => {
    // R41 P2：硬约束文档在 .gitignore 内，护栏改指向已跟踪的 app.js，
    // 避免干净 clone 里锚点自检假红、护栏静默跳过。
    const src = read('ui-dist/app.js');
    const start = src.indexOf('function mbxAutosaveRequest(');
    const end = src.indexOf('// --- A10 migration draft flush core END ---', start);
    assert.ok(start >= 0 && end > start, 'autosave core 存在');
    const body = src.slice(start, end);
    assert.match(
      body,
      /if \(ok && typeof mbxLandInlinePreparation === 'function'\)/,
      '提前落地须以写成功为判据，不能绑 draft_id',
    );
    assert.doesNotMatch(
      body,
      /draft_id\s*>\s*0\s*&&\s*typeof mbxLandInlinePreparation/,
      '异常成功响应（无草稿 ID）也必须提前落地',
    );
    assert.match(body, /MBX_AUTOSAVE_NEXT_INLINE_LANDED/, '补发须继承已落地标记，避免 afterRequest 清提示');
});
