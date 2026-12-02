// R35 P1：撰写页超大内嵌图片的剥离此前发生在 htmx:configRequest，
// 而同阶段后续校验（mbxComposePrecheck / 定时发送 capture）会 preventDefault。
// 请求没发出，编辑器却已被 setHtml 换成占位文本，用户图片永久丢失。
// 本测试把 app.js 的 R35 core 原样放进 vm，验证：configRequest 只算参数、
// 只有真实成功响应才落地编辑器、失败/取消/并发编辑都保留原图。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const APP_JS = readFileSync(path.join(here, '../../ui-dist/app.js'), 'utf8');
const START = '// --- R35 inline image core START ---';
const END = '// --- R35 inline image core END ---';

function harness(
    html = '<p>正文</p><img src="data:image/png;base64,AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA">',
    trigger = 'form',
) {
    const listeners = {};
    const notes = [];
    const hidden = { value: '' };
    let note = null;
    const card = {
        firstChild: null,
        insertBefore: (node) => notes.push(node.textContent || node.innerHTML),
    };
    const editor = {
        html,
        getHtml: () => editor.html,
        setHtml: (next) => { editor.html = next; },
    };
    const form = {
        contains: (node) => node === hidden,
        closest: (sel) => (sel === 'form' ? form : null),
    };
    const button = {
        closest: (sel) => (sel === 'form' ? form : null),
        matches: (sel) => sel === 'button[hx-post="/compose/send"]',
    };
    const elt = trigger === 'button' ? button : form;
    const xhr = {};
    // R38：生产契约——htmx 2.0.6 的 configRequest.detail 没有 xhr；afterRequest
    // 的 detail 才带 xhr，并通过 requestConfig 回传 configRequest.detail 同一对象。
    // 测试桩必须复刻该契约，否则「伪造 xhr」会再次造成假绿。
    const requestConfigs = new Map();
    const ctx = vm.createContext({
        WeakMap,
        mbxEditor: editor,
        MBX_IC: { check: '✓' },
        document: {
            getElementById: (id) => (id === 'body-html' ? hidden : null),
            querySelector: (sel) => {
                if (sel === '.compose-card') return card;
                if (sel === '.compose-note-inline') return note;
                return null;
            },
            createElement: () => {
                const el = { className: '', innerHTML: '', textContent: '', parentNode: card };
                el.remove = () => { note = null; };
                return el;
            },
            body: {
                addEventListener: (type, fn) => {
                    (listeners[type] ||= []).push(fn);
                },
            },
        },
    });
    const start = APP_JS.indexOf(START);
    const end = APP_JS.indexOf(END);
    assert.ok(start >= 0 && end > start, 'app.js 必须带 R35 inline image core 锚点');
    vm.runInContext(APP_JS.slice(start, end), ctx);
    // 测试用小阈值，避免真的造 2MB 字符串
    ctx.MBX_INLINE_IMG_LIMIT = 16;
    const api = {
        editor, form, hidden, notes, listeners, elt, xhr,
        noteText: () => (note ? note.innerHTML : ''),
        config: (params = {}, key = xhr) => {
            // 真实 configRequest.detail：无 xhr。用 key 作为请求身份，落一份
            // detail 对象；after 时以 requestConfig 回传同一实例。
            const detail = { elt, parameters: params };
            requestConfigs.set(key, detail);
            listeners['htmx:configRequest'][0]({ detail });
            return params;
        },
        after: (status, responseText = '', key = xhr) => {
            const config = requestConfigs.get(key);
            listeners['htmx:afterRequest'][0]({
                detail: {
                    elt,
                    xhr: Object.assign(key, { status, responseText }),
                    requestConfig: config,
                },
            });
        },
    };
    // 成功分支生成的 note 要能被下一次失败分支清除，模拟真实 DOM。
    const originalInsert = card.insertBefore;
    card.insertBefore = (node) => {
        note = node;
        originalInsert(node);
    };
    return api;
}

test('configRequest 只算参数，不提前改编辑器', () => {
    const h = harness();
    const original = h.editor.html;
    const params = h.config();
    assert.ok(params.inline_images, '必须注入 inline_images 参数');
    assert.match(params.inline_images, /image\.png/);
    assert.match(params.body_html, /已转为附件/);
    assert.equal(h.editor.html, original, 'configRequest 不得 setHtml——请求可能被后续校验取消');
    assert.equal(h.notes.length, 0, '请求尚未发出不得提示"已转为附件，将随邮件发送"');
});

test('请求被取消（无 afterRequest）后图片仍在编辑器里', () => {
    const h = harness();
    const original = h.editor.html;
    h.config();
    // 模拟 mbxComposePrecheck preventDefault：afterRequest 永不触发
    assert.equal(h.editor.html, original);
    assert.equal(h.editor.html.includes('data:image/png;base64,'), true);
});

test('后端失败（500 / ok:false）不替换编辑器，避免附件没落图先丢', () => {
    for (const [status, text] of [[500, ''], [200, '{"ok":false}']]) {
        const h = harness();
        const original = h.editor.html;
        h.config();
        h.after(status, text);
        assert.equal(h.editor.html, original, `${status}/${text} 失败必须保留原图`);
        assert.equal(h.notes.length, 0);
    }
});

test('真实成功后才替换为占位文本并提示', () => {
    const h = harness();
    h.config();
    h.after(200, '');
    assert.equal(h.editor.html.includes('data:image/png;base64,'), false);
    assert.match(h.editor.html, /图片超过 2MB/);
    assert.equal(h.notes.length, 1);
    assert.match(h.notes[0], /1 张超过 2MB 的内嵌图片已转为附件/);
});

test('在途编辑只替换已落附件的原图，保留新文字', () => {
    const h = harness();
    h.config();
    const edited = '<p>用户刚补的内容</p><img src="data:image/png;base64,AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA">';
    h.editor.setHtml(edited);
    h.after(200, '');
    assert.match(h.editor.html, /用户刚补的内容/, '在途新文字不得被旧快照覆盖');
    assert.equal(h.editor.html.includes('data:image/png;base64,'), false, '已落附件的原图应改占位');
    assert.match(h.editor.html, /图片超过 2MB/);
    // R36：旧实现的整段跳过会让原图留在编辑器，autosave changed 补发再传一次，
    // 同一张图重复落附件；这里要求新编辑保留但原图必须占位。
    assert.equal(h.notes.length, 1);
});

test('在途新增的另一张大图保留，留给下一次请求落附件', () => {
    const h = harness();
    h.config();
    const edited = '<p>补充</p>'
        + '<img src="data:image/png;base64,AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA">'
        + '<img src="data:image/png;base64,BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB">';
    h.editor.setHtml(edited);
    h.after(200, '');
    assert.equal(h.editor.html.includes('AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA'), false, '本次已落附件的原图改占位');
    assert.ok(h.editor.html.includes('BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB'), '在途新增的图不能变成无附件占位');
    assert.match(h.editor.html, /补充/);
});

test('发送按钮触发路径也注入参数，并只替换本次已落附件的图', () => {
    const h = harness(undefined, 'button');
    const params = h.config();
    assert.ok(params.inline_images, '立即发送走 button 触发也必须注入 inline_images');
    assert.match(params.body_html, /已转为附件/);
    h.after(200, '');
    assert.equal(h.editor.html.includes('data:image/png;base64,'), false);
    assert.match(h.editor.html, /图片超过 2MB/);
});

test('交错请求按 xhr 实例隔离，后请求失败不会错替新图', () => {
    const h = harness();
    const a = {};
    const b = {};
    h.config({}, a);
    h.editor.setHtml('<p>补充</p><img src="data:image/png;base64,BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB">');
    h.config({}, b);
    h.after(200, '', a);
    assert.ok(h.editor.html.includes('BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB'), 'A 的响应不得替换 B 的新图');
    assert.equal(h.notes.length, 0, 'A 的图片已被用户删除，不得假报成功');
    h.after(500, '', b);
    assert.ok(h.editor.html.includes('BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB'), 'B 失败后新图必须仍在编辑器');
    assert.equal(h.notes.length, 0);
});

test('src 前属性值含 > 时大图仍被剥离（提取与落地同口径）', () => {
    const h = harness('<img alt="a>b" src="data:image/png;base64,AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA">');
    const params = h.config();
    assert.match(params.inline_images, /image\.png/, '引号内 > 不能截断 img 标签解析');
    assert.match(params.body_html, /已转为附件/);
    h.after(200, '');
    assert.equal(h.editor.html.includes('data:image/png;base64,'), false);
    assert.match(h.editor.html, /图片超过 2MB/);
});

test('下一次请求失败时清除上次成功提示', () => {
    const h = harness();
    h.config();
    h.after(200, '');
    assert.match(h.noteText(), /已转为附件/);
    h.editor.setHtml('<img src="data:image/png;base64,BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB">');
    h.config();
    h.after(500, '');
    assert.equal(h.noteText(), '', '失败不得残留"已转为附件"提示');
    assert.ok(h.editor.html.includes('BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB'), '失败保留原图');
});

test('两个处理器都注册在 body 上（接线不得漏）', () => {
    const h = harness();
    assert.deepEqual(Object.keys(h.listeners).sort(), ['htmx:afterRequest', 'htmx:configRequest']);
});

// R38 P1：htmx 2.0.6 的 configRequest.detail 不带 xhr。钉死生产契约，
// 避免测试桩再次伪造 xhr 造成「代码全绿、线上死链」的假绿。
test('测试桩复刻真实 htmx 契约：configRequest 无 xhr，afterRequest 带 requestConfig', () => {
    const h = harness();
    let configDetail = null;
    let afterDetail = null;
    h.listeners['htmx:configRequest'][0].call(null, {
        detail: { get elt() { return null; }, parameters: {} },
    });
    // 直接以 harness 的 config/after 路径验证字段形态
    const params = h.config();
    assert.ok(params);
    // 用自定义监听器捕获真实 detail（harness 内部发出）
    const captured = [];
    const origConfig = h.listeners['htmx:configRequest'][0];
    h.listeners['htmx:configRequest'][0] = (ev) => {
        captured.push({ phase: 'config', keys: Object.keys(ev.detail) });
        origConfig(ev);
    };
    const origAfter = h.listeners['htmx:afterRequest'][0];
    h.listeners['htmx:afterRequest'][0] = (ev) => {
        captured.push({ phase: 'after', keys: Object.keys(ev.detail) });
        origAfter(ev);
    };
    h.config();
    h.after(200, '');
    const cfg = captured.find((c) => c.phase === 'config');
    const aft = captured.find((c) => c.phase === 'after');
    assert.equal(cfg.keys.includes('xhr'), false, 'configRequest.detail 不得伪造 xhr');
    assert.ok(aft.keys.includes('xhr'));
    assert.ok(aft.keys.includes('requestConfig'), 'afterRequest.detail 必须带 requestConfig');
});

test('下一次请求没有大图时也要清掉上次成功提示', () => {
    const h = harness();
    h.config();
    h.after(200, '');
    assert.match(h.noteText(), /已转为附件/);
    // 编辑器已被占位替换（无大图），下一次请求匹配不到准备数据
    h.editor.setHtml('<p>没有大图了</p>');
    h.config();
    h.after(200, '');
    assert.equal(h.noteText(), '', '无图请求成功也须清除上次提示');
});

test('app.js 用 requestConfig 作请求键，configRequest 不再读 detail.xhr', () => {
    const core = APP_JS.slice(APP_JS.indexOf(START), APP_JS.indexOf(END));
    assert.match(core, /var config = detail\.requestConfig;/, '必须用 requestConfig 取请求实例');
    assert.doesNotMatch(
        core,
        /mbxRememberInlinePreparation\(detail\.xhr/,
        'configRequest 阶段 detail 没有 xhr，不得再按 xhr 暂存',
    );
    assert.doesNotMatch(core, /MBX_INLINE_PREPARE\.(get|set|has|delete)\(xhr/, '请求键不得是 xhr');
});
