//! 迁移模态的前端静态护栏（审计 A1/A2/A3）。
//!
//! 现有 E2E 一律用 `htmxAjax` 直发 `/settings/storage/move` 并断言响应文本，
//! 绕过 `mbxMoveDataDir` 的点击链——A1/A2 两个死锁就是这样漏网的。完整点击式
//! spec 在 `e2e/specs/90-failure.spec.mjs` F3b；这里用不依赖 GUI 的源码断言
//! 钉住「响应必须被消费」「[hidden] 必须显式补」「事件名前后端一致」三件事。

use super::MIGRATION_BACKGROUND_HEADER;
use super::{Resp, to_http_response};

const APP_JS: &str = include_str!("../../../ui-dist/app.js");
const APP_CSS: &str = include_str!("../../../ui-dist/app.css");
const SETTINGS_RS: &str = include_str!("../ui/settings.rs");
const ROUTER_RS: &str = include_str!("../ui/router.rs");
const STATE_RS: &str = include_str!("../state.rs");
const LIB_RS: &str = include_str!("../lib.rs");
const STORAGE_TPL: &str = include_str!("../templates/settings_pane_storage.html");

/// R23 P2：JS 行注释剥离——只去掉整行 `//` 注释，防「改坏生产代码 + 原行留注释」
/// 命中全文件 contains 的假绿。URL 里的 `//` 不在行首，不会被误伤。
fn js_strip_line_comments(js: &str) -> String {
    js.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// R26 P2：Rust 源码行注释剥离，口径同 `js_strip_line_comments`。静态护栏
/// 用运行时读取时须先剥注释，否则「改坏生产代码 + 原调用留作注释」会假绿。
fn rs_strip_line_comments(rs: &str) -> String {
    rs.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn migration_start_response_is_fully_consumed() {
    // R23 P2：改运行时读取（include_str! 变异期缓存）+ 收窄到 mbxMoveDataDir
    // 函数体 + 剥注释。旧的全文件 contains 会在「await res.text() 改成 '' 且原行
    // 留作注释」时仍绿——同步完成/校验失败分支拿到空 pane，用户看到错误文案。
    let js = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../ui-dist/app.js"),
    )
    .expect("app.js 可读");
    let at = js
        .find("async function mbxMoveDataDir(")
        .expect("迁移启动函数存在");
    let end = js[at..]
        .find("\nasync function ")
        .or_else(|| js[at..].find("\nfunction "))
        .map(|p| at + p)
        .unwrap_or(js.len());
    let body = js_strip_line_comments(&js[at..end]);
    // fetch 的响应必须被读取：只读 status 或不读都会让校验失败/同步完成卡在模态里
    assert!(body.contains("await res.text()"), "必须读取响应体：{body}");
    assert!(
        body.contains("mbxMigApplyPane(text)"),
        "HTML pane 必须落到页面"
    );
    assert!(
        body.contains("res.headers.get('X-CorpMail-Migration')"),
        "必须按后台标记分支，不能一律等事件"
    );
    assert!(
        SETTINGS_RS.contains("MIGRATION_BACKGROUND_HEADER"),
        "后端必须给 Background 分支打标记"
    );
    assert_eq!(MIGRATION_BACKGROUND_HEADER, "X-CorpMail-Migration");
    assert!(
        body.contains("mbxMigCloseModal();\n            return;"),
        "同步完成/校验失败后必须关闭模态并立即返回"
    );
}

#[test]
fn migration_modal_hidden_rules_are_explicit() {
    // 作者样式 display:flex / inline-flex 压过 UA 的 [hidden]，缺这两条规则
    // 会让「返回」关不掉遮罩（app.css:2646 的同坑注释）
    assert!(
        APP_CSS.contains(".migrate-mask[hidden]"),
        "遮罩需显式 [hidden]"
    );
    assert!(
        APP_CSS.contains(".migrate-card .btn[hidden]"),
        "返回按钮需显式 [hidden]"
    );
    assert!(
        APP_JS.contains("mask.hidden = true"),
        "关闭路径必须真的置 hidden"
    );
}

#[test]
fn migration_event_names_match_between_rust_and_frontend() {
    for name in ["migration-progress", "migration-done", "migration-error"] {
        assert!(
            LIB_RS.contains(&format!("app.emit(\"{name}\"")),
            "后端必须 emit {name}"
        );
        assert!(
            APP_JS.contains(&format!("add('{name}'")),
            "前端必须监听 {name}"
        );
    }
}

#[test]
fn migration_unlisten_is_registered_before_first_await() {
    // 注册中途抛错时，已注册的监听也必须可解绑（A14）
    let listen = APP_JS
        .find("async function mbxMigListen()")
        .expect("监听函数存在");
    let assign = APP_JS[listen..]
        .find("mbxMigUnlisten = function ()")
        .expect("解绑收集器存在");
    let first_await = APP_JS[listen..].find("await add(").expect("存在注册 await");
    assert!(assign < first_await, "解绑收集器必须先于首个 await 赋值");
}

#[test]
fn background_thread_holds_the_migration_guard() {
    // A5：生产后台线程必须持有 RAII guard，否则 panic 会把进行中标志卡死
    assert!(
        LIB_RS.contains("let _guard = s.migration_guard();"),
        "后台线程开头必须取 MigrationGuard"
    );
    assert!(
        LIB_RS.contains("std::thread::Builder::new()"),
        "线程创建失败必须能回传 Err 供 start_migration 复位"
    );
}

#[test]
fn storage_pane_uses_cached_attachment_stats() {
    // A9：不能在每个 tab 的 settings_ctx 里重新全目录递归
    assert!(
        !SETTINGS_RS.contains("state.attachments_stats()"),
        "附件占用必须走 storage_stats 缓存"
    );
    assert!(SETTINGS_RS.contains("storage_stats"));
}

#[test]
fn migration_done_renders_backend_message_and_manual_restart_hint() {
    // A10/A11：完整成功文案（新目录 / 旧备份）必须来自 payload；
    // exit 未生效时要有手动重启兜底，不能永久停在 100%
    let handler = APP_JS
        .find("add('migration-done'")
        .expect("done 监听器存在");
    let rest = &APP_JS[handler..];
    let body = &rest[..rest
        .find("add('migration-error'")
        .expect("error 监听器存在")];
    assert!(body.contains("e.payload"), "必须渲染后端成功文案");
    assert!(body.contains("手动重启"), "必须给出手动重启兜底");
    assert!(
        APP_CSS.contains("white-space: pre-line"),
        "多行成功文案必须保留换行"
    );
}

#[test]
fn migration_exit_stops_background_threads_first() {
    // R1（复查审计）：成功分支不得直接调 request_shutdown——SHUTDOWN 无复位
    // 路径，exit(0) 未生效时提前置位会让常驻线程停在检查点不再恢复（僵尸态）。
    // 停止位唯一合法来源是 app.run 的 ExitRequested|Exit（R62 已有）。
    let success = LIB_RS.find("Ok(msg) =>").expect("成功分支存在");
    // 用下一个 match 臂做边界：两端都是 find 结果（char boundary），
    // 不能写 success+900——中文注释会把切片切进 UTF-8 字符中间
    let rest = &LIB_RS[success..];
    let body = &rest[..rest.find("Err(e) =>").expect("失败分支存在")];
    assert!(
        !body.contains("request_shutdown();"),
        "迁移成功分支不得手动置停止位（交给退出事件）"
    );
    assert!(body.contains("wait_or_stop("), "给前端留渲染时间且可中断");
    assert!(body.contains("app.exit(0);"), "仍要自动退出");
    // 第八轮 P3-3：三段式 e2e 显式关掉了退出调用，静态护栏须钉死完整顺序
    // wait_or_stop → can_exit 判定 → app.exit，且 NO_EXIT 只跳过最后一段，
    // 不能把 1.5s 渲染缓冲一起跳过（否则 e2e 与生产不同构）。
    let wait_at = body.find("wait_or_stop(").expect("wait_or_stop 存在");
    let can_at = body.find("can_exit && !e2e_no_exit").expect("can_exit 判定存在");
    let exit_at = body.find("app.exit(0);").expect("exit 存在");
    assert!(
        wait_at < can_at && can_at < exit_at,
        "退出顺序须为 wait_or_stop → can_exit 判定 → app.exit"
    );
    // 退出事件里的置位必须存在（唯一的合法置位点）
    let run = LIB_RS.find("app.run(").expect("事件循环存在");
    let run_rest = &LIB_RS[run..];
    let run_body = &run_rest[..run_rest.find("Reopen").unwrap_or(run_rest.len())];
    assert!(
        run_body.contains("request_shutdown();"),
        "ExitRequested|Exit 必须置停止位（R62）"
    );
}

#[test]
fn stats_cache_is_invalidated_on_store_swap() {
    // A12：swap_store 换数据目录后 TTL 内旧统计必须立即作废
    let swap = STATE_RS.find("fn swap_store(").expect("swap_store 存在");
    let rest = &STATE_RS[swap..];
    let body = &rest[..rest.find("fn quiesce_fetch_rounds").expect("下一函数存在")];
    assert!(
        body.contains("self.invalidate_stats_cache();"),
        "切库必须失效统计缓存"
    );
    assert!(
        STATE_RS.contains("c.data_dir == dir"),
        "缓存命中必须比对数据目录"
    );
}

#[test]
fn production_migration_runs_through_injected_executor() {
    // R6（复查审计）：原断言要求 `cfg!(not(feature = "e2e"))` 必须存在，
    // 等于把「A3 未修（e2e 只能同步）」固化成测试保护，与审计方向相反。
    // 改为钉住生产契约本身：执行器注入点存在、跑在后台线程、成功回传 done 后退出；
    // 将来给 e2e 也注入 executor 时本测试不会挡路
    assert!(
        LIB_RS.contains("set_migration_executor("),
        "生产必须注入迁移执行器"
    );
    assert!(
        LIB_RS.contains("std::thread::Builder::new()"),
        "执行器必须在后台线程执行（协议回调不阻塞）"
    );
    assert!(
        LIB_RS.contains("app.emit(\"migration-done\""),
        "成功分支必须回传 done 事件"
    );
    assert!(LIB_RS.contains("app.exit(0);"), "成功分支必须自动退出");
    assert!(
        STATE_RS.contains("fn migration_guard("),
        "生产后台链必须有 RAII guard"
    );
}

#[test]
fn seen_worker_respects_migration_freeze() {
    // R14：seen worker 是唯一不查冻结位的常驻线程——冻结期连 IMAP 并写旧库，
    // 重启后这次回写丢失（幂等，但白连一次）。必须跳过且不清标志
    let at = LIB_RS
        .find("fn spawn_seen_worker")
        .expect("seen worker 存在");
    let rest = &LIB_RS[at..];
    let body = &rest[..rest.find("fn spawn_fetch_scheduler").expect("下一函数存在")];
    let guard = body
        .find("if state.migration_pending()")
        .expect("必须查冻结位");
    let flush = body.find("mail::seen::flush(").expect("flush 调用存在");
    assert!(guard < flush, "冻结判定必须在 flush 之前");
    assert!(
        body.contains("跳过本轮已读回写"),
        "跳过要留痕（便于线上定位）"
    );
}

#[test]
fn protocol_callback_never_runs_io_validation() {
    // C9：A6 在协议线程提前置冻结位，若 validate_data_dir 的 create_dir_all /
    // recover / 写探针在慢盘上挂住，协议回调不返回且进程永久只读无法自愈。
    let at = STATE_RS
        .find("pub fn start_migration(")
        .expect("start_migration 存在");
    let rest = &STATE_RS[at..];
    let body = &rest[..rest
        .find("/// 等待在跑的收件轮收尾")
        .expect("下一方法注释存在")];
    assert!(
        body.contains("precheck_data_dir(&self.data_dir(), dest)"),
        "协议线程必须只调纯内存预检"
    );
    assert!(
        !body.contains("validate_data_dir(&"),
        "协议线程不得再调 IO 版校验"
    );
    let p = STATE_RS
        .find("fn precheck_data_dir(")
        .expect("precheck_data_dir 存在");
    let prest = &STATE_RS[p..];
    let pbody = &prest[..prest.find("fn validate_data_dir(").expect("下一函数存在")];
    assert!(!pbody.contains("std::fs::"), "预检必须纯内存");
    // 生产后台线程必须先发一条 starting 事件，前端才有启动宽限期可依
    assert!(
        LIB_RS.contains("phase: \"starting\"") && LIB_RS.contains("\"migration-progress\""),
        "后台线程 spawn 后必须先 emit starting 进度"
    );
    assert!(
        APP_JS.contains("mbxMigPhase = 'starting'"),
        "前端首启阶段必须是 starting（不按 60s 判死）"
    );
    let core = &APP_JS[APP_JS.find("// --- C19 watchdog core START ---").unwrap()..];
    let core = &core[..core.find("// --- C19 watchdog core END ---").unwrap()];
    assert!(
        core.contains("phase === 'starting'"),
        "starting 与 snapshot 同享 30 分钟宽限且走确认态"
    );
}

#[test]
fn progress_phase_has_no_dead_done_branch() {
    // R17：后端从不 emit phase="done"（100% 由 migration-done 直写），
    // 前端留 `case 'done'` 只会误导后续改动
    let at = APP_JS
        .find("function mbxMigPhasePct(")
        .expect("阶段换算函数存在");
    let rest = &APP_JS[at..];
    let body = &rest[..rest.find("// 失败态").expect("下一段存在")];
    assert!(!body.contains("'done'"), "不得再有 done 死分支");
    for phase in ["attach", "snapshot", "attachments", "pointer"] {
        assert!(body.contains(phase), "阶段 {phase} 必须仍被映射");
    }
}

#[test]
fn snapshot_does_not_hold_the_store_lock() {
    // R13：VACUUM INTO 曾在 with_conn 闭包里跑——快照期间全局 store 锁被独占，
    // 状态条轮询/estimate/边栏计数全部排队。只读连接快照必须留在锁外
    let at = STATE_RS
        .find("fn migrate_snapshot(")
        .expect("migrate_snapshot 存在");
    let rest = &STATE_RS[at..];
    let body = &rest[..rest
        .find("fn switch_data_dir_first_run(")
        .expect("下一函数存在")];
    assert!(
        body.contains("snapshot_db(&cur.join(\"corpmail.db\"), &new_db)"),
        "快照必须走独立连接的 snapshot_db"
    );
    // 匹配调用形态而非裸词：注释里讨论「VACUUM INTO」是允许的（本文件踩过
    // 「负向断言被自己的注释触发」的坑）
    assert!(
        !body.contains("execute(\"VACUUM INTO"),
        "VACUUM 不得回到 with_conn 借出的连接上（会重新独占 store 锁）"
    );
    assert!(
        STATE_RS.contains("SQLITE_OPEN_READ_ONLY"),
        "快照连接必须是只读标志"
    );
}

#[test]
fn migration_modal_has_stall_watchdog() {
    // R10：后端 panic 或被不可靠挂载卡死时前端收不到任何事件。旧实现只有三个
    // 事件处理器、没有定时器，模态会永久停在最后一帧，用户只能强杀。
    assert!(
        APP_JS.contains("MBX_MIG_STALL_MS"),
        "无进展阈值必须是具名常量"
    );
    assert!(
        APP_JS.contains("setInterval(") && APP_JS.contains("mbxMigWatchdog"),
        "必须起看门狗定时器"
    );
    assert!(
        APP_JS.contains("MBX_MIG_SNAPSHOT_STALL_MS = 1800000"),
        "快照阶段要单独放宽阈值到 30 分钟：VACUUM 是一次性阻塞、期间零事件，\
         且机械盘/网络盘写入过慢时远超常速估计，60s 甚至 5 分钟都会自伤"
    );
    assert!(
        APP_JS.contains("长时间无进展"),
        "超时必须切到可关闭的失败态并说明后台仍在跑"
    );
    let progress = APP_JS
        .find("add('migration-progress'")
        .expect("progress 监听存在");
    // R17 P1：旧断言用无右边界切片 + contains，而 `mbxMigLastEvent = Date.now();`
    // 在 error/启动/继续等待等 4 处出现——删掉 progress 监听里的复位语句，
    // 测试仍被后面的同名语句满足（假绿）。收窄到 progress 监听器体并计数。
    let rest = &APP_JS[progress..];
    let end = rest
        .find("add('migration-done'")
        .expect("done 监听存在（progress 右边界）");
    let body = &rest[..end];
    assert_eq!(
        body.matches("mbxMigLastEvent = Date.now();").count(),
        1,
        "progress 监听器必须自己复位看门狗计时，不能靠其他监听器的同名语句蒙混"
    );
    // 后端兜底：panic 不走 Err 分支，必须 catch_unwind 后 emit migration-error
    assert!(
        LIB_RS.contains("std::panic::catch_unwind("),
        "后台迁移线程必须捕获 panic"
    );
    assert!(
        LIB_RS.contains("panic_text(payload.as_ref())"),
        "panic 必须转成可显示的迁移错误"
    );
    assert!(
        LIB_RS.contains("fn panic_text("),
        "panic payload 提取必须抽成函数（&str/String 两种形态）"
    );
}

#[test]
fn migration_terminal_events_hide_stall_actions() {
    // C4：2b94399 的 30 分钟确认态只在 migration-progress 收起按钮。
    // done / error 到达后「继续等待」仍可点：错误态点它会覆盖错误文案并重启
    // 30 分钟看门狗，把已终止的线程伪装成仍在跑。
    let done = APP_JS.find("add('migration-done'").expect("done 监听存在");
    let dbody = &APP_JS[done..];
    let dbody = &dbody[..dbody.find("add('migration-error'").expect("error 监听存在")];
    assert!(
        dbody.contains("mbxMigHideActions()"),
        "成功终态必须收起确认态按钮（100% 上不该还挂着「继续等待 / 返回」）"
    );

    let err = APP_JS
        .find("function mbxMigShowError(")
        .expect("mbxMigShowError 存在");
    let ebody = &APP_JS[err..];
    let ebody = &ebody[..ebody.find("// 关闭迁移模态").expect("下一段注释存在")];
    assert!(
        ebody.contains("mbxMigHideActions()"),
        "失败态必须先收起「继续等待」再显示「返回」"
    );

    let hide = APP_JS
        .find("function mbxMigHideActions()")
        .expect("mbxMigHideActions 存在");
    let hbody = &APP_JS[hide..];
    let hbody = &hbody[..hbody.find("// 失败态").expect("下一段注释存在")];
    assert!(
        hbody.contains("migration-keep-waiting") && hbody.contains("keep.hidden = true"),
        "复位函数必须真的隐藏「继续等待」"
    );
}

#[test]
fn migration_snapshot_stall_asks_user_before_failing() {
    // R10 收紧：快照是单次阻塞调用，磁盘过慢时 30 分钟也可能不够。超时不得直接
    // 判死切失败态——必须提醒用户，由用户决定是否继续等下一个 30 分钟。
    // （直接判死 = 把仍在正常写的慢盘迁移显示成失败，用户会去重启/重试，本次迁移作废）
    assert!(
        APP_JS.contains("function mbxMigPromptStall()"),
        "快照超时必须有独立的确认态函数（走失败态就错了）"
    );
    let prompt = APP_JS
        .find("function mbxMigPromptStall()")
        .expect("mbxMigPromptStall 存在");
    let pbody = &APP_JS[prompt..];
    let pbody = &pbody[..pbody
        .find("function mbxMigKeepWaiting()")
        .expect("下一函数存在")];
    assert!(
        pbody.contains("超过 30 分钟") && pbody.contains("继续等待"),
        "确认文案要写清超时时长与两个出口"
    );
    assert!(
        pbody.contains("关闭窗口不会中止"),
        "必须说明关窗不中止后台迁移，别让用户以为点「返回」就是取消"
    );
    // 「继续等待」按钮存在且默认隐藏（只在确认态出现）
    assert!(
        APP_JS.contains("data-mbx-action=\"migration-keep-waiting\""),
        "模态骨架要有「继续等待」按钮"
    );
    // 点击「继续等待」必须复位计时并重启看门狗（否则一次确认后看门狗永久失效）
    let keep = APP_JS
        .find("function mbxMigKeepWaiting()")
        .expect("mbxMigKeepWaiting 存在");
    let kbody = &APP_JS[keep..];
    let kbody = &kbody[..kbody
        .find("async function mbxPickSetupDir(")
        .expect("下一函数存在")];
    assert!(
        kbody.contains("mbxMigLastEvent = Date.now();"),
        "继续等待必须复位无进展计时"
    );
    assert!(
        kbody.contains("mbxMigStartWatchdog();"),
        "继续等待必须重启看门狗（30 分钟后再问一次）"
    );
    // 委托分发接上
    assert!(
        APP_JS.contains("case 'migration-keep-waiting': mbxMigKeepWaiting();"),
        "data-mbx-action 委托必须分发 migration-keep-waiting"
    );
    // 看门狗核心（C19）：阈值与分派集中在不碰 DOM 的一段，由 Node vm 行为测试
    // 真正执行；这里只钉住「这段存在且两个出口都接上」
    let core_start = APP_JS
        .find("// --- C19 watchdog core START ---")
        .expect("看门狗核心块存在");
    let core = &APP_JS[core_start..];
    let core = &core[..core
        .find("// --- C19 watchdog core END ---")
        .expect("核心块结束标记存在")];
    assert!(
        core.contains("function mbxMigStallDecision("),
        "超时判定必须抽成纯函数，便于行为测试"
    );
    assert!(core.contains("mbxMigPromptStall();"), "快照超时走确认态");
    assert!(
        core.contains("mbxMigShowError("),
        "非快照阶段超时仍走失败态（60s 卡死判定不变）"
    );
    // 阶段推进后确认按钮必须收起（提醒失效，避免误点重置计时）
    let progress = APP_JS
        .find("add('migration-progress'")
        .expect("progress 监听存在");
    let pbody2 = &APP_JS[progress..];
    let pbody2 = &pbody2[..pbody2.find("add('migration-done'").expect("done 监听存在")];
    assert!(
        pbody2.contains("mbxMigHideActions();"),
        "收到新进度事件必须统一收起所有动作按钮（含重试与继续等待）"
    );
    // 统一收起函数必须真的覆盖三枚按钮，否则改写成空函数时上面断言仍绿
    let hide = APP_JS
        .find("function mbxMigHideActions()")
        .expect("统一收起函数存在");
    let hide = &APP_JS[hide..];
    let hide = &hide[..hide.find("\n}\n").expect("函数结束")];
    assert!(
        hide.contains("migration-keep-waiting")
            && hide.contains("migration-retry")
            && hide.contains("migration-close"),
        "收起函数必须覆盖继续等待/重试/返回三枚按钮：{hide}"
    );
}

#[test]
fn extra_headers_reach_the_http_response() {
    // R12：A1 契约三段是 ① settings.rs 塞 extra_headers → ② to_http_response
    // 写进协议层响应 → ③ app.js 读头分支。R5 的用例只测到 ①，
    // 若 ② 的循环被重构掉，R5 仍绿而生产直接复现 A1 死锁（模态等一个永不到来的事件）
    let resp = Resp {
        status: 200,
        content_type: "text/html; charset=utf-8".into(),
        cache_control: "no-store",
        body: b"<div id=\"settings-pane\"></div>".to_vec(),
        extra_headers: vec![(
            MIGRATION_BACKGROUND_HEADER.to_string(),
            "background".to_string(),
        )],
    };
    let http = to_http_response(resp);
    assert_eq!(
        http.headers()
            .get(MIGRATION_BACKGROUND_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some("background"),
        "附加头必须真的落到 HTTP 响应上"
    );
    assert!(
        http.headers().contains_key("content-security-policy"),
        "附加头不得挤掉 CSP（同一 builder 上顺序追加）"
    );
    // 非 HTML 响应同样透传：该标记与内容类型无关
    let plain = to_http_response(Resp {
        status: 409,
        content_type: "text/plain; charset=utf-8".into(),
        cache_control: "no-store",
        body: b"x".to_vec(),
        extra_headers: vec![(
            MIGRATION_BACKGROUND_HEADER.to_string(),
            "background".to_string(),
        )],
    });
    assert_eq!(
        plain
            .headers()
            .get(MIGRATION_BACKGROUND_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some("background")
    );
}

#[test]
fn migration_phase_reaches_storage_pane() {
    // R9：后台迁移期间 migration_pending 也为 true，模板若只看它就会宣告
    // 「已迁移，请重启」——必须另有 migration_running 分支（稍候文案）
    assert!(
        SETTINGS_RS.contains("migration_running:"),
        "SettingsCtx 必须携带进行中标志"
    );
    assert!(
        STORAGE_TPL.contains("{% if migration_running %}"),
        "存储页 banner 必须先判进行中"
    );
    let running = STORAGE_TPL
        .find("{% if migration_running %}")
        .expect("running 分支存在");
    let pending = STORAGE_TPL
        .find("{% elif migration_pending %}")
        .expect("pending 分支存在");
    assert!(running < pending, "进行中分支必须排在待重启之前");
    assert!(
        STORAGE_TPL.matches("{% if migration_running %}").count() >= 3,
        "banner 与「更换位置」「立即清理」两处禁用提示都要区分阶段"
    );
}

#[test]
fn migration_modal_resets_previous_failure_state() {
    // R11：复用遮罩时必须复位上一轮的进度条/文案/「返回」按钮，
    // 否则二次发起会带着错误态进场，用户一点就关掉正在跑的迁移遮罩
    let open = APP_JS
        .find("function mbxMigOpen()")
        .expect("mbxMigOpen 存在");
    let rest = &APP_JS[open..];
    let body = &rest[..rest.find("// 更新进度条").expect("下一段注释存在")];
    assert!(body.contains("bar.style.width = '0%'"), "进度条必须归零");
    assert!(
        body.contains("detail.textContent = '准备迁移…'"),
        "详情必须复位为初始文案"
    );
    assert!(
        body.contains("mbxMigHideActions()"),
        "打开时必须统一复位按钮"
    );
    // C4：复位函数本体必须真的隐藏两个按钮（「调用了一个空函数」不算修好）
    let hide = APP_JS
        .find("function mbxMigHideActions()")
        .expect("mbxMigHideActions 存在");
    let hbody = &APP_JS[hide..];
    let hbody = &hbody[..hbody.find("// 失败态").expect("下一段注释存在")];
    assert!(
        hbody.contains("keep.hidden = true") && hbody.contains("back.hidden = true"),
        "「返回」与「继续等待」都必须重新隐藏"
    );

    // R11 附带：关模态先解绑监听再判遮罩，避免早退导致监听泄漏
    let close = APP_JS
        .find("function mbxMigCloseModal()")
        .expect("mbxMigCloseModal 存在");
    let cbody = &APP_JS[close..];
    let cbody = &cbody[..cbody
        .find("async function mbxMigListen()")
        .expect("下一函数存在")];
    let unlisten = cbody.find("if (mbxMigUnlisten)").expect("解绑段存在");
    let guard = cbody.find("if (!mask) return;").expect("遮罩判空存在");
    assert!(unlisten < guard, "必须先解绑监听再判遮罩");
}

#[test]
fn a3_e2e_switches_are_feature_gated() {
    // A3：两个 E2E 开关必须只在 --features e2e 下读环境变量。生产构建里
    // cfg!(feature="e2e") 恒 false，误设环境变量不得改变迁移注入/自动退出。
    let at = LIB_RS.find("fn e2e_flag(").expect("e2e_flag 存在");
    let rest = &LIB_RS[at..];
    let body = &rest[..rest.find("/// 应用主入口").expect("下一注释存在")];
    assert!(
        body.contains("cfg!(feature = \"e2e\")"),
        "开关必须带 feature 守卫，生产构建不能读环境变量"
    );
    assert!(
        body.contains("std::env::var_os(name)"),
        "开关必须按值 (=1) 读环境变量"
    );
    for name in ["CORPMAIL_E2E_BACKGROUND", "CORPMAIL_E2E_NO_EXIT"] {
        assert!(
            LIB_RS.contains(&format!("e2e_flag(\"{name}\")")),
            "必须调用 {name} 开关"
        );
    }
    assert!(
        LIB_RS.contains("cfg!(not(feature = \"e2e\")) || e2e_background"),
        "生产构建必须恒注入 executor，e2e 默认仍走同步分支"
    );
}

#[test]
fn a3_no_exit_switch_only_guards_the_exit_call() {
    // A3：NO_EXIT 只跳过 app.exit(0)，done 事件、1.5s 渲染缓冲与 guard 复位
    // 一个都不能少；成功分支里也不许有绕过开关的第二个 exit。
    let success = LIB_RS.find("Ok(msg) =>").expect("成功分支存在");
    let rest = &LIB_RS[success..];
    let body = &rest[..rest.find("Err(e) =>").expect("失败分支存在")];
    assert!(
        body.contains("let e2e_no_exit = e2e_flag(\"CORPMAIL_E2E_NO_EXIT\");"),
        "成功分支必须读 NO_EXIT 开关"
    );
    assert!(body.contains("wait_or_stop("), "1.5s 渲染缓冲不能跳过");
    assert!(
        body.contains("app.emit(\"migration-done\""),
        "done 事件不能跳过"
    );
    let guard = body.find("&& !e2e_no_exit").expect("退出必须受开关约束");
    let exit = body.find("app.exit(0);").expect("仍要自动退出");
    assert!(guard < exit, "app.exit(0) 必须在 NO_EXIT 条件之后");
    assert_eq!(
        body.matches("app.exit(0);").count(),
        1,
        "成功分支不得有绕过开关的第二个退出点"
    );
}

#[test]
fn wizard_path_does_not_call_migration_directly() {
    // R2（复查审计）：向导是协议回调线程，路由层不得再直呼同步迁移
    // （大库 VACUUM 会卡死「保存中…」）。唯一的迁移入口是 settings.rs 的
    // start_migration（后台 executor 链）。匹配调用形态 `.move_data_dir(`
    // 而非裸标识符——注释里允许讨论它
    assert!(
        !ROUTER_RS.contains(".move_data_dir("),
        "router.rs 不得直接调用同步迁移；向导走引导文案，迁移走设置页"
    );
    assert!(
        ROUTER_RS.contains("存储管理"),
        "向导引导文案必须指向 设置 → 存储管理"
    );
}

#[test]
fn p76_macos_reopen_shows_main_window() {
    // 第七轮 P2-6：关窗 hide() 后 tao set_focus() 对隐藏窗口是 no-op，
    // Reopen 必须显式 show（复用 tray::show_main），否则 Dock/通知点开无窗口。
    const SRC: &str = include_str!("../lib.rs");
    let start = SRC.find("tauri::RunEvent::Reopen { .. }").expect("Reopen 分支存在");
    let body = &SRC[start..];
    let body = &body[..body.find("\n        }").unwrap_or(body.len())];
    assert!(
        body.contains("tray::show_main(_app_handle)"),
        "Reopen 必须走 show_main（含 show），不得只 unminimize+set_focus"
    );
    assert!(
        !body.contains("set_focus()"),
        "Reopen 分支不得残留只聚焦不显示的旧实现"
    );
}

#[test]
fn p85_tray_failure_degrades_instead_of_aborting_startup() {
    // 第八轮 P2-5：托盘初始化失败只降级为无托盘入口，不得 ? 冒泡到
    // builder.build().expect 让应用完全无法启动；CloseRequested 在无托盘时
    // 必须放行真退出（否则 hide 后无任何入口恢复窗口）。
    // 运行时读源码：include_str! 在变异期会被缓存成旧内容，护栏失去鉴别力。
    // R28 起装配在 AppHandle 闭包里执行，托盘调用形态随之变成 tray::setup(app)。
    let lib_rs = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
    )
    .expect("lib.rs 可读");
    assert!(
        lib_rs.contains("tray::setup(app);"),
        "托盘初始化不得用 ? 冒泡错误"
    );
    assert!(
        !lib_rs.contains("tray::setup(app)?;"),
        "托盘失败不得中止整个应用启动"
    );
    let close_at = lib_rs.find("tauri::WindowEvent::CloseRequested").unwrap();
    let close = &lib_rs[close_at..];
    let close = &close[..close.find("\n            })").unwrap_or(close.len())];
    assert!(
        close.contains("tray_by_id(tray::TRAY_ID).is_none()"),
        "CloseRequested 须先判定托盘是否存在"
    );
    let guard_at = close.find("tray_by_id(tray::TRAY_ID).is_none()").unwrap();
    let prevent_at = close.find("api.prevent_close()").unwrap();
    assert!(
        guard_at < prevent_at,
        "无托盘时的放行判定须在 prevent_close 之前"
    );
}

#[test]
fn r24_ui_protocol_callback_catches_panic() {
    // R24 P1：ui:// 协议回调在 FFI 边界，panic 跨 FFI 会 abort 整个进程。
    // 运行时读源码（非 include_str!）：断言回调走 catch_unwind 包裹的 guarded
    // 函数，且该函数返回 500 响应而非让 panic 逃逸。
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
    )
    .expect("lib.rs 可读");
    let start = src
        .find("fn ui_route_guarded<")
        .expect("必须有 FFI 兜底函数");
    let body = &src[start..];
    let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
    assert!(
        body.contains("std::panic::catch_unwind("),
        "FFI 回调必须 catch_unwind"
    );
    assert!(
        body.contains("ui::Resp::ffi_panic()"),
        "panic 必须转成 500 响应，不能让进程 abort"
    );
    // 回调注册点必须调 guarded 版本
    assert!(
        src.contains("ui_route_guarded(&state, &assets, &req, &ui::RealTester)"),
        "协议回调必须走 guarded 包装"
    );
}

#[test]
fn r24_all_background_workers_wrap_panic() {
    // R24 P1：四个长驻 worker（seen/fetch/clean/sched）任一 panic 不得静默停摆。
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
    )
    .expect("lib.rs 可读");
    for name in ["seen", "fetch", "clean", "sched"] {
        let needle = format!("worker_round(\"{name}\", || {{");
        assert!(src.contains(&needle), "worker {name} 必须包 panic 兜底：{needle}");
        // 独立复审 P2：catch_unwind 必须在 loop 内按轮调用。包住整个循环
        // 只会多打一条日志，panic 后线程依旧退出——等于没修。
        let marker = match name {
            "seen" => "fn spawn_seen_worker",
            "fetch" => "fn spawn_fetch_scheduler",
            "clean" => "fn spawn_clean_scheduler",
            "sched" => "fn spawn_send_scheduler",
            _ => unreachable!(),
        };
        let start = src.find(marker).expect("worker 函数存在");
        let next = src[start..]
            .find("\nfn ")
            .map(|p| start + p)
            .unwrap_or(src.len());
        let body = &src[start..next];
        let loop_at = body.find("loop {").expect("worker 必须有常驻循环");
        let round_at = body
            .find(&needle)
            .expect("worker 必须有按轮 panic 兜底");
        let continue_at = body
            .find("Some(WorkerRound::Continue) => continue")
            .expect("正常轮次必须继续下一轮");
        // R25 P0-1：早期代码是 `_ => return`，把 worker_round 返回的 None
        // （= 本轮 panic）当成 Stop 直接退出线程。必须是三分支：Stop 才退出，
        // None 退避后继续，且 match 内不得再出现兜底的 `_ => return`。
        let stop_at = body
            .find("Some(WorkerRound::Stop) => return")
            .expect("只有显式 Stop 才允许退出 worker");
        let none_at = body
            .find("None => {")
            .expect("panic（None）必须单独成分支，不得被通配吞掉");
        let tail = &body[none_at..];
        tail.find("continue;")
            .expect("None 分支必须继续下一轮，不能让 worker 停摆");
        assert!(
            !body.contains("_ => return"),
            "worker {name} 不得用 `_ => return` 吞掉 panic 的 None：{body}"
        );
        assert!(
            loop_at < round_at && round_at < continue_at && continue_at < stop_at && stop_at < none_at,
            "worker {name} 必须在 loop 内按轮 catch_unwind：Continue/Stop/None 三分支且 None 继续：{body}"
        );
    }
}

#[test]
fn r24_bootstrap_freeze_covers_cold_open_until_window_ready() {
    // 独立复审 P1：协议回调注册早于 setup，冷启动打开/降级期间必须在入口置
    // 冻结，主窗口建好后再解冻。运行时读 lib.rs，防止顺序被调换。
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
    )
    .expect("lib.rs 可读");
    let setup = src.find(".setup(|app| {").expect("setup 存在");
    let enter = src[setup..]
        .find("enter_bootstrap_freeze()")
        .expect("setup 入口必须置启动冻结");
    let resolve = src[setup..]
        .find("AppState::resolve_start_dir")
        .expect("存在启动目录解析");
    let window = src[setup..]
        .find("WebviewWindowBuilder::new(")
        .expect("存在主窗口创建");
    let finish = src[setup..]
        .find("finish_bootstrap()")
        .expect("主窗口建好后必须解冻");
    // R28：窗口改为先建（boot 页静态响应），解析目录/开库移到其后。
    // 冻结仍必须在最前，解冻仍在最后——顺序变了，约束没变。
    assert!(
        enter < window && window < resolve && resolve < finish,
        "顺序必须是 置冻结 → 建 boot 窗口 → 解析目录/开库 → 解冻"
    );
}

#[test]
fn r27_background_workers_start_after_bootstrap_unfreeze() {
    // R27：四个常驻 worker 必须在 finish_bootstrap 之后启动。首收 2s 定时器
    // 若在大库启动修复期间先跑，会撞上启动冻结并把「数据迁移进行中」写成
    // fetch_error，用户进应用后看到假报错。
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
    )
    .expect("lib.rs 可读");
    let src = rs_strip_line_comments(&src);
    let setup = src.find(".setup(|app| {").expect("setup 存在");
    let finish = src[setup..]
        .find("finish_bootstrap()")
        .expect("主窗口建好后必须解冻")
        + setup;
    for name in [
        "spawn_fetch_scheduler(",
        "spawn_clean_scheduler(",
        "spawn_send_scheduler(",
        "spawn_seen_worker(",
    ] {
        let at = src[setup..]
            .find(name)
            .unwrap_or_else(|| panic!("setup 内必须调用 {name}"))
            + setup;
        assert!(
            at > finish,
            "{name} 必须在 finish_bootstrap 之后启动，实际 {at} <= {finish}"
        );
    }
}

#[test]
fn r28_boot_page_served_before_state_ready() {
    // R28：主窗口先于 AppState 创建，协议回调在装配完成前就可能进来。
    // 必须 try_state + 静态 boot 页，不能让 state() 的 panic 跨 FFI abort。
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
    )
    .expect("lib.rs 可读");
    let src = rs_strip_line_comments(&src);
    let start = src
        .find(".register_uri_scheme_protocol(\"ui\"")
        .expect("协议回调存在");
    let end = src[start..]
        .find("let assets = ui::EmbeddedAssets::new(app);")
        .expect("启动期分支结束于资源装配")
        + start;
    let body = &src[start..end];
    assert!(
        body.contains("app.try_state::<state::AppState>()"),
        "状态未就绪必须走 try_state"
    );
    assert!(
        body.contains("ui::Resp::boot_page()"),
        "启动期必须能返回静态 boot 页"
    );
    assert!(
        body.contains("ui::Resp::not_ready()"),
        "启动期非 boot 请求必须明确 503"
    );
    assert!(
        !body.contains("app.state::<state::AppState>()"),
        "启动期分支不得直接 state()"
    );
    // R29 P1：联合钉住「协议回调匹配的路径」与「窗口请求路径的后缀」一致。
    // 只断言 boot_page()/URL 构造存在，改掉 "/__boot" 拼写仍全绿——首屏实际
    // 返回 503，而 waitBoot() 负向断言（#boot 不存在即通过）瞬时放行。
    assert!(
        body.contains("boot_req.path == \"/__boot\""),
        "协议回调必须匹配 /__boot（与窗口 __boot URL 同口径）"
    );
    assert!(
        src.contains("format!(\"{APP_URL}__boot\")"),
        "窗口 boot URL 后缀必须是 __boot（与回调路径同口径）"
    );
}

#[test]
fn r28_window_shown_before_state_assembly_and_navigate() {
    // R28：窗口先建（boot 页），开库/修复在其后的装配闭包里跑。
    // 顺序颠倒会重新引入「进程在、窗口不来」。
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
    )
    .expect("lib.rs 可读");
    let src = rs_strip_line_comments(&src);
    let setup = src.find(".setup(|app| {").expect("setup 存在");
    let after = &src[setup..];
    let boot_url = after
        .find("format!(\"{APP_URL}__boot\")")
        .expect("boot URL 构造");
    let window = after
        .find("WebviewWindowBuilder::new(")
        .expect("主窗口必须先建");
    let closure = after.find("let bootstrap = move ||").expect("装配闭包");
    // R29 P1：旧锚点 "window.navigate(url)" 是 e2e 同步分支
    // "main_window.navigate(url)?" 的子串——删掉生产分支的 navigate 仍会命中同步
    // 分支那一行而假绿。收窄到生产后台分支独有形态。
    let prod_navigate = "if let Err(err) = window.navigate(url)";
    let navigate = after
        .find(prod_navigate)
        .expect("生产后台分支装配完成后必须跳转真实入口");
    let sync_navigate = after
        .find("main_window.navigate(url)?")
        .expect("e2e 同步分支入口");
    assert!(
        navigate < sync_navigate,
        "生产 navigate 必须落在同步分支之前（后台线程分支在前）"
    );
    assert!(
        boot_url < window && window < closure && closure < navigate,
        "必须是 boot URL → 建窗口 → 装配闭包 → navigate，实际 {boot_url}/{window}/{closure}/{navigate}"
    );
    assert!(
        after.contains("cfg!(not(feature = \"e2e\")) || e2e_flag(\"CORPMAIL_E2E_BACKGROUND\")"),
        "生产必须走后台装配，e2e 主链路保留同步分支"
    );
}

#[test]
fn r28_startup_stages_written_to_log_file() {
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
    )
    .expect("lib.rs 可读");
    // R29 P2：剥注释再断言——注释里出现的调用形态曾让护栏假绿。
    let src = rs_strip_line_comments(&src);
    assert!(
        src.contains("corpmail.startup.log"),
        "Windows GUI 无控制台，必须有启动诊断日志文件"
    );
    assert!(
        src.contains("startup_log_reset(&anchor)"),
        "每次启动必须截断诊断日志，只留本次"
    );
    // 逐阶段钉死关键打点（而非泛泛 count>=6）：删任一处打点都会让字面量消失。
    // 用字符串字面量而非整条调用形态，兼容跨行写法（db opened 是多行调用）。
    for stage in [
        "setup: main window built (boot page)",
        "bootstrap: config loaded",
        "bootstrap: db opened, repairs done",
        "bootstrap: unfrozen",
        "bootstrap: workers spawned",
        "bootstrap: app URL loaded",
    ] {
        assert!(
            src.contains(&format!("\"{stage}\"")),
            "启动阶段打点缺失：{stage}"
        );
    }
    assert!(
        src.contains("pub(crate) fn startup_stage"),
        "开库/修复内部阶段必须能写同一份启动日志"
    );
    // R45：184s 卡在 db opened 之前，必须把该段拆成可定位的子阶段。
    let state_src = rs_strip_line_comments(
        &std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/state.rs"),
        )
        .expect("state.rs 可读"),
    );
    for stage in [
        "bootstrap: db open begin",
        "bootstrap: db open done",
        "bootstrap: contacts backfill done",
        "bootstrap: contacts stats done",
        "bootstrap: subject repair done",
        "bootstrap: body repair done",
        "bootstrap: thread keys done",
    ] {
        assert!(
            state_src.contains(&format!("\"{stage}\"")),
            "存量修复子阶段打点缺失：{stage}"
        );
    }
    let db_src = rs_strip_line_comments(
        &std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db.rs"),
        )
        .expect("db.rs 可读"),
    );
    for stage in ["bootstrap: db schema ready", "bootstrap: db quick_check done"] {
        assert!(
            db_src.contains(&format!("\"{stage}\"")),
            "开库子阶段打点缺失：{stage}"
        );
    }
}

#[test]
fn startup_quick_check_runs_off_critical_path() {
    // 5 万封库 quick_check 实测 49s：必须移出 db::open，改后台独立可读写连接，
    // 启动链在 workers 起来后调度；真损坏写标记并经启动横幅提示，
    // 瞬时锁竞争退避重试后仅记日志、不出损坏告警。
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let db = rs_strip_line_comments(
        &std::fs::read_to_string(manifest.join("src/db.rs")).expect("db.rs 可读"),
    );
    let start = db.find("pub fn open(").expect("open 存在");
    let end = db[start..]
        .find("\n}\n")
        .map(|i| start + i)
        .expect("open 函数结束");
    let open_body = &db[start..end];
    assert!(
        !open_body.contains("quick_check"),
        "开库路径不得同步跑 quick_check：{open_body}"
    );
    let qc_start = db
        .find("fn quick_check_background(")
        .expect("后台检查函数存在");
    let qc_end = db[qc_start..]
        .find("\n}\n")
        .map(|i| qc_start + i)
        .expect("后台检查函数结束");
    let qc_body = &db[qc_start..qc_end];
    assert!(
        qc_body.contains("Connection::open(db_path)"),
        "FTS5 quick_check 需写临时表，后台须用独立可读写连接：{qc_body}"
    );
    assert!(
        qc_body.contains("busy_timeout"),
        "后台连接须设 busy_timeout，避免与写入线程撞锁：{qc_body}"
    );
    assert!(db.contains("spawn_quick_check"), "须有后台检查入口");

    let lib = rs_strip_line_comments(
        &std::fs::read_to_string(manifest.join("src/lib.rs")).expect("lib.rs 可读"),
    );
    assert!(
        lib.contains("\"bootstrap: quick check backgrounded\""),
        "须有后台调度打点以区分启动关键路径"
    );
    let pos = lib
        .find("db::spawn_quick_check(")
        .expect("启动链须调度后台完整性检查");
    let nearby = &lib[pos..std::cmp::min(pos + 600, lib.len())];
    assert!(
        nearby.contains("push_startup_notice"),
        "检查失败须追加启动横幅：{nearby}"
    );
}

#[test]
fn r27_fetch_status_retry_uses_shared_button_style() {
    // R27 用户反馈：错误态「重试」是裸 button，格式简陋。模板必须复用
    // .btn.small，CSS 必须有错误行布局，否则会回退到浏览器默认样式。
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.parent().expect("src-tauri 的父目录是仓库根");
    let tpl = std::fs::read_to_string(manifest.join("src/templates/fetch_status.html"))
        .expect("fetch_status.html 可读");
    assert!(
        tpl.contains("class=\"btn small fs-retry\""),
        "重试按钮必须复用 .btn.small 视觉规格"
    );
    assert!(
        tpl.contains("class=\"fs-error-row\""),
        "错误文案与重试按钮需要同一行布局容器"
    );
    let css = std::fs::read_to_string(root.join("ui-dist/app.css")).expect("app.css 可读");
    assert!(
        css.contains(".fetch-status .fs-error-row"),
        "缺少错误行布局 CSS"
    );
    assert!(
        css.contains(".fetch-status .fs-retry"),
        "缺少重试按钮补丁 CSS"
    );
}

#[test]
fn r27_select_all_entry_unified_inside_batch_menu() {
    // R27 用户反馈：「选择全部 N 封」位置要三视图统一，全部收进
    // 「批量操作⋯」菜单。旧实现只把 inbox 放菜单内，sent/draft 常驻顶栏。
    let tpl = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/templates/mail_list.html"),
    )
    .expect("mail_list.html 可读");
    assert_eq!(
        tpl.matches(r#"id="ba-select-all""#).count(),
        1,
        "跨页全选入口只能有一个模板位置"
    );
    let menu_at = tpl
        .find(r#"class="split-menu" hidden"#)
        .expect("批量操作菜单存在");
    let at = tpl.find(r#"id="ba-select-all""#).unwrap();
    let menu_end = menu_at
        + tpl[menu_at..]
            .find("</div>")
            .expect("批量操作菜单必须有闭合标签");
    assert!(
        menu_at < at && at < menu_end,
        "跨页全选必须位于「批量操作⋯」菜单内，实际 at={at} menu={menu_at}..{menu_end}"
    );
}

#[test]
fn r27_webview_context_menu_disabled() {
    // R27 用户反馈：禁用 WebView 右键菜单。Tauri 2.12 未暴露 WebView2 原生开关，
    // 必须在主窗口注入 contextmenu preventDefault，且覆盖内嵌 iframe。
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
    )
    .expect("lib.rs 可读");
    let src = rs_strip_line_comments(&src);
    let win = src
        .find("WebviewWindowBuilder::new(")
        .expect("主窗口构建存在");
    let build = src[win..].find(".build()?").expect("主窗口 build 存在") + win;
    let body = &src[win..build];
    assert!(
        body.contains("initialization_script_for_all_frames("),
        "右键菜单禁用脚本必须覆盖所有 frame"
    );
    assert!(
        body.contains("contextmenu") && body.contains("preventDefault"),
        "注入脚本必须拦截 contextmenu 并阻止默认菜单"
    );
}

#[test]
fn r25_startup_loads_config_once_and_threads_it_through() {
    // R25 P0-2：lib.rs setup 内配置只能 load_with_status 一次，map 必须传给
    // resolve_start_dir_with_conf / try_open_with_anchor_with_conf 两条路径；
    // 旧实现 resolve_start_dir 与 try_open_with_anchor 各自 load 导致损坏自愈
    // 被二次加载抵消。state 层集成测试覆盖不到 lib.rs 调用顺序，这里钉住。
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
    )
    .expect("lib.rs 可读");
    // R26 P2：先剥行注释再匹配，避免注释里出现完整调用形态造成假绿/假红。
    let src = rs_strip_line_comments(&src);
    let setup = src.find(".setup(|app| {").expect("setup 存在");
    // R28：窗口改为 setup 里最先建（boot 页），`WebviewWindowBuilder::new`
    // 不再是装配段的结束标记；配置加载移进其后的 bootstrap 闭包。
    // 从 setup 起一直取到事件循环注册前，覆盖两条装配分支。
    let body_end = src[setup..]
        .find(".on_window_event(|window, event| {")
        .expect("事件循环注册点")
        + setup;
    let body = &src[setup..body_end];
    assert_eq!(
        body.matches("conf::load_with_status(").count(),
        1,
        "启动链只应加载配置一次：{body}"
    );
    assert!(
        body.contains("AppState::resolve_start_dir_with_conf(")
            && body.contains("AppState::try_open_with_anchor_with_conf("),
        "解析目录与开库必须使用带 conf 的函数：{body}"
    );
    assert!(
        !body.contains("AppState::resolve_start_dir(")
            && !body.contains("AppState::try_open_with_anchor("),
        "不得回退到自行二次加载配置的旧入口：{body}"
    );
    let conf_load = body.find("conf::load_with_status(").unwrap();
    let resolve = body.find("AppState::resolve_start_dir_with_conf(").unwrap();
    let open = body.find("AppState::try_open_with_anchor_with_conf(").unwrap();
    assert!(
        conf_load < resolve && resolve < open,
        "顺序必须是 加载配置 → 解析目录 → 开库：{body}"
    );
}

#[test]
fn r29_bootstrap_thread_catches_panic() {
    // R29 P1：bootstrap 承载整条初始化链，必须在线程入口 catch_unwind。
    // 旧实现只 match Result——panic 时线程静默死亡、窗口永驻 boot 页、无弹窗。
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
    )
    .expect("lib.rs 可读");
    let src = rs_strip_line_comments(&src);
    let spawn = src
        .find(".name(\"corpmail-bootstrap\".into())")
        .expect("bootstrap 后台线程存在");
    let body = &src[spawn..];
    let end = body
        .find(".map_err(|e| format!(\"启动线程创建失败：{e}\"))?")
        .expect("spawn 结束");
    let body = &body[..end];
    assert!(
        body.contains("catch_unwind(") && body.contains("AssertUnwindSafe(bootstrap)"),
        "bootstrap 必须包 catch_unwind + AssertUnwindSafe：{body}"
    );
    assert!(
        body.contains("Ok(Ok(()))")
            && body.contains("Ok(Err(err))")
            && body.contains("Err(payload)"),
        "三分支 Ok(Ok)/Ok(Err)/Err(panic) 必须齐全：{body}"
    );
}

#[test]
fn r29_startup_fatal_shows_dialog_only_once() {
    // R29 P1：闭包内只返回纯 Err，弹框统一由后台线程失败出口做一次。
    // R28 双弹框——闭包内 startup_fatal + 后台 Err 分支再弹一次。
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
    )
    .expect("lib.rs 可读");
    let src = rs_strip_line_comments(&src);
    let closure = src
        .find("let bootstrap = move ||")
        .expect("bootstrap 闭包存在");
    let closure_end = src[closure..]
        .find("\n        };")
        .expect("闭包结束")
        + closure;
    let body = &src[closure..closure_end];
    assert!(
        !body.contains("startup_fatal("),
        "装配闭包内不得弹框（只返回纯 Err）：{body}"
    );
    // 剥注释后 startup_fatal 恰好 3 处调用：装配失败 / navigate 失败 / 窗口缺失。
    // 用「调用总数 - 定义处」计数，兼容跨行写法。
    let calls = src.matches("startup_fatal(").count()
        - src.matches("fn startup_fatal(").count();
    assert_eq!(
        calls,
        3,
        "弹框只在后台失败出口（装配失败/navigate 失败/窗口缺失），共 3 处"
    );
}

#[test]
fn r29_split_menu_hidden_link_is_really_hidden() {
    // R29 P1：.split-menu a 的 display:flex 压过 UA [hidden]:none，
    // #ba-select-all 靠 JS 设 hidden 显隐——不补规则会恒显示，检索态点它静默失败。
    let css = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("src-tauri 父目录")
            .join("ui-dist/app.css"),
    )
    .expect("app.css 可读");
    assert!(
        css.contains(".topbar .split-menu a[hidden]")
            && css.contains(".topbar .split-menu button[hidden]"),
        "split-menu 内 a/button 的 [hidden] 必须显式 display:none"
    );
    let rule = css.find(".topbar .split-menu a[hidden]").unwrap();
    let block = &css[rule..rule + 90];
    assert!(block.contains("display: none"), "[hidden] 规则必须设 display:none");
}

#[test]
fn release_version_consistent_across_manifests() {
    // 版本号必须四链一致：Cargo.toml / Cargo.lock / tauri.conf.json / MSIX Identity。
    // 0.3.0 上架后的每次补丁都要同步，漏一处会出现安装包版本与应用版本不一致。
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let version = env!("CARGO_PKG_VERSION");
    let parts: Vec<&str> = version.split('.').collect();
    assert_eq!(parts.len(), 3, "版本须三段式：{version}");

    let cargo = std::fs::read_to_string(root.join("Cargo.toml")).expect("Cargo.toml 可读");
    assert!(
        cargo.contains(&format!("version = \"{version}\"")),
        "Cargo.toml 版本须为 {version}"
    );
    let lock = std::fs::read_to_string(root.join("Cargo.lock")).expect("Cargo.lock 可读");
    assert!(
        lock.contains(&format!("name = \"corpmail\"\nversion = \"{version}\"")),
        "Cargo.lock 的 corpmail 版本须为 {version}"
    );
    let tauri = std::fs::read_to_string(root.join("tauri.conf.json")).expect("tauri.conf.json 可读");
    assert!(
        tauri.contains(&format!("\"version\": \"{version}\"")),
        "tauri.conf.json 版本须为 {version}"
    );
    let manifest = std::fs::read_to_string(root.join("../store-assets/msix/AppxManifest.xml"))
        .expect("AppxManifest.xml 可读");
    let msix_version = format!("Version=\"{}.{}.{}.0\"", parts[0], parts[1], parts[2]);
    assert!(
        manifest.contains(&msix_version),
        "MSIX Identity 版本须为 {msix_version}"
    );
}
