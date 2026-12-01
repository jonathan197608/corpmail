// C15：列表定向刷新的行为测试。
//
// 旧实现三处缺口：URL 直接取 location.search（忽略搜索框里未提交的词）、
// 只换 #mail-list 却不重建行勾选（「已选 N 封」但行全空，批量删除作用于
// 看不见的行）、.then() 没有 .catch()（刷新失败静默）。这里把 app.js 的
// C15 core 原样放进 Node vm，用假 DOM / 假 htmx 驱动真实分支。
//
// 运行：node --test e2e/unit/list-refresh.test.mjs（e2e/run.sh 0/6 步自动跑）
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const APP_JS = readFileSync(path.join(here, '../../ui-dist/app.js'), 'utf8');
const START = '// --- C15 list refresh core START ---';
const END = '// --- C15 list refresh core END ---';

function harness({ search = '?folder=inbox&q=old', typed = '新词', ajax } = {}) {
    const calls = { urls: [], events: [], toasts: [] };
    const listeners = {};
    const els = {
        'list-area': {},
        'ba-q': { value: 'old' },
        'ba-total': { value: '3' },
        'mail-list': { dataset: { total: '7' } },
    };
    const ctx = vm.createContext({
        URLSearchParams,
        location: { search },
        document: {
            getElementById: (id) => els[id] || null,
            querySelector: (sel) =>
                sel === 'form.search input[name="q"]' ? { value: typed } : null,
            body: {
                dispatchEvent: (e) => calls.events.push(e.type),
                addEventListener: (type, fn) => {
                    (listeners[type] ||= []).push(fn);
                },
            },
        },
        CustomEvent: class {
            constructor(type) { this.type = type; }
        },
        htmx: {
            ajax: (method, url, context) => {
                calls.urls.push({ method, url, context });
                return ajax ? ajax(calls.urls.length) : Promise.resolve();
            },
        },
        mbxToast: (text, cls, stayMs) => calls.toasts.push({ text, cls, stayMs }),
    });
    const start = APP_JS.indexOf(START);
    const end = APP_JS.indexOf(END);
    assert.ok(start >= 0 && end > start, 'app.js 必须带 C15 core 锚点');
    vm.runInContext(APP_JS.slice(start, end), ctx);
    return { ctx, calls, els, listeners };
}

test('刷新 URL 带未提交搜索词，清空时删掉过期 q，其余参数保留', () => {
    const h = harness();
    assert.equal(
        h.ctx.mbxRefreshQuery('?folder=inbox&q=old', '新词'),
        '?folder=inbox&q=%E6%96%B0%E8%AF%8D',
    );
    assert.equal(h.ctx.mbxRefreshQuery('?folder=inbox&q=old', ''), '?folder=inbox');
    assert.equal(h.ctx.mbxRefreshQuery('', ''), '');
    assert.equal(
        h.ctx.mbxRefreshQuery('?per=20&sort=date_asc', 'x'),
        '?per=20&sort=date_asc&q=x',
        'folder/per/sort 等筛选上下文不得丢',
    );
});

test('勾选重建：ids 只保留仍在本页的行，all 模式按 exclude 反选', () => {
    const h = harness();
    assert.equal(
        Array.from(h.ctx.mbxSelectionPlan({ mode: 'ids', ids: [1, 3] }, [1, 2, 3, 4])).join(','),
        'true,false,true,false',
        '新出现的行（2/4）不得被自动选中',
    );
    assert.equal(
        Array.from(h.ctx.mbxSelectionPlan({ mode: 'all', exclude: [2] }, [1, 2, 3])).join(','),
        'true,false,true',
    );
});

test('刷新带当前搜索词、同步批量上下文、更新总数并派发重建事件', async () => {
    const h = harness();
    await h.ctx.mbxRefreshList();
    assert.equal(h.calls.urls.length, 1);
    assert.equal(h.calls.urls[0].method, 'GET');
    assert.equal(
        h.calls.urls[0].url,
        '/list/rows?folder=inbox&q=%E6%96%B0%E8%AF%8D',
        '不得沿用 location.search 里的旧 q',
    );
    assert.equal(h.els['ba-q'].value, '新词', '批量栏 q 必须与显示的行一致');
    assert.equal(h.els['ba-total'].value, '7', '总数应跟随行片段 data-total');
    assert.ok(
        h.calls.events.includes('mbx:listRowsRefreshed'),
        '必须通知批量状态机按 stateBox 重建勾选',
    );
    assert.equal(h.calls.toasts.length, 0);
});

test('刷新失败落 toast，不再静默', async () => {
    const h = harness({ ajax: () => Promise.reject(new Error('network')) });
    await h.ctx.mbxRefreshList();
    assert.equal(h.calls.toasts.length, 1);
    assert.match(h.calls.toasts[0].text, /刷新失败/);
    assert.equal(h.calls.toasts[0].cls, 'err');
    assert.equal(h.calls.events.length, 0, '失败时不得派发重建事件');
});

test('R30：过期刷新失败不得弹 toast 覆盖更新的成功结果', async () => {
    const h = harness({
        ajax: (n) => (n === 1 ? Promise.reject(new Error('stale')) : Promise.resolve()),
    });
    const stale = h.ctx.mbxRefreshList();
    const fresh = h.ctx.mbxRefreshList();
    await fresh;
    await stale;
    assert.equal(h.calls.toasts.length, 0, '旧代次失败的 toast 必须被丢弃');
    assert.equal(h.calls.events.length, 1, '成功那次仍须派发一次重建事件');
});

test('不在列表页时不发请求', () => {
    const h = harness();
    h.els['list-area'] = null;
    h.ctx.mbxRefreshList();
    assert.equal(h.calls.urls.length, 0);
});

test('A11：mbxRefreshSide 的 htmx.ajax reject 有 toast 兜底（无 unhandledRejection）', async () => {
    // R31：侧栏刷新已加独立代次与 beforeSwap 守卫，源码段改从 R31 core 锚点
    // 整体截取（否则 mbxSideSwapGuardBound / MBX_SIDE_SEQ_HEADER 未定义）。
    const sideStart = APP_JS.indexOf('// --- R31 side refresh core START ---');
    const sideEnd = APP_JS.indexOf('// --- R31 side refresh core END ---');
    assert.ok(sideStart > 0 && sideEnd > sideStart, 'app.js 必须有 R31 side core 锚点');
    const src = APP_JS.slice(sideStart, sideEnd);
    assert.match(src, /\.catch/, 'A11：mbxRefreshSide 必须带 .catch 兜底');

    let toastMsg = null;
    let rejectionUnhandled = false;
    const ctx = vm.createContext({
        document: {
            querySelector: (sel) =>
                sel === 'aside.side .folder.on'
                    ? { getAttribute: () => '/list?folder=sent' }
                    : sel === 'aside.side'
                      ? { getAttribute: () => null } // R32：无 data-folder，回退 href 猜测
                      : null,
            body: { addEventListener: () => {} },
        },
        htmx: {
            ajax: () => Promise.reject(new Error('协议层失败')),
        },
        mbxToast: (m) => { toastMsg = m; },
    });
    // R9：只移除本用例新增的监听器——removeAllListeners 会误删 node:test 自身的
    const onReject = () => { rejectionUnhandled = true; };
    process.on('unhandledRejection', onReject);
    try {
        vm.runInContext(src + '\nmbxRefreshSide();', ctx);
        // 等微任务队列排空（reject 的 catch 在 Promise 链上）
        await new Promise((r) => setTimeout(r, 20));
        assert.ok(!rejectionUnhandled, '不得产生 unhandledRejection');
        assert.ok(toastMsg && toastMsg.includes('侧栏刷新失败'), `应有 toast（实际 ${toastMsg}）`);
    } finally {
        process.removeListener('unhandledRejection', onReject);
    }
});

test('跨页全选：计数 total-exclude、提交 select_all + exclude_ids（第六轮护栏）', () => {
    const START2 = '// --- B10 batch selection core START ---';
    const END2 = '// --- B10 batch selection core END ---';
    const c = vm.createContext({ URLSearchParams });
    vm.runInContext(APP_JS.slice(APP_JS.indexOf(START2), APP_JS.indexOf(END2)), c);
    const count = vm.runInContext('mbxBatchSelectedCount', c);
    const params = vm.runInContext('mbxBatchSelectionParams', c);

    const all = { mode: 'all', exclude: [3, 7], total: 10, ids: [] };
    assert.equal(count(all), 8, 'all 模式计数 = 总数 - 排除数');
    const p = params(all, new URLSearchParams());
    assert.equal(p.get('select_all'), '1');
    assert.equal(p.get('exclude_ids'), '[3,7]', '排除集合须原样提交');
    assert.equal(p.has('ids'), false, 'all 模式不得同时带 ids');

    // 排除数超过总数时计数钳到 0，不出现负数
    assert.equal(count({ mode: 'all', exclude: [1, 2, 3], total: 2, ids: [] }), 0);

    const ids = { mode: 'ids', ids: [1, 3], exclude: [], total: 10 };
    assert.equal(count(ids), 2, 'ids 模式计数 = 勾选数');
    const p2 = params(ids, new URLSearchParams());
    assert.equal(p2.get('ids'), '[1,3]');
    assert.equal(p2.has('select_all'), false);
});

test('app.js 批量状态机确实调用抽出的纯函数（不是各写一份）', () => {
    // 旧护栏只查两串在文件中的共现：把调用挪进永不被调用的 helper 仍绿。
    // 收窄到真实的 selectedCount / apply 函数体区间。
    const sc = APP_JS.indexOf('function selectedCount()');
    const render = APP_JS.indexOf('function render()', sc);
    assert.ok(sc >= 0 && render > sc, 'selectedCount/render 定义存在');
    assert.match(
        APP_JS.slice(sc, render),
        /return\s+mbxBatchSelectedCount\(stateBox\);/,
        '计数必须来自 B10 core'
    );
    const apply = APP_JS.indexOf('function apply(action, confirmMsg)');
    const submit = APP_JS.indexOf('var submit = function ()', apply);
    assert.ok(apply >= 0 && submit > apply, 'apply/submit 定义存在');
    assert.match(
        APP_JS.slice(apply, submit),
        /mbxBatchSelectionParams\(stateBox, params\);/,
        '提交参数必须来自 B10 core'
    );
});

// R17 P2：批量操作 htmx.ajax 无 .catch —— 传输层失败（onerror/timeout，
// 不到服务端故不触发全局 responseError）时 unhandledRejection + 界面无反应。
test('R17 批量操作 reject 时 catch 回调内确实 toast（行为验证）', async () => {
    const at = APP_JS.indexOf("htmx.ajax('POST', '/emails/batch'");
    assert.ok(at >= 0, '批量提交点存在');
    // 截到 submit 闭包结束，原样执行 htmx.ajax(...).catch(...) 表达式
    const endMark = '\n        };\n        if (confirmMsg)';
    const end = APP_JS.indexOf(endMark, at);
    assert.ok(end > at, 'submit 闭包边界存在');
    const code = APP_JS.slice(at, end);
    const toasts = [];
    const ctx = vm.createContext({
        htmx: { ajax: () => Promise.reject(new Error('network down')) },
        params: { entries: () => [] },
        mbxToast: (msg, kind) => toasts.push([msg, kind]),
    });
    vm.runInContext(code, ctx);
    await new Promise((resolve) => setImmediate(resolve));
    assert.ok(
        toasts.some(([msg, kind]) => String(msg).includes('失败') && kind === 'err'),
        `传输层 reject 必须 toast 失败文案：${JSON.stringify(toasts)}`
    );
});

test('R24：过期刷新的响应不得更新 total 或派发勾选重建事件', async () => {
    // 两次刷新并发：第一次慢、第二次快。第二次先到并更新 DOM；第一次后到时
    // 代次已变，必须作废——否则列表显示第二次的筛选，total/勾选却按第一次重建。
    const resolvers = [];
    const h = harness({
        ajax: () => new Promise((res) => resolvers.push(res)),
    });
    h.ctx.mbxRefreshList(); // #1
    h.ctx.mbxRefreshList(); // #2
    assert.equal(resolvers.length, 2, '两次刷新都发出请求');
    // #2（新）先返回：更新 DOM
    h.els['mail-list'].dataset.total = '9';
    resolvers[1]();
    await Promise.resolve();
    assert.equal(h.els['ba-total'].value, '9', '新响应须更新 total');
    let rebuilds = h.calls.events.filter((e) => e === 'mbx:listRowsRefreshed').length;
    assert.equal(rebuilds, 1, '新响应须派发一次勾选重建');
    // #1（旧）后返回：不得再改 DOM/派发事件
    h.els['mail-list'].dataset.total = '3';
    resolvers[0]();
    await Promise.resolve();
    assert.equal(h.els['ba-total'].value, '9', '过期响应不得覆盖 total');
    rebuilds = h.calls.events.filter((e) => e === 'mbx:listRowsRefreshed').length;
    assert.equal(rebuilds, 1, '过期响应不得再派发勾选重建');
});

test('R24 独立复审：过期响应在 htmx beforeSwap 阶段就被禁止换入', () => {
    // 仅在 .then() 里判代次太晚：htmx 先 swap DOM，再 resolve Promise。
    // 必须在 beforeSwap 把 shouldSwap 置 false，连同 OOB 计数一起丢弃。
    const h = harness();
    h.ctx.mbxRefreshList(); // seq 1
    h.ctx.mbxRefreshList(); // seq 2
    assert.equal(h.calls.urls[0].context.headers['X-CorpMail-Refresh-Seq'], '1');
    assert.equal(h.calls.urls[1].context.headers['X-CorpMail-Refresh-Seq'], '2');
    const hooks = h.listeners['htmx:beforeSwap'];
    assert.ok(hooks && hooks.length === 1, '只绑一次 beforeSwap 守卫');
    const stale = {
        shouldSwap: true,
        requestConfig: { headers: { 'X-CorpMail-Refresh-Seq': '1' } },
    };
    hooks[0]({ detail: stale });
    assert.equal(stale.shouldSwap, false, '代次不符必须阻止 swap');
    const fresh = {
        shouldSwap: true,
        requestConfig: { headers: { 'x-corpmail-refresh-seq': '2' } },
    };
    hooks[0]({ detail: fresh });
    assert.equal(fresh.shouldSwap, true, '最新响应必须放行');
});
