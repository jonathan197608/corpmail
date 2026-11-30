//! 测试连接（设计 §8.1）：SMTP `test_connection` + IMAP `SELECT INBOX` 双通道
//!
//! 用途：首启向导"测试并保存"与设置·发信/收信 tab"测试连接/测试收信"。
//! 两库均为纯同步 API（imap 3.0.0-alpha.15 实测为同步实现，无 async 依赖），
//! 与 `ui://` 协议回调的同步语义直接相配。
//! 防抖：前端按钮请求期禁用（§7），此处天然串行。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// 单通道测试结果
#[derive(Debug, Clone, serde::Serialize)]
pub struct TestOutcome {
    pub ok: bool,
    pub elapsed_ms: u64,
    /// 失败原因（供页面展示；成功时为空）
    pub detail: String,
}

impl TestOutcome {
    fn ok(elapsed_ms: u64) -> Self {
        Self {
            ok: true,
            elapsed_ms,
            detail: String::new(),
        }
    }

    fn fail(elapsed_ms: u64, detail: impl Into<String>) -> Self {
        Self {
            ok: false,
            elapsed_ms,
            detail: detail.into(),
        }
    }
}

/// 连接测试网络超时（秒）：imap 3.0.0-alpha 无内置网络超时（TLS 握手被内网设备
/// 黑洞时会永久阻塞，且本函数运行在 ui:// 协议回调线程——挂起即向导 UI 无响应）。
/// 搬到后台线程 + 带限期收结果；超时后回调立即返回，后台线程自主终了。
const TEST_TIMEOUT: Duration = Duration::from_secs(15);

/// 全局并发上限（R8 验收第 4 条）：超时线程无法 kill，也拿不到带读超时的
/// TcpStream 句柄，它会永久挂在 select() 上并持一个连接。旧实现每重试一次
/// 泄漏一个不可回收线程、无上界；这里用计数把「泄漏线程总数」钉死在 3。
const MAX_CONCURRENT_TESTS: usize = 3;

/// 槽位凭证：由**后台线程**持有，线程终了才释放。超时返回不释放，
/// 这样挂在黑洞连接上的线程会一直占着名额，第 4 次起直接失败（R8）。
///
/// R24 D2：`released` 让「线程终了」与「冷却回收」对同一槽位只减一次——
/// 谁先把 false CAS 成 true，谁负责 `active.fetch_sub(1)`。
struct TestSlot {
    active: Arc<AtomicUsize>,
    released: Arc<AtomicBool>,
}

impl Drop for TestSlot {
    fn drop(&mut self) {
        if !self
            .released
            .swap(true, Ordering::SeqCst)
        {
            self.active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// 超时被放弃的后台线程数（它们持有 TestSlot 直到自行终了）。
/// 槽位耗尽时用它区分「真并发过多」（稍候可恢复）与「黑洞连接挂死」（只能重启），
/// 避免第 12 轮审计指出的误导文案：旧提示一律说「稍候再试」，用户重试几十次
/// 后仍锁死，只能盲猜要重启应用。
static LEAKED_SLOTS: AtomicUsize = AtomicUsize::new(0);

/// R24 D2 根治：黑洞线程无法 kill，但其占用的槽位不能在冷却期后永久失效。
/// 超时认领时把 (active, released, 到期时刻) 登记到全局队列；每次测试入口
/// 先回收到期项——CAS released false→true 成功者 `active.fetch_sub(1)`，
/// 与线程终了时的 drop 精确配对（只减一次）。
/// 保留 R8「3 次锁死」短期语义：冷却期内依旧拒绝第 4 次；冷却期后自恢复。
const LEAK_COOLDOWN: Duration = Duration::from_secs(60);
type LeakEntry = (Arc<AtomicUsize>, Arc<AtomicBool>, Instant);
static LEAKED_ENTRIES: std::sync::OnceLock<std::sync::Mutex<Vec<LeakEntry>>> =
    std::sync::OnceLock::new();

fn leaked_entries() -> &'static std::sync::Mutex<Vec<LeakEntry>> {
    LEAKED_ENTRIES.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// 回收冷却期已满的泄漏槽位。返回本次回收数量（测试可断言）。
fn reap_expired_leaks(now: Instant) -> usize {
    let mut guard = leaked_entries().lock().unwrap_or_else(|e| e.into_inner());
    let mut reaped = 0usize;
    guard.retain(|(active, released, at)| {
        if now.duration_since(*at) < LEAK_COOLDOWN {
            return true;
        }
        // CAS 成功 = 线程还没终了，由我们归还槽位；失败 = 线程已归还，跳过
        if !released.swap(true, Ordering::SeqCst) {
            active.fetch_sub(1, Ordering::SeqCst);
            reaped += 1;
        }
        false
    });
    if reaped > 0 {
        let _ = LEAKED_SLOTS.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            n.checked_sub(reaped)
        });
    }
    reaped
}

/// 超时放弃与线程回收对同一令牌做一次 swap：谁 swap 出 false 谁负责记账。
/// 旧实现用「先 store(true) 再 fetch_add」/「先 load 再 fetch_sub」两次独立
/// 原子操作，交错后要么永久过计数（线程先 load 到 false、调用方后 +1），
/// 要么短暂下溢（调用方 store 后线程先 -1，usize 回绕成天文数字）。
/// 语义：调用方超时且先认领 → +1（确实有挂死线程占槽）；后台线程后认领
/// → -1（终于回收）。若后台线程先认领，说明它已正常结束，调用方不再记账。
fn claim_leaked_slot(settled: &AtomicBool, leaked: &AtomicUsize, from_thread: bool) {
    if settled.swap(true, Ordering::SeqCst) {
        if from_thread {
            let _ = leaked.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        }
    } else if !from_thread {
        leaked.fetch_add(1, Ordering::SeqCst);
    }
}

fn slot_busy_message(max: usize, leaked: usize) -> String {
    if leaked > 0 {
        // R24 D2：冷却回收 60s 后自动归还槽位，不再要求用户重启
        format!("连接测试线程无响应（{leaked} 个未回收），请检查服务器地址与端口，约 1 分钟后自动恢复")
    } else {
        format!("测试连接过于频繁（并发上限 {max}），请稍候再试")
    }
}

fn try_acquire(active: &AtomicUsize, max: usize) -> bool {
    active
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            (n < max).then_some(n + 1)
        })
        .is_ok()
}

/// 带限期执行网络测试（后台线程 + recv_timeout）。
/// 参数化计数/上限/超时，便于在单测里用局部计数器与毫秒级超时做真实并发验证。
fn with_timeout_limited(
    f: impl FnOnce() -> TestOutcome + Send + 'static,
    active: Arc<AtomicUsize>,
    max: usize,
    timeout: Duration,
) -> TestOutcome {
    if !try_acquire(&active, max) {
        let leaked = LEAKED_SLOTS.load(Ordering::SeqCst);
        return TestOutcome::fail(0, slot_busy_message(max, leaked));
    }
    let released = Arc::new(AtomicBool::new(false));
    let slot = TestSlot {
        active: Arc::clone(&active),
        released: Arc::clone(&released),
    };
    // R24 D2：调用方超时认领时登记「冷却回收器」，60s 后自动归还槽位
    let leak_active = Arc::clone(&active);
    let leak_released = Arc::clone(&released);
    let settled = Arc::new(AtomicBool::new(false));
    let thread_settled = Arc::clone(&settled);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // A7：后台闭包 panic 不能伪装成网络超时。旧实现 recv_timeout 的
        // unwrap_or_else 把 Disconnected（线程已死）与 Timeout 混为一谈，
        // 一律报「连接超时（15 秒无响应）」误导排查；catch_unwind 把 panic
        // 转为明确的失败结果送回，elapsed_ms 用真实耗时而非恒 15000
        let t = Instant::now();
        let outcome = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
            Ok(o) => o,
            Err(payload) => {
                let reason = payload
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "未知".to_string());
                eprintln!("[conncheck] 连接测试线程 panic：{reason}");
                TestOutcome::fail(
                    t.elapsed().as_millis() as u64,
                    "连接测试线程异常终止，请重试；若持续出现请重启应用",
                )
            }
        };
        let _ = tx.send(outcome);
        // 显式释放：槽位生命周期与后台线程一致，而非与调用方一致
        drop(slot);
        // 若调用方已因超时放弃，黑洞线程终于返回时把未回收计数还回去
        claim_leaked_slot(&thread_settled, &LEAKED_SLOTS, true);
    });
    let started = Instant::now();
    let outcome = match rx.recv_timeout(timeout) {
        Ok(outcome) => outcome,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            // 先让 claim_leaked_slot 裁决本轮到底算不算泄漏；只有调用方认领
            // 成功才登记冷却回收器。早登记会让「后台稍后正常返回」也被冷却
            // 锁 60s（独立复审 P2）。
            claim_leaked_slot(&settled, &LEAKED_SLOTS, false);
            TestOutcome::fail(
                started.elapsed().as_millis() as u64,
                format!(
                    "连接超时（{} 秒无响应，请检查网络或服务器地址）",
                    timeout.as_secs()
                ),
            )
        }
        // 后台线程未及 send 即终止（超出 catch_unwind 覆盖面的意外退出）：
        // 仍不得伪装成超时，报异常终止 + stderr 留痕（A7）
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            let elapsed = started.elapsed().as_millis() as u64;
            eprintln!("[conncheck] 连接测试通道提前关闭（后台线程意外终止）");
            TestOutcome::fail(
                elapsed,
                "连接测试线程异常终止，请重试；若持续出现请重启应用",
            )
        }
    };
    // 判完再登记，且仍以 settled 裁决为准：只有「调用方认领 + 后台未认领」
    // 的黑洞槽位才进冷却表，正常完成/通道异常断开都不占 60s。
    if settled.load(Ordering::SeqCst)
        && let Ok(mut q) = leaked_entries().lock()
    {
        q.push((leak_active, leak_released, Instant::now()));
    }
    outcome
}

fn with_timeout(f: impl FnOnce() -> TestOutcome + Send + 'static) -> TestOutcome {
    // 全局 static 无法直接装进 Arc，用 OnceLock 只初始化一次
    static GLOBAL: std::sync::OnceLock<Arc<AtomicUsize>> = std::sync::OnceLock::new();
    let active = GLOBAL.get_or_init(|| Arc::new(AtomicUsize::new(0))).clone();
    // R24 D2：每次测试前先回收冷却期满的泄漏槽位——黑洞线程无法 kill，
    // 但其名额在 60s 后自动归还，用户不再需要盲目重启应用。
    reap_expired_leaks(Instant::now());
    with_timeout_limited(f, active, MAX_CONCURRENT_TESTS, TEST_TIMEOUT)
}

/// SMTP 通道测试：连接 + TLS（按模式）+ EHLO（lettre `test_connection`）
pub fn smtp_test(
    host: &str,
    port: u16,
    mode: crate::net::TlsMode,
    account: &str,
    password: &str,
) -> TestOutcome {
    let (host, account, password) = (host.to_string(), account.to_string(), password.to_string());
    with_timeout(move || {
        let t = Instant::now();
        let ms = || t.elapsed().as_millis() as u64;
        // 先做有界 TCP 探活：imap/lettre 自身无连接超时，探活把"不可达"从
        // 15 秒整体超时降为 10 秒内的明确原因（并避免后台线程长期挂起）
        if let Err(e) = crate::net::probe_tcp(&host, port) {
            return TestOutcome::fail(ms(), e);
        }
        let transport = match mode.smtp_transport(&host, port, &account, &password) {
            Ok(t) => t,
            Err(e) => return TestOutcome::fail(ms(), e),
        };
        // test_connection：TCP+TLS+EHLO（不做 AUTH——凭据正确性在发信时最终校验）
        match transport.test_connection() {
            Ok(true) => TestOutcome::ok(ms()),
            Ok(false) => TestOutcome::fail(ms(), "服务器无响应"),
            // 失败文案必须带端口与改法：587/143 填错模式的用户才能自己纠正
            Err(e) => TestOutcome::fail(ms(), format!("连接失败：{e}{}", mode.hint(port))),
        }
    })
}

/// IMAP 通道测试：按模式连接 + LOGIN + SELECT INBOX（设计 §8.1）
pub fn imap_test(
    host: &str,
    port: u16,
    mode: crate::net::TlsMode,
    account: &str,
    password: &str,
) -> TestOutcome {
    let (host, account, password) = (host.to_string(), account.to_string(), password.to_string());
    with_timeout(move || {
        let t = Instant::now();
        let ms = || t.elapsed().as_millis() as u64;
        // 同 smtp_test：先用有界探活给出明确原因（imap 无连接/读超时接口）
        if let Err(e) = crate::net::probe_tcp(&host, port) {
            return TestOutcome::fail(ms(), e);
        }
        let client = match imap::ClientBuilder::new(&host, port)
            .mode(mode.imap_mode())
            .connect()
        {
            Ok(c) => c,
            Err(e) => {
                return TestOutcome::fail(ms(), format!("连接失败：{e}{}", mode.hint(port)));
            }
        };
        let mut sess = match client.login(&account, &password) {
            Ok(s) => s,
            Err((e, _)) => return TestOutcome::fail(ms(), format!("登录失败：{e}")),
        };
        // SELECT INBOX 验证邮箱可访问（与首启后收件同路径）
        let outcome = match sess.select("INBOX") {
            Ok(_) => TestOutcome::ok(ms()),
            Err(e) => TestOutcome::fail(ms(), format!("无法打开收件箱：{e}")),
        };
        let _ = sess.logout();
        outcome
    })
}

#[cfg(test)]
#[path = "tests/conncheck.rs"]
mod tests;
