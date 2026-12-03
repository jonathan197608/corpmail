//! mail_recv 模块单元测试（自 src/mail/recv.rs 内联 #[cfg(test)] mod tests 集中迁移；
//! 经 #[path] 引入回原模块，use super::* 保留白盒语义）

use super::*;
use crate::mail::{get, save_draft};
use crate::state::AppState;
use crate::state::keys;
use std::path::PathBuf;

/// 假收件器：记录批量回写调用参数（fetch 路径由真实 fetcher 单独覆盖，不测网络）
type SeenCall = (String, u16, String, u32, Vec<u32>);

struct FakeFetcher {
    seen_marks: std::sync::Mutex<Vec<SeenCall>>,
}

impl FakeFetcher {
    fn new() -> Self {
        Self {
            seen_marks: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl MailFetcher for FakeFetcher {
    fn fetch(
        &self,
        _host: &str,
        _port: u16,
        _mode: TlsMode,
        _account: &str,
        _password: &str,
        _first_days: i64,
        _last: LastCursor,
        _max_mail_bytes: u64,
    ) -> Result<FetchOutcome, String> {
        Ok(FetchOutcome {
            uidvalidity: 0,
            max_uid: 0,
            mails: Vec::new(),
        })
    }

    fn mark_seen_batch(
        &self,
        host: &str,
        port: u16,
        _mode: TlsMode,
        account: &str,
        _password: &str,
        uidvalidity: u32,
        uids: &[u32],
    ) -> Result<(), String> {
        self.seen_marks.lock().unwrap().push((
            host.into(),
            port,
            account.into(),
            uidvalidity,
            uids.to_vec(),
        ));
        Ok(())
    }
}

fn temp_state(tag: &str) -> (AppState, PathBuf) {
    let dir = std::env::temp_dir().join(format!("corpmail-recv-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    (AppState::open(&dir), dir)
}

/// 主题解码（GBK 兜底）：未编码的原始 GBK/GB2312 主题头经 mailparse 会退
/// Latin-1 变乱码，decode_subject 应以 GB18030 重解码；RFC2047/UTF-8/西文
/// latin1 主题不受影响
#[test]
fn decode_subject_falls_back_to_gbk_for_raw_header() {
    // 原始 GBK 主题字节（非 RFC2047 编码）
    let (gbk, _, _) = encoding_rs::GBK.encode("十月佣金结算");
    let raw = [
        b"Subject: ".as_slice(),
        gbk.as_ref(),
        b"\r\n\r\n".as_slice(),
    ]
    .concat();
    let parsed = mailparse::parse_mail(&raw).unwrap();
    assert_eq!(
        header_fields(&parsed).subject,
        "十月佣金结算",
        "原始 GBK 主题应被解码为中文"
    );
    // RFC2047（=?utf-8?B?SGVsbG8=?= = "Hello"）：get_value 正常解码，不受兜底影响
    let raw2 = b"Subject: =?utf-8?B?SGVsbG8=?=\r\n\r\n".to_vec();
    assert_eq!(
        header_fields(&mailparse::parse_mail(&raw2).unwrap()).subject,
        "Hello"
    );
    // 纯 UTF-8 直接主题：原样
    let raw3 = "Subject: 直发中文\r\n\r\n".as_bytes().to_vec();
    assert_eq!(
        header_fields(&mailparse::parse_mail(&raw3).unwrap()).subject,
        "直发中文"
    );
    // 西文 latin1（é = 0xE9 单字节）：GB18030 单前导字节不成 CJK，不误改
    let raw4 = b"Subject: caf\xE9\r\n\r\n".to_vec();
    assert_eq!(
        header_fields(&mailparse::parse_mail(&raw4).unwrap()).subject,
        "caf\u{e9}"
    );
}

/// R20 P2：相邻 encoded-word 的 UTF-8 字节跨词切分（网关 75 列折行），
/// mailparse 逐词解码各产生 U+FFFD；必须合并字节一次解码还原中文。
#[test]
fn decode_subject_joins_adjacent_encoded_words_split_multibyte() {
    // "中文" UTF-8 = E4 B8 | AD E6 96 87，切在两个 B 编码词中
    let raw = b"Subject: =?UTF-8?B?5Lg=?= =?UTF-8?B?reaWhw==?=\r\n\r\n".to_vec();
    let parsed = mailparse::parse_mail(&raw).unwrap();
    assert_eq!(
        header_fields(&parsed).subject,
        "中文",
        "跨词切分的 UTF-8 必须合并解码，不能是两个 U+FFFD"
    );
    // 未切分的标准相邻词也须正常（回归：合并逻辑不能破坏常规情形）
    let raw2 = b"Subject: =?UTF-8?B?5Lit?= =?UTF-8?B?5paH?=\r\n\r\n".to_vec();
    assert_eq!(
        header_fields(&mailparse::parse_mail(&raw2).unwrap()).subject,
        "中文"
    );
    // 相邻词之间夹普通文本时不合并：文本必须保留
    let raw3 = b"Subject: =?UTF-8?B?5Lg=?= hi =?UTF-8?B?reaWhw==?=\r\n\r\n".to_vec();
    let out3 = header_fields(&mailparse::parse_mail(&raw3).unwrap()).subject;
    assert!(out3.contains("hi"), "夹普通文本不得整体吞掉：{out3}");
    // Q 编码跨字节切分同样覆盖
    let raw4 = b"Subject: =?UTF-8?Q?=E4=B8?= =?UTF-8?Q?=AD=E6=96=87?=\r\n\r\n".to_vec();
    assert_eq!(
        header_fields(&mailparse::parse_mail(&raw4).unwrap()).subject,
        "中文"
    );
    // 单 encoded-word 走原路径（words<2 时不触发合并）
    let raw5 = b"Subject: =?UTF-8?B?5Lit5paH?=\r\n\r\n".to_vec();
    assert_eq!(
        header_fields(&mailparse::parse_mail(&raw5).unwrap()).subject,
        "中文"
    );
    // R34 P2：真实网关常把中文折成多词后附 ASCII 尾巴。旧实现的「整个头值
    // 全是相邻词」前提不成立就整体放弃合并，跨词字节仍解成 U+FFFD。
    let raw6 = b"Subject: =?UTF-8?B?5Lg=?= =?UTF-8?B?reaWhw==?= (2024)\r\n\r\n".to_vec();
    let out6 = header_fields(&mailparse::parse_mail(&raw6).unwrap()).subject;
    assert_eq!(out6, "中文 (2024)", "混合普通文本仍须合并跨词字节并保留尾巴空格：{out6}");
    assert!(!out6.contains('\u{fffd}'), "不得出现替换符：{out6}");
    // R37：单词后接普通文本同样保留分隔空格；相邻词之间仍不得插入空格。
    let raw6b = b"Subject: =?UTF-8?B?5Lit5paH?= (2024)\r\n\r\n".to_vec();
    assert_eq!(
        header_fields(&mailparse::parse_mail(&raw6b).unwrap()).subject,
        "中文 (2024)"
    );
    let raw6c = b"Subject: =?UTF-8?B?5Lg=?=   =?UTF-8?B?reaWhw==?=\r\n\r\n".to_vec();
    assert_eq!(
        header_fields(&mailparse::parse_mail(&raw6c).unwrap()).subject,
        "中文",
        "相邻 encoded-word 之间的空白必须忽略"
    );
    let raw7 = b"Subject: Re: =?UTF-8?Q?=E4=B8?= =?UTF-8?Q?=AD=E6=96=87?=\r\n\r\n".to_vec();
    let out7 = header_fields(&mailparse::parse_mail(&raw7).unwrap()).subject;
    assert_eq!(out7, "Re: 中文", "前置普通文本须保留且跨词合并：{out7}");
    // 中间夹普通文本、每词自身已完整：不应误触发合并，文本与解码都保留
    let raw8 = b"Subject: =?UTF-8?B?5Lit?= hi =?UTF-8?B?5paH?=\r\n\r\n".to_vec();
    let out8 = header_fields(&mailparse::parse_mail(&raw8).unwrap()).subject;
    assert!(
        out8.contains('中') && out8.contains('文') && out8.contains("hi"),
        "夹文本的常规多词头须正常解码并保留文本：{out8}"
    );
}

/// R37：From 显示名混合正确 CJK 与跨 encoded-word 切分的中文时，
/// 旧 `!any(is_cjk)` 门禁会放弃重解码，U+FFFD 残留在联系人/详情页。
#[test]
fn r37_from_name_mixed_cjk_and_split_words_has_no_replacement_char() {
    let raw = b"From: \xE5\xBC\xA0 =?UTF-8?B?5Lg=?= =?UTF-8?B?reaWhw==?= <a@x.com>\r\n\
                Subject: hi\r\n\r\nbody"
        .to_vec();
    let m = parse_incoming(1, 1, false, None, &raw).unwrap();
    assert!(m.from_name.contains("中文"), "跨词中文须合并：{}", m.from_name);
    assert!(
        !m.from_name.contains('\u{FFFD}'),
        "不得残留替换符：{}",
        m.from_name
    );
    assert_eq!(m.from_addr, "a@x.com", "重解码不得把地址带入显示名");
}

/// R38 P3：显示名内合法的 `<`（引号内 "张 <IT>"）不得被 split('<') 截断。
#[test]
fn r38_from_name_with_angle_bracket_is_not_truncated() {
    // 显示名 "张 <IT> 中文"（跨词切分触发重解码），地址 a@x.com
    let raw = b"From: \"\xE5\xBC\xA0 <IT> =?UTF-8?B?5Lg=?= =?UTF-8?B?reaWhw==?=\" <a@x.com>\r\n\
                Subject: hi\r\n\r\nbody"
        .to_vec();
    let m = parse_incoming(1, 1, false, None, &raw).unwrap();
    assert!(
        m.from_name.contains("IT") && m.from_name.contains("中文"),
        "显示名内的 <IT> 与跨词中文都须保留：{}",
        m.from_name
    );
    assert_eq!(m.from_addr, "a@x.com", "地址不得混入显示名");
}

/// R38 P3：encoded-word 后接全角空格时不得被改写成 ASCII 空格。
#[test]
fn r38_encoded_word_unicode_space_preserved() {
    // "中文" 跨词切分 → 合并路径；后接 U+3000 全角空格 + "（2024）"
    let raw = b"Subject: =?UTF-8?B?5Lg=?= =?UTF-8?B?reaWhw==?=\xE3\x80\x80\xEF\xBC\x882024\xEF\xBC\x89\r\n\r\nbody"
        .to_vec();
    let m = parse_incoming(1, 1, false, None, &raw).unwrap();
    assert!(
        m.subject.contains('\u{3000}'),
        "全角空格须原样保留：{:?}",
        m.subject
    );
    assert!(
        m.subject.contains("中文") && m.subject.contains("2024"),
        "内容与年份不得丢失：{}",
        m.subject
    );
}

/// 存量主题 GBK 乱码修复：库内 latin1-mojibake（每字节一 U+00xx 字符）应还原，
/// 且 subject_tokens 同步重算（FTS 检索一致）；西文 latin1 主题不误改
#[test]
fn repair_gbk_subjects_restores_mojibake() {
    let (state, dir) = temp_state("repair-gbk");
    // 手工构造 mojibake：GBK 字节按 latin1 逐字节映射成 String
    let (gbk, _, _) = encoding_rs::GBK.encode("配案清单");
    let mojibake: String = gbk.iter().map(|&b| b as char).collect();
    // 一封真实乱码邮件（旧路径存库的形态）
    state
        .with_conn(|c| {
            c.execute(
                "INSERT INTO emails(direction, folder, status, from_addr, to_addrs, subject,
                                subject_tokens, body_tokens, created_at)
                 VALUES ('in','inbox','received','a@x.cn','b@x.cn',?1,'','',1)",
                [&mojibake],
            )
            .unwrap();
            Ok::<(), String>(())
        })
        .unwrap();
    // 二次连接跑修复（state 连接在 open 时已跑过一次，但污染行插入在之后）
    let mut conn = crate::db::open(&dir.join("corpmail.db")).unwrap();
    crate::mail::repair_gbk_subjects(&mut conn).unwrap();
    let (subj, toks): (String, String) = state
        .with_conn(|c| {
            c.query_row(
                "SELECT subject, subject_tokens FROM emails WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    assert_eq!(subj, "配案清单", "mojibake 应还原为中文主题");
    assert!(toks.contains("配案"), "FTS 分词列应同步重算");
    // 西文 latin1 主题不误改
    state
        .with_conn(|c| {
            c.execute(
                "INSERT INTO emails(direction, folder, status, from_addr, to_addrs, subject,
                                subject_tokens, body_tokens, created_at)
                 VALUES ('in','inbox','received','a@x.cn','b@x.cn','caf\u{e9}','cafe',0,2)",
                [],
            )
            .unwrap();
            Ok::<(), String>(())
        })
        .unwrap();
    let mut c2 = crate::db::open(&dir.join("corpmail.db")).unwrap();
    crate::mail::repair_gbk_subjects(&mut c2).unwrap();
    let s: String = state
        .with_conn(|c| c.query_row("SELECT subject FROM emails WHERE id = 2", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(s, "caf\u{e9}", "西文 latin1 主题不应被误改");
    cleanup(&dir);
}

fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

fn incoming(uid: u32, seen: bool, subject: &str, message_id: &str) -> IncomingMail {
    IncomingMail {
        uidvalidity: 42,
        uid,
        seen,
        internal_date: Some(1_700_000_000),
        message_id: message_id.into(),
        subject: subject.into(),
        from_addr: "boss@x.cn".into(),
        from_name: "部门领导".into(),
        cc_addrs: String::new(),
        to_addrs: "demo@chinatelecom.cn".into(),
        body_text: "请查收本月激励清单。".into(),
        body_kind: "plain".into(),
        body_html: None,
        raw_headers: String::new(),
        attachments: Vec::new(),
        too_large: false,
        placeholder: false,
    }
}

/// 联系人「最近联系」取邮件实际时间（INTERNALDATE），不是入库时刻：
/// 首次收取历史邮件时不得把联系人时间全部写成今天
#[test]
fn store_incoming_uses_mail_date_for_contact_time() {
    let (state, dir) = temp_state("m4-contact-time");
    let mails = vec![incoming(1, false, "时间口径", "<m-time@x.cn>")];
    assert_eq!(store_incoming(&state, &mails).unwrap(), 1);
    let mil = 1_700_000_000_i64;
    let (from_at, to_at): (i64, i64) = state.with_conn(|c| {
        (
            c.query_row(
                "SELECT updated_at FROM contacts WHERE addr = 'boss@x.cn'",
                [],
                |r| r.get(0),
            )
            .unwrap(),
            c.query_row(
                "SELECT updated_at FROM contacts WHERE addr = 'demo@chinatelecom.cn'",
                [],
                |r| r.get(0),
            )
            .unwrap(),
        )
    });
    assert_eq!(from_at, mil, "发件人联系时间应为邮件实际时间");
    assert_eq!(to_at, mil, "收件人联系时间应为邮件实际时间");
    assert_ne!(from_at, now_epoch(), "不得退化为入库时间");
    cleanup(&dir);
}

#[test]
fn store_incoming_dedupes_and_sets_unread() {
    let (state, dir) = temp_state("m4-store");
    let mails = vec![
        incoming(1, false, "激励清单", "<m-1@x.cn>"),
        incoming(2, true, "已读通知", "<m-2@x.cn>"),
        // 同 uid（同 remote_uid）重复：应跳过
        incoming(1, false, "激励清单", "<m-1@x.cn>"),
        // 同 UIDVALIDITY 下另一个 UID 却带同一 message_id：服务器上确实有两份
        // （归档再投/群发副本），按 R22 属合法重复——有 remote_uid 时只按远端键去重
        incoming(9, false, "清单转发", "<m-1@x.cn>"),
    ];
    let added = store_incoming(&state, &mails).unwrap();
    assert_eq!(
        added, 3,
        "只按远端键去重：同 UID 跳过，同 UV 异构 UID 视为两份"
    );
    let rows: Vec<(String, bool, String)> = state.with_conn(|c| {
        c.prepare("SELECT remote_uid, unread = 1, message_id FROM emails ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    });
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].0, "42:1");
    assert!(rows[0].1, "\\Seen 缺失应置未读");
    assert!(!rows[1].1, "含 \\Seen 应置已读");
    assert_eq!(rows[2].0, "42:9", "异构 UID 的同一 message_id 各存一行");
    // FTS 索引同步（分词影子列由触发器搬运；列限定避免正文命中干扰断言）
    let hit: i64 = state.with_conn(|c| {
        c.query_row(
            "SELECT count(*) FROM email_fts WHERE email_fts MATCH 'subject:激励'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(hit, 1, "收件应同步入 FTS 索引");
    // 附件入库（conn 版两级存储路径）
    let with_attach = IncomingMail {
        attachments: vec![IncomingAttach {
            filename: "清单.xlsx".into(),
            mime: "application/vnd.ms-excel".into(),
            data: b"xlsx-bytes".to_vec(),
        }],
        ..incoming(3, false, "带附件来件", "<m-3@x.cn>")
    };
    let added = store_incoming(&state, &[with_attach]).unwrap();
    assert_eq!(added, 1);
    // 按 message_id 取回本次插入的行（前面有多封同 message_id 的合法重复，
    // 自增 id 不再固定为 3）
    let new_id: i64 = state.with_conn(|c| {
        c.query_row(
            "SELECT id FROM emails WHERE message_id = ?1",
            ["<m-3@x.cn>"],
            |r| r.get(0),
        )
        .unwrap()
    });
    let d = get(&state, new_id).unwrap();
    assert_eq!(d.attach_cnt, 1);
    assert_eq!(d.attachments[0].filename, "清单.xlsx");
    cleanup(&dir);
}

#[test]
fn mark_seen_local_and_delegates_to_fetcher() {
    let (state, dir) = temp_state("m4-seen");
    state
        .set_batch(&[
            (keys::RECV_HOST, "imap.test.cn"),
            (keys::RECV_PORT, "993"),
            (keys::ACCOUNT_PREFIX, "demo"),
            (keys::ACCOUNT_DOMAIN, "@chinatelecom.cn"),
        ])
        .unwrap();
    state
        .store_password("demo@chinatelecom.cn", "pw-m4")
        .unwrap();
    let mails = vec![incoming(7, false, "未读来件", "<m-7@x.cn>")];
    store_incoming(&state, &mails).unwrap();
    let fetcher = FakeFetcher::new();
    mark_seen(&state, &fetcher, 1).unwrap();
    let unread: i64 = state.with_conn(|c| {
        c.query_row("SELECT unread FROM emails WHERE id=1", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(unread, 0, "本地应置已读");
    let calls = fetcher.seen_marks.lock().unwrap();
    assert_eq!(calls.len(), 1, "应回写服务器一次");
    assert_eq!(
        (
            calls[0].0.as_str(),
            calls[0].1,
            calls[0].2.as_str(),
            calls[0].3,
            calls[0].4.clone()
        ),
        ("imap.test.cn", 993, "demo@chinatelecom.cn", 42, vec![7u32]),
        "回写参数应来自设置与 remote_uid"
    );
    // 已读后再次调用：本地无变化、不再回写
    drop(calls);
    let fetcher2 = FakeFetcher::new();
    // mark_seen 幂等语义：显式再调仍会尝试回写（服务器对齐），本地不变
    mark_seen(&state, &fetcher2, 1).unwrap();
    assert_eq!(
        fetcher2.seen_marks.lock().unwrap().len(),
        1,
        "重复调用仍对齐服务器"
    );
    // 本地草稿（无 remote_uid）：仅本地，不回写
    let input = crate::mail::DraftInput {
        id: None,
        from_addr: "demo@chinatelecom.cn".into(),
        from_name: "张伟".into(),
        to_addrs: "peer@x.cn".into(),
        cc_addrs: String::new(),
        bcc_addrs: String::new(),
        subject: "本地草稿".into(),
        body_text: "体".into(),
        in_reply_to: None,
        scheduled_at: 0,
    };
    let draft_id = save_draft(&state, &input).unwrap();
    let fetcher3 = FakeFetcher::new();
    mark_seen(&state, &fetcher3, draft_id).unwrap();
    assert_eq!(
        fetcher3.seen_marks.lock().unwrap().len(),
        0,
        "本地邮件不应触发回写"
    );
    state.clear_password("demo@chinatelecom.cn");
    cleanup(&dir);
}

#[test]
fn strip_html_removes_tags_and_decodes_entities() {
    let out = strip_html("<p>月租<b>清单</b>&nbsp;&amp;&nbsp;报表</p>");
    assert_eq!(out, "月租清单 & 报表");
    assert_eq!(strip_html("无标签"), "无标签");
    assert_eq!(strip_html("a & lt"), "a & lt", "未闭合实体原样保留");
}

#[test]
fn imap_since_produces_imap_date_format() {
    let s = imap_since(7);
    // 形如 21-Oct-2026（DD-Mon-YYYY）
    let parts: Vec<&str> = s.split('-').collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0].len(), 2);
    assert_eq!(parts[1].len(), 3, "月份缩写三字母：{s}");
    assert_eq!(parts[2].len(), 4, "年份四位：{s}");
}

/// R20 P2：SINCE 用 UTC + 回退 1 天安全边界，固定 epoch 可测、不依赖机器时区。
/// 2026-11-25T00:30:00Z（UTC 已跨日，东八区仍是 08:30 同日）；
/// 7 天 cutoff = 11-18 00:30Z，再回退 1 天 → SINCE 11-17。
#[test]
fn r20_imap_since_uses_utc_with_safety_margin() {
    // 2026-11-25T00:30:00Z 的 epoch
    let now = 1_795_566_600;
    assert_eq!(imap_since_at(7, now), "17-Nov-2026");
    assert_eq!(imap_since_at(1, now), "23-Nov-2026", "1 天窗口也回退 1 天");
    assert_eq!(imap_since_at(365, now), "24-Nov-2025");
    // 边界月份/年份翻转
    let jan1 = 1_767_225_600; // 2026-01-01T00:00:00Z
    assert_eq!(imap_since_at(1, jan1), "30-Dec-2025");
    // clamp：0/负数按 1 天算（调用方 first_days<=0 走 ALL，不走 SINCE）
    assert_eq!(imap_since_at(0, now), imap_since_at(1, now));
    assert_eq!(imap_since_at(-5, now), imap_since_at(1, now));
    assert_eq!(imap_since_at(1000, now), imap_since_at(365, now));
}

#[test]
fn extract_body_repairs_utf8_mislabeled_as_latin1() {
    // 用户实测场景：研发云平台邮件 UTF-8 正文被网关误标 iso-8859-1，
    // "原文"逐字节解码成 "åŽŸæ–‡"（0x8E→Ž/0x96→– 均为 cp1252 特有映射）
    let body = "欢迎使用研发云平台！·您已被加入项目组，请查收。";
    for cs in ["iso-8859-1", "windows-1252"] {
        let raw = format!("Content-Type: text/plain; charset={cs}\r\n\r\n{body}");
        let mail = mailparse::parse_mail(raw.as_bytes()).unwrap();
        if let Some(p) = find_inline_part(&mail, "text/plain") {
            let d = p.get_body().unwrap_or_default();
            let mangled = d.contains("åŽŸ") || !d.chars().any(is_cjk);
            assert!(mangled, "前提：{cs} 声明下确实产生乱码");
        }
        let (extracted, _) = extract_body(&mail);
        assert_eq!(
            extracted, body,
            "{cs} 误标 UTF-8 应被修复为原文：实际 {extracted}"
        );
    }
}

#[test]
fn extract_body_keeps_correct_utf8_and_gbk_labeled() {
    // 声明正确（utf-8）：回归保护，不改写
    let body = "正常中文正文，标点（），OK。";
    let raw = format!("Content-Type: text/plain; charset=utf-8\r\n\r\n{body}");
    let mail = mailparse::parse_mail(raw.as_bytes()).unwrap();
    let (extracted, _) = extract_body(&mail);
    assert_eq!(extracted, body);

    // 声明 gbk 且实为 GBK 字节：语义结果应是中文（mailparse 直解或兜底解均可）
    let (gbk_bytes, _, _) = encoding_rs::GBK.encode("已按GBK编码的中文正文。");
    let mut raw_gbk = b"Content-Type: text/plain; charset=gbk\r\n\r\n".to_vec();
    raw_gbk.extend_from_slice(&gbk_bytes);
    let mail2 = mailparse::parse_mail(&raw_gbk).unwrap();
    let (extracted2, _) = extract_body(&mail2);
    assert!(
        extracted2.chars().any(is_cjk),
        "GBK 语义正文应解出中文：{extracted2}"
    );
}

/// 用户实测场景（2026-11-09 截图）：正文实为 UTF-8 却被声明为 gb2312/gbk，
/// mailparse 按声明解码出“璇—□”类乱码；应按原始字节直接取 UTF-8 原文
#[test]
fn extract_body_repairs_utf8_mislabeled_as_gbk() {
    let body = "您的申诉已收到，我们正在核实考试记录。";
    for cs in ["gb2312", "gbk", "gb18030"] {
        let raw = format!("Content-Type: text/plain; charset={cs}\r\n\r\n{body}");
        let mail = mailparse::parse_mail(raw.as_bytes()).unwrap();
        // 前提：按声明解码确实产生乱码（不应恰好等于原文）
        let d = find_inline_part(&mail, "text/plain")
            .unwrap()
            .get_body()
            .unwrap_or_default();
        assert_ne!(d, body, "{cs} 声明下原文不应被直接解出：{d}");
        let (extracted, _) = extract_body(&mail);
        assert_eq!(
            extracted, body,
            "{cs} 误标 UTF-8 应按原始字节还原：实际 {extracted}"
        );
    }
}

#[test]
fn extract_body_falls_back_to_gbk_when_charset_undeclared() {
    // 无 charset 头（mailparse 默认 us-ascii）+ GBK 字节：兜底解回中文
    let (gbk_bytes, _, _) = encoding_rs::GBK.encode("无声明场景：中文正文应能显示。");
    let mut raw = b"Content-Type: text/plain\r\n\r\n".to_vec();
    raw.extend_from_slice(&gbk_bytes);
    let mail = mailparse::parse_mail(&raw).unwrap();
    let (extracted, _) = extract_body(&mail);
    assert!(
        extracted.chars().any(is_cjk),
        "未声明 charset 的 GBK 正文应兜底解出中文：{extracted}"
    );
}

#[test]
fn fix_mojibake_does_not_touch_normal_western_text() {
    // 正常西文（cp1252 合法文本）：不含 CJK、逆推非合法 UTF-8 或无 CJK → 不改写
    let french = "Café déjà vu — très bien, ça va.";
    assert_eq!(fix_mojibake(french), None);
    // 纯 ASCII 不处理
    assert_eq!(fix_mojibake("plain ascii text"), None);
    // 已含正常中文不改写
    assert_eq!(fix_mojibake("正常中文 with é"), None);

    // 真 mojibake：手动构造（"原文测试"的 UTF-8 字节按 cp1252 解码后的文本）
    let mangled: String = "原文测试"
        .as_bytes()
        .iter()
        .map(|b| {
            let u = *b as u32;
            if (0x80..=0xFF).contains(&u) {
                // cp1252 逆推区：0x80-0x9F 特有映射 + 0xA0-0xFF 直通
                let bytes = [*b];
                encoding_rs::WINDOWS_1252
                    .decode(&bytes)
                    .0
                    .chars()
                    .next()
                    .unwrap()
            } else {
                char::from(*b)
            }
        })
        .collect();
    assert_eq!(fix_mojibake(&mangled).as_deref(), Some("原文测试"));
}

/// 同一封邮件两个 part 声明不一致：text/plain 是不可逆乱码（修复链路救不回），
/// text/html 正常。正文纯文本须改用 HTML 派生，避免 body_tokens/FTS/转发一起脏。
/// 注：按 R24 的护栏，单个 U+FFFD 不算实锤，这里用 4 个表达"解码已丢字"。
#[test]
fn extract_body_falls_back_to_html_when_plain_is_irreversibly_mojibake() {
    let (mangled, _, _) = encoding_rs::GBK.decode("会议纪要：请查收附件中的季度报表".as_bytes());
    let mangled = format!("{}\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}乱码", mangled);
    let raw = format!(
        "Content-Type: multipart/alternative; boundary=B\r\n\r\n\
         --B\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{mangled}\r\n\
         --B\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>正确的中文正文</p>\r\n\
         --B--\r\n"
    );
    let mail = mailparse::parse_mail(raw.as_bytes()).unwrap();
    let (body, html) = extract_body(&mail);
    assert_eq!(body.trim(), "正确的中文正文", "乱码纯文本应改用 HTML 派生");
    assert!(html.as_deref().unwrap_or("").contains("正确的中文正文"));
}

#[test]
fn extract_body_prefers_plain_and_falls_back_to_html() {
    let plain_mime = b"Content-Type: text/plain; charset=utf-8\r\n\r\nplain content";
    let mail = mailparse::parse_mail(plain_mime).unwrap();
    assert_eq!(extract_body(&mail).0, "plain content");
    let html_mime = b"Content-Type: text/html\r\n\r\n<h1>heading</h1>";
    let mail = mailparse::parse_mail(html_mime).unwrap();
    let (body, html) = extract_body(&mail);
    assert_eq!(body, "heading");
    assert_eq!(html.as_deref(), Some("<h1>heading</h1>"));
    // multipart/alternative：plain 优先
    let mp = b"Content-Type: multipart/alternative; boundary=BOUND\r\n\r\n--BOUND\r\nContent-Type: text/html\r\n\r\n<html>hi</html>\r\n--BOUND\r\nContent-Type: text/plain\r\n\r\nhi plain\r\n--BOUND--\r\n";
    let mail = mailparse::parse_mail(mp).unwrap();
    let (body, html) = extract_body(&mail);
    assert_eq!(body.trim(), "hi plain");
    assert!(
        html.as_deref().unwrap_or("").contains("<html>hi</html>"),
        "HTML 原文应保留（可净化渲染）：{html:?}"
    );
    // 附件识别
    let att = b"Content-Type: multipart/mixed; boundary=B\r\n\r\n--B\r\nContent-Type: text/plain\r\n\r\nbody here\r\n--B\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"data.bin\"\r\n\r\nBINARY\r\n--B--\r\n";
    let mail = mailparse::parse_mail(att).unwrap();
    let attachments = collect_attachments(&mail);
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].filename, "data.bin");
    assert_eq!(attachments[0].data, b"BINARY");
}

#[test]
fn parse_incoming_extracts_headers_and_body() {
    let raw = b"From: =?utf-8?B?6YOo6Zeo6aKG5a+8?=<boss@x.cn>\r\n\
                To: demo@chinatelecom.cn\r\n\
                Subject: =?utf-8?B?5pyI5bqm6YWN5qGI?=\r\n\
                Message-Id: <abc@x.cn>\r\n\
                Content-Type: text/plain\r\n\r\nbody line";
    let mail = parse_incoming(7, 99, false, Some(1234), raw).unwrap();
    assert_eq!(mail.subject, "月度配案");
    assert_eq!(mail.from_addr, "boss@x.cn");
    assert_eq!(mail.body_text, "body line");
    assert_eq!(mail.message_id, "<abc@x.cn>");
    assert!(!mail.seen);
    assert_eq!(mail.uid, 99);
    // A5：原始信头块完整保存（含未解码的 RFC2047 原值），且不污染正文
    assert!(
        mail.raw_headers
            .contains("Subject: =?utf-8?B?5pyI5bqm6YWN5qGI?="),
        "应保存原始信头：{}",
        mail.raw_headers
    );
    assert!(
        !mail.raw_headers.contains("body line"),
        "信头块不应包含正文"
    );
}

/// A5 原始信头提取：CRLF / LF-only / 无空行 / 超长截断
#[test]
fn raw_header_block_handles_line_endings_and_bounds() {
    assert_eq!(
        raw_header_block(b"From: a@x.cn\r\nSubject: hi\r\n\r\nbody"),
        "From: a@x.cn\r\nSubject: hi"
    );
    assert_eq!(
        raw_header_block(b"From: a@x.cn\nSubject: hi\n\nbody"),
        "From: a@x.cn\nSubject: hi"
    );
    // 无空行：整段视为信头
    assert_eq!(raw_header_block(b"From: a@x.cn"), "From: a@x.cn");
    // 超长信头截断到 64KB（防恶意巨型头占用内存/撑爆页面）
    let huge = format!("X-Junk: {}\r\n\r\nbody", "a".repeat(100_000));
    let out = raw_header_block(huge.as_bytes());
    assert_eq!(out.len(), 64 * 1024, "超长信头应截断到 64KB");
}

#[test]
fn parse_incoming_tolerates_malformed_mime() {
    // 模糊面探针：畸形输入不 panic、有界返回（真实邮件网关产物千奇百怪）
    let cases: Vec<Vec<u8>> = vec![
        b"".to_vec(),                                                           // 空报文
        b"\r\n".to_vec(),                                                       // 纯换行
        b"From:".to_vec(),                                                      // 无值头
        b"From: \x80\x81\xff".to_vec(),                                         // 非法 UTF-8 字节
        b"Subject: =?utf-8?B?????=".to_vec(),                                   // 损坏 RFC2047
        b"Subject: =?bogus-charset?Q?x?=".to_vec(),                             // 未知 charset
        b"Content-Type: multipart/mixed; boundary=".to_vec(),                   // 空 boundary
        b"Content-Type: multipart/mixed; boundary=B\r\n\r\n--B\r\n".to_vec(),   // 不闭合 multipart
        b"Content-Type: multipart/mixed\r\n\r\n[no parts]".to_vec(), // 无 boundary 的 multipart
        b"Subject: a\r\n\r\nb\xc3(b\xd1\xff".to_vec(),               // 正文非法 UTF-8
        format!("Subject: {}\r\n\r\nx", "\u{4e00}".repeat(50000)).into_bytes(), // 超长主题
    ];
    for (i, raw) in cases.iter().enumerate() {
        let out = parse_incoming(1, 1, false, Some(1), raw);
        // 允许 None（解析失败跳过）或 Some；断言主题有界
        if let Some(m) = out {
            assert!(m.subject.chars().count() < 100_000, "case {i} 主题超界");
        }
    }
}

#[test]
fn walk_attachments_tolerates_deep_nesting() {
    // 深嵌套 multipart：100 层（真实炸弹邮件结构）。递归 walk_attachments
    // 必须不栈溢出（100 层远低于触发线则通过；真正防线是 IMAP 拉取大小本身）
    let mut raw = String::from("Content-Type: multipart/mixed; boundary=B\r\n\r\n");
    for _ in 0..100 {
        raw.push_str("--B\r\nContent-Type: multipart/mixed; boundary=B\r\n\r\n");
    }
    raw.push_str("--B\r\nContent-Type: text/plain\r\n\r\nhi\r\n--B--\r\n");
    let parsed = mailparse::parse_mail(raw.as_bytes()).unwrap();
    let _ = collect_attachments(&parsed); // 不 panic 即过
}

/// 超大邮件占位：保留信头派生字段（主题/发件人/Message-Id），标记 too_large，
/// 正文为可操作的说明，附件为空
#[test]
fn placeholder_mail_keeps_headers_and_flags_too_large() {
    let header = b"From: =?utf-8?B?6YOo6Zeo6aKG5a+8?=<boss@x.cn>\r\n\
                   To: demo@chinatelecom.cn\r\n\
                   Subject: =?utf-8?B?5pyI5bqm6YWN5qGI?=\r\n\
                   Message-Id: <big@x.cn>\r\n\r\n";
    let m = placeholder_mail(
        42,
        5,
        false,
        Some(1234),
        header,
        120 * 1024 * 1024,
        50 * 1024 * 1024,
    );
    assert!(m.too_large, "超限邮件必须标记");
    assert_eq!(m.subject, "月度配案");
    assert_eq!(m.from_addr, "boss@x.cn");
    assert_eq!(m.message_id, "<big@x.cn>");
    assert!(m.attachments.is_empty(), "超限不下载附件");
    assert!(
        m.body_text.contains("120.0 MB") && m.body_text.contains("50 MB"),
        "正文应说明实际大小与上限：{}",
        m.body_text
    );
    assert!(m.body_text.contains("收件同步"), "正文应给出改法");
    assert_eq!((m.uidvalidity, m.uid), (42, 5));
}

/// 占位邮件入库：too_large 持久化，详情页据此显示提示条
#[test]
fn store_incoming_persists_too_large_flag() {
    let (state, dir) = temp_state("m4-toolarge");
    let mut m = incoming(11, false, "超大附件", "<big-11@x.cn>");
    m.too_large = true;
    m.body_text = "（该邮件约 120.0 MB，超过本地单封收件上限 50 MB…）".into();
    assert_eq!(store_incoming(&state, &[m]).unwrap(), 1);
    let id: i64 = state.with_conn(|c| {
        c.query_row(
            "SELECT id FROM emails WHERE remote_uid = '42:11'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    let d = get(&state, id).unwrap();
    assert!(d.too_large, "详情应带超限标记");
    assert_eq!(d.attach_cnt, 0);
    // 普通邮件不受影响
    let normal = incoming(12, false, "正常邮件", "<n-12@x.cn>");
    store_incoming(&state, &[normal]).unwrap();
    let normal_id: i64 = state.with_conn(|c| {
        c.query_row(
            "SELECT id FROM emails WHERE remote_uid = '42:12'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert!(!get(&state, normal_id).unwrap().too_large);
    cleanup(&dir);
}

/// 空信头占位（服务器对超限邮件未返回 HEADER / 返回空）：
/// 主题必须有可见兜底文案而非空串（mailparse 对空输入返回 Ok 空头，不可依赖 Err 分支）
#[test]
fn placeholder_mail_empty_header_gets_subject_fallback() {
    let m = placeholder_mail(7, 8, false, None, &[], 60 * 1024 * 1024, 50 * 1024 * 1024);
    assert!(
        !m.subject.trim().is_empty(),
        "空信头占位主题不得为空串：{:?}",
        m.subject
    );
    assert!(m.too_large);
    assert!(m.body_text.contains("60.0 MB"));
}

/// run 计划：连续同类归并 + 升序不变量（红线：绝不按类别重排，否则崩溃时
/// 游标越过未拉邮件 = 静默漏信）+ 双阈值断 run + 超限块上限
#[test]
fn plan_runs_merges_same_class_and_preserves_order() {
    use super::{BATCH, FetchRun, OVER_CHUNK, plan_runs};
    let mb = 1024u64 * 1024;
    let max = 50 * mb;

    // 空集
    assert!(plan_runs(&[], &HashMap::new(), max).is_empty());

    // 正常/超限交替：按类别断 run 且全局升序
    let uids = [1u32, 2, 3];
    let mut sizes = HashMap::new();
    sizes.insert(2u32, (60 * mb) as u32);
    let runs = plan_runs(&uids, &sizes, max);
    assert_eq!(
        runs,
        vec![
            FetchRun {
                uids: vec![1],
                over: false
            },
            FetchRun {
                uids: vec![2],
                over: true
            },
            FetchRun {
                uids: vec![3],
                over: false
            },
        ],
        "类别翻转即断 run，顺序不重排"
    );

    // 无大小信息（预检失败）：全部按正常拉取，仅 BATCH 封数兜底
    let uids: Vec<u32> = (1..=60).collect();
    let runs = plan_runs(&uids, &HashMap::new(), max);
    assert_eq!(runs.len(), 3);
    assert!(runs.iter().all(|r| !r.over));
    assert_eq!(runs[0].uids.len(), BATCH);
    assert_eq!(runs[2].uids.len(), 10);

    // 字节预算：已知大小累计超 32MB 即断 run（与 flush 预算同源）
    let uids = [1u32, 2];
    let mut sizes = HashMap::new();
    sizes.insert(1u32, (20 * mb) as u32);
    sizes.insert(2u32, (20 * mb) as u32);
    let runs = plan_runs(&uids, &sizes, 200 * mb);
    assert_eq!(runs.len(), 2, "20+20MB 超 32MB 预算应断开");
    assert!(runs.iter().all(|r| !r.over));

    // 单封大但未超限（max=200MB）：自成一个 run，不把后续邮件拖进同一响应
    let uids = [1u32, 2];
    let mut sizes = HashMap::new();
    sizes.insert(1u32, (100 * mb) as u32);
    sizes.insert(2u32, mb as u32);
    let runs = plan_runs(&uids, &sizes, 200 * mb);
    assert_eq!(runs.len(), 2, "100MB 单封独占一个响应，峰值受控");

    // 全超限：OVER_CHUNK 封一块，不受字节预算约束（只拉信头，代价低）
    let uids: Vec<u32> = (1..=250).collect();
    let mut sizes = HashMap::new();
    for u in &uids {
        sizes.insert(*u, (60 * mb) as u32);
    }
    let runs = plan_runs(&uids, &sizes, max);
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|r| r.over));
    assert_eq!(runs[0].uids.len(), OVER_CHUNK);
    assert_eq!(runs[1].uids.len(), 50);

    // 升序不变量：任意混合输入，拼接全部 run 的 uids == 输入（无重排、无丢失）
    let uids: Vec<u32> = [3, 9, 9, 1, 1, 1, 2, 5].iter().map(|&x| x + 10).collect();
    let mut sizes = HashMap::new();
    for (i, u) in uids.iter().enumerate() {
        if i % 3 == 0 {
            sizes.insert(*u, (60 * mb) as u32);
        }
    }
    let runs = plan_runs(&uids, &sizes, max);
    let flattened: Vec<u32> = runs.iter().flat_map(|r| r.uids.iter().copied()).collect();
    assert_eq!(flattened, uids, "run 划分必须保序保量");
}

#[test]
fn store_incoming_sent_uses_out_folder_and_prefixed_remote_uid() {
    let (state, dir) = temp_state("m4-sent");
    // 发件箱与收件箱的 UIDVALIDITY 独立，v/u 可能完全相同：
    // 前缀 + 独立 folder/status 保证两箱并存不冲突
    let inbox = incoming(1, false, "收件甲", "<a@x.cn>");
    let sent = IncomingMail {
        from_addr: "demo@chinatelecom.cn".into(),
        from_name: "张伟".into(),
        to_addrs: "peer@x.cn".into(),
        ..incoming(1, true, "发件甲", "<b@x.cn>")
    };
    // 目录快照先取：Store 单锁后 with_conn 闭包内再调 data_dir() 会自死锁
    let dir_snapshot = state.data_dir();
    let added = state.with_conn(|conn| {
        let mut n = store_incoming_conn(conn, &dir_snapshot, &[inbox], MailDest::Inbox)?;
        n += store_incoming_conn(conn, &dir_snapshot, &[sent], MailDest::Sent)?;
        Ok::<usize, String>(n)
    });
    assert_eq!(added.unwrap(), 2, "同 v/u 的收件与发件应各自入库");
    let rows: Vec<(String, String, String, String, bool, bool)> = state.with_conn(|c| {
        c.prepare(
            "SELECT remote_uid, direction, folder, status, unread = 1,
                    sent_at IS NOT NULL AND received_at IS NULL
             FROM emails ORDER BY id",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .unwrap()
        .filter_map(Result::ok)
        .collect()
    });
    assert_eq!(rows[0].0, "42:1", "收件 remote_uid 不带前缀");
    assert_eq!(
        (rows[0].1.as_str(), rows[0].2.as_str(), rows[0].3.as_str()),
        ("in", "inbox", "received")
    );
    assert!(rows[0].4, "\\Seen 缺失应未读");
    assert!(!rows[0].5, "收件只写 received_at");
    assert_eq!(rows[1].0, "sent:42:1", "发件 remote_uid 必须带 sent: 前缀");
    assert_eq!(
        (rows[1].1.as_str(), rows[1].2.as_str(), rows[1].3.as_str()),
        ("out", "sent", "sent")
    );
    assert!(!rows[1].4, "发件箱恒已读");
    assert!(rows[1].5, "发件只写 sent_at");
    cleanup(&dir);
}

#[test]
fn store_incoming_dedupes_message_id_within_direction_only() {
    let (state, dir) = temp_state("m4-sent-dedup");
    // 自己发给自己：同一 message_id 会同时落在 Sent 与 Inbox，跨方向不得互吞
    let msg = "<self@chinatelecom.cn>";
    let inbox = IncomingMail {
        from_addr: "demo@chinatelecom.cn".into(),
        to_addrs: "demo@chinatelecom.cn".into(),
        ..incoming(7, false, "自留副本", msg)
    };
    let sent = IncomingMail {
        from_addr: "demo@chinatelecom.cn".into(),
        to_addrs: "demo@chinatelecom.cn".into(),
        ..incoming(7, true, "自留副本", msg)
    };
    let dir_snapshot = state.data_dir();
    let added = state.with_conn(|conn| {
        let mut n = store_incoming_conn(conn, &dir_snapshot, &[inbox], MailDest::Inbox)?;
        n += store_incoming_conn(conn, &dir_snapshot, &[sent], MailDest::Sent)?;
        // 同方向重复：应被去重（收件箱靠消息 id / 发件箱靠前缀 remote_uid）
        let again_in = IncomingMail {
            uid: 8,
            ..incoming(8, false, "自留副本", msg)
        };
        let again_sent = IncomingMail {
            uid: 9,
            ..incoming(9, true, "自留副本", msg)
        };
        n += store_incoming_conn(conn, &dir_snapshot, &[again_in], MailDest::Inbox)?;
        n += store_incoming_conn(conn, &dir_snapshot, &[again_sent], MailDest::Sent)?;
        Ok::<usize, String>(n)
    });
    // 跨方向各存一份（方向不互吞）；同方向的重投在服务器上就是两个 UID，
    // 按 R22「有 remote_uid 时只按远端键去重」各存一行
    assert_eq!(added.unwrap(), 4, "跨方向不互吞，同方向异构 UID 各存一份");
    let dirs: Vec<String> = state.with_conn(|c| {
        c.prepare("SELECT direction FROM emails ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    });
    assert_eq!(
        dirs,
        vec![
            "in".to_string(),
            "out".to_string(),
            "in".to_string(),
            "out".to_string()
        ]
    );
    cleanup(&dir);
}

/// R22 的边界：同一 message_id 的**本地副本**（remote_uid IS NULL，如自己发出的
/// 那封在发件箱里）不重复入库；服务器重编号（UV 变化）时迁移远端键而不是新增行。
#[test]
fn store_incoming_remaps_remote_uid_on_uidvalidity_change() {
    let (state, dir) = temp_state("m4-uv-remap");
    let first = incoming(5, false, "重编号", "<m-uv@x.cn>");
    assert_eq!(store_incoming(&state, &[first]).unwrap(), 1);
    // UIDVALIDITY 从 42 变 7：同一封的 UID 也跟着变（10）→ 迁移，不新增
    let mut again = incoming(10, false, "重编号", "<m-uv@x.cn>");
    again.uidvalidity = 7;
    assert_eq!(
        store_incoming(&state, &[again]).unwrap(),
        0,
        "重编号不得重复入库"
    );
    let (n, remote): (i64, String) = state.with_conn(|c| {
        (
            c.query_row("SELECT count(*) FROM emails", [], |r| r.get(0))
                .unwrap(),
            c.query_row("SELECT remote_uid FROM emails", [], |r| r.get(0))
                .unwrap(),
        )
    });
    assert_eq!(n, 1, "行数不变");
    assert_eq!(remote, "7:10", "远端键迁到新 UIDVALIDITY");
    cleanup(&dir);
}

#[test]
fn decode_mutf7_handles_rfc3501_mailbox_names() {
    // 回归（发件箱同步拉不到）：中文服务器的 LIST 返回 modified UTF-7 名称，
    // 旧实现直接在原始串上找「已发送」永远匹配不上，发件箱被静默跳过
    assert_eq!(decode_mutf7("INBOX"), "INBOX");
    assert_eq!(decode_mutf7("Sent Items"), "Sent Items");
    // 「已发送」的 mUTF-7 编码（RFC 3501 §5.1.3 字母表：, 代替 /）
    assert_eq!(decode_mutf7("&XfJT0ZAB-"), "已发送");
    // 维基已知样例：日本語
    assert_eq!(decode_mutf7("&ZeVnLIqe-"), "日本語");
    // 增补平面字符（代理对）：U+20BB9 → UTF-16 D842 DFB9（32 bit）→
    // 6bit 分组 110110|000100|001011|011111|101110|01+0000 → 2ELfuQ（末组补零）
    assert_eq!(decode_mutf7("&2ELfuQ-"), "\u{20BB9}");
    // &- 转义 = 字面 &
    assert_eq!(decode_mutf7("A&-B"), "A&B");
    // 纯 ASCII 混合
    assert_eq!(
        decode_mutf7("Prefix.&XfJT0ZAB-.Suffix"),
        "Prefix.已发送.Suffix"
    );
    // 非法输入：无结束符的段原样保留，绝不 panic/吞串
    assert_eq!(decode_mutf7("&XfJT0ZAB"), "&XfJT0ZAB");
    assert_eq!(decode_mutf7("尾随&"), "尾随&");
}

/// C2：收件循环把每个 UID 计入 `batch_uids` 并据此推进游标，所以解析失败 /
/// 缺 BODY 的 UID 必须有对应库行，否则这封信永久进不了库且无任何提示。
const RECV_RS: &str = include_str!("../mail/recv.rs");

#[test]
fn unreadable_fetch_keeps_a_placeholder_row() {
    let raw =
        b"Subject: \xe6\xb5\x8b\xe8\xaf\x95\r\nFrom: a@b.com\r\nMessage-ID: <x@y>\r\n\r\nhello";
    // 正常解析：原样入库，不落占位
    let good = parse_incoming(7, 42, false, Some(100), raw).expect("正常邮件可解析");
    let ok = mail_or_placeholder(7, 42, false, Some(100), Some(good), raw);
    assert_eq!(ok.subject, "测试");
    assert!(!ok.too_large);

    // parse_incoming 返回 None（畸形 MIME）：占位保留信头，游标越过也不丢信
    let ph = mail_or_placeholder(7, 43, false, None, None, raw);
    assert_eq!(ph.uid, 43);
    assert_eq!(ph.uidvalidity, 7);
    assert_eq!(ph.message_id, "<x@y>");
    assert_eq!(ph.subject, "测试", "信头仍可用时必须保留主题");
    assert!(ph.body_text.contains("无法解析"));
    assert!(!ph.too_large, "解析失败不是超限，别让用户去调单封上限");
    assert!(ph.attachments.is_empty());

    // FETCH 缺 BODY：同样落占位，主题有兜底
    let no_body = mail_or_placeholder(7, 44, false, None, None, b"");
    assert_eq!(no_body.uid, 44);
    assert!(!no_body.subject.is_empty(), "占位必须有可读主题");
    assert!(no_body.body_text.contains("无法解析"));
}

#[test]
fn uidvalidity_change_does_not_duplicate_mail_without_message_id() {
    // C3：R21 选「message_id 优先」去重，无 ID 邮件整块跳过。UV 变化时
    // 新旧 remote_uid 全不同 → 每封都 INSERT，旧行永久滞留。
    let (state, dir) = temp_state("uv-noid");
    let mk = |uv: u32| IncomingMail {
        uidvalidity: uv,
        uid: 7,
        seen: false,
        internal_date: Some(1_700_000_000),
        message_id: String::new(),
        subject: "系统通知".into(),
        from_addr: "noreply@x.cn".into(),
        from_name: String::new(),
        to_addrs: "demo@x.cn".into(),
        cc_addrs: String::new(),
        body_text: "内容".into(),
        body_kind: "plain".into(),
        body_html: None,
        raw_headers: String::new(),
        attachments: Vec::new(),
        too_large: false,
        placeholder: false,
    };
    assert_eq!(store_incoming(&state, &[mk(1)]).unwrap(), 1, "首封应入库");
    assert_eq!(
        store_incoming(&state, &[mk(2)]).unwrap(),
        0,
        "UV 变化后同一封不得重复入库"
    );
    let (count, remote): (i64, String) = state.with_conn(|c| {
        c.query_row(
            "SELECT count(*), COALESCE(min(remote_uid), '') FROM emails",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(count, 1, "旧行必须被 remap 而不是留着");
    assert_eq!(remote, "2:7", "remote_uid 应迁到新 UV");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fetch_loop_routes_every_returned_uid_through_placeholder_guard() {
    // 行为测试钉住了决策函数，这里钉住循环确实调用它（而不是重写回 eprintln 跳过）
    let body = &RECV_RS[RECV_RS.find("for &uid in &run.uids").unwrap()..];
    let body = &body[..body.find("// 双阈值 flush").unwrap()];
    assert!(
        body.contains("mail_or_placeholder("),
        "普通 FETCH 分支必须经占位决策"
    );
    assert!(!body.contains("无 BODY，跳过"), "缺 BODY 不得再被静默跳过");
}

#[test]
fn fetch_missing_uid_also_drops_placeholder_not_skip() {
    // P1-2：FETCH 完全未返回某 UID 时，仍必须落占位。否则该 UID 计入
    // batch_uids 抬高游标 bmax、却无库行，下一轮增量不再包含它 → 永久漏收
    let body = &RECV_RS[RECV_RS.find("for &uid in &run.uids").unwrap()..];
    let body = &body[..body.find("// 双阈值 flush").unwrap()];
    // 定位 None 兜底分支（在 None if run.over 之后）
    let none_pos = body.rfind("None =>").unwrap();
    let tail = &body[none_pos..];
    assert!(
        tail.contains("placeholder_mail("),
        "服务器未返回的 UID 必须落最小占位，不得静默跳过"
    );
    assert!(
        !tail.contains("跳过"),
        "不得保留旧的静默跳过文案（游标越过即漏收）"
    );
}

#[test]
fn resolve_uids_guards_u32_max_cursor() {
    // P3-1：last.uid= u32::MAX 时 +1 溢出（debug panic / release wrap 空转），
    // 必须用 checked_add 并提前返回等待 UIDVALIDITY 变化
    let body = &RECV_RS[RECV_RS.find("fn resolve_uids").unwrap()..];
    // 用代码行 Ok(uids) 作终点，注释改字不会误伤/误空跑
    let body = &body[..body.find("Ok(uids)").unwrap()];
    assert!(body.contains("checked_add(1)"), "UID 游标 +1 必须防溢出");
    assert!(
        body.contains("return Ok(Vec::new())"),
        "u32::MAX 时应直接返回空、等 UIDVALIDITY 变化"
    );
}

#[test]
fn p43_placeholder_row_is_backfilled_on_refetch() {
    // 复查四 P1-3：占位行已占用 remote_uid，清游标重拉拿到完整正文后
    // 必须回填，不能因去重命中而永远停在占位文案
    let (state, dir) = temp_state("p43-backfill");
    let placeholder = IncomingMail {
        subject: "（邮件内容无法解析）".into(),
        body_text: "（该邮件内容无法解析，或服务器未返回正文，正文与附件未保存。）".into(),
        placeholder: true,
        ..incoming(9, false, "占位", "<p43@x.cn>")
    };
    assert_eq!(store_incoming(&state, &[placeholder]).unwrap(), 1);
    let full = IncomingMail {
        subject: "完整正文已取回".into(),
        body_text: "这才是真正的正文。".into(),
        attachments: vec![IncomingAttach {
            filename: "补回的附件.txt".into(),
            mime: "text/plain".into(),
            data: b"backfilled".to_vec(),
        }],
        ..incoming(9, false, "占位", "<p43@x.cn>")
    };
    // 完整邮件被去重跳过（added=0），但占位行应被就地回填
    assert_eq!(store_incoming(&state, &[full]).unwrap(), 0);
    let rows: Vec<(String, String, i64, i64, i64)> = state.with_conn(|c| {
        c.prepare(
            "SELECT body_text, subject, attach_cnt, placeholder, too_large FROM emails
             WHERE remote_uid = '42:9'",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .unwrap()
        .filter_map(Result::ok)
        .collect()
    });
    assert_eq!(rows.len(), 1, "回填不得新增重复行");
    assert_eq!(rows[0].0, "这才是真正的正文。");
    assert_eq!(rows[0].1, "完整正文已取回");
    assert_eq!(rows[0].2, 1, "附件应随回填落库");
    assert_eq!((rows[0].3, rows[0].4), (0, 0), "占位/超限标记必须清除");
    cleanup(&dir);
}

#[test]
fn p51_normal_body_with_placeholder_prefix_is_not_backfilled() {
    // 复查五 P2-1：正文恰以「（该邮件」开头的正常邮件，旧版 v13 迁移靠前缀
    // 会误标 placeholder=1，重拉时被回填覆盖正文——静默数据损坏。
    // 现在识别需同时命中固定尾部，正常正文不得被改写。
    assert!(!looks_like_placeholder_body("（该邮件我已读，详见附件。这是正常正文。"));
    assert!(looks_like_placeholder_body(
        "（该邮件内容无法解析，或服务器未返回正文，正文与附件未保存。可用网页邮箱查看完整内容。）"
    ));
    assert!(looks_like_placeholder_body(
        "（该邮件约 3.2 MB，超过本地单封收件上限 2.0 MB，正文与附件未下载。）"
    ));

    let (state, dir) = temp_state("p51-normal-prefix");
    // 正常正文（仅前缀相同、无占位尾部）先入库
    let original = incoming(11, false, "（该邮件说明", "<p51@x.cn>");
    let mut original = original;
    original.body_text = "（该邮件我已读，详见附件。这是正常正文，不可被覆盖。".into();
    original.placeholder = true; // 模拟旧库被前缀误标
    assert_eq!(store_incoming(&state, &[original]).unwrap(), 1);
    let changed = IncomingMail {
        subject: "服务器重拉的其它内容".into(),
        body_text: "这是重拉得到的新正文，不应覆盖正常邮件。".into(),
        ..incoming(11, false, "（该邮件说明", "<p51@x.cn>")
    };
    // 去重命中且 placeholder=1，但 WHERE 双保险要求占位尾部，故不回填
    assert_eq!(store_incoming(&state, &[changed]).unwrap(), 0);
    let text: String = state.with_conn(|c| {
        c.query_row(
            "SELECT body_text FROM emails WHERE remote_uid = '42:11'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(text, "（该邮件我已读，详见附件。这是正常正文，不可被覆盖。");
    cleanup(&dir);
}

#[test]
fn p53_backfill_commit_failure_cleans_written_attachments() {
    // 复查五 P3-3：回填事务提交失败必须清理已落盘附件，避免孤儿文件。
    const SRC: &str = include_str!("../mail/recv.rs");
    let at = SRC
        .find("fn backfill_placeholder_conn")
        .expect("回填函数存在");
    let end = SRC[at..]
        .find("\n}\n")
        .map(|p| at + p)
        .unwrap_or(SRC.len());
    let body = &SRC[at..end];
    let commit = body
        .find("tx.commit()")
        .expect("回填须在事务内提交");
    let tail = &body[commit..];
    assert!(
        tail.contains("remove_file(f)"),
        "commit 失败路径也必须清理 written 附件，不留孤儿文件"
    );
    assert_eq!(
        body.matches("remove_file(f)").count(),
        2,
        "写入失败与提交失败两条路径都要清理附件"
    );
}

#[test]
fn p62_placeholder_is_backfilled_when_uidvalidity_changes() {
    // 第六轮 P3-2：UV 变化走 message_id/指纹 remap 路径，只改 remote_uid 不回填
    // 会让占位正文/附件在"重拉成功"后仍缺失。断言 remap 同时回填。
    let (state, dir) = temp_state("p62-uv-backfill");
    let placeholder = IncomingMail {
        subject: "（邮件内容无法解析）".into(),
        body_text: "（该邮件正文与附件未下载。）".into(),
        placeholder: true,
        ..incoming(9, false, "占位", "<p62-uv@x.cn>")
    };
    assert_eq!(store_incoming(&state, &[placeholder]).unwrap(), 1);

    let mut full = IncomingMail {
        subject: "UV 变化后重拉的正文".into(),
        body_text: "真正的正文内容。".into(),
        attachments: vec![IncomingAttach {
            filename: "uv-backfill.txt".into(),
            mime: "text/plain".into(),
            data: b"uv-payload".to_vec(),
        }],
        ..incoming(50, false, "占位", "<p62-uv@x.cn>")
    };
    full.uidvalidity = 43; // 服务器重编号，旧行 remote_uid='42:9'
    // 去重命中 message_id → remap 到 '43:50' → 应就地回填（added=0）
    assert_eq!(store_incoming(&state, &[full]).unwrap(), 0);

    let rows: Vec<(String, String, i64, i64, String)> = state.with_conn(|c| {
        c.prepare(
            "SELECT body_text, subject, attach_cnt, placeholder, remote_uid FROM emails",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
            ))
        })
        .unwrap()
        .filter_map(Result::ok)
        .collect()
    });
    assert_eq!(rows.len(), 1, "回填不得新增重复行");
    assert_eq!(rows[0].0, "真正的正文内容。", "UV 变化路径也必须回填正文");
    assert_eq!(rows[0].1, "UV 变化后重拉的正文");
    assert_eq!(rows[0].2, 1, "附件应随回填落库");
    assert_eq!(rows[0].3, 0, "占位标记必须清除");
    assert_eq!(rows[0].4, "43:50", "remote_uid 应迁到新 UV");
    cleanup(&dir);
}

#[test]
fn p101_incoming_commit_failure_cleans_written_attachments() {
    // 第十轮 P2-1：正常收件入库的 commit 失败也要清 written，与 backfill 同口径。
    // 旧实现只有 Err(stored) 分支清文件，commit 的 `?` 绕过清理留孤儿 .gz。
    const SRC: &str = include_str!("../mail/recv.rs");
    let at = SRC
        .find("fn store_incoming_conn")
        .expect("收件入库函数存在");
    let end = SRC[at..]
        .find("\n}\n")
        .map(|p| at + p)
        .unwrap_or(SRC.len());
    let body = &SRC[at..end];
    // R23 P2：旧断言从首个 tx.commit() 截到函数尾，宽窗口里同时含 commit 失败
    // inspect_err 与末段 Err(err) 两条路径的 remove_file——删掉 inspect_err 里那条
    // 仍绿。收窄到 commit 的 inspect_err 子块内断言，并补两条路径 count==2。
    let commit = body.find("tx.commit()").expect("收件须在事务内提交");
    let map_err = body[commit..]
        .find(".map_err(e)?;")
        .map(|p| commit + p)
        .expect("commit 后须有 map_err 上抛");
    let inspect_block = &body[commit..map_err];
    assert!(
        inspect_block.contains("inspect_err"),
        "commit 失败须走 inspect_err 清理，不能只靠 ? 绕过"
    );
    assert!(
        inspect_block.contains("remove_file(f)"),
        "收件 commit 失败路径也必须清理 written 附件"
    );
    assert_eq!(
        body.matches("remove_file(f)").count(),
        2,
        "写入失败与提交失败两条路径都要清理附件"
    );
}

/// 第十三轮 P1-4：EML 导出/Gmail 的双写形态 `filename="____.txt";
/// filename*=UTF-8''%E6%98%8E%E7%BB%86.txt` 必须还原中文名。
#[test]
fn r134_rfc2231_filename_star_wins_over_ascii_fallback() {
    let raw = b"From: a@x.cn\r\nSubject: s\r\nContent-Type: application/octet-stream\r\n\
                Content-Disposition: attachment; filename=\"____.txt\"; \
                filename*=UTF-8''%E6%98%8E%E7%BB%86.txt\r\n\r\nDATA";
    let mail = parse_incoming(1, 1, false, Some(1), raw).unwrap();
    assert_eq!(mail.attachments.len(), 1);
    assert_eq!(mail.attachments[0].filename, "明细.txt", "双写须优先扩展参数");
}

/// R32 P2：ASCII 回退名 + RFC2231 continuation 段并存时须还原中文名。
/// mailparse 0.18 不合并段（普通 filename 在场），项目此前也无 continuation 解码。
#[test]
fn r32_rfc2231_continuation_wins_over_ascii_fallback() {
    let raw = b"From: a@x.cn\r\nSubject: s\r\nContent-Type: application/octet-stream\r\n\
                Content-Disposition: attachment; filename=\"report.pdf\"; \
                filename*0*=utf-8''%E9%A1%B9%E7%9B%AE; \
                filename*1*=%E6%8A%A5%E5%91%8A.pdf\r\n\r\nDATA";
    let mail = parse_incoming(1, 1, false, Some(1), raw).unwrap();
    assert_eq!(mail.attachments.len(), 1);
    assert_eq!(mail.attachments[0].filename, "项目报告.pdf", "continuation 须优先于 ASCII 回退名");
}

/// R32 P2：UTF-8 字节被切断在两段之间，须先拼百分号串再一次解码。
#[test]
fn r32_rfc2231_continuation_split_multibyte_char() {
    // 「项目」的 UTF-8 = E9 A1 B9 E7 9B AE；在 A1|B9 之间切断
    let raw = b"From: a@x.cn\r\nSubject: s\r\nContent-Type: application/octet-stream\r\n\
                Content-Disposition: attachment; filename=\"x.bin\"; \
                filename*0*=utf-8''%E9%A1; \
                filename*1*=%B9%E7%9B%AE.txt\r\n\r\nDATA";
    let mail = parse_incoming(1, 2, false, Some(1), raw).unwrap();
    assert_eq!(mail.attachments.len(), 1);
    assert_eq!(mail.attachments[0].filename, "项目.txt", "跨段字节须先拼再解码");
}

/// 第十三轮 P1-2/P1-3：传输编码损坏时正文/附件不得静默消失。
#[test]
fn r132_broken_transfer_encoding_keeps_body_and_attachment() {
    let raw = b"From: a@x.cn\r\nSubject: s\r\n\
                Content-Type: multipart/mixed; boundary=BOUND\r\n\r\n\
                --BOUND\r\nContent-Type: text/plain; charset=utf-8\r\n\
                Content-Transfer-Encoding: base64\r\n\r\n5Lya6K6uQQ\r\n\
                --BOUND\r\nContent-Type: application/octet-stream\r\n\
                Content-Disposition: attachment; filename=\"bad.bin\"\r\n\
                Content-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQKh!!!\r\n\
                --BOUND--\r\n";
    let mail = parse_incoming(1, 2, false, Some(1), raw).unwrap();
    assert!(!mail.body_text.is_empty(), "损坏 base64 正文不得变空串");
    assert_eq!(mail.attachments.len(), 1, "损坏 base64 附件不得静默丢弃");
    assert_eq!(mail.attachments[0].filename, "bad.bin");
}

#[test]
fn r24_inline_cid_images_replaces_img_src_with_data_url() {
    // R24 D5：multipart/related 里带 Content-ID 的 inline 图须在净化前替换为
    // data:image/*;base64，详情页才能显示；无 cid 的正文零改动。
    let raw = concat!(
        "From: a@x.cn\r\nTo: b@y.cn\r\nSubject: cid\r\n",
        "Content-Type: multipart/related; boundary=\"B\"\r\n\r\n",
        "--B\r\nContent-Type: text/html; charset=utf-8\r\n\r\n",
        "<img src=\"cid:logo@x\">\r\n",
        "--B\r\nContent-Type: image/png\r\nContent-ID: <logo@x>\r\n",
        "Content-Transfer-Encoding: base64\r\n\r\n",
        "iVBORw0KGgo=\r\n",
        "--B--\r\n"
    );
    let mail = mailparse::parse_mail(raw.as_bytes()).unwrap();
    let html = r#"<img src="cid:logo@x">"#;
    let inlined = inline_cid_images(html, &mail);
    assert!(
        inlined.contains("data:image/png;base64,"),
        "cid 图须内联为 data URL：{inlined}"
    );
    assert!(!inlined.contains("cid:logo@x"), "cid 引用须被替换：{inlined}");
    // 净化后 data URL 仍保留（sanitize_html 的 img src 白名单）
    let clean = sanitize_html(&inlined);
    assert!(
        clean.contains("data:image/png;base64,"),
        "净化后 data:image 须保留：{clean}"
    );
    // 无 cid 的正文原样返回
    let plain = r#"<img src="https://x.cn/a.png">"#;
    assert_eq!(inline_cid_images(plain, &mail), plain, "无 cid 引用不得改动");
    // 集成护栏：parse_incoming 必须在净化前调用 helper。只测 helper 本身，
    // 删掉调用点仍全绿（变异验证已证明），故补端到端解析断言。
    let parsed = parse_incoming(1, 2, false, Some(1), raw.as_bytes()).unwrap();
    let parsed_html = parsed.body_html.unwrap_or_default();
    assert!(
        parsed_html.contains("data:image/png;base64,"),
        "收件解析后的 HTML 必须含内联 data URL：{parsed_html}"
    );
    assert!(!parsed_html.contains("cid:logo@x"), "解析后不得残留 cid 引用");
}

#[test]
fn r33_cid_inline_uses_real_mime_and_skips_non_whitelisted() {
    // R33 P2：内联图 MIME 必须与 inline_image_mime 白名单同口径。旧实现
    // 把 avif/bmp 硬编码成 image/jpeg（必破图），svg 也被当图内联（XSS 面）。
    let raw = concat!(
        "From: a@x.cn\r\nTo: b@y.cn\r\nSubject: cid-mime\r\n",
        "Content-Type: multipart/related; boundary=\"B\"\r\n\r\n",
        "--B\r\nContent-Type: text/html; charset=utf-8\r\n\r\n",
        "<img src=\"cid:avif@x\"><img src=\"cid:bmp@x\"><img src=\"cid:svg@x\">\r\n",
        "--B\r\nContent-Type: image/avif\r\nContent-ID: <avif@x>\r\n",
        "Content-Transfer-Encoding: base64\r\n\r\nAAAA\r\n",
        "--B\r\nContent-Type: image/bmp\r\nContent-ID: <bmp@x>\r\n",
        "Content-Transfer-Encoding: base64\r\n\r\nAAAA\r\n",
        "--B\r\nContent-Type: image/svg+xml\r\nContent-ID: <svg@x>\r\n",
        "Content-Transfer-Encoding: base64\r\n\r\nAAAA\r\n",
        "--B--\r\n"
    );
    let mail = mailparse::parse_mail(raw.as_bytes()).unwrap();
    let html = r#"<img src="cid:avif@x"><img src="cid:bmp@x"><img src="cid:svg@x">"#;
    let out = inline_cid_images(html, &mail);
    assert!(out.contains("data:image/avif;base64,"), "AVIF 用真实 MIME：{out}");
    assert!(out.contains("data:image/bmp;base64,"), "BMP 用真实 MIME：{out}");
    assert!(!out.contains("image/jpeg"), "不得再硬编码 JPEG：{out}");
    assert!(out.contains("cid:svg@x"), "非白名单类型保留 cid 引用：{out}");
    // 端到端：parse_incoming 必须调用同一 helper
    let parsed = parse_incoming(1, 2, false, Some(1), raw.as_bytes()).unwrap();
    let body = parsed.body_html.unwrap_or_default();
    assert!(body.contains("data:image/avif;base64,"), "收件解析后的 AVIF 必须内联：{body}");
}

#[test]
fn r33_cid_inline_accepts_uppercase_and_unquoted_src() {
    // R33 P2：HTML 属性名大小写不敏感、属性值可无引号；旧实现的字面
    // `src="cid:x"` 匹配对这两种合法写法零命中，WebView 里直接破图。
    let raw = concat!(
        "From: a@x.cn\r\nTo: b@y.cn\r\nSubject: cid-src\r\n",
        "Content-Type: multipart/related; boundary=\"B\"\r\n\r\n",
        "--B\r\nContent-Type: text/html; charset=utf-8\r\n\r\n",
        "<img src=\"cid:logo@x\">\r\n",
        "--B\r\nContent-Type: image/png\r\nContent-ID: <logo@x>\r\n",
        "Content-Transfer-Encoding: base64\r\n\r\n",
        "iVBORw0KGgo=\r\n",
        "--B--\r\n"
    );
    let mail = mailparse::parse_mail(raw.as_bytes()).unwrap();
    for html in [
        r#"<IMG SRC="cid:logo@x">"#,
        r#"<img src=cid:logo@x>"#,
        r#"<img src='cid:logo@x' alt="x">"#,
        r#"<img alt="x" SRC = cid:logo@x />"#,
        // R34：引号内含 `>` 曾让标签定位提前截断，src 漏替换
        r#"<img alt="a>b" src="cid:logo@x">"#,
        r#"<IMG alt='a>b' SRC=cid:logo@x>"#,
        // R34：`<image>` 是 `<img>` 的 legacy alias
        r#"<image src="cid:logo@x">"#,
    ] {
        let out = inline_cid_images(html, &mail);
        assert!(
            out.contains("data:image/png;base64,") && !out.contains("cid:logo@x"),
            "合法 src 写法必须内联：{html} → {out}"
        );
    }
    // 只改 img 标签，正文里出现的同形文本不动
    let plain = r#"<p>src=cid:logo@x</p>"#;
    assert_eq!(inline_cid_images(plain, &mail), plain, "不得改正文普通文本");
    // R35：helper 改完还要经 sanitize_html；若 html5ever 不把 `<image>`
    // 规范化成 `<img>` 而是整个剥掉，上面的修复对用户就是无效的。
    let image_raw = raw.replace("<img ", "<image ");
    let parsed = parse_incoming(1, 2, false, Some(1), image_raw.as_bytes()).unwrap();
    let body = parsed.body_html.unwrap_or_default();
    assert!(
        body.contains("data:image/png;base64,"),
        "`<image>` 内联图经净化后仍须保留：{body}"
    );
}

#[test]
fn r24_cid_inline_keeps_raw_bytes_when_transfer_encoding_broken() {
    // 独立复审 P2：传输编码损坏时 unwrap_or_default() 会把内嵌图静默丢弃。
    // 与正文同口径保留未解码原始字节，至少让 <img> 有内容可显示。
    let raw = concat!(
        "From: a@x.cn\r\nTo: b@y.cn\r\nSubject: cid-broken\r\n",
        "Content-Type: multipart/related; boundary=\"B\"\r\n\r\n",
        "--B\r\nContent-Type: text/html; charset=utf-8\r\n\r\n",
        "<img src=\"cid:bad@x\">\r\n",
        "--B\r\nContent-Type: image/png\r\nContent-ID: <bad@x>\r\n",
        "Content-Transfer-Encoding: base64\r\n\r\n",
        "@@@@not-base64@@@@\r\n",
        "--B--\r\n"
    );
    let mail = mailparse::parse_mail(raw.as_bytes()).unwrap();
    let out = inline_cid_images(r#"<img src="cid:bad@x">"#, &mail);
    assert!(
        out.contains("data:image/png;base64,") && !out.contains("cid:bad@x"),
        "损坏传输编码也必须生成 data URL：{out}"
    );
}

#[test]
fn r39_cid_src_with_multibyte_attr_no_panic() {
    // R39 P1：img 属性值含 emoji/中文时，`replace_src_in_tag` 旧实现用
    // `&lower[i..i+3]`（str 字节切片）比较 "src"，i 落在 4 字节字符首字节
    // 时 i+3 不是 char boundary → panic，收件解析线程中断 → 同一封邮件每轮
    // 重拉都 panic = 远程永久阻断收信。改用 as_bytes() 比较后必须全程无 panic，
    // 且 cid 正确内联。
    let raw = concat!(
        "From: a@x.cn\r\nTo: b@y.cn\r\nSubject: cid-unicode\r\n",
        "Content-Type: multipart/related; boundary=\"B\"\r\n\r\n",
        "--B\r\nContent-Type: text/html; charset=utf-8\r\n\r\n",
        "<img alt=\"a \u{1f600}x\" src=\"cid:logo@x\">\r\n",
        "--B\r\nContent-Type: image/png\r\nContent-ID: <logo@x>\r\n",
        "Content-Transfer-Encoding: base64\r\n\r\n",
        "iVBORw0KGgo=\r\n",
        "--B--\r\n"
    );
    let outcome = std::panic::catch_unwind(|| {
        parse_incoming(1, 1, false, Some(1), raw.as_bytes())
    });
    let mail = outcome.expect("含 emoji 属性的 cid 图不得 panic");
    let mail = mail.expect("邮件解析必须成功");
    let html = mail.body_html.unwrap_or_default();
    assert!(html.contains("data:image/png;base64,"), "cid 仍须内联：{html}");
    assert!(!html.contains("cid:logo@x"), "cid 引用须被替换：{html}");
    assert!(html.contains("\u{1f600}"), "非 ASCII 属性值须原样保留：{html}");

    // 无引号属性值含 2 字节字符 + 多字节字符的可边界组合
    let plain = r#"<img title=é中 src=cid:logo@x>"#;
    let parsed = mailparse::parse_mail(raw.as_bytes()).unwrap();
    let out = std::panic::catch_unwind(|| inline_cid_images(plain, &parsed))
        .expect("多字节属性值不得 panic");
    assert!(out.contains("data:image/png;base64,"), "无引号属性也须内联：{out}");
}

/// R39 P2：普通（非 extended）continuation 的值里字面单引号合法。
/// `filename*0=Bob's report` 曾被误判成 charset'lang'value 前缀，首段内容
/// 整个丢弃，只剩 `.pdf`。只有带 `*` 的 extended 段才允许 charset 前缀。
#[test]
fn r39_rfc2231_plain_continuation_literal_apostrophe() {
    let raw = b"From: a@x.cn\r\nSubject: s\r\nContent-Type: application/octet-stream\r\n\
                Content-Disposition: attachment; filename=\"x.pdf\"; \
                filename*0=Bob's report; \
                filename*1=.pdf\r\n\r\nDATA";
    let mail = parse_incoming(1, 3, false, Some(1), raw).unwrap();
    assert_eq!(mail.attachments.len(), 1);
    assert_eq!(
        mail.attachments[0].filename, "Bob's report.pdf",
        "普通 continuation 的单引号须原样保留，不得当作 charset 分隔符"
    );
}

/// R39 P3：相邻 encoded-word 之间的 U+3000/NBSP 不是 LWS，须原样保留。
/// R38 的空白保留逻辑被 `!trimmed.starts_with("=?")` 整段跳过，导致
/// `你　好` 变成 `你好`。
#[test]
fn r39_adjacent_encoded_words_unicode_space_preserved() {
    // 直接驱动 decode_adjacent_encoded_words：parse_incoming 的 mailparse
    // get_value_raw 会先处理头字节，走不到这里的相邻词分支。
    // 你 = 5L2g=；好 = 5aW9=；中间 U+3000 = E3 80 80（非 LWS，须保留）
    let raw = b"=?UTF-8?B?5L2g?=\xE3\x80\x80=?UTF-8?B?5aW9?=".to_vec();
    let out = decode_adjacent_encoded_words(&raw)
        .expect("相邻 encoded-word 须走合并解码路径");
    assert_eq!(out, "你\u{3000}好", "相邻词之间的全角空格须原样保留：{out:?}");

    // 对照：ASCII 空格属 RFC 允许的 LWS，可忽略
    let raw_ascii = b"=?UTF-8?B?5L2g?= =?UTF-8?B?5aW9?=".to_vec();
    let out_ascii = decode_adjacent_encoded_words(&raw_ascii)
        .expect("ASCII LWS 相邻词也须走合并路径");
    assert_eq!(out_ascii, "你好", "ASCII LWS 可忽略：{out_ascii:?}");
}

/// R41 P2：单个畸形 encoded-word 不得否决整头。此前 decode_part 的 `?`
/// 会让整函数返回 None，跨字节切分的 UTF-8 主题因尾部一个坏 base64 词
/// 整头回退 mailparse，退化为 U+FFFD 乱码。
#[test]
fn r41_malformed_encoded_word_keeps_good_prefix() {
    // 你 = E4 BD A0 + E5（5L2g5Q==），好 = A5 BD（pb0=），第三词 base64 非法
    let raw = b"=?UTF-8?B?5L2g5Q==?= =?UTF-8?B?pb0=?= =?GBK?B?!!?=".to_vec();
    let out = decode_adjacent_encoded_words(&raw)
        .expect("前两个好词须成功合并，坏词只做字面保留");
    // 坏词前的 ASCII LWS 按 RFC2047 相邻词规则忽略，坏词本身字面保留；
    // 关键是好词已成功合并，不再退化为整头 U+FFFD。
    assert_eq!(out, "你好=?GBK?B?!!?=", "坏词不得污染已解码前缀：{out:?}");
    assert!(!out.contains('\u{FFFD}'), "不得出现替换符：{out:?}");
}

/// R42 P3：坏词夹在跨字节切分的 UTF-8 词组之间时，当前组字节本来就不完整
/// （"你" + "好"首字节在前半、剩余字节在后半）。R41 的坏词分支用
/// `decode_payload(...)?` 结算未完成组必然 had_errors → 整头 None →
/// mailparse 逐词解成 U+FFFD。R42 改为损失性保留：能解就解，不能解就把
/// 原始字节重建 encoded-word 字面，坏词与后续词都不被否决。
#[test]
fn r42_malformed_word_between_split_utf8_words_keeps_header() {
    let raw = b"=?UTF-8?B?5L2g5Q==?= =?GBK?B?!!?= =?UTF-8?B?pb0=?=".to_vec();
    let out = decode_adjacent_encoded_words(&raw)
        .expect("坏词夹在跨字节词组之间也不得否决整头");
    assert!(out.contains("=?GBK?B?!!?="), "坏词须字面保留：{out:?}");
    assert!(!out.contains('\u{FFFD}'), "不得回退乱码：{out:?}");
    // 半截字节组也须原样保留，不能丢内容
    assert!(out.contains("5L2g5Q=="), "前半字节组须字面保留：{out:?}");
    assert!(out.contains("pb0="), "后半字节组须字面保留：{out:?}");
}
