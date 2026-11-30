// R24 D8：撤销倒计时从服务端 scheduled_at 起算。
// 旧实现恒从渲染时刻起算 8s，慢渲染时后端窗口尚在、按钮却被显示成已失效；
// 新实现用 URL 带的 scheduled_at（epoch 秒）减去当前时间算剩余。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const APP_JS = readFileSync(path.join(here, '../../ui-dist/app.js'), 'utf8');
const START = '// --- P5 undo race core START ---';
const END = '// --- P5 undo race core END ---';

function makeEl() {
    return {
        className: '', textContent: '', innerHTML: '', type: '', disabled: false,
        isConnected: true, parentNode: null, children: [], handlers: {},
        appendChild(c) { this.children.push(c); c.parentNode = this; },
        remove() { this.parentNode = null; this.isConnected = false; },
        addEventListener(t, fn) { this.handlers[t] = fn; },
        click() { if (this.handlers.click) this.handlers.click(); },
    };
}

function core() {
    const c = vm.createContext({});
    vm.runInContext(APP_JS.slice(APP_JS.indexOf(START), APP_JS.indexOf(END)), c);
    return c;
}

function runUndo(env) {
    const c = core();
    const slot = makeEl();
    const doc = { createElement: () => makeEl(), getElementById: (id) => (id === 'toast' ? slot : null) };
    const calls = { intervals: [], timers: [], fetches: [], ajax: [] };
    c.mbxUndoToastCore('42', {
        doc,
        htmx: { ajax: () => {
            calls.ajax.push('undo');
            return env.ajax ? env.ajax() : new Promise(() => {});
        } },
        fetch: (url) => {
            calls.fetches.push(url);
            return env.fetch ? env.fetch(url) : new Promise(() => {});
        },
        setInterval: (fn) => { calls.intervals.push(fn); return 1; },
        clearInterval: () => {},
        setTimeout: (fn) => { calls.timers.push(fn); return 1; },
        now: env.now,
        escapeHtml: (s) => String(s),
        icon: {},
        toast: () => {},
        scheduledAt: env.scheduledAt,
    });
    const toast = slot.children[0];
    return {
        label: toast.children[0],
        undo: toast.children[1],
        tick: calls.intervals[0],
        calls,
    };
}

test('服务端 scheduled_at 让倒计时从服务端时间起算（渲染耗时被计入）', () => {
    const h = runUndo({ now: () => 1_700_000_000_000, scheduledAt: 1_700_000_005 });
    assert.match(h.label.textContent, /5 秒/, '剩余秒数须来自服务端 scheduled_at：' + h.label.textContent);
});

test('慢渲染场景：窗口已流逝 4 秒，剩余只显示 5 秒', () => {
    const h = runUndo({ now: () => 1_700_000_004_000, scheduledAt: 1_700_000_009 });
    assert.match(h.label.textContent, /5 秒/, '须扣除渲染耗时：' + h.label.textContent);
});

test('窗口已完全流逝：立即转发送中，不显示负数或可点撤销按钮', () => {
    const h = runUndo({ now: () => 1_700_000_010_000, scheduledAt: 1_700_000_009 });
    assert.match(h.label.textContent, /发送中|0 秒/, '剩余不得为负：' + h.label.textContent);
    assert.equal(h.undo.parentNode, null, '窗口已过不得留撤销按钮');
    assert.equal(h.calls.fetches.length, 1, '窗口已过应立即查真实状态');
});

test('无 scheduled_at（旧链接/兼容）：回退 8 秒口径', () => {
    const h = runUndo({ now: () => 1_700_000_000_000, scheduledAt: 0 });
    assert.match(h.label.textContent, /8 秒/, '无服务端时间须回退 8s：' + h.label.textContent);
});

test('独立复审 P2：过期 scheduled_at 立即转状态轮询，不显示可点撤销按钮', () => {
    const h = runUndo({
        now: () => 1_700_000_010_000,
        scheduledAt: 1_700_000_009,
    });
    assert.equal(h.calls.fetches.length, 1, '窗口已过应立即查真实发送状态');
    assert.equal(h.undo.parentNode, null, '过期 toast 不得留可点撤销按钮');
});

test('独立复审 P2：迟到撤销响应不得覆盖新一次点击的状态', async () => {
    const resolvers = [];
    const h = runUndo({
        now: () => 1_700_000_000_000,
        scheduledAt: 1_700_000_009,
        ajax: () => new Promise((resolve, reject) => resolvers.push({ resolve, reject })),
    });
    h.undo.click(); // seq 1
    h.undo.click(); // seq 2（模拟重复触发）
    resolvers[1].resolve();
    await Promise.resolve();
    resolvers[0].reject(new Error('stale'));
    await Promise.resolve();
    assert.equal(h.undo.disabled, true, '迟到失败不得把已成功的按钮重新启用');
    assert.equal(h.undo.textContent, '撤销发送', '迟到失败不得改写按钮文案');
});
