// CorpMail 前端辅助（M2：附件选择/另存，__TAURI__.dialog；设计 §2/§5.1）
// 全局 500ms 防抖由 htmx 触发器表达式承担（hx-trigger="... once:500ms"，设计 §7）

// ---------- 内联图标（2026-11-10）：与模板 icons.html 同几何 ----------
// 只拼接固定路径字符串（无用户输入）；样式由 .ic 类统一（1em、stroke 1.8、currentColor）。
// check/x/dot（2026-11-10 二批）：文本状态符号 ✓✗✕● 也改 SVG——不同字体
// 下线重与基线不一，统一后与功能图标视觉一致
var MBX_IC = (function () {
    function svg(body) {
        return '<svg class="ic" viewBox="0 0 24 24" aria-hidden="true" focusable="false">' + body + '</svg>';
    }
    return {
        clip: svg('<path d="m21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48"/>'),
        star: svg('<polygon points="12 2 15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2"/>'),
        starFill: svg('<polygon points="12 2 15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2" fill="currentColor" stroke="none"/>'),
        pencil: svg('<path d="M12 20h9"/><path d="M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4Z"/>'),
        keyboard: svg('<rect x="2" y="6" width="20" height="12" rx="2"/><path d="M6 10h.01M10 10h.01M14 10h.01M18 10h.01M6 14h.01M18 14h.01M9 14h6"/>'),
        check: svg('<polyline points="20 6 9 17 4 12"/>'),
        x: svg('<path d="M18 6 6 18"/><path d="m6 6 12 12"/>'),
        dot: svg('<circle cx="12" cy="12" r="5" fill="currentColor" stroke="none"/>')
    };
})();

// ---------- 模态焦点陷阱（审计 R51 / R80） ----------
// WKWebView 不支持 <dialog> 的 top layer 与模态语义，页面内模态只能自己兜：
// 打开时把 body 其余子节点设为 inert（不可点、不可 Tab 进、读屏跳过），
// Tab/Shift+Tab 在模态内首尾回绕，关闭后解除并归还焦点。
//   root  —— body 级容器（inert 时跳过它自己）
//   scope —— 焦点循环范围（默认同 root；预览模态的遮罩不可聚焦，传面板）
// 返回幂等的 release()，关闭路径调用一次即可。
function mbxModalOpen(root, scope) {
    if (!root || root.dataset.mbxTrap === '1') return function () {};
    root.dataset.mbxTrap = '1';
    scope = scope || root;
    var prev = document.activeElement;
    var bg = [];
    Array.prototype.forEach.call(document.body.children, function (el) {
        if (el === root) return;
        if (el.hasAttribute('inert')) return;
        el.setAttribute('inert', '');
        bg.push(el);
    });
    var sel = 'a[href], button:not([disabled]), input:not([disabled]),'
        + ' select:not([disabled]), textarea:not([disabled]), iframe,'
        + ' [tabindex]:not([tabindex="-1"])';
    function focusables() {
        return Array.prototype.filter.call(scope.querySelectorAll(sel), function (el) {
            return el.offsetWidth > 0 || el.offsetHeight > 0;
        });
    }
    function onKey(ev) {
        if (ev.key !== 'Tab') return;
        var f = focusables();
        if (!f.length) { ev.preventDefault(); scope.focus(); return; }
        var first = f[0], last = f[f.length - 1];
        if (ev.shiftKey && (document.activeElement === first || document.activeElement === scope)) {
            ev.preventDefault();
            last.focus();
        } else if (!ev.shiftKey && document.activeElement === last) {
            ev.preventDefault();
            first.focus();
        }
    }
    scope.addEventListener('keydown', onKey);
    if (!scope.hasAttribute('tabindex')) scope.setAttribute('tabindex', '-1');
    var f0 = focusables();
    (f0.length ? f0[0] : scope).focus();
    var released = false;
    return function release() {
        if (released) return;
        released = true;
        delete root.dataset.mbxTrap;
        scope.removeEventListener('keydown', onKey);
        bg.forEach(function (el) { el.removeAttribute('inert'); });
        if (prev && typeof prev.focus === 'function') {
            try { prev.focus(); } catch (e) { /* 元素已移除：忽略 */ }
        }
    };
}

// 通用离开确认模态：Tauri 的 macOS WKWebView（wry）未实现 JS confirm 的 UI 代理，
// window.confirm 只会返回 false 且不弹窗，故改用页面内模态（跨平台一致）。
// message 支持换行（CSS white-space: pre-line）；onLeave 在用户点确认按钮时调用。
// okLabel/cancelLabel 可选（默认「放弃并离开/继续编辑」，模板降级等场景可换文案）。
// onCancel（A10）：取消路径（点遮罩 / 取消按钮 / Esc）回调——发送确认链路用它
// 清掉本次已置位的确认标志，防止「确认正文 → 主题确认取消 → 改动正文再清空」
// 后静默跳过正文确认。onLeave 放行分支的语义不变（afterRequest 才是唯一清理点）。
function mbxConfirmLeave(message, onLeave, okLabel, cancelLabel, onCancel) {
    var old = document.getElementById('mbx-leave-confirm');
    if (old) {
        // A17：先释放旧模态的焦点陷阱、解除它设的 inert，再移除节点——只
        // remove() 会让旧模态留在 body 子节点上的 inert 永远无人解除
        // （mbxModalOpen 对已 inert 的节点不 push bg，新模态的 release
        // 覆盖不到它们），后续模态一关，.app 等页面容器就永久不可点
        if (typeof old.__mbxRelease === 'function') old.__mbxRelease();
        // R22 P2：单槽替换必须补偿旧模态的取消回调。迁移确认的 onCancel 负责
        // resolve(false)——若确认挂起期间被另一次 mbxConfirmLeave 顶掉而不调，
        // Promise 永不 settle → mbxMoveDataDir 的 finally 不执行 → mbxMoveBusy
        // 永久 true，迁移入口静默失效。先取出并置空防重入，再执行回调。
        if (typeof old.__mbxOnCancel === 'function') {
            var oldCancel = old.__mbxOnCancel;
            old.__mbxOnCancel = null;
            oldCancel();
        }
        old.remove();
    }
    var mask = document.createElement('div');
    mask.id = 'mbx-leave-confirm';
    mask.className = 'mbx-leave-mask';
    mask.innerHTML = '<div class="mbx-leave-card" role="alertdialog" aria-modal="true">'
        + '<p></p>'
        + '<div class="mbx-leave-actions">'
        + '<button type="button" class="btn" data-leave-cancel></button>'
        + '<button type="button" class="btn danger" data-leave-ok></button>'
        + '</div></div>';
    mask.querySelector('p').textContent = message;
    mask.querySelector('[data-leave-cancel]').textContent = cancelLabel || '继续编辑';
    mask.querySelector('[data-leave-ok]').textContent = okLabel || '放弃并离开';
    document.body.appendChild(mask);
    // 焦点陷阱 + 背景 inert（R51/R80）：Tab 只在两个按钮间循环，
    // 焦点回到打开模态前的元素（通常是触发删除的那个按钮）。
    // A17：release 挂到 mask 上，二次进入 / 外部清理可凭 __mbxRelease 释放
    var release = mbxModalOpen(mask);
    mask.__mbxRelease = release;
    // R22 P2：暴露给下一次 mbxConfirmLeave 的「单槽替换」补偿（onCancel 可能
    // 为 undefined，替换处按 typeof 判定即可）
    mask.__mbxOnCancel = onCancel;
    function close(cancelled) {
        release();
        if (mask.parentNode) mask.remove();
        if (cancelled && onCancel) onCancel();
    }
    mask.addEventListener('click', function (ev) {
        if (ev.target === mask) { close(true); return; } // 点遮罩 = 取消
        if (ev.target.closest('[data-leave-cancel]')) { close(true); return; }
        if (ev.target.closest('[data-leave-ok]')) { close(false); if (onLeave) onLeave(); return; }
    });
    // Esc = 取消
    mask.addEventListener('keydown', function (ev) {
        if (ev.key === 'Escape') { ev.stopPropagation(); close(true); }
    });
}

// htmx 2.0.6 的 hx-confirm 硬编码调用 window.confirm（不读 htmx.config.confirm）
// ——在 Tauri macOS WKWebView 上恒返 false 且不弹窗，邮件删除/联系人删除/
// 立即清理/删除备份等全部 hx-confirm 按钮会静默失效（点了没反应）。
// htmx:confirm 事件 + 异步 issueRequest 是官方异步确认口：preventDefault
// 取消同步路径，页面内模态确认后直接 issueRequest 发起请求——不再重走
// 触发器（无防抖窗口、无死循环）。无 hx-confirm 的请求 question 为空、
// 必须 什么都不做（preventDefault 会误拦所有请求）
// --- R31 htmx confirm core START ---
document.body.addEventListener('htmx:confirm', function (evt) {
    var question = evt.detail && evt.detail.question;
    if (!question) return;
    evt.preventDefault();
    var issue = evt.detail.issueRequest;
    mbxConfirmLeave(question, function () {
        // R31 P1：必须传 true 跳过 htmx 2.0.6 内置的 window.confirm。
        // issueRequest(skip)=>he(...,!!skip)，内部 `if(a&&!k) confirm(a)`；
        // 无参调用会让页面模态确认后再弹一次原生框（WKWebView 下恒 false
        // 则请求被静默丢弃），5 处 hx-confirm 删除/清理入口全部失效。
        if (issue) issue(true);
    }, '确定', '取消');
});
// --- R31 htmx confirm core END ---

// 启动引导动画移除（M5：base.html 内联 #boot，脚本就绪即撤）
(function removeBoot() {
    const boot = document.getElementById('boot');
    if (boot) boot.remove();
})();

// 属性值可能用单引号包裹，' 必须一起转义（只转 " 时 ' onmouseover=… 可逃逸）
function escapeHtml(s) {
    return s.replace(/&/g, '&amp;').replace(/</g, '&lt;')
            .replace(/>/g, '&gt;').replace(/"/g, '&quot;')
            .replace(/'/g, '&#39;');
}

// ---------- 撰写页：待保存附件（dialog 选路径，存草稿时随表单提交） ----------

// --- R9 attach dirty core START ---
let pickedPaths = [];

async function mbxPickAttachments() {
    try {
        const files = await window.__TAURI__.dialog.open({ multiple: true });
        if (!files) return;
        for (const f of (Array.isArray(files) ? files : [files])) {
            if (!pickedPaths.includes(f)) pickedPaths.push(f);
        }
        renderPicked();
    } catch (e) {
        console.error('[mbx] 打开文件对话框失败', e);
    }
}

function mbxRemovePicked(i) {
    pickedPaths.splice(i, 1);
    renderPicked();
}

function renderPicked(notify) {
    const input = document.getElementById('attach-paths');
    if (input) {
        input.value = JSON.stringify(pickedPaths);
        // 第九轮 P1：原生文件对话框不产生 input 事件，程序写隐藏域必须显式派发，
        // 否则 dirty 标记与 5s 防抖 autosave 都看不到附件变更（离开页面静默丢失）。
        // notify=false 用于服务端回填：回填不是用户编辑，不能再触发一轮 autosave。
        if (notify !== false) input.dispatchEvent(new Event('input', { bubbles: true }));
    }
    const ul = document.getElementById('picked-list');
    if (!ul) return;
    ul.innerHTML = pickedPaths.map((p, i) => {
        const name = p.split(/[\\/]/).pop();
        return `<li class="att-row picked"><span class="att-clip">${MBX_IC.clip}</span>` +
               `<span class="att-name">${escapeHtml(name)}</span>` +
               `<button type="button" class="btn small" data-mbx-action="remove-picked" data-i="${i}">移除</button></li>`;
    }).join('');
}

// 已入库附件的移除：从 keep_ids 剔除（存草稿时服务端裁剪）
// --- P8 remove eml core START ---
function mbxRemoveKept(aid, btn) {
    const input = document.getElementById('keep-ids');
    try {
        const ids = JSON.parse(input.value || '[]');
        const idx = ids.indexOf(aid);
        if (idx >= 0) ids.splice(idx, 1);
        input.value = JSON.stringify(ids);
    } catch (e) {
        input.value = '[]';
    }
    // 第九轮 P1：与 renderPicked 同理，移除已入库附件必须让 dirty/autosave 感知
    input.dispatchEvent(new Event('input', { bubbles: true }));
    // 第八轮 P2-2：移除自动附加的 .eml 时，必须同时撤销「作为附件转发」意图，
    // 否则下一次 autosave 表单仍带 attach_eml_from，服务端会重新生成刚删的 .eml。
    if (btn && btn.getAttribute && btn.getAttribute('data-eml-remove') === '1') {
        const eml = document.querySelector('input[name="attach_eml_from"]');
        if (eml) eml.value = '0';
    }
    btn.closest('li').remove();
}
// --- P8 remove eml core END ---
// --- R9 attach dirty core END ---

// 保存对话框过滤器：从推荐文件名取后缀（须为 1-8 位字母数字且含字母，
// 与 Rust 侧 suffix_of 同口径）。取不到就不加 filters，交给服务端补后缀
function mbxExtFilter(filename, label) {
    const m = /\.([A-Za-z0-9]{1,8})$/.exec(filename || '');
    if (!m || !/[A-Za-z]/.test(m[1])) return undefined;
    return [{ name: label, extensions: [m[1].toLowerCase()] }];
}

// ---------- 详情页：附件另存为（dialog 选保存路径 → htmx POST） ----------
// 请求护栏（M5 防抖审计）：在途期间重复点击忽略
let mbxSaveBusy = false;

async function mbxSaveAttachment(emailId, attachId, filename) {
    if (mbxSaveBusy) return;
    mbxSaveBusy = true;
    try {
        const dest = await window.__TAURI__.dialog.save({
            defaultPath: filename,
            filters: mbxExtFilter(filename, '附件')
        });
        if (!dest) return;
        await htmx.ajax('POST', `/emails/${emailId}/attachments/${attachId}`, {
            target: '#toast',
            swap: 'innerHTML',
            values: { dest }
        });
    } catch (e) {
        console.error('[mbx] 保存对话框失败', e);
    } finally {
        mbxSaveBusy = false;
    }
}

// 全部另存（A4）：选目录 → 服务端逐附件落盘（同名自动加序号，不覆盖）
async function mbxSaveAllAttachments(emailId) {
    if (mbxSaveBusy) return;
    mbxSaveBusy = true;
    try {
        const dir = await window.__TAURI__.dialog.open({ directory: true });
        if (!dir) return;
        await htmx.ajax('POST', `/emails/${emailId}/attachments/all`, {
            target: '#toast',
            swap: 'innerHTML',
            values: { dest_dir: dir }
        });
    } catch (e) {
        console.error('[mbx] 全部另存失败', e);
    } finally {
        mbxSaveBusy = false;
    }
}

// 导出 .eml（B4）：选保存文件 → 服务端按库内字段重建 RFC 5322 报文写盘。
// 默认文件名为主题清洗结果（服务端已算好；空主题回落 corpmail-{id}.eml）
let mbxExportBusy = false;

async function mbxExportEml(emailId, filename) {
    if (mbxExportBusy) return;
    mbxExportBusy = true;
    try {
        const dest = await window.__TAURI__.dialog.save({
            defaultPath: filename || `corpmail-${emailId}.eml`,
            filters: [{ name: '邮件文件', extensions: ['eml'] }]
        });
        if (!dest) return;
        await htmx.ajax('POST', `/emails/${emailId}/export-eml`, {
            target: '#toast',
            swap: 'innerHTML',
            values: { dest }
        });
    } catch (e) {
        console.error('[mbx] 导出 .eml 失败', e);
    } finally {
        mbxExportBusy = false;
    }
}

// 导出 Markdown：选保存文件 → 服务端组装 front matter + 正文 + 附件清单的
// MD 写盘（供 AI 分析处理）。与 .eml 导出同一交互模式，共用防抖标志。
async function mbxExportMd(emailId, filename) {
    if (mbxExportBusy) return;
    mbxExportBusy = true;
    try {
        const dest = await window.__TAURI__.dialog.save({
            defaultPath: filename || `corpmail-${emailId}.md`,
            filters: [{ name: 'Markdown', extensions: ['md'] }]
        });
        if (!dest) return;
        await htmx.ajax('POST', `/emails/${emailId}/export-md`, {
            target: '#toast',
            swap: 'innerHTML',
            values: { dest }
        });
    } catch (e) {
        console.error('[mbx] 导出 Markdown 失败', e);
    } finally {
        mbxExportBusy = false;
    }
}

// --- A4 migration modal core START ---
// （本锚点供 e2e/unit/migration-modal.test.mjs 在 Node vm 中原样执行：
//  全局状态 + mbxMoveDataDir + 模态开/停/关闭/看门狗/监听/进度/确认链路）
// 数据目录迁移（M5 后台化）：系统对话框选目录 → POST 启动后台迁移（协议回调秒回，
// 不再同步跑 VACUUM/附件复制阻塞前端）→ 弹阻塞进度模态，经 __TAURI__.event 收
// 进度/结果。迁移完成由后端自动退出，用户重开即用新目录。
// 请求护栏（防抖）：弹窗+请求全程只允许一次在途。
let mbxMoveBusy = false;
let mbxMigUnlisten = null;
// R10：看门狗状态（后端 panic / 目标目录卡死时前端没有任何事件可等）
let mbxMigWatchdog = null;
let mbxMigLastEvent = 0;
// 最近一次进度事件的阶段：看门狗按阶段取不同阈值（快照期阻塞、无事件可发）
let mbxMigPhase = '';
// P1-1（R21）：失败终态。看门狗超时但后台仍在跑时，迟到的 migration-progress
// 不得再收起「重试/返回」出口，也不得用「正在迁移…」覆盖失败文案。
let mbxMigFailed = false;
// 阈值常量与看门狗实现见下方 C19 watchdog core（可被 Node vm 单独执行做行为测试）

/// 页面内确认的 Promise 包装（WKWebView 无原生 confirm）：迁移后果最重
/// （冻结全库写入 + 完成后自动重启），选完目录后必须先确认再发起。
function mbxConfirmAsync(message, okLabel) {
    return new Promise(function (resolve) {
        mbxConfirmLeave(
            message,
            function () { resolve(true); },
            okLabel || '确认迁移',
            '取消',
            function () { resolve(false); } // 取消必须 resolve，不能悬空 Promise
        );
    });
}

async function mbxMoveDataDir() {
    if (mbxMoveBusy) return;
    mbxMoveBusy = true;
    try {
        const dir = await window.__TAURI__.dialog.open({ directory: true });
        if (!dir) return;
        const oldDir = (document.querySelector('.dir-path') || {}).textContent || '';
        const ok = await mbxConfirmAsync(
            '将把数据库与附件从\n' + oldDir + '\n迁移到\n' + dir
                + '\n\n迁移期间无法读写邮件，完成后应用会自动重启。确认继续？',
            '确认迁移'
        );
        if (!ok) return;
        // A10：先强制把撰写页内容落进旧库。冻结位在下面这个 POST 的协议线程里
        // 置位，此后 /compose/autosave 全被 409；迁移完成 1.5s 自动退出，
        // 没落库的内容会随进程消失。flush 失败一律取消迁移，不静默放行。
        const flushed = await mbxFlushComposeDraft();
        const allowed = mbxMigAfterFlush(flushed, {
            proceed: function () { return true; },
            cancel: function () {
                mbxToast('草稿保存失败，已取消迁移（避免未保存内容丢失）', 'err', 8000);
                return false;
            }
        });
        if (!allowed) return;
        // 先弹模态并注册事件监听（避免后台完成事件在监听前发出被丢）
        mbxMigOpen();
        await mbxMigListen();
        const res = await fetch('/settings/storage/move', {
            method: 'POST',
            headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
            body: new URLSearchParams({ dest: dir }).toString(),
        });
        const text = await res.text();
        if (res.ok && res.headers.get('X-CorpMail-Migration') === 'background') {
            // 生产后台分支：模态继续等 migration-progress / done / error 事件
            return;
        }
        if (res.ok && mbxMigApplyPane(text)) {
            // 同步完成（未注入 executor）或启动校验失败：后端已回完整存储 pane，
            // 结果/错误都在 pane 里，替换后关闭模态，不留悬挂的阻塞遮罩
            mbxMigCloseModal();
            return;
        }
        // A4：失败先 abort（停看门狗/解绑/复位/释放焦点陷阱），再写失败文案——
        // 顺序不能反：ShowError 只改文案不清状态，遗留看门狗 30 分钟后会把
        // 409 覆盖成「仍在启动」确认态
        mbxMigAbort();
        // 409（冻结期）等非 2xx：纯文本提示，走失败态 + 「返回」
        mbxMigShowError(res.ok ? '迁移结果无法显示，请刷新存储页确认'
            : (text.trim() || ('HTTP ' + res.status)));
    } catch (e) {
        console.error('[mbx] 迁移启动失败', e);
        mbxMigAbort();
        mbxMigShowError('迁移启动失败：' + (e && e.message ? e.message : e));
    } finally {
        mbxMoveBusy = false;
    }
}

// 把后端返回的存储 pane 片段替换进页面（fetch 不经 htmx，需手动 process 新节点）
function mbxMigApplyPane(html) {
    const old = document.getElementById('settings-pane');
    if (!old || !html || !html.trim()) return false;
    const tpl = document.createElement('template');
    tpl.innerHTML = html.trim();
    const next = tpl.content.firstElementChild;
    if (!next) return false;
    old.replaceWith(next);
    if (window.htmx && typeof window.htmx.process === 'function') window.htmx.process(next);
    // A12：fetch 换入的 pane 不经 htmx 生命周期，change 检测的 rebaselineAll
    // 只听 htmx:afterSettle——不派发的话换入的 storage pane 没有基线，
    // 保存按钮恒可点、改值后离开确认被跳过。detail.target 对齐 htmx 事件形状
    next.dispatchEvent(new CustomEvent('htmx:afterSettle', {
        bubbles: true, detail: { target: next }
    }));
    return true;
}

// ---------- 迁移阻塞进度模态 ----------
// 迁移期间全屏遮罩 + 居中卡片 + 进度条；无关闭按钮（用户只能等待），
// 完成由后端自动退出；失败才出现「返回」；快照超时时额外给「继续等待」（R10 收紧）。
// CSP 禁内联脚本，交互走 data-mbx-action 委托。
function mbxMigOpen() {
    let mask = document.getElementById('migrate-mask');
    if (!mask) {
        mask = document.createElement('div');
        mask.id = 'migrate-mask';
        mask.className = 'migrate-mask';
        mask.innerHTML = '<div class="migrate-card" role="alertdialog" aria-modal="true" tabindex="-1">'
            + '<div class="migrate-title">数据迁移</div>'
            + '<div class="migrate-bar"><div class="migrate-bar-fill" id="migrate-bar"></div></div>'
            + '<div class="migrate-detail" id="migrate-detail">准备迁移…</div>'
            + '<div class="migrate-actions">'
            + '<button type="button" class="btn" data-mbx-action="migration-keep-waiting" hidden>继续等待</button>'
            + '<button type="button" class="btn" data-mbx-action="migration-retry" hidden>重新选择目录并重试</button>'
            + '<button type="button" class="btn" data-mbx-action="migration-close" hidden>返回</button>'
            + '</div>'
            + '</div>';
        document.body.appendChild(mask);
    }
    // R11：复用旧 DOM 必须复位失败态，否则二次发起时会带着上一轮的错误文案、
    // 进度条与「返回」按钮进场——用户以为还在失败态，一点就把正在跑的迁移遮罩关掉
    var bar = document.getElementById('migrate-bar');
    if (bar) bar.style.width = '0%';
    var detail = document.getElementById('migrate-detail');
    if (detail) detail.textContent = '准备迁移…';
    mbxMigFailed = false;
    mbxMigHideActions();
    mask.hidden = false;
    mask.__mbxRelease = mbxModalOpen(mask, mask.querySelector('.migrate-card'));
}

// 更新进度条（0-100）+ 阶段文案
function mbxMigSet(pct, detail) {
    var bar = document.getElementById('migrate-bar');
    if (bar) bar.style.width = Math.max(0, Math.min(100, pct)) + '%';
    var d = document.getElementById('migrate-detail');
    if (d) d.textContent = detail;
}

// 阶段 → 进度百分比（VACUUM 无精确进度：快照给固定段，附件按文件数）。
// R17：不再映射 phase==='done'——后端从不 emit 该阶段（只有 attach/snapshot/
// attachments/pointer），100% 由 migration-done 处理器直接写入
function mbxMigPhasePct(p) {
    var t = p && p.files_total ? p.files_total : 0;
    var d = p && p.files_done ? p.files_done : 0;
    switch (p && p.phase) {
        case 'attach': return 5;
        case 'snapshot': return 40;
        case 'attachments': return t ? 40 + Math.round(d / t * 50) : 60;
        case 'pointer': return 90;
        default: return 0;
    }
}

// --- C19 watchdog core START ---
// 下面这一段不碰 DOM，e2e/unit/migration-watchdog.test.mjs 用 Node vm 直接执行，
// 以假时钟 + 手动驱动 setInterval 做行为测试（静态字符串断言挡不住阈值改坏）。
// 无进展阈值：附件复制期间进度事件最密，60s 一条都没到说明线程已卡死
const MBX_MIG_STALL_MS = 60000;
// 快照阶段（VACUUM INTO）是**一次性阻塞调用、期间零事件**：GB 级库几十秒到
// 几分钟都属正常；机械盘 / 网络盘写入过慢时甚至远超常速估计。放宽到 30 分钟，
// 且到点不直接判死——先提醒用户，由用户决定是否继续等（见 mbxMigPromptStall）
const MBX_MIG_SNAPSHOT_STALL_MS = 1800000;

// 超时决策：null=继续等，'prompt'=启动/快照阶段交用户决定，'fail'=其余阶段判死。
// starting（C9）：后台线程刚 spawn，validate_data_dir 的 create_dir_all / recover /
// 写探针都在第一条 attach 之前，慢盘上这段零事件窗口与快照同样可能超过 30 分钟。
function mbxMigStallDecision(phase, elapsedMs) {
    if (phase === 'starting' || phase === 'snapshot') {
        return elapsedMs >= MBX_MIG_SNAPSHOT_STALL_MS ? 'prompt' : null;
    }
    return elapsedMs >= MBX_MIG_STALL_MS ? 'fail' : null;
}

// 停止无进展看门狗（关闭模态 / 收到终态事件时调用）
function mbxMigStopWatchdog() {
    if (mbxMigWatchdog) {
        clearInterval(mbxMigWatchdog);
        mbxMigWatchdog = null;
    }
}

// 起看门狗（首次注册与「继续等待」复用同一段逻辑）
function mbxMigStartWatchdog() {
    mbxMigStopWatchdog();
    mbxMigWatchdog = setInterval(function () {
        var action = mbxMigStallDecision(mbxMigPhase, Date.now() - mbxMigLastEvent);
        if (!action) return;
        mbxMigStopWatchdog();
        if (action === 'prompt') {
            mbxMigPromptStall();
        } else {
            mbxMigShowError('长时间无进展，可能目标目录不可写或网络盘已断开。\n\n'
                + '可点「返回」关闭本窗口后重试；后台迁移不会因此中止，若稍后成功应用会自动重启。', true);
        }
    }, 1000);
}
// --- C19 watchdog core END ---

// --- A4 migration abort core START ---
// 迁移启动失败态的统一清理：停看门狗 + 解绑 Tauri 事件监听 + 复位阶段状态 +
// 释放焦点陷阱（幂等）。不隐藏遮罩——失败文案留在屏上由 mbxMigShowError 接管
// （「返回」按钮仍走 migration-close → mbxMigCloseModal）。此前 409 / fetch
// 异常 / pane 应用失败三条分支只改文案不清理：看门狗按 starting 阶段跑满
// 30 分钟后把 409 文案覆盖成「仍在启动（是否继续等待）」，用户点继续等待
// 即永久等一个从未启动的迁移；且定时器/监听/焦点陷阱全部泄漏。
function mbxMigAbort() {
    mbxMigStopWatchdog();
    if (mbxMigUnlisten) {
        try { mbxMigUnlisten(); } catch (e) { /* 已解绑 */ }
        mbxMigUnlisten = null;
    }
    mbxMigPhase = '';
    mbxMigLastEvent = 0;
    var mask = document.getElementById('migrate-mask');
    if (mask && typeof mask.__mbxRelease === 'function') mask.__mbxRelease();
}
// --- A4 migration abort core END ---

// C4：终态统一收起两个动作按钮。旧实现只在 migration-progress 收起「继续等待」，
// done / error 后确认态按钮仍在：错误态点它会把错误文案覆盖成「继续等待…」并
// 重启 30 分钟看门狗，把已终止的线程伪装成仍在跑。
function mbxMigHideActions() {
    var mask = document.getElementById('migrate-mask');
    var keep = mask && mask.querySelector('[data-mbx-action="migration-keep-waiting"]');
    if (keep) keep.hidden = true;
    var retry = mask && mask.querySelector('[data-mbx-action="migration-retry"]');
    if (retry) retry.hidden = true;
    var back = mask && mask.querySelector('[data-mbx-action="migration-close"]');
    if (back) back.hidden = true;
}

// 失败态：显示错误 + 「重新选择目录并重试」「返回」按钮（隐藏模式，用户可
// 就地重试或关回存储页）。重试按钮只在失败态露出，确认/进行中一律收起。
// bgStillRunning=true（看门狗超时）：后台迁移并未中止，重试必然撞后端
// migration_in_progress() 的 409——此态只留「返回」出口，不露「重试」。
// 后端 migration-error 终态不传该参，仍保留就地重试。
function mbxMigShowError(msg, bgStillRunning) {
    // P1-1（R21）：进入失败终态即解绑监听 + 停看门狗 + 释放焦点陷阱。
    // 此前 error 分支与看门狗 fail 只停表不摘监听，后台残留 progress 到达时
    // 会调 mbxMigHideActions() 把三枚按钮全收起，看门狗已停 → 无出口可点。
    mbxMigAbort();
    mbxMigFailed = true;
    mbxMigHideActions();
    var mask = document.getElementById('migrate-mask');
    var d = document.getElementById('migrate-detail');
    if (d) d.textContent = msg || '迁移失败，请重试';
    var retry = mask && mask.querySelector('[data-mbx-action="migration-retry"]');
    if (retry) retry.hidden = !!bgStillRunning;
    var btn = mask && mask.querySelector('[data-mbx-action="migration-close"]');
    if (btn) btn.hidden = false;
}

// 关闭迁移模态（data-mbx-action=migration-close）：释放焦点陷阱 + 解除监听。
// R11：先解绑再判遮罩——早退在前会让「遮罩已被移除」时监听永久泄漏
function mbxMigCloseModal() {
    mbxMigStopWatchdog();
    if (mbxMigUnlisten) {
        try { mbxMigUnlisten(); } catch (e) { /* 已解绑 */ }
        mbxMigUnlisten = null;
    }
    var mask = document.getElementById('migrate-mask');
    if (!mask) return;
    if (typeof mask.__mbxRelease === 'function') mask.__mbxRelease();
    mask.hidden = true;
}

// 注册迁移事件监听（返回 Promise 就绪，避免 done 在监听前被丢）。
// unlisten 收集器在首个 await 之前就挂到全局：注册中途抛错也能解绑已注册的那几个。
async function mbxMigListen() {
    if (mbxMigUnlisten) return;
    const unlist = [];
    mbxMigUnlisten = function () { unlist.forEach(function (f) { if (f) f(); }); };
    var add = function (name, fn) {
        return window.__TAURI__.event.listen(name, function (e) {
            try { fn(e); } catch (err) { console.error('[mbx] 迁移事件处理失败', err); }
        }).then(function (f) { unlist.push(f); });
    };
    await add('migration-progress', function (e) {
        // P1-1（R21）：失败终态后到达的迟到 progress 一律忽略——不能收起
        // 「重试/返回」出口，也不能把失败文案覆盖成「正在迁移…」。
        if (mbxMigFailed) return;
        mbxMigLastEvent = Date.now();
        var p = e.payload || {};
        mbxMigPhase = p.phase || '';
        // 阶段推进说明快照已过：所有动作按钮收起（确认态按钮此时已失效），
        // 避免误点重启计时或关掉正在跑的迁移遮罩。失败终态已在上方拦掉。
        mbxMigHideActions();
        mbxMigSet(mbxMigPhasePct(p), p.detail || '正在迁移…');
    });
    await add('migration-done', function (e) {
        // R30：与 progress 同口径——失败终态后到达的迟到 done 不得把失败
        // 文案覆盖成成功、更不得收起「重试/返回」出口（exit 未生效时是唯一出路）。
        if (mbxMigFailed) return;
        // R10：拿到终态就不再看门狗（应用随后自动退出）
        mbxMigStopWatchdog();
        // C4：成功态不留任何出口，别把确认态的「继续等待 / 返回」挂在 100% 上
        mbxMigHideActions();
        // A11：渲染后端完整成功文案（新目录路径、旧备份可删），别丢掉 payload
        var msg = (e && typeof e.payload === 'string' && e.payload.trim())
            ? e.payload.trim()
            : '数据迁移已完成';
        // A10：exit 未生效时给手动重启兜底，避免永久停在 100% 的冻结态
        mbxMigSet(100, msg + '\n\n应用即将自动退出；若窗口未关闭，请手动重启后使用新目录。');
    });
    await add('migration-error', function (e) {
        mbxMigLastEvent = Date.now();
        mbxMigStopWatchdog();
        mbxMigShowError(typeof e.payload === 'string' ? e.payload : '迁移失败，请重试');
    });
    // R10：看门狗——后端线程 panic（旧实现只有 let _ = emit 的 Err 分支兜不住）
    // 或目标目录是不可靠挂载（SMB/休眠中 USB）时，fs::copy 会在内核里无限阻塞，
    // 前端一条事件都收不到，模态永久停在最后一帧。超时后：
    //   快照阶段 → 只提醒不判死（磁盘过慢属正常），由用户决定是否再等 30 分钟；
    //   其余阶段 → 切失败态并允许关闭（关闭只关窗口，后台线程仍在跑，文案写清）
    mbxMigLastEvent = Date.now();
    // C9：尚未收到任何进度事件前处于启动宽限期，不按 60s 判死
    mbxMigPhase = 'starting';
    mbxMigStartWatchdog();
}

// 起看门狗（实现见上方 C19 watchdog core；首次注册与「继续等待」共用）

// 快照超时的确认态（非失败）：VACUUM 写慢盘可能远超 30 分钟，到点先问用户。
// 两个出口：继续等待（再等一个完整窗口）/ 返回（关窗口，后台不中止）
function mbxMigPromptStall() {
    var d = document.getElementById('migrate-detail');
    var what = mbxMigPhase === 'starting'
        ? '目标目录校验已连续运行超过 30 分钟（磁盘响应可能很慢），后台迁移仍在启动阶段。'
        : '数据库快照已连续运行超过 30 分钟，目标磁盘写入可能较慢。';
    if (d) d.textContent = what + '\n\n'
        + '后台迁移仍在进行，关闭窗口不会中止。\n'
        + '是否继续等待下一个 30 分钟？';
    var mask = document.getElementById('migrate-mask');
    var keep = mask && mask.querySelector('[data-mbx-action="migration-keep-waiting"]');
    if (keep) keep.hidden = false;
    var back = mask && mask.querySelector('[data-mbx-action="migration-close"]');
    if (back) back.hidden = false;
}

// 「继续等待」：复位计时、收起提醒按钮并重启看门狗（30 分钟后再问一次）
function mbxMigKeepWaiting() {
    var d = document.getElementById('migrate-detail');
    if (d) d.textContent = '继续等待…（快照阶段可能持续较久）';
    var mask = document.getElementById('migrate-mask');
    var keep = mask && mask.querySelector('[data-mbx-action="migration-keep-waiting"]');
    if (keep) keep.hidden = true;
    mbxMigLastEvent = Date.now();
    mbxMigStartWatchdog();
}
// --- A4 migration modal core END ---

// 向导页数据目录选择（与设置·存储页 mbxMoveDataDir 同源，仅选目录不迁移——
// 迁移由向导保存时按表单值处理）：选中后写回表单 input，用户仍可手改
async function mbxPickSetupDir(btn) {
    try {
        const dir = await window.__TAURI__.dialog.open({ directory: true });
        if (!dir) return;
        const input = btn.closest('.port-row')?.querySelector('input[name="data_dir"]');
        if (input) input.value = dir;
    } catch (e) {
        console.error('[mbx] 打开目录对话框失败', e);
    }
}

// 打印邮件（B5）：@media print 只保留信头/正文/附件清单，系统对话框由 WebView 弹出
function mbxPrintEmail() {
    window.print();
}

// 附件预览（M5）：img / pdf / text 三类内嵌渲染
// text 类服务端强制 text/plain 返回（防 text/html 脚本执行），前端 pre 渲染

// --- A5 preview dispatch core START ---
// （锚点供 e2e/unit/preview-dispatch.test.mjs 在 Node vm 中执行跨类型代次逻辑）
// A5：text 预览的代次令牌（office 分支另有 office-preview.js 内部的 state.seq；
// text 分支的 fetch 不经过那套状态，需要本侧独立的代次）
let mbxPreviewSeq = 0;

function mbxPreviewAttachment(url, kind, name) {
    const modal = document.getElementById('preview-modal');
    const body = document.getElementById('pm-body');
    const nameEl = document.getElementById('pm-name');
    if (!modal || !body) return;
    // 复查 R2：入口对**所有 kind**统一换代次。Office 分支的异步由
    // office-preview.js 的 state.seq 管，但本侧 text fetch 不经过那套状态——
    // 若只在 text 分支递增，慢 text A 在途时切到 Office B（只调 mbxOfficeReset），
    // 本侧令牌不变，A 的迟到响应会把文本塞进 B 的面板（跨类型错配）
    const my = ++mbxPreviewSeq;
    // 每次打开先复位 Office 专用状态（宽版面板/工具栏/渲染实例）
    if (window.mbxOfficeReset) window.mbxOfficeReset();
    if (nameEl) nameEl.textContent = name;
    body.innerHTML = '';
    if (kind === 'docx' || kind === 'xlsx' || kind === 'pptx' || kind === 'xls') {
        if (window.mbxPreviewOffice) {
            window.mbxPreviewOffice(url, kind, name);
        } else {
            body.textContent = '预览组件未加载，请重启应用后重试。';
        }
        modal.hidden = false;
        mbxPreviewTrap(modal);
        return;
    }
    if (kind === 'img') {
        const img = document.createElement('img');
        img.src = url;
        img.alt = name;
        body.appendChild(img);
    } else if (kind === 'pdf') {
        const frame = document.createElement('iframe');
        frame.src = url;
        frame.title = name;
        // R16 P2：与 Office 预览同口径——同源 PDF iframe 默认可触达
        // window.__TAURI__，crafted PDF 的 JS/URI 动作是纵深防御缺口。
        // sandbox 不给 allow-scripts（PDF 阅读器不需要脚本），并禁用 referrer。
        frame.setAttribute('sandbox', '');
        frame.setAttribute('referrerpolicy', 'no-referrer');
        body.appendChild(frame);
    } else if (kind === 'text') {
        // A5/R2：代次已在入口对全部 kind 递增。慢 text 请求完成后若用户
        // 已切到别的附件（含 Office），直接丢弃——不把旧内容追加进新面板、
        // 也不把旧错误写进新面板
        fetch(url)
            .then(r => r.ok ? r.text() : Promise.reject(new Error('HTTP ' + r.status)))
            .then(t => {
                if (my !== mbxPreviewSeq) return; // A5：过期响应丢弃
                const pre = document.createElement('pre');
                pre.className = 'pm-text';
                pre.textContent = t;
                body.appendChild(pre);
            })
            .catch(() => {
                if (my !== mbxPreviewSeq) return; // A5：过期错误丢弃
                body.textContent = '预览加载失败';
            });
    } else {
        // 未支持内嵌预览的格式：统一给出可预期反馈（M5 验收反馈）
        const tip = document.createElement('div');
        tip.className = 'pm-unsupported';
        tip.textContent = '该格式暂不支持内嵌预览，请使用"另存为"后用系统应用打开。';
        body.appendChild(tip);
    }
    modal.hidden = false;
    mbxPreviewTrap(modal);
}
// --- A5 preview dispatch core END ---

// 预览模态的焦点陷阱（R51/R80）：只在面板内循环（遮罩不可聚焦），
// 关闭时由 mbxClosePreview 释放，焦点回到打开前的元素
function mbxPreviewTrap(modal) {
    var panel = modal.querySelector('.pm-panel');
    if (!panel) return;
    if (modal.dataset.mbxTrap === '1') return; // 已开着：不重复加
    modal.__mbxRelease = mbxModalOpen(modal, panel);
}

// --- P5 preview close core START ---
function mbxClosePreview() {
    const modal = document.getElementById('preview-modal');
    if (!modal) return;
    // 复查五 P3-1：关闭同样是一次「预览代次更替」——否则慢 text 请求在关闭后
    // 迟到，my===mbxPreviewSeq 仍成立，会把 <pre> 塞回已清空的隐藏面板。
    if (typeof mbxPreviewSeq === 'number') mbxPreviewSeq++;
    if (window.mbxOfficeReset) window.mbxOfficeReset();
    if (modal.__mbxRelease) { modal.__mbxRelease(); modal.__mbxRelease = null; }
    modal.hidden = true;
    const body = document.getElementById('pm-body');
    if (body) body.innerHTML = '';  // 释放 img/iframe 资源
}
// --- P5 preview close core END ---

// --- P7 esc preview core START ---
// Esc 关闭预览（第七轮 P2-4）：仅当预览确实打开时才消费事件。必须
// stopImmediatePropagation——快捷键模块也在 document 上监听 Esc 返回列表，
// 且注册在后；若先关掉 modal（hidden=true），后一个 handler 读到
// previewOpen=false 就会连退一层，丢失阅读位置。
function mbxPreviewEsc(ev) {
    if (ev.key !== 'Escape') return;
    var modal = document.getElementById('preview-modal');
    if (!modal || modal.hidden) return;
    if (typeof ev.stopImmediatePropagation === 'function') ev.stopImmediatePropagation();
    mbxClosePreview();
}
document.addEventListener('keydown', mbxPreviewEsc);
// --- P7 esc preview core END ---

// ---------- data-mbx-action 委托（审计 R7：CSP 落地前置） ----------
// CSP `script-src 'self'` 会把模板里的 on* 属性整体拦掉（含 JS 用 innerHTML
// 拼出来的），所以属性事件全部改为声明式 data-mbx-action + data-* 参数，
// 在这里统一分发。参数一律取自 data-*（HTML 自动转义），不再把用户可影响的
// 字符串拼进脚本上下文。
document.addEventListener('click', function (ev) {
    var el = ev.target.closest('[data-mbx-action]');
    if (!el) return;
    var act = el.getAttribute('data-mbx-action');
    var d = el.dataset;
    switch (act) {
        case 'close-preview': mbxClosePreview(); break;
        case 'upgrade-html': mbxUpgradeHtml(); break;
        case 'pick-attachments': mbxPickAttachments(); break;
        case 'remove-picked': mbxRemovePicked(Number(d.i)); break;
        case 'remove-kept': mbxRemoveKept(Number(d.id), el); break;
        case 'preview-attachment': mbxPreviewAttachment(d.url, d.kind, d.name); break;
        case 'export-eml': mbxExportEml(Number(d.id), d.name); break;
        case 'export-md': mbxExportMd(Number(d.id), d.name); break;
        case 'print-email': mbxPrintEmail(); break;
        case 'save-all-attachments': mbxSaveAllAttachments(Number(d.id)); break;
        case 'save-attachment': mbxSaveAttachment(Number(d.id), Number(d.aid), d.name); break;
        case 'move-data-dir': mbxMoveDataDir(); break;
        case 'migration-close': mbxMigCloseModal(); break;
        case 'migration-keep-waiting': mbxMigKeepWaiting(); break;
        case 'migration-retry':
            // 失败态就地重试：先关遮罩解绑监听/释放焦点，再走原始入口
            // 重新选目录。不直接复用上次目录——失败可能正是目标不可写，
            // 且看门狗超时场景后台线程仍在跑（文案已提示），需重新决策。
            mbxMigCloseModal();
            mbxMoveDataDir();
            break;
        case 'pick-setup-dir': mbxPickSetupDir(el); break;
        case 'toggle-hidden': {
            // 开关按钮：翻转自身 .on，并把对应 hidden input 写成 on/off 值
            var on = el.classList.toggle('on');
            var target = document.getElementById(d.target || '');
            if (target) target.value = on ? (d.on || '1') : (d.off || '0');
            break;
        }
        default: break;
    }
});

// 下拉选择即提交（每页条数/排序/联系人筛选）：等价于原来的 onchange="this.form.submit()"
document.addEventListener('change', function (ev) {
    var el = ev.target.closest('[data-mbx-action="submit-form"]');
    if (el && el.form) el.form.submit();
});


// 读信页操作下拉（R2/批次二）：回复▾ split 与 ⋯ 菜单
// 事件委托：点 ▾/⋯ 切换菜单；点菜单项后收起；Esc/点击外部关闭
document.addEventListener('click', ev => {
    const toggle = ev.target.closest('[data-split-toggle]');
    if (toggle) {
        const split = toggle.closest('.split');
        const menu = split && split.querySelector('.split-menu');
        if (menu) menu.hidden = !menu.hidden;
        ev.stopPropagation();
        return;
    }
    // 点击菜单项（链接/按钮）后收起当前打开的菜单
    if (ev.target.closest('.split-menu a, .split-menu button')) {
        const menu = ev.target.closest('.split-menu');
        if (menu) menu.hidden = true;
    } else {
        document.querySelectorAll('.split-menu:not([hidden])').forEach(m => { m.hidden = true; });
    }
});

// Esc 同时收起展开中的操作菜单
// --- P8 split-menu esc core START ---
document.addEventListener('keydown', ev => {
    if (ev.key === 'Escape') {
        // 第八轮 P3-2：确实收起了菜单时阻断传播，避免快捷键模块随后
        // back.click() 连带退回列表（预览 Esc 已同口径处理，此路径此前遗漏）。
        // 没有展开菜单时放行，保留 Esc 返回列表的既有语义。
        var open = document.querySelectorAll('.split-menu:not([hidden])');
        if (open.length > 0) {
            open.forEach(m => { m.hidden = true; });
            if (typeof ev.stopImmediatePropagation === 'function') ev.stopImmediatePropagation();
        }
    }
});
// --- P8 split-menu esc core END ---

// ---------- 收取状态：按钮/设置入口禁用 + 完成后局部刷新 ----------
// 状态片段轮询（收取中 2s / 空闲 10s）只更新自身文字；后台收取结束时服务端
// 下发一次 HX-Trigger 事件 mbx:fetchDone，由此按当前页面做定向局部刷新。
// 不做整页 location.reload()：Tauri 自定义协议下 reload 行为不稳定，
// 且会丢失正在撰写的草稿与阅读位置。
// data-running 标记由状态片段下发：收取中（含后台定时收取）禁用「收取新邮件」
// 按钮与侧栏设置入口（避免拉取中误入设置改范围/重拉等造成竞态）。
function mbxSyncFetchButton() {
    const status = document.getElementById('fetch-status');
    const running = !!(status && status.getAttribute('data-running') === 'true');
    const btn = document.getElementById('fetch-btn');
    if (btn) btn.disabled = running;
    const gear = document.querySelector('a.settings-entry');
    if (gear) {
        gear.classList.toggle('disabled', running);
        gear.title = running ? '收取中，完成后可进入设置' : '设置';
    }
}
// click 兜底：即使 focus/键盘等绕过 pointer-events，仍阻止 disabled 齿轮跳转
document.body.addEventListener('click', ev => {
    const gear = ev.target.closest('a.settings-entry');
    if (gear && gear.classList.contains('disabled')) ev.preventDefault();
});
document.body.addEventListener('htmx:afterSwap', mbxSyncFetchButton);
document.addEventListener('DOMContentLoaded', mbxSyncFetchButton);

// ---------- 设置·收件同步：「重新拉取」仅在首次拉取范围变化时出现 ----------
// 服务端把已保存范围写在 data-first-fetch-initial；单选变化与之不一致才
// 显示按钮（防误触全量重拉）。保存/重拉返回的新片段经 afterSwap 重新校准。
function mbxRefetchToggle() {
    const row = document.querySelector('[data-first-fetch-initial]');
    const btn = document.getElementById('refetch-row');
    if (!row || !btn) return;
    const sel = row.querySelector('input[name="first_fetch_days"]:checked');
    btn.hidden = !sel || sel.value === row.dataset.firstFetchInitial;
}
document.body.addEventListener('change', ev => {
    if (ev.target && ev.target.name === 'first_fetch_days') mbxRefetchToggle();
});
document.body.addEventListener('htmx:afterSwap', mbxRefetchToggle);
document.addEventListener('DOMContentLoaded', mbxRefetchToggle);

// 列表行定向刷新（R41）：只换 #mail-list 与顶栏计数，顶栏搜索框/高级筛选
// 面板/每页选择器一律不动。整段换 #list-area 会把「输入了但没提交」的搜索词、
// 光标位置、已展开的高级面板全部抹掉——后台收取完成时用户正在打字就会被清空。
// --- C15 list refresh core START ---
// R24：刷新代次——快速连点侧栏/搜索时，慢响应后到会覆盖新筛选结果。
// 每次刷新 ++seq，只有最后一次的响应允许更新 DOM 与派发重建事件。
var mbxRefreshSeq = 0;
var MBX_REFRESH_SEQ_HEADER = 'X-CorpMail-Refresh-Seq';
var mbxRefreshSwapGuardBound = false;
// 代次只写在 `.then()` 里不够：htmx 在 Promise resolve **之前**已经把旧响应
// swap 进 DOM。必须在 beforeSwap 阶段就把过期响应挡掉，否则用户看到的是旧
// 筛选结果，即使后续不再同步 total/勾选也无法恢复。
function mbxRefreshBeforeSwap(evt) {
    var d = evt.detail || {};
    var cfg = d.requestConfig || {};
    var headers = cfg.headers || {};
    var seq = Number(headers[MBX_REFRESH_SEQ_HEADER]
        || headers[MBX_REFRESH_SEQ_HEADER.toLowerCase()] || 0);
    if (seq > 0 && seq !== mbxRefreshSeq) d.shouldSwap = false;
}
function mbxRefreshBindSwapGuard() {
    if (mbxRefreshSwapGuardBound || !document.body || !document.body.addEventListener) return;
    document.body.addEventListener('htmx:beforeSwap', mbxRefreshBeforeSwap);
    mbxRefreshSwapGuardBound = true;
}
// C15 core（纯函数 + 刷新入口，供 e2e/unit/list-refresh.test.mjs 用 Node vm 驱动）：
// ① 刷新 URL 必须带上「输入了但没提交」的搜索词，否则框里有词、列表却是全部邮件；
//    同时清掉 URL 里已过期的 q，避免框已清空仍按旧词过滤。
function mbxRefreshQuery(locationSearch, typed) {
    var params = new URLSearchParams(locationSearch || '');
    var q = (typed || '').trim();
    if (q) params.set('q', q); else params.delete('q');
    var s = params.toString();
    return s ? '?' + s : '';
}

// ② 行片段整体换入后，按当前状态机算出每一行该不该勾选。
//    ids 模式：只保留仍在本页的 id（新到的邮件不得被自动选中）；
//    all 模式：全选但排除 exclude 里的 id。
function mbxSelectionPlan(stateBox, rowIds) {
    if (stateBox.mode === 'all') {
        return rowIds.map(function (id) { return stateBox.exclude.indexOf(id) < 0; });
    }
    var keep = {};
    stateBox.ids.forEach(function (id) { keep[id] = true; });
    return rowIds.map(function (id) { return !!keep[id]; });
}

// --- B10 batch selection core START ---
// 第六轮测试护栏：跨页全选（mode='all'）的计数与提交参数此前零覆盖。
// 抽成纯函数，vm 单测正向断言 total-exclude 与 select_all/exclude_ids 形态。
function mbxBatchSelectedCount(stateBox) {
    if (stateBox.mode === 'all') {
        return Math.max(stateBox.total - stateBox.exclude.length, 0);
    }
    return stateBox.ids.length;
}

/** 把当前选择状态写入批量提交参数（ids 模式或 select_all 模式）。 */
function mbxBatchSelectionParams(stateBox, params) {
    if (stateBox.mode === 'all') {
        params.set('select_all', '1');
        params.set('exclude_ids', JSON.stringify(stateBox.exclude));
    } else {
        params.set('ids', JSON.stringify(stateBox.ids));
    }
    return params;
}
// --- B10 batch selection core END ---

function mbxRefreshList() {
    if (!document.getElementById('list-area')) return;
    mbxRefreshBindSwapGuard();
    // R24：递增代次，闭包只认自己的序号——过期响应不得改 DOM/派发事件
    var my = ++mbxRefreshSeq;
    var box = document.querySelector('form.search input[name="q"]');
    var q = box ? (box.value || '').trim() : '';
    // 行片段不回隐藏域：批量栏的 q 必须与本次实际筛选一致，否则提交时按旧
    // 关键词作用到用户看不见的行（「已选 N 封」却无行勾选的同类问题）
    var baQ = document.getElementById('ba-q');
    if (baQ) baQ.value = q;
    var headers = {};
    headers[MBX_REFRESH_SEQ_HEADER] = String(my);
    return htmx.ajax('GET', '/list/rows' + mbxRefreshQuery(location.search, q), {
        target: '#mail-list', swap: 'outerHTML', headers: headers
    }).then(function () {
        // R24：代次不符 = 已有更新的刷新发出，本次响应作废（htmx 已 swap，
        // 但 total 同步与勾选重建不能基于旧结果执行）
        if (my !== mbxRefreshSeq) return;
        // 计数由响应里的 OOB 片段更新；批量栏跨页全选的 total 同步跟上
        var list = document.getElementById('mail-list');
        var total = document.getElementById('ba-total');
        if (list && total && list.dataset.total) total.value = list.dataset.total;
        // C15：换入后按状态机重建勾选（不重置 stateBox）
        document.body.dispatchEvent(new CustomEvent('mbx:listRowsRefreshed'));
    }).catch(function () {
        // R30：与 .then()/beforeSwap 同口径——代次不符说明已有更新的刷新
        // 成功换入，过期请求的失败不能再弹红 toast 覆盖正确结果。
        if (my !== mbxRefreshSeq) return;
        if (typeof mbxToast === 'function') {
            mbxToast('邮件列表刷新失败，请稍后重试', 'err', 6000);
        }
    });
}
// --- C15 list refresh core END ---

// --- R31 side refresh core START ---
// 侧栏（计数/高亮/状态条）定向刷新：folder 取侧栏当前高亮项，
// 非列表页（详情/撰写/设置）也不会丢上下文
// R31 P2：侧栏此前无代次守卫，两次并发刷新（后台收取完成 + 用户手动收取、
// 连续读未读）响应交错时，旧快照的迟到响应会再次 outerHTML 覆盖新计数。
// 用**独立**代次（勿复用 mbxRefreshSeq，否则侧栏递增会误伤在途列表刷新）。
var mbxSideRefreshSeq = 0;
var MBX_SIDE_SEQ_HEADER = 'X-CorpMail-Side-Seq';
var mbxSideSwapGuardBound = false;
function mbxSideBeforeSwap(evt) {
    var d = evt.detail || {};
    var cfg = d.requestConfig || {};
    var headers = cfg.headers || {};
    var seq = Number(headers[MBX_SIDE_SEQ_HEADER]
        || headers[MBX_SIDE_SEQ_HEADER.toLowerCase()] || 0);
    if (seq > 0 && seq !== mbxSideRefreshSeq) d.shouldSwap = false;
}
function mbxRefreshSide() {
    const side = document.querySelector('aside.side');
    // R32：优先读侧栏渲染时写入的 data-folder——联系人/设置/撰写页的高亮链接
    // 无 folder= 参数（href 猜会回落 inbox），必须以服务端 frame.folder 为准。
    let folder = side ? side.getAttribute('data-folder') : null;
    if (!folder) {
        const on = document.querySelector('aside.side .folder.on');
        if (on) {
            const m = /folder=([a-z]+)/.exec(on.getAttribute('href') || '');
            if (m) folder = m[1];
        }
    }
    folder = folder || 'inbox';
    if (side) {
        if (!mbxSideSwapGuardBound && document.body && document.body.addEventListener) {
            document.body.addEventListener('htmx:beforeSwap', mbxSideBeforeSwap);
            mbxSideSwapGuardBound = true;
        }
        var my = ++mbxSideRefreshSeq;
        var headers = {};
        headers[MBX_SIDE_SEQ_HEADER] = String(my);
        // A11：htmx.ajax 返回 Promise，reject（网络/协议层失败）无兜底会成为
        // unhandledRejection——与 mbxRefreshList 同形补 toast
        htmx.ajax('GET', '/side/frame?folder=' + folder, {
            target: 'aside.side', swap: 'outerHTML', headers: headers
        }).catch(function () {
            // 过期请求的失败不得覆盖新侧栏结果
            if (my !== mbxSideRefreshSeq) return;
            if (typeof mbxToast === 'function') mbxToast('侧栏刷新失败', 'err', 6000);
        });
    }
}
// --- R31 side refresh core END ---

// 后台收取完成：刷新当前页的动态区域（列表片段 + 侧栏计数），URL 与滚动位置不动
function mbxOnFetchDone() {
    // 列表页：按当前地址（含未读/外部/搜索/页码）取列表片段换入
    // 列表页（含顶栏"共 N 封"）：#list-area 存在即列表页——非列表页
    // （详情/撰写/设置）没有该容器，自动跳过，不影响正在阅读/撰写的内容
    mbxRefreshList();
    mbxRefreshSide();
}
document.body.addEventListener('mbx:fetchDone', mbxOnFetchDone);
// 详情/源码页打开即置已读（R34：POST 由模板 load 触发器发出），
// 只刷侧栏未读数——列表片段在详情页不存在，不必也不该整页刷新
document.body.addEventListener('mbx:sideRefresh', mbxRefreshSide);

// ---------- 置顶翻转（M2-1，原「星标」）：mbx:starDone 事件携带新态 ----------
// 后端 POST /emails/{id}/star 空体 + 事件头；前端按所在页面分派：
// - 列表页：置顶会重排行序 → 重拉当前列表片段换入（保持过滤/页码，
//   与收取完成同路径；侧栏计数不随置顶变，一并刷新无副作用）
// - 详情页：无重排，就地翻转按钮态（星形图标 + on 类 + aria-pressed）
document.body.addEventListener('mbx:starDone', function (ev) {
    var starred = !!(ev.detail && ev.detail.starred);
    if (document.getElementById('list-area')) {
        mbxRefreshList();
        return;
    }
    // 会话页有多枚置顶按钮：按事件携带的 id 精确匹配，旧实现取第一个
    // .star-btn 会导致点第二封翻转第一封（详情页只一枚，行为不变）。
    var id = ev.detail && ev.detail.id;
    var btn = id ? document.querySelector('.star-btn[data-mail-id="' + id + '"]')
                 : document.querySelector('.star-btn[data-mail-id]');
    if (!btn) return;
    btn.classList.toggle('on', starred);
    btn.setAttribute('aria-pressed', starred ? 'true' : 'false');
    btn.title = starred ? '取消置顶（恢复按时间排序）' : '置顶显示（列表排在最前）';
    // 详情页按钮带「置顶/已置顶」文字（列表页走上方刷新分支，不进这里）
    if (btn.textContent.indexOf('置顶') >= 0) {
        btn.innerHTML = starred ? MBX_IC.starFill + ' 已置顶' : MBX_IC.star + ' 置顶';
    } else {
        btn.innerHTML = MBX_IC.starFill;
    }
    // P1-2（R21）：会话页卡片头星标由模板按 m.starred 服务端渲染，hx-swap=none
    // 只翻按钮态，不同步徽标会出现「按钮已置顶、卡片无星」。按同一 wrapper
    // 的 .tm-head 就地插入/移除 .tm-star（详情页无 wrapper，天然跳过）。
    var wrap = btn.closest ? btn.closest('.thread-mail-wrap') : null;
    if (wrap && typeof wrap.querySelector === 'function') {
        var head = wrap.querySelector('.tm-head');
        var badge = wrap.querySelector('.tm-star');
        if (starred && !badge && head) {
            badge = document.createElement('span');
            badge.className = 'tm-star';
            badge.innerHTML = MBX_IC.starFill;
            head.appendChild(badge);
        } else if (!starred && badge && typeof badge.remove === 'function') {
            badge.remove();
        }
    }
});

// ---------- 列表页：发送后瞬时反馈（M1-6）+ 撤销发送窗口（A1） ----------
// 发送跳回列表携带 just_sent=N（compose_send 排入撤销窗口时附加）：
// - 前 8 秒：toast 显示倒计时 + 「撤销发送」（POST /undo-send 回撰写页）
// - 倒计时结束：转为"邮件发送中…"，轮询 /emails/{id}/status 至终态：
//   sent → "已发送"（ok）2.5s 后淡出；failed → 错误文案（err）停留 6s
// - 终态后刷新列表区+侧栏（复用收取完成同一刷新路径），"发送中"行落定
// - 1.2s 间隔轮询；30s 未终态（SMTP 卡顿）不再打扰，提示稍后到发件箱查看
// URL 参数即刻清除（replaceState 不触发导航），刷新页面不会重复提示
// --- P5 undo race core START ---
// 纯决策：倒计时到点（left<=0）时，撤销请求若在途（undoPending）必须让路，
// 不转 poll、不移除按钮——否则 undo 的迟到失败改到已脱离 DOM 的节点上，
// 重试入口丢失，且 poll 拿到的状态与「撤销其实已生效」相反（第六轮 P3-5）。
function mbxUndoCountdownShouldPoll(left, undoPending) {
    return left <= 0 && !undoPending;
}

/**
 * 撤销 toast 核心（依赖全部经 env 注入，Node vm 可驱动真实分支）。
 * env: { doc, htmx, fetch, setInterval, clearInterval, setTimeout, now,
 *        escapeHtml, icon, onFetchDone, toast, scheduledAt }
 * scheduledAt 为服务端 scheduled_at（epoch 秒）。R24 D8：倒计时从服务端时间
 * 起算——旧实现恒从渲染时刻起算 8s，慢渲染时后端窗口尚在，按钮却提前失效。
 * 无 scheduledAt（旧链接/单测）时回退 8s 口径。
 */
function mbxUndoToastCore(id, env) {
    var doc = env.doc;
    var UNDO_SECS = 8;
    var started = env.now();
    var left;
    if (env.scheduledAt && env.scheduledAt > 0) {
        // 后端窗口 9s，前端按服务端 scheduled_at 算剩余（含已流逝的渲染时间）。
        // 下限 0：慢到窗口已过时不再显示负数。
        left = Math.max(0, Math.ceil(env.scheduledAt - started / 1000));
    } else {
        left = UNDO_SECS;
    }
    var undoPending = false;
    var undoSeq = 0;
    var pollStarted = false;
    var timer = null;
    var toast = doc.createElement('div');
    toast.className = 'toast busy';
    var label = doc.createElement('span');
    label.textContent = '邮件已进入发送队列（' + left + ' 秒内可撤销）';
    toast.appendChild(label);
    var undo = doc.createElement('button');
    undo.type = 'button';
    undo.className = 'btn small toast-undo';
    undo.textContent = '撤销发送';

    var settle = function (text, cls, stayMs, icon) {
        toast.className = 'toast ' + cls;
        toast.innerHTML = (icon ? env.icon[icon] + ' ' : '') + env.escapeHtml(text);
        if (env.onFetchDone) env.onFetchDone();
        env.setTimeout(function () { toast.remove(); }, stayMs);
    };
    var poll = function () {
        if (pollStarted) return;
        pollStarted = true;
        env.fetch('/emails/' + id + '/status', { cache: 'no-store' })
            .then(function (r) { return r.ok ? r.json() : null; })
            .then(function (s) {
                if (!s) return settle('发送状态查询失败，请在发件箱确认', 'err', 6000);
                if (s.status === 'sent') return settle('已发送', 'ok', 2500, 'check');
                if (s.status === 'failed') {
                    return settle('发送失败：' + (s.error || '未知原因'), 'err', 6000);
                }
                if (env.now() - started > 30000) {
                    return settle('发送仍在进行，稍后可在发件箱确认', 'busy', 6000);
                }
                env.setTimeout(poll, 1200);
            })
            .catch(function () { return settle('网络异常，发送状态未知', 'err', 6000); });
    };
    var startPoll = function () {
        if (timer !== null) env.clearInterval(timer);
        if (undo.parentNode) undo.remove();
        label.textContent = '邮件发送中…';
        poll();
    };
    // 撤销请求结束（成功/失败）：清在途标志。窗口已过 → 补转 poll 查真实状态
    // （邮件多半已发出，重试无意义）；窗口未过 → 失败时恢复按钮可重试（审计 R50）。
    var undoFinished = function (ok, seq) {
        // 同一 toast 上重复/迟到响应不得互相改写状态（URL 过期重放场景）。
        if (seq !== undoSeq) return;
        undoPending = false;
        if (mbxUndoCountdownShouldPoll(left, false)) {
            if (!ok && env.toast) env.toast('撤销发送失败，请稍后在发件箱确认', 'err', 6000);
            startPoll();
            return;
        }
        if (!ok && undo.isConnected !== false) {
            undo.disabled = false;
            undo.textContent = '撤销失败，重试';
            if (env.toast) env.toast('撤销发送失败，请稍后在发件箱确认', 'err', 6000);
        }
    };
    undo.addEventListener('click', function () {
        var seq = ++undoSeq;
        undo.disabled = true;
        undoPending = true;
        // 服务端 409（迁移冻结期）/窗口已过/网络异常都会 reject
        var p = env.htmx.ajax('POST', '/emails/' + id + '/undo-send', {
            target: 'body', swap: 'none',
        });
        p.then(function () { undoFinished(true, seq); }, function () { undoFinished(false, seq); });
    });
    toast.appendChild(undo);
    var slot = doc.getElementById('toast');
    if (!slot) return;
    slot.appendChild(toast);
    // 过期 URL（刷新/慢渲染导致窗口已过）不要让用户看到一个必然失败的撤销按钮。
    if (mbxUndoCountdownShouldPoll(left, false)) startPoll();

    timer = env.setInterval(function () {
        left -= 1;
        if (left > 0) {
            label.textContent = '邮件已进入发送队列（' + left + ' 秒内可撤销）';
            return;
        }
        // 撤销在途：让路；由 undoFinished 在请求结束后决定转 poll
        if (mbxUndoCountdownShouldPoll(left, undoPending)) startPoll();
    }, 1000);
}
// --- P5 undo race core END ---

(function () {
    var params = new URLSearchParams(location.search);
    var id = params.get('just_sent');
    if (!id || !document.getElementById('list-area')) return;
    // R24 D8：服务端 scheduled_at 一并消费并从 URL 清除，避免刷新重复起算。
    var scheduledAt = Number(params.get('scheduled_at')) || 0;
    params.delete('just_sent');
    params.delete('scheduled_at');
    var clean = params.toString();
    history.replaceState(null, '', location.pathname + (clean ? '?' + clean : ''));
    if (!document.getElementById('toast')) return;
    mbxUndoToastCore(id, {
        scheduledAt: scheduledAt,
        doc: document,
        htmx: htmx,
        fetch: fetch,
        setInterval: setInterval,
        clearInterval: clearInterval,
        setTimeout: setTimeout,
        now: function () { return Date.now(); },
        escapeHtml: escapeHtml,
        icon: MBX_IC,
        onFetchDone: function () { if (window.mbxOnFetchDone) mbxOnFetchDone(); },
        toast: function (m, c, ms) { if (typeof mbxToast === 'function') mbxToast(m, c, ms); },
    });
})();

// ---------- 撰写页：收件人/抄送联系人建议（模糊匹配姓名或地址） ----------
function mbxContactToken(inp) {
    const v = inp.value;
    const idx = Math.max(v.lastIndexOf(','), v.lastIndexOf(';'));
    return v.slice(idx + 1);
}

function mbxInitContacts() {
    // 密送框同样接入（M1-3 引入；与收/抄送同体验）
    document.querySelectorAll('input[name="to_addrs"], input[name="cc_addrs"], input[name="bcc_addrs"]').forEach(inp => {
        if (inp.dataset.mbxContacts === '1') return;
        inp.dataset.mbxContacts = '1';
        inp.setAttribute('autocomplete', 'off');
        const host = inp.parentElement;
        if (host) host.style.position = 'relative';
        const box = document.createElement('div');
        box.className = 'contacts-pop';
        box.hidden = true;
        (host || document.body).appendChild(box);
        const state = { box, items: [], active: -1, timer: 0, seq: 0 };

        inp.addEventListener('input', () => {
            clearTimeout(state.timer);
            mbxContactInvalidate(state);
            state.timer = setTimeout(() => mbxContactQuery(inp, state), 200);
        });
        inp.addEventListener('keydown', ev => mbxContactKey(inp, state, ev));
        // R17 P2：blur 后 150ms 内重新 focus（点回输入框用方向键选人）时，
        // 旧定时器仍会到期隐藏建议框，mbxContactKey 首行见 hidden 直接 return，
        // 键盘选人失效。focus/新 blur 都先清掉在途 blurTimer。
        inp.addEventListener('blur', () => {
            // R23 P2：防抖窗口内就 blur 时，state.timer 仍会在 200ms 后发出查询，
            // 其 fetch 返回时 seq 未变 → 无条件重弹建议框（此时焦点已在其他字段）。
            // 用户误点会把联系人插进已离开的输入框（如 to_addrs 错收件人）。
            // blur 即清在途防抖并递 seq 作废在途/迟到响应。不调 mbxContactInvalidate
            // 是为了保留 items 供 R17「150ms 内重新 focus 用方向键选人」——
            // 只递增 seq：响应回来即被 seq 校验丢弃，但已有 items 仍可键盘选中。
            clearTimeout(state.timer);
            state.timer = 0;
            state.seq += 1;
            clearTimeout(state.blurTimer);
            state.blurTimer = setTimeout(() => { box.hidden = true; }, 150);
        });
        inp.addEventListener('focus', () => {
            clearTimeout(state.blurTimer);
            if (state.items.length) box.hidden = false;
        });
    });
}

// --- P7 contact suggest core START ---
// 第七轮 P3-5：输入变化时立刻废掉旧建议并使在途响应作废。防抖窗口内
// 旧建议仍在框里且 active=0，此时按 Enter 会把上一轮的候选插进刚改过的
// token（R47 的 seq 只挡迟到响应，挡不住查询尚未发出时的 Enter）。
function mbxContactInvalidate(state) {
    state.items = [];
    state.active = -1;
    state.seq += 1;
    state.box.hidden = true;
}
// --- P7 contact suggest core END ---

// 建议查询带请求序号（审计 R47）：输入快时会有多个请求并发（200ms 防抖
// 只能减少、不能消除），网络抖动下旧的慢响应可能后到，把「刚输入的词」
// 的建议框覆盖成上一个词的候选——用户按回车选中就是错的人。
// 每次查询递增 seq，响应回来时序号不是最新就整段丢弃。
async function mbxContactQuery(inp, state) {
    const q = mbxContactToken(inp).trim();
    const seq = ++state.seq;
    if (!q) { state.box.hidden = true; state.items = []; return; }
    try {
        const r = await fetch('/contacts/suggest?q=' + encodeURIComponent(q), { cache: 'no-store' });
        if (seq !== state.seq) return; // 期间又发了新查询：本次结果作废
        if (!r.ok) return;
        const items = await r.json();
        if (seq !== state.seq) return; // 解析期间又有新查询
        state.items = items;
        // 默认高亮首项：输入姓名后直接回车即可选中（无需先按 ↓），
        // 与「快速输入收件人」的目标一致；Esc/Ctrl 不影响输入
        state.active = state.items.length ? 0 : -1;
        if (!state.items.length) { state.box.hidden = true; return; }
        state.box.innerHTML = state.items.map((c, i) => {
            const name = c.name || c.addr;
            const addr = c.name ? `<span class="ci-addr">${escapeHtml(c.addr)}</span>` : '';
            return `<div class="contacts-item" data-i="${i}"><span class="ci-name">${escapeHtml(name)}</span>${addr}</div>`;
        }).join('');
        state.box.querySelectorAll('.contacts-item').forEach(el => {
            el.addEventListener('mousedown', ev => {
                ev.preventDefault();
                mbxContactPick(inp, state, Number(el.dataset.i));
            });
        });
        mbxContactMark(state);
        state.box.hidden = false;
    } catch (e) {
        // 建议失败不打扰输入
    }
}

// --- R9 contact pick core START ---
function mbxContactPick(inp, state, i) {
    const c = state.items[i];
    if (!c) return;
    const v = inp.value;
    const idx = Math.max(v.lastIndexOf(','), v.lastIndexOf(';'));
    const head = idx >= 0 ? v.slice(0, idx + 1) : '';
    const token = c.name ? `${c.name} <${c.addr}>` : c.addr;
    inp.value = head + (head ? ' ' : '') + token + ', ';
    state.box.hidden = true;
    state.items = [];
    inp.dispatchEvent(new Event('input', { bubbles: true }));
    inp.focus();
}
// --- R9 contact pick core END ---

function mbxContactKey(inp, state, ev) {
    if (state.box.hidden || !state.items.length) return;
    if (ev.key === 'ArrowDown') {
        ev.preventDefault();
        state.active = (state.active + 1) % state.items.length;
        mbxContactMark(state);
    } else if (ev.key === 'ArrowUp') {
        ev.preventDefault();
        state.active = (state.active - 1 + state.items.length) % state.items.length;
        mbxContactMark(state);
    } else if (ev.key === 'Enter') {
        if (state.active >= 0) { ev.preventDefault(); mbxContactPick(inp, state, state.active); }
    } else if (ev.key === 'Escape') {
        state.box.hidden = true;
    }
}

function mbxContactMark(state) {
    state.box.querySelectorAll('.contacts-item').forEach((el, i) => {
        el.classList.toggle('on', i === state.active);
    });
}

document.addEventListener('DOMContentLoaded', mbxInitContacts);

// ---------- 设置页 tab 高亮（stab 自身不重渲染，点击时同步 .on） ----------
// A15 补全：tab 栏不在 htmx target（#settings-pane）内，服务端只在整页
// 渲染时写 aria-selected——切 pane 后选中态必须在此同步（.on 与
// aria-selected 一起），否则读屏用户以为还在旧页（e2e 第 15 轮根因）。
// 键盘激活（下方 keydown 委托）最终派发 click，走同一段单一事实源。
document.addEventListener("click", function (e) {
    var stab = e.target.closest(".stab");
    if (!stab) { return; }
    document.querySelectorAll(".settings-tabs .stab").forEach(function (s) {
        s.classList.remove("on");
        s.setAttribute("aria-selected", "false");
    });
    stab.classList.add("on");
    stab.setAttribute("aria-selected", "true");
});

// ---------- A15：设置页 tab 键盘激活（Enter/Space，APG tab 模式） ----------
// button 的原生键盘激活依赖浏览器行为层的 implicit activation；WKWebView
// 的 WebDriver 注入按键只派发 DOM key 事件、不走该行为层，键盘链路会静默
// 失效（e2e 第 14 轮：Enter 后 pane 不换）。显式实现激活——preventDefault
// 兜住原生路径避免双触发（Space 原生激活在 keyup，拦下 keydown 即全覆盖），
// 拦 e.repeat 避免长按连发请求；tab.click() 与真实点击同路（含脏拦截确认）。
// --- R10 settings tab key core START ---
document.addEventListener("keydown", function (e) {
    if (e.key !== "Enter" && e.key !== " " && e.key !== "Spacebar") { return; }
    if (e.repeat) { return; }
    var tab = e.target && e.target.closest ? e.target.closest(".settings-tabs .stab") : null;
    if (!tab) { return; }
    e.preventDefault();
    tab.click();
}, true);
// --- R10 settings tab key core END ---

// ---------- 向导"测试并保存"：进行中锁定表单，结束后恢复 ----------
// 双通道真实连接测试最长 ~15s（并行后）。htmx:configRequest触发时参数已收集完毕，
// 此处禁用 inputs 不影响本次提交序列化；afterRequest 无论成败都解锁，
// 保证失败重试（结果片段换入 #test-results 后表单必须可编辑）。
// 按钮禁用/恢复由 hx-disabled-elt 负责，此处只补文案与全表单锁定。
function mbxLockSetupForm(form, lock) {
    if (!form) return;
    form.querySelectorAll('input, select, textarea').forEach(function (el) {
        if (lock) {
            // 只标记"被我们禁用"的元素：天然 disabled（如有）解锁时不误开
            if (!el.disabled) {
                el.disabled = true;
                el.dataset.mbxLocked = '1';
            }
        } else if (el.dataset.mbxLocked) {
            el.disabled = false;
            delete el.dataset.mbxLocked;
        }
    });
    var back = form.querySelector('a.btn.link');
    if (back) back.classList.toggle('disabled', lock);
    var submit = form.querySelector('button[type=submit]');
    if (submit) {
        if (lock) {
            submit.dataset.mbxLabel = submit.textContent;
            submit.textContent = submit.dataset.busyLabel || '测试中…';
        } else if (submit.dataset.mbxLabel) {
            submit.textContent = submit.dataset.mbxLabel;
        }
    }
}

document.body.addEventListener('htmx:configRequest', function (ev) {
    var elt = ev.detail && ev.detail.elt;
    if (elt && elt.classList && elt.classList.contains('setup-card')) {
        mbxLockSetupForm(elt, true);
    }
});

document.body.addEventListener('htmx:afterRequest', function (ev) {
    var elt = ev.detail && ev.detail.elt;
    if (elt && elt.classList && elt.classList.contains('setup-card')) {
        mbxLockSetupForm(elt, false);
    }
});

// ---------- 通用 toast + 非 2xx 提示 ----------
// htmx 默认不 swap 4xx/5xx（responseHandling 里 4xx/5xx 是 swap:false），
// 服务端用 text/plain 返回一句人话时，用户看到的现象是"点了没反应"。
// 统一落到 #toast：迁移冻结（R2）的 409 就靠这条提示，其它 4xx/5xx 一并受益。
function mbxToast(text, cls, stayMs) {
    var slot = document.getElementById('toast');
    if (!slot) return null;
    var el = document.createElement('div');
    el.className = 'toast ' + (cls || 'busy');
    // 文案可能来自服务端响应，走 textContent 而非 innerHTML
    el.textContent = text;
    slot.appendChild(el);
    if (stayMs) setTimeout(function () { el.remove(); }, stayMs);
    return el;
}

document.body.addEventListener('htmx:responseError', function (ev) {
    var xhr = ev.detail && ev.detail.xhr;
    if (!xhr) return;
    var text = (xhr.responseText || '').trim();
    // 只回显短纯文本：错误页 HTML 塞进 toast 反而看不清
    if (!text || text.length > 300 || text.charAt(0) === '<') return;
    mbxToast(text, 'err', 6000);
});

// ---------- 撰写页：富文本编辑器（wangEditor 5，输出 HTML；纯文本只可单向升级） ----------
// 挂载/工具栏由编辑器渲染；提交时经 htmx:configRequest 把 getHtml() 注入参数。
var mbxEditor = null; // wangEditor 实例（富文本模式下存在）

function mbxReadInitialHtml() {
    const el = document.getElementById('rt-initial');
    return el ? el.value : '';
}

// 创建（或重建）编辑器：initial 为 HTML 字符串（已是净化后的安全内容）
function mbxBuildEditor(initial) {
    if (!window.wangEditor) return;
    // 升级/重建前销毁旧实例（editor 与 toolbar 成对销毁，防重复挂载）
    if (mbxEditor) {
        try { mbxEditor.destroy(); } catch (e) { /* 已销毁则忽略 */ }
        mbxEditor = null;
    }
    const { createEditor, createToolbar } = window.wangEditor;
    const editorConfig = {
        placeholder: '输入正文…（支持表格 / 颜色 / 列表 / 链接 / 图片）',
        MENU_CONF: {
            // 本地图片统一转 data URI 内嵌（企业内网无外置上传端点；
            // 保存/发送由后端净化管线只放行 data:image/*）
            uploadImage: {
                customUpload(file, insertFn) {
                    const reader = new FileReader();
                    reader.onload = () => insertFn(reader.result, file.name, '');
                    reader.readAsDataURL(file);
                }
            }
        }
    };
    try {
        mbxEditor = createEditor({
            selector: '#editor-container',
            html: initial,
            config: editorConfig,
            mode: 'default'
        });
        createToolbar({
            selector: '#toolbar-container',
            editor: mbxEditor,
            // 邮件场景不需要视频与全屏
            config: { excludeKeys: ['group-video', 'fullScreen'] },
            mode: 'default'
        });
    } catch (e) {
        console.error('编辑器初始化失败', e);
    }
    // 富文本编辑走 contenteditable，不产生表单 input 事件：补发一次到隐藏域，
    // 让"未保存"判定与自动保存防抖都能感知正文变化（2026-11-11 R45 同批）
    if (mbxEditor) {
        mbxEditor.on('change', function () {
            // 第十一轮 P1-1：body_html 隐藏域此前只在 htmx:configRequest 里写，
            // 而 autosave 的 inflight 变更检测用的是 htmx.ajax 之前的 FormData
            // 快照——两次快照的 body_html 都是上一轮遗留的旧值，富文本在途编辑
            // 永远被判「无变化」而吞掉（慢请求场景静默丢正文）。这里在 change
            // 时同步写隐藏域，与 configRequest 同一净化口径（表格 border）。
            const h = document.getElementById('body-html');
            if (h) h.value = mbxEnsureTableBorders(mbxEditor.getHtml());
            const ta = document.getElementById('body-text');
            if (ta) ta.dispatchEvent(new Event('input', { bubbles: true }));
        });
    }
}

// 纯文本 → 富文本（单向）：转义后按换行拆 <br> 作为初始内容；创建成功才切换显示
function mbxUpgradeHtml() {
    const ta = document.getElementById('body-text');
    const plainBox = document.getElementById('body-plain');
    const htmlBox = document.getElementById('body-html-box');
    const mode = document.getElementById('body-mode');
    let initial = '';
    if (ta) {
        const esc = ta.value
            .replace(/&/g, '&amp;')
            .replace(/</g, '&lt;')
            .replace(/>/g, '&gt;');
        initial = '<p>' + esc.replace(/\r?\n/g, '<br>') + '</p>';
    }
    mbxBuildEditor(initial);
    if (mbxEditor) {
        if (plainBox) plainBox.hidden = true;
        if (htmlBox) htmlBox.hidden = false;
        // 升级入口已移出 #body-plain（与插入模板同一工具行），需单独隐藏
        const tools = document.getElementById('plain-tools');
        if (tools) tools.hidden = true;
        if (mode) mode.value = 'html';
    }
}

// htmx 发请求前注入编辑器当前 HTML，并执行"超大内嵌图片转附件"策略：
// --- R35 inline image core START ---
// ≥2MB 的 data:image 从正文剥离为 inline_images 参数（后端落为附件），
// 编辑器内替换为占位说明，防止 base64 撑爆单封体积。
// 注：不能靠 submit 事件刷新 hidden——htmx 的 submit 处理先注册
//（defer 顺序 htmx→app.js），后注册的监听来不及更新字段值。
var MBX_INLINE_IMG_LIMIT = 2 * 1024 * 1024;
// R35 P1：剥离结果先只算参数，**不得**在 htmx:configRequest 里 setHtml——
// 后续校验（mbxComposePrecheck）/定时发送 capture 都可能 preventDefault，
// 请求不会发出，编辑器却被换成占位文本，图片永久丢失。改为先暂存，
// 只有 htmx:afterRequest 确认请求真实结束后才落地编辑器。
// R37 P1：准备结果必须绑定**请求实例**，不能只按 form 去重。
// autosave 与发送/存草稿交错时，A 的响应可能先于 B 到达；按 form 取会把 B
// 的准备数据套到 A 的响应上，B 失败后新图已被错误占位、永久丢失。
// R38 P1：htmx 2.0.6 的 `htmx:configRequest` detail **没有 xhr**（xhr 在
// configRequest 之后才创建），R37 用 detail.xhr 作键导致 WeakMap 永远为空、
// 整条落地/提示链死代码。改用 configRequest 的 detail 对象本身作键：htmx
// 在 afterRequest 的 detail.requestConfig 中回传同一对象，天然按请求隔离。
var MBX_INLINE_PREPARE = new WeakMap();

function mbxInlineTagStart(lower, cursor) {
    var img = lower.indexOf('<img', cursor);
    var image = lower.indexOf('<image', cursor);
    if (img < 0) return image;
    if (image < 0) return img;
    return img < image ? img : image;
}

function mbxInlineTagEnd(text, start, lower) {
    var prefix = lower.slice(start, start + 6) === '<image' ? 6 : 4;
    var quote = '';
    for (var j = start + prefix; j < text.length; j++) {
        var ch = lower.charAt(j);
        if (quote) {
            if (ch === quote) quote = '';
        } else if (ch === '"' || ch === "'") {
            quote = ch;
        } else if (ch === '>') {
            return j + 1;
        }
    }
    return -1;
}

function mbxInlineDataUrl(tag) {
    // 与 Rust 侧 replace_cid_src 同口径：跳过引号内 '>'，兼容 <image> 与单引号/无引号。
    var m = tag.match(/(?:^|\s)src\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i);
    if (!m) return null;
    var uri = m[1] !== undefined ? m[1] : (m[2] !== undefined ? m[2] : m[3]);
    var d = uri.match(/^data:(image\/[a-z0-9.+-]+);base64,(.*)$/i);
    return d ? { mime: d[1], data: d[2] } : null;
}

function mbxExtractOversizedInlineImages(html) {
    var converted = [];
    var out = '';
    var lower = html.toLowerCase();
    var cursor = 0;
    while (cursor < html.length) {
        var rel = mbxInlineTagStart(lower, cursor);
        if (rel < 0) { out += html.slice(cursor); break; }
        var end = mbxInlineTagEnd(html, rel, lower);
        if (end < 0) { out += html.slice(cursor); break; }
        var tag = html.slice(rel, end);
        var parsed = mbxInlineDataUrl(tag);
        if (parsed && Math.floor(parsed.data.length * 3 / 4) >= MBX_INLINE_IMG_LIMIT) {
            var ext = (parsed.mime.split('/')[1] || 'png').split('+')[0];
            converted.push({ name: 'image.' + ext, mime: parsed.mime, data: parsed.data });
            out += html.slice(cursor, rel) + mbxInlinePlaceholder('image.' + ext);
        } else {
            out += html.slice(cursor, end);
        }
        cursor = end;
    }
    return { html: out, converted: converted, original: html };
}

// 提交归属表单判定：evt.elt 可能是 form（存草稿 submit）也可能是发送按钮本身
//（type=button + hx-include="closest form" 的 click 触发）。旧实现用
// elt.querySelector('#body-html')：button 的 querySelector 只查其自身子树，
// 找不到兄弟节点里的编辑器 hidden——发送路径 body_html 从未注入成功，
// HTML 转发邮件以空正文发出（2026-11-03 修复）。统一以 closest('form')
// 判定，两种触发路径等价。
function mbxComposeForm(evtElt) {
    if (!evtElt || typeof evtElt.closest !== 'function') return null;
    return evtElt.closest('form');
}

// wangEditor 输出的 <table> 无 border 属性（slate 模型不存边框）。
// 外发到企业客户端（Outlook/Foxmail）按属性画线，内联 style 可能被剥或
// 忽略——统一补 border="1"（HTML 属性形态兼容性最广）；已有 border 属性
// 则不动（转发场景源邮件的自带宽度/间距样式保持原样）。
// 净化器已放行 table 的 border 属性（ec3441b），此处补的属性可安全过净化
function mbxEnsureTableBorders(html) {
    return html.replace(/<table(?![^>]*\bborder\s*=)/gi, '<table border="1"');
}

function mbxPrepareInlineImages() {
    if (!mbxEditor) return { html: '', converted: [], original: '' };
    return mbxExtractOversizedInlineImages(mbxEditor.getHtml());
}

function mbxRememberInlinePreparation(config, prepared) {
    // R38：绑定 configRequest 的 detail 对象（afterRequest.detail.requestConfig
    // 回传同一实例）。同一 form 的两次请求互不覆盖，响应只认自己的准备数据。
    if (!config) return;
    if (prepared && prepared.converted.length > 0) {
        MBX_INLINE_PREPARE.set(config, prepared);
    } else {
        MBX_INLINE_PREPARE.delete(config);
    }
}

function mbxInlineWriteSucceeded(xhr) {
    if (!xhr || typeof xhr.status !== 'number' || xhr.status < 200 || xhr.status >= 300) return false;
    var text = xhr.responseText;
    if (!text) return true;
    try {
        var body = JSON.parse(text);
        return !(body && body.ok === false);
    } catch (e) {
        return true;
    }
}

function mbxInlinePlaceholder(name) {
    return '<p>〔图片超过 2MB，已转为附件：' + name + '〕</p>';
}

// R36：只替换「本次已成功落为附件」的那几张图，保留请求在途期间的新文字/新图。
// 旧实现的 `getHtml() !== original → 整段跳过` 会让原图留在编辑器里，autosave
// 的 changed 补发再次把它当 inline_images 上传，同一张图重复落附件。
function mbxDropKnownInlineImages(html, converted) {
    var out = html;
    for (var i = 0; i < converted.length; i++) {
        var marker = ('data:' + converted[i].mime + ';base64,' + converted[i].data).toLowerCase();
        var lower = out.toLowerCase();
        var cursor = 0;
        var rebuilt = '';
        while (cursor < out.length) {
            var rel = mbxInlineTagStart(lower, cursor);
            if (rel < 0) break;
            var end = mbxInlineTagEnd(out, rel, lower);
            if (end < 0) {
                rebuilt += out.slice(cursor);
                cursor = out.length;
                break;
            }
            var tag = out.slice(rel, end);
            if (tag.toLowerCase().indexOf(marker) >= 0) {
                rebuilt += out.slice(cursor, rel) + mbxInlinePlaceholder(converted[i].name);
            } else {
                rebuilt += out.slice(cursor, end);
            }
            cursor = end;
        }
        rebuilt += out.slice(cursor);
        out = rebuilt;
    }
    return out;
}

// R39 P2：把「消费准备数据并落地编辑器」抽成独立函数，供 handler 与
// afterRequest 共用。htmx 2.0.6 的 handler（M(r,H)）先于 afterRequest
// （ae(r,"htmx:afterRequest",H)）；autosave 在途新编辑触发的补发递归发生在
// handler 内，若此时编辑器原图尚未落地，下一次 configRequest 会再把同一张
// 大图塞进 inline_images → 同一图落两份附件。故成功分支在 handler 里就
// 落地，afterRequest 只处理未落地的失败/无图分支。
function mbxLandInlinePreparation(config, xhr, showNote) {
    if (!config || !MBX_INLINE_PREPARE.has(config)) return false;
    var entry = MBX_INLINE_PREPARE.get(config);
    MBX_INLINE_PREPARE.delete(config);
    // 取消/后端失败都没落附件，必须保留原图；只有真实成功响应才替换编辑器。
    if (!mbxInlineWriteSucceeded(xhr)) return false;
    if (!entry.converted.length || !mbxEditor) return false;
    var current = mbxEditor.getHtml();
    // 只把本次已落为附件的原图换成占位；在途新文字/新图原样保留。
    var next = mbxDropKnownInlineImages(current, entry.converted);
    // 本次转换的图片已不在编辑器（被用户删除/被其他请求替换）就不要再报成功
    if (next === current) return false;
    mbxEditor.setHtml(next);
    if (showNote && MBX_IC) {
        var note = document.querySelector('.compose-note-inline') || document.createElement('div');
        note.className = 'compose-note ok compose-note-inline';
        note.innerHTML = MBX_IC.check + ' ' + entry.converted.length + ' 张超过 2MB 的内嵌图片已转为附件';
        var card = document.querySelector('.compose-card');
        if (card) card.insertBefore(note, card.firstChild);
    }
    return true;
}

function mbxApplyInlinePreparation(ev) {
    var detail = ev.detail || {};
    var xhr = detail.xhr;
    // R38：只认本次请求的准备数据；htmx 2.0.6 在 afterRequest.detail.requestConfig
    // 回传 configRequest 的 detail 对象，与暂存时的键为同一实例。
    var config = detail.requestConfig;
    // R39 P2：成功分支已在 handler 落地并建提示，这里只做 no-op——不能清提示，
    // 否则刚建的「已转附件」提示被同一次请求的后半段抹掉。
    if (config && config.__mbxInlineLanded) return;
    // R38 P3：先清旧提示，覆盖「本次没有大图、匹配不到准备数据」的请求——
    // 否则上一次成功的提示会残留到后续失败请求。
    var oldNote = document.querySelector('.compose-note-inline');
    if (oldNote) {
        if (typeof oldNote.remove === 'function') oldNote.remove();
        else if (oldNote.parentNode) oldNote.parentNode.removeChild(oldNote);
    }
    if (mbxLandInlinePreparation(config, xhr, true) && config) {
        config.__mbxInlineLanded = true;
    }
}

document.body.addEventListener('htmx:configRequest', function (ev) {
    var detail = ev.detail || {};
    var form = mbxComposeForm(detail.elt);
    var hidden = document.getElementById('body-html');
    if (mbxEditor && form && hidden && form.contains(hidden) && detail.parameters) {
        // R41 P2：autosave 在途编辑触发的补发是同一次用户操作的内部续请求，
        // 首请求 handler 已提前落地大图时继承「已落地」标记，避免补发的
        // afterRequest 走「清旧提示」分支抹掉刚建的「已转附件」提示。
        if (typeof MBX_AUTOSAVE_NEXT_INLINE_LANDED !== 'undefined' && MBX_AUTOSAVE_NEXT_INLINE_LANDED) {
            MBX_AUTOSAVE_NEXT_INLINE_LANDED = false;
            detail.__mbxInlineLanded = true;
        }
        var prepared = mbxPrepareInlineImages();
        // R38：detail 即 configRequest 的 detail 对象，htmx 在 afterRequest
        // 中通过 detail.requestConfig 回传同一实例，作为请求级唯一键。
        mbxRememberInlinePreparation(detail, prepared);
        if (prepared.converted.length > 0) {
            detail.parameters['inline_images'] = JSON.stringify(prepared.converted);
        } else {
            delete detail.parameters['inline_images'];
        }
        // 双保险：hidden.value 同步 + 参数显式覆盖（后者优先生效）。
        // 外发表格补 border=1（M1-5）：编辑器自建表格在收件方客户端才有分隔线
        hidden.value = mbxEnsureTableBorders(prepared.html);
        detail.parameters['body_html'] = hidden.value;
    }
});
document.body.addEventListener('htmx:afterRequest', mbxApplyInlinePreparation);
// --- R35 inline image core END ---

// --- A10 migration draft flush core START ---
// 迁移发起前必须把撰写页内容写进旧库：冻结位在 POST /settings/storage/move
// 的协议线程里置位（state.rs:798），此后 /compose/autosave 一律 409；快照
// 定格后 1.5s 自动退出，留在内存里的编辑全丢。这里与 5s 防抖自动保存共用
// 同一条请求（必须走 htmx.ajax，富文本 body_html / inline_images 由
// htmx:configRequest 注入，原生 fetch 会漏参数）。Node vm 行为测试直接执行本段。
var MBX_MIG_FLUSH_TIMEOUT_MS = 8000;
// 第六轮 P3-4：迁移 flush 与 5s 防抖 autosave 可并发，两路的 afterRequest
// 全局兜底若只按 path 判身份会串线（A 的响应 settle 掉 B 的 Promise）。
// 每路生成唯一 token 注入 URL query，onDone 从 requestPath 回读比对。
var MBX_AUTOSAVE_SEQ = 0;
// 第八轮 P3-6：同一个 form 的并发 autosave（迁移 flush 与 5s 防抖同时到达，
// 两路 draft_id 均为 0）若各发一次请求，后端会 INSERT 两份重复草稿（一份成幽灵）。
// 按 form 对象身份合并：同一 form 在途请求未结束时，后续调用直接复用同一 Promise。
// 用数组而非 WeakMap 以兼容 Node vm 测试桩（无需额外注入 Map）。
// 第九轮 P2-3：合并不等于吞掉新内容——在途期间表单值变化时记 changed，
// 在途结束后立刻补发一次（此时重新采集快照，取到的就是最新内容）。
var MBX_AUTOSAVE_INFLIGHT = [];
// R41 P2：紧随其后的补发请求是否继承「已落地」标记（由 configRequest 消费）。
var MBX_AUTOSAVE_NEXT_INLINE_LANDED = false;

// 第十一轮 P1-2：后端写失败仍回 HTTP 200 + {"ok":false}（compose_autosave
// 的 Err 分支），只判 status 会把失败当成功、显示「已自动保存」掩盖静默丢编辑。
// 成功契约恒有 ok:true（trivial 也回 ok:true），故 body 可解析时一律以 ok 为准；
// 非 JSON（异常通道）保持 status 判定，避免把真成功误判为失败。
function mbxAutosaveRespOk(xhr) {
    if (!xhr || xhr.status < 200 || xhr.status >= 300) return false;
    var res = null;
    try { res = JSON.parse(xhr.responseText); } catch (e) { return true; }
    return !res || res.ok !== false;
}

// R25 P1-1：htmx 的 `handler`（html swap 接管）先于 `htmx:afterRequest` 触发，
// finish() 的 settled 标志会让随后到达的 onDone 变成 no-op。因此失败文案必须
// 在 handler 内就解析出来一并透传，两处共用同一函数避免口径漂移。
function mbxAutosaveErrorFromXhr(xhr) {
    if (mbxAutosaveRespOk(xhr) || !xhr || !xhr.responseText) return '';
    try {
        var body = JSON.parse(xhr.responseText);
        if (body && body.error) return String(body.error);
    } catch (e) { /* 非 JSON：保留空串，用通用文案 */ }
    return '';
}

function mbxAutosaveSnapshot(form) {
    var values = {};
    try {
        new FormData(form).forEach(function (v, k) { values[k] = v; });
        return values;
    } catch (e) {
        return null;
    }
}

function mbxAutosaveRequest(form, doc, htx, timeoutMs, inheritedLanded) {
    var values = mbxAutosaveSnapshot(form);
    if (!values) return Promise.resolve({ ok: false, status: 0 });
    for (var qi = 0; qi < MBX_AUTOSAVE_INFLIGHT.length; qi++) {
        var live = MBX_AUTOSAVE_INFLIGHT[qi];
        if (live.form === form) {
            if (JSON.stringify(values) !== JSON.stringify(live.values)) live.changed = true;
            return live.promise;
        }
    }
    var limit = typeof timeoutMs === 'number' ? timeoutMs : MBX_MIG_FLUSH_TIMEOUT_MS;
    var token = 'as' + (++MBX_AUTOSAVE_SEQ);
    var url = '/compose/autosave?__at=' + token;
    // R42 P2：补发是同一次用户操作的内部续请求，已落地语义必须沿链传播。
    // 旧实现只在首请求置 MBX_AUTOSAVE_NEXT_INLINE_LANDED，第二跳（B→C）的
    // inflight.inlineLanded 归零又不再置 token，C 的 afterRequest 走清旧提示
    // 分支抹掉刚建的「已转附件」提示。用实例字段继承代替一次性全局 token。
    var inflight = {
        form: form,
        promise: null,
        values: values,
        changed: false,
        inlineLanded: !!inheritedLanded,
    };
    MBX_AUTOSAVE_INFLIGHT.push(inflight);
    inflight.promise = new Promise(function (resolve) {
        var settled = false;
        var timer = null;
        function finish(r) {
            if (settled) return;
            settled = true;
            var qi = MBX_AUTOSAVE_INFLIGHT.indexOf(inflight);
            if (qi >= 0) MBX_AUTOSAVE_INFLIGHT.splice(qi, 1);
            if (timer !== null && typeof clearTimeout === 'function') clearTimeout(timer);
            doc.body.removeEventListener('htmx:afterRequest', onDone);
            var changed = inflight.changed;
            inflight.changed = false;
            // 第九轮 P2-3：在途期间有新编辑且本次成功，补发一次；补发时重新采集
            // FormData，取到的是最终内容。失败不补发——下次防抖会重试。
            if (r.ok && changed && form.isConnected !== false) {
                // R42 P2：沿补发链继承已落地标记，任意一跳的 afterRequest 都
                // 不会再清掉 handler 刚建的提示；同时保留 token 兜底首跳的
                // configRequest 时序（它在递归发起前就要拿到标记）。
                if (inflight.inlineLanded) MBX_AUTOSAVE_NEXT_INLINE_LANDED = true;
                mbxAutosaveRequest(form, doc, htx, timeoutMs, inflight.inlineLanded).then(resolve);
                return;
            }
            resolve(r);
        }
        function onDone(ev) {
            var d = ev.detail || {};
            var p = String((d.pathInfo && d.pathInfo.requestPath) || d.path || '');
            // 身份判定必须带 token：只认本路请求，避免并发串线
            if (p.indexOf('/compose/autosave') < 0 || p.indexOf('__at=' + token) < 0) return;
            var xhr = d.xhr;
            // R24 D1：ok:false 时后端可带 error 文案（撤销窗口内拒改正文），
            // 透传给 trigger 显示，避免用户只看到笼统的「自动保存失败」。
            // R25 P1-1：解析逻辑与 handler 共用，时序无关。
            finish({
                ok: mbxAutosaveRespOk(xhr),
                status: xhr ? xhr.status : 0,
                error: mbxAutosaveErrorFromXhr(xhr)
            });
        }
        doc.body.addEventListener('htmx:afterRequest', onDone);
        if (typeof setTimeout === 'function') {
            timer = setTimeout(function () {
                finish({ ok: false, status: 0, timeout: true });
            }, limit);
        }
        try {
            var pending = htx.ajax('POST', url, {
                source: form,
                values: values,
                handler: function (_elt, info) {
                    var xhr = info && info.xhr;
                    var ok = mbxAutosaveRespOk(xhr);
                    var skipped = 0;
                    // R39 P2：handler 先于 htmx:afterRequest，autosave 在途新编辑
                    // 触发的补发递归就在本 handler 内发起。若等 afterRequest 才
                    // 落地编辑器原图，补发请求的 configRequest 会再次把同一张
                    // 大图塞进 inline_images → 同一图落两份附件。故成功响应在
                    // 这里按 info.requestConfig（= afterRequest.detail 对象）提前
                    // 落地并建提示，afterRequest 见到 __mbxInlineLanded 直接 no-op。
                    // R40 P3：落地只以「写成功」为判据，不能绑 draft_id>0。
                    // 2xx 非 JSON / {"ok":true} 无 draft_id 的异常成功响应下，
                    // draft_id 回填分支会跳过，但 finish() 的 changed 补发照样发生；
                    // 若此时不落地，补发请求会把原图再上传一次。
                    if (ok && typeof mbxLandInlinePreparation === 'function') {
                        var iconfig = info && info.requestConfig;
                        if (mbxLandInlinePreparation(iconfig, xhr, true) && iconfig) {
                            iconfig.__mbxInlineLanded = true;
                            inflight.inlineLanded = true;
                        }
                    }
                    var res = null;
                    if (ok) {
                        try { res = JSON.parse(xhr.responseText); } catch (e) { res = null; }
                    }
                    if (ok && res && res.ok && res.draft_id > 0) {
                        // 第十二轮回归修复：不在 handler 里直接写 hint——trigger() 的
                        // .then 会无条件写「已自动保存」覆盖掉提示。统一把 skipped
                        // 交给 resolve 值，由消费端一处渲染（迁移 flush 路径同样受益）。
                        skipped = Number(res.skipped) || 0;
                        var idEl = form.querySelector('input[name="draft_id"]');
                        if (idEl && (!idEl.value || idEl.value === '0')) {
                            idEl.value = String(res.draft_id);
                        }
                        // 复查五 P2-5：用服务端返回的完整附件 id 刷新 keep_ids，
                        // 并清空已落库的待选文件——否则下一轮按旧列表裁剪会
                        // 删掉刚入库的附件；源文件此时被移走则静默丢失。
                        // 第十轮 P1-3：回填不能整体覆盖在途改动。用户在请求
                        // 飞行中新增的待存附件 / 移除的已入库附件都要保留：
                        // 只消费本次确实提交过的路径，只合并本次新入库的 id，
                        // 并置 changed 让 finish 补发一次最终状态。
                        if (Array.isArray(res.keep_ids)) {
                            var parseList = function (s) {
                                try { var a = JSON.parse(s || '[]'); return Array.isArray(a) ? a : []; }
                                catch (e2) { return []; }
                            };
                            var submittedPaths = parseList(values.attach_paths);
                            var submittedIds = parseList(values.keep_ids);
                            var keepEl = form.querySelector('#keep-ids');
                            var currentKeep = keepEl ? keepEl.value : values.keep_ids;
                            var currentIds = parseList(currentKeep);
                            var attachChanged =
                                JSON.stringify(pickedPaths.slice().sort()) !==
                                JSON.stringify(submittedPaths.slice().sort());
                            var keepChanged =
                                JSON.stringify(currentIds) !== JSON.stringify(submittedIds);
                            if (attachChanged || keepChanged) inflight.changed = true;
                            // 保留在途新增；只移除本次已落库的路径
                            pickedPaths = pickedPaths.filter(function (p) {
                                return submittedPaths.indexOf(p) < 0;
                            });
                            // 保留在途删除；只并入本次新入库的 id
                            var merged = currentIds.concat(res.keep_ids.filter(function (aid) {
                                return submittedIds.indexOf(aid) < 0 && currentIds.indexOf(aid) < 0;
                            }));
                            if (keepEl) keepEl.value = JSON.stringify(merged);
                            renderPicked(false);
                        }
                    }
                    // R25 P1-1：handler 先于 afterRequest 到达，失败文案必须在此
                    // 一并透传，否则 settled 会让 onDone 的 error 被吞掉。
                    finish({
                        ok: ok,
                        status: xhr ? xhr.status : 0,
                        skipped: skipped,
                        error: mbxAutosaveErrorFromXhr(xhr)
                    });
                }
            });
            if (pending && typeof pending.catch === 'function') {
                pending.catch(function () { finish({ ok: false, status: 0 }); });
            }
        } catch (e) {
            finish({ ok: false, status: 0 });
        }
    });
    return inflight.promise;
}

function mbxFlushComposeDraft() {
    var hint = document.getElementById('autosave-hint');
    var form = hint && hint.closest ? hint.closest('form') : null;
    // 非撰写页（设置页发起迁移的常见情形）：没有内容可丢，直接放行
    if (!form || !form.isConnected) return Promise.resolve({ ok: true, skipped: true });
    return mbxAutosaveRequest(form, document, htmx);
}

// 决策与执行分离：真实发起流程在 mbxMoveDataDir 里继续，避免回调里的 return
// 语义丢失。proceed/cancel 的返回值决定是否继续。
function mbxMigAfterFlush(flush, actions) {
    if (flush && flush.ok === true) return actions.proceed();
    return actions.cancel(flush);
}
// --- A10 migration draft flush core END ---

// ---------- 撰写页：草稿自动保存（M3-1） ----------
// 停止输入 5s（防抖）→ 静默 POST /compose/autosave（与存草稿同一条保存路径，
// 返回轻量 JSON 无跳转）。首个 draft_id 回填隐藏域，此后自动保存变"覆盖"
// 不会堆积草稿；空表单后端守一道不落库。
// 请求经 htmx 发出：source=表单 使 htmx:configRequest 的 detail.elt 指向 form，
// 复用既有 wangEditor body_html/inline_images 注入（与存草稿完全同参形态）；
// handler 自定义接管响应（htmx 2.x ajax context 支持），无任何 swap 副作用。
(function () {
    var DELAY_MS = 5000;
    var timer = null;

    function composeForm() {
        var el = document.getElementById('autosave-hint');
        return el ? el.closest('form') : null;
    }

    function clock() {
        var t = new Date();
        function z(n) { return (n < 10 ? '0' : '') + n; }
        return z(t.getHours()) + ':' + z(t.getMinutes());
    }

    function trigger() {
        var form = composeForm();
        if (!form || !form.isConnected) return; // 已导航离开撰写页
        // 与迁移前强制 flush 共用同一条请求：富文本参数注入、draft_id 回填、
        // 失败判定都只有一份实现
        mbxAutosaveRequest(form, document, htmx).then(function (r) {
            var hint = document.getElementById('autosave-hint');
            if (!hint) return;
            if (!r.ok) {
                // 第十一轮 P1-2：失败必须可见——此前只 return，用户误以为在保存。
                // R24 D1：撤销窗口内拒改正文带专属文案，提示先撤销。
                var msg = r.error || '自动保存失败，内容仍在编辑框，请手动存草稿';
                hint.innerHTML = '<span class="autosave-err">' + escapeHtml(msg) + '</span>';
                return;
            }
            // 第十二轮回归：skipped 提示由此处统一渲染。handler 内早先直接写
            // hint 会被本 .then 的「已自动保存」覆盖，导致 R11 P2-6 在主路径
            // （5s 防抖）100% 失效——空/损坏附件继续静默丢失。
            if (r.skipped > 0) {
                hint.innerHTML = '<span class="autosave-err">'
                    + escapeHtml(String(r.skipped))
                    + ' 个空/损坏附件已跳过，请检查</span>';
                return;
            }
            hint.innerHTML = MBX_IC.check + ' 已自动保存 ' + escapeHtml(clock());
        });
    }

    function schedule() {
        if (timer) clearTimeout(timer);
        timer = setTimeout(function () {
            timer = null;
            trigger();
        }, DELAY_MS);
    }

    // R24 D1：记录本标签页最后一次编辑时刻（epoch 毫秒）。发送后另一标签页
    // 继续编辑时该时间 > 发送时刻（scheduled_at - 9），后端据此拒绝对投递
    // 正文的覆盖；发送前发起的在途请求时间更早，正常放行（R15 语义）。
    function markEditTime(form) {
        if (!form) return;
        var f = form.querySelector('input[name="form_edit_at"]');
        if (f) {
            // 不派发 input：本监听器自身就是在 input 里触发的，再派发会递归；
            // snapshot 每次实时 new FormData(form)，无需事件通知也能取到新值。
            f.value = String(Date.now());
        }
    }
    document.body.addEventListener('input', function (ev) {
        var form = composeForm();
        if (!form || !form.contains(ev.target)) return;
        markEditTime(form);
        schedule();
    });
    // select 等不冒泡 input 的控件兜底
    document.body.addEventListener('change', function (ev) {
        var form = composeForm();
        if (!form || !form.contains(ev.target)) return;
        markEditTime(form);
        schedule();
    });
})();

// ---------- 撰写页：定时发送（M4-2） ----------
// --- P4 sched validation core START ---
// 抽成纯函数供 Node vm 单测直接驱动；与后端 save_compose_form 的 now+60s 同口径。
function mbxSchedValidationError(pickerValue, nowMs) {
    if (!pickerValue) return '';
    var at = new Date(pickerValue).getTime();
    if (!isFinite(at)) return '定时时刻格式无效';
    if (at <= nowMs + 60 * 1000) return '定时时间需晚于当前时间 1 分钟以上，请重新选择';
    return '';
}
function mbxSchedLocalMin(nowMs) {
    // 复查五 P2-3：datetime-local 精度到分钟，min 必须**向上**取整到下一分钟，
    // 否则 now=15:00:30 时 min 写 15:01，用户选它却被校验(15:01:00 <= 15:01:30)拒绝。
    // 与后端 now+60s 校验共用同一口径：min >= now+60s。
    var d = new Date(Math.ceil((nowMs + 60 * 1000) / 60000) * 60000);
    function p2(n) { return String(n).padStart(2, '0'); }
    return d.getFullYear() + '-' + p2(d.getMonth() + 1) + '-' + p2(d.getDate())
        + 'T' + p2(d.getHours()) + ':' + p2(d.getMinutes());
}
// --- P4 sched validation core END ---
// 状态承载：#sched-at 隐藏域存 datetime-local 控件原始值（"YYYY-MM-DDTHH:MM"），
// 服务端 save_compose_form 统一解析成 epoch。两条发送路径同端点同表单：
// - 立即发送（button[hx-post="/compose/send"]:not(#sched-send-btn)）→ 在
//   configRequest 里按触发按钮覆盖 parameters.scheduled_at=""（不动隐藏域）
// - 定时发送（#sched-send-btn）→ htmx:configRequest 校验控件非空（空则拦请求
//   并提示），hidden 已由 change/input 同步为控件值 → 提交 = 定时
// 存草稿：hidden 原样提交（定时草稿保留计划；清空控件后存草稿 = 取消定时）
// --- R10 sched capture core START ---
(function () {
    function hidden() { return document.getElementById('sched-at'); }
    function picker() { return document.getElementById('sched-input'); }
    // 复查五 P1-2：显式区分「用户主动清空」与「在途旧表单携空值」——
    // 清空时置 1，重选/手输合法时刻时清 0；后端据此决定是否回读撤销窗口时刻。
    function cleared() { return document.getElementById('sched-cleared'); }
    function note(msg) {
        var n = document.createElement('div');
        n.className = 'compose-note err';
        n.textContent = msg;
        var card = document.querySelector('.compose-card');
        if (card) card.insertBefore(n, card.firstChild);
        setTimeout(function () { if (n.parentNode) n.remove(); }, 4000);
    }
    function sync() {
        var h = hidden(), p = picker(), c = cleared();
        if (h && p) h.value = p.value || '';
        if (c) c.value = (p && !p.value) ? '1' : '0';
    }
    // 复查四 P3-1：控件自带 min，用户选过去时刻即可见，不必等后端整页跳回
    var initialPicker = picker();
    if (initialPicker) initialPicker.min = mbxSchedLocalMin(Date.now());
    // 控件变化即同步隐藏域（change 覆盖清空/重选；input 覆盖手输部分）
    document.body.addEventListener('input', function (ev) {
        if (ev.target && ev.target.id === 'sched-input') sync();
    });
    document.body.addEventListener('change', function (ev) {
        if (ev.target && ev.target.id === 'sched-input') sync();
    });
    // 第十轮 P1-4：立即发送不能再于 capture 阶段清空隐藏域——一旦预校验/
    // 确认模态取消该请求，#sched-at 永久空而 picker 仍有值，之后「定时发送」
    // 变立即发送、存草稿丢计划。改为在 configRequest 里按触发按钮一次性覆盖
    // 参数：请求被取消时隐藏域原封不动，下次提交仍按控件状态正确决定。
    document.body.addEventListener('htmx:configRequest', function (ev) {
        var detail = ev.detail || {};
        var elt = detail.elt;
        if (!elt || !elt.matches) return;
        if (elt.matches('button[hx-post="/compose/send"]') && elt.id !== 'sched-send-btn') {
            if (detail.parameters) detail.parameters.scheduled_at = '';
            return;
        }
        if (!elt.matches('#sched-send-btn')) return;
        var p = picker();
        if (p) p.min = mbxSchedLocalMin(Date.now());
        // R22 P2：这两条分支一旦 preventDefault，本次请求已取消，而 C14
        // precheck 的确认回调可能已置位标志（550ms 重触发仍会被这里拦下）——
        // 不清除就会在用户真正选好时刻后静默跳过空正文/空主题确认，直接投递。
        // 注意：有值且校验通过时绝不清除，C14 确认后的重触发须正常放行。
        var clearConfirms = function () {
            if (elt.dataset) {
                delete elt.dataset.mbxBodyOk;
                delete elt.dataset.mbxSubjOk;
            }
        };
        if (!p || !p.value) {
            ev.preventDefault();
            clearConfirms();
            var h = hidden();
            if (h) h.value = '';
            note('请先选择定时发送时刻（或点击「发送」立即发送）');
            return;
        }
        var err = mbxSchedValidationError(p.value, Date.now());
        if (err) {
            ev.preventDefault();
            clearConfirms();
            note(err);
        }
    });
})();
// --- R10 sched capture core END ---

// ---------- 撰写页：发送前预校验（M1-2） ----------
// 挂 htmx:configRequest、精确匹配发送按钮（存草稿允许不完整内容，不校验）。
// preventDefault 即取消本次请求（htmx 在全部监听器执行完后统一检查），
// 此时 beforeRequest 未触达，hx-disabled-elt 不会留死锁禁用态。
// 校验顺序：无收件人（硬拦）→ 空正文（无附件硬拦 / 有附件确认）→ 无主题（确认）。
// C14：两个「已确认」标志只在 htmx:afterRequest（一次真实请求结束）清理，
// 放行分支不得 delete——否则「空正文 + 空主题」第二次点击时 bodyOk 已没了，
// 会再弹一次正文确认，变成 3 次弹窗 / 4 次请求。
// --- C14 compose confirm core START ---
// 具名函数便于 e2e/unit/compose-confirm.test.mjs 用 Node vm 直接驱动这段状态机。
function mbxComposePrecheck(ev) {
    // R22 P2：前序 capture 监听器（sched capture）已 preventDefault——本次
    // 请求已被取消，不能再弹空正文/空主题确认并置位标志：置位后 550ms 重触发
    // 仍会被 sched capture 拦下，用户选好时刻后两个确认被静默跳过直接投递。
    if (ev.defaultPrevented) return;
    var detail = ev.detail || {};
    var elt = detail.elt;
    if (!elt || !elt.matches || !elt.matches('button[hx-post="/compose/send"]')) return;
    var form = elt.closest('form');
    if (!form) return;
    // 每次校验先清旧错误条：校验失败插入新条，修正后重发则干净出发
    // （不放行态残留误导"仍未通过"），服务端错误条不受影响（无 .precheck 类）
    var card = form.closest('.compose-card');
    var oldNote = card && card.querySelector('.compose-note.precheck');
    if (oldNote) oldNote.remove();
    var field = function (name) {
        var el = form.querySelector('[name="' + name + '"]');
        return el ? String(el.value || '').trim() : '';
    };
    // 拦截：表单顶部错误条（.err 复用服务端错误样式；.precheck 供下次先清旧条）
    var fail = function (msg) {
        // R30：这是「请求被硬拦」的第三条路径——不发请求就不会触发
        // htmx:afterRequest，也不是确认框取消（不走 onCancel）。不清标志会让
        // 空正文/空主题的确认在修好收件人后被静默跳过，直接投递。
        if (elt.dataset) {
            delete elt.dataset.mbxBodyOk;
            delete elt.dataset.mbxSubjOk;
        }
        if (card) {
            var note = document.createElement('div');
            note.className = 'compose-note err precheck';
            note.textContent = msg;
            card.insertBefore(note, card.firstChild);
        }
        ev.preventDefault();
    };
    // 1) 收件人：to + cc + bcc 均空——SMTP 必拒，前端即时拦下，避免
    //    "存进草稿→入队→异步发失败"一轮往返才见错误（纯密送是合法形态）
    if (!field('to_addrs') && !field('cc_addrs') && !field('bcc_addrs')) {
        fail('请填写收件人、抄送或密送后再发送');
        return;
    }
    // 2) 正文：按当前模式取值。HTML 模式以 DOM 探针判定——wangEditor
    //    空内容 getHtml() 返回 <p><br></p>，textContent 为空即可判空；
    //    只有图片（无文字）视为有正文（贴图发送是完整语义）
    var modeEl = form.querySelector('#body-mode');
    var htmlMode = modeEl && modeEl.value === 'html' && mbxEditor;
    var emptyBody;
    if (htmlMode) {
        var probe = document.createElement('div');
        probe.innerHTML = mbxEditor.getHtml();
        emptyBody = (probe.textContent || '').trim() === '' && !probe.querySelector('img');
    } else {
        var ta = form.querySelector('#body-text');
        emptyBody = !ta || !(ta.value || '').trim();
    }
    if (emptyBody) {
        // 有附件/已保存附件时空正文是合法诉求（"只发附件"），降级为确认
        var kept = form.querySelector('#keep-ids');
        var hasAttach = pickedPaths.length > 0;
        if (!hasAttach && kept) {
            try { hasAttach = JSON.parse(kept.value || '[]').length > 0; } catch (e) { /* 空串按无附件 */ }
        }
        if (!hasAttach) {
            fail('正文不能为空；如只想发送附件，请在正文补充一句说明');
            return;
        }
        // 页面内模态确认（原 window.confirm 在 macOS WKWebView 不弹窗且恒返
        // false，空正文带附件的邮件根本发不出去）。确认后带标志重触发：
        // 重入校验时凭标志放行，避免再次弹窗死循环
        if (elt.dataset.mbxBodyOk !== '1') {
            ev.preventDefault();
            // A10 onCancel：取消（点遮罩/Esc/返回修改）= 用户回到编辑态——本次
            // 链路已置位的确认标志全部作废（bodyOk 丢失或 subjOk 残留都会
            // 让「改完再清空」的下一轮静默跳过确认）。放行分支照旧不清（C14）
            var resetConfirmed = function () {
                delete elt.dataset.mbxBodyOk;
                delete elt.dataset.mbxSubjOk;
            };
            mbxConfirmLeave('正文为空，仅发送附件，确定吗？', function () {
                elt.dataset.mbxBodyOk = '1';
                // 550ms 后重触发：避开按钮 hx-trigger 的 500ms 防抖窗口
                setTimeout(function () { elt.click(); }, 550);
            }, '仍要发送', '返回修改', resetConfirmed);
            return;
        }
        // C14：不放行态的 delete 已移除，标志留给 afterRequest 统一清理
    }
    // 3) 主题为空：确认放行（企业邮件无主题易被过滤/忽视，确认防手滑）。
    //    同样走页面内模态（window.confirm 在 macOS 不可用），独立标志防与
    //    正文确认叠加时互相吞
    if (!field('subject')) {
        if (elt.dataset.mbxSubjOk !== '1') {
            ev.preventDefault();
            // A10 onCancel：主题确认被取消 = 整条确认链路作废（此时 bodyOk
            // 常已置位——不清掉就成了 audit A10 的核心复现路径）
            var resetConfirmed2 = function () {
                delete elt.dataset.mbxBodyOk;
                delete elt.dataset.mbxSubjOk;
            };
            mbxConfirmLeave('主题为空，确定直接发送吗？', function () {
                elt.dataset.mbxSubjOk = '1';
                setTimeout(function () { elt.click(); }, 550);
            }, '仍要发送', '返回修改', resetConfirmed2);
            return;
        }
        // C14：同上，不在放行分支清标志
    }
}
document.body.addEventListener('htmx:configRequest', mbxComposePrecheck);

// R40 / C14：一次真实请求结束后（成功或失败）两个"已确认"标志都清掉。
// 这是**唯一**清理点：放行分支只置位不 delete（C14），否则「空正文 + 空主题」
// 第二次点击会因 bodyOk 已丢而回到正文确认，多一轮弹窗与请求。请求失败/
// 被后续校验拦下时也在这里清，避免下次点发送静默跳过确认。取消
// （preventDefault，未发请求）不会进这里，但那条路径本就没置位。
function mbxComposeConfirmReset(ev) {
    var elt = ev.detail && ev.detail.elt;
    if (!elt || !elt.dataset || !elt.matches) return;
    if (!elt.matches('button[hx-post="/compose/send"]')) return;
    delete elt.dataset.mbxBodyOk;
    delete elt.dataset.mbxSubjOk;
}
document.body.addEventListener('htmx:afterRequest', mbxComposeConfirmReset);
// --- C14 compose confirm core END ---

function mbxRtInit() {
    if (!document.getElementById('editor-container')) return;
    // 富文本模式（回复/转发 HTML 邮件、HTML 草稿）：直接挂载，初始内容
    // 来自服务端净化的 blockquote/正文；纯文本模式保持 textarea（升级按钮触发）
    const box = document.getElementById('body-html-box');
    if (box && !box.hidden) {
        mbxBuildEditor(mbxReadInitialHtml());
    }
}
document.addEventListener('DOMContentLoaded', mbxRtInit);

// ---------- 设置页保存按钮：配置无变化时禁用 ----------
// 进入/保存后按表单当前值建立基线；任一表单控件变化即启用保存，无修改则保持禁用。
// 排除 disabled（服务端只读字段）与 submit/button/file；password 空=保持不变，
// 清回空串视为无变化。开关（.toggle）改的是 hidden 值：click 后补一次刷新（R43）。
// 基线在每次 htmx:afterSettle 全量重建，且取「当前 DOM 里的表单」——切 tab 是
// outerHTML 换整块，事件里的节点是旧的（R46）。
// window.mbxPaneDirty：同一基线的脏判定，供离开确认复用（R45：改回原值即不脏）。
// --- P7 settings snapshot core START ---
function mbxSnapshotForm(form) {
    var out = {}, els = form.querySelectorAll('input, select, textarea');
    for (var i = 0; i < els.length; i++) {
        var el = els[i];
        if (el.disabled || !el.name) continue;
        var t = (el.type || '').toLowerCase();
        if (t === 'submit' || t === 'button' || t === 'file') continue;
        // 第七轮 P2-5：同名 radio 逐个覆盖时，最后一个未选中项会把
        // 快照写回空串——「首次拉取范围」7/30/90 互改恒不被识别为脏。
        // radio 只取 checked 项；未选中的直接跳过。
        if (t === 'radio') {
            if (el.checked) out[el.name] = el.value;
            continue;
        }
        out[el.name] = t === 'checkbox' ? (el.checked ? el.value : '') : el.value;
    }
    return JSON.stringify(out);
}
// --- P7 settings snapshot core END ---
(function () {
    var base = typeof WeakMap !== 'undefined' ? new WeakMap() : null;
    var snapshot = mbxSnapshotForm;
    function paneForms() {
        var p = document.getElementById('settings-pane');
        if (!p) return [];
        return Array.prototype.slice.call(p.querySelectorAll('form'));
    }
    function paneForm(node) {
        return node && node.closest ? node.closest('#settings-pane form') : null;
    }
    function refresh(form) {
        if (!base || !form) return;
        var b = form.querySelector('button[type="submit"]');
        if (!b) return;
        // 没有基线（表单刚换入、尚未重建）时保持可点，避免把用户锁死
        b.disabled = base.has(form) && base.get(form) === snapshot(form);
    }
    window.mbxPaneDirty = function () {
        if (!base) return false;
        return paneForms().some(function (f) {
            return base.has(f) && base.get(f) !== snapshot(f);
        });
    };
    // rebaselineAll(scope)：只重建本次 htmx 换入子树覆盖 #settings-pane 的表单。
    // 旧实现无视 swap 来源全量重建——侧栏收取状态（every 10s 轮询）的 settle
    // 落在「已填写、未提交」窗口时，会把已填值误存为新基线，保存按钮禁死、
    // 提交静默失败（E2E 06 F5a 逐轮复现）。target 与 pane 有 id 关系才重建；
    // 注意设置页 swap 都是 outerHTML，ev.detail.target 是换出前的旧节点（同
    // id），DOM 包含关系对新节点不成立，必须按 id 判（自身或祖先含 pane）。
    // R14：不能把「scope 是 pane 的后代」也算命中——测试连接按钮 hx-target
    // 是 #smtp-result（pane 内局部 swap），其 settle 会把当前编辑值误存为新
    // 基线，保存按钮立刻变灰、切 tab 不再提示未保存，改动静默丢失。
    // --- R14 settings rebaseline core START ---
    function rebaselineAll(scope) {
        if (!base) return;
        var pane = document.getElementById('settings-pane');
        if (!pane) return;
        if (scope) {
            var hit = scope.id === 'settings-pane'
                || (scope.querySelector && scope.querySelector('#settings-pane'));
            if (!hit) return;
        }
        paneForms().forEach(function (f) {
            if (!f.querySelector('button[type="submit"]')) return;
            base.set(f, snapshot(f));
            refresh(f);
        });
    }
    // --- R14 settings rebaseline core END ---
    document.addEventListener('input', function (ev) { refresh(paneForm(ev.target)); });
    document.addEventListener('change', function (ev) { refresh(paneForm(ev.target)); });
    // .toggle 的 onclick 先改 hidden 值，事件冒泡到这里时快照已是新值
    document.addEventListener('click', function (ev) {
        var t = ev.target;
        var f = paneForm(t);
        if (f && t.classList && t.classList.contains('toggle')) refresh(f);
    });
    document.body.addEventListener('htmx:afterSettle', function (ev) {
        rebaselineAll(ev.detail && ev.detail.target);
    });
    document.addEventListener('DOMContentLoaded', function () {
        rebaselineAll(document.getElementById('settings-pane'));
    });
})();

// ---------- 列表批量操作（M1-1）：页内精确 + 跨页全选 ----------
// 状态机：
// - ids 模式：勾选的行 id 集合（页内）；
// - all 模式：表头全选触发跨页全选，exclude 为反勾选集合
//   （「选择全部 N 封」> 全部 N 封 · 排除 k 封）
// 提交两种形态：ids=[..] 或 select_all=1&exclude_ids=[..]（附列表筛选上下文）
// 操作后服务端回 mail_list 片段（#list-area 整段换入）+ mbx:fetchDone（边栏）
(function () {
    var stateBox = { mode: 'ids', ids: [], exclude: [], total: 0 };

    function val(id) {
        var el = document.getElementById(id);
        return el ? el.value : '';
    }
    function num(id) {
        return parseInt(val(id), 10) || 0;
    }
    // 当前筛选的检索态：检索场景禁用跨页全选（前后端口径一致）。
    // 第十一轮 P2-3：后端 has_search 涵盖 q/from/df/dt/att，前端此前只判 ba-q，
    // 导致高级筛选下仍显示可点入口、点了却被后端拒绝（并触发批量错误）。
    // R18：抽成纯函数供 vm 真值表测试；旧静态 contains 护栏把 !== 改成 === 仍全绿。
    // --- R18 isSearch core START ---
    function mbxBatchIsSearch(get) {
        return (get('ba-q') || '').trim() !== ''
            || (get('ba-from') || '').trim() !== ''
            || (get('ba-df') || '').trim() !== ''
            || (get('ba-dt') || '').trim() !== ''
            || get('ba-att') === '1';
    }
    // --- R18 isSearch core END ---
    function isSearch() { return mbxBatchIsSearch(val); }

    function bar() { return document.getElementById('batch-bar'); }
    function items() {
        return Array.prototype.slice.call(document.querySelectorAll('.mbx-item'));
    }

    function selectedCount() {
        return mbxBatchSelectedCount(stateBox);
    }

    function render() {
        if (!bar()) return;
        var n = selectedCount();
        var countEl = document.getElementById('ba-count');
        var allLink = document.getElementById('ba-select-all');
        // 工具栏常驻：按选中数切换按钮禁用态（位置固定不跳动）
        var btns = document.querySelectorAll('#batch-bar [data-batch], #batch-bar #ba-clear');
        Array.prototype.forEach.call(btns, function (b) { b.disabled = n === 0; });
        if (!countEl) return;
        if (stateBox.mode === 'all') {
            var ex = stateBox.exclude.length;
            countEl.textContent = ex > 0
                ? '已选全部 ' + stateBox.total + ' 封 · 排除 ' + ex + ' 封'
                : '已选全部 ' + stateBox.total + ' 封';
            if (allLink) allLink.hidden = true;
        } else {
            countEl.textContent = n > 0 ? '已选 ' + n + ' 封' : '';
            // 跨页入口：非检索态即显示「选择全部 N 封」（总命中 = 筛选全集上限；
            // 单页亦显示——点即全选当前筛选全部，语义确定，用户不需记"有无下一页"）
            if (allLink) {
                allLink.hidden = isSearch() || n === 0;
                allLink.textContent = '选择全部 ' + stateBox.total + ' 封';
            }
        }
        // 表头三态
        var all = document.getElementById('batch-all');
        if (all) {
            var checked = items().filter(function (c) { return c.checked; }).length;
            all.checked = checked > 0 && checked === items().length;
            all.indeterminate = checked > 0 && checked < items().length;
        }
    }

    function resetSelection() {
        stateBox = { mode: 'ids', ids: [], exclude: [], total: num('ba-total') };
        items().forEach(function (c) { c.checked = false; });
        render();
    }

    function collectIds() {
        return items().filter(function (c) { return c.checked; })
            .map(function (c) { return parseInt(c.value, 10); });
    }

    function apply(action, confirmMsg) {
        var params = new URLSearchParams();
        params.set('action', action);
        params.set('folder', val('ba-folder') || 'inbox');
        params.set('unread', val('ba-unread') || '0');
        params.set('external', val('ba-external') || '0');
        var q = (val('ba-q') || '').trim();
        if (q) params.set('q', q);
        params.set('page', val('ba-page') || '1');
        // 每页条数（M4/紧凑化）：批量后回列表片段保持用户的分页规格
        var per = val('ba-per');
        if (per && per !== '10') params.set('per', per);
        // 排序（A2）：非默认才带，批量后列表片段保持当前排序
        var sort = val('ba-sort');
        if (sort && sort !== 'date_desc') params.set('sort', sort);
        // 高级检索（B1）：批量后列表片段保持筛选条件
        var from = (val('ba-from') || '').trim();
        if (from) params.set('from', from);
        var df = val('ba-df');
        if (df) params.set('df', df);
        var dt = val('ba-dt');
        if (dt) params.set('dt', dt);
        if (val('ba-att') === '1') params.set('att', '1');
        mbxBatchSelectionParams(stateBox, params);
        // 批量删除确认：页面内模态（原 window.confirm 在 macOS WKWebView
        // 不弹窗恒返 false，批量删除会静默失效）
        var submit = function () {
            // R17 P2：与 mbxRefreshList/Side 同口径——传输层失败（onerror/
            // timeout，不到服务端、不触发全局 responseError）时 Promise reject
            // 无 catch 会成 unhandledRejection，界面「点了没反应」、勾选不变。
            htmx.ajax('POST', '/emails/batch', {
                target: '#list-area', swap: 'outerHTML',
                values: Object.fromEntries(params.entries())
            }).catch(function () {
                if (typeof mbxToast === 'function') {
                    mbxToast('批量操作失败，请稍后重试', 'err', 6000);
                }
            });
        };
        if (confirmMsg) {
            mbxConfirmLeave(confirmMsg, submit, '确定删除', '取消');
            return;
        }
        submit();
    }

    function confirmText(action) {
        var n = selectedCount();
        if (action === 'delete') {
            var noun = val('ba-folder') === 'draft' ? '封草稿' : '封邮件';
            return '确定删除选中的 ' + n + ' ' + noun + '？删除后无法恢复（含附件）。';
        }
        return null;
    }

    document.body.addEventListener('change', function (ev) {
        var t = ev.target;
        if (!t.classList) return;
        if (t.id === 'batch-all') {
            if (t.checked) {
                // 表头全选：若跨页可用则提示入口，仍先做页内全选
                items().forEach(function (c) { c.checked = true; });
                stateBox.mode = 'ids';
                stateBox.ids = collectIds();
            } else {
                // 取消全选：若在跨页模式则整体退出，否则清页内
                resetSelection();
            }
            render();
            return;
        }
        if (t.classList.contains('mbx-item')) {
            var id = parseInt(t.value, 10);
            if (stateBox.mode === 'all') {
                // 跨页模式下行勾选 = 排除/撤销排除
                var idx = stateBox.exclude.indexOf(id);
                if (t.checked && idx >= 0) stateBox.exclude.splice(idx, 1);
                if (!t.checked && idx < 0) stateBox.exclude.push(id);
            } else {
                stateBox.ids = collectIds();
            }
            render();
        }
    });

    document.body.addEventListener('click', function (ev) {
        var t = ev.target;
        if (!t.closest) return;
        // 复选框位于行链接之外的独立 label 内（2026-11-03 结构修正）：
        // 原生勾选/原生 change 事件天然工作，无需任何 click 拦截
        var allLink = t.closest('#ba-select-all');
        if (allLink) {
            ev.preventDefault();
            stateBox.mode = 'all';
            stateBox.exclude = [];
            items().forEach(function (c) { c.checked = true; });
            render();
            return;
        }
        var clearBtn = t.closest('#ba-clear');
        if (clearBtn) {
            resetSelection();
            return;
        }
        var btn = t.closest('[data-batch]');
        if (btn) {
            var action = btn.getAttribute('data-batch');
            var sel = selectedCount();
            if (sel === 0) return;
            apply(action, confirmText(action));
        }
    });

    // 片段换入（首次加载/批量操作返回）重建基线
    function init() {
        if (!bar()) return;
        stateBox = { mode: 'ids', ids: [], exclude: [], total: num('ba-total') };
        render();
    }
    // C15：行片段（#mail-list）单独换入时**不重置**状态机，只按 stateBox
    // 重建勾选。旧实现换完行什么也不做，于是「已选 N 封」还在、行却全空，
    // 批量删除会作用到用户看不见的行。
    function reapplySelection() {
        var rows = items();
        var plan = mbxSelectionPlan(stateBox, rows.map(function (c) {
            return parseInt(c.value, 10);
        }));
        rows.forEach(function (c, i) { c.checked = plan[i]; });
        if (stateBox.mode === 'ids') stateBox.ids = collectIds();
        stateBox.total = num('ba-total') || stateBox.total;
        render();
    }
    document.body.addEventListener('mbx:listRowsRefreshed', reapplySelection);
    document.body.addEventListener('htmx:afterSwap', function (ev) {
        if (ev.detail && ev.detail.target && ev.detail.target.id === 'list-area') init();
    });
    document.addEventListener('DOMContentLoaded', init);
})();

// ---------- 邮件模板插入（B2） ----------
// 纯文本模式：在 textarea 光标处插入 body_text，光标落到末尾；
// 富文本模式：优先 dangerouslyInsertHtml(body_html)，空则把文本转义为段落；
// 插入后下拉复位，避免重复选择同一项不触发 change
(function () {
    var sel = document.getElementById('tpl-select');
    if (!sel) return;
    sel.addEventListener('change', function () {
        var opt = sel.options[sel.selectedIndex];
        if (!opt || !opt.value) return;
        var text = opt.dataset.text || '';
        var html = opt.dataset.html || '';
        var mode = document.getElementById('body-mode');
        var isHtml = mode && mode.value === 'html';
        if (isHtml && window.mbxEditor) {
            if (!html.trim()) {
                html = '<p>' + escapeHtml(text).replace(/\r?\n/g, '<br>') + '</p>';
            }
            // 先聚焦再插：wangEditor 未聚焦时 dangerouslyInsertHtml 会落到
            // 文档末尾（且内部选区不刷新）；focus() 恢复上次光标位置
            try { window.mbxEditor.focus(); } catch (e) { /* 忽略 */ }
            if (typeof window.mbxEditor.dangerouslyInsertHtml === 'function') {
                window.mbxEditor.dangerouslyInsertHtml(html);
            } else {
                window.mbxEditor.setHtml((window.mbxEditor.getHtml() || '') + html);
            }
        } else {
            var ta = document.getElementById('body-text');
            if (ta) {
                var start = ta.selectionStart || 0;
                var end = ta.selectionEnd || 0;
                ta.value = ta.value.slice(0, start) + text + ta.value.slice(end);
                ta.selectionStart = ta.selectionEnd = start + text.length;
                ta.focus();
            }
        }
        sel.selectedIndex = 0;
    });
})();

// ---------- 高级检索面板（B1） ----------
// 搜索框右侧 ⚙ 切换面板；清除筛选清空四项后提交（保留 folder/排序/每页）。
// 用事件委托：htmx 局部换入 topbar/adv-panel 后新元素仍生效（2026-11-05 修复点击失效）
document.addEventListener('click', function (ev) {
    var t = ev.target;
    if (!t || !t.closest) return;
    var panel = document.getElementById('adv-panel');
    var toggle = t.closest('#adv-toggle');
    if (toggle && panel) {
        panel.hidden = !panel.hidden;
        if (!panel.hidden) {
            var first = panel.querySelector('input[name="from"]');
            if (first) first.focus();
        }
        return;
    }
    var clear = t.closest('#adv-clear');
    if (clear && panel) {
        ['from', 'df', 'dt'].forEach(function (n) {
            var el = panel.querySelector('input[name="' + n + '"]');
            if (el) el.value = '';
        });
        var att = panel.querySelector('input[name="att"]');
        if (att) att.checked = false;
        panel.submit();
    }
});

// ---------- 键盘快捷键（A3） ----------
// 列表：j / ↓ 下移、k / ↑ 上移、Enter / o 打开选中、/ 聚焦搜索、n 新建邮件
// 详情：r 回复、f 转发、Esc 返回列表
// 输入框 / textarea / select / contenteditable 内的按键一律放行（Esc 仅失焦），
// 不打断打字；附件预览打开时 Esc 归预览模块，避免同时退出两层
// --- P8 shortcut core START ---
(function () {
    var inField = function (el) {
        if (!el) return false;
        var tag = (el.tagName || '').toLowerCase();
        return tag === 'input' || tag === 'textarea' || tag === 'select' || el.isContentEditable;
    };
    // 第八轮 P2-4：焦点在 button/a/[role=button] 上时，Enter/Space 属该控件的
    // 原生激活，快捷键不得 preventDefault + location.href 劫持（否则「标已读」
    // 「收取」等按钮键盘路径整体失效）。
    var onInteractive = function (el) {
        return !!(el && el !== document.body && el !== document.documentElement &&
            el.closest && el.closest('button, a[href], [role=button]'));
    };
    var focusIdx = -1;
    var rows = function () {
        return Array.prototype.slice.call(document.querySelectorAll('#mail-list .mail-row'));
    };
    var paint = function () {
        var list = rows();
        if (focusIdx >= list.length) focusIdx = list.length - 1;
        list.forEach(function (r, i) { r.classList.toggle('kb-focus', i === focusIdx); });
        if (focusIdx >= 0 && list[focusIdx]) {
            list[focusIdx].scrollIntoView({ block: 'nearest' });
        }
    };
    document.addEventListener('keydown', function (ev) {
        if (ev.metaKey || ev.ctrlKey || ev.altKey) return;
        if (inField(ev.target)) {
            if (ev.key === 'Escape') ev.target.blur();
            return;
        }
        // 第十轮 P2-6：守卫泛化到所有模态——焦点陷阱只挡指针与 Tab，不挡
        // document 上的 keydown。确认框 / 迁移遮罩打开时 r/f/n/j 同样会跳页。
        var modalIds = ['preview-modal', 'mbx-leave-confirm', 'migrate-mask'];
        var anyModalOpen = false;
        for (var mi = 0; mi < modalIds.length; mi++) {
            var md = document.getElementById(modalIds[mi]);
            if (md && !md.hidden) { anyModalOpen = true; break; }
        }
        if (anyModalOpen && ev.key !== 'Escape') return;
        if (ev.key === 'Escape') {
            if (anyModalOpen) return; // 各模态自己的 handler 处理（已 stop 传播）
            var back = document.querySelector('.topbar .back');
            if (back) { ev.preventDefault(); back.click(); }
            return;
        }
        var list = document.getElementById('mail-list');
        if (list) {
            var items = rows();
            if (!items.length) return;
            if (ev.key === 'j' || ev.key === 'ArrowDown') {
                ev.preventDefault();
                focusIdx = Math.min(items.length - 1, focusIdx + 1);
                paint();
            } else if (ev.key === 'k' || ev.key === 'ArrowUp') {
                ev.preventDefault();
                focusIdx = focusIdx < 0 ? 0 : Math.max(0, focusIdx - 1);
                paint();
            } else if (ev.key === 'Enter' || ev.key === 'o') {
                if (onInteractive(document.activeElement)) return; // 让按钮/链接的原生激活走完
                if (focusIdx < 0) { focusIdx = 0; paint(); return; }
                var link = items[focusIdx] && items[focusIdx].querySelector('.mr-link');
                if (link) { ev.preventDefault(); window.location.href = link.href; }
            } else if (ev.key === '/') {
                var box = document.querySelector('form.search input[name="q"]');
                if (box) { ev.preventDefault(); box.focus(); }
            } else if (ev.key === 'n') {
                ev.preventDefault();
                window.location.href = '/compose';
            }
            return;
        }
        var detail = document.querySelector('.mail-detail');
        if (detail) {
            if (ev.key === 'r') {
                var reply = detail.querySelector('a[href*="reply_to="]');
                if (reply) { ev.preventDefault(); window.location.href = reply.href; }
            } else if (ev.key === 'f') {
                var fwd = detail.querySelector('a[href*="forward_from="]');
                if (fwd) { ev.preventDefault(); window.location.href = fwd.href; }
            }
        }
    });
})();
// --- P8 shortcut core END ---

// ---------- 撰写页：离开前未保存确认 ----------
// --- R17 compose leave core START ---
// 编辑过但未保存/发送时，点链接离开弹页面内确认模态（Tauri 的 macOS WKWebView
// 不支持 window.confirm，故用 mbxConfirmLeave）。edited 标记由输入事件置位，
// 自动保存/存草稿成功后清零（已落库不再提示）。
(function () {
    function composeForm() {
        var el = document.getElementById('autosave-hint');
        return el ? el.closest('form') : null;
    }
    if (!composeForm()) return; // 非撰写页，不启用

    var edited = false;
    var leaving = false;
    var bypass = false;
    var ready = false;
    // 编辑器挂载后启用编辑标记（DOMContentLoaded 同步构建，稍延迟确保就绪）
    function arm() { ready = true; }
    if (document.readyState === 'loading') {
        document.addEventListener('DOMContentLoaded', function () { setTimeout(arm, 0); });
    } else {
        setTimeout(arm, 0);
    }
    function isDirty() { return edited; }

    function markEdited(ev) {
        var f = composeForm();
        if (!f || !f.contains(ev.target)) return;
        if (!ready) return;
        edited = true;
        var hint = document.getElementById('autosave-hint');
        if (hint) hint.innerHTML = MBX_IC.dot + ' 未保存';
    }
    document.body.addEventListener('input', markEdited, true);
    document.body.addEventListener('change', markEdited, true);

    // 保存/自动保存成功 → 已落库，清除未保存标记
    document.body.addEventListener('htmx:afterRequest', function (ev) {
        var d = ev.detail || {};
        var reqPath = String((d.pathInfo && d.pathInfo.requestPath) || d.path || '');
        var xhr = d.xhr;
        // 仅显式「存草稿」(/compose/draft) 成功才清除未保存标记；
        // 静默自动保存(/compose/autosave)不计入——有编辑时离开始终提醒，
        // 直到用户显式存草稿或发送（否则自动保存会提前把提醒"吃掉"）
        if (xhr && xhr.status >= 200 && xhr.status < 300 &&
            reqPath.indexOf('/compose/draft') >= 0) {
            edited = false;
        }
    });

    // R17 P1：与设置页同口径——leaving 只在请求**真正发出**时置位。
    // 旧实现在 click 阶段置位，但撰写页 configRequest 有两条 preventDefault
    // 路径（收件人为空/空正文确认框点「返回修改」），请求根本没发、beforeRequest
    // 未触达，leaving 卡死 → beforeunload 直接放行，未保存正文静默丢失。
    document.body.addEventListener('htmx:beforeRequest', function (ev) {
        var d = ev.detail || {};
        // 按请求路径判定（不依赖 elt 是 form 还是 button：存草稿走 form submit、
        // 发送走 button hx-post），只有 /compose/send 与 /compose/draft 是
        // 「已保存意图」；autosave/fetch 等其他请求不得置位。
        var path = String((d.pathInfo && d.pathInfo.requestPath) || d.path || '');
        if (path.indexOf('/compose/send') >= 0 || path.indexOf('/compose/draft') >= 0) {
            leaving = true;
        }
    });
    // 请求发出但失败（网络错误/4xx/5xx）或 HTML5 校验拦截 → 复位，
    // 让 beforeunload 重新按 isDirty 提醒（设置页 R14 同款）
    document.body.addEventListener('htmx:responseError', function () { leaving = false; });
    // R43 P2：htmx 2.0.6 的 g.onerror 只派发 afterRequest + sendError，**不**
    // 派发 responseError（后者只在 HTTP 错误状态分支）。网络/协议层失败时
    // leaving 会永远卡 true，beforeunload 短路脏判定 → 未保存正文静默丢失。
    // afterRequest 覆盖所有失败形态（含 status=0），sendError 兜底事件顺序。
    document.body.addEventListener('htmx:afterRequest', function (ev) {
        var d = ev && ev.detail ? ev.detail : {};
        var xhr = d.xhr;
        if (xhr && xhr.status >= 200 && xhr.status < 300) return;
        leaving = false;
    });
    document.body.addEventListener('htmx:sendError', function () { leaving = false; });
    document.addEventListener('invalid', function () { leaving = false; }, true);

    // 链接离开 → 自定义模态确认（确认后跳转，避免二次拦截）
    document.addEventListener('click', function (ev) {
        if (bypass) return;
        var a = ev.target && ev.target.closest ? ev.target.closest('a[href]') : null;
        if (!a) return;
        var href = a.getAttribute('href') || '';
        if (!href || href.charAt(0) === '#' || href.indexOf('javascript:') === 0 || a.target === '_blank') return;
        if (!isDirty()) return;
        ev.preventDefault();
        ev.stopPropagation();
        var dest = a.href;
        mbxConfirmLeave('邮件尚未保存或发送，离开将丢失未保存的内容。\n可先点「存草稿」保存。', function () {
            leaving = true;
            bypass = true;
            window.location.href = dest;
        });
    }, true);

    window.addEventListener('beforeunload', function (ev) {
        if (leaving) return;
        if (isDirty()) {
            ev.preventDefault();
            ev.returnValue = '';
            return '';
        }
    });
})();
// --- R17 compose leave core END ---

// ---------- 设置页：离开前未保存确认 ----------
// 覆盖：切换 tab（hx-get 替换 #settings-pane）、点侧栏/其他链接离开、刷新/关闭。
// Tauri WKWebView 不支持 window.confirm，统一用页面内模态 mbxConfirmLeave。
// 脏判定复用上面的基线比较（window.mbxPaneDirty）：改完再改回原值即视为未修改，
// 不再像旧实现那样用一个只涨不落的布尔（R45）；开关类控件同样计入（R43）。
(function () {
    function paneRoot() { return document.getElementById('settings-pane'); }
    if (!paneRoot()) return; // 非设置页

    var leaving = false;
    var bypass = false;

    function isDirty() { return !!(window.mbxPaneDirty && window.mbxPaneDirty()); }

    // 切换 tab（span.stab：hx-get 替换 pane）——有未保存修改先确认
    document.addEventListener('click', function (ev) {
        if (bypass) return;
        var tab = ev.target && ev.target.closest ? ev.target.closest('.settings-tabs .stab') : null;
        if (!tab) return;
        if (!isDirty()) return;
        ev.preventDefault();
        ev.stopPropagation();
        if (ev.stopImmediatePropagation) ev.stopImmediatePropagation();
        mbxConfirmLeave('设置尚未保存，切换后将丢失未保存的修改。', function () {
            leaving = true;
            bypass = true;
            tab.click();
            setTimeout(function () { bypass = false; }, 0);
        });
    }, true);

    // 离开设置页的链接导航（侧栏 / 返回等）
    document.addEventListener('click', function (ev) {
        if (bypass) return;
        var a = ev.target && ev.target.closest ? ev.target.closest('a[href]') : null;
        if (!a) return;
        var href = a.getAttribute('href') || '';
        if (!href || href.charAt(0) === '#' || href.indexOf('javascript:') === 0 || a.target === '_blank') return;
        if (!isDirty()) return;
        ev.preventDefault();
        ev.stopPropagation();
        var dest = a.href;
        mbxConfirmLeave('设置尚未保存，离开将丢失未保存的修改。', function () {
            leaving = true;
            bypass = true;
            window.location.href = dest;
        });
    }, true);

    // 保存意图只在 htmx 请求**真正发出**后成立（R14）：旧实现在 click 阶段
    // 就置 leaving，HTML5 required 拦截（无请求）或服务器 4xx/5xx（不 swap）
    // 时 leaving 卡在 true，beforeunload 直接放行，脏表单静默丢失。
    // --- R14 settings leaving core START ---
    document.body.addEventListener('htmx:beforeRequest', function (ev) {
        var elt = ev.detail && ev.detail.elt;
        if (elt && elt.closest && elt.closest('button[hx-post*="/save"], button[type="submit"]')) {
            leaving = true;
        }
    });
    document.body.addEventListener('htmx:responseError', function () { leaving = false; });
    // R43 P2：与撰写页同口径——网络/协议层失败只派发 afterRequest + sendError，
    // 不派发 responseError；不复位会让保存失败后刷新静默丢配置修改。
    document.body.addEventListener('htmx:afterRequest', function (ev) {
        var d = ev && ev.detail ? ev.detail : {};
        var xhr = d.xhr;
        if (xhr && xhr.status >= 200 && xhr.status < 300) return;
        leaving = false;
    });
    document.body.addEventListener('htmx:sendError', function () { leaving = false; });
    // required 校验失败：invalid 不冒泡，用 capture 捕获
    document.addEventListener('invalid', function () { leaving = false; }, true);

    // 保存成功 / 切换 tab 后 pane 被替换 → 基线在 afterSettle 重建，这里只复位导航开关
    document.body.addEventListener('htmx:afterSwap', function (ev) {
        var t = ev.detail && ev.detail.target;
        if (t && t.id === 'settings-pane') { leaving = false; bypass = false; }
    });
    // --- R14 settings leaving core END ---

    window.addEventListener('beforeunload', function (ev) {
        if (leaving) return;
        if (isDirty()) {
            ev.preventDefault();
            ev.returnValue = '';
            return '';
        }
    });
})();

// ---------- 源码页（A3）：行号 + 一键复制 ----------
// 源码页为整页导航（非 htmx 局部替换），DOMContentLoaded 一次构建即可。
function mbBuildSourceGutter(wrap) {
    var pre = wrap.querySelector('.src-pre');
    var gutter = wrap.querySelector('.src-gutter');
    if (!pre || !gutter) return;
    var text = pre.textContent || '';
    var n = text.split('\n').length;
    if (text.charCodeAt(text.length - 1) === 10) n -= 1; // 尾随换行不占空行
    var nums = [];
    for (var i = 1; i <= n; i++) nums.push(String(i));
    gutter.textContent = nums.join('\n');
}

function mbCopyTextFallback(text) {
    var ta = document.createElement('textarea');
    ta.value = text;
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    try { document.execCommand('copy'); } catch (e) { /* 忽略 */ }
    document.body.removeChild(ta);
}

function mbSourceCopy(pre) {
    var btn = document.querySelector('.src-copy');
    if (!pre) return;
    var text = pre.textContent || '';
    var original = btn ? (btn.dataset.label || '复制') : '复制';
    function settle(label) {
        if (!btn) return;
        btn.dataset.label = original;
        btn.innerHTML = MBX_IC.check + ' ' + escapeHtml(label);
        setTimeout(function () { btn.textContent = original; }, 1500);
    }
    if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).then(
            function () { settle('已复制'); },
            function () { mbCopyTextFallback(text); settle('已复制'); }
        );
    } else {
        mbCopyTextFallback(text);
        settle('已复制');
    }
}

document.addEventListener('DOMContentLoaded', function () {
    document.querySelectorAll('.src-wrap').forEach(mbBuildSourceGutter);
});

document.addEventListener('click', function (e) {
    var btn = e.target && e.target.closest ? e.target.closest('.src-copy') : null;
    if (!btn) return;
    var pre = document.getElementById('src-content');
    if (pre) mbSourceCopy(pre);
});

// ---------- 设置·模板富文本编辑器（批次五） ----------
// 与撰写页正文逻辑完全一致：单一「内容」字段，纯文本可单向切换为富文本
// （同款 wangEditor），切换后不可降级回纯文本；提交时 body_mode 由切换状态
// 决定，后端 html 模式从 body_html 派生纯文本版（预览/纯文本插入回退）。
// 编辑表单藏在 <details> 里，编辑器惰性挂载（html 模式首次可见时才建），
// 避免一页挂 N 个。
var MBX_TPL_SEQ = 0;

// --- R20 tpl lifecycle core START ---
// R20 P2：模板 pane 切走/保存后整片 swap，旧字段节点连同 wangEditor 实例一起
// 被摘除，但实例内部的 DOM 监听/定时器不会自动释放——反复切 tab 会累积
// 泄漏。注册表记录每个已初始化字段，pane 换入前统一 destroy（与撰写页
// mbxBuildEditor 同口径）；新 pane 的 afterSwap 再重新惰性建。
var MBX_TPL_REGISTRY = [];
function mbxTplDestroyAll() {
    for (var i = 0; i < MBX_TPL_REGISTRY.length; i++) {
        var f = MBX_TPL_REGISTRY[i];
        if (f && f.__tplSt && f.__tplSt.ed) {
            try { f.__tplSt.ed.destroy(); } catch (e) { /* 已销毁则忽略 */ }
            f.__tplSt.ed = null;
        }
    }
    MBX_TPL_REGISTRY.length = 0;
}
document.body.addEventListener('htmx:beforeSwap', function (ev) {
    var t = ev.detail && ev.detail.target;
    if (t && t.id === 'settings-pane') mbxTplDestroyAll();
});
// --- R20 tpl lifecycle core END ---

// HTML → 纯文本：块级元素与 <br> 转换行，去标签留文本
function mbxHtmlToText(html) {
    var d = document.createElement('div');
    d.innerHTML = html || '';
    d.querySelectorAll('br').forEach(function (el) { el.replaceWith('\n'); });
    d.querySelectorAll('p,div,li,tr,h1,h2,h3,h4,blockquote').forEach(function (el) {
        el.insertAdjacentText('afterend', '\n');
    });
    return (d.textContent || '')
        .replace(/[ \t]+\n/g, '\n')
        .replace(/\n{3,}/g, '\n\n')
        .trim();
}

// wangEditor 的 selector 只接受字符串：给每个字段生成唯一 id
function mbxTplBuild(st) {
    if (st.ed) return;
    if (!window.wangEditor) {
        // 无编辑器（脚本未加载/异常）：降级为源码 textarea 输入
        st.mode = 'src';
        st.bar.hidden = true;
        st.area.hidden = true;
        st.ta.hidden = false;
        if (st.srcBtn) st.srcBtn.disabled = true;
        return;
    }
    st.area.id = st.area.id || 'tpl-ed-area-' + (++MBX_TPL_SEQ);
    st.bar.id = st.bar.id || 'tpl-ed-tb-' + MBX_TPL_SEQ;
    try {
        st.ed = wangEditor.createEditor({
            selector: '#' + st.area.id,
            html: st.ta.value,
            config: {
                placeholder: '输入模板内容…（表格 / 列表 / 颜色 / 链接）',
                MENU_CONF: {
                    uploadImage: {
                        customUpload: function (file, insertFn) {
                            var reader = new FileReader();
                            reader.onload = function () { insertFn(reader.result, file.name, ''); };
                            reader.readAsDataURL(file);
                        }
                    }
                }
            },
            mode: 'default'
        });
        wangEditor.createToolbar({
            selector: '#' + st.bar.id,
            editor: st.ed,
            config: { excludeKeys: ['group-video', 'fullScreen'] },
            mode: 'default'
        });
    } catch (e) {
        console.error('模板编辑器初始化失败', e);
        st.mode = 'src';
        st.bar.hidden = true;
        st.area.hidden = true;
        st.ta.hidden = false;
        if (st.srcBtn) st.srcBtn.disabled = true;
        return;
    }
    st.ed.on('change', function () {
        if (st.mode !== 'rich') return;
        st.ta.value = mbxTplNormalizeHtml(st.ed.getHtml());
        // 编辑器不产生表单 input 事件：补发一次，设置页的"保存"按钮才会由灰转亮
        st.ta.dispatchEvent(new Event('input', { bubbles: true }));
    });
    st.mode = 'rich';
    st.ta.hidden = true;
    st.bar.hidden = false;
    st.area.hidden = false;
}

// --- R10 tpl dirty core START ---
// R22 P3：富文本 HTML 写回 textarea 的统一归一。wangEditor 空内容输出
// <p><br></p>：去标签/实体/空白后为空则写空串，否则这段"空段落"会被当
// 有效 HTML 入库，产生空壳模板。change 路径与「富→源」切换共用。
// 与 DOM 无关（不依赖 mbxHtmlToText），便于 Node vm 原样驱动本段 core。
function mbxTplNormalizeHtml(h) {
    var text = (h || '').replace(/<[^>]*>/g, '').replace(/&nbsp;/gi, '')
        .replace(/\s+/g, '');
    return text ? h : '';
}

function mbxTplToggleSrc(st) {
    if (st.mode === 'rich') {
        // 富文本 → 源码：编辑器内容写回 textarea 展示
        st.ta.value = st.ed ? mbxTplNormalizeHtml(st.ed.getHtml()) : '';
        // 第十轮 P3-1：与编辑器 change / 单向升级路径对称——程序写 textarea
        // 也必须派发可冒泡 input，否则设置页脏判定/基线不刷新。
        st.ta.dispatchEvent(new Event('input', { bubbles: true }));
        st.ta.hidden = false;
        st.bar.hidden = true;
        st.area.hidden = true;
        st.mode = 'src';
        st.srcBtn.innerHTML = MBX_IC.pencil + ' 富文本';
    } else {
        mbxTplBuild(st);
        if (!st.ed) return;
        st.ed.setHtml(st.ta.value);
        st.ta.hidden = true;
        st.bar.hidden = false;
        st.area.hidden = false;
        st.mode = 'rich';
        st.srcBtn.innerHTML = MBX_IC.keyboard + ' HTML 源码';
    }
}
// --- R10 tpl dirty core END ---

// 纯文本 → 富文本：单向升级（与撰写页 mbxUpgradeHtml 一致），内容转为段落，
// 升级后隐藏纯文本区与升级按钮，body_mode 置 html；HTML 不可再降级回纯文本
function mbxTplUpgrade(st) {
    var box = st.plainBox.querySelector('textarea[name="body_text"]');
    var initial = '';
    if (box && box.value) {
        var esc = box.value
            .replace(/&/g, '&amp;')
            .replace(/</g, '&lt;')
            .replace(/>/g, '&gt;');
        initial = '<p>' + esc.replace(/\r?\n/g, '<br>') + '</p>';
    }
    st.ta.value = initial;
    mbxTplBuild(st);
    if (st.plainHead) st.plainHead.hidden = true;
    st.plainBox.hidden = true;
    st.htmlField.hidden = false;
    if (st.modeInput) st.modeInput.value = 'html';
    // 升级本身也是一次内容变化（隐藏域从空变为 html）→ 通知保存按钮刷新
    st.ta.dispatchEvent(new Event('input', { bubbles: true }));
}

// html 模式才需要编辑器（plain 模式升级时按需建）——供惰性挂载判定
function mbxTplMaybeBuild(st) {
    if (st.ed) return;
    if (st.modeInput && st.modeInput.value === 'html') mbxTplBuild(st);
}

function mbxTplInitField(field) {
    if (field.__tplInit) return;
    field.__tplInit = true;
    var st = {
        mode: 'src',
        ed: null,
        modeInput: field.querySelector('[data-tpl-mode]'),
        plainHead: field.querySelector('[data-tpl-plain-head]'),
        plainBox: field.querySelector('[data-tpl-plain]'),
        htmlField: field.querySelector('[data-tpl-html-field]'),
        bar: field.querySelector('[data-tpl-tb]'),
        area: field.querySelector('[data-tpl-area]'),
        ta: field.querySelector('[data-tpl-html]'),
        srcBtn: field.querySelector('[data-tpl-src-toggle]'),
        upgradeBtn: field.querySelector('[data-tpl-upgrade]')
    };
    // R20 P2：登记字段，pane 换入前据此销毁编辑器实例
    field.__tplSt = st;
    MBX_TPL_REGISTRY.push(field);
    if (!st.plainBox || !st.htmlField || !st.ta || !st.bar || !st.area) return;
    if (st.srcBtn) st.srcBtn.addEventListener('click', function () { mbxTplToggleSrc(st); });
    if (st.upgradeBtn) st.upgradeBtn.addEventListener('click', function () { mbxTplUpgrade(st); });
    // 编辑表单在 <details> 内：html 模式展开才建编辑器；新增表单（初始 plain）
    // 升级时才建——不在页面进入时就挂 N 个编辑器实例
    var det = field.closest('details');
    if (det) {
        det.addEventListener('toggle', function () { if (det.open) mbxTplMaybeBuild(st); });
        if (det.open) mbxTplMaybeBuild(st);
    } else {
        mbxTplMaybeBuild(st);
    }
}

function mbxTplInitAll(root) {
    (root || document).querySelectorAll('[data-tpl-field]').forEach(mbxTplInitField);
}

// 片段重渲染（保存/删除/tab 切换）与整页进入都初始化。
// 注意：hx-swap=outerHTML 时 afterSwap 的 target 可能仍指向已被替换的旧节点，
// 初始化旧 DOM 会让按钮看似“无效”。因此统一扫描文档中尚未初始化的字段。
document.addEventListener('DOMContentLoaded', function () { mbxTplInitAll(document); });
document.body.addEventListener('htmx:afterSwap', function () { mbxTplInitAll(document); });

// ---------- 气泡说明（2026-11-10）----------
// 设置页原先把限制说明写成 label 后的 12px 小字，既挤占布局又容易和字段值
// 混淆；改为字段旁的 info 图标 + 悬停/聚焦气泡。浮层挂 body（position:fixed），
// 不会被设置页/向导的滚动容器裁掉；超出视口时自动翻到触发点上方。
(function () {
    var layer = null;
    var current = null;

    function ensureLayer() {
        if (!layer || !layer.isConnected) {
            layer = document.createElement('div');
            layer.className = 'tip-layer';
            layer.setAttribute('role', 'tooltip');
            layer.hidden = true;
            document.body.appendChild(layer);
        }
        return layer;
    }

    function place(btn) {
        var el = ensureLayer();
        var r = btn.getBoundingClientRect();
        var gap = 6;
        var pad = 8;
        // 先归零再量尺寸：气泡宽度随文本变化，上一轮 left/top 会造成误判
        el.style.left = '0px';
        el.style.top = '0px';
        var w = el.offsetWidth;
        var h = el.offsetHeight;
        var left = Math.max(pad, Math.min(r.left + r.width / 2 - w / 2, window.innerWidth - w - pad));
        var top = r.bottom + gap;
        if (top + h > window.innerHeight - pad) top = r.top - h - gap;
        el.style.left = Math.round(left) + 'px';
        el.style.top = Math.round(Math.max(pad, top)) + 'px';
    }

    function show(btn) {
        var text = btn.getAttribute('data-tip');
        if (!text) return;
        current = btn;
        var el = ensureLayer();
        el.textContent = text;
        el.hidden = false;
        place(btn);
    }

    function hide() {
        current = null;
        if (layer) layer.hidden = true;
    }

    function tipOf(node) {
        return node && node.closest ? node.closest('[data-tip]') : null;
    }

    document.addEventListener('mouseover', function (ev) {
        var b = tipOf(ev.target);
        if (!b || b === current) return;
        if (ev.relatedTarget && b.contains(ev.relatedTarget)) return;
        show(b);
    });
    document.addEventListener('mouseout', function (ev) {
        var b = tipOf(ev.target);
        if (!b) return;
        if (ev.relatedTarget && b.contains(ev.relatedTarget)) return;
        hide();
    });
    document.addEventListener('focusin', function (ev) {
        var b = tipOf(ev.target);
        if (b) show(b);
    });
    document.addEventListener('focusout', function (ev) {
        var b = tipOf(ev.target);
        if (b && b === current) hide();
    });
    document.addEventListener('click', function (ev) {
        var b = tipOf(ev.target);
        if (b) show(b);
        else if (current) hide();
    });
    document.addEventListener('keydown', function (ev) {
        if (ev.key === 'Escape') { hide(); return; }
        // 键盘激活（role=button）：Enter/Space 与点击等价
        if ((ev.key === 'Enter' || ev.key === ' ') && ev.target && ev.target.matches
            && ev.target.matches('[data-tip]')) {
            ev.preventDefault();
            show(ev.target);
        }
    });
    window.addEventListener('scroll', hide, true);
    window.addEventListener('resize', hide);
})();

// ---------- 向导：集团邮箱 OA 指引按域名实时显隐（2026-11-10）----------
// 服务端按「页面加载时的域名」（默认 @chinatelecom.cn）渲染 .ct-guide；
// 域名是向导里唯一可改的账号要素——客户改掉域名后 OA 指引不再适用，
// 应随输入即时隐藏，改回则恢复。判断口径与服务端 is_ct_mail_domain
// 一致：trim + 去前导 @ + 大小写不敏感全等（非前缀匹配）。
(function () {
    var CT = 'chinatelecom.cn';

    function isCtDomain(v) {
        var s = (v || '').trim();
        while (s.charAt(0) === '@') s = s.slice(1);
        return s.toLowerCase() === CT;
    }

    function apply(form) {
        if (!form || !form.classList.contains('setup-card')) return;
        var input = form.querySelector('input[name="account_domain"]');
        if (!input) return;
        var on = isCtDomain(input.value);
        form.querySelectorAll('.ct-guide').forEach(function (el) {
            el.hidden = !on;
        });
        // 两条黄条全隐藏后容器仍占 gap+margin（12px 空白）。容器本身一并
        // 隐藏，否则改成非集团域名时标题上方留一道空档。
        var box = form.querySelector('.setup-alerts');
        if (box) box.hidden = !on;
    }

    // input 事件覆盖键入/粘贴/撤销/浏览器自动填充；事件委托挂 body
    document.body.addEventListener('input', function (ev) {
        var t = ev.target;
        if (t && t.name === 'account_domain') apply(t.closest('.setup-card'));
    });

    // 页面进入校准一次（不依赖服务端初始渲染，双保险）；向导被拒绝
    // 重提只换 #test-results 片段，表单 DOM 与 hidden 状态原样保留
    function initAll(root) {
        (root || document).querySelectorAll('.setup-card').forEach(apply);
    }
    document.addEventListener('DOMContentLoaded', function () { initAll(document); });
    document.body.addEventListener('htmx:afterSwap', function () { initAll(document); });
})();
