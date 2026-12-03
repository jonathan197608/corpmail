//! IMAP 收件子模块（M4，设计 §6.1/§6.2）
//!
//! RealFetcher：连接 → SELECT INBOX → 增量 UID 搜索（uid+1:* 续拉，空命中 SINCE 兜底）
//! → 大小预检 → 分 run FETCH（连续同类 UID 归并，一条命令拉一塊；超限只拉信头）
//! → mailparse 解析（编码修复：latin1/cp1252 误标 mojibake 逆推 + GBK 兜底）。
//! 入库 store_incoming_conn：每封一事务（正文行 + 附件原子提交），remote_uid/message_id 双去重。
//!
//! 收敛：`fetch_batched` 是**唯一**拉取实现，trait 的 `fetch` 只是把批次收集成整包
//! （旧实现两处各写一遍搜索/拉取/解析，任何修复都要改两次，已出现过漂移）。

use super::{
    AppState, AttachCtx, attach_root_of, e, inline_limit_conn, insert_attachment, is_cjk,
    looks_mojibake, mark_read, month_dir_conn, now_epoch, safe_filename, sanitize_html, strip_html,
    sync_attach_stats, thread_key_of, tokenize,
};
use crate::net::TlsMode;
use rusqlite::OptionalExtension;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 单批拉取封数上限
const BATCH: usize = 25;

/// 单批累计原始字节上限（超出即提前 flush）：整封 + 附件 + gzip 副本同时驻留内存，
/// 只按封数分批时 25 封 × 25MB 仍可达 600MB 级峰值（审计批 0+2）
const BATCH_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// 大小预检的 UID 分块：一条 FETCH 命令里塞几千个 UID 会撞服务器命令行长度上限
const SIZE_CHECK_CHUNK: usize = 200;

/// 已读回写的 UID 分块（单条 STORE 命令的 UID 集合上限）
const SEEN_CHUNK: usize = 200;

/// UIDVALIDITY 变化时的固定错误前缀（worker 据此决定"清标志放弃"而非重试）
pub const ERR_UIDVALIDITY_CHANGED: &str = "邮箱 UID 已重排";

/// 一次网络往返要拉的连续同类 UID 块（over = 超限只拉信头）
#[derive(Debug, PartialEq, Eq)]
struct FetchRun {
    uids: Vec<u32>,
    over: bool,
}

/// 超限 run 的块大小（只拉 HEADER，代价低，不受字节预算约束）
const OVER_CHUNK: usize = 200;

/// 计划拉取 run（纯函数，单测覆盖）。逐条 FETCH（每封一次往返）在大邮箱首拉时
/// 是万次 RTT 级，这里把**连续同类**的 UID 归并成一个 run、一条命令拉完：
/// - 全局升序不变量（红线）：只做"连续同类归并"，绝不按类别重排。若拆成
///   "先全部正常、再全部超限"两个列表，崩溃时游标已推到大 UID，夹在中间
///   未拉的邮件会被增量续拉永久跳过（静默漏信）
/// - 正常 run 双阈值：≤BATCH 封且已知累计字节 ≤BATCH_MAX_BYTES（与 flush
///   预算同源，单次响应体驻留内存的峰值不劣化）；大小未知时仅按封数兜底
/// - 超限判定完全来自 prefetch_sizes 预检；预检失败不会走到这里（整轮已失败）
fn plan_runs(uids: &[u32], sizes: &HashMap<u32, u32>, max_mail_bytes: u64) -> Vec<FetchRun> {
    let mut runs: Vec<FetchRun> = Vec::new();
    let mut run_uids: Vec<u32> = Vec::new();
    let mut run_over: Option<bool> = None;
    let mut run_bytes = 0u64;
    for &uid in uids {
        let over = sizes
            .get(&uid)
            .is_some_and(|&s| u64::from(s) > max_mail_bytes);
        let size = sizes.get(&uid).copied().map(u64::from).unwrap_or(0);
        let switch = run_over != Some(over);
        let full = match run_over {
            None => false,
            Some(true) => run_uids.len() >= OVER_CHUNK,
            Some(false) => {
                run_uids.len() >= BATCH || (size > 0 && run_bytes + size > BATCH_MAX_BYTES)
            }
        };
        if run_over.is_some() && (switch || full) {
            runs.push(FetchRun {
                uids: std::mem::take(&mut run_uids),
                over: run_over.unwrap_or(false),
            });
            run_bytes = 0;
        }
        run_over = Some(over);
        run_uids.push(uid);
        if !over {
            run_bytes += size;
        }
    }
    if !run_uids.is_empty() {
        runs.push(FetchRun {
            uids: run_uids,
            over: run_over.unwrap_or(false),
        });
    }
    runs
}

/// 收件附件（内存字节；来自 MIME 解析）
#[derive(Clone)]
pub struct IncomingAttach {
    pub filename: String,
    pub mime: String,
    pub data: Vec<u8>,
}

/// 收件结果单封形态（fetcher 返回；入库走 store_incoming）
#[derive(Clone)]
pub struct IncomingMail {
    pub uidvalidity: u32,
    pub uid: u32,
    /// 未含 \Seen 则置未读（§6.1）
    pub seen: bool,
    pub internal_date: Option<i64>,
    pub message_id: String,
    pub subject: String,
    pub from_addr: String,
    pub from_name: String,
    pub to_addrs: String,
    /// 抄送地址（逗号分隔纯地址；联系人采集用）
    pub cc_addrs: String,
    pub body_text: String,
    pub body_kind: String,
    /// 净化后的 HTML 正文（None = 无 HTML 版式，详情页回退纯文本）
    pub body_html: Option<String>,
    /// 原始信头（A5）：首个空行前的 RFC 5322 头块，UTF-8 lossy + 64KB 上限。
    /// 源码页排查投递/编码问题用；空串 = 无（解析失败或旧版本行）。
    pub raw_headers: String,
    pub attachments: Vec<IncomingAttach>,
    /// 超过单封上限：只拉了信头，正文/附件未下载（正文为占位说明）
    pub too_large: bool,
    /// 占位行（超限 / FETCH 漏 UID / 解析失败）：重拉命中 remote_uid 时应回填而非跳过
    pub placeholder: bool,
}

/// 收件游标（settings 的 last_uidvalidity/last_uid 快照）
#[derive(Default, Clone, Copy)]
pub struct LastCursor {
    pub uidvalidity: u32,
    pub uid: u32,
}

/// 同步目标邮箱：收件箱 / 已发送（发件箱先同步，见 fetch_round）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailDest {
    Inbox,
    Sent,
}

impl MailDest {
    /// 状态片段展示用的阶段标识（收件箱/发件箱同步进度文案）
    pub fn phase_str(self) -> &'static str {
        match self {
            MailDest::Inbox => "inbox",
            MailDest::Sent => "sent",
        }
    }
}

/// 一轮收件结果（游标推进依据 = 搜索层 max_uid，解析失败/入库去重不阻塞游标）
#[allow(dead_code)] // 供单测 MockFetcher 的 fetch 实现；生产走 fetch_batched 分批路径
pub struct FetchOutcome {
    /// 服务器 INBOX 的 UIDVALIDITY（空轮也记录，防 uidvalidity 变化后误判）
    pub uidvalidity: u32,
    /// 本轮 UID SEARCH 命中的最大 UID（0 = 空轮，游标保持）
    pub max_uid: u32,
    /// 解析成功的待入库邮件
    pub mails: Vec<IncomingMail>,
}

/// IMAP 通道注入点（生产 imap crate + mailparse；单测注入假实现，与 MailSender 同模式）
pub trait MailFetcher {
    /// 增量拉取：last.uid > 0 且 uidvalidity 未变时从 uid+1 续拉；
    /// uidvalidity 变化或首次按 SINCE 范围（设计 §6.1：提示全量重拉由调用方清理语义）
    #[allow(dead_code)] // 生产 fetch_round 走 RealFetcher::fetch_batched；trait 保留供单测注入
    #[allow(clippy::too_many_arguments)]
    fn fetch(
        &self,
        host: &str,
        port: u16,
        mode: TlsMode,
        account: &str,
        password: &str,
        first_days: i64,
        last: LastCursor,
        max_mail_bytes: u64,
    ) -> Result<FetchOutcome, String>;

    /// 服务器未读回写（SELECT 校验 uidvalidity 后 STORE +Flags \Seen）
    #[allow(clippy::too_many_arguments)]
    fn mark_seen(
        &self,
        host: &str,
        port: u16,
        mode: TlsMode,
        account: &str,
        password: &str,
        uidvalidity: u32,
        uid: u32,
    ) -> Result<(), String> {
        self.mark_seen_batch(host, port, mode, account, password, uidvalidity, &[uid])
    }

    /// 批量已读回写：单次连接、单条命令覆盖多个 UID（合并窗口，避免 N 次登录）
    #[allow(clippy::too_many_arguments)]
    fn mark_seen_batch(
        &self,
        host: &str,
        port: u16,
        mode: TlsMode,
        account: &str,
        password: &str,
        uidvalidity: u32,
        uids: &[u32],
    ) -> Result<(), String>;
}

/// 生产实现：imap 3.0.0-alpha.15 + mailparse 0.18（MIME 解析，spike 已验证）
pub struct RealFetcher;

/// 首拉范围 UID 搜索（fetch_batched 用；C3 惰性化：仅在无游标首拉、
/// 或增量命中为空需窗口兜底比对时才调用，不占用常规增量轮）。
/// C1：uid_search 返回 HashSet（哈希迭代无序）；调用方必须对结果升序排序，
/// 否则断点游标会越过未入库邮件造成永久漏信。
fn first_pull_search<T: std::io::Read + std::io::Write>(
    sess: &mut imap::Session<T>,
    first_days: i64,
) -> Result<Vec<u32>, String> {
    if first_days <= 0 {
        sess.uid_search("ALL")
            .map_err(|e| format!("检索全部邮件失败：{e}"))
            .map(|s| s.into_iter().collect())
    } else {
        let since = imap_since(first_days);
        sess.uid_search(format!("SINCE {since}"))
            .map_err(|e| format!("检索新邮件失败：{e}"))
            .map(|s| s.into_iter().collect())
    }
}

/// 本轮要拉的 UID 列表（fetch_batched 唯一实现）：
/// 增量优先（C3）——命中 0 封不再回退全窗正文重拉，仅以首拉范围做 UID 级比对
/// 兜底：个别服务器对 N:* 范围有 quirk，若窗口内确有游标之上的新 UID（增量漏报）
/// 则精确补拉这些；全部不大于游标 = 真无新邮件，零正文拉取。
/// C1：结果必须升序（uid_search 返回无序 HashSet），断点游标才只会越过连续已入库前缀。
fn resolve_uids<T: std::io::Read + std::io::Write>(
    sess: &mut imap::Session<T>,
    first_days: i64,
    last: LastCursor,
    uidvalidity: u32,
) -> Result<Vec<u32>, String> {
    let mut uids: Vec<u32> = if last.uid > 0 && last.uidvalidity == uidvalidity {
        // P3-1：u32::MAX 是 IMAP UID 类型上界，+1 在 debug 溢出 panic、
        // release wrap 成 0 导致 "0:*" 搜索全被 `> last.uid` 滤掉、空转。
        // 此处 UID 空间已耗尽，等服务器 UIDVALIDITY 变化触发全量重拉即可
        let Some(next_uid) = last.uid.checked_add(1) else {
            eprintln!("[recv] UID 游标已达 u32::MAX，等待 UIDVALIDITY 变化触发重拉");
            return Ok(Vec::new());
        };
        let inc: Vec<u32> = sess
            .uid_search(format!("{}:*", next_uid))
            .map_err(|e| format!("检索新邮件失败：{e}"))?
            .into_iter()
            .filter(|u| *u > last.uid)
            .collect();
        if inc.is_empty() {
            first_pull_search(sess, first_days)?
                .into_iter()
                .filter(|u| *u > last.uid)
                .collect()
        } else {
            inc
        }
    } else {
        first_pull_search(sess, first_days)?
    };
    uids.sort_unstable();
    Ok(uids)
}

/// 发现服务器的「已发送」邮箱（发件箱同步目标）。
///
/// 本 imap 版本未导出 LIST 的特殊用途属性（\Sent），按常见命名启发式：
/// 优先全名精确匹配（Sent/Sent Items/Sent Messages/Sent Mail/已发送/已发送邮件/发件箱），
/// 其次名称包含 "sent"（ASCII）或 "已发送"/"发件"。找不到返回 None（跳过该阶段）。
///
/// 邮箱名解码：RFC 3501 规定 LIST 返回非 ASCII 名称须用 modified UTF-7 编码
/// （如「已发送」=&XfJT0ZAB-）。imap 库的 `Name::name()` 原样返回服务器串，
/// 不做 mUTF-7 解码——直接在原始串上找 "已发送" 永远匹配不上，中文服务器的
/// 发件箱会被静默跳过（现象：webmail 能看到已发送邮件，本地永远拉不到）。
/// 因此匹配一律在解码后的名称上进行；SELECT 用原始串（服务器 LIST 返回的
/// 名称按规范可直接用于 SELECT，重编码反而可能失败）。
fn find_sent_mailbox<T: std::io::Read + std::io::Write>(
    sess: &mut imap::Session<T>,
) -> Option<String> {
    const EXACT: &[&str] = &[
        "sent",
        "sent items",
        "sent messages",
        "sent mail",
        "已发送",
        "已发送邮件",
        "发件箱",
    ];
    let names = sess.list(None, Some("*")).ok()?;
    let mut best: Option<(u8, String)> = None;
    for n in names.iter() {
        let name = n.name().to_string();
        if name.eq_ignore_ascii_case("INBOX") {
            continue;
        }
        // \Noselect 的名字（层级占位）不可打开，跳过
        if n.attributes()
            .iter()
            .any(|a| matches!(a, imap_proto::NameAttribute::NoSelect))
        {
            continue;
        }
        let decoded = decode_mutf7(&name);
        let lower = decoded.to_lowercase();
        let score = if EXACT.iter().any(|c| lower == *c) {
            0
        } else if lower.contains("sent") || decoded.contains("已发送") || decoded.contains("发件")
        {
            1
        } else {
            continue;
        };
        if best.as_ref().is_none_or(|(s, _)| score < *s) {
            best = Some((score, name));
        }
    }
    best.map(|(_, n)| n)
}

/// modified UTF-7 解码（RFC 3501 §5.1.3；仅解码——SELECT 用服务器原始串）。
/// 规则：`&`..`-` 之间是自定义 base64（字母表用 `,` 代替标准 `/`），
/// 字节流按大端 UTF-16 解出（含代理对）；`&-` 表示字面 `&`；其余原样。
/// 非法片段（坏 base64/孤立代理/无结束符）按原样保留——解码只影响启发式
/// 匹配，最坏结果是匹配失败走跳过路径，绝不能 panic 或吞掉整串。
fn decode_mutf7(input: &str) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'&' {
            // 安全：输入是 &str，ASCII 字节直接推、多字节 UTF-8 序列整体保留
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i] & 0xC0) == 0x80 {
                i += 1;
            }
            out.push_str(&input[start..i]);
            continue;
        }
        // "&-"：字面 &
        if i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            out.push('&');
            i += 2;
            continue;
        }
        // 找本段结束符 '-'
        let start = i + 1;
        let mut end = start;
        while end < bytes.len() && bytes[end] != b'-' && bytes[end] != b'&' {
            end += 1;
        }
        let seg = &input[start..end.min(bytes.len())];
        // 无 '-' 结束：非法段，原样保留防吞串
        if end >= bytes.len() || bytes[end] != b'-' {
            out.push('&');
            i += 1;
            continue;
        }
        push_mutf7_segment(&mut out, seg, B64);
        i = end + 1;
    }
    out
}

/// 解一段 mUTF-7 base64 → 追加解码后的字符；坏段整体原样追加
fn push_mutf7_segment(out: &mut String, seg: &str, b64: &[u8; 64]) {
    let mut units: Vec<u16> = Vec::new();
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for ch in seg.bytes() {
        let Some(v) = b64.iter().position(|&b| b == ch).map(|p| p as u32) else {
            // 含非 base64 字符：非法段，原样保留
            out.push('&');
            out.push_str(seg);
            out.push('-');
            return;
        };
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 16 {
            bits -= 16;
            units.push(((acc >> bits) & 0xFFFF) as u16);
        }
    }
    // 尾部不足 16 bit 的余数按规范丢弃（允许填充位）
    let mut chars: Vec<char> = Vec::with_capacity(units.len());
    let mut idx = 0;
    while idx < units.len() {
        let u = units[idx];
        // 代理对拼合：非法孤代理跳过
        if (0xD800..0xDC00).contains(&u) {
            if idx + 1 < units.len() && (0xDC00..0xE000).contains(&units[idx + 1]) {
                let c = 0x10000 + ((u as u32 - 0xD800) << 10) + (units[idx + 1] as u32 - 0xDC00);
                if let Some(ch) = char::from_u32(c) {
                    chars.push(ch);
                }
                idx += 2;
                continue;
            }
        } else if !(0xDC00..0xE000).contains(&u)
            && let Some(ch) = char::from_u32(u as u32)
        {
            chars.push(ch);
        }
        idx += 1;
    }
    out.extend(chars);
}

/// IMAP 序列集合（"1,2,3"）：UID STORE/FETCH 的 set 参数
fn uid_set(uids: &[u32]) -> String {
    uids.iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// 大小预检：分块 `(UID RFC822.SIZE)`，返回 uid → 字节数。
///
/// **失败即整轮失败**（不静默退化为"整封拉取"）：大小未知时无法判断是否超限，
/// 一封 500MB 的邮件会直接进内存；也不能降级成"只拉信头 + 占位"——那会在一次
/// 瞬时网络错误后让整批邮件正文凭空消失。RFC822.SIZE 属 IMAP4rev1 基础数据项，
/// 拿不到就是这条会话不可用，交给下一轮重试（游标未推进，不会漏信）。
fn prefetch_sizes<T: std::io::Read + std::io::Write>(
    sess: &mut imap::Session<T>,
    uids: &[u32],
) -> Result<HashMap<u32, u32>, String> {
    let mut out: HashMap<u32, u32> = HashMap::new();
    for chunk in uids.chunks(SIZE_CHECK_CHUNK) {
        let fetches = sess
            .uid_fetch(uid_set(chunk), "(UID RFC822.SIZE)")
            .map_err(|e| format!("获取邮件大小失败（收信已中止，稍后重试）：{e}"))?;
        for f in fetches.iter() {
            if let (Some(uid), Some(size)) = (f.uid, f.size) {
                out.insert(uid, size);
            }
        }
    }
    // 个别 UID 未回报大小（刚被其他客户端删除等）：同样不能猜，按失败处理
    let missing = uids.iter().filter(|u| !out.contains_key(u)).count();
    if missing > 0 {
        return Err(format!(
            "有 {missing} 封邮件未返回大小信息（收信已中止，稍后重试）"
        ));
    }
    Ok(out)
}

/// 建立 IMAP 连接并登录（收件拉取与已读回写共用，避免连接/登录参数漂移）。
fn connect_login(
    host: &str,
    port: u16,
    mode: TlsMode,
    account: &str,
    password: &str,
) -> Result<imap::Session<imap::Connection>, String> {
    let client = imap::ClientBuilder::new(host, port)
        .mode(mode.imap_mode())
        .connect()
        .map_err(|e| format!("连接失败：{e}{}", mode.hint(port)))?;
    client
        .login(account, password)
        .map_err(|(e, _)| format!("登录失败：{e}"))
}

impl RealFetcher {
    /// 分批拉取（M6）：单会话内把 uids 按 BATCH 切块，逐批 uid_fetch → 解析 → 回调。
    /// on_batch 回调参数：已解析邮件、累计处理数、总数、uidvalidity、本批最大 UID。
    /// uidvalidity 与 batch_max_uid 用于每批入库后立即持久化游标（需求2 断点续传）。
    #[allow(clippy::too_many_arguments)]
    pub fn fetch_batched(
        &self,
        host: &str,
        port: u16,
        mode: TlsMode,
        account: &str,
        password: &str,
        dest: MailDest,
        first_days: i64,
        last: LastCursor,
        max_mail_bytes: u64,
        mut on_batch: impl FnMut(&[IncomingMail], usize, usize, u32, u32) -> Result<(), String>,
    ) -> Result<Option<(u32, u32)>, String> {
        let mut sess = connect_login(host, port, mode, account, password)?;
        // 目标邮箱：收件箱固定 INBOX；发件箱按名称启发式发现（特殊用途属性
        // 未在当前 imap 版本导出，按常见命名匹配；找不到则跳过该阶段，不影响收件箱）
        let mailbox_name = match dest {
            MailDest::Inbox => "INBOX".to_string(),
            MailDest::Sent => match find_sent_mailbox(&mut sess) {
                Some(name) => name,
                None => {
                    eprintln!("[fetch] 未发现服务器「已发送」邮箱，跳过发件箱同步");
                    let _ = sess.logout();
                    return Ok(None);
                }
            },
        };
        let mailbox = sess
            .select(&mailbox_name)
            .map_err(|e| format!("无法打开邮箱「{mailbox_name}」：{e}"))?;
        let uidvalidity = mailbox.uid_validity.unwrap_or(0);
        let uids = resolve_uids(&mut sess, first_days, last, uidvalidity)?;
        // 大小预检（审计批 0+2）：超过单封上限的只拉信头，避免整封 + 附件 + gzip
        // 副本同时驻留内存。预检失败即整轮失败（见 prefetch_sizes 注释）
        let sizes = prefetch_sizes(&mut sess, &uids)?;
        // 分 run 拉取：连续同类 UID 归并成一条 FETCH（大邮箱首拉从万次 RTT
        // 降到 千封/千分之一 量级）；升序不变量见 plan_runs 注释
        let runs = plan_runs(&uids, &sizes, max_mail_bytes);
        let total = uids.len();
        let mut processed = 0usize;
        let mut batch: Vec<IncomingMail> = Vec::with_capacity(BATCH);
        let mut batch_uids: Vec<u32> = Vec::with_capacity(BATCH);
        let mut batch_bytes: u64 = 0;
        for run in &runs {
            let query = if run.over {
                "(FLAGS INTERNALDATE BODY.PEEK[HEADER])"
            } else {
                "(FLAGS INTERNALDATE BODY.PEEK[])"
            };
            let fetches = sess.uid_fetch(uid_set(&run.uids), query).map_err(|e| {
                format!(
                    "拉取邮件（{} 封，uid 自 {} 起）失败：{e}",
                    run.uids.len(),
                    run.uids[0]
                )
            })?;
            // 响应顺序由服务器决定：建 uid 索引，仍沿 run 的升序遍历
            let fetched: HashMap<u32, &imap::types::Fetch> = fetches
                .iter()
                .filter_map(|f| f.uid.map(|u| (u, f)))
                .collect();
            for &uid in &run.uids {
                let size = sizes.get(&uid).copied().map(u64::from);
                batch_uids.push(uid);
                processed += 1;
                match fetched.get(&uid) {
                    // 超限：只拿了信头，落占位邮件（服务器对 HEADER 返回空时
                    // placeholder_mail 自带主题兜底，不会显示空行）
                    Some(f) if run.over => {
                        let seen = f
                            .flags()
                            .iter()
                            .any(|flag| flag.to_string().contains("\\Seen"));
                        let internal_date = f.internal_date().map(|dt| dt.timestamp());
                        let header = f.header().unwrap_or_default();
                        batch_bytes += header.len() as u64;
                        batch.push(placeholder_mail(
                            uidvalidity,
                            uid,
                            seen,
                            internal_date,
                            header,
                            size.unwrap_or(0),
                            max_mail_bytes,
                        ));
                    }
                    Some(f) => {
                        let seen = f
                            .flags()
                            .iter()
                            .any(|flag| flag.to_string().contains("\\Seen"));
                        let internal_date = f.internal_date().map(|dt| dt.timestamp());
                        // C2：解析失败 / FETCH 缺 BODY 也必须落占位行。调用方无条件
                        // 把 uid 计入 batch_uids 并据此推进游标，没有库行 = 这封信
                        // 此后增量续拉永不回头（超限分支早有占位，此处补齐对称护栏）
                        let body = f.body();
                        let raw = body.unwrap_or(&[]);
                        batch_bytes += raw.len() as u64;
                        if body.is_none() {
                            eprintln!("[fetch] uid={uid} 无 BODY，落占位避免游标越过");
                        }
                        batch.push(mail_or_placeholder(
                            uidvalidity,
                            uid,
                            seen,
                            internal_date,
                            body.and_then(|b| {
                                parse_incoming(uidvalidity, uid, seen, internal_date, b)
                            }),
                            raw,
                        ));
                    }
                    // 超限邮件必须有占位行：服务器未返回该 uid 也要落一条，
                    // 否则游标越过它、用户永远看不到这封邮件（静默漏信）
                    None if run.over => {
                        eprintln!("[fetch] uid={uid} 超限但服务器未返回邮件头，落最小占位");
                        batch.push(placeholder_mail(
                            uidvalidity,
                            uid,
                            false,
                            None,
                            &[],
                            size.unwrap_or(0),
                            max_mail_bytes,
                        ));
                    }
                    // 正常邮件服务器未返回：与超限分支对称落最小占位。
                    // 否则 uid 计入 batch_uids 抬高 bmax、游标越过却无库行，
                    // 下一轮增量不再包含它 → 永久静默漏收（与 C2 护栏同意图）
                    None => {
                        eprintln!("[fetch] uid={uid} 服务器未返回，落最小占位避免游标越过");
                        batch.push(placeholder_mail(
                            uidvalidity,
                            uid,
                            false,
                            None,
                            &[],
                            size.unwrap_or(0),
                            max_mail_bytes,
                        ));
                    }
                }
                // 双阈值 flush：封数或累计字节任一超限即入库，控制解析峰值内存
                if batch_uids.len() >= BATCH || batch_bytes >= BATCH_MAX_BYTES {
                    let bmax = batch_uids.iter().copied().max().unwrap_or(0);
                    on_batch(&batch, processed, total, uidvalidity, bmax)?;
                    batch.clear();
                    batch_uids.clear();
                    batch_bytes = 0;
                }
            }
        }
        if !batch_uids.is_empty() {
            let bmax = batch_uids.iter().copied().max().unwrap_or(0);
            on_batch(&batch, processed, total, uidvalidity, bmax)?;
        }
        let max_uid = uids.iter().copied().max().unwrap_or(0);
        let _ = sess.logout();
        Ok(Some((uidvalidity, max_uid)))
    }

    /// 批量已读回写核心：单次连接 + 单次 SELECT，UID 每 SEEN_CHUNK 一批 STORE。
    /// uidvalidity 不匹配直接报错（UID 空间已重排，旧 UID 指向别的邮件，绝不写入）
    #[allow(clippy::too_many_arguments)]
    pub fn set_seen(
        &self,
        host: &str,
        port: u16,
        mode: TlsMode,
        account: &str,
        password: &str,
        uidvalidity: u32,
        uids: &[u32],
    ) -> Result<(), String> {
        if uids.is_empty() {
            return Ok(());
        }
        // 有界探活（同 fetch_round/conncheck）：imap 无连接超时，而 seen worker 是
        // 进程级单线程——连接黑洞（内网丢包不回 RST）会令 worker 永久挂起，
        // 此后所有已读回写停摆直到重启。探活把"不可达"限定在 10s 内交调用方退避
        if let Err(e) = crate::net::probe_tcp(host, port) {
            return Err(format!("{e}；本轮回写未执行"));
        }
        let mut sess = connect_login(host, port, mode, account, password)?;
        let mailbox = sess
            .select("INBOX")
            .map_err(|e| format!("无法打开收件箱：{e}"))?;
        if mailbox.uid_validity.unwrap_or(0) != uidvalidity {
            let _ = sess.logout();
            return Err(format!(
                "{ERR_UIDVALIDITY_CHANGED}，跳过回写（下次收件自动对齐）"
            ));
        }
        for chunk in uids.chunks(SEEN_CHUNK) {
            sess.uid_store(uid_set(chunk), "+FLAGS (\\Seen)")
                .map_err(|e| format!("回写已读失败：{e}"))?;
        }
        let _ = sess.logout();
        Ok(())
    }
}

impl MailFetcher for RealFetcher {
    /// 整包拉取（供单测/同步调用）：内部复用 `fetch_batched`，不再另写一套
    /// 搜索/拉取/解析（两处重复已导致修复漂移，见模块头注释）
    #[allow(clippy::too_many_arguments)]
    fn fetch(
        &self,
        host: &str,
        port: u16,
        mode: TlsMode,
        account: &str,
        password: &str,
        first_days: i64,
        last: LastCursor,
        max_mail_bytes: u64,
    ) -> Result<FetchOutcome, String> {
        let mut mails: Vec<IncomingMail> = Vec::new();
        let mut last_uv = 0u32;
        let mut last_max = 0u32;
        let (uidvalidity, max_uid) = self
            .fetch_batched(
                host,
                port,
                mode,
                account,
                password,
                MailDest::Inbox,
                first_days,
                last,
                max_mail_bytes,
                |batch, _done, _total, uv, batch_max| {
                    mails.extend_from_slice(batch);
                    last_uv = uv;
                    last_max = last_max.max(batch_max);
                    Ok(())
                },
            )?
            .ok_or_else(|| "收件箱不可用".to_string())?;
        Ok(FetchOutcome {
            uidvalidity: if last_uv == 0 { uidvalidity } else { last_uv },
            max_uid: max_uid.max(last_max),
            mails,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn mark_seen_batch(
        &self,
        host: &str,
        port: u16,
        mode: TlsMode,
        account: &str,
        password: &str,
        uidvalidity: u32,
        uids: &[u32],
    ) -> Result<(), String> {
        self.set_seen(host, port, mode, account, password, uidvalidity, uids)
    }
}

/// IMAP SINCE 日期（"DD-Mon-YYYY"）：生产入口，时钟取当前 epoch。
fn imap_since(days: i64) -> String {
    imap_since_at(days, now_epoch())
}

/// R20 P2：可注入时钟的纯实现。
///
/// 旧实现用 zoned_of（客户端本地时区，且 1h 缓存）把 cutoff 换算成本地日期，
/// 再交给 IMAP 服务器按**服务器时区**解释 SINCE——跨时区用户（如客户在东八区、
/// 服务器在 UTC）边界当天的新邮件会被服务器判为早于 SINCE 而永久漏拉。
/// 改用 UTC 日期且额外回退 1 天作安全边界：最多多拉一天（由 UID 游标去重），
/// 但不会漏信。注入时钟便于固定 epoch 单测，不依赖机器时区或 TZ 缓存。
fn imap_since_at(days: i64, now: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let cutoff = now - days.clamp(1, 365) * 86_400 - 86_400;
    let Some(ts) = jiff::Timestamp::from_second(cutoff).ok() else {
        return "01-Jan-2020".into();
    };
    let utc = ts.to_zoned(jiff::tz::TimeZone::UTC);
    let month = MONTHS[(utc.month() as usize - 1).min(11)];
    format!("{:02}-{month}-{}", utc.day() as u32, utc.year())
}

/// 头部字段抽取（parse_incoming 与 placeholder_mail 共用）：
/// 主题/地址/Message-Id（RFC2047 解码由 mailparse 完成）
struct HeaderFields {
    subject: String,
    from_addr: String,
    from_name: String,
    to_addrs: String,
    cc_addrs: String,
    message_id: String,
}

fn header_fields(part: &mailparse::ParsedMail) -> HeaderFields {
    use mailparse::MailHeaderMap;
    let headers = part.get_headers();
    // RFC2047 解码需 get_first_header + get_value（get_first_value 返回原始值不解码）
    let header_value = |key: &str| -> String {
        headers
            .get_first_header(key)
            .map(|h| h.get_value())
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    // From/To：addrparse 解析出地址与显示名
    let from_header = headers.get_first_header("From");
    let (from_addr, from_name) = from_header
        .and_then(|h| mailparse::addrparse_header(h).ok())
        .and_then(|list| {
            list.extract_single_info().map(|i| {
                (
                    i.addr.to_string(),
                    i.display_name.clone().unwrap_or_default(),
                )
            })
        })
        .unwrap_or_default();
    // 显示名兜底：addrparse 对未编码 GBK 显示名退 Latin-1；主题路径已有的
    // GB18030 重解码同样适用于 From 头（仅在疑似 mojibake 且解出 CJK 时采纳）。
    // R37：显示名里既有正确 CJK 又有跨词切分中文时，addrparse 会原样留下
    // encoded-word（或产出 U+FFFD）。旧门禁 `!any(is_cjk)` 两者都放弃。
    // R38 P3：旧实现用 `split('<').next()` 去掉地址，但显示名本身可含合法
    // `<`（引号内的 `"张 <IT>"`），会被从第一个 `<` 截断。改为把重解码后的
    // 整个头值重新交给 addrparse 提取显示名——它按 RFC5322 引号/尖括号语义
    // 解析，既去掉地址又不误伤显示名内部的 `<`。addrparse 失败才退回按最后
    // 一个 `<`（地址起点）剥离，仍不是第一个。
    let from_name = if looks_mojibake(&from_name) || from_name.contains("=?") {
        from_header
            .and_then(|h| {
                let decoded = decode_header_value(h);
                mailparse::addrparse(&decoded)
                    .ok()
                    .and_then(|list| list.extract_single_info())
                    .map(|i| i.display_name.unwrap_or_default())
                    .filter(|v| !v.is_empty() && v != &from_name)
                    .or_else(|| {
                        decoded
                            .rfind('<')
                            .map(|idx| decoded[..idx].trim().to_string())
                            .filter(|v| !v.is_empty() && v != &from_name)
                    })
            })
            .unwrap_or(from_name)
    } else {
        from_name
    };
    // To/Cc：addrparse 展开组地址，取纯地址逗号拼接（联系人采集与展示共用）
    let addr_list = |key: &str| -> String {
        headers
            .get_first_header(key)
            .and_then(|h| mailparse::addrparse_header(h).ok())
            .map(|list| {
                let mut out: Vec<String> = Vec::new();
                for a in list.iter() {
                    match a {
                        mailparse::MailAddr::Single(s) => out.push(s.addr.clone()),
                        mailparse::MailAddr::Group(g) => {
                            for s in &g.addrs {
                                out.push(s.addr.clone());
                            }
                        }
                    }
                }
                out.join(",")
            })
            .unwrap_or_default()
    };
    let to_addrs = addr_list("To");
    let cc_addrs = addr_list("Cc");
    HeaderFields {
        subject: decode_subject(&headers),
        from_addr,
        from_name,
        to_addrs,
        cc_addrs,
        message_id: header_value("Message-Id"),
    }
}

/// 主题解码（mailparse 的 get_value 对 RFC2047/UTF-8 正确；对**未编码**的
/// 原始 GBK/GB2312 8 位主题头会退 Latin-1——每字节变一个 U+0080..U+00FF 字符，
/// 存库后列表/详情/转发全部显示乱码）。检测到高 latin 字节即以原始头字节按
/// GB18030 重解码，命中 CJK 才采纳（正常西文/UTF-8 头不乱改）。
fn decode_subject(headers: &mailparse::headers::Headers<'_>) -> String {
    use mailparse::MailHeaderMap;
    let Some(h) = headers.get_first_header("Subject") else {
        return String::new();
    };
    decode_header_value(h)
}

/// RFC2047/未编码 GBK 头的统一解码兜底（主题与 From 显示名共用）。
/// 显示名旧实现直接取 `i.display_name`（addrparse 对原始 GBK 字节退 Latin-1），
/// 污染联系人采集与列表展示；主题有兜底而显示名没有，属同构遗漏。
fn decode_header_value(h: &mailparse::MailHeader<'_>) -> String {
    let raw = h.get_value_raw();
    // R20 P2：相邻 encoded-word 的 UTF-8 字节可能跨词切分（网关 75 列折行），
    // mailparse 逐词解码会各自产出 U+FFFD。先按字节合并同 charset 相邻词一次解码，
    // 成功即采纳；混合普通文本/不同 charset 时不合并，保持原有兜底逻辑。
    if let Some(joined) = decode_adjacent_encoded_words(raw) {
        return joined;
    }
    let value = h.get_value().trim().to_string();
    // Latin-1 兜底迹象：出口出现 U+0080..U+00FF（原始字节非 UTF-8）
    if !value.chars().any(|c| matches!(c, '\u{80}'..='\u{ff}')) {
        return value;
    }
    // 原始字节本是合法 UTF-8 → 非 GBK 情形（如 RFC6532 直接 UTF-8），不猜
    if std::str::from_utf8(raw).is_ok() {
        return value;
    }
    let (cow, _, _) = encoding_rs::GB18030.decode(raw);
    let fixed = cow.trim();
    if fixed.chars().any(is_cjk) {
        fixed.to_string()
    } else {
        value
    }
}

/// R20 P2：合并 RFC2047 §6.2 相邻 encoded-word 的原始字节后一次解码。
///
/// R34：旧实现要求「整个头值全是相邻同参 encoded-word」，头值里夹普通文本
/// （网关常把中文主题折成多词后附 `(2024)` 之类 ASCII 尾巴）就整体放弃合并，
/// 跨词切分的 UTF-8 字节仍被 mailparse 逐词解成 U+FFFD。现在按 token 扫描：
/// 连续同 charset/同 B|Q 的词合并一次解码，普通文本原样保留。
/// 只有确实发生 2+ 词合并时才采纳，单 encoded-word / charset 不一致 /
/// 解码失败一律返回 None 交回原有 GB18030/Latin-1 兜底。
/// 只在原始 ASCII 字节上操作（base64/Q payload 本身是 ASCII），不对已解码的
/// String 做二次处理。
fn decode_adjacent_encoded_words(raw: &[u8]) -> Option<String> {
    use base64::Engine;
    let text = std::str::from_utf8(raw).ok()?;

    // 一个 encoded-word 的 payload → 原始字节
    fn decode_part(part: &str, enc_upper: &str) -> Option<Vec<u8>> {
        if enc_upper == "B" {
            return base64::engine::general_purpose::STANDARD.decode(part).ok();
        }
        // Q 编码：=XX 是十六进制字节，_ 是空格，其余原样
        let p = part.as_bytes();
        let mut out = Vec::with_capacity(p.len());
        let mut i = 0;
        while i < p.len() {
            if p[i] == b'_' {
                out.push(b' ');
                i += 1;
            } else if p[i] == b'=' {
                if i + 2 >= p.len() {
                    return None;
                }
                let hex = |b: u8| -> Option<u8> {
                    match b {
                        b'0'..=b'9' => Some(b - b'0'),
                        b'A'..=b'F' => Some(b - b'A' + 10),
                        b'a'..=b'f' => Some(b - b'a' + 10),
                        _ => None,
                    }
                };
                out.push((hex(p[i + 1])? << 4) | hex(p[i + 2])?);
                i += 3;
            } else {
                out.push(p[i]);
                i += 1;
            }
        }
        Some(out)
    }

    fn decode_payload(cs: &str, payload: &[u8]) -> Option<String> {
        let enc = encoding_rs::Encoding::for_label(cs.as_bytes())?;
        let (cow, _, had_errors) = enc.decode(payload);
        if had_errors {
            return None;
        }
        let decoded = cow.trim().to_string();
        (!decoded.is_empty()).then_some(decoded)
    }

    // R42 P3：把累积词组结算进 out。跨字节切分的 UTF-8 被坏词打断时，组字节
    // 是半截序列、decode_payload 必然 had_errors；旧实现用 `?` 整头否决，
    // 丢掉已解前缀和坏词字面，回退 mailparse 后又变 U+FFFD。这里改为能解就
    // 解、不能解就按原 charset/encoding 把字节重建为 encoded-word 字面保留，
    // 全程不否决整头——兑现 R41「一个坏词不得否决整头」的承诺。
    fn push_group_lossy(
        group: Option<(String, String, Vec<u8>, usize)>,
        out: &mut String,
        merged: &mut bool,
    ) {
        let Some((gcs, genc, gpayload, count)) = group else {
            return;
        };
        *merged |= count >= 2;
        if let Some(s) = decode_payload(&gcs, &gpayload) {
            out.push_str(&s);
            return;
        }
        let encoded = if genc == "B" {
            base64::engine::general_purpose::STANDARD.encode(&gpayload)
        } else {
            let mut q = String::new();
            for &b in &gpayload {
                if b == b'_' || b == b'=' || b.is_ascii_control() || !b.is_ascii() {
                    q.push_str(&format!("={b:02X}"));
                } else {
                    q.push(b as char);
                }
            }
            q
        };
        out.push_str(&format!("=?{gcs}?{genc}?{encoded}?="));
    }

    // 连续同参词的累积状态：(charset, encoding, 原始字节, 词数)
    let mut group: Option<(String, String, Vec<u8>, usize)> = None;
    let mut merged = false;
    let mut out = String::new();
    let mut rest = text.trim();

    while !rest.is_empty() {
        if rest.starts_with("=?") {
            let after = &rest[2..];
            let q1 = after.find('?')?;
            let cs = &after[..q1];
            if cs.is_empty() {
                return None;
            }
            let after2 = &after[q1 + 1..];
            let enc_len = after2.find('?')?;
            let enc = &after2[..enc_len];
            if !enc.eq_ignore_ascii_case("B") && !enc.eq_ignore_ascii_case("Q") {
                return None;
            }
            let payload_encoded = &after2[enc_len + 1..];
            let end = payload_encoded.find("?=")?;
            let part = &payload_encoded[..end];
            let cs_lower = cs.to_ascii_lowercase();
            let enc_upper = enc.to_ascii_uppercase();
            let bytes = match decode_part(part, &enc_upper) {
                Some(bytes) => bytes,
                None => {
                    // R41 P2：一个畸形词不得否决整头。先把此前成功合并的词组
                    // 结算进 out，再把坏词原始字面量原样保留并继续解析后续词，
                    // 避免跨字节切分的 UTF-8 主题因后面的坏 base64 整头退化为
                    // U+FFFD——远端只需附一个坏词就能让主题乱码。
                    // R42 P3：坏词夹在跨字节切分的词之间时，当前组字节本来就不
                    // 完整（UTF-8 的前半字节在坏词之前、后半在其后）。统一交给
                    // push_group_lossy：能解就解，不能解就重建 encoded-word 字面。
                    // 坏词两侧合并本就是多词路径，显式置 merged 保证采纳。
                    let had_group = group.is_some();
                    push_group_lossy(group.take(), &mut out, &mut merged);
                    if had_group {
                        merged = true;
                    }
                    let after_word = &payload_encoded[end + 2..];
                    let word_end = rest.len() - after_word.len();
                    out.push_str(&rest[..word_end]);
                    rest = after_word;
                    continue;
                }
            };
            match group.take() {
                Some((gcs, genc, mut gpayload, count))
                    if gcs == cs_lower && genc == enc_upper =>
                {
                    gpayload.extend_from_slice(&bytes);
                    group = Some((gcs, genc, gpayload, count + 1));
                }
                Some(g) => {
                    push_group_lossy(Some(g), &mut out, &mut merged);
                    group = Some((cs_lower, enc_upper, bytes, 1));
                }
                None => group = Some((cs_lower, enc_upper, bytes, 1)),
            }
            // R37：相邻 encoded-word 之间的 LWS 必须忽略；encoded-word 与普通文本
            // 之间的空格是有意义的（如 `中文 (2024)`），结算当前词后补回一个空格。
            let after_word = &payload_encoded[end + 2..];
            let trimmed = after_word.trim_start();
            if !after_word.is_empty() && trimmed.len() != after_word.len() {
                // R39 P3：相邻 encoded-word 之间，RFC2047 只允许忽略 LWS（ASCII
                // 空格/制表/折行）；U+3000/NBSP 不是 LWS，是用户有意义的内容。
                // 旧实现的 `!trimmed.starts_with("=?")` 把相邻词分支整个跳过，
                // 连带丢掉 Unicode 空白。改为：ASCII LWS 仍按 R37 忽略/折叠，
                // 含非 ASCII 空白时原样保留。
                let leading = &after_word[..after_word.len() - trimmed.len()];
                let ascii_only = leading.chars().all(|c| c.is_ascii_whitespace());
                let adjacent_word = trimmed.starts_with("=?");
                if !adjacent_word || !ascii_only {
                    if group.is_some() {
                        push_group_lossy(group.take(), &mut out, &mut merged);
                        // R39 P3：相邻词之间被 Unicode 空白隔开时，两个词各自
                        // 解码（空白插在中间，不能合并字节），但仍属本函数的
                        // 多词路径，必须标记 merged 才会采纳结果——否则回退
                        // 到 mailparse（它不认 U+3000 为 LWS，只会解第一个词）。
                        if adjacent_word {
                            merged = true;
                        }
                    }
                    if ascii_only {
                        // encoded-word 与普通文本之间：折叠 ASCII LWS 为单空格
                        out.push(' ');
                    } else {
                        // 普通文本之间或相邻词之间的 Unicode 空白：原样保留
                        out.push_str(leading);
                    }
                }
            }
            rest = trimmed;
        } else {
            // 普通文本：先结算当前词组，再原样保留这段文本
            push_group_lossy(group.take(), &mut out, &mut merged);
            let next = rest.find("=?").unwrap_or(rest.len());
            out.push_str(&rest[..next]);
            rest = rest[next..].trim_start();
        }
    }
    push_group_lossy(group.take(), &mut out, &mut merged);
    if !merged {
        return None;
    }
    let decoded = out.trim().to_string();
    (!decoded.is_empty()).then_some(decoded)
}

/// 超大邮件的占位形态：只有信头派生字段 + 一段说明正文，附件与正文均不下载。
/// 明确告诉用户"邮件在服务器上、本地只存了占位"，而不是显示一封空邮件
fn placeholder_mail(
    uidvalidity: u32,
    uid: u32,
    seen: bool,
    internal_date: Option<i64>,
    header: &[u8],
    size: u64,
    max_mail_bytes: u64,
) -> IncomingMail {
    // 注意 parse_mail(空输入) 返回 Ok(空头)（mailparse parse_headers 对空数据直接
    // break），因此"服务器未返回信头"走不到下面的 unwrap_or 分支——空主题在此兜底
    let mut fields = mailparse::parse_mail(header)
        .map(|m| header_fields(&m))
        .unwrap_or(HeaderFields {
            subject: "（邮件头无法解析）".into(),
            from_addr: String::new(),
            from_name: String::new(),
            to_addrs: String::new(),
            cc_addrs: String::new(),
            message_id: String::new(),
        });
    if fields.subject.is_empty() {
        fields.subject = "（未获取到邮件主题）".into();
    }
    let mb = |b: u64| b as f64 / (1024.0 * 1024.0);
    let body_text = if size > 0 {
        format!(
            "（该邮件约 {:.1} MB，超过本地单封收件上限 {:.0} MB，正文与附件未下载。\
             可用网页邮箱查看完整内容，或调高「设置 → 收件同步 → 单封收件上限」后重新拉取。）",
            mb(size),
            mb(max_mail_bytes)
        )
    } else {
        format!(
            "（该邮件超过本地单封收件上限 {:.0} MB，正文与附件未下载。\
             可用网页邮箱查看完整内容，或调高「设置 → 收件同步 → 单封收件上限」后重新拉取。）",
            mb(max_mail_bytes)
        )
    };
    IncomingMail {
        uidvalidity,
        uid,
        seen,
        internal_date,
        message_id: fields.message_id,
        subject: fields.subject,
        from_addr: fields.from_addr,
        from_name: fields.from_name,
        to_addrs: fields.to_addrs,
        cc_addrs: fields.cc_addrs,
        body_text,
        body_kind: "plain".into(),
        body_html: None,
        raw_headers: raw_header_block(header),
        attachments: Vec::new(),
        too_large: true,
        placeholder: true,
    }
}

/// 解析失败 / FETCH 缺 BODY 的占位邮件（审计 C2）。与 `placeholder_mail` 是
/// 同一套护栏，但**不是超限**：`too_large=false`，别误导用户去调单封上限。
/// 信头还能解析时保留主题/发件人/Message-ID，方便用户定位是哪一封。
fn unreadable_mail(
    uidvalidity: u32,
    uid: u32,
    seen: bool,
    internal_date: Option<i64>,
    raw: &[u8],
) -> IncomingMail {
    let mut fields = mailparse::parse_mail(raw)
        .map(|m| header_fields(&m))
        .unwrap_or(HeaderFields {
            subject: "（邮件内容无法解析）".into(),
            from_addr: String::new(),
            from_name: String::new(),
            to_addrs: String::new(),
            cc_addrs: String::new(),
            message_id: String::new(),
        });
    if fields.subject.is_empty() {
        fields.subject = "（邮件内容无法解析）".into();
    }
    IncomingMail {
        uidvalidity,
        uid,
        seen,
        internal_date,
        message_id: fields.message_id,
        subject: fields.subject,
        from_addr: fields.from_addr,
        from_name: fields.from_name,
        to_addrs: fields.to_addrs,
        cc_addrs: fields.cc_addrs,
        body_text: "（该邮件内容无法解析，或服务器未返回正文，正文与附件未保存。\
                     可用网页邮箱查看完整内容，或清除收件游标后重新拉取。）"
            .into(),
        body_kind: "plain".into(),
        body_html: None,
        raw_headers: raw_header_block(raw),
        attachments: Vec::new(),
        too_large: false,
        placeholder: true,
    }
}

/// 单封 FETCH 的入库决策：`parsed=None`（MIME 解析失败 / 无 BODY）一律落占位。
/// 抽成函数是为了让「游标不得越过失败 UID」这条能被行为单测直接钉住，
/// 不用搭一台假 IMAP 服务器。
fn mail_or_placeholder(
    uidvalidity: u32,
    uid: u32,
    seen: bool,
    internal_date: Option<i64>,
    parsed: Option<IncomingMail>,
    raw: &[u8],
) -> IncomingMail {
    parsed.unwrap_or_else(|| unreadable_mail(uidvalidity, uid, seen, internal_date, raw))
}

/// 原始信头提取（A5）：首个空行前的字节块，UTF-8 lossy + 64KB 截断。
/// 头部结构（Received/Content-Type/charset/SPF）均为 ASCII；非 UTF-8 字节
/// （如未编码的 GBK 主题）会变替换符，不影响投递链路判断（正文编码看源码页）。
fn raw_header_block(raw: &[u8]) -> String {
    const MAX: usize = 64 * 1024;
    // 先找 \r\n\r\n，再找 \n\n（兼容 LF-only 邮件）
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n"))
        .unwrap_or(raw.len())
        .min(MAX);
    String::from_utf8_lossy(&raw[..end]).into_owned()
}

/// MIME 解析为 IncomingMail（mailparse：主题/地址自动解码 RFC2047，spike 已验证）
/// R24 D5：把 HTML 正文里的 `cid:<Content-ID>` 引用替换为内嵌 `data:image/*;base64`。
/// 仅处理 `multipart/related` 风格带 Content-ID 的 part，且只替换 img src 中的
/// cid: URL（正文其它位置的字符串不动）；data URL 经 `sanitize_html` 白名单放行。
/// 无匹配/无 Content-ID 时原样返回，零开销。
fn inline_cid_images(html: &str, mail: &mailparse::ParsedMail) -> String {
    if !html.to_ascii_lowercase().contains("cid:") {
        return html.to_string();
    }
    let mut ids: Vec<(String, String)> = Vec::new(); // (content-id 去尖括号, data URL)
    collect_cid_parts(mail, &mut ids);
    if ids.is_empty() {
        return html.to_string();
    }
    let mut out = html.to_string();
    for (cid, data_url) in ids {
        out = replace_cid_src(&out, &cid, &data_url);
    }
    out
}

/// R33 P2：只在 `<img>` 起始标签内改写 `src` 属性，属性名大小写不敏感、
/// 属性值支持双引号/单引号/无引号三种合法 HTML 写法。旧实现全文字面替换
/// `src="cid:x"`，遇到 `SRC="cid:x"` 或 `src=cid:x` 零命中导致破图。
fn replace_cid_src(html: &str, cid: &str, data_url: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len() + data_url.len());
    let mut cursor = 0usize;
    loop {
        // R34：`<image>` 是 `<img>` 的 legacy alias（HTML5 解析为同一元素），
        // 且它不是 `<img` + `e`——第 4 个字符是 a，必须单独搜索并取较早者。
        let rel = match (lower[cursor..].find("<img"), lower[cursor..].find("<image")) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let Some(rel) = rel else { break; };
        let tag_start = cursor + rel;
        let after = if lower[tag_start..].starts_with("<image") {
            tag_start + 6
        } else {
            tag_start + 4
        };
        // 排除 `<images` 之类的普通文本/非 img 标签
        if after < lower.len()
            && !matches!(
                lower.as_bytes()[after],
                b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>'
            )
        {
            cursor = after;
            continue;
        }
        // R34：标签结束必须跳过引号内的 `>`。旧实现直接取首个 `>`，
        // `<img alt="a>b" src="cid:x">` 被截成 `<img alt="a>`，src 根本
        // 没进扫描范围，cid 残留 → WebView 破图。
        let mut quote: Option<char> = None;
        let mut tag_end = lower.len();
        for (i, ch) in lower[after..].char_indices() {
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => {}
                None if ch == '"' || ch == '\'' => quote = Some(ch),
                None if ch == '>' => {
                    tag_end = after + i + 1;
                    break;
                }
                _ => {}
            }
        }
        out.push_str(&html[cursor..tag_start]);
        out.push_str(&replace_src_in_tag(
            &html[tag_start..tag_end],
            &lower[tag_start..tag_end],
            cid,
            data_url,
        ));
        cursor = tag_end;
    }
    out.push_str(&html[cursor..]);
    out
}

/// 在单个 `<img>` 标签内替换属性值恰好为 `cid:<cid>` 的 src
fn replace_src_in_tag(tag: &str, lower: &str, cid: &str, data_url: &str) -> String {
    let needle = format!("cid:{cid}");
    let needle = needle.to_ascii_lowercase();
    let b = lower.as_bytes();
    let mut out = String::with_capacity(tag.len() + data_url.len());
    let mut copied = 0usize;
    let mut i = 0usize;
    while i + 3 <= b.len() {
        let boundary = i == 0 || matches!(b[i - 1], b' ' | b'\t' | b'\r' | b'\n');
        // R39 P1：HTML 属性值可含 emoji/中文等 UTF-8 多字节字符。原实现用
        // `&lower[i..i+3]`（str 切片）做 3 字节 ASCII 比较，当 i 落在 4 字节
        // 字符首字节时 i+3 不是 char boundary → panic，收件解析线程被打断，
        // UID 游标不动，下一轮重拉同一封再 panic = 远程永久阻断收信。
        // 全程改用 as_bytes() 切片：属性定界符（空格/=/引号/>/src）都是 ASCII，
        // 字节比较与 UTF-8 边界无关；只有最终向 out 拷 tag 片段时才切 str，
        // 那里的 val_start/val_end 来自 ASCII 引号/空白位置，必是 char boundary。
        if boundary && &b[i..i + 3] == b"src" {
            let mut j = i + 3;
            while j < b.len() && matches!(b[j], b' ' | b'\t' | b'\r' | b'\n') {
                j += 1;
            }
            if j < b.len() && b[j] == b'=' {
                j += 1;
                while j < b.len() && matches!(b[j], b' ' | b'\t' | b'\r' | b'\n') {
                    j += 1;
                }
                let (val_start, val_end) = if j < b.len() && matches!(b[j], b'"' | b'\'') {
                    let quote = b[j];
                    let start = j + 1;
                    match b[start..].iter().position(|&c| c == quote) {
                        Some(p) => (start, start + p),
                        None => {
                            i += 1;
                            continue;
                        }
                    }
                } else {
                    let start = j;
                    let mut end = start;
                    while end < b.len()
                        && !matches!(b[end], b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')
                    {
                        end += 1;
                    }
                    (start, end)
                };
                // val_start/val_end 都来自 ASCII 引号/空白/定界符位置，必是
                // char boundary；用 get() 再兜一层，畸形字节序列也不会 panic。
                if lower
                    .get(val_start..val_end)
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case(&needle))
                {
                    out.push_str(&tag[copied..val_start]);
                    out.push_str(data_url);
                    copied = val_end;
                    i = val_end;
                    continue;
                }
            }
        }
        i += 1;
    }
    out.push_str(&tag[copied..]);
    out
}

/// 递归收集带 Content-ID 的 part（含 multipart 子节点；inline 图通常无 filename，
/// 不在 `collect_attachments` 的附件里）。
fn collect_cid_parts(mail: &mailparse::ParsedMail, out: &mut Vec<(String, String)>) {
    use mailparse::MailHeaderMap;
    if mail.subparts.is_empty() {
        let cid = mail
            .get_headers()
            .get_first_value("Content-ID")
            .map(|v| v.trim().trim_start_matches('<').trim_end_matches('>').to_string());
        if let Some(cid) = cid {
            // 传输编码损坏时 get_body_raw 会失败；与正文/附件同口径用未解
            // 传输编码的原始字节兜底，禁止 unwrap_or_default 把图静默变空。
            let bytes = match mail.get_body_raw() {
                Ok(b) => b,
                Err(_) => {
                    eprintln!("[recv] cid 内嵌图传输编码解码失败，保留原始字节");
                    match mail.get_body_encoded() {
                        mailparse::body::Body::Base64(b)
                        | mailparse::body::Body::QuotedPrintable(b) => b.get_raw().to_vec(),
                        mailparse::body::Body::SevenBit(b)
                        | mailparse::body::Body::EightBit(b) => b.get_raw().to_vec(),
                        mailparse::body::Body::Binary(b) => b.get_raw().to_vec(),
                    }
                }
            };
            if !bytes.is_empty() {
                // R33 P2：MIME 必须与附件 view / proxy/image 的唯一白名单同口径。
                // 旧实现把 png/gif/webp 之外的类型一律标成 image/jpeg，R31
                // 新增支持的 bmp/avif 内嵌图必破；svg/tiff 等非白名单类型
                // 不生成 data URL（避免脚本执行与错误解码），保留 cid 引用。
                let mime = mail.ctype.mimetype.trim().to_ascii_lowercase();
                if crate::mail::inline_image_mime(&mime) {
                    use base64::Engine;
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    out.push((cid, format!("data:{mime};base64,{b64}")));
                }
            }
        }
        return;
    }
    for sub in &mail.subparts {
        collect_cid_parts(sub, out);
    }
}

fn parse_incoming(
    uidvalidity: u32,
    uid: u32,
    seen: bool,
    internal_date: Option<i64>,
    raw: &[u8],
) -> Option<IncomingMail> {
    let mail = mailparse::parse_mail(raw).ok()?;
    let fields = header_fields(&mail);
    let (body_text, html_raw) = extract_body(&mail);
    // R24 D5：先内联 cid: 图（data URL），再净化——sanitize_html 已放行
    // img src 的 data:image/*，内联后的图能在详情页直接显示。
    let body_html = html_raw
        .map(|h| inline_cid_images(&h, &mail))
        .map(|h| sanitize_html(&h))
        .filter(|h| !h.trim().is_empty());
    let attachments = collect_attachments(&mail);
    Some(IncomingMail {
        uidvalidity,
        uid,
        seen,
        internal_date,
        message_id: fields.message_id,
        subject: fields.subject,
        from_addr: fields.from_addr,
        from_name: fields.from_name,
        to_addrs: fields.to_addrs,
        cc_addrs: fields.cc_addrs,
        body_text,
        body_kind: if body_html.is_some() { "html" } else { "plain" }.into(),
        body_html,
        raw_headers: raw_header_block(raw),
        attachments,
        too_large: false,
        placeholder: false,
    })
}

/// cp1252 高位区（0x80-0x9F 的 Unicode 映射）反查表：mojibake 修复用
fn cp1252_high_inverse(c: char) -> Option<u8> {
    Some(match c {
        '\u{20AC}' => 0x80,
        '\u{201A}' => 0x82,
        '\u{0192}' => 0x83,
        '\u{201E}' => 0x84,
        '\u{2026}' => 0x85,
        '\u{2020}' => 0x86,
        '\u{2021}' => 0x87,
        '\u{02C6}' => 0x88,
        '\u{2030}' => 0x89,
        '\u{0160}' => 0x8A,
        '\u{2039}' => 0x8B,
        '\u{0152}' => 0x8C,
        '\u{017D}' => 0x8E,
        '\u{2018}' => 0x91,
        '\u{2019}' => 0x92,
        '\u{201C}' => 0x93,
        '\u{201D}' => 0x94,
        '\u{2022}' => 0x95,
        '\u{2013}' => 0x96,
        '\u{2014}' => 0x97,
        '\u{02DC}' => 0x98,
        '\u{2122}' => 0x99,
        '\u{0161}' => 0x9A,
        '\u{203A}' => 0x9B,
        '\u{0153}' => 0x9C,
        '\u{017E}' => 0x9E,
        '\u{0178}' => 0x9F,
        _ => return None,
    })
}

/// 正文 mojibake 修复（M5 验收）：部分邮件网关把 UTF-8 正文误标为
/// iso-8859-1/windows-1252，mailparse 按声明逐字节解码产生乱码（如"原文"→"åŽŸæ–‡"）。
/// 探测：文本全部字符可逆映射回 cp1252 字节、且逆推字节恰为合法 UTF-8、含 CJK——
/// 判定原文实为 UTF-8，返回重解码结果。正常西文邮件逆推后 UTF-8 解码几乎必失败；
/// 含正常中文的文本提前退出，双重防误伤。
fn fix_mojibake(body: &str) -> Option<String> {
    let mut has_high = false;
    for c in body.chars() {
        let u = c as u32;
        if u >= 0x80 {
            has_high = true;
            if is_cjk(c) {
                return None; // 已含正常中文：解码正确（mojibake 不可能恰含 CJK）
            }
        }
    }
    if !has_high {
        return None; // 纯 ASCII 无需修复
    }
    let mut bytes = Vec::with_capacity(body.len());
    for c in body.chars() {
        let u = c as u32;
        // Latin-1 直通（iso-8859-1 解码路径：0x80-0x9F 为 C1 控制字符直通）
        // + cp1252 特有映射（windows-1252 解码路径：如 U+017D→0x8E）——两条路径都可逆
        let b = if u <= 0xFF {
            u as u8
        } else {
            cp1252_high_inverse(c)?
        };
        bytes.push(b);
    }
    let fixed = String::from_utf8(bytes).ok()?;
    (fixed != body && fixed.chars().any(is_cjk)).then_some(fixed)
}

/// 未声明/错误声明 charset 的 GBK 正文兜底：按声明解码丢字（U+FFFD）或落成无 CJK
/// 高位乱码时，取原始字节（已解传输编码）按 GBK 重解码；无错且含中文才采纳
/// （正常西文邮件 GBK 解码必然报错，不会误伤）
fn fix_gbk_fallback(part: &mailparse::ParsedMail, decoded: &str) -> String {
    let suspect = decoded.contains('\u{FFFD}')
        || (!decoded.chars().any(is_cjk) && decoded.chars().any(|c| (c as u32) >= 0x80));
    if !suspect {
        return decoded.to_string();
    }
    let Ok(raw) = part.get_body_raw() else {
        return decoded.to_string();
    };
    // 原始字节本就是合法 UTF-8：丢字另有原因（如 us-ascii 声明截断），不猜测
    if std::str::from_utf8(&raw).is_ok() {
        return decoded.to_string();
    }
    let (cow, _, had_errors) = encoding_rs::GBK.decode(&raw);
    if !had_errors && cow.chars().any(is_cjk) {
        cow.into_owned()
    } else {
        decoded.to_string()
    }
}

/// 取正文文本并修复编码问题（三道防线按序）：
/// ① 声明 charset 与实际字节不符（实测：声明 gb2312/gbk 实为 UTF-8）——
///    mailparse 按声明解码出“璇—□”类乱码；原始字节（已解传输编码）为合法
///    UTF-8 且含高位字节时直接按 UTF-8 取文（真实 GBK 字节几乎不可能是
///    合法 UTF-8，不会误伤）；
/// ② mojibake（UTF-8 被误标 latin1/1252，字符落 U+0080-00FF 区）；
/// ③ 未声明/错声明的 GBK 字节兜底重解码。
fn body_text_repaired(part: &mailparse::ParsedMail) -> String {
    let decoded = match part.get_body() {
        Ok(s) => s,
        Err(_) => {
            // 传输编码损坏（截断 base64 / 非法 QP）时 mailparse 的 get_body 与
            // get_body_raw 共用解码器、双双失败；旧实现 `unwrap_or_default()`
            // 把正文静默变空串，游标已推进且重拉也不会变。用未解传输编码的
            // 原始字节 lossy 保留，至少让用户看到内容并意识到异常。
            eprintln!("[recv] 正文传输编码解码失败，保留原始字节");
            let raw = match part.get_body_encoded() {
                mailparse::body::Body::Base64(b) | mailparse::body::Body::QuotedPrintable(b) => {
                    b.get_raw().to_vec()
                }
                mailparse::body::Body::SevenBit(b) | mailparse::body::Body::EightBit(b) => {
                    b.get_raw().to_vec()
                }
                mailparse::body::Body::Binary(b) => b.get_raw().to_vec(),
            };
            return String::from_utf8_lossy(&raw).into_owned();
        }
    };
    if let Ok(raw) = part.get_body_raw()
        && let Ok(s) = std::str::from_utf8(&raw)
        && s.chars().any(|c| (c as u32) >= 0x80)
        && s != decoded
    {
        return s.to_string();
    }
    if let Some(fixed) = fix_mojibake(&decoded) {
        return fixed;
    }
    fix_gbk_fallback(part, &decoded)
}

/// 正文抽取（§6.1）：返回（纯文本, 原始 HTML）。
/// - 纯文本优先 text/plain；仅有 HTML 时剥标签得到纯文本（检索/预览/转发用）
/// - text/plain 疑似乱码而 HTML 正常时改用 HTML 派生：同一封邮件的两个 part
///   常带不同 charset 声明，text/plain 的错声明会让 FTS/搜索/导出一起脏
/// - 原始 HTML 另存一份，供 parse_incoming 净化后入库渲染（保留原版式）
fn extract_body(mail: &mailparse::ParsedMail) -> (String, Option<String>) {
    let plain = find_inline_part(mail, "text/plain").map(body_text_repaired);
    let html = find_inline_part(mail, "text/html").map(body_text_repaired);
    let from_html = html
        .as_deref()
        .map(strip_html)
        .map(|s| s.trim().to_string());
    let plain_text = match (&plain, &from_html) {
        (Some(t), _) if !looks_mojibake(t) => t.clone(),
        (_, Some(h)) if !h.is_empty() => h.clone(),
        (Some(t), _) => t.clone(), // HTML 派生不出内容：保留原值，不丢正文
        _ => String::new(),
    };
    (plain_text, html)
}

fn find_inline_part<'a>(
    mail: &'a mailparse::ParsedMail<'a>,
    mime: &str,
) -> Option<&'a mailparse::ParsedMail<'a>> {
    if mail.ctype.mimetype == mime
        && mail.get_content_disposition().disposition != mailparse::DispositionType::Attachment
    {
        return Some(mail);
    }
    for sub in &mail.subparts {
        if let Some(p) = find_inline_part(sub, mime) {
            return Some(p);
        }
    }
    None
}

/// RFC 2231 扩展参数的百分号解码（`charset'lang'pct-encoded`）。
/// mailparse 的 `params` 在普通 `filename` 已存在时会**跳过** `filename*`
/// 解码（lib.rs:1107 `filter(|k| !map.contains_key(k))`），而本项目 EML 导出、
/// Gmail/Outlook 都采用「ASCII 回退名 + filename* 中文名」双写——收件侧因此
/// 永远读到下划线占位名。这里从原始头自行解出扩展参数并优先采用。
fn decode_ext_param(raw_header: &[u8], key: &str) -> Option<String> {
    let text = String::from_utf8_lossy(raw_header);
    let lower = text.to_ascii_lowercase();
    let needle = format!("{key}*=");
    let at = lower.find(&needle)?;
    let rest = text[at + needle.len()..].trim_start();
    // 值到下一个分号为止；部分客户端给扩展参数加引号，容错去引号
    let value = rest
        .split([';', '\r', '\n'])
        .next()?
        .trim()
        .trim_matches('"');
    let mut seg = value.splitn(3, '\'');
    let charset = seg.next()?.trim();
    let _lang = seg.next()?;
    let encoded = seg.next()?;
    if charset.is_empty() || encoded.is_empty() {
        return None;
    }
    let bytes = percent_decode(encoded.as_bytes());
    let enc = encoding_rs::Encoding::for_label(charset.as_bytes()).unwrap_or(encoding_rs::UTF_8);
    let (cow, _, _) = enc.decode(&bytes);
    let name = cow.trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// R32 P2：RFC2231 continuation 文件名解码。
/// 形态：`filename*0*=utf-8''%E9%A1%B9%E7%9B%AE; filename*1*=%E6%8A%A5%E5%91%8A.pdf`
/// 或 `filename*0=xxx; filename*1=yyy`（后者无 charset/lang 前缀）。
/// 关键：按段号升序**先把百分号串拼起来再一次解码**——中文字符的 UTF-8 字节
/// 跨段切断时逐段解码会产出乱码。mailparse 0.18 在普通 `filename` 回退名在场时
/// 不合并 continuation（其 lib.rs:1832-1838 单测明示），故自行从原始头解出并优先采用。
fn decode_ext_param_continuation(raw_header: &[u8], key: &str) -> Option<String> {
    let text = String::from_utf8_lossy(raw_header);
    let prefix = format!("{key}*");
    let needle = prefix.to_ascii_lowercase();
    let mut segs: Vec<(usize, String, bool)> = Vec::new();
    // 按分号切参数段；头部值不含分号（百分号串里分号编码为 %3B）
    for part in text.split(';') {
        let part = part.trim();
        let Some((name, value)) = part.split_once('=') else {
            continue;
        };
        let name_lc = name.trim().to_ascii_lowercase();
        let Some(rest) = name_lc.strip_prefix(&needle) else {
            continue;
        };
        // rest = "<digits>" 或 "<digits>*"；纯数字段号，排除单一 filename*=。
        // R39 P2：必须记住是否带 `*`（extended），普通 continuation 的值里
        // 字面单引号（如 Bob's report）合法，不能被误当成 charset'lang' 前缀。
        let extended = rest.ends_with('*');
        let digits = rest.strip_suffix('*').unwrap_or(rest);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(idx) = digits.parse::<usize>() else {
            continue;
        };
        let value = value.trim().trim_matches('"').to_string();
        segs.push((idx, value, extended));
    }
    if segs.is_empty() {
        return None;
    }
    // 段号须连续从 0 起；重复段号取后者
    segs.sort_by_key(|(i, _, _)| *i);
    let mut dedup: Vec<(usize, String, bool)> = Vec::new();
    for (i, v, ext) in segs {
        if let Some(last) = dedup.last_mut()
            && last.0 == i
        {
            last.1 = v;
            last.2 = ext;
            continue;
        }
        dedup.push((i, v, ext));
    }
    if dedup.first()?.0 != 0 || dedup.iter().enumerate().any(|(n, (i, _, _))| n != *i) {
        return None;
    }
    // 首段可能带 charset'lang' 前缀；后续段只有值。拼成一条百分号串。
    // R39 P2：charset'lang' 前缀是 extended（段号带 `*`）形态的语法；普通
    // continuation（`filename*0=`）的值按字面处理，含单引号也原样保留。
    let mut charset = "UTF-8".to_string();
    let mut encoded = String::new();
    for (pos, (_, val, extended)) in dedup.iter().enumerate() {
        if pos == 0 && *extended && val.contains('\'') {
            let mut q = val.splitn(3, '\'');
            let cs = q.next().unwrap_or("").trim();
            let _lang = q.next();
            let v = q.next().unwrap_or("");
            if !cs.is_empty() {
                charset = cs.to_string();
            }
            encoded.push_str(v);
        } else {
            encoded.push_str(val);
        }
    }
    if encoded.is_empty() {
        return None;
    }
    let bytes = percent_decode(encoded.as_bytes());
    let enc = encoding_rs::Encoding::for_label(charset.as_bytes()).unwrap_or(encoding_rs::UTF_8);
    let (cow, _, _) = enc.decode(&bytes);
    let name = cow.trim().to_string();
    (!name.is_empty()).then_some(name)
}

fn percent_decode(input: &[u8]) -> Vec<u8> {
    let hex = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%'
            && i + 2 < input.len()
            && let (Some(hi), Some(lo)) = (hex(input[i + 1]), hex(input[i + 2]))
        {
            out.push(hi * 16 + lo);
            i += 3;
            continue;
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

/// 附件收集（§6.1：Content-Disposition attachment 或带 filename 的 part）
fn collect_attachments(mail: &mailparse::ParsedMail) -> Vec<IncomingAttach> {
    let mut out = Vec::new();
    walk_attachments(mail, &mut out);
    out
}

fn walk_attachments(mail: &mailparse::ParsedMail, out: &mut Vec<IncomingAttach>) {
    let cd = mail.get_content_disposition();
    let named = cd.params.contains_key("filename") || mail.ctype.params.contains_key("name");
    // 只有「显式 attachment」或「带 filename/name 的叶子 part」才当附件。
    // 带 name 的 multipart 容器（转发链里常见）必须继续递归，否则内层附件的
    // 正文与文件都拿不到，整封只剩一个空壳（审计 P1-19）。
    let leaf = mail.subparts.is_empty();
    if cd.disposition == mailparse::DispositionType::Attachment || (named && leaf) {
        // 优先取 RFC 2231 扩展参数（中文名），回退 mailparse 已解码的普通参数。
        // 双写形态下 mailparse 会丢掉 filename*，导致中文名永久变 ASCII 占位。
        use mailparse::MailHeaderMap;
        let headers = mail.get_headers();
        let header_raw = |key: &str| -> &[u8] {
            headers
                .get_first_header(key)
                .map(|h| h.get_value_raw())
                .unwrap_or_default()
        };
        let cd_raw = header_raw("Content-Disposition");
        let ct_raw = header_raw("Content-Type");
        // R32：continuation 段优先——mailparse 在 ASCII 回退名在场时不合并段，
        // 单靠 decode_ext_param（只认 filename*=）会永久退化为 report.pdf 占位名。
        let filename = decode_ext_param_continuation(cd_raw, "filename")
            .or_else(|| decode_ext_param_continuation(ct_raw, "name"))
            .or_else(|| decode_ext_param(cd_raw, "filename"))
            .or_else(|| decode_ext_param(ct_raw, "name"))
            .or_else(|| cd.params.get("filename").cloned())
            .or_else(|| mail.ctype.params.get("name").cloned())
            .unwrap_or_else(|| "attachment".into());
        let data = match mail.get_body_raw() {
            Ok(d) => d,
            Err(_) => {
                // 附件传输编码损坏时旧实现 `if let Ok` 直接跳过，用户完全
                // 看不到「曾有附件」，EML 导出/另存/转发也一并漏掉。用未解
                // 编码的原始字节占位，保证附件行存在且用户可见。
                eprintln!("[recv] 附件 {filename} 传输编码解码失败，保留原始字节");
                match mail.get_body_encoded() {
                    mailparse::body::Body::Base64(b) | mailparse::body::Body::QuotedPrintable(b) => {
                        b.get_raw().to_vec()
                    }
                    mailparse::body::Body::SevenBit(b) | mailparse::body::Body::EightBit(b) => {
                        b.get_raw().to_vec()
                    }
                    mailparse::body::Body::Binary(b) => b.get_raw().to_vec(),
                }
            }
        };
        out.push(IncomingAttach {
            filename,
            mime: mail.ctype.mimetype.clone(),
            data,
        });
        return; // 附件 part 不再递归
    }
    for sub in &mail.subparts {
        walk_attachments(sub, out);
    }
}

/// 收件入库（M4 §6.1）：remote_uid（UNIQUE）+ message_id 双重去重；分词影子列；
/// unread 按 \Seen；附件走两级存储。返回新增封数。
/// （生产走收件线程的 conn 版；本 AppState 薄壳服务于单测与同步调用）
#[cfg_attr(not(test), allow(dead_code))]
pub fn store_incoming(state: &AppState, mails: &[IncomingMail]) -> Result<usize, String> {
    let data_dir = state.data_dir();
    state.with_conn(|conn| store_incoming_conn(conn, &data_dir, mails, MailDest::Inbox))
}

/// UV 变化后的 remote_uid 迁移（message_id 分支与 C3 的无 ID 指纹分支共用）。
/// 候选行里只要出现**同一 UV**（服务器上确实有两封同内容邮件/群发副本），
/// 就按合法重复处理，不迁移也不跳过；否则把最旧一行的 remote_uid 迁到新值，
/// 保留已读/星标/本地附件，返回 Some(id) 让调用方跳过 INSERT。
///
/// 返回被迁移行的 id 而非 bool：若该行是占位行（超限/漏 UID 未下载正文与附件），
/// 调用方须在 continue 前调用 `backfill_placeholder_conn` 回填——否则 UV 变化
/// 重拉命中时只改 UID 不回填，用户以为重拉成功但正文/附件仍缺（第六轮 P3-2）。
fn remap_old_uidvalidity(
    conn: &mut rusqlite::Connection,
    candidates: Vec<(i64, String)>,
    uv: u32,
    new_remote: Option<&str>,
) -> Result<Option<i64>, String> {
    let Some(new_remote) = new_remote else {
        return Ok(None);
    };
    let mut remap: Option<i64> = None;
    for (id, ru) in candidates {
        if remote_uidvalidity(&ru) == Some(uv) {
            return Ok(None);
        }
        remap.get_or_insert(id);
    }
    let Some(id) = remap else {
        return Ok(None);
    };
    conn.execute(
        "UPDATE emails SET remote_uid = ?2 WHERE id = ?1",
        rusqlite::params![id, new_remote],
    )
    .map_err(e)?;
    Ok(Some(id))
}

/// remap 命中后：若旧行是占位行则用本次重拉到的完整正文/附件回填。
/// 与 remote_uid 命中分支（`:1395-1412`）同口径，避免 UV 变化路径漏回填。
fn backfill_if_placeholder_after_remap(
    conn: &mut rusqlite::Connection,
    data_dir: &Path,
    id: i64,
    m: &IncomingMail,
) -> Result<(), String> {
    let placeholder: bool = conn
        .query_row("SELECT COALESCE(placeholder,0) FROM emails WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .map_err(e)?;
    if placeholder {
        backfill_placeholder_conn(conn, data_dir, id, m)?;
    }
    Ok(())
}

/// 存量占位行识别（v13 之前没有 placeholder 列）：这些文案均由本程序生成，
/// 前缀固定；只用于旧库迁移/兜底，新行一律以列为准。
fn looks_like_placeholder_body(body: &str) -> bool {
    // 复查五 P2-1：仅凭「（该邮件」前缀会误伤以该词开头的正常正文，重拉时
    // 被当成占位回填覆盖（数据损坏）。必须同时命中文案固定尾部——本程序
    // 生成的两种占位正文都以「正文与附件未下载/未保存。」收束，用户正文
    // 极难巧合同时满足，与 db.rs migrate_v13 的 SQL 口径一致。
    body.starts_with("（该邮件")
        && (body.contains("正文与附件未下载。") || body.contains("正文与附件未保存。"))
}

/// 统一写附件 + 回写统计，正常入库与占位回填共用（复查四 P1-3）。
fn write_incoming_attachments(
    tx: &rusqlite::Connection,
    root: &Path,
    email_id: i64,
    attachments: &[IncomingAttach],
    limit: u64,
    written: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let month = month_dir_conn(tx, email_id);
    for a in attachments {
        insert_attachment(
            &AttachCtx {
                tx,
                root,
                month: &month,
                email_id,
                limit,
            },
            &safe_filename(&a.filename),
            &a.mime,
            &a.data,
            written,
        )?;
    }
    sync_attach_stats(tx, email_id)
}

/// 占位行回填：用重拉到的完整邮件覆盖正文/头/附件，保留本地状态（未读/星标/
/// 已读回写标志）与原 received_at。任何失败整封回滚并清理已写盘文件。
fn backfill_placeholder_conn(
    conn: &mut rusqlite::Connection,
    data_dir: &Path,
    id: i64,
    m: &IncomingMail,
) -> Result<(), String> {
    let root = attach_root_of(data_dir);
    let tx = conn.transaction().map_err(e)?;
    let limit = inline_limit_conn(&tx);
    let st = tokenize(&m.subject);
    let bt = tokenize(&m.body_text);
    let tk = thread_key_of(&m.subject);
    let changed = tx
        .execute(
            "UPDATE emails SET subject = ?2, from_addr = ?3, from_name = ?4,
                    to_addrs = ?5, cc_addrs = ?6, body_text = ?7, body_kind = ?8,
                    body_html = ?9, raw_headers = ?10, too_large = 0, placeholder = 0,
                    subject_tokens = ?11, body_tokens = ?12, thread_key = ?13
             WHERE id = ?1 AND placeholder = 1
               AND (too_large = 1
                    OR (body_text LIKE '（该邮件%'
                        AND (body_text LIKE '%正文与附件未下载。%'
                          OR body_text LIKE '%正文与附件未保存。%')))
             ",
            rusqlite::params![
                id,
                m.subject,
                m.from_addr,
                m.from_name,
                m.to_addrs,
                m.cc_addrs,
                m.body_text,
                m.body_kind,
                m.body_html,
                m.raw_headers,
                st,
                bt,
                tk,
            ],
        )
        .map_err(e)?;
    if changed == 0 {
        // 并发下另一个连接已回填/删除：按普通重复处理，不重复写附件
        return Ok(());
    }
    let mut written: Vec<PathBuf> = Vec::new();
    let result = write_incoming_attachments(&tx, &root, id, &m.attachments, limit, &mut written);
    match result {
        // 复查五 P3-3：commit 失败同样要清理已落盘附件，否则 DB 回滚后
        // 文件残留成孤儿（与正常入库路径及下方 Err 分支口径一致）
        Ok(()) => tx.commit().inspect_err(|_| {
            for f in &written {
                let _ = std::fs::remove_file(f);
            }
        }).map_err(e),
        Err(err) => {
            drop(tx);
            for f in &written {
                let _ = std::fs::remove_file(f);
            }
            Err(err)
        }
    }
}

/// 收件入库核心（独立连接版：收件线程使用，不依赖 AppState）。
/// 每封邮件一个事务：正文行 + 附件行原子提交（避免"正文已入库、附件缺失"的半状态）；
/// 单封失败回滚该封并中止整批（已提交的前序邮件保留，与 §6.1 取舍一致）。
pub fn store_incoming_conn(
    conn: &mut rusqlite::Connection,
    data_dir: &Path,
    mails: &[IncomingMail],
    dest: MailDest,
) -> Result<usize, String> {
    let root = attach_root_of(data_dir);
    let limit = inline_limit_conn(conn);
    let mut added = 0usize;
    // 分目标形态：收件箱（in/inbox/received/未读跟随 \Seen）；
    // 发件箱（out/sent/sent，恒已读）。remote_uid 加 "sent:" 前缀——
    // UIDVALIDITY 按邮箱独立，两箱的 v/u 可能相撞，前缀防唯一索引冲突。
    let (direction, folder, status, unread_of, remote_prefix) = match dest {
        MailDest::Inbox => ("in", "inbox", "received", None, ""),
        MailDest::Sent => ("out", "sent", "sent", Some(false), "sent:"),
    };
    // 本账号地址（小写）：联系人采集时排除“自己”（整批只读一次 settings）
    let self_l = super::contacts::self_addr_conn(conn);
    for m in mails {
        // 服务器未给 UIDVALIDITY 时不再编造 "0:uid" 键：写 NULL，只按 message_id 去重，
        // 否则 UV 从「缺失」变成真实值后，新旧键互不命中 → 整箱重复入库
        let remote: Option<String> =
            (m.uidvalidity != 0).then(|| format!("{remote_prefix}{}:{}", m.uidvalidity, m.uid));
        // 去重口径（审计 P1-12 / P1-13）：
        // ① remote_uid 命中 → 这个 UID 已入库，跳过。
        // ② message_id 命中「旧 UIDVALIDITY」的远端行 → 服务器重编号了：把这行的
        //    remote_uid 迁到新值，保留已读/星标/本地附件，不重复入库。
        // ③ message_id 命中「同一 UIDVALIDITY」的远端行但 UID 不同 → 服务器上确实
        //    有两封同 ID 的邮件（群发副本、归档再投），属于合法重复，各存一行。
        // ④ message_id 命中本地行（remote_uid IS NULL，本地已发送/草稿副本）→
        //    服务器已有同一封，跳过插入。
        if let Some(remote_uid) = remote.as_deref() {
            // 复查四 P1-3：命中占位行必须用重拉到的完整正文/附件回填，
            // 否则「清游标重拉」永远被去重挡住，正文/附件永久缺失。
            let existing: Option<(i64, bool, String)> = conn
                .query_row(
                    "SELECT id, placeholder, COALESCE(body_text,'')
                     FROM emails WHERE remote_uid = ?1",
                    [remote_uid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(e)?;
            if let Some((id, placeholder, body)) = existing {
                if placeholder || looks_like_placeholder_body(&body) {
                    backfill_placeholder_conn(conn, data_dir, id, m)?;
                }
                continue;
            }
        }
        if !m.message_id.is_empty() {
            let existing: Vec<(i64, String)> = {
                let mut stmt = conn
                    .prepare(
                        "SELECT id, remote_uid FROM emails
                          WHERE message_id = ?1 AND direction = ?2 AND remote_uid IS NOT NULL",
                    )
                    .map_err(e)?;
                let rows = stmt
                    .query_map(rusqlite::params![m.message_id, direction], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                    })
                    .map_err(e)?;
                rows.filter_map(Result::ok).collect()
            };
            if let Some(remapped_id) =
                remap_old_uidvalidity(conn, existing, m.uidvalidity, remote.as_deref())?
            {
                backfill_if_placeholder_after_remap(conn, data_dir, remapped_id, m)?;
                continue;
            }
            // ④ 本地副本（无 remote_uid）已存在 → 不再插入
            let local: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM emails
                        WHERE message_id = ?1 AND direction = ?2 AND folder = ?3
                          AND remote_uid IS NULL)",
                    rusqlite::params![m.message_id, direction, folder],
                    |r| r.get(0),
                )
                .map_err(e)?;
            if local {
                continue;
            }
        } else if let (Some(ts), Some(new_remote)) = (m.internal_date, remote.as_deref()) {
            // C3：R21 选了「message_id 优先」去重，但无 Message-ID 头的邮件
            // （系统通知/告警/部分网关）整块跳过 → UV 变化时新旧 remote_uid
            // 全不同，每封都 INSERT，旧行永久滞留。用 (发件人, 主题,
            // INTERNALDATE) 作稳定指纹找旧 UV 行并 remap，口径与 message_id
            // 分支一致。无 INTERNALDATE 时无法稳定比对（入库用 now），维持旧行为。
            let existing: Vec<(i64, String)> = {
                let mut stmt = conn
                    .prepare(
                        "SELECT id, remote_uid FROM emails
                          WHERE (message_id IS NULL OR message_id = '')
                            AND direction = ?1 AND folder = ?2
                            AND from_addr = ?3 AND subject = ?4
                            AND COALESCE(received_at, sent_at) = ?5
                            AND remote_uid IS NOT NULL",
                    )
                    .map_err(e)?;
                let rows = stmt
                    .query_map(
                        rusqlite::params![direction, folder, m.from_addr, m.subject, ts],
                        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
                    )
                    .map_err(e)?;
                rows.filter_map(Result::ok).collect()
            };
            if let Some(remapped_id) =
                remap_old_uidvalidity(conn, existing, m.uidvalidity, Some(new_remote))?
            {
                backfill_if_placeholder_after_remap(conn, data_dir, remapped_id, m)?;
                continue;
            }
        }
        let st = tokenize(&m.subject);
        let bt = tokenize(&m.body_text);
        let tk = thread_key_of(&m.subject);
        let now = now_epoch();
        let attach_bytes: i64 = m.attachments.iter().map(|a| a.data.len() as i64).sum();
        let unread = unread_of.unwrap_or(!m.seen);
        let ts = m.internal_date.unwrap_or(now);
        let (received_at, sent_at) = match dest {
            MailDest::Inbox => (Some(ts), None),
            MailDest::Sent => (None, Some(ts)),
        };

        let tx = conn.transaction().map_err(e)?;
        tx.execute(
            "INSERT INTO emails(direction, folder, status, from_addr, from_name, to_addrs,
                                cc_addrs, subject, body_text, body_kind, subject_tokens,
                                body_tokens, attach_cnt, attach_bytes, unread, remote_uid,
                                message_id, created_at, received_at, sent_at, too_large,
                                body_html, thread_key, raw_headers, placeholder)
             VALUES (?17, ?18, ?19, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                     ?13, ?14, ?15, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
            rusqlite::params![
                m.from_addr,
                m.from_name,
                m.to_addrs,
                m.cc_addrs,
                m.subject,
                m.body_text,
                m.body_kind,
                st,
                bt,
                m.attachments.len() as i64,
                attach_bytes,
                unread,
                remote.as_deref(),
                m.message_id,
                now,
                ts,
                direction,
                folder,
                status,
                received_at,
                sent_at,
                m.too_large,
                m.body_html,
                tk,
                m.raw_headers,
                m.placeholder,
            ],
        )
        .map_err(e)?;
        let id = tx.last_insert_rowid();
        let mut written: Vec<PathBuf> = Vec::new();
        let stored = write_incoming_attachments(&tx, &root, id, &m.attachments, limit, &mut written);
        let stored = stored.and_then(|()| {
            // 联系人采集（v4，2026-11-09 口径修正）：与邮件行同事务落库。
            // 只把「直接往来」计入 hits（收件=发件人；发件=收件人/抄送），
            // 收件的其余 To/Cc 仅入库供联想、不计数；单封去重并排除自己。
            // 时间用 ts（INTERNALDATE，邮件实际时间）而非 now（入库瞬间）——
            // 否则历史邮件首次收取时联系人"最近联系"会全部变成今天。
            let (direct, visible) = super::contacts::participants(
                direction,
                &m.from_addr,
                &m.from_name,
                &m.to_addrs,
                &m.cc_addrs,
                "",
                &self_l,
            );
            for (addr, name) in direct {
                super::contacts::upsert_conn(&tx, &addr, &name, ts).map_err(e)?;
            }
            for (addr, name) in visible {
                super::contacts::touch_conn(&tx, &addr, &name, ts).map_err(e)?;
            }
            Ok(())
        });
        match stored {
            Ok(()) => {
                // 第十轮 P2-1：commit 失败同样要清已写盘附件（与 backfill_placeholder_conn
                // 的 inspect_err 同口径）——`?` 直接返回会让 DB 回滚但 .gz 残留成孤儿，
                // 且 insert_attachment 的序号避让会跳过该序号。
                tx.commit()
                    .inspect_err(|_| {
                        for f in &written {
                            let _ = std::fs::remove_file(f);
                        }
                    })
                    .map_err(e)?;
                added += 1;
            }
            Err(err) => {
                // 事务 drop 即回滚；清理本封已写盘的独立附件文件
                drop(tx);
                for f in &written {
                    let _ = std::fs::remove_file(f);
                }
                return Err(err);
            }
        }
    }
    Ok(added)
}

/// 本地已读 + 服务器 \Seen 回写（§6.1）：
/// 参数快照在调用线程（协议回调内，纯本地查询）完成后，
/// 网络回写交由调用方 spawn 的线程执行（fetcher 不依赖 AppState）。
/// 同步语义版（单测验证回写参数）；生产路径见 seen worker（mail::seen）。
#[cfg_attr(not(test), allow(dead_code))]
pub fn mark_seen(state: &AppState, fetcher: &dyn MailFetcher, id: i64) -> Result<(), String> {
    // 本地置已读（幂等；无 remote_uid 时仅本地）；写库失败直接返回，不静默继续
    mark_read(state, id)?;
    let Some(p) = seen_params_of(state, id) else {
        return Ok(()); // 本地邮件（草稿/已发送）或凭据缺失：仅本地已读
    };
    fetcher.mark_seen(
        &p.host,
        p.port,
        p.security,
        &p.account,
        &p.password,
        p.uidvalidity,
        p.uid,
    )
}

/// 已读回写的参数快照（无网络操作；worker 取快照后可自由移交线程）
pub struct SeenParams {
    pub host: String,
    pub port: u16,
    pub security: TlsMode,
    pub account: String,
    pub password: String,
    pub uidvalidity: u32,
    pub uid: u32,
}

/// 从 `remote_uid`（形如 `12:345` 或 `sent:12:345`）取 UIDVALIDITY 段。
/// 格式不符返回 None（历史脏数据/被手工改过的行不参与 UV 比较）。
fn remote_uidvalidity(remote: &str) -> Option<u32> {
    let (head, _uid) = remote.rsplit_once(':')?;
    let uv = head.rsplit_once(':').map(|(_, v)| v).unwrap_or(head);
    uv.parse().ok()
}

/// 取回写参数（本地已读由 mark_read 负责；此处读 remote/服务器参数/凭据）。
/// 无 remote_uid（本地草稿/out 已发送）或凭据缺失返回 None（静默跳过回写）。
pub fn seen_params_of(state: &AppState, id: i64) -> Option<SeenParams> {
    // 单层 ?：闭包返回 Option<String>（None = 非 in 邮件/已删除），None 即跳过回写
    let remote = state.with_conn(|conn| {
        conn.query_row(
            "SELECT remote_uid FROM emails WHERE id = ?1 AND direction = 'in'",
            [id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .unwrap_or(None)
    })?;
    let (v, u) = remote.split_once(':')?;
    let uidvalidity = v.parse().ok()?;
    let uid = u.parse().ok()?;
    let p = state.imap_params()?;
    Some(SeenParams {
        host: p.host,
        port: p.port,
        security: p.security,
        account: p.account,
        password: p.password,
        uidvalidity,
        uid,
    })
}

#[cfg(test)]
#[path = "../tests/mail_recv.rs"]
mod tests;
