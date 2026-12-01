// R31 P1：htmx 2.0.6 的 `htmx:confirm` 事件里，页面模态确认后必须用
// `issueRequest(true)` 跳过内置 window.confirm。无参调用会让 htmx 内部
// `if (a && !k) confirm(a)` 再弹一次原生框；WKWebView 下原生 confirm 恒 false，
// 于是点了页面模态「确定」后请求被静默丢弃（删邮件/联系人/模板/备份全失效）。
// 本测试把 app.js 的 htmx:confirm handler 放进 vm，桩 issueRequest 记录实参，
// 严格断言传给它的唯一参数是 true。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const APP_JS = readFileSync(path.join(here, '../../ui-dist/app.js'), 'utf8');
const START = '// --- R31 htmx confirm core START ---';
const END = '// --- R31 htmx confirm core END ---';
const CORE = APP_JS.slice(APP_JS.indexOf(START), APP_JS.indexOf(END));

function harness() {
    let confirmHandler = null;
    const issueArgs = [];
    let modalMessage = null;
    let onConfirm = null;
    const doc = {
        body: {
            addEventListener: (type, fn) => {
                if (type === 'htmx:confirm') confirmHandler = fn;
            },
        },
    };
    const c = vm.createContext({
        document: doc,
        mbxConfirmLeave: (msg, cb) => {
            modalMessage = msg;
            onConfirm = cb;
        },
    });
    vm.runInContext(CORE, c);
    return {
        c,
        fire(question) {
            let prevented = false;
            confirmHandler({
                detail: {
                    question,
                    issueRequest: (...args) => { issueArgs.push(args); },
                },
                preventDefault: () => { prevented = true; },
            });
            return () => ({ prevented, issueArgs, modalMessage, onConfirm });
        },
    };
}

test('R31：页面模态确认后 issueRequest 必须收到 true（跳过原生 confirm）', () => {
    const h = harness();
    let snapshot = h.fire('删除这封邮件？')();
    assert.equal(snapshot.prevented, true, '有 question 时必须 preventDefault 取消同步路径');
    assert.equal(snapshot.modalMessage, '删除这封邮件？', 'question 须原样交给页面模态');
    assert.equal(typeof snapshot.onConfirm, 'function', '须注册页面模态确认回调');
    assert.equal(snapshot.issueArgs.length, 0, '页面模态确认前不得发请求');

    snapshot.onConfirm(); // 模拟用户在页面模态点「确定」

    assert.equal(snapshot.issueArgs.length, 1, '确认后恰好发起一次请求');
    assert.deepEqual(snapshot.issueArgs[0], [true],
        'issueRequest 实参必须是 [true]，漏传会让 htmx 再走原生 window.confirm');
});

test('R31：无 question（无 hx-confirm）时 handler 什么都不做', () => {
    const h = harness();
    const snapshot = h.fire('')();
    assert.equal(snapshot.prevented, false, '空 question 不得 preventDefault（否则误拦全部请求）');
    assert.equal(snapshot.modalMessage, null, '空 question 不得弹页面模态');
    assert.equal(snapshot.issueArgs.length, 0, '空 question 不得发请求');
});

test('R31：源码里 issueRequest 必须带 true，不得退化为无参调用', () => {
    assert.match(CORE, /issue\(true\)/, '源码必须显式传 true');
    assert.doesNotMatch(CORE, /issue\(\)\s*;/, '源码不得残留无参 issue()');
});
