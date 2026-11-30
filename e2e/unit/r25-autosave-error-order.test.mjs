// R25 P1-1：htmx 的 `handler` 回调先于 `htmx:afterRequest` 触发。旧实现中
// handler 的 finish({ok,status,skipped}) 没有 error 字段，settled 标志随后
// 吞掉 onDone 带 error 的 finish，导致「请先撤销发送」文案永不显示。
// 本测试按真实时序（handler 先、afterRequest 后）验证 error 已透传。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const APP_JS = readFileSync(path.join(here, '../../ui-dist/app.js'), 'utf8');
const START = '// --- A10 migration draft flush core START ---';
const END = '// --- A10 migration draft flush core END ---';
const CORE = APP_JS.slice(APP_JS.indexOf(START), APP_JS.indexOf(END));

function harness(errorText, order = 'handler-first') {
    const listeners = [];
    const doc = {
        body: {
            addEventListener: (type, fn) => {
                if (type === 'htmx:afterRequest') listeners.push(fn);
            },
            removeEventListener: (type, fn) => {
                const i = listeners.indexOf(fn);
                if (i >= 0) listeners.splice(i, 1);
            },
        },
    };
    const form = {
        isConnected: true,
        values: { to_addrs: 'a@b.test', body_text: 'x' },
        querySelector: () => null,
    };
    const body = JSON.stringify({ ok: false, error: errorText });
    const c = vm.createContext({
        Promise, JSON,
        FormData: class {
            constructor(f) { this.e = Object.entries(f.values); }
            forEach(cb) { this.e.forEach(([k, v]) => cb(v, k)); }
        },
        setTimeout: () => 1, clearTimeout: () => {},
        document: doc,
        pickedPaths: [], renderPicked: () => {},
        htmx: {
            ajax: (m, url, opts) => {
                const after = () => {
                    for (const fn of listeners.slice()) {
                        fn({ detail: { pathInfo: { requestPath: url }, xhr: { status: 200, responseText: body } } });
                    }
                };
                const handle = () => opts.handler(null, {
                    xhr: { status: 200, responseText: body },
                });
                if (order === 'handler-first') { handle(); after(); }
                else { after(); handle(); }
                return Promise.resolve();
            },
        },
    });
    vm.runInContext(CORE, c);
    return { c, form, doc, listeners };
}

test('R25 P1-1：handler 先于 afterRequest 时撤销专属文案仍透传', async () => {
    const err = '邮件正在发送队列，请先撤销发送后再编辑正文';
    const h = harness(err, 'handler-first');
    const r = await vm.runInContext('mbxAutosaveRequest', h.c)(h.form, h.doc, h.c.htmx);
    assert.equal(r.ok, false, '200+ok:false 必须判失败');
    assert.equal(r.error, err, 'handler 先结算时也必须带出后端 error，不能只靠 onDone');
});

test('R25 P1-1：afterRequest 先到时 error 仍透传（原路径不回归）', async () => {
    const err = '邮件正在发送队列，请先撤销发送后再编辑正文';
    const h = harness(err, 'after-first');
    const r = await vm.runInContext('mbxAutosaveRequest', h.c)(h.form, h.doc, h.c.htmx);
    assert.equal(r.ok, false);
    assert.equal(r.error, err, '原 afterRequest 路径不得因重构丢文案');
});
