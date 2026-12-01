// R31 P2：侧栏刷新（mbxRefreshSide）此前无代次守卫。两次并发刷新响应交错时，
// 旧快照的迟到 outerHTML 会覆盖新计数。本测试把 app.js 的 R31 side core 放进
// vm，验证：①请求带独立序号头；②beforeSwap 丢弃过期响应；③过期失败不弹 toast；
// ④代次与列表刷新完全独立（侧栏递增不得误伤在途列表）。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const APP_JS = readFileSync(path.join(here, '../../ui-dist/app.js'), 'utf8');
const START = '// --- R31 side refresh core START ---';
const END = '// --- R31 side refresh core END ---';

function harness({ ajax, dataFolder = null } = {}) {
    const calls = { urls: [], toasts: [] };
    const listeners = {};
    const side = { getAttribute: (name) => (name === 'data-folder' ? dataFolder : null) };
    const ctx = vm.createContext({
        document: {
            querySelector: (sel) =>
                sel === 'aside.side .folder.on'
                    ? { getAttribute: () => '/?folder=sent' }
                    : sel === 'aside.side' ? side : null,
            body: {
                addEventListener: (type, fn) => {
                    (listeners[type] ||= []).push(fn);
                },
            },
        },
        htmx: {
            ajax: (method, url, opts) => {
                calls.urls.push({ method, url, opts });
                return ajax ? ajax(calls.urls.length) : Promise.resolve();
            },
        },
        mbxToast: (text, cls, stayMs) => calls.toasts.push({ text, cls, stayMs }),
    });
    const start = APP_JS.indexOf(START);
    const end = APP_JS.indexOf(END);
    assert.ok(start >= 0 && end > start, 'app.js 必须带 R31 side refresh core 锚点');
    vm.runInContext(APP_JS.slice(start, end), ctx);
    return { ctx, calls, listeners, side };
}

test('R31：侧栏刷新带独立序号头，folder 取当前高亮', () => {
    const h = harness();
    h.ctx.mbxRefreshSide();
    h.ctx.mbxRefreshSide();
    assert.equal(h.calls.urls.length, 2);
    assert.equal(h.calls.urls[0].url, '/side/frame?folder=sent');
    assert.equal(h.calls.urls[0].opts.headers['X-CorpMail-Side-Seq'], '1');
    assert.equal(h.calls.urls[1].opts.headers['X-CorpMail-Side-Seq'], '2');
});

test('R31：beforeSwap 阶段丢弃过期侧栏响应，放行最新', () => {
    const h = harness();
    h.ctx.mbxRefreshSide(); // seq 1
    h.ctx.mbxRefreshSide(); // seq 2
    const hooks = h.listeners['htmx:beforeSwap'];
    assert.ok(hooks && hooks.length === 1, '只绑一次侧栏 beforeSwap 守卫');
    const stale = {
        shouldSwap: true,
        requestConfig: { headers: { 'X-CorpMail-Side-Seq': '1' } },
    };
    hooks[0]({ detail: stale });
    assert.equal(stale.shouldSwap, false, '旧快照的迟到响应必须被禁止换入');
    // 列表刷新的头不得被侧栏守卫误判
    const listHeader = {
        shouldSwap: true,
        requestConfig: { headers: { 'X-CorpMail-Refresh-Seq': '999' } },
    };
    hooks[0]({ detail: listHeader });
    assert.equal(listHeader.shouldSwap, true, '侧栏守卫不得误伤列表刷新响应');
    const fresh = {
        shouldSwap: true,
        requestConfig: { headers: { 'x-corpmail-side-seq': '2' } },
    };
    hooks[0]({ detail: fresh });
    assert.equal(fresh.shouldSwap, true, '最新侧栏响应必须放行');
});

test('R31：过期侧栏刷新的失败不再弹 toast', async () => {
    const rejecters = [];
    const h = harness({ ajax: () => new Promise((_res, rej) => rejecters.push(rej)) });
    h.ctx.mbxRefreshSide(); // seq 1
    h.ctx.mbxRefreshSide(); // seq 2
    assert.equal(rejecters.length, 2, '两次请求各挂一个 Promise');
    rejecters[1](new Error('late'));
    await Promise.resolve(); await Promise.resolve(); await Promise.resolve();
    assert.equal(h.calls.toasts.length, 1, '最新请求的失败须提示');
    rejecters[0](new Error('stale'));
    await Promise.resolve(); await Promise.resolve(); await Promise.resolve();
    assert.equal(h.calls.toasts.length, 1, '过期请求的失败不得覆盖正确提示');
});

test('R32：data-folder 优先于 href 猜测（设置/联系人页不丢高亮）', () => {
    for (const folder of ['settings', 'contacts', 'compose']) {
        const h = harness({ dataFolder: folder });
        h.ctx.mbxRefreshSide();
        assert.equal(h.calls.urls[0].url, `/side/frame?folder=${folder}`,
            `${folder} 页须按 data-folder 刷新，不得回落 inbox`);
    }
    // 无 data-folder 时仍用 href 正则回退
    const fallback = harness();
    fallback.ctx.mbxRefreshSide();
    assert.equal(fallback.calls.urls[0].url, '/side/frame?folder=sent', '无 data-folder 才用 href 回退');
});

test('R31：侧栏代次与列表代次互不影响', () => {
    const h = harness();
    h.ctx.mbxRefreshSide();
    h.ctx.mbxRefreshSide();
    assert.equal(h.ctx.mbxSideRefreshSeq, 2, '侧栏独立递增');
    assert.equal(typeof h.ctx.mbxRefreshSeq, 'undefined',
        'side core 不得引用列表代次（core 片段隔离）');
});
