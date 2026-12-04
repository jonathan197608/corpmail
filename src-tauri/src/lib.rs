//! CorpMail - Tauri 2 桌面应用入口
//!
//! 架构：单一自定义协议 `ui://` 承载全部页面与片段——
//! - 全部 HTML 由 Rust 端 minijinja 渲染，前端只用 htmx 表达交互
//! - 静态资源（htmx.min.js / app.css）与模板均在编译期内嵌进二进制，离线可用
//! - 不监听任何本地端口，无防火墙弹窗
//! - SQLite（corpmail.db）存于 app_data_dir；账号密码走 OS 凭据保管（设计 §5.4）
//!
//! Windows 平台上，wry/WebView2 将自定义协议映射为 `http://<scheme>.localhost`，
//! macOS/Linux 直接使用原生 scheme，二者对页面同源、无 CORS 差异。

mod clean;
mod conf;
mod conncheck;
mod db;
mod mail;
mod net;
mod notify;
mod secrets;
mod state;
mod templates;
mod tray;
mod ui;

/// 错误转字符串（各模块 `map_err` 适配器共用；避免每个模块各写一份 `fn e`）
pub(crate) fn err<E: std::fmt::Display>(err: E) -> String {
    err.to_string()
}

/// panic payload → 可读文本（`panic!("…")` 与 `panic!("{}", x)` 两种常见形态）。
/// 迁移线程的 `catch_unwind` 用它把 panic 变成一条能显示给用户的错误
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "未知 panic".to_string()
    }
}

/// 单轮 worker 的返回码：`Stop` 表示应用退出/通道断开，`Continue` 表示下一轮。
/// 由外层循环根据 `worker_round` 的 Option 决定退出还是继续，保证单轮 panic
/// 只丢弃该轮，worker 不会永久停摆。
enum WorkerRound {
    Continue,
    Stop,
}

/// 后台 worker 的单轮 panic 兜底（R24 P1）：第三方解析/网络库一旦 panic，
/// 裸线程会直接死掉且无日志——seen/clean/定时调度从此永久停摆，用户只能重启。
/// 这里把 panic 转成一条 stderr 留痕，外层循环继续下一轮。
/// 返回值仅供需要看结果的调用点使用（四个 worker 都关心 Continue/Stop）。
#[allow(dead_code)]
fn worker_round<T>(name: &'static str, f: impl FnOnce() -> T) -> Option<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(v) => Some(v),
        Err(payload) => {
            eprintln!("[{name}] worker 本轮异常中止（{}），将在下一轮恢复", panic_text(payload.as_ref()));
            None
        }
    }
}

/// FFI 协议回调的 panic 兜底（R24 P1）：`ui://` 回调在 wry/WebView2 的
/// FFI 边界上，panic 跨 FFI 会 abort 整个进程（未保存的编辑全丢）。
/// 用 `Resp::text(500, …)` 给前端一个能显示的失败，而不是让进程死掉。
fn ui_route_guarded<A: ui::Assets>(
    state: &state::AppState,
    assets: &A,
    req: &ui::Req,
    tester: &dyn ui::ConnTester,
) -> ui::Resp {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ui::route(state, assets, req, tester)
    })) {
        Ok(resp) => resp,
        Err(payload) => {
            eprintln!("[ui] 请求 {} {} 处理异常（{}）", req.method, req.path, panic_text(payload.as_ref()));
            ui::Resp::ffi_panic()
        }
    }
}

use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

/// 主窗口入口 URL：自定义协议 `ui` 的根路径。
///
/// 平台差异（wry 约定）：Windows(WebView2) 上自定义协议以 `http://ui.localhost/`
/// 暴露并经 WebResourceRequested 过滤器分发（与官方 `http://tauri.localhost` 同机制）；
/// macOS(WKWebView)/Linux(WebKitGTK) 上为 `ui://localhost/`。
#[cfg(windows)]
const APP_URL: &str = "http://ui.localhost/";
#[cfg(not(windows))]
const APP_URL: &str = "ui://localhost/";

/// A3：E2E 专用运行时开关，只在 `cargo build --features e2e` 里生效。
/// 生产构建中 `cfg!(feature = "e2e")` 恒 `false`，短路掉整个环境变量读取——
/// 误设这些变量不可能改变生产二进制的迁移注入或自动退出行为。
fn e2e_flag(name: &str) -> bool {
    cfg!(feature = "e2e") && std::env::var_os(name).as_deref() == Some(std::ffi::OsStr::new("1"))
}

/// 应用主入口
pub fn run() {
    let builder = tauri::Builder::default()
        // 单实例（首个注册，确保在其他插件初始化前拦截第二实例；
        // 重复启动时聚焦已有主窗口而非新开，避免双实例并发写同一 SQLite/
        // 附件目录（WAL 容许多连接，但收件/清理双线程互踩会互相平白发工作）。
        // 第二实例不进入 run，交出 argv 后立即退出
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            // 唤起聚焦与托盘左键/菜单同一实现（tray::show_main：
            // unminimize + show + set_focus，窗口曾被隐藏时 show 幂等恢复）
            tray::show_main(app);
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .register_uri_scheme_protocol("ui", |ctx, request| {
            let app = ctx.app_handle();
            // R28：主窗口先于 AppState 创建，协议回调在装配完成前就可能进来。
            // 此时只服务静态 boot 页；其余请求明确 503。绝不能 `state()`——
            // 它会在状态缺失时 panic，跨 FFI 直接 abort 整个进程。
            let state = match app.try_state::<state::AppState>() {
                Some(s) => s,
                None => {
                    let boot_req = ui::Req::parse_from(&request);
                    if boot_req.path == "/__boot" {
                        return ui::to_http_response(ui::Resp::boot_page());
                    }
                    return ui::to_http_response(ui::Resp::not_ready());
                }
            };
            let assets = ui::EmbeddedAssets::new(app);
            // 请求体上限（审计 R55）：在克隆进 Req 之前拒绝，超大 body 不进内存两次
            if request.body().len() > ui::MAX_REQUEST_BODY {
                return ui::to_http_response(ui::Resp::payload_too_large());
            }
            let req = ui::Req::parse_from(&request);
            // debug 构建打印协议层请求（GUI 无控制台时也可用 stderr 日志观察）。
            // 只打 method + path + 查询参数「键名」：query 值可能含搜索词、
            // 第三方图片 URL、错误文案，不进日志（审计 P1-30）
            #[cfg(debug_assertions)]
            {
                let keys: Vec<&str> = req
                    .query
                    .split('&')
                    .filter(|p| !p.is_empty())
                    .map(|p| p.split('=').next().unwrap_or(""))
                    .collect();
                eprintln!(
                    "[ui] {} {} [{}] hx={}",
                    req.method,
                    req.path,
                    keys.join(","),
                    req.is_htmx_request
                );
            }
            ui::to_http_response(ui_route_guarded(&state, &assets, &req, &ui::RealTester))
        })
        .setup(|app| {
            // R24 独立复审 P1：协议回调可能早于 setup 注册，自定义目录打开失败
            // 并降级锚点库时，期间落库的邮件会进错库。先置启动冻结，窗口建好
            // 后再统一解冻；降级重试打开的 AppState 同样继承冻结位。
            state::enter_bootstrap_freeze();
            let started = std::time::Instant::now();
            let anchor = app.path().app_data_dir()?;
            startup_log_reset(&anchor);
            startup_log(&anchor, started, "setup: freeze on, anchor ready");

            // R28：主窗口先于 AppState 创建。boot 页是协议层静态响应，不依赖
            // 数据库/模板；Windows WebView2 初始化（首启 1-3s）与开库及五项
            // 存量修复并行，用户不再对着「进程在、窗口不来」干等。
            let boot_url: tauri::Url = format!("{APP_URL}__boot")
                .parse()
                .expect("boot URL 为常量拼接，恒合法");
            let main_window = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(boot_url))
                .title("企业邮箱客户端")
                .inner_size(1440.0, 900.0)
                .min_inner_size(560.0, 400.0)
                .background_color(tauri::webview::Color(0xf2, 0xf4, 0xf8, 0xff))
                .resizable(true)
                .center()
                // R27：禁用 WebView 右键菜单（含 iframe）。Tauri 2.12 未暴露
                // WebView2 的 AreDefaultContextMenusEnabled，改用注入脚本在
                // contextmenu 事件里 preventDefault，覆盖主框架与内嵌预览。
                .initialization_script_for_all_frames(
                    "document.addEventListener('contextmenu', function (e) { e.preventDefault(); });",
                )
                .build()?;
            startup_log(&anchor, started, "setup: main window built (boot page)");

            // R28：装配逻辑收进闭包，生产构建在后台线程跑；e2e 主链路仍同步跑
            // （阶段一/二依赖 setup 返回即就绪）。两条分支各自 move 闭包。
            let app_handle = app.handle().clone();
            let thread_handle = app_handle.clone();
            let anchor_for_boot = anchor.clone();
            let bootstrap = move || -> Result<(), Box<dyn std::error::Error>> {
                let app = &app_handle;
                let anchor = anchor_for_boot.as_path();
                // R24 独立复审 P1：协议回调注册早于 setup，冷启动打开/降级期间
                // 必须靠静态 BOOTSTRAP_FREEZE 冻结写入（已在闭包外置位）。
                // M5 自定义数据目录：先开锚点库读 data_dir_override 指针，
                // 指针有效则定位用户目录，否则安全回退锚点目录。
            // R25 P0-2：配置只加载一次并贯穿启动链。旧实现 resolve_start_dir
            // 内部 load 触发损坏自愈（原文已改名备份，指针从备份恢复到临时 map
            // 后被丢弃），随后 try_open_with_anchor 再 load 读到空 map → 指针与
            // D6 横幅全丢，向导保存还会覆盖唯一指针。这里一次性拿到 map 与
            // recovered 标记，两条启动路径复用同一份。
            let (conf_map, recovered_from_broken) = match conf::load_with_status(anchor) {
                Ok(v) => v,
                // R29：闭包内只返回纯 Err，弹框统一由调用方（后台线程 / e2e 同步分支）
                // 做一次。R28 曾在此直接 startup_fatal，后台 Err 分支又弹一次，同一
                // 错误连出两个原生对话框，用户要点两次「确定」才退出。
                Err(e) => return Err(e.into()),
            };
            startup_log(anchor, started, "bootstrap: config loaded");
            let data_dir =
                state::AppState::resolve_start_dir_with_conf(anchor, &conf_map);
            startup_log(anchor, started, "bootstrap: data dir resolved");
            // 启动降级（审计 P1-3）：自定义数据目录不可用（外置盘拔出/权限变更/
            // 库损坏）时回退锚点目录重试一次——迁移前的原数据就留在锚点，
            // 用户至少能进应用；两者皆失败才报错退出，且必须有可见提示
            let state = match state::AppState::try_open_with_anchor_with_conf(
                &data_dir,
                anchor,
                conf_map.clone(),
                recovered_from_broken,
            ) {
                Ok(s) => s,
                Err(err) if data_dir != anchor => {
                    eprintln!(
                        "[startup] 自定义数据目录不可用（{err}），回退默认目录 {}",
                        anchor.display()
                    );
                    match state::AppState::try_open_with_anchor_with_conf(
                        anchor,
                        anchor,
                        conf_map.clone(),
                        recovered_from_broken,
                    ) {
                        Ok(s) => {
                            // R24 D7：回退成功也必须让用户看到——否则用户以为
                            // 邮件丢了（其实在用默认目录）。横幅明示原目录与当前目录。
                            s.push_startup_notice(format!(
                                "原数据目录「{}」不可用（{err}），已临时使用默认目录「{}」。请检查磁盘/权限后重启以恢复原目录。",
                                data_dir.display(), anchor.display()
                            ));
                            s
                        }
                        // 回退仍失败：错误信息里同时保留两条原因，便于定位
                        Err(err2) => {
                            return Err(
                                format!("{err}\n\n回退默认目录同样失败：{err2}").into()
                            );
                        }
                    }
                }
                Err(err) => return Err(err.into()),
            };
            startup_log(
                anchor,
                started,
                "bootstrap: db opened, repairs done",
            );
            // M3 发送队列：单飞 worker（崩溃残留 queued 补发），窗口创建前就绪
            state.start_send_worker();
            // 新邮件通知钩子（收件轮完成 → 本轮窗口内未读新件汇总一条系统通知）
            // notify 自建独立连接查询（WAL 下与主库读写不互阻，收件线程回调零锁竞争）。
            // 复查五 P2-2：db_path 不能在注册时捕获——首启向导可能在同一会话内
            // 直切自定义数据目录（switch_data_dir_first_run/adopt，不重启），此时
            // 回调若仍指向旧锚点库，db::open 会凭空建一个幽灵空库并永不通知。
            // 注册点在 manage() 之前不能 state()，但**回调执行时**注入已完成，
            // 因此改为在闭包内动态取当前 AppState 的数据目录。
            {
                let handle: tauri::AppHandle = app.clone();
                let notify_handle = handle.clone();
                state.set_notify_hook(std::sync::Arc::new(move |since, _added| {
                    if let Some(st) = notify_handle.try_state::<state::AppState>() {
                        let db_path = st.data_dir().join("corpmail.db");
                        notify::on_fetch_finished(&notify_handle, &db_path, since);
                    }
                    // 收件轮结束未读数必已变化：同步刷新托盘角标
                    tray::refresh_badge(&notify_handle);
                }));
                // 托盘角标刷新钩子（UI 未读变更点 poke；调度线程兑底重刷）
                state.set_tray_hook(std::sync::Arc::new(move || {
                    tray::refresh_badge(&handle);
                }));
            }
            app.manage(state);
            startup_log(anchor, started, "bootstrap: state managed");

            // A3：e2e 构建默认仍不注入（95 迁移/冻结断言与阶段二复用链路依赖
            // 同步进程内状态）；只有第三阶段显式给 CORPMAIL_E2E_BACKGROUND=1，
            // 才在 E2E 二进制里跑与生产同构的后台链。生产构建恒注入。
            let e2e_background = e2e_flag("CORPMAIL_E2E_BACKGROUND");
            if cfg!(not(feature = "e2e")) || e2e_background {
                // 后台迁移执行器（M5 存储迁移后台化）：注入后 start_migration 走后台线程，
                // 协议回调立即返回（不再同步跑 VACUUM/附件复制阻塞前端），进度/结果经
                // 事件回传，迁移完成自动退出（用户重开即用新目录）。
                // 未注入（单元测试 / 主链路 e2e）时 start_migration 走同步，保持既有
                // 测试语义；第三阶段由开关临时打开，见 run.sh 6/7 步。
                let handle: tauri::AppHandle = app.clone();
                app.state::<state::AppState>()
                    .set_migration_executor(std::sync::Arc::new(move |dest| {
                        let app = handle.clone();
                        let dest = dest.to_string();
                        std::thread::Builder::new()
                            .name("corpmail-migration".into())
                            .spawn(move || {
                                let s = app.state::<state::AppState>();
                                // A5：RAII 复位「进行中」，panic 展开也不会把标志卡死
                                let _guard = s.migration_guard();
                                // C9：线程一启动就发事件，把「正在校验目标目录」
                                // 告知前端。后端的 create_dir_all / recover / 写探针
                                // 全在 migrate_impl 的第一条 attach 之前，慢盘上
                                // 这段零事件窗口不能被 60s 看门狗误判成卡死。
                                let _ = app.emit(
                                    "migration-progress",
                                    state::MigrationProgress {
                                        phase: "starting",
                                        detail: "正在校验目标目录…".into(),
                                        files_done: 0,
                                        files_total: None,
                                    },
                                );
                                // R10：panic 不会自己走进 Err 分支——不兜这一下，前端
                                // 模态既无进度也无出口，只能强杀。guard 仍负责复位标志
                                let result = std::panic::catch_unwind(
                                    std::panic::AssertUnwindSafe(|| {
                                        s.move_data_dir_progress(
                                            &dest,
                                            &|p: &state::MigrationProgress| {
                                                let _ = app.emit("migration-progress", p);
                                            },
                                        )
                                    }),
                                )
                                .unwrap_or_else(|payload| {
                                    Err(format!(
                                        "迁移线程异常中止（{}）。数据未被修改，可返回后重试。",
                                        panic_text(payload.as_ref())
                                    ))
                                });
                                match result {
                                    Ok(msg) => {
                                        // A10/A11：完整成功文案（新目录路径、旧备份可删）
                                        // 交给前端显示，并写明「未自动退出请手动重启」兜底。
                                        // R1（复查审计）：停止位只由 app.run 的
                                        // ExitRequested|Exit 置位（那里 R62 已有）；
                                        // 这里不再手动 request_shutdown——SHUTDOWN 无复位
                                        // 路径，若 exit(0) 未终止事件循环，提前置位会让
                                        // 四个常驻线程停在检查点不再恢复（僵尸态）。
                                        // exit 触发退出事件时自然置位，常驻线程与退出
                                        // 之间仍隔着 1.5s 的 wait_or_stop 缓冲。
                                        let _ = app.emit("migration-done", msg);
                                        // A3：第三阶段要留在进程里断言事件与落盘，由
                                        // CORPMAIL_E2E_NO_EXIT=1 只跳过退出调用；
                                        // 1.5s 渲染缓冲与生产自动退出保持不变。
                                        let e2e_no_exit = e2e_flag("CORPMAIL_E2E_NO_EXIT");
                                        let can_exit = wait_or_stop(
                                            std::time::Duration::from_millis(1500),
                                            std::time::Duration::from_millis(100),
                                        );
                                        if can_exit && !e2e_no_exit {
                                            app.exit(0);
                                        }
                                    }
                                    Err(e) => {
                                        // 迁移失败：解冻由 FreezeGuard 完成，回传错误
                                        let _ = app.emit("migration-error", e);
                                    }
                                }
                            })
                            .map(|_| ())
                            .map_err(|e| format!("后台迁移线程启动失败：{e}"))
                    }));
            }

            // M4-1 托盘常驻：图标 + 菜单 + 左键唤起 + 未读角标（需在 manage
            // 之后：refresh_badge 读 AppState）。第八轮 P2-5：失败只降级。
            tray::setup(app);
            startup_log(anchor, started, "bootstrap: tray ready");

            // 主窗口已可接管交互：解除 setup 期间的临时冻结。此前所有写请求
            // 都收到 409，不会落进降级重试期间可能被丢弃的库。
            // R27：worker 必须在解冻之后启动——首收 2s 定时器若撞上启动冻结，
            // 会把「数据迁移进行中」写成 fetch_error 的假报错。
            app.state::<state::AppState>().finish_bootstrap();
            startup_log(anchor, started, "bootstrap: unfrozen");

            // M4 收件调度 + M5 清理器 + M4-2 定时发送调度：常驻线程
            // （每轮重读设置，改参数即时生效）。
            spawn_fetch_scheduler(app.clone());
            spawn_clean_scheduler(app.clone());
            spawn_send_scheduler(app.clone());
            // 已读回写 worker：合并窗口 + 单次连接批量 STORE（替代每封一次登录）
            spawn_seen_worker(app.clone());
            startup_log(anchor, started, "bootstrap: workers spawned");

            // R24 D3 + 首启性能：PRAGMA quick_check 与库大小线性相关（实测 49s），
            // 移出启动关键路径，后台独立连接跑一次；失败写损坏标记并追加横幅，
            // 下次列表渲染/启动可见。路径取实际生效的 data_dir（回退场景 ≠ 解析目录）。
            {
                let db_path = app
                    .state::<state::AppState>()
                    .data_dir()
                    .join("corpmail.db");
                let handle: tauri::AppHandle = app.clone();
                db::spawn_quick_check(db_path, move |err| {
                    if let Some(st) = handle.try_state::<state::AppState>() {
                        st.push_startup_notice(format!(
                            "数据库完整性检查失败：{err}\n请备份 corpmail.db 并检查磁盘。"
                        ));
                    }
                });
            }
            startup_log(anchor, started, "bootstrap: quick check backgrounded");
            Ok(())
        };

        if cfg!(not(feature = "e2e")) || e2e_flag("CORPMAIL_E2E_BACKGROUND") {
            // 生产（及显式后台开关）：装配在后台线程跑，窗口已先显示 boot 页。
            std::thread::Builder::new()
                .name("corpmail-bootstrap".into())
                .spawn(move || {
                    // R29 P1：bootstrap 承载整条初始化链，必须按 R24 worker 同口径兜
                    // panic——match 只能接 Result，接不住 unwind。任一第三方库内部
                    // panic 而没兜住，线程静默死亡、窗口永驻 boot 页、进程存活无弹窗，
                    // 正是用户报「进程在、窗口不来」的最坏失败模式。
                    let outcome = std::panic::catch_unwind(
                        std::panic::AssertUnwindSafe(bootstrap),
                    );
                    let failure = match outcome {
                        Ok(Ok(())) => None,
                        Ok(Err(err)) => Some(format!("{err}")),
                        Err(payload) => Some(format!(
                            "启动线程异常中止（{}）",
                            panic_text(payload.as_ref())
                        )),
                    };
                    if let Some(err) = failure {
                        startup_log(&anchor, started, &format!("bootstrap: fatal {err}"));
                        startup_fatal(&thread_handle, &err);
                        thread_handle.exit(1);
                        return;
                    }
                    // 装配成功才 navigate；navigate 失败 / 主窗口缺失也必须落同一个
                    // 致命出口——否则窗口停在 boot 页、进程存活、用户无任何提示。
                    if let Some(window) = thread_handle.get_webview_window("main") {
                        let url: tauri::Url = APP_URL.parse().expect("入口 URL 恒合法");
                        if let Err(err) = window.navigate(url) {
                            startup_log(
                                &anchor,
                                started,
                                &format!("bootstrap: navigate failed: {err}"),
                            );
                            startup_fatal(
                                &thread_handle,
                                &format!("主窗口无法加载应用界面：{err}"),
                            );
                            thread_handle.exit(1);
                            return;
                        }
                        startup_log(&anchor, started, "bootstrap: app URL loaded");
                    } else {
                        startup_log(&anchor, started, "bootstrap: main window missing");
                        startup_fatal(&thread_handle, "主窗口不存在，无法加载应用界面");
                        thread_handle.exit(1);
                    }
                })
                .map_err(|e| format!("启动线程创建失败：{e}"))?;
        } else {
            // e2e 主链路：同步装配，保持阶段一/二「setup 返回即就绪」语义。
            bootstrap()?;
            let url: tauri::Url = APP_URL.parse().expect("入口 URL 恒合法");
            main_window.navigate(url)?;
            startup_log(&anchor, started, "setup: e2e sync path loaded app URL");
        }
        Ok(())
    })
        // M4-1 托盘常驻：关窗 = 隐藏主窗口（后台收件/定时发送继续），
        // 真退出走托盘菜单「退出」/ Cmd+Q（applicationShouldTerminate 不经
        // 窗口 CloseRequested，不受 prevent_close 影响）。Windows 无 Dock，
        // 首次隐藏时发一条引导通知（仅一次，避免打扰）
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                // 第八轮 P2-5：无托盘时 hide 会让窗口彻底无法恢复（无 Dock 的
                // Windows / 托盘初始化失败的平台），此时放行真退出。
                {
                    use tauri::Manager;
                    if window.app_handle().tray_by_id(tray::TRAY_ID).is_none() {
                        return; // 不 prevent_close：走系统默认关闭
                    }
                }
                api.prevent_close();
                let _ = window.hide();
                #[cfg(windows)]
                {
                    use std::sync::atomic::{AtomicBool, Ordering};
                    static TIPPED: AtomicBool = AtomicBool::new(false);
                    if !TIPPED.swap(true, Ordering::Relaxed) {
                        use tauri::Manager;
                        use tauri_plugin_notification::NotificationExt;
                        let app = window.app_handle().clone();
                        let _ = app
                            .notification()
                            .builder()
                            .title("CorpMail 仍在运行")
                            .body("主窗口已隐藏到系统托盘，点击托盘图标可重新打开。")
                            .show();
                    }
                }
            }
        });

    // E2E 专用：内嵌 W3C WebDriver 服务端（仅 `--features e2e` 构建）。
    // macOS 没有 WKWebView 的外部 driver（tauri-driver 只支持 Windows/Linux），
    // 插件在进程内起 HTTP 端口，由 @wdio/tauri-service 直连驱动 DOM 与截图。
    // 生产构建不编入该插件（Cargo [features] 默认关闭），无端口、无额外攻击面。
    #[cfg(feature = "e2e")]
    let builder = builder.plugin(tauri_plugin_wdio_webdriver::init());

    // 替代 builder.run(ctx)（其回调为空，无法订阅事件）：build + run 显式
    // 事件循环，订阅 macOS Reopen。行为与原 .run 一致（Tauri 的 run 内部
    // 即 build + run(空回调)）
    let app = builder
        .build(tauri::generate_context!())
        .expect("CorpMail 构建失败");

    // macOS 点击 Dock 图标 / 系统通知（userReactivated）→ applicationShouldHandleReopen。
    // 通知点击时系统只激活进程，最小化/被遮挡的主窗口不会自动前置——统一
    // 唤起聚焦（M1-4，与单实例插件聚焦同模式）。Windows 无对应事件：打包版
    // toast 点击自带前台激活（AppUserModelID 匹配），dev 下点击经单实例
    // 插件聚焦，均到达同样效果，无需代码路径
    // （Windows 侧零改动，无回归风险；真机行为随下次 Windows 发版联动验证）
    app.run(|_app_handle, _event| {
        // 退出：先置停止位（审计 R62）。ExitRequested 由托盘退出/Cmd+Q/系统关机触发，
        // Exit 是循环结束前的最后一拍——两者都置，任一路径都不会漏。
        // 本应用没有 prevent_exit 分支，置位后不会再回到"带全部线程继续跑"的状态
        if matches!(
            _event,
            tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit
        ) {
            request_shutdown();
        }
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Reopen { .. } = _event {
            // 第七轮 P2-6：关窗走 hide()（isVisible=false），tao 的聚焦调用
            // 对隐藏窗口是 no-op、applicationShouldHandleReopen 也不自动显示
            // ——必须显式 show。复用托盘/单实例同一实现，避免三处口径分叉。
            tray::show_main(_app_handle);
        }
    });
}

/// 启动阶段诊断日志（R28）：Windows GUI 子系统无控制台，stderr 没人看得见；
/// 每次启动截断一次并追加阶段耗时，用户报「进程在、窗口不来」时能直接定位卡点。
/// 诊断设施失败一律静默，不阻断启动。
static STARTUP_CLOCK: std::sync::OnceLock<(std::path::PathBuf, std::time::Instant)> =
    std::sync::OnceLock::new();

fn startup_log_reset(anchor: &std::path::Path) {
    let _ = std::fs::create_dir_all(anchor);
    let _ = std::fs::write(anchor.join("corpmail.startup.log"), "");
    // 供 bootstrap 内部的细粒度打点复用同一零点；与外层 started 相差 <1ms。
    let _ = STARTUP_CLOCK.set((anchor.to_path_buf(), std::time::Instant::now()));
}

/// 开库/修复等内部阶段打点。未走启动链（单测直接调 open/repair）时 no-op。
pub(crate) fn startup_stage(stage: &str) {
    if let Some((anchor, started)) = STARTUP_CLOCK.get() {
        startup_log(anchor, *started, stage);
    }
}

fn startup_log(anchor: &std::path::Path, started: std::time::Instant, stage: &str) {
    let line = format!("+{:>6} ms  {stage}\n", started.elapsed().as_millis());
    eprint!("[startup] {line}");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(anchor.join("corpmail.startup.log"))
    {
        use std::io::Write;
        let _ = file.write_all(line.as_bytes());
    }
}

/// 启动致命错误：原生对话框告知用户（GUI 子系统无控制台，stderr 无人可见）。
/// R28 起装配可能在后台线程执行，参数收敛为 `AppHandle`（`DialogExt` 对任意
/// `Manager` 实现）；R29 起本函数只负责弹框，返回 `()`——装配闭包返回纯 Err，
/// 由调用方（后台线程 / e2e 同步分支）统一决定如何终止，避免双弹框。
fn startup_fatal(app: &tauri::AppHandle, detail: &str) {
    use tauri_plugin_dialog::DialogExt;
    app.dialog()
        .message(format!(
            "CorpMail 无法启动。\n\n{detail}\n\n\
             请检查数据目录是否存在且可写；若曾修改数据目录，可删除配置文件 \
             corpmail.toml 中的 data_dir_override 后重新启动。"
        ))
        .title("CorpMail 启动失败")
        .blocking_show();
}

/// 常驻线程停止信号（审计 R62）：退出流程一开始置位，各线程在检查点收手——
/// 不再发起收件/发送/清理，不再写库，避免与正在收尾的进程抢 SQLite 写锁
static SHUTDOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn shutdown_requested() -> bool {
    SHUTDOWN.load(std::sync::atomic::Ordering::SeqCst)
}

fn request_shutdown() {
    SHUTDOWN.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// 可中断等待：长睡眠切成 `step` 小片，每片检查停止位。
/// 返回 `false` = 已请求退出，调用方应直接 `return`。
/// 常驻线程的 2s/30s/24h 等待一律走这里：直接 `thread::sleep(24h)` 的线程
/// 在退出时永远醒不来，只能随进程被杀（正在写库的那一下就可能留下半截事务）
fn wait_or_stop(total: std::time::Duration, step: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + total;
    loop {
        if shutdown_requested() {
            return false;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return true;
        }
        std::thread::sleep(step.min(deadline - now));
    }
}

/// 已读回写 worker（审计批 3）：单线程 + 1.5s 合并窗口。
///
/// 旧实现每点开一封未读邮件就 spawn 一个线程做完整 IMAP 连接/登录/SELECT/STORE，
/// 连点 20 封即 20 次登录（企业服务器按登录频次限流，触发后长时间收不到信）。
/// 现在：本地置已读只写库+唤醒；worker 窗口内合并，一次连接、单条命令覆盖多 UID。
/// 启动时自唤醒一次：补发上次崩溃遗留的 seen_pending 标志。
fn spawn_seen_worker<R: tauri::Runtime>(handle: tauri::AppHandle<R>) {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    handle.state::<state::AppState>().set_seen_channel(tx);
    let worker_handle = handle.clone();
    std::thread::spawn(move || {
        // R24 P1：panic 不得静默打死 worker；标志留在库里，重启后补发。
        // catch_unwind 按轮调用，单轮异常只丢这一轮。
        let mut failures = 0u32;
        // 复查四 P2-1：冻结期丢掉的唤醒不能就此消失，解冻后要主动补一轮
        let mut thaw_pending = false;
        loop {
            let outcome = worker_round("seen", || {
                // failures == 0 且非待补发：阻塞等待唤醒；failures > 0 或 thaw_pending：
                // 直接进入本轮（退避/解冻补偿不被 recv 阻塞架空）。
                if failures == 0 && !thaw_pending {
                    loop {
                        if shutdown_requested() {
                            return WorkerRound::Stop;
                        }
                        match rx.recv_timeout(std::time::Duration::from_secs(2)) {
                            Ok(()) => break,
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                return WorkerRound::Stop
                            }
                        }
                    }
                    if !wait_or_stop(
                        mail::seen::MERGE_WINDOW,
                        std::time::Duration::from_millis(500),
                    ) {
                        return WorkerRound::Stop;
                    }
                    while rx.try_recv().is_ok() {}
                }
                // 解冻补偿只做一轮，之后恢复常规等待
                thaw_pending = false;
                let state = worker_handle.state::<state::AppState>();
                // R14：迁移冻结期不连 IMAP，也不写即将被抛弃的旧库。
                // 复查四 P2-1：标志留在库里，但要记住「解冻后补一轮」，否则
                // 迁移失败原地继续运行时这些行要等到用户再点一封才回写。
                if state.migration_pending() {
                    eprintln!("[seen] 迁移冻结中，跳过本轮已读回写（解冻后自动补发，无需重启）");
                    failures = 0;
                    thaw_pending = true;
                    if !wait_or_stop(
                        std::time::Duration::from_millis(500),
                        std::time::Duration::from_millis(500),
                    ) {
                        return WorkerRound::Stop;
                    }
                    return WorkerRound::Continue;
                }
                match mail::seen::flush(&state, &mail::RealFetcher) {
                    Ok(n) => {
                        if n > 0 {
                            eprintln!("[seen] 已回写 {n} 封的服务器已读状态");
                        }
                        failures = 0;
                    }
                    Err(err) => {
                        failures += 1;
                        eprintln!("[seen] 回写失败（第 {failures} 次）：{err}");
                        if failures >= mail::seen::MAX_ATTEMPTS {
                            // 连续失败达上限：清标志放弃，避免永久重试（本地已读
                            // 不受影响）。放弃失败（A6）只记日志不参与退避——
                            // 标志仍在，下轮 flush 自然重试
                            match mail::seen::abandon(&state) {
                                Ok(n) if n > 0 => eprintln!(
                                    "[seen] 回写连续失败达上限，放弃 {n} 封的服务器已读同步（本地已读不受影响）"
                                ),
                                Ok(_) => {}
                                Err(giveup_err) => eprintln!(
                                    "[seen] 放弃回写时清标志失败（标志仍待回写，下轮自动重试）：{giveup_err}"
                                ),
                            }
                            failures = 0;
                            return WorkerRound::Continue;
                        }
                        if !wait_or_stop(
                            mail::seen::backoff(failures),
                            std::time::Duration::from_secs(2),
                        ) {
                            return WorkerRound::Stop;
                        }
                    }
                }
                WorkerRound::Continue
            });
            match outcome {
                Some(WorkerRound::Continue) => continue,
                Some(WorkerRound::Stop) => return,
                None => {
                    // 本轮 panic 已在 worker_round 内留痕；短暂退避避免热循环，
                    // 然后继续下一轮，避免 worker 永久停摆。
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    continue;
                }
            }
        }
    });
    // 崩溃残留补发（上次进程在标志置位后退出，server 侧仍显示未读）
    handle.state::<state::AppState>().notify_seen();
}

/// 收件调度线程（§6.2）：启动 2s 首收（sync_on_start 默认开）+ sync_interval_min 循环。
/// 每轮重读设置；间隔 0 = 仅手动。
///
/// 等待期按 30s 分片：旧实现一次 `sleep(整个周期)`，改间隔最长要等满一个旧周期才生效
/// （注释称"即时生效"不成立）。分片后设置改动最多 30s 生效（审计 P2-17）。
fn spawn_fetch_scheduler<R: tauri::Runtime>(handle: tauri::AppHandle<R>) {
    std::thread::spawn(move || {
        // 间隔读取（秒；0 = 仅手动）
        let read_interval = |handle: &tauri::AppHandle<R>| -> u64 {
            handle
                .state::<state::AppState>()
                .get(state::keys::SYNC_INTERVAL_MIN)
                .flatten()
                // R20 P2：与写端 settings.rs 同钳制，手改 DB 超大值不得让定时收件停摆
                .and_then(|v| v.parse::<u64>().ok().map(state::clamp_sync_interval_min))
                .unwrap_or(30)
        };
        let mut started = false;
        loop {
            let outcome = worker_round("fetch", || {
                if !started {
                    if !wait_or_stop(
                        std::time::Duration::from_secs(2),
                        std::time::Duration::from_secs(1),
                    ) {
                        return WorkerRound::Stop;
                    }
                    let state = handle.state::<state::AppState>();
                    let on_start = state
                        .get(state::keys::SYNC_ON_START)
                        .flatten()
                        .map(|v| v != "false")
                        .unwrap_or(true);
                    if on_start {
                        state.start_fetch();
                    }
                    started = true;
                }
                let mut interval = read_interval(&handle);
                if interval == 0 {
                    // 仅手动：小睡后重读，不触发（也避免忙等）
                    if !wait_or_stop(
                        std::time::Duration::from_secs(30),
                        std::time::Duration::from_secs(5),
                    ) {
                        return WorkerRound::Stop;
                    }
                    return WorkerRound::Continue;
                }
                let mut waited = 0u64;
                loop {
                    if !wait_or_stop(
                        std::time::Duration::from_secs(30),
                        std::time::Duration::from_secs(5),
                    ) {
                        return WorkerRound::Stop;
                    }
                    waited += 30;
                    let now = read_interval(&handle);
                    if now != interval {
                        interval = now;
                        if interval == 0 {
                            return WorkerRound::Continue;
                        }
                    }
                    if waited >= interval.saturating_mul(60) {
                        break;
                    }
                }
                if interval > 0 {
                    let st = handle.state::<state::AppState>();
                    // 后台更新进行中：本次定时触发直接忽略（不排队、不叠加线程）。
                    // start_fetch 内部 CAS 亦兜底，这里提前短路主要是语义明确 + 少一次调用
                    if st.fetch_snapshot().running {
                        eprintln!("[fetch] 定时触发时已有收件进行中，忽略本次");
                    } else {
                        st.start_fetch();
                    }
                }
                WorkerRound::Continue
            });
            match outcome {
                Some(WorkerRound::Continue) => continue,
                Some(WorkerRound::Stop) => return,
                None => {
                    // 本轮 panic 已在 worker_round 内留痕；短暂退避避免热循环，
                    // 然后继续下一轮，避免 worker 永久停摆。
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    continue;
                }
            }
        }
    });
}

/// 存储清理器线程（§5.2）：启动 30s 首清（避开启动高峰）+ 每 24h 循环；
/// 策略每轮重读；失败仅记日志，下轮再试。
fn spawn_clean_scheduler<R: tauri::Runtime>(handle: tauri::AppHandle<R>) {
    std::thread::spawn(move || {
        let mut first = true;
        loop {
            let outcome = worker_round("clean", || {
                if first {
                    if !wait_or_stop(
                        std::time::Duration::from_secs(30),
                        std::time::Duration::from_secs(5),
                    ) {
                        return WorkerRound::Stop;
                    }
                    first = false;
                }
                let state = handle.state::<state::AppState>();
                // R43 P1：与 HTTP 路由 R24 D4 同口径——**先登记副作用，再判冻结**。
                // 旧实现只在轮首判一次 pending：清理事务 + 孤儿扫描可持续数秒，
                // 期间用户从设置页触发迁移，迁移的两道 fence（HTTP / SMTP）都
                // 看不到这个写者，快照取到清理前的库；清理随后提交到旧库，
                // 重启后已永久删除的邮件复活、detached 回退，无任何提示。
                // 登记后迁移会等计数归零才快照，快照必然包含清理结果。
                let side_effect = state.enter_side_effect(true);
                // 复查四 P2-1：冻结期跳过的清理不能等满下一个 24h，解冻后立刻补一轮
                let thaw_pending = if state.migration_pending() {
                    let why = match state.migration_phase() {
                        state::MigrationPhase::Running => "迁移进行中",
                        _ => "迁移待重启",
                    };
                    eprintln!("[clean] {why}，跳过本轮清理");
                    true
                } else {
                    if let Err(err) = clean::run(&state) {
                        eprintln!("[clean] 清理器执行失败：{err}");
                    }
                    false
                };
                // guard 只覆盖本轮清理本身，必须在下面的 24h/30s 等待之前退场，
                // 否则迁移等 side_effect 归零会一直耗到超时而放弃。
                drop(side_effect);
                // 冻结期/刚解冻时用 30s 分片轮询，正常态仍维持 24h 周期
                let period = if thaw_pending {
                    std::time::Duration::from_secs(30)
                } else {
                    std::time::Duration::from_secs(24 * 3600)
                };
                if !wait_or_stop(period, std::time::Duration::from_secs(30)) {
                    return WorkerRound::Stop;
                }
                WorkerRound::Continue
            });
            match outcome {
                Some(WorkerRound::Continue) => continue,
                Some(WorkerRound::Stop) => return,
                None => {
                    // 本轮 panic 已在 worker_round 内留痕；短暂退避避免热循环，
                    // 然后继续下一轮，避免 worker 永久停摆。
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    continue;
                }
            }
        }
    });
}

/// 定时发送调度线程（M4-2 + A1）：每 2s 扫描到点草稿并派发。
/// A1 撤销窗口只有 8 秒，扫描间隔必须降到秒级（否则窗口被扫描周期吞掉）；
/// 查询走 idx_scheduled_due 部分索引，2s 一次的代价可忽略。
/// 启动即扫一轮——应用关闭期间到点的定时邮件，下次启动立即补发。
/// 同一轮兼作托盘角标兑底刷新：每 10 轮（20s）一次，保持原有节奏
fn spawn_send_scheduler<R: tauri::Runtime>(handle: tauri::AppHandle<R>) {
    std::thread::spawn(move || {
        let mut tick = 0u32;
        let mut boot_scan = false;
        loop {
            let outcome = worker_round("sched", || {
                if !boot_scan {
                    let dispatched = mail::dispatch_due_scheduled(&handle.state::<state::AppState>());
                    if dispatched > 0 {
                        eprintln!("[sched] 启动补发定时邮件 {dispatched} 封");
                    }
                    boot_scan = true;
                }
                if !wait_or_stop(
                    std::time::Duration::from_secs(2),
                    std::time::Duration::from_secs(1),
                ) {
                    return WorkerRound::Stop;
                }
                let state = handle.state::<state::AppState>();
                mail::dispatch_due_scheduled(&state);
                tick += 1;
                if tick.is_multiple_of(10) {
                    tray::refresh_badge(&handle);
                }
                WorkerRound::Continue
            });
            match outcome {
                Some(WorkerRound::Continue) => continue,
                Some(WorkerRound::Stop) => return,
                None => {
                    // 本轮 panic 已在 worker_round 内留痕；短暂退避避免热循环，
                    // 然后继续下一轮，避免 worker 永久停摆。
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    continue;
                }
            }
        }
    });
}
