// R35 P2：E2E 07/90 只打后端端点，没触达前端「另存 / 导出」链路——
// dialog 参数、endpoint、values 名写错时页面按钮全程无反应也照样全绿。
// 这里把 app.js 的另存/导出函数原样放进 vm，用假 dialog + 假 htmx 驱动。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const APP_JS = readFileSync(path.join(here, '../../ui-dist/app.js'), 'utf8');
const START = '// 保存对话框过滤器：从推荐文件名取后缀';
const END = '// --- A4 migration modal core START ---';

// vm 里的对象跨 realm，deepStrictEqual 会因原型不同误报；按 JSON 比结构。
const same = (a, b) => assert.equal(JSON.stringify(a), JSON.stringify(b));

function harness({ saveDest = '/tmp/out.dat', openDir = '/tmp/dir' } = {}) {
    const calls = [];
    const dialog = {
        save: async (opts) => { calls.push({ kind: 'save', opts }); return saveDest; },
        open: async (opts) => { calls.push({ kind: 'open', opts }); return openDir; },
    };
    const ctx = vm.createContext({
        window: { __TAURI__: { dialog } },
        htmx: {
            ajax: async (method, url, opts) => {
                calls.push({ kind: 'ajax', method, url, opts });
                return { status: 200 };
            },
        },
        console: { error: () => {} },
    });
    const start = APP_JS.indexOf(START);
    const end = APP_JS.indexOf(END);
    assert.ok(start >= 0 && end > start, 'app.js 必须带另存/导出函数片段');
    vm.runInContext(APP_JS.slice(start, end), ctx);
    return { ctx, calls, dialog };
}

test('附件另存：dialog 后缀过滤 + POST 参数名 dest', async () => {
    const h = harness({ saveDest: '/tmp/报告.pdf' });
    await h.ctx.mbxSaveAttachment(7, 3, '报告.pdf');
    same(h.calls[0].opts.filters, [{ name: '附件', extensions: ['pdf'] }]);
    assert.equal(h.calls[0].opts.defaultPath, '报告.pdf');
    assert.equal(h.calls[1].url, '/emails/7/attachments/3');
    same(h.calls[1].opts.values, { dest: '/tmp/报告.pdf' });
});

test('全部另存：目录对话框 + POST 参数名 dest_dir', async () => {
    const h = harness();
    await h.ctx.mbxSaveAllAttachments(9);
    assert.equal(h.calls[0].opts.directory, true);
    assert.equal(h.calls[1].url, '/emails/9/attachments/all');
    same(h.calls[1].opts.values, { dest_dir: '/tmp/dir' });
});

test('导出 .eml：固定 eml 过滤器 + 服务端路径', async () => {
    const h = harness({ saveDest: '/tmp/a.eml' });
    await h.ctx.mbxExportEml(42, '主题.eml');
    same(h.calls[0].opts.filters, [{ name: '邮件文件', extensions: ['eml'] }]);
    assert.equal(h.calls[1].url, '/emails/42/export-eml');
    same(h.calls[1].opts.values, { dest: '/tmp/a.eml' });
});

test('导出 Markdown：固定 md 过滤器 + 服务端路径', async () => {
    const h = harness({ saveDest: '/tmp/a.md' });
    await h.ctx.mbxExportMd(42, '主题.md');
    same(h.calls[0].opts.filters, [{ name: 'Markdown', extensions: ['md'] }]);
    assert.equal(h.calls[1].url, '/emails/42/export-md');
    same(h.calls[1].opts.values, { dest: '/tmp/a.md' });
});

test('用户取消保存对话框：不发任何请求', async () => {
    const h = harness({ saveDest: null });
    await h.ctx.mbxExportEml(1, 'a.eml');
    assert.equal(h.calls.filter((c) => c.kind === 'ajax').length, 0);
});

test('导出防抖：在途期间重复点击只弹一次窗、只发一次请求', async () => {
    let resolveSave;
    const calls = [];
    const ctx = vm.createContext({
        window: {
            __TAURI__: {
                dialog: {
                    save: () => new Promise((r) => { resolveSave = r; }),
                },
            },
        },
        htmx: {
            ajax: async (method, url, opts) => {
                calls.push({ url, opts });
                return { status: 200 };
            },
        },
        console: { error: () => {} },
    });
    const start = APP_JS.indexOf(START);
    const end = APP_JS.indexOf(END);
    vm.runInContext(APP_JS.slice(start, end), ctx);
    const p1 = ctx.mbxExportEml(5, 'a.eml');
    const p2 = ctx.mbxExportEml(5, 'a.eml');
    resolveSave('/tmp/a.eml');
    await Promise.all([p1, p2]);
    assert.equal(calls.length, 1, '防抖失效会重复写盘');
});
