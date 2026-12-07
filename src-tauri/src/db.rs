//! SQLite 存储层（设计 §3/§4.2）
//!
//! - 单文件 `corpmail.db` 于 app_data_dir；`Mutex<Connection>` 全局单写者（§13-R6）
//! - WAL + NORMAL：读写不互阻（spike 实测写入吞吐足够）
//! - schema 含 emails / attachments / email_fts（FTS5 外部内容表）/ settings
//! - FTS5 行与 emails 行的一致性由 AI/AD/AU 触发器保证（事务内同步）
//! - 时间戳一律 epoch 秒（展示层 jiff 格式化）

use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// 每个数据库路径每进程只做一次 quick_check（审计 R24 独立复审 P2）。
/// 检查已移到后台线程（`spawn_quick_check`），此集合只由该线程访问：成功才入集合，
/// 失败不入集合——下次进程启动仍会重试并在恢复时清掉损坏标记。
static QUICK_CHECKED: OnceLock<Mutex<std::collections::HashSet<PathBuf>>> = OnceLock::new();

/// 打开（不存在则创建）数据库并完成 PRAGMA 与 schema 初始化。
///
/// 幂等：`user_version` 标记 schema 版本，未升级则跳过 DDL。
pub fn open(db_path: &Path) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(db_path)?;
    // 多连接并发写同一 WAL 库（主连接 + 发送 worker + 每轮收件 + 通知钩子）。
    // 默认 busy_timeout=0 时写冲突立即返回 SQLITE_BUSY，且上层多处 unwrap_or(false)
    // 会把它当成「条件不满足」静默吞掉；统一给 SQLite 10s 自旋等待窗口。
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    // WAL 自动 checkpoint 阈值（页）：默认 1000（≈4MB）即可，行此 pragma
    // 是显式固化该行为——防将来依赖环境差异。本应用无长读事务
    // （所有 with_conn 闭包均为短查询），autocheckpoint 不会被持续推迟
    conn.pragma_update(None, "wal_autocheckpoint", 1000)?;
    // SQLite 内建 lower() 只折 ASCII：Rust 侧 `to_lowercase()` 把「MÜLLER」
    // 折成「müller」，而 lower('MÜLLER@x.cn') 仍是「mÜller@x.cn」，instr
    // 永不为真——非 ASCII 姓名的高级筛选静默 0 命中。两侧统一用 Unicode 折叠。
    conn.create_scalar_function("unicode_lower", 1, rusqlite::functions::FunctionFlags::SQLITE_UTF8
        | rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC, |ctx| {
        let s = ctx.get::<String>(0)?;
        Ok(s.to_lowercase())
    })?;
    migrate(&mut conn)?;
    if crate::state::in_bootstrap_freeze() {
        crate::startup_stage("bootstrap: db schema ready");
    }
    // R24 D3 + 首启性能：quick_check 代价与库大小线性相关（实测 5 万封库约 49s），
    // 已从开库关键路径移出，改由 spawn_quick_check 在后台用独立连接跑一次。
    // 开库只做 PRAGMA 与结构迁移，不再全库扫描；后台失败仍写标记供 UI 提示。
    Ok(conn)
}

/// 锁竞争错误识别：SQLite 忙锁/schema 锁竞争报 `database is locked`（SQLITE_BUSY），
/// 与真实页/索引损坏（`malformed` / `corrupt`）是两回事。FTS5 校验倒排索引时要回
/// 外部内容表逐行比对，启动期五项修复 + 首轮收件密集写，很容易撞上这个瞬时错误。
/// 这类错误只说明检查那一刻有并发写，不代表邮件数据有问题，不能出损坏横幅。
pub(crate) fn is_lock_contention(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("database is locked")
        || lower.contains("database table is locked")
        || lower.contains("database is busy")
        || lower.contains("sqlite_busy")
        || lower.contains("sqlite_locked")
}

/// 锁竞争退避（秒）：启动期写密集集中在前十几秒，1/3/5s 三次基本能过。
const QUICK_CHECK_RETRY_DELAYS: [u64; 3] = [1, 3, 5];

/// 后台跑一次 `PRAGMA quick_check`，不阻塞启动与界面。
///
/// 用独立可读写连接（非只读）：FTS5 外部内容表的 quick_check 内部要写临时表，
/// 只读连接会报 `unable to validate the inverted index ... attempt to write a
/// readonly database`（实测）。WAL 下独立连接与主库读写不互阻，且检查期间不持
/// 主连接。真损坏才写 `corpmail.db.check-failed` 并回调上层追加启动横幅；
/// 瞬时锁竞争则退避重试，重试耗尽仅记日志、不出告警，下次启动仍会重试。
pub fn spawn_quick_check(
    db_path: PathBuf,
    on_failure: impl FnOnce(String) + Send + 'static,
) {
    if let Err(err) = std::thread::Builder::new()
        .name("corpmail-quick-check".into())
        .spawn(move || {
            let failed = quick_check_background(&db_path).err();
            crate::startup_stage("bootstrap: db quick_check done");
            if let Some(err) = failed {
                on_failure(err);
            }
        })
    {
        eprintln!("[db] 后台完整性检查线程启动失败：{err}");
    }
}

fn quick_check_background(db_path: &Path) -> Result<(), String> {
    let key = std::fs::canonicalize(db_path).unwrap_or_else(|_| db_path.to_path_buf());
    let checked = QUICK_CHECKED
        .get_or_init(|| Mutex::new(std::collections::HashSet::new()));
    let mut set = checked.lock().unwrap_or_else(|e| e.into_inner());
    if set.contains(&key) {
        return Ok(());
    }
    let conn = Connection::open(db_path).map_err(|e| e.to_string())?;
    conn.busy_timeout(std::time::Duration::from_secs(10))
        .map_err(|e| e.to_string())?;
    let marker = check_failed_marker(db_path);
    let mut attempt = 0usize;
    loop {
        match quick_check_report(&conn) {
            Ok(()) => {
                // 上次检查失败但本次恢复：清标记，避免横幅长期滞留
                if marker.exists() {
                    let _ = std::fs::remove_file(&marker);
                }
                set.insert(key);
                return Ok(());
            }
            Err(err) if is_lock_contention(&err) => {
                if attempt < QUICK_CHECK_RETRY_DELAYS.len() {
                    let delay = QUICK_CHECK_RETRY_DELAYS[attempt];
                    eprintln!(
                        "[db] 完整性检查遇瞬时锁竞争（第 {} 次）：{err}；{delay}s 后重试",
                        attempt + 1
                    );
                    std::thread::sleep(std::time::Duration::from_secs(delay));
                    attempt += 1;
                    continue;
                }
                // 重试耗尽仍撞锁：这不是数据损坏。不写标记、不出横幅；
                // 也不插入 QUICK_CHECKED，下次启动会再试一次。
                eprintln!("[db] 完整性检查因持续锁竞争跳过（不视为损坏）：{err}");
                return Ok(());
            }
            Err(err) => {
                let _ = std::fs::write(
                    &marker,
                    format!("数据库完整性检查失败：{err}\n请备份 corpmail.db 后检查磁盘。\n"),
                );
                eprintln!(
                    "[db] 完整性检查失败（不阻断启动）：{err}；标记 {}",
                    marker.display()
                );
                return Err(err);
            }
        }
    }
}

/// `PRAGMA quick_check`：返回 Ok(()) 表示「ok」，否则带 SQLite 原文错误。
pub fn quick_check_report(conn: &Connection) -> Result<(), String> {
    let result: String = conn
        .query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    if result.eq_ignore_ascii_case("ok") {
        Ok(())
    } else {
        Err(result)
    }
}

/// 数据库完整性失败标记路径（UI 提示用；存在即需提示）。
pub fn check_failed_marker(db_path: &Path) -> PathBuf {
    db_path.with_extension("db.check-failed")
}

/// schema 版本（结构性变更时 +1 并在 MIGRATIONS 追加增量）
const SCHEMA_VERSION: i64 = 14;

/// 增量迁移表：`MIGRATIONS[n]` = 从版本 n+1 升到 n+2 的 DDL
/// （只允许不可回退的加列/建索引/建表）
const MIGRATIONS: &[&str] = &[
    // v1 → v2：附件邮箱外键索引（级联删/详情附件查询免全表扫）
    // + AU 触发器收窄为列限定（unread/status 等更新不再引发 FTS 重写 churn）
    r#"
    CREATE INDEX IF NOT EXISTS idx_attach_email ON attachments(email_id);
    DROP TRIGGER IF EXISTS emails_au;
    CREATE TRIGGER emails_au AFTER UPDATE OF subject_tokens, body_tokens ON emails BEGIN
      INSERT INTO email_fts(email_fts, rowid, subject, body_text)
        VALUES('delete', old.id, old.subject_tokens, old.body_tokens);
      INSERT INTO email_fts(rowid, subject, body_text) VALUES (new.id, new.subject_tokens, new.body_tokens);
    END;
    "#,
];

fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v >= SCHEMA_VERSION {
        return Ok(());
    }
    // DDL 与 user_version 必须同进同退：旧实现分开提交，首次启动建库途中被杀
    // （关机/强退）→ 表已建而 user_version 仍为 0 → 下次启动 CREATE TABLE 冲突
    // → 打不开库 → 应用永久起不来（用户只能删库，等于清空数据）。
    // SQLite 的 DDL 支持事务，整体包进 transaction 后中断即完整回滚。
    let tx = conn.transaction()?;
    if v == 0 {
        // 新库：v1 基线 + 全部增量一次性建到当前版本
        tx.execute_batch(SCHEMA_V1)?;
    }
    // 增量逐级应用（v0 建完基线后从 v1 继续）；每级独立函数，便于做
    // "列是否已存在"这类幂等判断（SQLite 的 ADD COLUMN 无 IF NOT EXISTS）
    for from in (if v == 0 { 1 } else { v })..SCHEMA_VERSION {
        apply_step(&tx, from)?;
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()
}

/// 应用一级增量（from → from+1）
fn apply_step(tx: &Connection, from: i64) -> rusqlite::Result<()> {
    match from {
        1 => tx.execute_batch(MIGRATIONS[0]),
        2 => migrate_v3(tx),
        3 => migrate_v4(tx),
        4 => migrate_v5(tx),
        5 => migrate_v6(tx),
        6 => migrate_v7(tx),
        7 => migrate_v8(tx),
        8 => migrate_v9(tx),
        9 => migrate_v10(tx),
        10 => migrate_v11(tx),
        11 => migrate_v12(tx),
        12 => migrate_v13(tx),
        13 => migrate_v14(tx),
        _ => Ok(()),
    }
}

/// v2 → v3：收件大小上限的占位标记 + 已读回写批处理标志。
/// 加列用"先查 table_info 再 ALTER"（SQLite 不支持 ADD COLUMN IF NOT EXISTS）：
/// 事务已能保证原子性，这里再兜一层——历史上出现过进程被杀后残留半迁移库。
fn migrate_v3(tx: &Connection) -> rusqlite::Result<()> {
    // too_large：1 = 邮件超过单封上限，只拉了信头（正文为占位说明）
    if !emails_has_column(tx, "too_large")? {
        tx.execute_batch("ALTER TABLE emails ADD COLUMN too_large INTEGER NOT NULL DEFAULT 0")?;
    }
    // seen_pending：1 = 本地已读但服务器 \Seen 尚未回写成功（worker 消费）
    if !emails_has_column(tx, "seen_pending")? {
        tx.execute_batch("ALTER TABLE emails ADD COLUMN seen_pending INTEGER NOT NULL DEFAULT 0")?;
    }
    // 部分索引：worker 每轮只扫待回写行，不为历史邮件做全表扫
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_seen_pending ON emails(seen_pending)
         WHERE seen_pending = 1",
    )
}

/// emails 表是否已有指定列（SQLite 无 ADD COLUMN IF NOT EXISTS，回退到先查后加）
fn emails_has_column(tx: &Connection, name: &str) -> rusqlite::Result<bool> {
    let mut stmt = tx.prepare("PRAGMA table_info(emails)")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let col: String = row.get(1)?;
        if col == name {
            return Ok(true);
        }
    }
    Ok(false)
}

/// v4 → v5：详情页 HTML 正文渲染。存**净化后的** HTML（纯文本仍存 body_text，
/// 供检索/列表预览/转发引用）；为空表示该邮件无 HTML 版式。
fn migrate_v5(tx: &Connection) -> rusqlite::Result<()> {
    if !emails_has_column(tx, "body_html")? {
        tx.execute_batch("ALTER TABLE emails ADD COLUMN body_html TEXT")?;
    }
    Ok(())
}

/// v6 → v7：星标（M2-1）。starred=1 的邮件在各信箱列表置顶
/// （ORDER BY starred DESC, 时间 DESC）。当时排序用的是
/// COALESCE(received_at, sent_at, created_at) 表达式（t），无法走索引，
/// 故未为此建索引；v11 落成派生列 sort_time 后已补 idx_folder_sort。
/// emails_au 触发器仅盯 subject/body_tokens 列，星标翻转不引发 FTS 重写。
fn migrate_v7(tx: &Connection) -> rusqlite::Result<()> {
    if !emails_has_column(tx, "starred")? {
        tx.execute_batch("ALTER TABLE emails ADD COLUMN starred INTEGER NOT NULL DEFAULT 0")?;
    }
    Ok(())
}

/// v7 → v8：会话视图归组键（M2-2，方案A）。thread_key = 规范化主题
/// （剥离 Re:/Fwd:/回复:/转发: 前缀链 + ASCII 小写折叠 + 去空白），同一主题
/// 往复归一组。可空：NULL=未回填（存量行启动时 backfill_thread_keys 一次性
/// 补），空串=空主题（归组查询按行独立，不串组）。索引服务于会话模式按
/// thread_key 分组扫描（新库/升级后均生效）
fn migrate_v8(tx: &Connection) -> rusqlite::Result<()> {
    if !emails_has_column(tx, "thread_key")? {
        tx.execute_batch("ALTER TABLE emails ADD COLUMN thread_key TEXT")?;
    }
    tx.execute_batch("CREATE INDEX IF NOT EXISTS idx_thread_key ON emails(thread_key)")?;
    Ok(())
}

/// v8 → v9：定时发送计划时刻（M4-2）。scheduled_at = epoch 秒，0 = 非定时；
/// 正值仅对草稿（folder/status = draft）有意义：到点由调度线程 enqueue 发送。
/// 部分索引只收待发行（scheduled_at 为正），调度扫描每 20s 查询 due 行
/// （scheduled_at 不晚于 now）不触碰全表
fn migrate_v9(tx: &Connection) -> rusqlite::Result<()> {
    if !emails_has_column(tx, "scheduled_at")? {
        tx.execute_batch("ALTER TABLE emails ADD COLUMN scheduled_at INTEGER NOT NULL DEFAULT 0")?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_scheduled_due ON emails(scheduled_at)
         WHERE scheduled_at > 0",
    )?;
    Ok(())
}

/// v9 → v10：原文排查（A5）+ 撰写页快捷短语（B2）。
/// - raw_headers：收件时保存的 RFC 5322 原始信头（首个空行前，UTF-8 lossy，
///   截断 64KB）。排查投递链路/编码/SPF 用（Received 链、Content-Type、charset
///   均为 ASCII）；存量行为空串，源码页提示「旧版本收取，未保存信头」。
/// - templates：邮件模板（纯文本 + HTML 双份，撰写页按当前模式插入）。
fn migrate_v10(tx: &Connection) -> rusqlite::Result<()> {
    if !emails_has_column(tx, "raw_headers")? {
        tx.execute_batch("ALTER TABLE emails ADD COLUMN raw_headers TEXT NOT NULL DEFAULT ''")?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS templates (
           id         INTEGER PRIMARY KEY AUTOINCREMENT,
           name       TEXT NOT NULL,
           body_text  TEXT NOT NULL DEFAULT '',
           body_html  TEXT NOT NULL DEFAULT '',
           created_at INTEGER NOT NULL DEFAULT 0,
           updated_at INTEGER NOT NULL DEFAULT 0
         );",
    )
}

/// v10 → v11：排序/查找索引（审计 R27）。
///
/// `sort_time` 为派生列（`COALESCE(received_at, sent_at, created_at)`：
/// 收件按收到时间、发出按发送时间、草稿按创建时间）。列表与会话都按它排，
/// 但 ORDER BY 表达式或 SELECT 别名只能走临时 B 树排序；落成 VIRTUAL 列后
/// ORDER BY 引列名即可命中索引（VIRTUAL 不占存储，查询时现算）。
///
/// 索引顺序对齐默认排序 `starred DESC, sort_time DESC, id DESC`：置顶前置
/// 意味着只建 `(folder, sort_time)` 反而不匹配，SQLite 仍会全量排序。
/// `starred` 写成 DESC 才与 ORDER BY 同向。
fn migrate_v11(tx: &Connection) -> rusqlite::Result<()> {
    if !emails_has_column(tx, "sort_time")? {
        tx.execute_batch(
            "ALTER TABLE emails ADD COLUMN sort_time INTEGER
               GENERATED ALWAYS AS (COALESCE(received_at, sent_at, created_at)) VIRTUAL",
        )?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_folder_sort
           ON emails(folder, starred DESC, sort_time DESC, id DESC);
         -- 回复链定位（in_reply_to / message_id 查询）与按发件人过滤
         CREATE INDEX IF NOT EXISTS idx_message_id ON emails(message_id, direction);
         CREATE INDEX IF NOT EXISTS idx_from_addr ON emails(from_addr);
         -- 侧栏未读角标：部分索引只收未读收件，count(*) 走索引不再全表 SUM
         -- （审计 R63）。folder 置首列即可，行集本身已由谓词限定
         CREATE INDEX IF NOT EXISTS idx_inbox_unread
           ON emails(folder) WHERE folder = 'inbox' AND unread = 1;",
    )
}

/// v11 → v12：已读回写归属账号（审计 R13）。
/// `seen_account` = 置 seen_pending 标志时的登录账号：worker 只回写当前账号的
/// 行——换账号后旧账号的 UID 在新账号邮箱里没有意义（会误标别人的邮件为已读），
/// 留在库里等切回原账号再回写。NULL（存量行）视为当前账号：判定不出归属，
/// 按旧行为处理，不留悬挂标志
fn migrate_v12(tx: &Connection) -> rusqlite::Result<()> {
    if !emails_has_column(tx, "seen_account")? {
        tx.execute_batch("ALTER TABLE emails ADD COLUMN seen_account TEXT")?;
    }
    Ok(())
}

/// v12 → v13：占位邮件标记（复查四 P1-3）。
/// 旧实现靠 too_large 或 body_text 前缀猜占位，无法与真实正文区分；
/// 显式列让 FETCH 漏 UID / 解析失败行在重拉命中 remote_uid 时可回填正文与附件。
/// 存量行按既有占位文案前缀一次性标记（都是本程序生成的固定文案）。
fn migrate_v13(tx: &Connection) -> rusqlite::Result<()> {
    if !emails_has_column(tx, "placeholder")? {
        tx.execute_batch("ALTER TABLE emails ADD COLUMN placeholder INTEGER NOT NULL DEFAULT 0")?;
        tx.execute_batch(
            "UPDATE emails SET placeholder = 1
              WHERE too_large = 1
                 OR (body_text LIKE '（该邮件%'
                     AND (body_text LIKE '%正文与附件未下载。%'
                       OR body_text LIKE '%正文与附件未保存。%'));",
        )?;
    }
    Ok(())
}

/// v13 → v14：联系人「手动改名」锁定标记。1 = 姓名由用户在联系人页手动
/// 新增/编辑，自动采集（收/发件 From/To 显示名）与 backfill 都不得覆盖——
/// 旧实现无条件用邮件头显示名覆盖，用户手改的备注/姓名静默丢失。
fn migrate_v14(tx: &Connection) -> rusqlite::Result<()> {
    // 从 v11 以下升级的库可能尚未建 contacts（v4 增量），先幂等建表——
    // 旧实现直接 PRAGMA table_info(contacts) 会报 "no such table"。
    migrate_v4(tx)?;
    if !contacts_has_column(tx, "manual_name")? {
        tx.execute_batch(
            "ALTER TABLE contacts ADD COLUMN manual_name INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    Ok(())
}

fn contacts_has_column(tx: &Connection, name: &str) -> rusqlite::Result<bool> {
    let mut stmt = tx.prepare("PRAGMA table_info(contacts)")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let col: String = row.get(1)?;
        if col == name {
            return Ok(true);
        }
    }
    Ok(false)
}

/// v5 → v6：密送（BCC）。仅站内存档用（自己发出的邮件记住密送了谁，
/// 与 cc 同为逗号分隔纯地址；发出的 MIME 头不含 Bcc（lettre drop_bcc 语义），
/// 收到的邮件恒为空（IMAP 同步副本无 Bcc 头），展示层有值才渲染。
fn migrate_v6(tx: &Connection) -> rusqlite::Result<()> {
    if !emails_has_column(tx, "bcc_addrs")? {
        tx.execute_batch("ALTER TABLE emails ADD COLUMN bcc_addrs TEXT NOT NULL DEFAULT ''")?;
    }
    Ok(())
}

/// v3 → v4：联系人库（姓名 + 邮件地址），自动采集收/发件地址，
/// 撰写页按姓名或地址模糊匹配。addr 主键 NOCASE：大小写不敏感去重。
/// name 索引支持按姓名检索（LIKE 前缀/包含仍走扫描，但 8 条 LIMIT 下可接受）。
fn migrate_v4(tx: &Connection) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS contacts (
           addr       TEXT PRIMARY KEY COLLATE NOCASE,
           name       TEXT NOT NULL DEFAULT '',
           updated_at INTEGER NOT NULL DEFAULT 0,
           hits       INTEGER NOT NULL DEFAULT 1
         );
         CREATE INDEX IF NOT EXISTS idx_contacts_name ON contacts(name);",
    )
}

/// 初始 schema（设计 §3 DDL + §4.2 触发器，v1）。
///
/// 全部语句 `IF NOT EXISTS`：与 migrate 的事务配合，使"建库途中被杀 → 重入"
/// 成为幂等操作（即使事务未能完整回滚，残留对象也不会阻断下次启动）。
const SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS emails (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  direction     TEXT NOT NULL,                -- 'in' 收件 | 'out' 发出（含草稿）
  folder        TEXT NOT NULL,                -- 'inbox'|'sent'|'draft'
  status        TEXT NOT NULL DEFAULT 'draft',
                -- out: draft|queued|sending|sent|failed；in: 'received'（固定）
  subject       TEXT NOT NULL DEFAULT '',
  from_addr     TEXT NOT NULL,                -- in=对方地址；out=登录账号
  from_name     TEXT DEFAULT '',              -- in=对方显示名
  to_addrs      TEXT NOT NULL,                -- 逗号分隔纯地址
  cc_addrs      TEXT DEFAULT '',
  body_text     TEXT DEFAULT '',              -- 纯文本（检索与展示源）
  body_kind     TEXT DEFAULT 'plain',         -- 收件正文原始类型 plain|html
  subject_tokens TEXT NOT NULL DEFAULT '',    -- jieba 预分词空格串（FTS 索引源，M5 写入）
  body_tokens   TEXT NOT NULL DEFAULT '',     -- 同上
  attach_cnt    INTEGER NOT NULL DEFAULT 0,   -- 列表 📎 冗余
  attach_bytes  INTEGER NOT NULL DEFAULT 0,   -- 附件原始总大小
  unread        INTEGER NOT NULL DEFAULT 1,   -- 仅 inbox 用（0/1）
  remote_uid    TEXT,                         -- IMAP: '{uidvalidity}:{uid}'（去重键）
  message_id    TEXT,                         -- Message-ID 头（回复链定位）
  in_reply_to   INTEGER,                      -- 本地回复链（指向被回复邮件 id）
  error         TEXT,                         -- failed 原因
  created_at    INTEGER NOT NULL,             -- epoch 秒
  sent_at       INTEGER,                      -- out 终态时间 epoch 秒
  received_at   INTEGER                       -- in 收到时间 epoch 秒
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_remote ON emails(remote_uid);
CREATE INDEX IF NOT EXISTS idx_folder_time ON emails(folder, created_at DESC);

CREATE TABLE IF NOT EXISTS attachments (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  email_id    INTEGER NOT NULL REFERENCES emails(id) ON DELETE CASCADE,
  filename    TEXT NOT NULL,
  mime        TEXT DEFAULT 'application/octet-stream',
  size_orig   INTEGER NOT NULL,
  size_gz     INTEGER NOT NULL,
  storage     TEXT NOT NULL DEFAULT 'inline',  -- 'inline' DB 内 BLOB | 'file' 独立文件
  data        BLOB,                             -- inline 时的 gzip 流
  file_path   TEXT,                             -- attachments/{YYYY-MM}/{email_id}/{n}_{name}.gz
  sha256      TEXT NOT NULL,
  detached    INTEGER NOT NULL DEFAULT 0        -- 大附件文件已被清理（元数据保留）
);

-- 全文检索：FTS5 外部内容表（不存原文副本；分词在应用层完成后空格拼接入库，设计 §4）
-- 列名与内容表 emails 对齐（subject / body_text）：FTS5 外部内容表按列名回查内容表
-- （count(*) 等路径），列名错位在 SQLite 3.45 会触发 "no such column"（3.54 已不敏感）
CREATE VIRTUAL TABLE IF NOT EXISTS email_fts USING fts5(
  subject, body_text,
  content='emails', content_rowid='id',
  tokenize='unicode61', prefix='2 3'
);
-- 触发器：emails 行变化时同步 FTS。
-- 索引源为预分词影子列 subject_tokens/body_tokens（设计 §4.1：分词在应用层完成，
-- SQL 触发器无法调 jieba，故由写入方先分词落列、触发器搬运列值进 FTS）。
-- 外部内容表的 'delete' 命令要求提供与建索引时相同的值 → 删除同样取影子列。
CREATE TRIGGER IF NOT EXISTS emails_ai AFTER INSERT ON emails BEGIN
  INSERT INTO email_fts(rowid, subject, body_text) VALUES (new.id, new.subject_tokens, new.body_tokens);
END;
CREATE TRIGGER IF NOT EXISTS emails_ad AFTER DELETE ON emails BEGIN
  INSERT INTO email_fts(email_fts, rowid, subject, body_text)
    VALUES('delete', old.id, old.subject_tokens, old.body_tokens);
END;
CREATE TRIGGER IF NOT EXISTS emails_au AFTER UPDATE OF subject_tokens, body_tokens ON emails BEGIN
  INSERT INTO email_fts(email_fts, rowid, subject, body_text)
    VALUES('delete', old.id, old.subject_tokens, old.body_tokens);
  INSERT INTO email_fts(rowid, subject, body_text) VALUES (new.id, new.subject_tokens, new.body_tokens);
END;

CREATE TABLE IF NOT EXISTS settings (k TEXT PRIMARY KEY, v TEXT NOT NULL);
"#;

/// 多行查询（prepare → query_map → collect 的共用封装；mail/clean 复用，消除散落的样板）
pub fn collect_rows<T>(
    conn: &Connection,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
    map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params, map)?;
    rows.collect()
}

/// settings 读写（TEXT 键值，业务层负责类型转换与默认值）
pub mod settings {
    use rusqlite::{Connection, OptionalExtension};

    pub fn get(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
        conn.query_row("SELECT v FROM settings WHERE k = ?1", [key], |r| r.get(0))
            .optional()
    }

    pub fn set(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
        conn.execute(
            "INSERT INTO settings(k, v) VALUES (?1, ?2)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            [key, value],
        )?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/db.rs"]
mod tests;
