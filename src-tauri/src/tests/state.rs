//! state 模块单元测试（自 src/state.rs 内联 #[cfg(test)] mod tests 集中迁移；
//! 经 #[path] 引入回原模块，use super::* 保留白盒语义）

use super::*;
use crate::conf::save;
use crate::db::{open, settings};
use crate::mail::{now_epoch, save_draft};

/// 测试便捷：读取成功即展开（错误路径见 tests/conf.rs 的 Err 断言）
fn load(p: &Path) -> std::collections::BTreeMap<String, String> {
    crate::conf::load(p).expect("配置读取失败")
}

#[test]
fn first_fetch_days_parses_full_zero() {
    // 回归：选"全部"（配置=0）曾因 .filter(|v| *v>0) 被吞成默认 7 天，只拉近一周。
    // 0 是合法值 = 全部（UID SEARCH ALL），必须原样透传给 fetch。
    assert_eq!(first_fetch_days_from_raw("0"), 0, "0=全部，不得被过滤");
    assert_eq!(first_fetch_days_from_raw("7"), 7);
    assert_eq!(first_fetch_days_from_raw("30"), 30);
    assert_eq!(first_fetch_days_from_raw("90"), 90);
    // 解析失败/未配置 → 兜底默认 30（与 defaults 一致）
    assert_eq!(first_fetch_days_from_raw(""), 30);
    assert_eq!(first_fetch_days_from_raw("abc"), 30);
    // 第七轮 P3-2：配置层上限必须与 imap_since 的 clamp(1,365) 一致，
    // 否则配 1000 天实际只拉 365 天且无提示。
    assert_eq!(first_fetch_days_from_raw("1000"), 365);
    assert_eq!(first_fetch_days_from_raw("3650"), 365);
    assert_eq!(first_fetch_days_from_raw("-5"), 0, "负数钳为 0=全部");
}

#[test]
fn fetch_watchdog_resets_hung_round() {
    let dir = temp_dir("wd");
    let state = AppState::open(&dir);
    // 模拟挂起轮：running 且 started_at 拨回 6 分钟前（超出看门狗 300s）
    {
        let mut s = state.fetch_state.lock().unwrap();
        s.running = true;
        s.epoch = 7;
        s.started_at = now_epoch() - (FETCH_WATCHDOG_SECS + 60);
    }
    let snap = state.fetch_snapshot();
    assert!(!snap.running, "看门狗应复位挂起轮");
    assert!(snap.last_error.contains("收件超时"), "应给出超时原因");
    assert!(snap.just_finished, "复位应触发一次完成刷新");
    assert_eq!(
        snap.epoch, 8,
        "复位应推进 epoch（挂起线程的迟到 finish 将被丢弃）"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fetch_late_finish_discarded_by_epoch() {
    let dir = temp_dir("wd-late");
    let state = AppState::open(&dir);
    // 看门狗已复位（epoch 3），挂起线程的 epoch=2 finish 不得写状态
    state.fetch_end(2, 99, "迟到的失败");
    let snap = state.fetch_snapshot();
    assert_eq!(snap.new_count, 0, "迟到结果必须丢弃");
    assert!(!snap.last_error.contains("迟到"), "迟到错误不得污染展示");
    assert!(!snap.just_finished);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mbx-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn fresh_state_is_unconfigured() {
    let dir = temp_dir("fresh");
    let s = AppState::open(&dir);
    assert!(!s.configured(), "全新库应未配置");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn configured_after_prefix_set() {
    let dir = temp_dir("cfg");
    let s = AppState::open(&dir);
    s.set_batch(&[(keys::ACCOUNT_PREFIX, "demo")]).unwrap();
    assert!(s.configured());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn batch_write_reads_back() {
    let dir = temp_dir("batch");
    let s = AppState::open(&dir);
    s.set_batch(&[
        (keys::SMTP_HOST, "smtp.example.cn"),
        (keys::RECV_HOST, "imap.example.cn"),
    ])
    .unwrap();
    assert_eq!(
        s.get(keys::SMTP_HOST).unwrap().as_deref(),
        Some("smtp.example.cn")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn move_data_dir_snapshots_and_writes_pointer() {
    let base = temp_dir("move-ok");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    // 造数据：配置 + 一封草稿 + 一个附件独立文件
    state.set_batch(&[(keys::ACCOUNT_PREFIX, "demo")]).unwrap();
    let id = save_draft(
        &state,
        &crate::mail::DraftInput {
            id: None,
            from_addr: "demo@chinatelecom.cn".into(),
            from_name: "张伟".into(),
            to_addrs: "peer@x.cn".into(),
            cc_addrs: String::new(),
            bcc_addrs: String::new(),
            subject: "迁移用例".into(),
            body_text: "正文".into(),
            in_reply_to: None,
            scheduled_at: 0,
        },
    )
    .unwrap();
    let att = anchor.join("attachments/2026-10").join(id.to_string());
    std::fs::create_dir_all(&att).unwrap();
    std::fs::write(att.join("1_a.bin.gz"), b"gz-bytes").unwrap();

    let dest = base.join("moved");
    let msg = state.move_data_dir(dest.to_str().unwrap()).unwrap();
    assert!(msg.contains("重启"), "提示应含重启生效：{msg}");
    // 新库可打开且数据齐全
    let moved_db = dest.join("corpmail.db");
    let conn = open(&moved_db).unwrap();
    let n: i64 = conn
        .query_row("SELECT count(*) FROM emails", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "快照应含全部邮件");
    // 配置不落库（验收拍板）：库无可配置键，配置随 corpmail.toml 常驻锚点
    assert!(
        settings::get(&conn, keys::ACCOUNT_PREFIX)
            .unwrap()
            .is_none(),
        "配置键不得入库（迁移库当然也没有）"
    );
    let cfg_after = load(&anchor);
    assert_eq!(
        cfg_after.get(keys::ACCOUNT_PREFIX).map(String::as_str),
        Some("demo"),
        "配置应在锚点 corpmail.toml（数据目录变更不影响）"
    );
    assert!(
        dest.join(format!("attachments/2026-10/{id}/1_a.bin.gz"))
            .exists(),
        "附件文件应复制"
    );
    // 指针仅写独立配置文件（不落库，验收拍板简化）；启动解析定位新目录
    let anchor_conn = open(&anchor.join("corpmail.db")).unwrap();
    assert!(
        settings::get(&anchor_conn, keys::DATA_DIR)
            .unwrap()
            .is_none(),
        "迁移指针不得写库（corpmail.toml 为唯一持久源）"
    );
    let cfg = load(&anchor);
    assert_eq!(
        cfg.get(keys::DATA_DIR).map(String::as_str),
        Some(dest.to_str().unwrap()),
        "指针应写独立配置文件 corpmail.toml"
    );
    assert_eq!(
        AppState::resolve_start_dir(&anchor),
        dest,
        "启动解析应定位新目录"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn move_data_dir_rejects_invalid_targets() {
    let base = temp_dir("move-bad");
    let cur = base.join("cur");
    std::fs::create_dir_all(&cur).unwrap();
    let state = AppState::open(&cur);
    assert!(
        state.move_data_dir(cur.to_str().unwrap()).is_err(),
        "相同目录拒绝"
    );
    assert!(
        state
            .move_data_dir(cur.join("sub").to_str().unwrap())
            .is_err(),
        "子目录拒绝"
    );
    let other = base.join("other");
    std::fs::create_dir_all(&other).unwrap();
    // 已有 corpmail.db 的目录拒绝
    std::fs::write(other.join("corpmail.db"), b"exists").unwrap();
    assert!(
        state.move_data_dir(other.to_str().unwrap()).is_err(),
        "占用目录拒绝"
    );
    // 相对路径拒绝
    assert!(state.move_data_dir("relative/dir").is_err());
    // 失败不应留下指针（配置文件与库镜像均不得写入）
    let conn = open(&cur.join("corpmail.db")).unwrap();
    assert!(
        settings::get(&conn, keys::DATA_DIR).unwrap().is_none(),
        "失败不得写库指针"
    );
    drop(conn);
    assert!(
        !load(&cur).contains_key(keys::DATA_DIR),
        "失败不得写配置文件指针"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn resolve_start_dir_falls_back_safely() {
    // 无库 / 无配置 → 回退锚点
    let empty = temp_dir("resolve-empty");
    assert_eq!(AppState::resolve_start_dir(&empty), empty);
    // 配置指针指向不存在的目录（外置盘拔出）→ 回退锚点
    let anchor = temp_dir("resolve-anchor");
    let state = AppState::open(&anchor);
    state
        .set_batch(&[(keys::DATA_DIR, "/nonexistent/removed-usb")])
        .unwrap();
    drop(state);
    assert!(
        anchor.join(crate::conf::CONFIG_FILE).is_file(),
        "set_batch 应同步写独立配置文件"
    );
    assert_eq!(
        AppState::resolve_start_dir(&anchor),
        anchor,
        "指针失效应回退锚点目录"
    );
    let _ = std::fs::remove_dir_all(&empty);
    let _ = std::fs::remove_dir_all(&anchor);
}

#[test]
fn resolve_start_dir_survives_anchor_db_deletion() {
    // 验收反馈场景：迁移后用户删除锚点目录 corpmail.db —— 指针在独立配置文件
    // corpmail.toml 中，删除库不影响定位，不误判首次启动
    let base = temp_dir("resolve-anchor-del");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    // 造一封邮件：验证定位后数据完整（非空壳）
    state.set_batch(&[(keys::ACCOUNT_PREFIX, "demo")]).unwrap();
    save_draft(
        &state,
        &crate::mail::DraftInput {
            id: None,
            from_addr: "demo@chinatelecom.cn".into(),
            from_name: "张伟".into(),
            to_addrs: "peer@x.cn".into(),
            cc_addrs: String::new(),
            bcc_addrs: String::new(),
            subject: "兜底定位用例".into(),
            body_text: "正文".into(),
            in_reply_to: None,
            scheduled_at: 0,
        },
    )
    .unwrap();
    let dest = base.join("moved");
    state.move_data_dir(dest.to_str().unwrap()).unwrap();
    drop(state);
    // 迁移后：锚点保留兼容镜像库 + 独立配置文件（配置不随数据迁移）
    assert!(anchor.join("corpmail.db").is_file(), "锚点兼容镜像库存在");
    assert!(
        anchor.join(crate::conf::CONFIG_FILE).is_file(),
        "独立配置文件已写入"
    );
    // 用户删除锚点库 —— 定位不受影响
    std::fs::remove_file(anchor.join("corpmail.db")).unwrap();
    assert_eq!(
        AppState::resolve_start_dir(&anchor),
        dest,
        "锚点库被删后应经配置文件继续定位自定义目录（不误判首次启动）"
    );
    // 定位到的库可正常打开且数据完整（非空壳）
    let conn = open(&dest.join("corpmail.db")).unwrap();
    let n: i64 = conn
        .query_row("SELECT count(*) FROM emails", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "自定义目录数据完整");
    // 模拟重启后（数据目录已在新位置）：不复活锚点库、无待生效提示
    let state2 = AppState::open_with_anchor(&dest, &anchor);
    assert!(
        !anchor.join("corpmail.db").exists(),
        "open 不得复活锚点库文件"
    );
    assert_eq!(
        state2.pending_data_dir(),
        None,
        "指针已生效（==当前目录）应无待生效提示"
    );
    // 配置指针也失效（指向已删目录）→ 回退锚点
    let mut cfg = load(&anchor);
    cfg.insert(keys::DATA_DIR.to_string(), "/nonexistent/usb-gone".into());
    save(&anchor, &cfg).unwrap();
    assert_eq!(
        AppState::resolve_start_dir(&anchor),
        anchor,
        "指针失效应回退锚点"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn pending_data_dir_reads_config_file_after_db_delete() {
    // 未重启状态下删锚点库：待生效目录从 corpmail.toml 读出（迁移待生效仍可见）
    let base = temp_dir("pending-conf");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    let dest = base.join("moved");
    state.move_data_dir(dest.to_str().unwrap()).unwrap();
    drop(state);
    std::fs::remove_file(anchor.join("corpmail.db")).unwrap();
    // 重新打开（锚点=默认目录，数据目录也还是它——模拟未重启进程）
    let state2 = AppState::open_with_anchor(&anchor, &anchor);
    assert_eq!(
        state2.pending_data_dir().as_deref(),
        Some(dest.to_str().unwrap()),
        "迁移待生效应能从配置文件读出"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn resolve_start_dir_rejects_hollow_pointer_target() {
    // 有效性加强：配置指针指向存在但无 corpmail.db 的目录（空壳）→ 不采纳，回退锚点
    let base = temp_dir("resolve-hollow");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let hollow = base.join("hollow");
    std::fs::create_dir_all(&hollow).unwrap();
    let mut cfg = crate::conf::ConfigMap::new();
    cfg.insert(
        keys::DATA_DIR.to_string(),
        hollow.to_string_lossy().into_owned(),
    );
    save(&anchor, &cfg).unwrap();
    assert_eq!(
        AppState::resolve_start_dir(&anchor),
        anchor,
        "空壳目录不得被当作有效数据目录"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn config_keys_stored_in_toml_only() {
    // 配置键仅写 corpmail.toml（唯一持久源，验收拍板简化）：不落库、get 直读回；
    // 非配置键仅入库；配置文件丢失后无库镜像可回填（by-design：需重新配置）
    let base = temp_dir("conf-solo");
    let dir = base.join("data");
    std::fs::create_dir_all(&dir).unwrap();
    let state = AppState::open(&dir);
    state
        .set_batch(&[
            (keys::ACCOUNT_PREFIX, "zhangw.gd"),
            (keys::SMTP_HOST, "smtp.test.cn"),
            (keys::ACCOUNT_DOMAIN, "@chinatelecom.cn"),
            (keys::KEEP_INBOX_DAYS, "60"), // 非配置键：仅入库
        ])
        .unwrap();
    assert_eq!(
        state.get(keys::SMTP_HOST).unwrap().as_deref(),
        Some("smtp.test.cn")
    );
    let cfg = load(&dir);
    assert_eq!(
        cfg.get(keys::SMTP_HOST).map(String::as_str),
        Some("smtp.test.cn"),
        "配置文件应含服务器配置"
    );
    assert_eq!(
        cfg.get(keys::ACCOUNT_PREFIX).map(String::as_str),
        Some("zhangw.gd"),
        "配置文件应含账号配置"
    );
    assert!(
        !cfg.contains_key(keys::KEEP_INBOX_DAYS),
        "非配置键不得入配置文件"
    );
    // 库中无配置键（验收拍板：DB 不保存 corpmail.toml 已有配置）
    {
        let conn = open(&dir.join("corpmail.db")).unwrap();
        assert!(
            settings::get(&conn, keys::SMTP_HOST).unwrap().is_none(),
            "配置键不得写库"
        );
        assert_eq!(
            settings::get(&conn, keys::KEEP_INBOX_DAYS)
                .unwrap()
                .as_deref(),
            Some("60"),
            "非配置键正常入库"
        );
    }
    drop(state);
    // 配置文件丢失：无镜像可回填（唯一持久源语义），重新打开后未配置
    std::fs::remove_file(dir.join(crate::conf::CONFIG_FILE)).unwrap();
    AppState::open(&dir);
    assert!(
        !dir.join(crate::conf::CONFIG_FILE).is_file(),
        "无库镜像时不得凭空重建配置文件"
    );
    let state2 = AppState::open(&dir);
    assert!(
        state2.get(keys::SMTP_HOST).unwrap().is_none(),
        "配置文件丢失后读不到配置（需重新配置）"
    );
    assert!(!state2.configured(), "应回到未配置态");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn delete_old_backup_removes_files_but_keeps_config() {
    // 迁移后（重启生效态）：删除锚点备份 —— 数据/定位不受影响。
    // 注意 fixture 必须有邮件：启动自动清理会删掉空的遗留库
    //（try_auto_clean_empty_old_backup），无邮件的话备份活不到手动删除那一步
    let base = temp_dir("backup-del");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    state.set_batch(&[(keys::ACCOUNT_PREFIX, "demo")]).unwrap();
    save_draft(
        &state,
        &crate::mail::DraftInput {
            id: None,
            from_addr: "demo@chinatelecom.cn".into(),
            from_name: "张伟".into(),
            to_addrs: "peer@x.cn".into(),
            cc_addrs: String::new(),
            bcc_addrs: String::new(),
            subject: "备份保留用例".into(),
            body_text: "正文".into(),
            in_reply_to: None,
            scheduled_at: 0,
        },
    )
    .unwrap();
    let att = anchor.join("attachments/2026-10/1");
    std::fs::create_dir_all(&att).unwrap();
    std::fs::write(att.join("1_a.bin.gz"), [7u8; 64]).unwrap();
    let dest = base.join("moved");
    state.move_data_dir(dest.to_str().unwrap()).unwrap();
    drop(state);
    // 模拟重启：数据目录已在新位置
    let state2 = AppState::open_with_anchor(&dest, &anchor);
    let (bytes, files) = state2.old_backup_stats().expect("应统计到备份");
    assert!(bytes >= 64, "统计应含附件文件：{bytes}");
    assert!(files >= 2, "统计应含库与附件文件：{files}");
    let (freed, removed) = state2.delete_old_backup().unwrap();
    assert_eq!(freed, bytes, "释放字节应与统计一致");
    assert_eq!(removed, files);
    assert!(!anchor.join("corpmail.db").exists(), "锚点库应被删除");
    assert!(!anchor.join("attachments").exists(), "备份附件目录应被删除");
    assert!(
        anchor.join(crate::conf::CONFIG_FILE).is_file(),
        "配置文件必须保留"
    );
    assert_eq!(
        AppState::resolve_start_dir(&anchor),
        dest,
        "删除备份后定位不受影响"
    );
    assert!(dest.join("corpmail.db").is_file(), "当前数据完好");
    // 重复删除 → 无备份可删
    assert!(state2.delete_old_backup().is_err());
    let _ = std::fs::remove_dir_all(&base);
}

/// 迁移重启后：旧目录遗留库为空（仅配置、无邮件/附件）→ 启动自动清理，
/// 免去存储页手动删除；配置文件与新目录数据不受影响
#[test]
fn auto_clean_removes_empty_old_backup_after_restart() {
    let base = temp_dir("auto-clean-empty");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    // 空库：仅配置行（典型：装好首设后立即改目录，还没收到任何邮件）
    state.set_batch(&[(keys::ACCOUNT_PREFIX, "demo")]).unwrap();
    let dest = base.join("moved");
    state.move_data_dir(dest.to_str().unwrap()).unwrap();
    drop(state);
    // 迁移后未重启：本进程还持有旧库，自动清理不得在迁移会话内提前发生
    //（该断言同时验证清理只在重启后触发）
    // 模拟重启：新目录生效，启动链自动清理空遗留
    let state2 = AppState::open_with_anchor(&dest, &anchor);
    assert!(
        !anchor.join("corpmail.db").exists(),
        "空遗留库应在重启后被自动清理"
    );
    assert!(
        !anchor.join("corpmail.db-wal").exists() && !anchor.join("corpmail.db-shm").exists(),
        "遗留 wal/shm 一并清理"
    );
    assert!(!anchor.join("attachments").exists(), "空附件目录一并清理");
    assert!(
        anchor.join(crate::conf::CONFIG_FILE).is_file(),
        "配置文件必须保留（指针仍指向新目录）"
    );
    assert!(
        state2.old_backup_stats().is_none(),
        "清理后存储页不再显示迁移备份"
    );
    assert!(dest.join("corpmail.db").is_file(), "新目录数据完好");
    assert_eq!(
        AppState::resolve_start_dir(&anchor),
        dest,
        "定位不受清理影响"
    );
    // 幂等：再次重启不误删任何东西（无遗留可清）
    drop(state2);
    AppState::open_with_anchor(&dest, &anchor);
    assert!(dest.join("corpmail.db").is_file());
    let _ = std::fs::remove_dir_all(&base);
}

/// 迁移重启后：旧目录遗留库有邮件 → 自动清理跳过，备份保留给用户手动删
#[test]
fn auto_clean_keeps_backup_when_old_db_has_mails() {
    let base = temp_dir("auto-clean-keep");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    state.set_batch(&[(keys::ACCOUNT_PREFIX, "demo")]).unwrap();
    save_draft(
        &state,
        &crate::mail::DraftInput {
            id: None,
            from_addr: "demo@chinatelecom.cn".into(),
            from_name: "张伟".into(),
            to_addrs: "peer@x.cn".into(),
            cc_addrs: String::new(),
            bcc_addrs: String::new(),
            subject: "遗留数据".into(),
            body_text: "正文".into(),
            in_reply_to: None,
            scheduled_at: 0,
        },
    )
    .unwrap();
    let dest = base.join("moved");
    state.move_data_dir(dest.to_str().unwrap()).unwrap();
    drop(state);
    let state2 = AppState::open_with_anchor(&dest, &anchor);
    assert!(
        anchor.join("corpmail.db").is_file(),
        "有邮件的遗留库不得被自动清理"
    );
    assert!(
        state2.old_backup_stats().is_some(),
        "存储页仍应显示迁移备份"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// 迁移后未重启：本进程仍直连旧库，删旧备份会让后续写入落进已 unlink 的文件
/// → 重启后只剩迁移时快照，期间变更全丢。必须拒绝（审计 P2-7）
#[test]
fn delete_old_backup_refuses_before_restart() {
    let base = temp_dir("backup-pending");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    let dest = base.join("moved");
    state.move_data_dir(dest.to_str().unwrap()).unwrap();
    assert!(
        state.pending_data_dir().is_some(),
        "未重启时指针应处于待生效态"
    );
    let err = state.delete_old_backup().unwrap_err();
    assert!(err.contains("尚未重启生效"), "应提示先重启：{err}");
    assert!(anchor.join("corpmail.db").is_file(), "拒绝时不得删除旧库");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn delete_old_backup_refuses_without_migration() {
    // 未迁移（数据就在默认目录）：无可删除备份
    let dir = temp_dir("backup-none");
    let state = AppState::open(&dir);
    assert_eq!(
        state.delete_old_backup().unwrap_err(),
        "当前使用默认数据目录，无迁移备份"
    );
    assert!(state.old_backup_stats().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn get_or_falls_back_to_default() {
    let dir = temp_dir("def");
    let s = AppState::open(&dir);
    let d = defaults();
    assert_eq!(
        s.get_or(keys::SMTP_HOST, &d).as_deref(),
        Some(SMTP_HOST_DEFAULT),
        "未设置时回退预填默认值"
    );
    s.set_batch(&[(keys::SMTP_HOST, "smtp.other.cn")]).unwrap();
    assert_eq!(
        s.get_or(keys::SMTP_HOST, &d).as_deref(),
        Some("smtp.other.cn")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn folder_counts_start_at_zero() {
    let dir = temp_dir("counts");
    let s = AppState::open(&dir);
    let c = s.folder_counts();
    assert_eq!(c["inbox"], 0);
    assert_eq!(c["inbox_unread"], 0);
    assert_eq!(c["sent"], 0);
    assert_eq!(c["draft"], 0);
    assert_eq!(s.attachments_stats(), (0, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn full_address_appends_domain() {
    assert_eq!(
        full_address("demo", "@chinatelecom.cn"),
        "demo@chinatelecom.cn",
        "默认域名拼接"
    );
    assert_eq!(
        full_address("demo", "chinatelecom.cn"),
        "demo@chinatelecom.cn",
        "缺前导 @ 自动补齐"
    );
    assert_eq!(full_address("demo", ""), "demo", "空域名退化为前缀");
}

#[test]
fn persist_fetch_cursor_advances_monotonically_and_resets_on_uidvalidity_change() {
    // 需求2 断点续传 + C4 并发加固：每批入库后立即持久化游标；
    // 单调性以 DB 侧现值为准（不看内存快照），uidvalidity 变化无条件采纳。
    let dir = temp_dir("cursor");
    let state = AppState::open(&dir);
    let read_uid = |state: &AppState| {
        state
            .with_conn(|c| settings::get(c, keys::LAST_UID))
            .unwrap()
    };
    let read_uv = |state: &AppState| {
        state
            .with_conn(|c| settings::get(c, keys::LAST_UIDVALIDITY))
            .unwrap()
    };
    let push = |state: &AppState, uv: u32, uid: u32, sync: bool| {
        state.with_conn(|conn| {
            persist_fetch_cursor(conn, keys::LAST_UIDVALIDITY, keys::LAST_UID, uv, uid, sync)
        })
    };

    // 1) 首拉后首个批次：uidvalidity + uid 落库；sync=false 不写 last_sync_at
    push(&state, 1, 100, false).unwrap();
    assert_eq!(read_uv(&state).as_deref(), Some("1"));
    assert_eq!(read_uid(&state).as_deref(), Some("100"));
    assert!(
        state
            .with_conn(|c| settings::get(c, keys::LAST_SYNC_AT))
            .unwrap()
            .is_none(),
        "非收尾调用不得写 last_sync_at"
    );

    // 2) 同空间下一批 uid 更大：推进
    push(&state, 1, 150, false).unwrap();
    assert_eq!(read_uid(&state).as_deref(), Some("150"));

    // 3) 单调不回退：uid 更小（SINCE 兜底命中可能低于已推进值）不得改写
    push(&state, 1, 120, false).unwrap();
    assert_eq!(read_uid(&state).as_deref(), Some("150"));

    // 4) C4 竞态模拟：无视内存状态的"旧轮迟写"——DB 已推进到 200，
    //    旧轮携带过期快照值 150 写入也不得回退（DB 侧单调）
    push(&state, 1, 200, false).unwrap();
    push(&state, 1, 150, false).unwrap(); // 旧轮迟到写
    assert_eq!(read_uid(&state).as_deref(), Some("200"));

    // 5) R16 P1：uidvalidity 变化 + 空批(uid=0)——UID 空间重置，uid 必须归零。
    // 旧实现在此只写 UV 不写 uid，旧 uid=200 残留 → 新邮箱 UID 从 1 开始时
    // resolve_uids 走增量 201:* 滤掉全部新邮件，永久漏收。
    push(&state, 2, 0, false).unwrap();
    assert_eq!(read_uv(&state).as_deref(), Some("2"));
    assert_eq!(
        read_uid(&state).as_deref(),
        Some("0"),
        "UV 变化时 uid 必须无条件重置为 0（含空批），否则新 UID 空间永久漏收"
    );

    // 6) uidvalidity 变化（UID 空间重置）：无条件采纳新空间，uid 允许变小
    push(&state, 3, 5, false).unwrap();
    assert_eq!(read_uv(&state).as_deref(), Some("3"));
    assert_eq!(read_uid(&state).as_deref(), Some("5"));

    // 7) R16 配套：同空间空批 uid=0 不得把已推进游标回退到 0
    push(&state, 3, 0, false).unwrap();
    assert_eq!(
        read_uid(&state).as_deref(),
        Some("5"),
        "同 UV 空批不得回退游标（只有 UV 变化才无条件采纳）"
    );

    // 8) 收尾（sync=true）：补写 last_sync_at
    push(&state, 3, 5, true).unwrap();
    assert!(
        state
            .with_conn(|c| settings::get(c, keys::LAST_SYNC_AT))
            .unwrap()
            .is_some(),
        "收尾调用应写 last_sync_at"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)] // chmod 只读目录仅在 Unix 可靠（C6 清理回归）
#[test]
fn move_data_dir_cleans_residue_and_restores_pointer_on_save_failure() {
    // C6：迁移中途失败必须清目标残留（快照/附件副本）并回滚内存镜像指针，
    // 否则向导重试同目录被"目标已存在 corpmail.db"拦死，形成无出口的半保存态
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("mig-fail");
    let state = AppState::open(&dir);
    state.set_batch(&[(keys::ACCOUNT_PREFIX, "demo")]).unwrap();
    let target = std::env::temp_dir().join(format!("mbx-mig-fail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&target);

    // 锚点目录置只读 → conf::save（写 corpmail.toml.tmp）失败
    let mut perms = std::fs::metadata(&dir).unwrap().permissions();
    perms.set_mode(0o555);
    std::fs::set_permissions(&dir, perms).unwrap();
    let res = state.move_data_dir(target.to_str().unwrap());
    // 恢复可写（后续清理依赖）
    let mut perms = std::fs::metadata(&dir).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&dir, perms).unwrap();

    let err = res.expect_err("锚点只读时配置写入应失败");
    assert!(
        err.contains("配置文件写入失败"),
        "错误信息应指明配置写入：{err}"
    );
    // R2：失败必须解冻，否则 UI 会停在"请重启"却并没有完成迁移
    assert!(
        !state.migration_pending(),
        "迁移失败必须清除冻结位，让用户继续用旧目录"
    );
    assert!(
        !target.join("corpmail.db").exists(),
        "失败后必须清理目标快照残留，否则重试被拦（C6）"
    );
    assert!(
        state.get(keys::DATA_DIR).unwrap().is_none(),
        "失败后内存镜像指针必须回滚（镜像须与文件一致）"
    );
    // 失败后原地重试：目标已无残留，锚点恢复可写 → 应成功
    state
        .move_data_dir(target.to_str().unwrap())
        .expect("重试应成功（无残留 + 可写）");
    assert!(
        target.join("corpmail.db").exists(),
        "重试成功后目标应含快照库"
    );
    let _ = std::fs::remove_dir_all(&target);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 目标目录已有 attachments/ → 拒绝迁移（避免合并后回滚整目录删除误伤用户文件）
#[test]
fn move_data_dir_rejects_existing_attachments() {
    let base = temp_dir("move-att-exists");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    let dest = base.join("dest");
    std::fs::create_dir_all(dest.join("attachments")).unwrap();
    std::fs::write(dest.join("attachments/user-file.txt"), b"keep").unwrap();

    let err = state.move_data_dir(dest.to_str().unwrap()).unwrap_err();
    assert!(err.contains("attachments"), "应指出冲突来源：{err}");
    assert!(
        dest.join("attachments/user-file.txt").is_file(),
        "拒绝迁移时不得触碰目标目录既有文件"
    );
    assert!(!dest.join("corpmail.db").exists(), "拒绝时不应产生快照库");
    let _ = std::fs::remove_dir_all(&base);
}

/// 指针写入失败 → 回滚只删本次产出物：目标目录里用户既有文件必须原样保留
/// （旧实现对 dest/attachments 直接 remove_dir_all，属不可逆误删）
#[test]
fn move_data_dir_rollback_spares_preexisting_files() {
    let base = temp_dir("move-rollback");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    let dest = base.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("notes.txt"), b"keep-me").unwrap();
    // 让配置写入必然失败：原子保存的临时文件路径被同名目录占位
    // （tmp 名带 pid，见 conf::save，故按同格式构造）
    std::fs::create_dir_all(anchor.join(format!(
        "{}.{}.tmp",
        crate::conf::CONFIG_FILE,
        std::process::id()
    )))
    .unwrap();

    let err = state.move_data_dir(dest.to_str().unwrap()).unwrap_err();
    assert!(
        err.contains("配置文件写入失败"),
        "应停在指针写入步骤：{err}"
    );
    assert!(!dest.join("corpmail.db").exists(), "回滚应删除本次快照库");
    assert_eq!(
        std::fs::read(dest.join("notes.txt")).unwrap(),
        b"keep-me",
        "回滚不得删除目标目录既有文件"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn start_fetch_skips_when_unconfigured() {
    // 回归：启动 2s 首收跑在向导之前，未拦截时会以空账号写一条
    // 「凭据缺失」假错误——用户完成首配后状态条立刻显示这条陈旧错误
    let dir = temp_dir("fetch-unconfigured");
    let state = AppState::open(&dir);
    state.start_fetch();
    let snap = state.fetch_snapshot();
    assert!(!snap.running, "未配置不得开轮");
    assert!(
        snap.last_error.is_empty(),
        "未配置不得写错误：{}",
        snap.last_error
    );
    assert_eq!(snap.epoch, 0, "未配置不得推进代际");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 运行中重复触发（定时/页面重复请求）应被忽略：不开启新轮、不改变代际
#[test]
fn start_fetch_ignored_while_running() {
    let dir = temp_dir("fetch-ignore");
    let state = AppState::open(&dir);
    state.set_batch(&[(keys::ACCOUNT_PREFIX, "demo")]).unwrap();
    {
        let mut s = state.fetch_state.lock().unwrap_or_else(|e| e.into_inner());
        s.running = true;
        s.epoch = 7;
    }
    state.start_fetch();
    let s = state.fetch_state.lock().unwrap_or_else(|e| e.into_inner());
    assert!(s.running, "运行中应保持运行");
    assert_eq!(s.epoch, 7, "运行中重复触发不得开启新轮（epoch 不变）");
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 收件名额上限：正常轮打满 → 拒绝并说明；被判死的轮打满 → 提示重启
#[test]
fn fetch_refuses_new_round_at_hang_cap() {
    let dir = temp_dir("fetch-cap");
    let state = AppState::open(&dir);
    // 正常轮打满（并发 4）：本次跳过，说明原因
    state.active_rounds.store(
        MAX_CONCURRENT_FETCH_ROUNDS,
        std::sync::atomic::Ordering::SeqCst,
    );
    state.start_fetch();
    let snap = state.fetch_snapshot();
    assert!(!snap.running, "达到上限时不得开新轮");
    assert!(
        snap.last_error.contains("后台运行"),
        "应说明拒绝原因：{}",
        snap.last_error
    );
    // 已被看门狗判死（detached，线程可能永不返回）的轮打满：只能重启
    state
        .active_rounds
        .store(0, std::sync::atomic::Ordering::SeqCst);
    state.detached_rounds.store(
        MAX_DETACHED_FETCH_ROUNDS,
        std::sync::atomic::Ordering::SeqCst,
    );
    state.start_fetch();
    let snap = state.fetch_snapshot();
    assert!(!snap.running, "detached 上限同样拒绝");
    assert!(
        snap.last_error.contains("后台无响应"),
        "应提示重启：{}",
        snap.last_error
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// R20 P2：收件间隔与 inline 上限的写端/读端共用同一钳制纯函数。
/// 真值表钉死边界值；源码护栏钉死两个读端确实调用（运行期读源码，避免
/// include_str! 在变异注入期间编译期缓存造成假绿）。
#[test]
fn r20_shared_config_clamps_are_called_on_both_read_paths() {
    assert_eq!(clamp_sync_interval_min(0), 0, "0 = 仅手动，不能被钳成 1");
    assert_eq!(clamp_sync_interval_min(30), 30);
    assert_eq!(clamp_sync_interval_min(10_080), 10_080);
    assert_eq!(clamp_sync_interval_min(100_000), 10_080, "手改超大值必须钳到 7 天");

    assert_eq!(clamp_inline_attach_mb(1), 1);
    assert_eq!(clamp_inline_attach_mb(20), 20);
    assert_eq!(clamp_inline_attach_mb(2048), 2048);
    assert_eq!(clamp_inline_attach_mb(0), 0, "0 = 全走独立文件，读端须保留历史语义");
    assert_eq!(clamp_inline_attach_mb(u64::MAX), 2048, "天文数字钳到 2048");

    let lib = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs"))
        .expect("lib.rs 可读");
    let at = lib
        .find("let read_interval =")
        .expect("调度线程读端存在");
    let end = lib[at..].find("loop {").expect("读端闭包右边界");
    let body = &lib[at..at + end];
    assert!(
        body.contains("clamp_sync_interval_min"),
        "调度线程读端必须调用共享钳制，不能裸 parse（手改 DB 超大值会让定时收件停摆）"
    );

    let mail = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/mail/mod.rs"))
        .expect("mail/mod.rs 可读");
    let at = mail
        .find("fn inline_limit_conn")
        .expect("inline 上限读端存在");
    let end = mail[at..].find("// ---------- 附件两级存储").expect("读端右边界");
    let body = &mail[at..at + end];
    assert!(
        body.contains("clamp_inline_attach_mb"),
        "inline 上限读端必须调用共享钳制，不能裸 parse（超大值会把所有附件塞进 inline BLOB）"
    );

    let settings = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/ui/settings.rs"
    ))
    .expect("settings.rs 可读");
    let at = settings
        .find("let inline = match form")
        .expect("inline 写端存在");
    let end = settings[at..].find("let clean =").expect("写端右边界");
    let body = &settings[at..at + end];
    assert!(
        body.contains("INLINE_ATTACH_MAX_MB"),
        "写端上界必须引用与读端同源的常量，不能各写一个 2048"
    );
    assert!(
        body.contains("INLINE_ATTACH_MIN_MB"),
        "写端须保留下界 1（禁止用户新设 0），读端的 0 兼容不能反向放宽表单"
    );
}

/// 单封收件上限：解析失败/缺省取 50MB，越界钳制到 1..=200MB（0 会让所有邮件成占位）
#[test]
fn max_mail_bytes_clamps_to_reasonable_range() {
    assert_eq!(max_mail_bytes_from("50"), 50 * 1024 * 1024);
    assert_eq!(max_mail_bytes_from(""), 50 * 1024 * 1024, "缺省 50MB");
    assert_eq!(max_mail_bytes_from("abc"), 50 * 1024 * 1024, "非法值兜底");
    assert_eq!(
        max_mail_bytes_from("0"),
        MAX_MAIL_MB_MIN as u64 * 1024 * 1024
    );
    assert_eq!(
        max_mail_bytes_from("9999"),
        MAX_MAIL_MB_MAX as u64 * 1024 * 1024
    );
    assert_eq!(max_mail_bytes_from(" 1 "), 1024 * 1024);
}

/// 已读回写唤醒：装配通道后 notify 立即送达；未装配时为空操作（不 panic）
#[test]
fn notify_seen_delivers_when_channel_installed() {
    let dir = std::env::temp_dir().join(format!("corpmail-state-seen-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let state = AppState::open(&dir);
    // 未装配：静默忽略
    state.notify_seen();
    let (tx, rx) = std::sync::mpsc::channel();
    state.set_seen_channel(tx);
    state.notify_seen();
    assert!(rx.try_recv().is_ok(), "装配后应立即收到唤醒");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 重试前重读游标：写游标后 read_fetch_cursor 应读回（断点续传依据）
#[test]
fn read_fetch_cursor_reads_persisted_values() {
    let dir = temp_dir("read-cursor");
    let state = AppState::open(&dir);
    let mut conn = open(&state.data_dir().join("corpmail.db")).unwrap();
    persist_fetch_cursor(
        &mut conn,
        keys::LAST_UIDVALIDITY,
        keys::LAST_UID,
        42,
        1000,
        false,
    )
    .unwrap();
    let cur = read_fetch_cursor(&conn, keys::LAST_UIDVALIDITY, keys::LAST_UID);
    assert_eq!((cur.uidvalidity, cur.uid), (42, 1000));
    // 未写游标：全 0，不影响增量判断
    let dir2 = temp_dir("read-cursor-empty");
    let state2 = AppState::open(&dir2);
    let conn2 = open(&state2.data_dir().join("corpmail.db")).unwrap();
    let empty = read_fetch_cursor(&conn2, keys::LAST_UIDVALIDITY, keys::LAST_UID);
    assert_eq!((empty.uidvalidity, empty.uid), (0, 0));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

/// 重试退避：15s 起线性增长（给服务器限流/网络抖动留恢复窗口）
#[test]
fn fetch_retry_delay_grows_linearly() {
    assert_eq!(fetch_retry_delay(1), 15);
    assert_eq!(fetch_retry_delay(2), 30);
}

#[test]
fn switch_data_dir_first_run_swaps_in_place_without_restart() {
    // 需求回归：首设向导选非默认目录不得走迁移——空库直切，会话内立即生效。
    let anchor = temp_dir("switch-anchor");
    let state = AppState::open_with_anchor(&anchor, &anchor);
    assert!(state.store_is_empty(), "新库应为空");
    let target = std::env::temp_dir().join(format!("mbx-switch-target-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&target);

    let msg = state
        .switch_data_dir_first_run(target.to_str().unwrap())
        .unwrap();
    assert!(msg.contains("已设置"), "成功信息应说明已设置：{msg}");
    // 会话内切换：路径、库、指针全部就位，无"待重启"状态
    assert_eq!(state.data_dir(), target);
    assert!(target.join("corpmail.db").exists());
    assert!(state.pending_data_dir().is_none());
    assert_eq!(
        load(&anchor).get(keys::DATA_DIR).map(String::as_str),
        Some(target.to_str().unwrap()),
        "锚点 corpmail.toml 指针应指向新目录"
    );
    // 旧默认目录（== 锚点）的启动空库应被清理
    assert!(!anchor.join("corpmail.db").exists());

    // 后续配置写入新库（这正是"直切先于落库"的意义）
    state
        .set_batch(&[
            (keys::ACCOUNT_PREFIX, "demo"),
            (keys::FIRST_FETCH_DAYS, "90"),
        ])
        .unwrap();
    assert!(state.configured());
    assert_eq!(
        state.get_or(keys::FIRST_FETCH_DAYS, &defaults()).as_deref(),
        Some("90")
    );
    // 重启视角：从锚点解析指针 → 新目录，配置完好
    let reopened = AppState::open_with_anchor(&AppState::resolve_start_dir(&anchor), &anchor);
    assert_eq!(reopened.data_dir(), target);
    assert!(reopened.configured());
    assert_eq!(
        reopened
            .get_or(keys::FIRST_FETCH_DAYS, &defaults())
            .as_deref(),
        Some("90")
    );
    let _ = std::fs::remove_dir_all(&target);
    let _ = std::fs::remove_dir_all(&anchor);
}

#[test]
fn switch_data_dir_first_run_refuses_nonempty_store_and_bad_targets() {
    // 安全阀：库里有任何用户痕迹都拒绝直切（宁可走迁移），防误切丢数据
    let anchor = temp_dir("switch-guard");
    let state = AppState::open_with_anchor(&anchor, &anchor);
    save_draft(
        &state,
        &crate::mail::DraftInput {
            id: None,
            from_addr: "demo@chinatelecom.cn".into(),
            from_name: "测试用户".into(),
            to_addrs: "peer@x.cn".into(),
            cc_addrs: String::new(),
            bcc_addrs: String::new(),
            subject: "草稿".into(),
            body_text: "正文".into(),
            in_reply_to: None,
            scheduled_at: 0,
        },
    )
    .unwrap();
    let target = std::env::temp_dir().join(format!("mbx-switch-guard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&target);
    let err = state
        .switch_data_dir_first_run(target.to_str().unwrap())
        .unwrap_err();
    assert!(err.contains("非空"), "非空库应拒绝直切：{err}");
    assert_eq!(state.data_dir(), anchor, "拒绝后路径不得变化");
    assert!(
        !target.join("corpmail.db").exists(),
        "拒绝时不得在新目录建库"
    );
    let _ = std::fs::remove_dir_all(&target);

    // 目标非法：相对路径 / 与当前目录互相嵌套 / 已有库文件。
    // 校验分支须在"空库"上验证——非空安全阀先于路径校验，测不到后面
    let anchor2 = temp_dir("switch-guard2");
    let state = AppState::open_with_anchor(&anchor2, &anchor2);
    assert!(state.switch_data_dir_first_run("relative/dir").is_err());
    let err = state
        .switch_data_dir_first_run(anchor2.join("sub").to_str().unwrap())
        .unwrap_err();
    assert!(
        err.contains("嵌套") || err.contains("位于"),
        "嵌套目录应拒绝：{err}"
    );

    let occupied = temp_dir("switch-occupied");
    open(&occupied.join("corpmail.db")).unwrap();
    let err = state
        .switch_data_dir_first_run(occupied.to_str().unwrap())
        .unwrap_err();
    assert!(err.contains("corpmail.db"), "已有库文件的目标应拒绝：{err}");
    let _ = std::fs::remove_dir_all(&occupied);
    let _ = std::fs::remove_dir_all(&anchor2);
    let _ = std::fs::remove_dir_all(&anchor);
}

#[test]
fn rebind_send_worker_rebuilds_on_new_dir() {
    // 发送 worker 持有旧库连接与旧附件根；直切（swap_store：停旧等退出 →
    // 同锁换库/目录 → 新目录重启）后必须重绑到新目录，否则发送线程会把
    // 待发邮件读旧库、附件读旧目录
    let anchor = temp_dir("rebind-anchor");
    let state = AppState::open_with_anchor(&anchor, &anchor);
    state.start_send_worker(); // 模拟 lib.rs 装配（旧 worker 绑旧目录）
    let target = std::env::temp_dir().join(format!("mbx-rebind-target-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&target);
    state
        .switch_data_dir_first_run(target.to_str().unwrap())
        .unwrap();
    let bound = state
        .send_tx
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some();
    assert!(bound, "直切后发送 worker 应已在新目录重建");
    let _ = std::fs::remove_dir_all(&target);
    let _ = std::fs::remove_dir_all(&anchor);
}

/// 首拉阶段化标志（发件箱优先）：读写口径与"未配置即未完成"语义
#[test]
fn first_pull_done_flags_read_and_mark() {
    let dir = std::env::temp_dir().join(format!("corpmail-st-flags-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let conn = open(&dir.join("corpmail.db")).unwrap();
    // 未配置 → 未完成（false）：阶段化模式在全新库上必然开启
    assert!(!first_pull_done(&conn, crate::mail::MailDest::Sent));
    assert!(!first_pull_done(&conn, crate::mail::MailDest::Inbox));
    // 置位后 → 完成；两箱标志互不影响
    mark_first_pull_done(&conn, crate::mail::MailDest::Sent);
    assert!(first_pull_done(&conn, crate::mail::MailDest::Sent));
    assert!(!first_pull_done(&conn, crate::mail::MailDest::Inbox));
    mark_first_pull_done(&conn, crate::mail::MailDest::Inbox);
    assert!(first_pull_done(&conn, crate::mail::MailDest::Inbox));
    // 范围重拉语义：清零后回到未完成（refetch 路径写 "0"）
    settings::set(&conn, keys::FIRST_PULL_DONE_SENT, "0").unwrap();
    assert!(!first_pull_done(&conn, crate::mail::MailDest::Sent));
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- 发件显示名自动推断（配置留空 → 发件箱 From 补齐） ----------

fn insert_sent_mail(conn: &Connection, from_addr: &str, from_name: &str, at: i64) {
    conn.execute(
        "INSERT INTO emails(direction, folder, status, subject, from_addr, from_name,
                            to_addrs, subject_tokens, body_tokens, attach_cnt, attach_bytes,
                            unread, created_at, sent_at)
         VALUES('out', 'sent', 'sent', 't', ?1, ?2, 'someone@example.com',
                '', '', 0, 0, 0, ?3, ?3)",
        rusqlite::params![from_addr, from_name, at],
    )
    .unwrap();
}

fn configured_state(dir: &Path, display: &str) -> AppState {
    let s = AppState::open(dir);
    s.set_batch(&[
        (keys::ACCOUNT_PREFIX, "demo"),
        (keys::ACCOUNT_DOMAIN, "@chinatelecom.cn"),
        (keys::DISPLAY_NAME, display),
    ])
    .unwrap();
    s
}

fn settings_rows(s: &AppState) -> i64 {
    s.with_conn(|c| {
        c.query_row("SELECT count(*) FROM settings", [], |r| r.get(0))
            .unwrap()
    })
}

#[test]
fn display_name_prefers_latest_sent_name_and_writes_no_marker() {
    let dir = temp_dir("display-infer");
    let s = configured_state(&dir, "");
    s.with_conn(|c| {
        insert_sent_mail(c, "demo@chinatelecom.cn", "张伟", 100);
        insert_sent_mail(c, "demo@chinatelecom.cn", "张伟", 200);
        insert_sent_mail(c, "demo@chinatelecom.cn", "张伟", 300);
        // 改名后发出的邮件时间最新：应取新名，不因旧名出现 3 次被压过
        insert_sent_mail(c, "demo@chinatelecom.cn", "张小伟", 400);
        // 收件箱里"对方显示名"绝不能参与推断
        c.execute(
            "INSERT INTO emails(direction, folder, status, subject, from_addr, from_name,
                                to_addrs, subject_tokens, body_tokens, attach_cnt, attach_bytes,
                                unread, created_at, received_at)
             VALUES('in', 'inbox', 'received', 't', 'other@example.com', '外人',
                    'demo@chinatelecom.cn', '', '', 0, 0, 0, 500, 500)",
            [],
        )
        .unwrap();
    });
    let before = settings_rows(&s);
    assert_eq!(s.display_name(), "张小伟", "用户改名后以时间最新的发件为准");
    // 写回 corpmail.toml（配置唯一持久源），且重复读取稳定
    let cfg = load(&dir);
    assert_eq!(
        cfg.get(keys::DISPLAY_NAME).map(String::as_str),
        Some("张小伟")
    );
    // 自动推断不写标记：标记只属于「用户主动清空」，否则错误结果会被永久固化
    assert_eq!(
        cfg.get(keys::DISPLAY_NAME_AUTO),
        None,
        "自动推断不得写 display_name_auto"
    );
    assert_eq!(s.display_name(), "张小伟");
    // 不得写 settings 表：store_is_empty() 以其行数判定首设空库
    assert_eq!(settings_rows(&s), before, "自动推断不得污染 settings 表");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn display_name_not_overwritten_when_configured() {
    let dir = temp_dir("display-keep");
    let s = configured_state(&dir, "李雷");
    s.with_conn(|c| insert_sent_mail(c, "demo@chinatelecom.cn", "张伟", 100));
    assert_eq!(s.display_name(), "李雷", "用户显式设置的显示名不得被覆盖");
    assert_eq!(
        load(&dir).get(keys::DISPLAY_NAME_AUTO),
        None,
        "未发生推断不应写标记"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn display_name_not_refilled_after_user_clears() {
    let dir = temp_dir("display-clear");
    let s = configured_state(&dir, "");
    s.with_conn(|c| insert_sent_mail(c, "demo@chinatelecom.cn", "张伟", 100));
    assert_eq!(s.display_name(), "张伟", "前置：先自动推断成功");
    // 与设置·账号页 settings_account_save 同口径：清空名字时写入防回填标记
    s.set_batch(&[(keys::DISPLAY_NAME, ""), (keys::DISPLAY_NAME_AUTO, "1")])
        .unwrap();
    assert_eq!(s.display_name(), "", "主动清空后不得被自动回填");
    assert_eq!(
        load(&dir).get(keys::DISPLAY_NAME).map(String::as_str),
        Some("")
    );
    assert_eq!(
        load(&dir).get(keys::DISPLAY_NAME_AUTO).map(String::as_str),
        Some("1")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn display_name_reinfers_after_user_refills_and_clears_marker() {
    // 错误推断不被永久固化：用户重新填写名字会清标记，此后清空名字可重新推断
    let dir = temp_dir("display-reinfer");
    let s = configured_state(&dir, "");
    s.with_conn(|c| insert_sent_mail(c, "demo@chinatelecom.cn", "张伟", 100));
    assert_eq!(s.display_name(), "张伟");
    s.set_batch(&[(keys::DISPLAY_NAME, "李雷"), (keys::DISPLAY_NAME_AUTO, "")])
        .unwrap();
    assert_eq!(
        load(&dir).get(keys::DISPLAY_NAME_AUTO).map(String::as_str),
        Some(""),
        "重新填写名字后应清掉防回填标记"
    );
    s.set_batch(&[(keys::DISPLAY_NAME, "")]).unwrap();
    s.invalidate_display_name_probe();
    // 新到的发件箱邮件带改名后的姓名，重新推断应立即生效
    s.with_conn(|c| insert_sent_mail(c, "demo@chinatelecom.cn", "王芳", 900));
    assert_eq!(s.display_name(), "王芳", "标记清空后应重新取最新姓名");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn display_name_skips_invalid_candidates_and_breaks_ties_by_time() {
    let dir = temp_dir("display-clean");
    let s = configured_state(&dir, "");
    s.with_conn(|c| {
        // 出现次数最多的候选是乱码，须整组跳过而不是直接采纳
        for i in 0..5 {
            insert_sent_mail(c, "demo@chinatelecom.cn", "ä½\u{a0}å¥½", 10 + i);
        }
        // 被塞成邮箱地址 / 带 CR LF 头注入
        insert_sent_mail(c, "demo@chinatelecom.cn", "demo@chinatelecom.cn", 20);
        insert_sent_mail(c, "demo@chinatelecom.cn", "张伟\r\nX-Injected: 1", 30);
        // 两个合法候选各 1 次：并列取时间最新，引号包裹应被清洗
        insert_sent_mail(c, "demo@chinatelecom.cn", "旧名字", 100);
        insert_sent_mail(c, "demo@chinatelecom.cn", "  \"韩梅梅\"  ", 200);
    });
    assert_eq!(s.display_name(), "韩梅梅");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn display_name_prefers_login_account_and_rejects_foreign_senders() {
    let dir = temp_dir("display-alias");
    let s = configured_state(&dir, "");
    s.with_conn(|c| {
        // 别名地址的邮件更多，但登录账号出现过 → 只取登录账号的显示名
        for i in 0..4 {
            insert_sent_mail(c, "alias@chinatelecom.cn", "别名君", 10 + i);
        }
        insert_sent_mail(c, "demo@chinatelecom.cn", "本人", 100);
    });
    assert_eq!(
        s.display_name(),
        "本人",
        "登录账号出现时应优先，不取别名众数"
    );
    let _ = std::fs::remove_dir_all(&dir);

    let dir2 = temp_dir("display-alias-only");
    let s2 = configured_state(&dir2, "");
    s2.with_conn(|c| {
        insert_sent_mail(c, "alias@chinatelecom.cn", "别名君", 100);
        insert_sent_mail(c, "alias@chinatelecom.cn", "别名君", 200);
        insert_sent_mail(c, "other@chinatelecom.cn", "别人的名字", 300);
    });
    assert_eq!(
        s2.display_name(),
        "",
        "登录账号从未出现时不得退到 From 众数（防止换账号前缀后污染）"
    );
    assert_eq!(
        load(&dir2).get(keys::DISPLAY_NAME).map(String::as_str),
        Some(""),
        "拒绝推断时不得写入任何显示名"
    );
    let _ = std::fs::remove_dir_all(&dir2);
}

#[test]
fn display_name_skips_when_unconfigured() {
    let dir = temp_dir("display-unconf");
    let s = AppState::open(&dir);
    s.with_conn(|c| insert_sent_mail(c, "old@chinatelecom.cn", "旧账号", 100));
    assert_eq!(
        s.display_name(),
        "",
        "未配置账号时不得把历史邮件的名字写进新配置"
    );
    assert!(load(&dir).is_empty(), "不得产生任何配置写入");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- R2：迁移冻结（重启前的写入必须显式失败，不能静默落旧库） ----------

/// 迁移成功后：冻结位常驻、二次迁移被拒、收件与定时派发立刻收手
#[test]
fn move_data_dir_freezes_writes_until_restart() {
    let base = temp_dir("mig-freeze");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    state.set_batch(&[(keys::ACCOUNT_PREFIX, "demo")]).unwrap();
    // 一封已到点的定时草稿：冻结后调度器不得把它翻成 queued
    let due = save_draft(
        &state,
        &crate::mail::DraftInput {
            id: None,
            from_addr: "demo@chinatelecom.cn".into(),
            from_name: String::new(),
            to_addrs: "peer@x.cn".into(),
            cc_addrs: String::new(),
            bcc_addrs: String::new(),
            subject: "定时".into(),
            body_text: "正文".into(),
            in_reply_to: None,
            scheduled_at: now_epoch() - 5,
        },
    )
    .unwrap();

    let dest = base.join("moved");
    state
        .move_data_dir(dest.to_str().unwrap())
        .expect("首次迁移应成功");
    assert!(
        state.migration_pending(),
        "迁移成功后冻结位必须保持到进程退出"
    );
    // 二次迁移：直接拒绝（不写新快照、不动指针）
    let err = state.move_data_dir(dest.to_str().unwrap()).unwrap_err();
    assert!(err.contains("已迁移"), "二次迁移应提示重启：{err}");
    // 收件：不启动新轮，状态条给出明确原因
    state.start_fetch();
    let fs = state.fetch_snapshot();
    assert!(!fs.running, "冻结期不得启动收件轮");
    assert!(
        fs.last_error.contains("已迁移"),
        "收件应提示重启：{}",
        fs.last_error
    );
    // 定时派发：到点草稿保持 draft（不写旧库）
    assert_eq!(
        crate::mail::dispatch_due_scheduled(&state),
        0,
        "冻结期不得派发定时邮件"
    );
    let status: String = state
        .with_conn(|c| {
            c.query_row("SELECT status FROM emails WHERE id = ?1", [due], |r| {
                r.get(0)
            })
            .map_err(|e| e.to_string())
        })
        .unwrap();
    assert_eq!(status, "draft", "冻结期不得改写邮件状态");
    let _ = std::fs::remove_dir_all(&base);
}

/// 迁移前必须等在跑的收件轮收尾；超时返回 false（调用方据此放弃并解冻）
#[test]
fn wait_fetch_idle_times_out_while_round_running() {
    let dir = temp_dir("mig-wait");
    let state = AppState::open(&dir);
    let epoch = state.fetch_cas_begin().expect("空闲时应能起轮");
    // 本轮刚开始：看门狗不会判死，wait 只能靠超时退出
    assert!(!state.wait_fetch_idle(std::time::Duration::from_millis(150)));
    state.fetch_end(epoch, 0, "");
    assert!(
        state.wait_fetch_idle(std::time::Duration::from_millis(150)),
        "空闲轮应立即放行迁移"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 侧栏计数（审计 R63）：读库失败时沿用上次成功值，不清零。
/// 旧实现 `row.unwrap_or((0,0,0,0))` 会让角标在瞬时读失败后显示全 0，
/// 用户会以为邮件被清空（此处用改名表模拟读失败）
#[test]
fn folder_counts_keep_last_value_on_read_failure() {
    let dir = temp_dir("counts");
    let state = AppState::open(&dir);
    state
        .with_conn(|conn| {
            conn.execute_batch(
                "INSERT INTO emails(direction, folder, status, from_addr, to_addrs,
                                    subject, subject_tokens, body_tokens, created_at, unread)
                 VALUES ('in','inbox','received','a@x.cn','b@x.cn','一','一','一',10,1),
                        ('in','inbox','received','a@x.cn','b@x.cn','二','二','二',11,0),
                        ('out','sent','sent','b@x.cn','a@x.cn','三','三','三',12,0);",
            )
            .map_err(|e| e.to_string())
        })
        .unwrap();
    let first = state.folder_counts();
    assert_eq!(first["inbox"], 2, "收件箱计数应按 folder 精确统计");
    assert_eq!(first["inbox_unread"], 1);
    assert_eq!(first["sent"], 1);
    assert_eq!(first["draft"], 0);

    // 读失败：沿用上次成功值
    state
        .with_conn(|conn| {
            conn.execute_batch("ALTER TABLE emails RENAME TO emails_gone")
                .map_err(|e| e.to_string())
        })
        .unwrap();
    let after = state.folder_counts();
    assert_eq!(after["inbox"], 2, "读失败不得把角标清零");
    assert_eq!(after["inbox_unread"], 1);
    assert_eq!(after["sent"], 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 采纳既有数据目录（审计 P1-50）：归属标记写不进去必须整体失败。
/// 标记是"下次重装能否判定归属"的唯一依据，吞掉失败等于让用户以为
/// 沿用成功、下次启动却因归属未知被拒绝
#[test]
fn adopt_fails_when_owner_mark_cannot_be_written() {
    let base = temp_dir("adopt-owner");
    let cur = base.join("cur");
    let dest = base.join("dest");
    std::fs::create_dir_all(&cur).unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    // 目标库：已属于本账号（归属判定走 Match 分支），但 settings 更新被触发器挡死
    {
        let d = AppState::open(&dest);
        d.set_batch(&[
            (keys::STORE_OWNER, "demo@chinatelecom.cn"),
            (keys::ACCOUNT_PREFIX, "demo"),
        ])
        .unwrap();
        d.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER block_owner BEFORE UPDATE ON settings
                 BEGIN SELECT RAISE(ABORT, 'readonly'); END;",
            )
            .map_err(|e| e.to_string())
        })
        .unwrap();
    }
    let state = AppState::open(&cur);
    let err = state
        .adopt_data_dir_existing(dest.to_str().unwrap(), "demo@chinatelecom.cn")
        .expect_err("归属标记写不进去必须失败");
    assert!(
        err.contains("归属标记"),
        "错误应指明归属标记写入失败：{err}"
    );
    // 失败后不得改动指针：当前目录仍是 cur
    assert_eq!(state.data_dir(), cur);
    let _ = std::fs::remove_dir_all(&base);
}

/// set_batch 双通道互回滚（审计 R10）：库键写入失败时，已写进 corpmail.toml
/// 的配置键必须一并回滚到旧值——否则 host/端口/账号这类配置静默半生效，
/// 文件显示新值、库与运行行为却是旧的
#[test]
fn set_batch_rolls_back_config_file_when_db_write_fails() {
    let dir = temp_dir("r10");
    let state = AppState::open(&dir);
    // 旧值先落文件
    state.set_batch(&[(keys::SMTP_PORT, "25")]).unwrap();
    assert_eq!(
        crate::conf::load(&dir)
            .unwrap()
            .get(keys::SMTP_PORT)
            .map(String::as_str),
        Some("25")
    );
    // 挡死库键写入（settings 一律 ABORT，模拟库损坏/只读）
    state
        .with_conn(|c| {
            c.execute_batch(
                "CREATE TRIGGER block_set BEFORE INSERT ON settings
                 BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
            )
            .map_err(|e| e.to_string())
        })
        .unwrap();

    let err = state
        .set_batch(&[
            (keys::SMTP_PORT, "587"), // 配置键（文件）
            (keys::PAGE_SIZE, "100"), // 库键（settings，被触发器挡死）
        ])
        .expect_err("库键失败必须整体报错");
    assert!(err.contains("blocked") || err.contains("写入"), "{err}");
    // 文件与内存镜像都不得带上 587
    assert_eq!(
        crate::conf::load(&dir)
            .unwrap()
            .get(keys::SMTP_PORT)
            .map(String::as_str),
        Some("25"),
        "文件必须回滚到旧值"
    );
    assert_eq!(
        state.get(keys::SMTP_PORT).flatten().as_deref(),
        Some("25"),
        "镜像必须回滚到旧值"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// reset_and_fetch（审计 R14）：收件进行中 → Busy 且游标保持原值。
/// 旧 check-then-act 实现在此场景会先清游标再被运行轮写回，重拉意图丢失
#[test]
fn reset_and_fetch_busy_keeps_cursors() {
    let dir = temp_dir("r14-busy");
    let state = AppState::open(&dir);
    state
        .set_batch(&[
            (keys::ACCOUNT_PREFIX, "demo"),
            (keys::ACCOUNT_DOMAIN, "@chinatelecom.cn"),
            (keys::LAST_UID, "123"),
        ])
        .unwrap();
    // 注入运行中（同路由层 C5 测试口径）
    {
        let mut s = state.fetch_state.lock().unwrap_or_else(|e| e.into_inner());
        s.running = true;
    }
    match state.reset_and_fetch(&[(keys::LAST_UID, "0")]) {
        Err(ResetFetchError::Busy) => {}
        other => panic!("收件进行中应返回 Busy：{other:?}"),
    }
    assert_eq!(
        state.get(keys::LAST_UID).flatten().as_deref(),
        Some("123"),
        "Busy 时游标不得被清"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// reset_and_fetch（审计 R14）：空闲 → 清游标 + 起新轮原子完成。
/// 凭据缺失会让派发段立刻收尾成错误状态（fetch_end 复位 running），
/// 这正是「清了游标但没拉到」的兜底语义——下轮手动收取按首拉全量补
#[test]
fn reset_and_fetch_clears_cursors_and_begins_round() {
    let dir = temp_dir("r14-ok");
    let state = AppState::open(&dir);
    state
        .set_batch(&[
            (keys::ACCOUNT_PREFIX, "demo"),
            (keys::ACCOUNT_DOMAIN, "@chinatelecom.cn"),
            (keys::LAST_UID, "123"),
            (keys::LAST_UIDVALIDITY, "9"),
        ])
        .unwrap();
    state
        .reset_and_fetch(&[(keys::LAST_UID, "0"), (keys::LAST_UIDVALIDITY, "0")])
        .expect("空闲时应成功");
    assert_eq!(
        state.get(keys::LAST_UID).flatten().as_deref(),
        Some("0"),
        "游标应已被清"
    );
    let snap = state.fetch_snapshot();
    assert!(snap.epoch >= 1, "应已开过新轮（epoch 递增）");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 切库前静默收件轮（审计 R16）：quiesce_fetch_rounds 作废在跑轮
/// （epoch+1，旧轮迟到的 fetch_end 结算因凭证失配被丢弃），
/// 名额归零后复位 running——否则 UI 停在「收取中」且新轮被 CAS 拒绝
#[test]
fn swap_quiesce_bumps_epoch_to_invalidate_running_round() {
    let dir = temp_dir("r16-quiesce");
    let state = AppState::open(&dir);
    {
        let mut s = state.fetch_state.lock().unwrap_or_else(|e| e.into_inner());
        s.running = true;
        s.epoch = 7;
        s.started_at = now_epoch();
    }
    let before = state.fetch_snapshot();
    state.quiesce_fetch_rounds(); // active_rounds == 0：立即返回
    let after = state.fetch_snapshot();
    assert_eq!(after.epoch, before.epoch + 1, "在跑轮必须被作废");
    assert!(
        !after.running,
        "名额归零后 running 必须复位（不留 300s 卡死）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 采纳库（R17）：归属标记写失败时指针一个字节都不动。
/// 新顺序「标记预写 → 指针提交」下，标记失败发生在指针之前——
/// 在指针目标上断言 DATA_DIR 仍未写入，防顺序回退
#[test]
fn adopt_owner_mark_failure_leaves_pointer_untouched() {
    let base = temp_dir("adopt-ptr");
    let cur = base.join("cur");
    let dest = base.join("dest");
    std::fs::create_dir_all(&cur).unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    // 目标库：已属于本账号（走 UPDATE 分支），但 settings 更新被触发器挡死
    {
        let d = AppState::open(&dest);
        d.set_batch(&[
            (keys::STORE_OWNER, "demo@chinatelecom.cn"),
            (keys::ACCOUNT_PREFIX, "demo"),
        ])
        .unwrap();
        d.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER block_owner BEFORE UPDATE ON settings
                 BEGIN SELECT RAISE(ABORT, 'readonly'); END;",
            )
            .map_err(|e| e.to_string())
        })
        .unwrap();
    }
    let state = AppState::open(&cur);
    let err = state
        .adopt_data_dir_existing(dest.to_str().unwrap(), "demo@chinatelecom.cn")
        .expect_err("归属标记写不进去必须失败");
    assert!(err.contains("归属标记"), "{err}");
    assert_eq!(state.data_dir(), cur);
    // 指针未写入：镜像里没有 DATA_DIR
    assert!(
        state.get(keys::DATA_DIR).flatten().is_none(),
        "标记失败发生在指针提交之前，指针必须未动"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn start_migration_sync_without_executor() {
    // 未注入 executor（单元测试/e2e）→ start_migration 走同步，落盘 + 冻结待重启
    let base = temp_dir("start-sync");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    state.set_batch(&[(keys::ACCOUNT_PREFIX, "demo")]).unwrap();
    let dest = base.join("moved");
    let out = state
        .start_migration(dest.to_str().unwrap())
        .expect("同步迁移应成功");
    assert!(
        matches!(out, MigrateOutcome::Done),
        "无 executor 应同步完成"
    );
    assert!(dest.join("corpmail.db").exists(), "库应已迁走");
    assert!(state.migration_pending(), "同步迁移完成应冻结待重启");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn start_migration_background_when_executor_injected() {
    // 注入 executor（生产）→ start_migration 返回 Background，交给 executor，不在此同步落盘
    let base = temp_dir("start-bg");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    let called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let called2 = std::sync::Arc::clone(&called);
    state.set_migration_executor(std::sync::Arc::new(move |_| {
        called2.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }));
    let dest = base.join("moved");
    let out = state.start_migration(dest.to_str().unwrap()).unwrap();
    assert!(
        matches!(out, MigrateOutcome::Background),
        "注入 executor 应后台启动"
    );
    assert!(
        called.load(std::sync::atomic::Ordering::SeqCst),
        "executor 应被调用"
    );
    assert!(
        !dest.join("corpmail.db").exists(),
        "后台启动不应同步落库（交给 executor 后台线程）"
    );
    // 幂等：后台进行中再次触发被拒
    let err = state
        .start_migration(base.join("moved2").to_str().unwrap())
        .expect_err("进行中应拒绝重复迁移");
    assert!(err.contains("进行中"), "{err}");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn start_migration_rejects_empty_dest() {
    // 空目标（表单留空）在最前置入口即被拒，文案为「未选择目标目录」，
    // 不落到 validate_data_dir 的「请选择绝对路径目录」——无论是否注入 executor
    let base = temp_dir("start-empty");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    let err = state.start_migration("").expect_err("空目标应被拒");
    assert!(err.contains("未选择目标目录"), "{err}");
    assert!(
        !state.migration_in_progress(),
        "空目标被拒不应进入迁移进行中"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn move_data_dir_progress_reports_phases() {
    // 带进度回传的迁移：阶段应含 attach/snapshot/pointer（附件阶段有附件才触发）
    let base = temp_dir("move-prog");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    let phases = Mutex::new(Vec::<String>::new());
    let dest = base.join("moved");
    state
        .move_data_dir_progress(dest.to_str().unwrap(), &|p: &MigrationProgress| {
            phases.lock().unwrap().push(p.phase.to_string());
        })
        .unwrap();
    let phases = phases.into_inner().unwrap();
    for need in ["attach", "snapshot", "pointer"] {
        assert!(
            phases.iter().any(|p| p == need),
            "进度应含 {need} 阶段，实际 {phases:?}"
        );
    }
    assert!(dest.join("corpmail.db").exists(), "库应已迁走");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn start_migration_concurrent_only_one_background() {
    // A4：两个协议回调同时进来，compare_exchange 必须只放行一个。
    // 旧实现 load + store 之间隔着 validate，两个线程可同时通过 → 双 VACUUM。
    let base = temp_dir("mig-concurrent");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = std::sync::Arc::new(AppState::open(&anchor));
    state.set_migration_executor(std::sync::Arc::new(|_dest: &str| Ok(())));
    let dest = base.join("moved");
    let dest_str = dest.to_str().unwrap().to_string();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let results = Mutex::new(Vec::<bool>::new());
    std::thread::scope(|scope| {
        for _ in 0..2 {
            let s = std::sync::Arc::clone(&state);
            let d = dest_str.clone();
            let b = std::sync::Arc::clone(&barrier);
            let r = &results;
            scope.spawn(move || {
                b.wait();
                let out = s.start_migration(&d);
                r.lock()
                    .unwrap()
                    .push(matches!(out, Ok(MigrateOutcome::Background)));
            });
        }
    });
    let ok_count = results
        .into_inner()
        .unwrap()
        .iter()
        .filter(|started| **started)
        .count();
    assert_eq!(ok_count, 1, "并发只允许一个后台迁移启动");
    assert!(state.migration_in_progress());
    state.mark_migration_finished();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn start_migration_background_freezes_before_return() {
    // A6：返回 Background 时冻结位必须已在协议线程置好，
    // 不能等后台线程调度到 migrate_impl——那段窗口内的写会落旧库且赶不上快照
    let base = temp_dir("mig-freeze-early");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    state.set_migration_executor(std::sync::Arc::new(|_dest: &str| Ok(())));
    let dest = base.join("moved");
    let out = state.start_migration(dest.to_str().unwrap()).unwrap();
    assert!(matches!(out, MigrateOutcome::Background));
    assert!(state.migration_pending(), "返回时冻结位必须已置");
    assert!(state.migration_in_progress());
    state.mark_migration_finished();
    state
        .migration_pending
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn snapshot_db_copies_live_wal_database_from_readonly_conn() {
    // R13：快照改走独立只读连接（不再经 with_conn 持全局 store 锁）。
    // 这里验证只读连接在 WAL 库上确实能产出可用副本——否则迁移主链路直接断
    let dir = temp_dir("snapshot-ro");
    let state = AppState::open(&dir);
    // 用一个「非配置键」：配置键落 corpmail.toml 不进库（那样测不到 WAL 内容）
    state.set_batch(&[("snapshot_probe", "1")]).unwrap();
    let db = dir.join("corpmail.db");
    let copy = dir.join("copy.db");
    snapshot_db(&db, &copy).expect("只读连接快照应成功");

    let conn = Connection::open(&copy).expect("副本可打开");
    let tables: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(tables > 0, "副本必须含 schema，否则重启后是空库");
    // 关键：必须读到仍在 -wal 里、尚未 checkpoint 的已提交数据。
    // 若只读连接没有认到 -shm/-wal，会静默产出「旧快照」——那等于迁移丢信
    let got = settings::get(&conn, "snapshot_probe").unwrap();
    assert_eq!(
        got.as_deref(),
        Some("1"),
        "副本必须含最后一个已提交快照（含 WAL 中的未 checkpoint 内容）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn snapshot_db_fails_loudly_on_missing_database() {
    // 只读连接不能「顺手建库」：源库不存在必须报错，而不是产出空副本
    let dir = temp_dir("snapshot-missing");
    let missing = dir.join("nope.db");
    let copy = dir.join("out.db");
    let err = snapshot_db(&missing, &copy).expect_err("源库不存在必须失败");
    assert!(err.contains("数据库快照失败"), "错误必须可辨识：{err}");
    assert!(!copy.exists(), "失败不得留下副本文件");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn freeze_guard_committed_flag_survives_reverse_drop_order() {
    // R15：「成功终态必冻结」原先只在「先失败 → 后成功」顺序成立。
    // 反向顺序（先到者 owns 且后 drop，后到者已 keep）会把已提交的冻结位清掉。
    // 生产被 CAS 串行化，理论上不可达，但让不变量与顺序无关更可靠
    let base = temp_dir("mig-freeze-reverse");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    let first = FreezeGuard::new(&state);
    let mut second = FreezeGuard::new(&state);
    assert!(!second.owns, "后来者不拥有冻结位");
    second.keep(); // 后到者成功提交
    drop(first); // 反向顺序：先到者此时才 Drop
    assert!(
        state.migration_pending(),
        "已提交的冻结位不得被先到者的 Drop 复位"
    );
    drop(second);
    assert!(state.migration_pending(), "keep 的 guard drop 后仍应冻结");
    state
        .migration_pending
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn startup_cleans_orphan_migration_leftover() {
    // R16：迁移中途被强杀 → 目标目录留下 marker + 半成品。旧实现只有「再选
    // 同一目录迁移」才自愈；用户放弃那次迁移时副本会永久占盘。启动时按记录清扫
    let base = temp_dir("mig-orphan");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    drop(AppState::open(&anchor)); // 正常启动过一次

    let orphan = base.join("orphan");
    std::fs::create_dir_all(orphan.join("attachments")).unwrap();
    std::fs::write(orphan.join(MIGRATION_MARKER), b"incomplete").unwrap();
    std::fs::write(orphan.join("corpmail.db"), b"half-written").unwrap();
    std::fs::write(orphan.join("attachments").join("a.eml"), b"x").unwrap();
    std::fs::write(
        anchor.join(MIGRATION_TARGET_FILE),
        orphan.to_string_lossy().as_bytes(),
    )
    .unwrap();

    let _state = AppState::open(&anchor);
    assert!(
        !orphan.join("corpmail.db").exists(),
        "半成品快照库必须被清扫"
    );
    assert!(
        !orphan.join("attachments").exists(),
        "半成品附件副本必须被清扫"
    );
    assert!(!orphan.join(MIGRATION_MARKER).exists(), "中断标记必须清除");
    assert!(
        !anchor.join(MIGRATION_TARGET_FILE).exists(),
        "目标记录只用一次，必须删除"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn startup_never_cleans_the_active_data_dir() {
    // R16 的安全阀：记录里的目标就是当前数据目录（迁移成功后的正常形态）时，
    // 即使目录里有残留 marker（成功后删 marker 失败），也绝不能删正在用的库
    let base = temp_dir("mig-orphan-active");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    {
        let _state = AppState::open(&anchor);
        std::fs::write(anchor.join(MIGRATION_MARKER), b"incomplete").unwrap();
        std::fs::write(
            anchor.join(MIGRATION_TARGET_FILE),
            anchor.to_string_lossy().as_bytes(),
        )
        .unwrap();
    }
    let _state = AppState::open(&anchor);
    assert!(
        anchor.join("corpmail.db").exists(),
        "活动数据目录的库不得被当残副本删除"
    );
    // C1：光断言「库还在」是无鉴别力的假通过——same 分支旧实现直接 return，
    // marker 会永久残留，日后该目录再次被选为迁移目标时 recover 会删库 + 附件
    assert!(
        !anchor.join(MIGRATION_MARKER).exists(),
        "活动目录残留的中断标记必须在启动时清掉"
    );
    assert!(
        anchor.join(MIGRATION_DONE_MARKER).exists(),
        "必须补写终态哨兵，标记删除失败时也能挡住误删"
    );
    assert!(
        !anchor.join(MIGRATION_TARGET_FILE).exists(),
        "目标记录只用一次"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn active_dir_with_stale_marker_survives_being_reused_as_migration_target() {
    // C1 行为验收：pointer 已写 / done 未写的强杀窗口 → 重启 → 用户把该目录
    // 再次选为迁移目标。旧实现在 validate_data_dir 里先 recover 再判空，会把
    // 已承载全部邮件的库与整个 attachments/ 删掉后还报「迁移成功」。
    let base = temp_dir("mig-orphan-active-reuse");
    let anchor = base.join("active");
    std::fs::create_dir_all(&anchor).unwrap();
    let other = base.join("other");
    std::fs::create_dir_all(&other).unwrap();
    {
        let _state = AppState::open(&anchor);
        std::fs::create_dir_all(anchor.join("attachments")).unwrap();
        std::fs::write(anchor.join("attachments").join("mail.eml"), b"real mail").unwrap();
        std::fs::write(anchor.join(MIGRATION_MARKER), b"incomplete").unwrap();
        std::fs::write(
            anchor.join(MIGRATION_TARGET_FILE),
            anchor.to_string_lossy().as_bytes(),
        )
        .unwrap();
    }
    let _state = AppState::open(&anchor);
    // 「先迁到别处，再迁回该目录」：validate 会因目标非空而拒绝，但绝不能删数据
    let res = validate_data_dir(&other, anchor.to_str().unwrap());
    assert!(res.is_err(), "非空目录本就应被拒绝作为迁移目标");
    assert!(
        anchor.join("corpmail.db").exists(),
        "有效库不得被当成上次中断的半成品删除"
    );
    assert!(
        anchor.join("attachments").join("mail.eml").exists(),
        "有效附件不得被当成上次中断的半成品删除"
    );
    assert!(
        !anchor.join(MIGRATION_MARKER).exists(),
        "复用后也不该留下中断标记"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn startup_ignores_foreign_directory_without_marker() {
    // R16：记录指向的目录若没有中断标记，说明不是我们的半成品——一个字节都不碰
    let base = temp_dir("mig-orphan-foreign");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    drop(AppState::open(&anchor));
    let foreign = base.join("user-files");
    std::fs::create_dir_all(&foreign).unwrap();
    std::fs::write(foreign.join("corpmail.db"), b"not-ours").unwrap();
    std::fs::write(
        anchor.join(MIGRATION_TARGET_FILE),
        foreign.to_string_lossy().as_bytes(),
    )
    .unwrap();

    let _state = AppState::open(&anchor);
    assert!(
        foreign.join("corpmail.db").exists(),
        "无中断标记的目录不得被清理"
    );
    assert!(
        !anchor.join(MIGRATION_TARGET_FILE).exists(),
        "记录仍然只用一次"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn protocol_thread_defers_io_validation_to_background() {
    // C9：协议回调线程不得碰 FS。目标目录已有 corpmail.db 属 IO 校验，
    // 旧实现会在协议线程直接返回 Err「目标目录已存在 corpmail.db」；
    // 新实现只做纯内存预检，返回 Background，把拒绝交给后台事件链。
    let base = temp_dir("mig-precheck");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    let dest = base.join("occupied");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("corpmail.db"), b"existing").unwrap();
    state.set_migration_executor(std::sync::Arc::new(|_dest: &str| Ok(())));
    let out = state.start_migration(dest.to_str().unwrap()).unwrap();
    assert!(
        matches!(out, MigrateOutcome::Background),
        "目录占用检查必须留给后台线程，协议线程只做纯内存预检"
    );
    // 纯内存预检仍要挡住明显坏输入，且不得创建任何目录
    assert!(precheck_data_dir(&state.data_dir(), "relative/path").is_err());
    let nested = state.data_dir().join("nested");
    assert!(precheck_data_dir(&state.data_dir(), nested.to_str().unwrap()).is_err());
    assert!(!nested.exists(), "预检不得碰文件系统");
    state.mark_migration_finished();
    state
        .migration_pending
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn fetch_round_freeze_message_follows_migration_phase() {
    // C10：R9 改了 start_fetch / dispatch_fetch_round / 路由 409，但 fetch_round
    // 的 attempt 边界是另一条独立写 fetch_state.last_error 的路径。后台迁移
    // 发起时若有首拉轮在跑，每次都会命中——旧实现恒写「已迁移，请重启」。
    use std::sync::atomic::{AtomicBool, Ordering};
    let running = AtomicBool::new(true);
    assert_eq!(
        fetch_round_freeze_msg(&running),
        MIGRATION_RUNNING_FETCH_MSG,
        "进行中不得催用户重启"
    );
    running.store(false, Ordering::SeqCst);
    assert_eq!(
        fetch_round_freeze_msg(&running),
        MIGRATION_PENDING_MSG,
        "冻结且不在进行中才是待重启"
    );
    // 钉住调用点：别让 fetch_round 又退回固定常量
    let src = include_str!("../state.rs");
    let body = &src[src.find("for attempt in 1..=FETCH_ATTEMPTS").unwrap()..];
    let body = &body[..body.find("let (cur_sent, cur_inbox)").unwrap()];
    assert!(
        body.contains("fetch_round_freeze_msg("),
        "attempt 边界必须按阶段取文案"
    );
    assert!(
        !body.contains("MIGRATION_PENDING_MSG.to_string()"),
        "不得再写死待重启文案"
    );
}

#[test]
fn migration_phase_separates_running_from_pending_restart() {
    // R9：A6 在协议线程提前置 migration_pending，于是「进行中」也表现为
    // pending=true。下游只读 pending 会把迁移跑着说成「已迁移，请重启」。
    let base = temp_dir("mig-phase");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    assert_eq!(state.migration_phase(), MigrationPhase::Idle);

    state.set_migration_executor(std::sync::Arc::new(|_dest: &str| Ok(())));
    let dest = base.join("moved");
    assert!(matches!(
        state.start_migration(dest.to_str().unwrap()).unwrap(),
        MigrateOutcome::Background
    ));
    assert_eq!(
        state.migration_phase(),
        MigrationPhase::Running,
        "两位同真时必须判进行中（in_progress 优先）"
    );
    // 收件状态条：进行中说「暂不收取」，不能催重启
    state.start_fetch();
    assert_eq!(
        state.fetch_snapshot().last_error,
        MIGRATION_RUNNING_FETCH_MSG
    );

    // 后台线程收尾（成功路径只清进行中、冻结保留到重启）→ 待重启
    state.mark_migration_finished();
    assert_eq!(state.migration_phase(), MigrationPhase::PendingRestart);
    state.start_fetch();
    assert_eq!(state.fetch_snapshot().last_error, MIGRATION_PENDING_MSG);

    // 失败路径（FreezeGuard 已解冻）的等价终态：完全空闲
    state
        .migration_pending
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(state.migration_phase(), MigrationPhase::Idle);
    assert_eq!(state.migration_block_msg(), MIGRATION_PENDING_MSG);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn migration_guards_reset_flags_on_panic() {
    // A5：后台线程在进度回调里 panic，两个 RAII guard 都必须复位，
    // 否则应用永久只读 + 迁移永久提示「进行中」
    let base = temp_dir("mig-panic");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    state
        .migration_in_progress
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let dest = base.join("moved");
    let seen = std::sync::atomic::AtomicUsize::new(0);
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = state.migration_guard();
        state
            .move_data_dir_progress(dest.to_str().unwrap(), &|_p| {
                if seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 1 {
                    panic!("progress callback boom");
                }
            })
            .map(|_| ())
    }));
    assert!(out.is_err(), "回调 panic 应沿栈展开");
    assert!(
        !state.migration_in_progress(),
        "MigrationGuard 必须复位进行中标志"
    );
    assert!(!state.migration_pending(), "FreezeGuard 必须解冻");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn background_executor_completes_full_migration_with_early_freeze() {
    // A3/A6：模拟生产后台线程（注入 executor + 提前冻结）跑完整落盘链，
    // 验证 migrate_impl 认得「本次自己置的冻结位」、事件序列完整、guard 复位。
    // lib.rs 的 Tauri emit/exit 本身需运行时，由 ui_migration.rs 静态断言钉住。
    let base = temp_dir("mig-bg-full");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = std::sync::Arc::new(AppState::open(&anchor));
    let events = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
    let worker = std::sync::Arc::clone(&state);
    let sink = std::sync::Arc::clone(&events);
    state.set_migration_executor(std::sync::Arc::new(move |dest: &str| {
        let _guard = worker.migration_guard();
        let result = worker.move_data_dir_progress(dest, &|p: &MigrationProgress| {
            sink.lock().unwrap().push(p.phase.to_string());
        });
        let mut ev = sink.lock().unwrap();
        match result {
            Ok(_) => ev.push("done".into()),
            Err(e) => ev.push(format!("error:{e}")),
        }
        Ok(())
    }));
    let dest = base.join("moved");
    let out = state.start_migration(dest.to_str().unwrap()).unwrap();
    assert!(matches!(out, MigrateOutcome::Background));
    {
        let ev = events.lock().unwrap();
        for need in ["attach", "snapshot", "pointer"] {
            assert!(ev.iter().any(|p| p == need), "进度缺 {need}：{ev:?}");
        }
        assert_eq!(ev.last().map(String::as_str), Some("done"));
    }
    assert!(dest.join("corpmail.db").exists(), "后台链必须真的落盘");
    assert!(!state.migration_in_progress(), "guard 必须复位进行中标志");
    assert!(state.migration_pending(), "迁移成功后冻结应保持到重启");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn migration_progress_is_throttled_for_many_attachments() {
    // A7：300 个附件不能打出 300 次进度事件；末值必须补齐
    let base = temp_dir("mig-throttle");
    let anchor = base.join("anchor");
    let att = anchor.join("attachments/2026-01/1");
    std::fs::create_dir_all(&att).unwrap();
    for i in 0..300 {
        std::fs::write(att.join(format!("f{i}")), b"x").unwrap();
    }
    let state = AppState::open(&anchor);
    let events = Mutex::new(Vec::<(String, usize, Option<usize>)>::new());
    let dest = base.join("moved");
    state
        .move_data_dir_progress(dest.to_str().unwrap(), &|p: &MigrationProgress| {
            events
                .lock()
                .unwrap()
                .push((p.phase.to_string(), p.files_done, p.files_total));
        })
        .unwrap();
    let events = events.into_inner().unwrap();
    let att_events: Vec<_> = events
        .iter()
        .filter(|(phase, _, _)| phase == "attachments")
        .collect();
    assert!(
        att_events.len() <= 20,
        "进度事件应节流，实际 {} 条",
        att_events.len()
    );
    assert_eq!(
        att_events.last().map(|(_, done, _)| *done),
        Some(300),
        "末次事件必须补齐终值"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn incomplete_migration_leftovers_are_recovered_but_foreign_db_is_rejected() {
    // A8：带本应用标记 → 自动清理后重试成功；无标记的用户库 → 仍然拒绝
    let base = temp_dir("mig-leftover");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);

    let occupied = base.join("occupied");
    std::fs::create_dir_all(&occupied).unwrap();
    std::fs::write(occupied.join("corpmail.db"), b"not ours").unwrap();
    let err = state
        .move_data_dir(occupied.to_str().unwrap())
        .expect_err("无标记的既有库必须拒绝");
    assert!(err.contains("corpmail.db"), "{err}");

    let dest = base.join("moved");
    std::fs::create_dir_all(dest.join("attachments")).unwrap();
    std::fs::write(dest.join("corpmail.db"), b"stale snapshot").unwrap();
    std::fs::write(dest.join("attachments/stale"), b"x").unwrap();
    std::fs::write(dest.join(MIGRATION_MARKER), b"incomplete").unwrap();
    let msg = state.move_data_dir(dest.to_str().unwrap()).unwrap();
    assert!(msg.contains("新目录"), "{msg}");
    assert!(dest.join("corpmail.db").exists());
    assert!(!dest.join(MIGRATION_MARKER).exists(), "成功后标记必须删除");
    assert!(
        dest.join(MIGRATION_DONE_MARKER).exists(),
        "成功后必须写入终态哨兵（R3）"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn migration_done_marker_prevents_recovery_from_deleting_migrated_data() {
    // R3：成功迁移后 marker 删除失败（残留 incomplete + 新写 done）的目录，
    // 再次成为迁移目标时 recover 只清标记、绝不删库/附件；
    // 数据保留后由「目标已存在 corpmail.db」明确拒绝
    let base = temp_dir("mig-done-guard");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);

    let dest = base.join("moved");
    std::fs::create_dir_all(dest.join("attachments/2026-01/1")).unwrap();
    std::fs::write(dest.join("corpmail.db"), b"valid migrated db").unwrap();
    std::fs::write(dest.join("attachments/2026-01/1/a.bin"), b"valid data").unwrap();
    // 成功路径的产物：done 哨兵在场，incomplete marker 因删除失败残留
    std::fs::write(
        dest.join(MIGRATION_DONE_MARKER),
        dest.to_string_lossy().as_bytes(),
    )
    .unwrap();
    std::fs::write(dest.join(MIGRATION_MARKER), b"incomplete").unwrap();

    let err = state
        .move_data_dir(dest.to_str().unwrap())
        .expect_err("已含有效库的目标必须拒绝");
    assert!(err.contains("corpmail.db"), "{err}");
    // 数据必须原样保留（不可逆误删是 R3 的核心风险）
    assert_eq!(
        std::fs::read(dest.join("corpmail.db")).unwrap(),
        b"valid migrated db"
    );
    assert_eq!(
        std::fs::read(dest.join("attachments/2026-01/1/a.bin")).unwrap(),
        b"valid data"
    );
    // 两个标记都应被清掉
    assert!(!dest.join(MIGRATION_MARKER).exists());
    assert!(!dest.join(MIGRATION_DONE_MARKER).exists());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
#[cfg(unix)]
fn vacuum_failure_rolls_back_marker_and_snapshot() {
    // R4/R42：目标目录内预置悬空软链 corpmail.db → <外部可写路径>。旧实现
    // exists() 跟随链为 false 放行校验，VACUUM INTO 跟随软链把完整数据库写到
    // 外部，回滚只 unlink 链本身、外部副本永久残留。R42 改为 symlink_metadata
    // 判占用，任何同名目录项（含悬空链）都在入口拒绝。
    let base = temp_dir("mig-vacuum-fail");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);

    let dest = base.join("moved");
    std::fs::create_dir_all(&dest).unwrap();
    let outside = base.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let target = outside.join("corpmail.db");
    std::os::unix::fs::symlink(&target, dest.join("corpmail.db")).unwrap();

    let err = state
        .move_data_dir(dest.to_str().unwrap())
        .expect_err("悬空软链必须在校验阶段被拒绝");
    assert!(err.contains("corpmail.db"), "{err}");
    // 外部链目标从未被创建（VACUUM 没有跟随软链写出去）
    assert!(
        !target.exists(),
        "外部路径不得被 VACUUM 写入——软链穿透必须堵死"
    );
    // 入口拒绝时 marker 尚未写入
    assert!(
        !dest.join(MIGRATION_MARKER).exists(),
        "软链拒绝后不得残留 incomplete 标记"
    );
    assert!(!dest.join(MIGRATION_DONE_MARKER).exists());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn storage_stats_cache_covers_attachment_dir_scan() {
    // A9：TTL 内命中缓存（附件目录不再重复递归）；失效后重新统计
    let base = temp_dir("mig-stats-cache");
    let anchor = base.join("anchor");
    let att = anchor.join("attachments");
    std::fs::create_dir_all(&att).unwrap();
    std::fs::write(att.join("a"), b"12345").unwrap();
    let state = AppState::open(&anchor);
    let (_, _, first) = state.storage_stats();
    assert_eq!(first, (5, 1));
    std::fs::write(att.join("b"), b"1234567").unwrap();
    let (_, _, cached) = state.storage_stats();
    assert_eq!(cached, first, "TTL 内必须命中缓存");
    state.invalidate_stats_cache();
    let (_, _, fresh) = state.storage_stats();
    assert_eq!(fresh, (12, 2), "失效后应重新扫描");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn storage_stats_cache_is_keyed_by_data_dir() {
    // A12：切库后 TTL 内的旧目录统计不能继续显示。直接改 Store.data_dir
    // 模拟 swap_store 之后的目录变化（db 连接不动，只验缓存键）
    let base = temp_dir("mig-cache-key");
    let anchor = base.join("anchor");
    let att = anchor.join("attachments");
    std::fs::create_dir_all(&att).unwrap();
    std::fs::write(att.join("a"), b"12345").unwrap();
    let state = AppState::open(&anchor);
    let (_, _, first) = state.storage_stats();
    assert_eq!(first, (5, 1));
    let other = base.join("other");
    std::fs::create_dir_all(&other).unwrap();
    state
        .store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .data_dir = other;
    let (_, _, after_swap) = state.storage_stats();
    assert_eq!(after_swap, (0, 0), "换目录后必须重算，不能沿用旧缓存");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn migration_skips_symlinked_attachment_files() {
    // A13：符号链接不得被 std::fs::copy 解引用带进新目录；
    // 且 total 与 copied 口径一致，进度终值必须补齐到 100%
    let base = temp_dir("mig-symlink");
    let anchor = base.join("anchor");
    let dir = anchor.join("attachments/2026-01/1");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("real.bin"), b"real").unwrap();
    let secret = base.join("secret.bin");
    std::fs::write(&secret, b"SECRET-OUTSIDE").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, dir.join("link.bin")).unwrap();
    let state = AppState::open(&anchor);
    let events = Mutex::new(Vec::<(usize, Option<usize>)>::new());
    let dest = base.join("moved");
    state
        .move_data_dir_progress(dest.to_str().unwrap(), &|p: &MigrationProgress| {
            if p.phase == "attachments" {
                events.lock().unwrap().push((p.files_done, p.files_total));
            }
        })
        .unwrap();
    let copied_real = dest.join("attachments/2026-01/1/real.bin");
    assert_eq!(std::fs::read(&copied_real).unwrap(), b"real");
    assert!(
        !dest.join("attachments/2026-01/1/link.bin").exists(),
        "符号链接不得被复制为实体文件"
    );
    #[cfg(unix)]
    {
        let ev = events.lock().unwrap();
        assert_eq!(
            ev.last().copied(),
            Some((1, Some(1))),
            "终值必须补齐：{ev:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn migration_rejects_attachment_tree_beyond_depth_limit() {
    // A13：深层/成环目录不得无限递归；失败必须回滚目标目录产物
    let base = temp_dir("mig-deep");
    let anchor = base.join("anchor");
    let mut deep = anchor.join("attachments");
    for i in 0..20 {
        deep = deep.join(format!("d{i}"));
    }
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("payload"), b"x").unwrap();
    let state = AppState::open(&anchor);
    let dest = base.join("moved");
    let err = state
        .move_data_dir(dest.to_str().unwrap())
        .expect_err("超过深度上限必须拒绝");
    assert!(err.contains("层级"), "{err}");
    assert!(!dest.join("corpmail.db").exists(), "失败后快照库必须回滚");
    assert!(
        !dest.join(MIGRATION_MARKER).exists(),
        "回滚干净后迁移标记必须删除"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn freeze_guard_does_not_thaw_another_running_migration() {
    // R7（复查审计）：两个同步迁移并发时，后来者失败不得清掉先到者的冻结位
    // （旧实现两个 guard 各自 Drop 无条件 store(false)，任一失败就解冻另一个）
    let base = temp_dir("mig-freeze-ownership");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    {
        let _first = FreezeGuard::new(&state);
        assert!(state.migration_pending(), "首个 guard 构造即冻结");
        {
            let second = FreezeGuard::new(&state);
            assert!(!second.owns, "后来者不拥有冻结位");
            drop(second); // 模拟后来者失败
        }
        assert!(
            state.migration_pending(),
            "后来者失败不得解冻先到者正在进行的迁移"
        );
    }
    assert!(!state.migration_pending(), "拥有者 drop 必须解冻");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn freeze_guard_keep_restores_freeze_after_earlier_failure() {
    // 并发：先到者失败解冻后，后到者成功 keep 必须把冻结补回——
    // 成功终态必须是「冻结到重启」，否则会继续写旧库
    let base = temp_dir("mig-freeze-keep");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    let first = FreezeGuard::new(&state);
    let mut second = FreezeGuard::new(&state);
    assert!(!second.owns);
    drop(first); // 先到者失败 → 解冻
    assert!(!state.migration_pending());
    second.keep(); // 后到者成功
    drop(second);
    assert!(
        state.migration_pending(),
        "成功者 keep 必须把冻结位补回（终态冻结）"
    );
    state
        .migration_pending
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn freeze_guard_owns_early_freeze_of_background_migration() {
    // A6 场景：协议线程提前置 pending + in_progress=true，后台线程的 guard
    // 必须认领这次冻结——否则失败路径不敢解冻，应用永久只读
    let base = temp_dir("mig-freeze-early-own");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = AppState::open(&anchor);
    state
        .migration_in_progress
        .store(true, std::sync::atomic::Ordering::SeqCst);
    state
        .migration_pending
        .store(true, std::sync::atomic::Ordering::SeqCst);
    {
        let guard = FreezeGuard::new(&state);
        assert!(guard.owns, "A6 提前冻结必须归本次后台迁移所有");
        assert!(state.migration_pending());
    }
    assert!(!state.migration_pending(), "后台迁移失败必须解冻");
    state.mark_migration_finished();
    let _ = std::fs::remove_dir_all(&base);
}

/// 复查 N2：done + incomplete 同时在场时，若 marker 删除失败而 done 删除成功，
/// 旧实现抹掉「曾成功」证据，安全态 {db, done, marker} 沦为 {db, marker}，
/// 下次 recover 把完整库当半成品删除。修法：marker 先删，只有成功才动 done。
/// 用「marker 做成目录」让 remove_file 稳定失败（跨平台，不靠权限/占用）。
#[test]
fn recover_keeps_done_when_marker_delete_fails() {
    let base = temp_dir("n2-recover-atomic");
    let dest = base.join("moved");
    std::fs::create_dir_all(dest.join("attachments/2026-01/1")).unwrap();
    std::fs::write(dest.join("corpmail.db"), b"valid migrated db").unwrap();
    std::fs::write(dest.join("attachments/2026-01/1/a.bin"), b"valid data").unwrap();
    std::fs::write(dest.join(MIGRATION_DONE_MARKER), b"done").unwrap();
    // marker 做成目录：exists() 为 true，但 remove_file 返回 IsADirectory（模拟删不掉）
    std::fs::create_dir_all(dest.join(MIGRATION_MARKER)).unwrap();

    let err = recover_incomplete_migration(&dest).expect_err("marker 删失败必须上报");
    assert!(err.contains("迁移标记"), "{err}");
    // 核心：done 哨兵必须保留——证据不能被单独抹掉
    assert!(
        dest.join(MIGRATION_DONE_MARKER).exists(),
        "marker 删失败时 done 必须保留（否则下次 recover 会删库）"
    );
    // 数据原样
    assert_eq!(std::fs::read(dest.join("corpmail.db")).unwrap(), b"valid migrated db");
    assert!(dest.join("attachments/2026-01/1/a.bin").exists());
    // 再次 recover（模拟下一轮）：只要 marker 仍在且 done 在，仍绝不删数据
    let err2 = recover_incomplete_migration(&dest);
    assert!(err2.is_err());
    assert_eq!(std::fs::read(dest.join("corpmail.db")).unwrap(), b"valid migrated db");
    let _ = std::fs::remove_dir_all(&base);
}

/// 复查 N2：正常路径回归——两个标记都是普通文件时，done 在场只清标记、
/// 数据保留，且两标记都被清掉（与既有 2279 用例同口径，确认原子化未破坏正常流程）
#[test]
fn recover_done_normal_path_still_cleans_both_markers_and_keeps_data() {
    let base = temp_dir("n2-recover-normal");
    let dest = base.join("moved");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("corpmail.db"), b"db").unwrap();
    std::fs::write(dest.join(MIGRATION_DONE_MARKER), b"done").unwrap();
    std::fs::write(dest.join(MIGRATION_MARKER), b"incomplete").unwrap();

    recover_incomplete_migration(&dest).unwrap();
    assert_eq!(std::fs::read(dest.join("corpmail.db")).unwrap(), b"db");
    assert!(!dest.join(MIGRATION_DONE_MARKER).exists());
    assert!(!dest.join(MIGRATION_MARKER).exists());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn p44_wait_while_frozen_resumes_after_thaw_and_send_worker_uses_it() {
    // 复查四 P2-1：冻结期取出的 channel id 不能 continue 丢掉，必须等待解冻
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let toggle = flag.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(80));
        toggle.store(false, std::sync::atomic::Ordering::SeqCst);
    });
    wait_while_frozen(&flag, || false);
    assert!(!flag.load(std::sync::atomic::Ordering::SeqCst), "解冻后应返回");

    // 复查五 P1-3：成功迁移的冻结是永久态（flag 恒 true），退出位一置必须立刻返回
    let stuck = std::sync::atomic::AtomicBool::new(true);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_flag = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(60));
        stop_flag.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let t0 = std::time::Instant::now();
    let resumed = wait_while_frozen(&stuck, || stop.load(std::sync::atomic::Ordering::SeqCst));
    assert!(!resumed, "退出判据置位时必须中止等待");
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(2),
        "永久冻结 + 退出不得挂满 stop 超时"
    );
    assert!(stuck.load(std::sync::atomic::Ordering::SeqCst), "中止不应改动冻结位");

    // R33 P1：冻结等待逻辑抽进 acquire_send_slot；worker 必须调用它，
    // 且它必须把退出判据传给 wait_while_frozen（否则成功迁移后永久 sleep）。
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/state.rs"
    ))
    .expect("state.rs 必须可读");
    let start = src.find("std::thread::spawn(move || {\n            for id in rx").unwrap();
    let body = &src[start..];
    let body = &body[..body.find("\n        })").unwrap_or(body.len())];
    assert!(
        body.contains("acquire_send_slot(migration_flag.as_ref(), &send_inflight)"),
        "send worker 必须经 acquire_send_slot 登记在途投递并二次查冻结"
    );
    let helper = src
        .split("fn acquire_send_slot(")
        .nth(1)
        .expect("acquire_send_slot 必须存在")
        .split("/// 退出判据由调用方注入")
        .next()
        .expect("helper 函数体必须闭合");
    assert!(
        helper.contains("acquire_send_slot_with(flag, counter, crate::shutdown_requested)"),
        "生产入口必须把全局退出判据注入 helper（R35）"
    );
    let inner = src
        .split("fn acquire_send_slot_with<")
        .nth(1)
        .expect("acquire_send_slot_with 必须存在")
        .split("/// 迁移冻结位的 RAII 复位")
        .next()
        .expect("helper 函数体必须闭合");
    assert!(
        inner.contains("wait_while_frozen(flag, &shutdown)"),
        "冻结等待必须同时传入退出判据，避免成功迁移后永久 sleep"
    );
    assert!(
        inner.contains("if shutdown()"),
        "未冻结路径也必须检查退出位，否则退出中仍会发起 SMTP 投递"
    );
    assert!(
        inner.contains("&& !shutdown()"),
        "置位计数后必须二次确认退出位，覆盖竞态"
    );
}

#[test]
fn p62_secrets_degraded_never_holds_store_lock_into_keychain() {
    // 第六轮 P2-2：提取 secrets_degraded 函数体，断言三段式编排——
    // 前两段无锁（缓存/keychain），只有第三段 keyfile 才取 store.lock()；
    // 函数体不得直接调用会带锁进 keychain_get_password 的 secrets::degraded。
    const STATE_SRC: &str = include_str!("../state.rs");
    let start = STATE_SRC
        .find("pub fn secrets_degraded(&self, account: &str) -> bool {")
        .unwrap();
    let body = &STATE_SRC[start..];
    let body = &body[..body.find("\n    }").unwrap_or(body.len())];

    assert!(
        body.contains("degraded_from_cache(account)"),
        "第一段必须无锁查缓存"
    );
    assert!(
        body.contains("degraded_keychain_only(account)"),
        "第二段必须无锁探 keychain（授权弹窗期间不得占库锁）"
    );
    assert!(
        body.contains("degraded_keyfile_only(&store.db"),
        "第三段 keyfile 才持库锁"
    );
    // 顺序护栏：取锁点必须在无锁 keychain 探测之后，否则仍会带锁进 keychain
    let keychain_pos = body.find("degraded_keychain_only(account)").unwrap();
    let lock_pos = body.find("self.store.lock()").unwrap();
    assert!(
        keychain_pos < lock_pos,
        "keychain 探测必须排在 store.lock() 之前，否则授权弹窗仍占全局库锁"
    );
    assert!(
        !body.contains("crate::secrets::degraded("),
        "不得直接调用会带锁进 keychain 的旧 degraded()"
    );
}

#[test]
fn p81_set_batch_holds_config_lock_across_db_write_and_rollback() {
    // 第八轮 P3-1：旧实现在文件段末尾释放 config 锁，DB 段失败后重新拿锁
    // 回滚；其间另一线程写入的配置会被 prev 快照抹掉。护栏钉死 config 锁
    // 从快照一直持到 DB 写入与回滚结束（行为侧由 set_batch_rolls_back_* 验证）。
    const STATE_SRC: &str = include_str!("../state.rs");
    let start = STATE_SRC.find("pub fn set_batch(&self, pairs:").unwrap();
    let body = &STATE_SRC[start..];
    let body = &body[..body.find("\n    /// 库键写入段").unwrap_or(body.len())];

    let lock_at = body.find("let mut cfg = self.config.lock()").unwrap();
    let snapshot_at = body.find("cfg.get(*k).cloned()").unwrap();
    let save_at = body.find("crate::conf::save(&self.anchor_dir, &snapshot)").unwrap();
    let db_at = body.find("&& let Err(e) = self.write_db_pairs(&db_pairs)").unwrap();
    let rollback_at = body.find("cfg.insert(k.clone(), v.clone())").unwrap();
    assert!(
        lock_at < snapshot_at && snapshot_at < save_at && save_at < db_at && db_at < rollback_at,
        "config 锁须覆盖快照→文件写→DB 写→回滚全流程，不得中途释放"
    );
    // 不得残留「取锁→释放→再取锁回滚」的分段形态
    assert!(
        !body.contains("restore_config_to("),
        "回滚不得改用独立取锁函数（会留并发覆盖窗口）"
    );
}

/// 第十二轮 P2-3：同一会话内两次迁移目标必须分别记录，启动逐个清扫，
/// 旧实现的单文件覆盖写会让第一次的半成品目录永远残留。
#[test]
fn p125_two_migration_targets_are_both_cleaned() {
    const SRC: &str = include_str!("../state.rs");
    let at = SRC.find("fn record_migration_target(").expect("记录函数存在");
    let end = SRC[at..].find("\n    }\n").map(|p| at + p).unwrap_or(SRC.len());
    let body = &SRC[at..end];
    assert!(
        body.contains("format!(\"{MIGRATION_TARGET_FILE}."),
        "目标记录须按路径 hash 分别落文件，不能覆盖写：{body}"
    );
    let at = SRC.find("fn cleanup_stale_migration_target(").expect("清扫函数存在");
    let end = SRC[at..].find("\n    }\n").map(|p| at + p).unwrap_or(SRC.len());
    assert!(
        SRC[at..end].contains("for f in records"),
        "清扫须遍历全部记录（含旧版无后缀文件）"
    );
}

/// R14 P3：set_batch 回滚写盘失败时，不能留下「内存还原为 prev、磁盘却是
/// snapshot 新值」的隐藏不一致——后续任何 set_batch 都会以旧镜像为基准
/// 静默冲掉磁盘新值。修法须把镜像对齐到 snapshot 并明确报错。
/// 回滚 IO 失败无法在单测稳定注入，用源码护栏钉死关键语句。
#[test]
fn r14_set_batch_rollback_failure_aligns_memory_to_disk() {
    const SRC: &str = include_str!("../state.rs");
    let at = SRC.find("pub fn set_batch(").expect("set_batch 存在");
    let end = SRC[at..].find("\n    /// 库键写入段").map(|p| at + p).unwrap_or(SRC.len());
    let body = &SRC[at..end];
    let rb = body.find("if let Err(rb) = crate::conf::save").expect("回滚分支存在");
    let branch = &body[rb..];
    assert!(
        branch.contains("for (k, v) in &snapshot"),
        "回滚写盘失败后须把内存镜像对齐到磁盘已写入的 snapshot：{branch}"
    );
    assert!(
        branch.contains("return Err(format!("),
        "回滚失败必须明确上抛，不能只 eprintln 留痕：{branch}"
    );
}

/// R15 P2：迁移目标盘当下不可达（外置盘未插/网络盘离线）时，启动清扫
/// 不得先删目标记录——旧实现删完记录才发现 canonicalize/marker 都读不到，
/// 盘再接上后 GB 级半成品永久残留且无提示。记录须保留到下次启动重试。
#[test]
fn r15_unreachable_migration_target_keeps_record_for_retry() {
    let base = temp_dir("r15-mig-unreachable");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    drop(AppState::open(&anchor));

    let orphan = base.join("orphan");
    std::fs::create_dir_all(orphan.join("attachments")).unwrap();
    std::fs::write(orphan.join(MIGRATION_MARKER), b"incomplete").unwrap();
    std::fs::write(orphan.join("corpmail.db"), b"half-written").unwrap();
    let record = anchor.join(MIGRATION_TARGET_FILE);
    std::fs::write(&record, orphan.to_string_lossy().as_bytes()).unwrap();

    // 模拟盘不可达：把目标目录改名（记录里的路径不存在）
    let parked = base.join("orphan-parked");
    std::fs::rename(&orphan, &parked).unwrap();

    let _state = AppState::open(&anchor);
    assert!(
        record.exists(),
        "目标不可达时记录必须保留，下次启动重试"
    );
    assert!(
        parked.join("corpmail.db").exists(),
        "不可达的半成品不得被误动"
    );

    // 盘重新接上：恢复路径后再启动一次，须完成清扫并删记录
    std::fs::rename(&parked, &orphan).unwrap();
    let _state2 = AppState::open(&anchor);
    assert!(
        !orphan.join("corpmail.db").exists(),
        "盘恢复后须清扫半成品"
    );
    assert!(!record.exists(), "清扫完成后记录才可删除");
    let _ = std::fs::remove_dir_all(&base);
}

/// P3-1（R21）：首启直切回滚须清 corpmail.db 三件套（含 -wal/-shm）。
/// 只删主库会让 validate_data_dir 误判目录可用，重试建库可能恢复上一轮 WAL 脏页。
#[test]
fn switch_data_dir_first_run_rollback_clears_wal_and_shm() {
    let anchor = temp_dir("switch-rollback-wal");
    let state = AppState::open_with_anchor(&anchor, &anchor);
    assert!(state.store_is_empty(), "新库应为空");
    let target = std::env::temp_dir().join(format!("mbx-switch-wal-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&target);
    // 让 conf::save 必失败：原子保存的 tmp 路径被同名目录占位
    std::fs::create_dir_all(anchor.join(format!(
        "{}.{}.tmp",
        crate::conf::CONFIG_FILE,
        std::process::id()
    )))
    .unwrap();

    let err = state
        .switch_data_dir_first_run(target.to_str().unwrap())
        .unwrap_err();
    assert!(err.contains("配置文件写入失败"), "应停在指针写入：{err}");
    for f in ["corpmail.db", "corpmail.db-wal", "corpmail.db-shm"] {
        assert!(!target.join(f).exists(), "回滚须清除 {f}，否则重试恢复脏页");
    }
    let _ = std::fs::remove_dir_all(&target);
    let _ = std::fs::remove_dir_all(&anchor);
}

/// P2-2（R21）静态护栏：配置指针写入失败后，镜像回滚必须在同一把 config 锁内完成。
/// 旧实现 save 后释放锁、再重新加锁回滚，窗口内并发 set_batch 会让磁盘/镜像分叉。
#[test]
fn config_pointer_rollback_holds_same_lock() {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/state.rs"
    ))
    .expect("state.rs 可读");
    // point_data_dir：从加锁到 conf::save 的 map_err 回滚之间不得再出现 config.lock()
    let at = src
        .find("fn point_data_dir(&self, dest_path: &Path)")
        .expect("point_data_dir 存在");
    let func = &src[at..];
    let end = func.find("\n    }\n").expect("函数边界");
    let func = &func[..end];
    let lock_at = func
        .find("self.config.lock()")
        .expect("point_data_dir 须持 config 锁");
    let save_at = func.find("crate::conf::save").expect("须写配置");
    let between = &func[lock_at + "self.config.lock()".len()..save_at];
    assert!(
        !between.contains("config.lock()"),
        "加锁与 save 之间不得重复加锁（破坏同锁回滚）：{between}"
    );
    // 回滚分支内（save 之后）也不得重新加锁——镜像回滚与 save 同锁
    let after_save = &func[save_at..];
    assert!(
        !after_save.contains("self.config.lock()"),
        "save 失败回滚不得重新加锁（须沿用持锁的 cfg guard）：{after_save}"
    );
}

/// P3-1（R21）静态护栏：回滚块必须显式清三件套，防止变异回退成只删主库
/// （运行时断言可能被 SQLite 正常关闭时的自动 checkpoint 掩盖，故此护栏必需）。
#[test]
fn switch_first_run_rollback_lists_three_db_files() {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/state.rs"
    ))
    .expect("state.rs 可读");
    let at = src
        .find("pub fn switch_data_dir_first_run(")
        .expect("函数存在");
    let func = &src[at..];
    let rb = func
        .find("if let Err(e) = self.point_data_dir(&dest_path)")
        .expect("回滚分支存在");
    let rollback = &func[rb..];
    let end = rollback.find("self.swap_store").expect("swap_store 边界");
    let rollback = &rollback[..end];
    for f in ["corpmail.db", "corpmail.db-wal", "corpmail.db-shm"] {
        assert!(rollback.contains(f), "回滚块须显式清除 {f}：{rollback}");
    }
}

#[test]
fn r24_store_password_never_holds_store_lock_into_keychain() {
    // R24 P1：keychain 授权弹窗是慢操作，必须在取全局 store 锁之前完成。
    // 运行时读源码（非 include_str!，避免变异期缓存）：断 prepare 在 lock 之前，
    // 且持锁段只调 store_commit（不再碰 keychain）。
    let src = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/state.rs"),
    )
    .expect("state.rs 可读");
    let start = src
        .find("pub fn store_password(&self, account: &str, password: &str)")
        .expect("store_password 存在");
    let body = &src[start..];
    let body = &body[..body.find("\n    }").unwrap_or(body.len())];
    let write_lock = body
        .find("self.password_write.lock()")
        .expect("并发改密必须由专用锁串行化");
    let prepare = body
        .find("crate::secrets::store_prepare(account, password)")
        .expect("必须先无锁 prepare");
    let fallback = body
        .find("StorePhase::KeyfileFallback")
        .expect("回退分支必须单独处理");
    let begin = body
        .find("crate::secrets::keyfile_fallback_begin(")
        .expect("回退第一段必须先写 enc:");
    let delete = body
        .find("crate::secrets::keyfile_fallback_delete(")
        .expect("回退第二段必须在锁外删 keychain");
    let rollback = body
        .find("crate::secrets::keyfile_fallback_rollback(")
        .expect("删除失败须回滚 enc:");
    assert!(
        write_lock < prepare && prepare < fallback && fallback < begin && begin < delete && delete < rollback,
        "顺序必须是 password_write → prepare → 回退 begin → delete → rollback，实际 {body}"
    );
    assert!(
        !body[begin..delete].contains("self.store.lock()"),
        "写 enc: 与删 keychain 之间不得取全局 store 锁：{body}"
    );
    let lock = body.find("self.store.lock()").expect("非回退路径需持锁 commit");
    let commit = body
        .find("crate::secrets::store_commit(")
        .expect("取锁后必须走 commit");
    assert!(lock < commit, "取锁后必须走 commit：{body}");
}

#[test]
fn r24_store_commit_keyfile_fallback_keeps_rollback_order() {
    // R24 独立复审 P2：回退仍需「读 prev → 写 enc: → 锁外删旧 keychain →
    // 失败回滚」的顺序，任何一步失败都至少留一份可用密码。
    let src = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/secrets.rs"),
    )
    .expect("secrets.rs 可读");
    let begin = src
        .find("pub fn keyfile_fallback_begin(")
        .expect("回退第一段存在");
    let begin_body = &src[begin..];
    let begin_body = &begin_body[..begin_body.find("\n}").unwrap_or(begin_body.len())];
    let prev = begin_body.find("let prev =").expect("必须先快照 prev");
    let write = begin_body.find("keyfile_store(").expect("再写 enc:");
    assert!(prev < write, "必须先快照再写 enc:：{begin_body}");

    let delete = src
        .find("pub fn keyfile_fallback_delete(")
        .expect("锁外删除段存在");
    let delete_body = &src[delete..];
    let delete_body = &delete_body[..delete_body.find("\n}").unwrap_or(delete_body.len())];
    assert!(
        delete_body.contains("keychain_delete_credential("),
        "删除段必须真调 keychain：{delete_body}"
    );

    let state = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/state.rs"),
    )
    .expect("state.rs 可读");
    let start = state
        .find("pub fn store_password(&self, account: &str, password: &str)")
        .expect("store_password 存在");
    let body = &state[start..];
    let body = &body[..body.find("\n    }").unwrap_or(body.len())];
    let begin_call = body
        .find("crate::secrets::keyfile_fallback_begin(")
        .expect("第一段调用存在");
    let delete_call = body
        .find("crate::secrets::keyfile_fallback_delete(")
        .expect("第二段调用存在");
    let rollback_call = body
        .find("crate::secrets::keyfile_fallback_rollback(")
        .expect("删除失败须回滚");
    assert!(
        begin_call < delete_call && delete_call < rollback_call,
        "回退顺序必须是 begin → 锁外 delete → 失败 rollback，实际 {body}"
    );
}

#[test]
fn r24_migration_waits_for_inflight_side_effect_requests() {
    // R24 D4：冻结入口判定之后、快照落盘之前，还有已放行的写请求在跑。
    // 迁移必须等它们退场，否则其写入落在旧库、重启后凭空消失。
    let base = temp_dir("r24-http-fence");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = std::sync::Arc::new(AppState::open(&anchor));
    let dest = base.join("moved");

    let in_flight = state.enter_side_effect(true);
    assert_eq!(state.side_effect_inflight(), 1, "前置：模拟已在途的写请求");
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&done);
    let s = std::sync::Arc::clone(&state);
    let d = dest.clone();
    let worker = std::thread::spawn(move || {
        let out = s.move_data_dir(d.to_str().unwrap());
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        out
    });
    std::thread::sleep(std::time::Duration::from_millis(250));
    assert!(
        !done.load(std::sync::atomic::Ordering::SeqCst),
        "写请求未退场时不得落盘"
    );
    assert!(!dest.join("corpmail.db").exists(), "快照不得提前生成");

    drop(in_flight);
    assert_eq!(state.side_effect_inflight(), 0);
    let out = worker.join().expect("迁移线程不得 panic");
    assert!(out.is_ok(), "请求退场后应正常迁移：{out:?}");
    assert!(dest.join("corpmail.db").exists(), "退场后应生成快照");
    assert!(state.migration_pending(), "成功后冻结保持到重启");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn r24_migration_aborts_when_freeze_is_lost_before_commit() {
    // R24 D4：等待期间若本轮已解冻（失败/取消）或另一轮已提交，
    // 二次 fence 必须放弃本次落盘，绝不覆盖新库。
    let base = temp_dir("r24-http-fence-cancel");
    let anchor = base.join("anchor");
    std::fs::create_dir_all(&anchor).unwrap();
    let state = std::sync::Arc::new(AppState::open(&anchor));
    let dest = base.join("moved");

    // 模拟 A6：协议线程已提前冻结并置进行中，后台线程才进入 migrate_impl
    state
        .migration_pending
        .store(true, std::sync::atomic::Ordering::SeqCst);
    state
        .migration_committed
        .store(false, std::sync::atomic::Ordering::SeqCst);
    state
        .migration_in_progress
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let in_flight = state.enter_side_effect(true);
    let s = std::sync::Arc::clone(&state);
    let d = dest.clone();
    let worker = std::thread::spawn(move || s.move_data_dir(d.to_str().unwrap()));
    std::thread::sleep(std::time::Duration::from_millis(120));
    state
        .migration_pending
        .store(false, std::sync::atomic::Ordering::SeqCst);
    drop(in_flight);

    let err = worker
        .join()
        .expect("迁移线程不得 panic")
        .expect_err("冻结位丢失必须放弃迁移");
    assert_eq!(err, MIGRATION_CANCELLED_MSG, "取消文案应走统一常量");
    assert!(!state.migration_pending(), "放弃后不得留下冻结位");
    assert!(!dest.join("corpmail.db").exists(), "取消后不得落盘");
    state
        .migration_in_progress
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn r24_migrate_impl_fences_http_idle_twice_before_snapshot() {
    // 静态护栏：两次等 HTTP 空闲 + 冻结位复核必须全部位于 migrate_snapshot 之前。
    // 运行时读源码（变异期 include_str! 会缓存旧内容）。
    let src = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/state.rs"),
    )
    .expect("state.rs 可读");
    let start = src.find("fn migrate_impl(").expect("migrate_impl 存在");
    let end = src[start..]
        .find("/// 迁移冻结期判定")
        .map(|p| start + p)
        .unwrap_or(src.len());
    let body = &src[start..end];
    let wait = "wait_side_effect_idle(MIGRATION_HTTP_WAIT)";
    assert_eq!(
        body.matches(wait).count(),
        2,
        "提交前须两次等写请求退场（收件轮前后各一次）"
    );
    let last_wait = body.rfind(wait).unwrap();
    let fence = body
        .find("MIGRATION_CANCELLED_MSG")
        .expect("须二次确认冻结位");
    let snapshot = body.find("self.migrate_snapshot(").expect("存在快照落盘");
    assert!(
        last_wait < fence && fence < snapshot,
        "顺序必须是等 HTTP → 二次确认冻结位 → 快照，实际 {body}"
    );
    // R34：R33 新增的 75s 发送等待也必须位于二次确认之前。它插在确认与
    // 快照之间会让等待期间的冻结变化失去复核，直接覆盖已提交的新库。
    let send_wait = body
        .find("wait_send_idle(MIGRATION_SEND_WAIT)")
        .expect("须等待在途发送");
    assert!(
        send_wait < fence,
        "发送等待必须在二次确认冻结位之前，实际 {body}"
    );
}

#[test]
fn r24_bootstrap_freeze_blocks_writes_until_finish() {
    // 独立复审 P1：冷启动 setup 期间的 AppState 必须冻结写入，
    // 否则自定义目录降级重试时协议回调会把邮件写进即将丢弃的锚点库。
    struct BootGuard(AppState);
    impl Drop for BootGuard {
        fn drop(&mut self) {
            self.0.finish_bootstrap();
        }
    }

    let dir = temp_dir("r24-bootstrap-freeze");
    enter_bootstrap_freeze();
    let state = BootGuard(AppState::open(&dir));
    assert!(state.0.migration_pending(), "启动期必须冻结写入");
    assert!(state.0.migration_in_progress(), "启动期按 Running 文案提示");
    assert_eq!(state.0.migration_block_msg(), MIGRATION_RUNNING_MSG);

    state.0.finish_bootstrap();
    assert!(!state.0.migration_pending(), "窗口就绪后必须解冻");
    assert!(!state.0.migration_in_progress());
    assert!(
        !BOOTSTRAP_FREEZE.load(std::sync::atomic::Ordering::SeqCst),
        "静态 taint 必须清掉，后续 AppState::open 不得继承"
    );
    let after = AppState::open(&dir);
    assert!(!after.migration_pending(), "后开的库不应继承启动冻结");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn r27_finish_bootstrap_clears_stale_migration_fetch_error() {
    // R27：大库启动修复 >2s 时，首收 worker 会在窗口建好前撞上 bootstrap 冻结，
    // 把「数据迁移进行中」写进 fetch_error。解冻必须清掉这条假错误，
    // 否则用户进应用看到与当前状态矛盾的报错 + 重试按钮。
    struct BootGuard(AppState);
    impl Drop for BootGuard {
        fn drop(&mut self) {
            self.0.finish_bootstrap();
        }
    }

    let dir = temp_dir("r27-bootstrap-stale-fetch-error");
    enter_bootstrap_freeze();
    let state = BootGuard(AppState::open(&dir));
    state.0.start_fetch();
    assert_eq!(
        state.0.fetch_snapshot().last_error,
        MIGRATION_RUNNING_FETCH_MSG,
        "冻结期首收必须记录 Running 文案"
    );

    state.0.finish_bootstrap();
    assert_eq!(
        state.0.fetch_snapshot().last_error,
        "",
        "解冻后不得残留与当前状态矛盾的迁移报错"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn r33_failed_migration_start_releases_immediately_for_retry() {
    // R33 P2：失败发生在快照之前，新旧库从未交错；在途 HTTP 请求写的仍是
    // 当前库，延迟冻结只会让重试误报「正在进行中」。两标志必须立即复位。
    let base = temp_dir("r33-start-fail-retry");
    let anchor = base.join("anchor");
    let dest = base.join("moved");
    std::fs::create_dir_all(&anchor).unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    let state = std::sync::Arc::new(AppState::open(&anchor));
    state.set_migration_executor(std::sync::Arc::new(|_| Err("模拟启动失败".into())));

    let in_flight = state.enter_side_effect(true);
    let err = state
        .start_migration(dest.to_str().unwrap())
        .expect_err("executor 失败必须回传");
    assert_eq!(err, "模拟启动失败", "必须回传真实原因：{err}");
    assert!(
        !state.migration_pending() && !state.migration_in_progress(),
        "启动失败必须立即释放两个标志"
    );
    assert_eq!(state.migration_phase(), MigrationPhase::Idle);

    // 重试立刻拿到真实失败原因，不得被 MIGRATION_RUNNING_MSG 误挡
    let retry = state
        .start_migration(dest.to_str().unwrap())
        .expect_err("重试仍应失败");
    assert_eq!(retry, "模拟启动失败", "重试不得误报进行中：{retry}");
    drop(in_flight);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn r33_send_inflight_gate_blocks_snapshot_until_drained() {
    // R33 P1：guard 计数必须覆盖 dispatch 全程；等待超时必须 false，
    // 归零后必须立刻放行，迁移才不会带着 sending 状态做快照。
    let dir = temp_dir("r33-send-inflight-gate");
    let state = AppState::open(&dir);
    assert_eq!(state.send_inflight(), 0);
    let guard = state.enter_send();
    assert_eq!(state.send_inflight(), 1);
    assert!(
        !state.wait_send_idle(std::time::Duration::from_millis(80)),
        "投递未落定时必须超时放弃迁移"
    );
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            drop(guard);
        });
        assert!(
            state.wait_send_idle(std::time::Duration::from_secs(2)),
            "终态落库后必须立即放行"
        );
    });
    assert_eq!(state.send_inflight(), 0, "guard Drop 必须归还计数");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn r33_acquire_send_slot_waits_unfreeze_then_counts() {
    // R33 P1：worker 置位计数后必须二次查冻结，且冻结期不丢 id。
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let unfreeze = {
        let flag = std::sync::Arc::clone(&flag);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(120));
            flag.store(false, std::sync::atomic::Ordering::SeqCst);
        })
    };
    let started = std::time::Instant::now();
    let guard = acquire_send_slot(flag.as_ref(), &counter).expect("解冻后必须拿到许可");
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(100),
        "冻结期必须等待而不是直接派发"
    );
    assert_eq!(counter.load(std::sync::atomic::Ordering::SeqCst), 1);
    unfreeze.join().unwrap();
    drop(guard);
    assert_eq!(counter.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// R35 P2：此前只有冻结等待分支经 `wait_while_frozen` 附带查退出位；未冻结
/// 时 worker 在退出过程中仍会登记计数并调用 dispatch_one，发起新 SMTP 投递。
#[test]
fn r35_acquire_send_slot_rejects_shutdown_without_freeze() {
    let flag = std::sync::atomic::AtomicBool::new(false);
    let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let guard = acquire_send_slot_with(&flag, &counter, || {
        stop.load(std::sync::atomic::Ordering::SeqCst)
    });
    assert!(guard.is_none(), "退出位必须阻止任何新 SMTP 投递");
    assert_eq!(
        counter.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "退出时不得登记 in-flight 计数"
    );
}

/// R35：退出位在入口检查通过后才置起时，必须靠二次确认拦下本次投递。
#[test]
fn r35_acquire_send_slot_rechecks_shutdown_after_counter() {
    let flag = std::sync::atomic::AtomicBool::new(false);
    let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let guard = acquire_send_slot_with(&flag, &counter, || {
        // 第一次（入口）放行，第二次（计数后二次确认）才报告退出
        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0
    });
    assert!(guard.is_none(), "置位后才置起的退出位必须拦下投递");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "入口、计数后二次确认、重来后的入口共查三次退出位"
    );
    assert_eq!(
        counter.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "二次确认失败必须先撤计数再退出"
    );
}

#[test]
fn r33_send_worker_uses_inflight_slot() {
    // R33 P1：worker 必须走 acquire_send_slot（置位+二次查冻结），否则
    // migrate_impl 等 send_inflight 的护栏形同虚设。运行期无法注入
    // RealSender，用源码护栏钉死调用点唯一性。
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/state.rs"
    ))
    .expect("state.rs 必须可读");
    let body = src
        .split("pub fn start_send_worker")
        .nth(1)
        .expect("start_send_worker 必须存在")
        .split("pub fn enqueue_send")
        .next()
        .expect("worker 函数体必须闭合");
    assert_eq!(
        body.matches("acquire_send_slot(").count(),
        1,
        "worker 必须且只能通过 acquire_send_slot 进入投递"
    );
    assert_eq!(
        body.matches("_send_guard").count(),
        1,
        "guard 必须覆盖 dispatch_one 全程"
    );
}

#[test]
fn r33_migrate_impl_waits_send_before_snapshot() {
    // R33 P1 静态护栏：等待必须在 VACUUM 快照之前，且只出现一次。
    // 运行期可观测的 wait_send_idle 行为已由上一用例覆盖；这里钉死调用点，
    // 避免后续重构把等待挪到快照之后（那时测试全绿但竞态已回归）。
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/state.rs"
    ))
    .expect("state.rs 必须可读");
    let body = src
        .split("fn migrate_impl(")
        .nth(1)
        .expect("migrate_impl 必须存在")
        .split("pub fn finish_bootstrap")
        .next()
        .expect("migrate_impl 函数体必须闭合");
    let wait_at = body.find("wait_send_idle(").expect("必须等待在途发送");
    let snap_at = body.find("migrate_snapshot(").expect("必须存在快照");
    assert!(wait_at < snap_at, "等待必须在快照之前");
    assert_eq!(
        body.matches("wait_send_idle(").count(),
        1,
        "等待调用点必须唯一"
    );
}

#[test]
fn r25_startup_chain_single_load_keeps_recovered_data_dir_pointer() {
    // R25 P0-2：启动链必须只加载一次配置并贯穿。旧实现 resolve_start_dir
    // 内部 load 触发损坏自愈（原文改名备份、指针从备份恢复到临时 map 后丢弃），
    // try_open_with_anchor 再 load 读到空 map → 指针丢失 + D6 横幅不显示。
    // 这里按 lib.rs 的真实顺序重建启动链，断言两者都保住。
    let anchor = temp_dir("r25-startup-single-load");
    let data_dir = anchor.join("custom-data");
    std::fs::create_dir_all(&data_dir).unwrap();
    // resolve_start_dir 的有效性判据是「目录存在且含 corpmail.db」，
    // 补一个空库占位（db::open 会完成初始化）
    std::fs::write(data_dir.join("corpmail.db"), b"").unwrap();
    std::fs::write(
        anchor.join(crate::conf::CONFIG_FILE),
        format!(
            "data_dir_override = \"{}\"\naccount_prefix = [broken\n",
            data_dir.display()
        ),
    )
    .unwrap();
    // 与 lib.rs setup 完全同构：一次 load_with_status → 两份派生数据
    let (conf_map, recovered) = crate::conf::load_with_status(&anchor).unwrap();
    assert!(recovered, "本次配置确实损坏并自愈");
    let start = AppState::resolve_start_dir_with_conf(&anchor, &conf_map);
    assert_eq!(start, data_dir, "损坏配置恢复的指针须定位到自定义目录");
    let state = AppState::try_open_with_anchor_with_conf(
        &start,
        &anchor,
        conf_map.clone(),
        recovered,
    )
    .unwrap();
    assert_eq!(
        state.get(keys::DATA_DIR).and_then(|v| v),
        Some(data_dir.to_string_lossy().into_owned()),
        "启动链不得丢掉从备份恢复的数据目录指针"
    );
    assert!(
        state
            .startup_notice()
            .unwrap_or_default()
            .contains("配置文件损坏"),
        "D6 横幅须出现（本次确实自愈）"
    );
    let _ = std::fs::remove_dir_all(&anchor);
}

#[test]
fn r24_healthy_config_with_old_backup_has_no_notice() {
    // 独立复审 P2：历史 broken-* 备份会保留，健康配置启动不得误报损坏。
    let dir = temp_dir("r24-conf-no-false-notice");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mut cfg = crate::conf::ConfigMap::new();
    cfg.insert(keys::DATA_DIR.to_string(), data.to_string_lossy().into_owned());
    save(&dir, &cfg).unwrap();
    std::fs::write(
        dir.join("corpmail.toml.broken-1700000000-000000000-1"),
        "历史备份",
    )
    .unwrap();

    let state = AppState::open(&dir);
    assert_eq!(
        state.startup_notice(),
        None,
        "本次配置健康时不得因历史备份误报损坏"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn r42_migration_target_rejects_symlinks_with_symlink_metadata() {
    // R42 P1：迁移目标校验此前用 exists()（跟随软链），悬空软链绕过校验后
    // VACUUM INTO / marker 写入跟随软链写到目标目录外。静态护栏钉死入口与
    // 快照前都用 symlink_metadata，标记写入用 create_new。
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/state.rs"
    ))
    .expect("state.rs 可读");
    let v = src
        .split("fn validate_data_dir(")
        .nth(1)
        .expect("validate_data_dir 存在")
        .split("/// 自愈上次中断的迁移产物")
        .next()
        .expect("函数体闭合");
    assert!(
        v.contains("symlink_metadata(dest_path.join(\"corpmail.db\"))"),
        "corpmail.db 占用判定必须用 symlink_metadata 拒悬空链：{v}"
    );
    assert!(
        v.contains("symlink_metadata(dest_path.join(\"attachments\"))"),
        "attachments 占用判定必须用 symlink_metadata：{v}"
    );
    assert!(
        v.contains(".create_new(true)"),
        "写入探针必须 O_EXCL，防校验→写入窗口被换链：{v}"
    );
    let snap = src
        .split("fn snapshot_db(")
        .nth(1)
        .expect("snapshot_db 存在")
        .split("fn recover_incomplete_migration(")
        .next()
        .expect("函数体闭合");
    assert!(
        snap.contains("symlink_metadata(dest).is_ok()"),
        "VACUUM INTO 前必须再查 symlink_metadata 堵 TOCTOU：{snap}"
    );
}

#[test]
fn r43_d6_notice_shows_when_dir_pointer_unrecoverable() {
    // R43 P2：配置损坏自愈但 data_dir 指针恢复失败时，旧实现凭
    // `conf_map.get(DATA_DIR).is_some()` 吞掉 D6 横幅——恰在「静默回退到
    // 迁移前旧库」的最危险场景失去唯一解释通道。构造损坏配置 + 不存在的
    // 原目录，断言横幅出现且文案明示当前用默认目录。
    let dir = std::env::temp_dir().join(format!(
        "corpmail-r43-d6-{}-{}",
        std::process::id(),
        now_epoch()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // 损坏 TOML：data_dir 行也截断，无法从备份恢复指针
    std::fs::write(
        dir.join("corpmail.toml"),
        "[account]\ndata_dir_override = 'C:\\missing\nsmtp_port = )\n",
    )
    .unwrap();
    let state = AppState::open(&dir);
    let notice = state.startup_notice();
    assert!(notice.is_some(), "本次确实自愈必须出横幅，不得静默回退");
    let text = notice.unwrap();
    assert!(
        text.contains("配置文件损坏") && text.contains("默认目录"),
        "指针未恢复须明示当前用默认目录，避免用户误以为仍在原库：{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn r43_static_guards_for_migration_fences_and_send_error() {
    // R43：一次性静态护栏钉死三处后端修复的源码形态，防止后续重构悄悄回退。
    // 运行时读源码（不用 include_str!），与变异脚本一致，避免陈旧缓存假绿。
    let lib = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/lib.rs"
    ))
    .expect("lib.rs 可读");
    let clean = lib
        .split("worker_round(\"clean\"")
        .nth(1)
        .expect("clean worker 存在")
        .split("worker_round(\"sched\"")
        .next()
        .expect("clean worker 段闭合");
    assert!(
        clean.contains("enter_side_effect(true)"),
        "定时清理须登记副作用计数，纳入迁移 fence"
    );
    let reg_at = clean.find("enter_side_effect(true)").unwrap();
    let check_at = clean.find("migration_pending()").unwrap_or(usize::MAX);
    let drop_at = clean.find("drop(side_effect)").unwrap_or(usize::MAX);
    assert!(
        reg_at < check_at,
        "必须先登记副作用再判冻结（R24 D4 口径），否则仍有 check-then-act 窗口"
    );
    let wait_at = clean.find("let period =").unwrap_or(usize::MAX);
    assert!(
        drop_at < wait_at,
        "guard 必须在 24h 等待前 drop，否则迁移等计数归零必然超时"
    );

    let st = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/state.rs"
    ))
    .expect("state.rs 可读");
    let banner = st
        .split("let recovered_dir_note =")
        .nth(1)
        .expect("D6 横幅分支存在")
        .split("// 冷启动 setup 期间置位")
        .next()
        .expect("横幅分支闭合");
    assert!(
        banner.contains("Some(if conf_map.contains_key(keys::DATA_DIR)"),
        "横幅只认本次自愈：recovered_from_broken 为真即出，不再要求指针恢复"
    );
    assert!(
        banner.contains("当前使用默认目录"),
        "指针未恢复须明示默认目录"
    );
    let worker = st
        .split("pub fn start_send_worker(")
        .nth(1)
        .expect("send worker 存在")
        .split("pub fn enqueue_send(")
        .next()
        .expect("函数体闭合");
    assert!(
        worker.contains("push_startup_notice") && worker.contains("eprintln!"),
        "发送队列装配失败须同时写 stderr 与页面横幅，不得静默 return"
    );
}
