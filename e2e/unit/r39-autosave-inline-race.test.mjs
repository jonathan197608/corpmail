// R39 P2：autosave 在途新编辑触发的补发递归发生在 htmx handler 内，
// 而 handler 先于 htmx:afterRequest。若编辑器原图要等 afterRequest 才落地，
// 补发请求的 configRequest 会再次把同一张大图塞进 inline_images → 同一图
// 落两份附件。本测试把 R35 inline core + A10 autosave core 放进同一个 vm，
// 按真实 htmx 2.0.6 事件契约驱动完整时序，验证成功分支在 handler 内提前
// 落地、补发不再二次注入；失败分支保留原图。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const APP_JS = readFileSync(path.join(here, '../../ui-dist/app.js'), 'utf8');
const INLINE_START = '// --- R35 inline image core START ---';
const INLINE_END = '// --- R35 inline image core END ---';
const AUTOSAVE_START = '// --- A10 migration draft flush core START ---';
const AUTOSAVE_END = '// --- A10 migration draft flush core END ---';

const BIG_IMG = '<img src="data:image/png;base64,' + 'A'.repeat(2100) + '">';
const PLACEHOLDER = '〔图片超过 2MB，已转为附件：image.png〕';

function harness(harnessOpts) {
    harnessOpts = harnessOpts || {};
    const listeners = {};
    const hidden = { value: '' };
    const card = {
        firstChild: null,
        insertBefore: (node) => { note = node; },
    };
    let note = null;
    const editor = {
        html: '<p>正文</p>' + BIG_IMG,
        getHtml: () => editor.html,
        setHtml: (v) => { editor.html = v; },
    };
    const draftIdEl = { value: '0' };
    const keepEl = { value: '[]' };
    const attachEl = { value: '[]' };
    const form = {
        isConnected: true,
        contains: (n) => n === hidden,
        closest: (s) => (s === 'form' ? form : null),
        querySelector: (sel) =>
            sel === 'input[name="draft_id"]' ? draftIdEl
            : sel === '#keep-ids' ? keepEl
            : sel === '#attach-paths' ? attachEl : null,
    };
    // htmx 2.0.6 契约：configRequest.detail 无 xhr；afterRequest.detail 带 xhr
    // 且 requestConfig 回传 configRequest.detail 同一实例。
    const requests = [];
    const ctx = vm.createContext({
        WeakMap,
        Promise,
        JSON,
        mbxEditor: editor,
        MBX_IC: { check: '✓' },
        MBX_INLINE_IMG_LIMIT: 2 * 1024 * 1024,
        document: {
            getElementById: (id) =>
                id === 'body-html' ? hidden : id === 'autosave-hint' ? null : null,
            querySelector: (s) =>
                s === '.compose-card' ? card
                : s === '.compose-note-inline' ? note : null,
            createElement: () => {
                const el = {
                    className: '', innerHTML: '', parentNode: card,
                    get textContent() { return this.innerHTML; },
                    remove() { if (note === el) note = null; },
                };
                return el;
            },
            body: {
                addEventListener: (t, f) => { (listeners[t] ||= []).push(f); },
                removeEventListener: (t, f) => {
                    const a = listeners[t] || [];
                    const i = a.indexOf(f);
                    if (i >= 0) a.splice(i, 1);
                },
            },
        },
        FormData: class {
            constructor(f) {
                this.entries = [
                    ['body_html', hidden.value],
                    ['keep_ids', keepEl.value],
                    ['attach_paths', attachEl.value],
                ];
            }
            forEach(cb) { this.entries.forEach(([k, v]) => cb(v, k)); }
        },
        setTimeout: () => 1,
        clearTimeout: () => {},
        pickedPaths: [],
        renderPicked: () => {},
        htmx: {
            ajax: (method, url, opts) => {
                const req = { method, url, opts, inlineCount: 0, fired: false };
                requests.push(req);
                // R42 P2 钩子：在指定序号请求发起后同步制造「在途新编辑」，
                // 让该请求 finish 走 changed 补发分支，复刻多跳补发链。
                if (harnessOpts.onRequest) harnessOpts.onRequest(requests.length, ctx, hidden);
                // 复刻 he()：configRequest 同步触发，detail 对象 C 在 afterRequest
                // 通过 requestConfig 回传同一实例；handler 的 info 也是同一 detail。
                const config = { elt: form, parameters: {}, path: url, headers: {} };
                listeners['htmx:configRequest']?.forEach((f) => f({ detail: config }));
                req.landed = !!config.__mbxInlineLanded;
                req.inlineCount = (() => {
                    try { return JSON.parse(config.parameters.inline_images || '[]').length; }
                    catch { return 0; }
                })();
                // 在途期间用户继续编辑：hidden 被 wangEditor change 写成占位（A 的
                // configRequest 已写占位），live.values 是原始 data URL → changed。
                hidden.value = config.parameters.body_html || hidden.value;
                // 模拟 handler（M(r,H)）同步触发，info === H（含 requestConfig）
                const xhr = {
                    status: 200,
                    responseText: harnessOpts.responseText === undefined
                        ? JSON.stringify({ ok: true, draft_id: 7, keep_ids: [5] })
                        : harnessOpts.responseText,
                };
                // R41：真实 htmx 的 handler/afterRequest 在请求返回之后才触发。
                // 测试桩必须异步派发，否则首请求在测试第二次调用前就已 settle，
                // in-flight 合并与 finish() 的 changed 补发路径根本走不到。
                Promise.resolve().then(() => {
                    opts.handler?.(null, { xhr, requestConfig: config });
                    const after = listeners['htmx:afterRequest'] || [];
                    after.slice().forEach((f) => f({
                        // R42 P3：真实 htmx 2.0.6 的 afterRequest detail 带
                        // pathInfo.requestPath，没有裸 path 字段。桩必须复刻，
                        // 否则 app.js 的 onDone 只走兼容回退分支，把身份判定
                        // 改成只读 d.path 时测试仍全绿、生产却全挂。
                        detail: {
                            xhr,
                            requestConfig: config,
                            elt: form,
                            pathInfo: { requestPath: url },
                            path: url,
                        },
                    }));
                    req.fired = true;
                });
                return Promise.resolve();
            },
        },
    });
    const inlineSeg = APP_JS.slice(
        APP_JS.indexOf(INLINE_START), APP_JS.indexOf(INLINE_END),
    );
    const autosaveSeg = APP_JS.slice(
        APP_JS.indexOf(AUTOSAVE_START), APP_JS.indexOf(AUTOSAVE_END),
    );
    vm.runInContext(inlineSeg + '\n' + autosaveSeg, ctx);
    // 把阈值降到测试图片长度以下，让 BIG_IMG 被识别为大图；compose 测试同法。
    ctx.MBX_INLINE_IMG_LIMIT = 16;
    return { ctx, editor, form, hidden, requests, listeners };
}

test('autosave 成功补发：handler 内提前落地，补发请求不再二次注入同一张图', () => {
    const h = harness();
    // 第一次 autosave 建立 inflight；第二次同 form 调用命中合并分支记 changed，
    // 返回同一 promise；同一个 handler settle 后 finish 递归补发。
    const first = h.ctx.mbxAutosaveRequest(h.form, h.ctx.document, h.ctx.htmx, 8000);
    // 让 FormData 读到与 live.values 不同的值，触发 changed
    h.hidden.value = '<p>正文（新文字）</p>' + BIG_IMG;
    h.ctx.mbxAutosaveRequest(h.form, h.ctx.document, h.ctx.htmx, 8000);
    return first.then(() => {
        // 补发请求必须存在，且 inline_images 为空（图已在首请求落地）
        assert.ok(h.requests.length >= 2, '应发生一次补发');
        const second = h.requests[1];
        assert.equal(second.inlineCount, 0, '补发请求不得再次注入同一张大图');
        assert.ok(!h.editor.html.includes('data:image/png;base64,'), '编辑器图片须已落地为占位');
        assert.ok(h.ctx.document.querySelector('.compose-note-inline'), '补发 afterRequest 不得清掉 handler 刚建的提示');
    });
});

test('R40 异常成功响应（2xx 非 JSON / 无 draft_id）也须提前落地，补发不重复注入大图', async () => {
    for (const responseText of ['autosave ok', '{"ok":true}']) {
        const h = harness({ responseText });
        const first = h.ctx.mbxAutosaveRequest(h.form, h.ctx.document, h.ctx.htmx, 8000);
        h.hidden.value = '<p>正文（新文字）</p>' + BIG_IMG;
        h.ctx.mbxAutosaveRequest(h.form, h.ctx.document, h.ctx.htmx, 8000);
        await first;
        assert.ok(h.requests.length >= 2, `应发生一次补发：${responseText}`);
        assert.equal(h.requests[1].inlineCount, 0, `补发不得重复注入同一张大图：${responseText}`);
        assert.ok(!h.editor.html.includes('data:image/png;base64,'), `编辑器图片须已落地：${responseText}`);
        assert.ok(h.ctx.document.querySelector('.compose-note-inline'), `补发 afterRequest 不得清提示：${responseText}`);
    }
});

test('失败响应不提前落地：编辑器原图保留，无 __mbxInlineLanded 标记', () => {
    const h = harness();
    // 直接以失败 xhr 调 handler：handler 不在 ok 分支落地
    const config = { elt: h.form, parameters: {}, path: '/compose/autosave?__at=x', headers: {} };
    h.listeners['htmx:configRequest'][0]({ detail: config });
    const xhr = { status: 200, responseText: JSON.stringify({ ok: false, error: '撤销窗口已过' }) };
    h.ctx.mbxApplyInlinePreparation({ detail: { xhr, requestConfig: config } });
    assert.ok(h.editor.html.includes('data:image/png;base64,'), '失败不得替换编辑器原图');
    assert.ok(!config.__mbxInlineLanded, '失败请求不得打已落地标记');
});

test('已落地请求再次收到 afterRequest 时 no-op，不清掉刚建的提示', () => {
    const h = harness();
    const config = { elt: h.form, parameters: {}, path: '/compose/autosave?__at=x', headers: {} };
    h.listeners['htmx:configRequest'][0]({ detail: config });
    const xhr = { status: 200, responseText: '{"ok":true}' };
    // handler 落地
    h.ctx.mbxLandInlinePreparation(config, xhr, true);
    config.__mbxInlineLanded = true;
    const noteBefore = h.ctx.document.querySelector('.compose-note-inline');
    assert.ok(noteBefore, 'handler 落地后须有成功提示');
    // afterRequest 再来一次：no-op，不得清掉刚建的提示
    h.ctx.mbxApplyInlinePreparation({ detail: { xhr, requestConfig: config } });
    assert.ok(!h.editor.html.includes('data:image/png;base64,'), '图片仍为已落地占位');
    assert.equal(
        h.ctx.document.querySelector('.compose-note-inline'), noteBefore,
        '已落地请求的后半段不得清掉 handler 刚建的成功提示',
    );
});

test('R42 P2 链式补发 A→B→C：已落地语义沿链传播，第三跳 afterRequest 不清提示', async () => {
    let h;
    // as2（B）发起后同步制造「在途新编辑」：B 的 values 快照已采集，
    // 此时改 hidden 使下一次采集与快照不同 → B.inflight.changed=true →
    // finish(B) 走 changed 补发 C，验证 inlineLanded 是否沿链继承。
    h = harness({
        onRequest: (n, ctx, hiddenEl) => {
            if (n === 2) {
                hiddenEl.value = '<p>编辑2（B 在途）</p>';
                // 同 form 在途再调用：命中合并分支置 B.inflight.changed=true
                ctx.mbxAutosaveRequest(ctx.document.querySelector('form') || h.form,
                    ctx.document, ctx.htmx, 8000);
            }
        },
    });
    // 第一次请求 A 发起后同步编辑一次，让 A 记 changed → 补发 B。
    const first = h.ctx.mbxAutosaveRequest(h.form, h.ctx.document, h.ctx.htmx, 8000);
    h.hidden.value = '<p>编辑1</p>' + BIG_IMG;
    h.ctx.mbxAutosaveRequest(h.form, h.ctx.document, h.ctx.htmx, 8000);
    await first;
    for (let i = 0; i < 6; i++) await Promise.resolve();
    assert.ok(h.requests.length >= 3, `应发生两段补发 A→B→C，实际 ${h.requests.length}`);
    assert.equal(h.requests[2].landed, true, '第三跳 configRequest 须继承已落地标记');
    assert.ok(
        !h.editor.html.includes('data:image/png;base64,'),
        '编辑器原图须已落地，任意一跳都不得重复注入大图',
    );
    const bigInjections = h.requests.filter((r) => r.inlineCount > 0).length;
    assert.equal(bigInjections, 1, '大图只在首请求注入一次，补发不得重复');
    assert.ok(
        h.ctx.document.querySelector('.compose-note-inline'),
        '第三跳 afterRequest 不得清掉 handler 建的「已转附件」提示',
    );
});

test('R42 P3 afterRequest 身份判定须走真实 htmx 的 pathInfo.requestPath', () => {
    const src = APP_JS.slice(
        APP_JS.indexOf('function mbxAutosaveRequest('),
        APP_JS.indexOf('// --- A10 migration draft flush core END ---'),
    );
    assert.match(
        src,
        /d\.pathInfo && d\.pathInfo\.requestPath/,
        'onDone 必须优先读 pathInfo.requestPath，只读 d.path 在真实 htmx 下永不 settle',
    );
});
