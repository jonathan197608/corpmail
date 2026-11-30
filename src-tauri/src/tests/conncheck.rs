//! conncheck 模块单测（R8 验收第 4 条 / C11）：并发上限与超时槽位语义

use super::*;

#[test]
fn test_slot_caps_concurrent_checks() {
    let active = AtomicUsize::new(0);
    assert!(try_acquire(&active, 3));
    assert!(try_acquire(&active, 3));
    assert!(try_acquire(&active, 3));
    assert_eq!(active.load(Ordering::SeqCst), 3);
    assert!(
        !try_acquire(&active, 3),
        "第 4 次必须立即失败，不许再 spawn 一个不可回收线程"
    );
    // 槽位释放后可再占（RAII guard 的 Drop 路径）
    let active = Arc::new(active);
    let slot = TestSlot { active: Arc::clone(&active), released: Arc::new(AtomicBool::new(false)) };
    drop(slot);
    assert_eq!(active.load(Ordering::SeqCst), 2);
    assert!(try_acquire(&active, 3), "释放后名额可复用");
}

#[test]
fn with_timeout_rejects_when_limit_reached() {
    let active = Arc::new(AtomicUsize::new(0));
    for _ in 0..3 {
        assert!(try_acquire(&active, 3));
    }
    let out = with_timeout_limited(
        || TestOutcome::ok(0),
        Arc::clone(&active),
        3,
        Duration::from_millis(50),
    );
    assert!(!out.ok, "超上限不得启动测试");
    assert!(out.detail.contains("并发上限"), "要给用户明确原因");
    assert_eq!(active.load(Ordering::SeqCst), 3, "被拒的请求不该改变计数");
}

#[test]
fn timeout_does_not_release_the_leaked_threads_slot() {
    // 超时后线程仍挂在黑洞连接上：槽位必须继续被它占着，否则无限累积
    let active = Arc::new(AtomicUsize::new(0));
    let out = with_timeout_limited(
        || {
            std::thread::sleep(Duration::from_millis(300));
            TestOutcome::ok(0)
        },
        Arc::clone(&active),
        3,
        Duration::from_millis(30),
    );
    assert!(!out.ok);
    assert!(out.detail.contains("连接超时"));
    assert_eq!(
        active.load(Ordering::SeqCst),
        1,
        "超时返回不释放槽位；泄漏线程总数因此被钉死在上限"
    );
    // 后台线程自主终了后应释放（避免测试进程残留 global 状态）
    std::thread::sleep(Duration::from_millis(350));
    assert_eq!(active.load(Ordering::SeqCst), 0);
}

/// A7：后台线程 panic 不得伪装成「连接超时 15 秒」。
/// 旧实现 unwrap_or_else 把 Disconnected 与 Timeout 混报，elapsed_ms 恒 15000
#[test]
fn panicked_test_thread_reports_abort_not_timeout() {
    let active = Arc::new(AtomicUsize::new(0));
    let out = with_timeout_limited(
        || panic!("boom"),
        Arc::clone(&active),
        3,
        Duration::from_millis(100),
    );
    assert!(!out.ok, "panic 必须判失败");
    assert!(
        out.detail.contains("异常终止"),
        "报异常终止而非超时：{}",
        out.detail
    );
    assert!(
        !out.detail.contains("连接超时") && !out.detail.contains("15"),
        "不得伪装网络超时或恒定 15 秒：{}",
        out.detail
    );
    assert!(
        out.elapsed_ms < 100,
        "elapsed_ms 应为实测值（panic 即刻返回），而非恒 15000：{}",
        out.elapsed_ms
    );
    // 槽位随线程终了释放，不因 panic 泄漏
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(active.load(Ordering::SeqCst), 0, "panic 后槽位应释放");
}

/// 正常超时分支不受 A7 改动影响：文案与计口径保持（实测 ≈100ms，不再恒 15000）
#[test]
fn normal_timeout_keeps_original_wording() {
    let active = Arc::new(AtomicUsize::new(0));
    let out = with_timeout_limited(
        || {
            std::thread::sleep(Duration::from_millis(300));
            TestOutcome::ok(0)
        },
        Arc::clone(&active),
        3,
        Duration::from_millis(100),
    );
    assert!(!out.ok);
    assert!(out.detail.contains("连接超时"), "{}", out.detail);
    assert!(
        out.elapsed_ms >= 100 && out.elapsed_ms < 300,
        "{}",
        out.elapsed_ms
    );
    std::thread::sleep(Duration::from_millis(250));
}

/// 第十二轮 P2：槽位被挂死线程占满时，文案必须告知需重启，
/// 不能一律说「稍候再试」（用户重试无限次也不会恢复）。
#[test]
fn slot_exhaustion_hint_distinguishes_leaked_threads() {
    assert_eq!(
        slot_busy_message(3, 0),
        "测试连接过于频繁（并发上限 3），请稍候再试"
    );
    let hint = slot_busy_message(3, 2);
    // R24 D2：冷却回收替代「重启应用」——明确告知 1 分钟后自恢复
    assert!(hint.contains("自动恢复"), "{hint}");
    assert!(!hint.contains("稍候再试"), "挂死槽不能伪装成短暂限流：{hint}");
}

/// 第十三轮 P2：超时认领与线程回收必须靠同一令牌的 swap 配对。
/// 旧实现 store+add / load+sub 两步分离，交错后要么永久过计数，
/// 要么 usize 下溢显示天文数字并误导用户重启应用。
#[test]
fn leaked_slot_claim_is_pairwise_under_both_orders() {
    // 调用方先超时认领 → +1；线程后回收 → -1
    let settled = AtomicBool::new(false);
    let leaked = AtomicUsize::new(0);
    claim_leaked_slot(&settled, &leaked, false);
    assert_eq!(leaked.load(Ordering::SeqCst), 1);
    claim_leaked_slot(&settled, &leaked, true);
    assert_eq!(leaked.load(Ordering::SeqCst), 0);
    // 线程先结束 → 不记账；调用方随后超时 → 也不记账（槽已释放）
    let settled = AtomicBool::new(false);
    let leaked = AtomicUsize::new(0);
    claim_leaked_slot(&settled, &leaked, true);
    assert_eq!(leaked.load(Ordering::SeqCst), 0);
    claim_leaked_slot(&settled, &leaked, false);
    assert_eq!(leaked.load(Ordering::SeqCst), 0);
    // 重复回收不得下溢
    claim_leaked_slot(&settled, &leaked, true);
    assert_eq!(leaked.load(Ordering::SeqCst), 0);
}

#[test]
fn r24_cooled_leak_slot_is_reclaimed_once() {
    // R24 D2：黑洞线程 60s 后槽位自动回收，且与线程终了 drop 精确配对（只减一次）。
    // 用局部 active + released 模拟一个「已超时认领」的泄漏槽位。
    let active = Arc::new(AtomicUsize::new(1));
    let released = Arc::new(AtomicBool::new(false));
    {
        let mut q = leaked_entries().lock().unwrap_or_else(|e| e.into_inner());
        q.push((Arc::clone(&active), Arc::clone(&released), Instant::now() - LEAK_COOLDOWN));
    }
    let reaped = reap_expired_leaks(Instant::now());
    assert!(reaped >= 1, "到期泄漏槽位须被回收");
    assert_eq!(active.load(Ordering::SeqCst), 0, "回收后槽位归零");

    // 线程终了时 drop 同一 slot：released 已 true，不得二次减（防下溢）
    let slot = TestSlot { active: Arc::clone(&active), released: Arc::clone(&released) };
    drop(slot);
    assert_eq!(active.load(Ordering::SeqCst), 0, "线程终了不得重复归还已回收槽位");

    // 清理全局队列残留，避免污染其他用例
    leaked_entries().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[test]
fn r24_cooling_leak_slot_still_blocks_before_cooldown() {
    // R8 语义保留：冷却期内槽位仍被占用，第 4 次照常拒绝。
    let active = Arc::new(AtomicUsize::new(1));
    let released = Arc::new(AtomicBool::new(false));
    {
        let mut q = leaked_entries().lock().unwrap_or_else(|e| e.into_inner());
        q.push((Arc::clone(&active), Arc::clone(&released), Instant::now()));
    }
    let reaped = reap_expired_leaks(Instant::now());
    // 可能有其他测试的残留项到期，只断言本项未被回收（active 仍为 1）
    let _ = reaped;
    assert_eq!(active.load(Ordering::SeqCst), 1, "冷却期内槽位不得被回收");
    leaked_entries().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[test]
fn r24_leak_registration_happens_after_recv_verdict() {
    // 独立复审 P2：早于 recv_timeout 判决登记，会让后台稍后正常返回的
    // 槽位也被冷却锁 60s。运行时读源码，钉死「先 match 后 push」。
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/conncheck.rs"),
    )
    .expect("conncheck.rs 可读");
    let start = src
        .find("fn with_timeout_limited(")
        .expect("with_timeout_limited 存在");
    let end = src[start..]
        .find("\nfn with_timeout(")
        .map(|p| start + p)
        .unwrap_or(src.len());
    let body = &src[start..end];
    let verdict = body.find("let outcome = match rx.recv_timeout(timeout)").expect("须先判决");
    let claim = body.find("claim_leaked_slot(&settled").expect("调用方认领须在判决内");
    let push = body.rfind("q.push((leak_active").expect("冷却登记点存在");
    assert!(
        verdict < claim && claim < push,
        "顺序必须是 recv 判决 → 调用方认领 → 登记冷却，实际 {body}"
    );
}
