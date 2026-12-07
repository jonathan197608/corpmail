//! mail 模块单元测试（自 src/mail/mod.rs 内联 #[cfg(test)] mod tests 集中迁移；
//! 经 #[path] 引入回原模块，use super::* 保留白盒语义）

use super::*;
use crate::state::AppState;

// R45：钉死「body_html 只按候选行懒读」——trace 回调只接受 fn 指针，
// 用静态缓冲收集 SQL（测试单线程执行，见门禁 --test-threads=1）。
static TRACED_SQL: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
fn trace_sql(sql: &str) {
    TRACED_SQL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(sql.to_owned());
}

#[test]
fn sanitize_html_removes_xss_vectors() {
    let raw = r#"<p style="color:red">hi<script>alert(1)</script><img src="x" onerror="alert(1)"><a href="javascript:alert(1)">link</a></p>"#;
    let out = sanitize_html(raw);
    let lower = out.to_lowercase();
    assert!(!lower.contains("<script"), "应移除 script：{out}");
    assert!(!lower.contains("onerror"), "应移除事件属性：{out}");
    assert!(!lower.contains("javascript:"), "应移除危险 URL：{out}");
    assert!(out.contains("hi"), "正文内容应保留：{out}");
    assert!(out.contains("color:red"), "内联样式应保留：{out}");
}

#[test]
fn r41_protocol_relative_remote_images_go_through_proxy() {
    // R41 P2：协议相对 URL（//host/path）在 WebView 里会按页面 scheme
    // 直连第三方，绕过代理端的 SSRF 校验与「不直连远程图」隐私开关。
    let out = sanitize_html(r#"<img src="//tracker.example/p.png">"#);
    assert!(
        out.contains("/proxy/image?url=https%3A%2F%2Ftracker.example%2Fp.png"),
        "img src 的协议相对 URL 须按 https 绝对化后走代理：{out}"
    );
    assert!(!out.contains("src=\"//"), "不得放行直连第三方的协议相对 URL：{out}");
    let css = sanitize_html(r#"<div style="background:url(//tracker.example/b.png)">x</div>"#);
    assert!(
        css.contains("/proxy/image?url=https%3A%2F%2Ftracker.example%2Fb.png"),
        "CSS url() 的协议相对 URL 同样须走代理：{css}"
    );
    assert!(!css.contains("url(//"), "CSS 不得放行协议相对 URL：{css}");
}

#[test]
fn r42_backslash_url_variants_go_through_proxy() {
    // R42 P1：URL 标准把 `\` 与 `/` 在 special scheme 下等价看待，
    // `https:/\host/x`、`\\host\x`、`/\host/x` 在 WebView 中都会规范化成
    // 直连第三方的绝对 URL，绕过代理 SSRF 校验与隐私开关。R41 只堵了 `//`。
    for (raw, label) in [
        (r#"<img src="https:/\tracker.example/p.png">"#, "https 单斜杠+反斜杠"),
        (r#"<img src="http:/\tracker.example/p.png">"#, "http 单斜杠+反斜杠"),
        (r#"<img src="\\tracker.example\p.png">"#, "UNC 双反斜杠"),
        (r#"<img src="/\tracker.example/p.png">"#, "单斜杠+反斜杠"),
    ] {
        let out = sanitize_html(raw);
        assert!(
            out.contains("/proxy/image?url="),
            "{label} 须走代理，不得直连：{out}"
        );
        assert!(
            !out.contains("tracker.example\""),
            "{label} 的 src 不得残留远程主机字面：{out}"
        );
    }
    // CSS url() 与 img src 共用同一真源
    let css = sanitize_html(r#"<div style="background:url(https:/\tracker.example/b.png)">x</div>"#);
    assert!(css.contains("/proxy/image?url="), "CSS 反斜杠变体须走代理：{css}");
    assert!(
        !css.contains("url(https:") && !css.contains("url(//"),
        "CSS 不得残留直连远程 URL（代理 URL 里的编码主机名不算）：{css}"
    );
}

#[test]
fn r41_image_mime_of_name_matches_preview_kind() {
    // R41 P2：preview_kind_of 用扩展名判 img、附件 view 端点也必须能用同一
    // 扩展名推断白名单 MIME 内联，否则 octet-stream + pic.png 显示按钮却破图。
    for (name, mime) in [
        ("pic.png", "image/png"),
        ("pic.PNG", "image/png"),
        ("pic.jpg", "image/jpeg"),
        ("pic.jpeg", "image/jpeg"),
        ("pic.gif", "image/gif"),
        ("pic.webp", "image/webp"),
        ("pic.bmp", "image/bmp"),
        ("pic.avif", "image/avif"),
    ] {
        assert_eq!(image_mime_of_name(name), Some(mime), "{name} 推断 MIME");
        assert_eq!(preview_kind_of("application/octet-stream", name), "img", "{name}");
    }
    assert_eq!(image_mime_of_name("pic.ico"), None);
    assert_eq!(preview_kind_of("application/octet-stream", "pic.ico"), "");
}

#[test]
fn sanitize_html_rewrites_remote_images_to_proxy() {
    let out = sanitize_html(r#"<p><img src="https://img.189.cn/a.png" alt="x"></p>"#);
    assert!(
        out.contains("/proxy/image?url=https%3A%2F%2Fimg.189.cn%2Fa.png"),
        "远程图片应改写为代理地址：{out}"
    );
    // 非 http(s) 地址不改写（cid 内联等由净化器自行处理）
    let local = sanitize_html(r#"<img src="cid:inline1">"#);
    assert!(!local.contains("/proxy/image"), "内联图片不改写：{local}");
}

/// style 属性内 CSS url() 远程资源改写（审计 L3）：与 img src 同口径走代理，
/// data:image/* 与相对路径保留，畸形 CSS 原样
#[test]
fn sanitize_html_rewrites_css_urls_to_proxy() {
    // 裸 URL 形态（Outlook 常见）
    let out = sanitize_html(
        r##"<div style="background-image:url(http://t.189.cn/pixel.gif);color:red">x</div>"##,
    );
    assert!(
        // 属性值内的双引号被 HTML 转义为 &quot;，浏览器解析 style 时还原
        out.contains("url(&quot;/proxy/image?url=http%3A%2F%2Ft.189.cn%2Fpixel.gif&quot;)"),
        "裸 URL 应改写为代理（属性值内引号转义形态）：{out}"
    );
    assert!(out.contains("color:red"), "其余 CSS 声明保留：{out}");
    // 引号形态 + 多条 URL 混合
    let q = sanitize_html(
        r##"<div style="background:url('https://a.189.cn/x.png'),url( http://b.189.cn/y.png )">y</div>"##,
    );
    let proxy_cnt = q.matches("/proxy/image?url=").count();
    assert_eq!(proxy_cnt, 2, "两条远程 URL 均应改写：{q}");
    // data:image/* 内嵌保留
    let d = sanitize_html(
        r##"<div style="background:url(data:image/png;base64,iVBORw0KGgo=)">z</div>"##,
    );
    assert!(
        d.contains("url(data:image/png;base64,iVBORw0KGgo=)"),
        "data:image 应保留：{d}"
    );
    // 相对路径 / 非 url() 样式原样
    let r = sanitize_html(r##"<div style="width:100px;background:url(/local/x.png)">w</div>"##);
    assert!(r.contains("url(/local/x.png)"), "相对路径保留：{r}");
    assert!(r.contains("width:100px"), "非 url 样式原样：{r}");
    // 畸形（无闭括号）：整段原样吐出，不得 panic/截断
    let m = sanitize_html(r##"<div style="background:url(http://x.189.cn/a.png">m</div>"##);
    assert!(m.contains("http://x.189.cn/a.png"), "畸形 CSS 原样：{m}");
    assert!(m.contains(">m<"), "畸形 CSS 之后的正文保留：{m}");
}

#[test]
fn sanitize_html_allows_inline_data_image_but_blocks_other_data() {
    // 编辑器插入的本地图片（data:image/*）应保留
    let ok =
        sanitize_html(r##"<p>你好</p><img src="data:image/png;base64,iVBORw0KGgo=" alt="图">"##);
    assert!(
        ok.contains("data:image/png;base64,iVBORw0KGgo="),
        "data:image/* 内嵌图片应放行：{ok}"
    );
    // 危险 URI：data:text/html（可执行）在链接与图片上一律删除
    let evil = sanitize_html(
        r#"<a href="data:text/html,<script>alert(1)</script>">x</a><img src="data:text/html,evil">"#,
    );
    assert!(
        !evil.contains("data:text/html"),
        "危险 data: 应全部移除：{evil}"
    );
}

#[test]
fn unwrap_top_div_expands_wrapper_and_keeps_structures() {
    // 单一顶层 div 包裹（企业邮件常见全文包一层）：应展开内部
    let wrapped = r#"<div style="font-family:sans-serif"><h2>标题</h2><table><tr><td>格</td></tr></table></div>"#;
    let out = unwrap_top_div(wrapped);
    assert!(out.starts_with("<h2>"), "顶层 div 应剥除：{out}");
    assert!(out.ends_with("</table>"), "内部结构应保留：{out}");
    // 多重包裹：循环剥壳
    let nested = "<div><div><p>内文</p></div></div>";
    assert_eq!(unwrap_top_div(nested), "<p>内文</p>");
    // 多顶层节点混排：原样（不误剥）
    let mixed = r#"<div>a</div><p>b</p>"#;
    assert_eq!(unwrap_top_div(mixed), mixed);
    // 顶层非 div：原样
    let plain = r#"<p>仅段落</p><table><tr><td>x</td></tr></table>"#;
    assert_eq!(unwrap_top_div(plain), plain);
    // 嵌套子 div 且顶层为包裹 div：只剥外层，内层保留
    let inner = r#"<div><p>a</p><div>b</div></div>"#;
    assert_eq!(unwrap_top_div(inner), r#"<p>a</p><div>b</div>"#);
}

#[test]
fn sanitize_html_keeps_table_border_attributes() {
    // 企业邮件（Outlook/Foxmail）表格边框普遍用属性而非 CSS：
    // border/cellpadding/cellspacing 不在白名单会被剥掉，表格失去边框
    let out = sanitize_html(
        r#"<table border="1" cellpadding="6" cellspacing="0"><tr><th>客户</th><td>200M</td></tr></table>"#,
    );
    assert!(out.contains(r#"border="1""#), "border 属性应保留：{out}");
    assert!(
        out.contains("cellpadding=\"6\""),
        "cellpadding 应保留：{out}"
    );
    assert!(
        out.contains("cellspacing=\"0\""),
        "cellspacing 应保留：{out}"
    );
}

fn temp_state(tag: &str) -> (AppState, PathBuf) {
    let dir = std::env::temp_dir().join(format!("corpmail-m2-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    (AppState::open(&dir), dir)
}

fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

fn draft(subject: &str, body: &str) -> DraftInput {
    DraftInput {
        id: None,
        from_addr: "demo@chinatelecom.cn".into(),
        from_name: "单测用户".into(),
        to_addrs: "peer@x.cn".into(),
        cc_addrs: String::new(),
        bcc_addrs: String::new(),
        subject: subject.into(),
        body_text: body.into(),
        in_reply_to: None,
        scheduled_at: 0,
    }
}

#[test]
fn tokenize_splits_chinese_into_space_joined_terms() {
    let t = tokenize("宽带提速配案清单");
    assert!(t.contains("宽带"), "分词应含两字词：{t}");
    assert!(t.contains("配案"), "分词应含领域词：{t}");
    assert!(t.split(' ').any(|w| w == "清单"), "分词应含完整词：{t}");
    assert_eq!(tokenize(""), "");
}

#[test]
fn tokenize_words_keeps_ascii_compound_and_filters_stopwords() {
    let w = tokenize_words("SP-2026-1023 报价 v2.0 的了 the Invoice");
    assert!(
        w.contains(&"sp-2026-1023".to_string()),
        "编号整词保留并小写：{w:?}"
    );
    assert!(w.contains(&"v2.0".to_string()), "版本号整词：{w:?}");
    assert!(w.contains(&"invoice".to_string()), "英文小写化：{w:?}");
    assert!(w.iter().any(|x| x.contains("报价")), "中文词保留：{w:?}");
    assert!(
        !w.contains(&"的".to_string()) && !w.contains(&"了".to_string()),
        "中文停用词过滤：{w:?}"
    );
    assert!(!w.contains(&"the".to_string()), "英文停用词过滤：{w:?}");
    assert!(w.iter().all(|x| !x.contains(' ')), "词内无空白");
}

#[test]
fn tokenize_words_drops_trailing_punctuation_from_ascii_words() {
    let w = tokenize_words("宽带提速，清单。 fox.");
    assert!(w.contains(&"fox".to_string()), "词尾句点不并入：{w:?}");
    assert!(!w.contains(&"fox.".to_string()), "{w:?}");
    assert!(w.contains(&"宽带".to_string()), "{w:?}");
    assert!(w.iter().any(|x| x == "清单"), "中文词不受影响：{w:?}");
    assert_eq!(
        build_query("SP-2026-1023"),
        Some("\"sp-2026-1023\"".to_string())
    );
    assert_eq!(build_query("的了 the"), None, "全停用词无有效词");
    assert_eq!(build_query("   "), None, "纯空白无有效词");
    // R29：单字加前缀通配（中文单字在 FTS5 里是独立 token，精确词搜不到长词；
    // 用非停用单字取样，停用字仍在分词阶段就被滤掉）
    assert_eq!(build_query("税"), Some("\"税\"*".to_string()));
    assert_eq!(build_query("会议"), Some("\"会议\"".to_string()));
}

#[test]
fn preview_tip_truncates_long_body_with_ellipsis() {
    assert_eq!(preview_tip("简短 正文", ""), "简短 正文", "短文原样保留");
    assert_eq!(preview_tip("a\r\n\t b", ""), "a b", "压缩空白");
    let long: String = "字".repeat(400);
    let tip = preview_tip(&long, "");
    assert_eq!(tip.chars().count(), 301, "300 字 + 省略号");
    assert!(tip.ends_with('…'), "超长以省略号收尾");
    assert_eq!(
        preview_tip("", ""),
        "",
        "空正文返回空串（空 data-tip 不触发气泡）"
    );
}

/// 列表预览乱码修复：命名实体（弯引号/省略号/破折号）与数字实体都要解码；
/// 未知实体原样保留，避免误吞正文
#[test]
fn preview_decodes_named_entities() {
    assert_eq!(
        decode_entities("&ldquo;你好&rdquo;&hellip;&mdash;"),
        "“你好”…—"
    );
    assert_eq!(decode_entities("&#20320;&#x597d;"), "你好");
    assert_eq!(decode_entities("&nbsp;&amp;&lt;"), " &<");
    assert_eq!(decode_entities("&unknown;"), "&unknown;");
    // preview 走同一解码：中文邮件正文里的 &hellip; 不再原样显示
    assert_eq!(preview_text("进度&hellip;", ""), "进度…");
}

/// 列表预览与详情页同源：body_text 乱码（存量）而 body_html 正常时，
/// 列表用 HTML 派生文本；正常正文不被改写；无 HTML 时不丢正文。
#[test]
fn preview_uses_html_source_when_plain_text_is_mojibake() {
    let good = "会议纪要：请于本周五前提交季度报表与预算说明";
    // 构造历史乱码：UTF-8 字节被按 GBK 解码（与 e5abf2f 用户截图同源）
    let (garbled, _, _) = encoding_rs::GBK.decode(good.as_bytes());
    let garbled = garbled.into_owned();
    assert!(
        looks_mojibake(&garbled),
        "构造样本必须被判为乱码：{garbled}"
    );
    let html = format!("<div><p>{good}</p></div>");
    assert_eq!(
        preview_text(&garbled, &html),
        good,
        "乱码应改用同源 HTML 派生文本（详情页显示的内容）"
    );
    assert_eq!(preview_tip(&garbled, &html), good, "悬停预览同源");
    // 正常正文 + HTML：仍然一律同源（不依赖乱码判定，杜绝漏判复发）
    assert_eq!(preview_text("纯文本正文", "<p>HTML 正文</p>"), "HTML 正文");
    // 无 HTML：退回原文本 + 实体解码，不丢正文
    assert_eq!(preview_text("进度&hellip;", ""), "进度…");
    // 老邮件把 HTML 源码当纯文本入库：标签/CSS 不该出现在摘要里
    assert_eq!(
        preview_text("<style>.x{color:red}</style><div>季度报表</div>", ""),
        "季度报表"
    );
    assert_eq!(preview_text("正常 <b>加粗</b> 文本", ""), "正常 加粗 文本");
    // 乱码判定护栏：正常中文/西文/短文本不得误判
    assert!(!looks_mojibake(good), "正常中文不误判");
    assert!(
        !looks_mojibake("Réunion déjà prévue à l'été"),
        "西文重音不误判"
    );
    assert!(!looks_mojibake("中文"), "短文本不判乱码");
    assert!(looks_mojibake("解码\u{FFFD}失败\u{FFFD}占位"));
    // UTF-8 字节被按 latin1 逐字节显示（含 C1 控制字符）
    let latin1_sample: String = good.bytes().map(|b| b as char).collect();
    assert!(looks_mojibake(&latin1_sample), "latin1 误标乱码应命中");
}

/// C18：「高位占绝对多数」分支必须带 latin1 特征序列护栏。
/// 纯重音短西文（短显示名很常见）高位占比可达 100% 却无任何误码特征，
/// 旧实现判成乱码后短显示名会被 clean_display_name 拒绝、正文被 HTML 派生覆盖。
#[test]
fn mojibake_high_ratio_branch_needs_a_latin1_marker() {
    assert!(!looks_mojibake("ÉÉÉÉÉ"), "密集重音短西文不得误判");
    assert!(!looks_mojibake("ÁÁÁÁÉÉÉÉ"), "两种重音拼的短姓名不得误判");
    // seqs 数的是「特征串种类」而非出现次数：只有一种特征却重复多次的
    // 真实误码仍需被这条分支兜住，不能简单把分支删光
    assert!(
        looks_mojibake("Ã©Ã©Ã©"),
        "单一特征重复的 latin1 误码仍应识别"
    );
    // 主判据与 C1 控制字符判据不受影响
    let good = "会议纪要：请于本周五前提交季度报表与预算说明";
    let latin1_sample: String = good.bytes().map(|b| b as char).collect();
    assert!(looks_mojibake(&latin1_sample));
    assert!(!looks_mojibake(good), "正常中文不误判");
}

/// 存量回填：乱码正文用同源 body_html 派生文本写回，FTS 分词同步重算；
/// 正常正文不误改；marker 生效后二次调用不再扫表。
#[test]
fn repair_mojibake_bodies_rewrites_from_html_and_runs_once() {
    let dir = std::env::temp_dir().join(format!("corpmail-repair-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut conn = crate::db::open(&dir.join("corpmail.db")).unwrap();
    let good = "会议纪要：请于本周五前提交季度报表与预算说明";
    let (garbled, _, _) = encoding_rs::GB18030.decode(good.as_bytes());
    let garbled = garbled.into_owned();
    assert!(looks_mojibake(&garbled), "构造的存量乱码应被识别");
    let insert = "INSERT INTO emails(direction, folder, status, from_addr, to_addrs, subject,
                      body_text, body_html, subject_tokens, body_tokens, unread, created_at)
                  VALUES ('in','inbox','received','a@x.cn','b@x.cn','会议', ?1, ?2, '会 议', ?3, 0, 1)";
    conn.execute(
        insert,
        rusqlite::params![garbled, format!("<p>{good}</p>"), "乱 码"],
    )
    .unwrap();
    conn.execute(insert, rusqlite::params!["正常正文", "", "正 常"])
        .unwrap();

    repair_mojibake_bodies(&mut conn).unwrap();
    let (bt, tokens): (String, String) = conn
        .query_row(
            "SELECT body_text, body_tokens FROM emails WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(bt, good, "乱码正文应被同源 HTML 派生文本替换");
    assert_eq!(tokens, tokenize(good), "FTS 分词需同步重算");
    let normal: String = conn
        .query_row("SELECT body_text FROM emails WHERE id = 2", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(normal, "正常正文", "正常正文不得误改");

    // marker：回填后即便再出现乱码，二次启动也不重复扫表（幂等收敛）
    conn.execute(
        "UPDATE emails SET body_text = ?1 WHERE id = 1",
        [garbled.clone()],
    )
    .unwrap();
    repair_mojibake_bodies(&mut conn).unwrap();
    let after: String = conn
        .query_row("SELECT body_text FROM emails WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(after, garbled, "marker 生效后不应二次改写");
    drop(conn);
    cleanup(&dir);
}

/// R45：正文修复只给乱码候选查 body_html；正常正文的大 HTML 不得进分块扫描。
#[test]
fn repair_mojibake_bodies_reads_html_only_for_candidates() {
    let dir = std::env::temp_dir().join(format!("corpmail-repair-html-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut conn = crate::db::open(&dir.join("corpmail.db")).unwrap();

    let insert = "INSERT INTO emails(direction, folder, status, from_addr, to_addrs, subject,
                      body_text, body_html, subject_tokens, body_tokens, unread, created_at)
                  VALUES ('in','inbox','received','a@x.cn','b@x.cn','会议', ?1, ?2, '会 议', ?3, 0, 1)";
    for (good, tag) in [
        ("会议纪要：请于本周五前提交季度报表与预算说明", "one"),
        ("请检查附件中的表格并回复确认收到", "two"),
    ] {
        let (garbled, _, _) = encoding_rs::GB18030.decode(good.as_bytes());
        let garbled = garbled.into_owned();
        assert!(looks_mojibake(&garbled));
        conn.execute(
            insert,
            rusqlite::params![garbled, format!("<p>{good}</p>"), format!("分 词 {tag}")],
        )
        .unwrap();
    }
    let big_html = format!("<p>{}</p>", "x".repeat(2000));
    conn.execute(insert, rusqlite::params!["正常正文", big_html, "正 常"])
        .unwrap();

    TRACED_SQL.lock().unwrap_or_else(|e| e.into_inner()).clear();
    conn.trace(Some(trace_sql));
    repair_mojibake_bodies(&mut conn).unwrap();
    conn.trace(None);
    let traced = TRACED_SQL.lock().unwrap_or_else(|e| e.into_inner()).clone();

    let html_selects = traced
        .iter()
        .filter(|s| s.contains("body_html") && s.contains("FROM emails"))
        .count();
    assert_eq!(html_selects, 2, "只按两个乱码候选查 HTML：{traced:?}");
    assert!(
        traced
            .iter()
            .all(|s| !(s.contains("body_html") && s.contains("LIMIT"))),
        "分块扫描不得再读 body_html：{traced:?}"
    );
    let normal: String = conn
        .query_row("SELECT body_text FROM emails WHERE id = 3", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(normal, "正常正文", "正常正文不得误改");
    drop(conn);
    cleanup(&dir);
}

/// strip_html 跳过 script/style 内容与 HTML 注释：邮件模板的 CSS 不该进摘要
#[test]
fn strip_html_skips_hidden_blocks_and_comments() {
    let raw = "<style>.x{color:red}</style><!-- outlook 条件注释 --><p>正常正文</p><script>var a=1;</script>";
    assert_eq!(strip_html(raw), "正常正文");
    assert_eq!(strip_html("<p>未闭合"), "未闭合", "未闭合标签后文本保留");
}

#[test]
fn preview_kind_falls_back_to_extension_for_octet_stream() {
    // MIME 缺失/八进制流 → 扩展名兜底（真实邮件附件头常不规范）
    assert_eq!(
        preview_kind_of("application/octet-stream", "照片.png"),
        "img"
    );
    assert_eq!(preview_kind_of("", "报告.pdf"), "pdf");
    assert_eq!(
        preview_kind_of("application/octet-stream", "日志.log"),
        "text"
    );
    assert_eq!(preview_kind_of("application/octet-stream", "打包.zip"), "");
    // 明确不支持的 MIME 不兜底（防伪装扩展名绕过）
    assert_eq!(preview_kind_of("application/zip", "伪装.png"), "");
    // MIME 直接命中优先于扩展名
    assert_eq!(preview_kind_of("image/jpeg", "无扩展名"), "img");
    // text/html 拒绝内嵌（脚本执行风险）
    assert_eq!(preview_kind_of("text/html", "x.html"), "");
    // SVG 拒绝内嵌（顶层渲染可执行脚本；MIME 与扩展名两条路径都不得归入 img）
    assert_eq!(preview_kind_of("image/svg+xml", "图.svg"), "");
    assert_eq!(preview_kind_of("", "图.svg"), "");
    assert_eq!(preview_kind_of("application/octet-stream", "图.svg"), "");
    // R31：白名单唯一真源——avif 可内嵌；tiff/ico 等非白名单 image/* 不再
    // 误判 img（否则 view 端点返回 octet-stream，前端 <img> 必破图）。
    assert_eq!(preview_kind_of("image/avif", "图.avif"), "img");
    assert_eq!(preview_kind_of("image/tiff", "图.tiff"), "");
    assert_eq!(preview_kind_of("image/x-icon", "图.ico"), "");
    assert_eq!(preview_kind_of("application/octet-stream", "图.ico"), "");
    assert!(inline_image_mime("image/AVIF; charset=binary"));
    assert!(!inline_image_mime("image/svg+xml"));
    // B8 Office 扩展名/MIME
    assert_eq!(
        preview_kind_of("application/octet-stream", "报告.docx"),
        "docx"
    );
    assert_eq!(
        preview_kind_of("application/octet-stream", "报表.xlsm"),
        "xlsx"
    );
    assert_eq!(
        preview_kind_of("application/octet-stream", "方案.pptm"),
        "pptx"
    );
    assert_eq!(
        preview_kind_of("application/vnd.ms-excel", "旧表.xls"),
        "xls"
    );
    assert_eq!(
        preview_kind_of(
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "无扩展名"
        ),
        "docx"
    );
}

/// 第九轮 P2-9：自己添加的 Office 附件必须和收到的附件一样有预览入口。
/// mime_of 旧口径把 docx/xlsx 写成老式二进制 MIME，preview_kind_of 认不出 → 空串。
#[test]
fn p99_added_office_attachment_has_preview_kind() {
    for (file, kind) in [
        ("报告.docx", "docx"),
        ("报表.xlsx", "xlsx"),
        ("方案.pptx", "pptx"),
        ("旧文档.doc", ""),
        ("旧表格.xls", "xls"),
    ] {
        assert_eq!(
            preview_kind_of(mime_of(file), file),
            kind,
            "{file} 的预览入口应按标准 MIME 判定"
        );
    }
}

/// 第九轮 P2-10：任何失败路径（insert/统计/commit）都必须清掉已写盘附件。
#[test]
fn p910_failed_attachment_write_cleans_written_files() {
    let (_state, dir) = temp_state("p910-attach-cleanup");
    let a = dir.join("a.gz");
    let b = dir.join("b.gz");
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();
    let failed: Result<(), String> = Err("forced commit failure".into());
    assert!(finish_attachment_write(failed, &[a.clone(), b.clone()]).is_err());
    assert!(!a.exists(), "失败后不能留下孤儿 .gz");
    assert!(!b.exists(), "所有已写盘文件都要清");

    let c = dir.join("c.gz");
    std::fs::write(&c, b"c").unwrap();
    assert!(finish_attachment_write(Ok(()), std::slice::from_ref(&c)).is_ok());
    assert!(c.exists(), "成功事务的附件一个都不能删");
}

#[test]
fn highlight_html_is_case_insensitive_and_escape_safe() {
    // ASCII 大小写不敏感 + 中文命中
    let out = highlight_html(
        "Invoice SP-2026 激励",
        &["invoice".into(), "激励".into(), "sp-2026".into()],
    );
    assert!(out.contains("<mark>Invoice</mark>"), "{out}");
    assert!(out.contains("<mark>激励</mark>"), "{out}");
    assert!(out.contains("<mark>SP-2026</mark>"), "{out}");
    // 转义实体内字母不误高亮（原文只有 &，无 amp）
    let out2 = highlight_html("A&B 报告", &["amp".into()]);
    assert!(!out2.contains("<mark>"), "原文无 amp 不应高亮：{out2}");
    // HTML 注入防御：原文先转义再包 mark
    let out3 = highlight_html("<script>x</script>", &["script".into()]);
    assert!(out3.contains("&lt;"), "原文已转义：{out3}");
    assert!(!out3.contains("<script"), "不得出现未转义标签：{out3}");
    // 重叠区间合并不产生嵌套 mark
    let out4 = highlight_html("激励激励", &["激励".into()]);
    assert_eq!(out4, "<mark>激励激励</mark>");
}

#[test]
fn search_ranks_matches_and_highlights_subject() {
    let (state, dir) = temp_state("search");
    save_draft(&state, &draft("激励配案通知", "正文与关键词无关")).unwrap();
    save_draft(&state, &draft("别的主题", "完全无关正文")).unwrap();
    let q = ListQuery {
        folder: "draft".into(),
        page: 1,
        unread_only: false,
        external_only: false,
        internal_domain: "chinatelecom.cn".into(),
        per: 50,
        sort: SortKey::DateDesc,
        from_filter: String::new(),
        date_from: 0,
        date_to: 0,
        has_attach: false,
    };
    let (items, total) = search(&state, "激励", &q).unwrap().unwrap();
    assert_eq!(total, 1);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].subject, "激励配案通知");
    assert!(
        items[0].subject_html.contains("<mark>激励</mark>"),
        "{}",
        items[0].subject_html
    );
    // 多词 AND：两词须命中同一封
    let (items2, _) = search(&state, "激励 配案", &q).unwrap().unwrap();
    assert_eq!(items2.len(), 1);
    // 输入全为停用词 → None（调用方按空结果处理，不再回落整表）
    assert!(search(&state, "的了", &q).unwrap().is_none());
    // 无命中
    let (items3, total3) = search(&state, "zzqqxy", &q).unwrap().unwrap();
    assert_eq!(total3, 0);
    assert!(items3.is_empty());
    // folder 过滤：草稿 folder 内检索
    let q_inbox = ListQuery {
        folder: "inbox".into(),
        page: 1,
        unread_only: false,
        external_only: false,
        internal_domain: "chinatelecom.cn".into(),
        per: 50,
        sort: SortKey::DateDesc,
        from_filter: String::new(),
        date_from: 0,
        date_to: 0,
        has_attach: false,
    };
    let inbox_result = search(&state, "激励", &q_inbox).unwrap().unwrap();
    assert_eq!(inbox_result.1, 0, "inbox 无邮件");
    cleanup(&dir);
}

#[test]
fn save_draft_creates_then_overwrites_with_fts_sync() {
    let (state, dir) = temp_state("draft");
    let id = save_draft(&state, &draft("激励 配案", "月租 单 元数据")).unwrap();
    // FTS 已入索引（影子列由触发器搬运）
    let hit: i64 = state.with_conn(|c| {
        c.query_row(
            "SELECT count(*) FROM email_fts WHERE email_fts MATCH '激励'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(hit, 1);
    // 覆盖
    let input = DraftInput {
        id: Some(id),
        ..draft("改题", "改文")
    };
    assert_eq!(save_draft(&state, &input).unwrap(), id);
    let total: i64 = state.with_conn(|c| {
        c.query_row("SELECT count(*) FROM emails", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(total, 1, "覆盖不应新增行");
    // FTS 同步：旧词失效、新词命中
    let old_hit: i64 = state.with_conn(|c| {
        c.query_row(
            "SELECT count(*) FROM email_fts WHERE email_fts MATCH '激励'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(old_hit, 0, "更新后旧分词应出索引");
    cleanup(&dir);
}

#[test]
fn save_draft_rejects_missing_id() {
    let (state, dir) = temp_state("draft-miss");
    let input = DraftInput {
        id: Some(999),
        ..draft("s", "b")
    };
    assert!(save_draft(&state, &input).is_err());
    cleanup(&dir);
}

/// 端到端钉死用户症状：DB 里 body_text 是历史乱码、body_html 正常时，
/// 列表行 body_preview / preview_tip 必须与详情页同源（不迁移、不重收）。
#[test]
fn list_preview_uses_html_source_for_mojibake_rows() {
    let (state, dir) = temp_state("list-mojibake");
    let good = "会议纪要：请于本周五前提交季度报表与预算说明";
    let (garbled, _, _) = encoding_rs::GB18030.decode(good.as_bytes());
    state
        .with_conn(|c| {
            c.execute(
                "INSERT INTO emails(direction, folder, status, from_addr, to_addrs, subject,
                                    body_text, body_html, subject_tokens, body_tokens, unread, created_at)
                 VALUES ('in','inbox','received','a@x.cn','b@x.cn','会议', ?1, ?2,
                         '会 议', '乱 码', 0, 1)",
                rusqlite::params![garbled.as_ref(), format!("<p>{good}</p>")],
            )
            .unwrap();
        });
    let (items, total) = list(
        &state,
        &ListQuery {
            folder: "inbox".into(),
            page: 1,
            unread_only: false,
            external_only: false,
            internal_domain: "chinatelecom.cn".into(),
            per: 10,
            sort: SortKey::DateDesc,
            from_filter: String::new(),
            date_from: 0,
            date_to: 0,
            has_attach: false,
        },
    )
    .unwrap();
    assert_eq!(total, 1);
    assert_eq!(items[0].body_preview, good, "列表预览不得显示乱码");
    assert_eq!(items[0].preview_tip, good, "悬停预览同源");
    cleanup(&dir);
}

#[test]
fn list_filters_folder_and_pages() {
    let (state, dir) = temp_state("list");
    for i in 0..3 {
        save_draft(&state, &draft(&format!("草稿{i}"), "正文")).unwrap();
    }
    let (items, total) = list(
        &state,
        &ListQuery {
            folder: "draft".into(),
            page: 1,
            unread_only: false,
            external_only: false,
            internal_domain: "chinatelecom.cn".into(),
            per: 10,
            sort: SortKey::DateDesc,
            from_filter: String::new(),
            date_from: 0,
            date_to: 0,
            has_attach: false,
        },
    )
    .unwrap();
    assert_eq!((items.len() as i64, total), (3, 3));
    let (items, total) = list(
        &state,
        &ListQuery {
            folder: "inbox".into(),
            page: 1,
            unread_only: false,
            external_only: false,
            internal_domain: "chinatelecom.cn".into(),
            per: 10,
            sort: SortKey::DateDesc,
            from_filter: String::new(),
            date_from: 0,
            date_to: 0,
            has_attach: false,
        },
    )
    .unwrap();
    assert_eq!((items.len() as i64, total), (0, 0));
    let (items, _) = list(
        &state,
        &ListQuery {
            folder: "all".into(),
            page: 1,
            unread_only: true,
            external_only: false,
            internal_domain: "chinatelecom.cn".into(),
            per: 10,
            sort: SortKey::DateDesc,
            from_filter: String::new(),
            date_from: 0,
            date_to: 0,
            has_attach: false,
        },
    )
    .unwrap();
    assert_eq!(items.len(), 0, "草稿 unread 恒 0");
    // 预览非空且来自正文
    let (items, _) = list(
        &state,
        &ListQuery {
            folder: "draft".into(),
            page: 1,
            unread_only: false,
            external_only: false,
            internal_domain: "chinatelecom.cn".into(),
            per: 10,
            sort: SortKey::DateDesc,
            from_filter: String::new(),
            date_from: 0,
            date_to: 0,
            has_attach: false,
        },
    )
    .unwrap();
    assert!(items.iter().all(|i| i.body_preview == "正文"));
    assert_eq!(items[0].subject, "草稿2", "按时间倒序");
    cleanup(&dir);
}

#[test]
fn get_returns_detail_and_mark_read_clears_flag() {
    let (state, dir) = temp_state("detail");
    let id = save_draft(&state, &draft("详情", "内容体")).unwrap();
    let d = get(&state, id).unwrap();
    assert_eq!(d.subject, "详情");
    assert_eq!(d.folder, "draft");
    assert!(!d.time_full.is_empty(), "详情时间 label 应非空");
    // in 邮件 unread 语义
    state.with_conn(|c| {
        c.execute(
            "INSERT INTO emails(direction, folder, status, from_addr, to_addrs, subject,
                                    subject_tokens, body_tokens, unread, created_at)
                 VALUES ('in', 'inbox', 'received', 'a@x.cn', 'b@x.cn', '来件', '来 件',
                         '内 容', 1, 1)",
            [],
        )
        .unwrap();
    });
    let in_id = id + 1;
    assert!(get(&state, in_id).unwrap().unread);
    assert!(mark_read(&state, in_id).unwrap());
    assert!(!get(&state, in_id).unwrap().unread);
    assert!(!mark_read(&state, in_id).unwrap(), "重复标记应无效果");
    assert!(get(&state, 404).is_none());
    cleanup(&dir);
}

#[test]
fn delete_removes_rows_fts_and_files() {
    let (state, dir) = temp_state("del");
    let id = save_draft(&state, &draft("删除", "删除体")).unwrap();
    // 造两个临时附件文件（一个 inline 一个 file 需要 >20MB 太重；这里直接手插一行 file 引用真实文件）
    let root = dir.join("attachments").join("2026-10").join(id.to_string());
    std::fs::create_dir_all(&root).unwrap();
    let file_rel = format!("2026-10/{id}/1_proof.gz");
    std::fs::write(dir.join("attachments").join(&file_rel), b"gzip-bytes").unwrap();
    state.with_conn(|c| {
        c.execute(
            "INSERT INTO attachments(email_id, filename, size_orig, size_gz, storage,
                                         file_path, sha256)
                 VALUES (?1, 'proof.txt', 4, 10, 'file', ?2, 'deadbeef')",
            rusqlite::params![id, file_rel],
        )
        .unwrap();
    });
    assert!(delete(&state, id).unwrap());
    // 行与 FTS 与附件行全清
    let (mail_n, att_n, fts_n): (i64, i64, i64) = state.with_conn(|c| {
        (
            c.query_row("SELECT count(*) FROM emails", [], |r| r.get(0))
                .unwrap(),
            c.query_row("SELECT count(*) FROM attachments", [], |r| r.get(0))
                .unwrap(),
            c.query_row("SELECT count(*) FROM email_fts", [], |r| r.get(0))
                .unwrap(),
        )
    });
    assert_eq!((mail_n, att_n, fts_n), (0, 0, 0));
    assert!(
        !dir.join("attachments").join(&file_rel).exists(),
        "独立文件应删除"
    );
    assert!(!delete(&state, id).unwrap(), "重复删除返回 false");
    cleanup(&dir);
}

#[test]
fn attachments_inline_and_file_tiers() {
    let (state, dir) = temp_state("attach");
    let id = save_draft(&state, &draft("附件", "附件体")).unwrap();
    // 小文件 → inline
    let small = dir.join("small.txt");
    std::fs::write(&small, b"hello attachment").unwrap();
    add_attachments(&state, id, &[small.to_str().unwrap().into()]).unwrap();
    let (storage,): (String,) = state.with_conn(|c| {
        c.query_row(
            "SELECT storage FROM attachments WHERE email_id = ?1",
            [id],
            |r| Ok((r.get(0)?,)),
        )
        .unwrap()
    });
    assert_eq!(storage, "inline");
    let d = get(&state, id).unwrap();
    assert_eq!(d.attach_cnt, 1);
    assert_eq!(d.attach_bytes, 16);
    // 另存 roundtrip（gzip 解压回原文）
    let aid = d.attachments[0].id;
    let dest = dir.join("saved.txt");
    save_attachment_to(&state, id, aid, dest.to_str().unwrap()).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"hello attachment");
    // keep 裁剪
    remove_attachments_except(&state, id, &[]).unwrap();
    assert_eq!(get(&state, id).unwrap().attach_cnt, 0);
    cleanup(&dir);
}

#[test]
fn p1_inline_image_writeback_cannot_escape_attach_root() {
    // P1-1 写盘兜底：即使调用方漏净化，insert_attachment 也必须把 filename
    // 净化后再拼相对路径，`..`/分隔符不得让文件落到 attachments 根目录外
    let (state, dir) = temp_state("inline-escape");
    let id = save_draft(&state, &draft("内嵌图", "正文")).unwrap();
    // 设 inline 上限为 1MB，造 >1MB 载荷走 file 分支（触发落盘路径拼接）
    state.with_conn(|c| {
        c.execute(
            "INSERT INTO settings(k, v) VALUES('inline_attach_max_mb','1')
             ON CONFLICT(k) DO UPDATE SET v='1'",
            [],
        )
        .unwrap();
    });
    let big = vec![7u8; 1024 * 1024 + 64];
    let evil = InlineImage {
        filename: "x/../../../../../../tmp/pwned\\evil.png".to_string(),
        mime: "image/png".to_string(),
        bytes: big,
    };
    let n = add_inline_images(&state, id, &[evil]).unwrap();
    assert_eq!(n, 1);
    // DB filename 必须已被净化
    let stored: String = state.with_conn(|c| {
        c.query_row("SELECT filename FROM attachments WHERE email_id=?1", [id], |r| r.get(0))
            .unwrap()
    });
    assert!(!stored.contains('/') && !stored.contains('\\'),
        "DB filename 的分隔符已净化：{stored}");
    // 实际落盘文件必须在 attachments root 内
    let root = dir.join("attachments");
    let paths: Vec<String> = state.with_conn(|c| {
        let mut st = c.prepare("SELECT file_path FROM attachments WHERE email_id=?1").unwrap();
        st.query_map([id], |r| r.get::<_, String>(0)).unwrap().filter_map(Result::ok).collect()
    });
    assert_eq!(paths.len(), 1);
    let dest = root.join(&paths[0]);
    assert!(dest.exists(), "落盘文件应存在");
    assert!(dest.starts_with(&root), "落盘路径不得穿越 root：{:?}", dest);
    assert!(!dir.join("tmp").exists(), "不得在 data_dir 下创建逃逸目录");
    cleanup(&dir);
}

/// 后缀推断（2026-11-11）：附件名后缀 > MIME 映射 > .bin；纯数字尾巴不算后缀；
/// 用户已填后缀（含自定义）一律尊重；文件名取 basename 防目录穿越
#[test]
fn attachment_suffix_inference_rules() {
    assert_eq!(suffix_of("a.pdf"), Some("pdf"));
    assert_eq!(suffix_of("报表.XLSX"), Some("XLSX"));
    assert_eq!(suffix_of("报表.2026"), None, "纯数字尾巴不应当后缀");
    assert_eq!(suffix_of("无后缀"), None);
    assert_eq!(suffix_of("x."), None);
    assert_eq!(suffix_of("a.verylongext"), None, "超 8 位不认");
    assert_eq!(ext_for_mime("application/pdf; name=x.pdf"), Some("pdf"));
    assert_eq!(
        ext_for_mime("APPLICATION/VND.OPENXMLFORMATS-OFFICEDOCUMENT.SPREADSHEETML.SHEET"),
        Some("xlsx")
    );
    assert_eq!(ext_for_mime("application/octet-stream"), None);

    assert_eq!(
        save_name_of("清单.xlsx", "application/octet-stream"),
        "清单.xlsx"
    );
    assert_eq!(save_name_of("清单", "application/pdf"), "清单.pdf");
    assert_eq!(save_name_of("清单", "application/octet-stream"), "清单.bin");
    assert_eq!(save_name_of("", "image/png"), "attachment.png");
    assert_eq!(save_name_of("../../etc/passwd", "text/plain"), "passwd.txt");

    assert_eq!(
        with_inferred_ext("/tmp/a", "x.pdf", "application/pdf"),
        "/tmp/a.pdf"
    );
    assert_eq!(
        with_inferred_ext("/tmp/a.pdf", "x.docx", "x/y"),
        "/tmp/a.pdf",
        "路径已有后缀时尊重用户命名"
    );
    assert_eq!(
        with_inferred_ext("/tmp/a.2026", "x", "application/pdf"),
        "/tmp/a.2026.pdf",
        "纯数字尾巴不算后缀，仍补 MIME 后缀"
    );
    assert_eq!(
        with_inferred_ext("/tmp/a", "x", "application/octet-stream"),
        "/tmp/a.bin"
    );
    // Windows 文件名清洗（参数外置，可在任意平台验证两种分支）
    assert_eq!(os_safe_name("季度:汇总?.xlsx", true), "季度 汇总 .xlsx");
    assert_eq!(os_safe_name("报表.", true), "报表");
    assert_eq!(os_safe_name("报表.", false), "报表.");
    assert_eq!(os_safe_name("??", true), "attachment");
}

/// 保存落点白名单（审计 R35）：前端可伪造 dest，必须拒绝系统目录、相对路径
/// 与上跳；用户目录/临时目录/外部卷照常放行（另存到桌面/移动硬盘仍可用）
#[cfg(not(windows))]
#[test]
fn save_dest_whitelist_blocks_system_paths() {
    let (state, dir) = temp_state("dest-guard");
    for bad in [
        "/etc/corpmail-guard-test.eml",
        "/usr/local/bin/x.eml",
        "relative/x.eml",
        "/tmp/../etc/x.eml",
    ] {
        assert!(
            guard_save_dest(&state, bad).is_err(),
            "应拒绝不安全落点：{bad}"
        );
    }
    // 应用自身数据文件优先报更具体的错
    let db = state.data_dir().join("corpmail.db");
    let err = guard_save_dest(&state, &db.to_string_lossy()).unwrap_err();
    assert!(err.contains("应用数据文件"), "{err}");
    // 临时目录（测试数据目录）与用户主目录放行
    let ok = dir.join("导出.eml");
    assert!(guard_save_dest(&state, &ok.to_string_lossy()).is_ok());
    if let Some(home) = std::env::var_os("HOME") {
        let in_home = Path::new(&home).join("corpmail-guard-test.eml");
        assert!(
            guard_save_dest(&state, &in_home.to_string_lossy()).is_ok(),
            "用户主目录应放行"
        );
    }
    cleanup(&dir);
}

/// P2-3 读来源白名单：attach_paths 来自表单，脚本伪造 POST 可读任意本地文件
/// 加入草稿并自动外发。写目标已有白名单，读来源此前只有 3 个应用文件黑名单。
#[cfg(not(windows))]
#[test]
fn attach_source_whitelist_blocks_system_paths() {
    for bad in [
        "/etc/corpmail-guard-test.key",
        "/usr/local/bin/x",
        "relative/x.txt",
        "/tmp/../etc/passwd",
    ] {
        assert!(guard_attach_source(bad).is_err(), "应拒绝不安全来源：{bad}");
    }
    // 临时目录（用户合法附件常见落点）与用户主目录放行
    let ok = std::env::temp_dir().join("corpmail-guard-test.txt");
    assert!(guard_attach_source(&ok.to_string_lossy()).is_ok());
    if let Some(home) = std::env::var_os("HOME") {
        let in_home = Path::new(&home).join("corpmail-guard-test.txt");
        assert!(guard_attach_source(&in_home.to_string_lossy()).is_ok());
    }
}

#[cfg(not(windows))]
#[test]
fn add_attachments_rejects_out_of_whitelist_source() {
    // P2-3 端到端：即便调用方忘调守卫，add_attachments 内部也必须拒绝
    let (state, dir) = temp_state("p23-readguard");
    let id = save_draft(&state, &draft("外泄测试", "正文")).unwrap();
    let err = add_attachments(&state, id, &["/etc/passwd".into()]).unwrap_err();
    assert!(err.contains("用户目录") || err.contains("绝对路径"), "{err}");
    assert_eq!(get(&state, id).unwrap().attach_cnt, 0, "不得加入系统文件附件");
    cleanup(&dir);
}

/// C7：目录形态的 dest_dir 也必须过白名单。旧实现 guard_save_dest 在
/// `md.is_dir()` 处提前 return Ok(())，而 save_all_attachments 先判 is_dir
/// 再调它 —— R35 白名单对「全部另存」100% 失效（注释与实现相反）。
#[cfg(not(windows))]
#[test]
fn save_dest_whitelist_covers_directory_targets() {
    let (state, dir) = temp_state("dest-dir-guard");
    for bad in ["/usr", "/usr/local/bin", "/etc"] {
        assert!(
            guard_save_dest(&state, bad).is_err(),
            "目录目标也必须过白名单：{bad}"
        );
    }
    let allowed = dir.join("exports");
    std::fs::create_dir_all(&allowed).unwrap();
    assert!(
        guard_save_dest(&state, &allowed.to_string_lossy()).is_ok(),
        "临时目录内新建导出目录应照常放行（正常另存体验不变）"
    );
    cleanup(&dir);
}

/// 另存无后缀路径时按附件名补后缀，并返回实际落盘路径（提示文案据此显示）
#[test]
fn save_attachment_infers_missing_extension() {
    let (state, dir) = temp_state("attach-ext");
    let id = save_draft(&state, &draft("附件后缀", "附件体")).unwrap();
    let src = dir.join("报表.txt");
    std::fs::write(&src, b"data").unwrap();
    add_attachments(&state, id, &[src.to_str().unwrap().into()]).unwrap();
    let aid = get(&state, id).unwrap().attachments[0].id;
    let dest = dir.join("另存无后缀");
    let saved = save_attachment_to(&state, id, aid, dest.to_str().unwrap()).unwrap();
    assert_eq!(saved, format!("{}.txt", dest.display()));
    assert_eq!(std::fs::read(&saved).unwrap(), b"data");
    assert!(!dest.exists(), "不应写到无后缀路径");
    cleanup(&dir);
}

#[test]
fn add_attachments_rejects_missing_file_atomically() {
    let (state, dir) = temp_state("attach-miss");
    let id = save_draft(&state, &draft("附件缺", "体")).unwrap();
    let small = dir.join("ok.txt");
    std::fs::write(&small, b"data").unwrap();
    let err = add_attachments(
        &state,
        id,
        &[
            small.to_str().unwrap().into(),
            dir.join("nope.bin").to_str().unwrap().into(),
        ],
    )
    .unwrap_err();
    assert!(err.contains("读取附件失败"), "{err}");
    let n: i64 = state.with_conn(|c| {
        c.query_row(
            "SELECT count(*) FROM attachments WHERE email_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(n, 0, "整体失败应回滚不留半成品");
    cleanup(&dir);
}

#[test]
fn local_tz_cache_returns_fresh_zone() {
    // 两次取时区（缓存命中/未命中路径）：换算出的带时区时间必须一致
    let z1 = zoned_of(1_760_000_000).map(|z| z.to_string());
    let z2 = zoned_of(1_760_000_000).map(|z| z.to_string());
    assert_eq!(z1, z2, "两次取时区对同一时刻的换算应一致");
    assert!(z1.is_some(), "合法 epoch 应可换算");
}

/// 0 字节文件跳过并回报，其余附件照常入库（旧实现整单失败，白填整封信）
#[test]
fn add_attachments_skips_empty_file() {
    let (state, dir) = temp_state("attach-empty");
    let id = save_draft(&state, &draft("空附件", "体")).unwrap();
    let empty = dir.join("empty.txt");
    std::fs::write(&empty, b"").unwrap();
    let good = dir.join("good.txt");
    std::fs::write(&good, b"data").unwrap();
    let (added, skipped) = add_attachments(
        &state,
        id,
        &[
            empty.to_string_lossy().into_owned(),
            good.to_string_lossy().into_owned(),
        ],
    )
    .unwrap();
    assert_eq!(added, 1, "非空文件应正常入库");
    assert_eq!(
        skipped,
        vec!["empty.txt".to_string()],
        "空文件应回报而非报错"
    );
    let d = get(&state, id).unwrap();
    assert_eq!(d.attach_cnt, 1);
    assert_eq!(d.attachments[0].filename, "good.txt");
    cleanup(&dir);
}

/// 独立文件序号不复用：删中间附件后再加同名文件不得覆盖既有文件
/// （旧实现按 count+1 命名，两条 DB 行会指向同一路径）
#[test]
fn attachment_file_names_never_collide() {
    let (state, dir) = temp_state("attach-collide");
    // 上限设为 0 → 所有附件都走独立文件（无需造 20MB 文件）
    state
        .set_batch(&[(crate::state::keys::INLINE_ATTACH_MAX_MB, "0")])
        .unwrap();
    let id = save_draft(&state, &draft("同名附件", "体")).unwrap();
    let src = dir.join("a.txt");
    std::fs::write(&src, b"first").unwrap();
    add_attachments(&state, id, &[src.to_string_lossy().into_owned()]).unwrap();
    add_attachments(&state, id, &[src.to_string_lossy().into_owned()]).unwrap();

    let d = get(&state, id).unwrap();
    assert_eq!(d.attach_cnt, 2);
    // 删掉第一条（模拟用户在草稿里移除中间附件）
    remove_attachments_except(&state, id, &[d.attachments[1].id]).unwrap();
    std::fs::write(&src, b"third").unwrap();
    add_attachments(&state, id, &[src.to_string_lossy().into_owned()]).unwrap();

    let paths: Vec<String> = state.with_conn(|c| {
        crate::db::collect_rows(
            c,
            "SELECT file_path FROM attachments WHERE email_id = ?1 ORDER BY id",
            &[&id],
            |r| r.get::<_, String>(0),
        )
        .unwrap()
    });
    assert_eq!(paths.len(), 2);
    assert_ne!(paths[0], paths[1], "两条附件行不得指向同一文件");
    for rel in &paths {
        assert!(
            dir.join("attachments").join(rel).is_file(),
            "附件文件应实际存在：{rel}"
        );
    }
    cleanup(&dir);
}

#[test]
fn copy_attachments_duplicates_files_and_skips_detached() {
    let (state, dir) = temp_state("attach-copy");
    let src = save_draft(&state, &draft("转发源", "原文")).unwrap();
    let a = dir.join("a.txt");
    std::fs::write(&a, b"alpha").unwrap();
    let b = dir.join("b.bin");
    std::fs::write(&b, b"bravo").unwrap();
    add_attachments(
        &state,
        src,
        &[a.to_str().unwrap().into(), b.to_str().unwrap().into()],
    )
    .unwrap();
    // 模拟清理器已删除 b 的落盘文件：detached 应从复制中跳过而非整体失败
    state.with_conn(|c| {
        c.execute(
            "UPDATE attachments SET detached = 1 WHERE filename = 'b.bin'",
            [],
        )
        .unwrap()
    });

    let dst = save_draft(&state, &draft("转发目标", "新文")).unwrap();
    let (copied, skipped) = copy_attachments(&state, src, dst).unwrap();
    assert_eq!((copied, skipped), (1, 1), "可读附件复制、detached 跳过");

    // 目标邮件独立成行：文件重新落盘，字节与源一致
    let d = get(&state, dst).unwrap();
    assert_eq!(d.attach_cnt, 1);
    assert_eq!(d.attachments[0].filename, "a.txt");
    let out = dir.join("copied.txt");
    save_attachment_to(&state, dst, d.attachments[0].id, out.to_str().unwrap()).unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), b"alpha");

    // 源邮件附件不受影响（复制而非移动）
    assert_eq!(get(&state, src).unwrap().attach_cnt, 2);
    assert_eq!(get(&state, src).unwrap().attachments[0].filename, "a.txt");

    cleanup(&dir);
}

/// 敏感路径守卫（审计 M1/M2）：附件添加与另存为不得指向库/密钥/配置；
/// `..` 逃逸与符号链接形态同样拦截；普通用户路径放行
#[test]
fn attachment_paths_guard_sensitive_targets() {
    let (state, dir) = temp_state("attach-guard");
    let id = save_draft(&state, &draft("守卫", "体")).unwrap();
    // temp_state 中锚点目录与数据目录同为 dir；corpmail.db 已随 open 存在
    let db = dir.join("corpmail.db").to_string_lossy().into_owned();
    let key = dir.join("corpmail.key").to_string_lossy().into_owned();
    let toml = dir.join("corpmail.toml").to_string_lossy().into_owned();
    let dotdot = dir
        .join("sub/../corpmail.db")
        .to_string_lossy()
        .into_owned();

    let assert_rejected = |path: &str| {
        let err = add_attachments(&state, id, &[path.to_string()]);
        assert!(err.is_err(), "添加附件路径应被拒：{path}");
        assert!(
            err.unwrap_err().contains("已拒绝"),
            "拒绝原因应为敏感路径守卫：{path}"
        );
    };
    assert_rejected(&db);
    assert_rejected(&key);
    assert_rejected(&toml);
    assert_rejected(&dotdot);

    // 符号链接指向敏感文件：canonicalize 穿透后仍属同一路径（unixonly；windows 无符号权限）
    #[cfg(unix)]
    {
        let link = dir.join("db-link");
        std::os::unix::fs::symlink(dir.join("corpmail.db"), &link).unwrap();
        assert_rejected(&link.to_string_lossy());
    }

    // 另存方向（M1）：dest 指向库文件应被拒，且不触碰原库内容
    let before = std::fs::read(dir.join("corpmail.db")).unwrap_or_default();
    assert!(
        save_attachment_to(&state, id, 1, &db).is_err(),
        "另存到库路径应被拒"
    );
    let after = std::fs::read(dir.join("corpmail.db")).unwrap_or_default();
    assert_eq!(before, after, "被拒的另存不得写坏库文件");

    // 普通路径放行
    let ok = dir.join("普通附件.txt");
    std::fs::write(&ok, b"normal").unwrap();
    assert!(add_attachments(&state, id, &[ok.to_str().unwrap().into()]).is_ok());
    cleanup(&dir);
}

/// 附件归属校验（审计 L1）：URL 里的 email_id 必须是附件真实属主，
/// 跨邮件 id 取附件（预览/另存）应 404/失败
#[test]
fn attachment_ops_require_owner_email() {
    let (state, dir) = temp_state("attach-owner");
    let one = save_draft(&state, &draft("有附件", "体")).unwrap();
    let two = save_draft(&state, &draft("无附件", "体")).unwrap();
    let f = dir.join("a.txt");
    std::fs::write(&f, b"hello").unwrap();
    add_attachments(&state, one, &[f.to_str().unwrap().into()]).unwrap();
    let aid = get(&state, one).unwrap().attachments[0].id;

    // 正确属主：可读可另存
    assert!(attachment_bytes(&state, one, aid).is_some());
    let out = dir.join("ok.txt");
    save_attachment_to(&state, one, aid, out.to_str().unwrap()).unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), b"hello");

    // 错误属主（他邮件 id + 本附件 id）：一律拒绝
    assert!(
        attachment_bytes(&state, two, aid).is_none(),
        "跨邮件取附件应返回 None"
    );
    assert!(
        save_attachment_to(&state, two, aid, out.to_str().unwrap()).is_err(),
        "跨邮件另存应失败"
    );
    cleanup(&dir);
}

/// strip_html 数字字符引用解码（2026-11-03 Bug 修复）：中文邮件常把正文
/// 编码为数字实体（GB2312 网关/老客户端），此前原样输出残串——列表预览
/// "乱码"而详情页（浏览器解码 body_html）正常
#[test]
fn strip_html_decodes_numeric_char_refs() {
    // 十进制：&#20320;&#22909; = "你好"
    assert_eq!(strip_html("<p>&#20320;&#22909;</p>"), "你好");
    // 十六进制（小写 x / 大写 X）
    assert_eq!(strip_html("&#x4f60;&#X597D;"), "你好");
    // 与命名实体混排：你 + & + 好；`&nbsp;` 在尾部属于空白噪声，剥标签后统一 trim
    assert_eq!(strip_html("&#20320;&amp;&#22909;&nbsp;"), "你&好");
    // 块级标签补的空格同样受 trim 约束（R26 补空格 + 首尾裁剪）
    assert_eq!(strip_html("<p>金额</p><p>查收</p>"), "金额 查收");
    // 非法码位：0（NUL 不可成 char）、代理区 D800、超 0x10FFFF → 原样保留
    assert_eq!(strip_html("&#0;"), "&#0;");
    assert_eq!(strip_html("&#xD800;"), "&#xD800;");
    assert_eq!(strip_html("&#x110000;"), "&#x110000;");
    // 纯数字但超出 8 字符实体扫描窗口 → 原文输出（含 & 与 ;）
    assert_eq!(
        strip_html("&#99999999999999999999;"),
        "&#99999999999999999999;"
    );
    // 未闭合实体 '&' 原样
    assert_eq!(strip_html("a&b"), "a&b");
    // 截断实体（超过 8 字符扫描窗口）按字面输出
    assert_eq!(strip_html("&#12345678901;"), "&#12345678901;");
}

/// 会话归组键普通化（M2-2）：剥离回复/转发前缀链 + ASCII 小写折叠 + 去空白
#[test]
fn thread_key_of_strips_prefixes_and_normalizes() {
    // 英文前缀（大小写不敏感）+ 冒号变体 + 序号
    assert_eq!(thread_key_of("Re: 开会讨论"), "开会讨论");
    assert_eq!(thread_key_of("RE: meeting"), "meeting");
    assert_eq!(thread_key_of("Fwd: Budget"), "budget");
    assert_eq!(thread_key_of("Re[2]: 报价"), "报价");
    assert_eq!(thread_key_of("re：明天开会"), "明天开会");
    assert_eq!(thread_key_of("FW: 通知"), "通知");
    // 中文前缀（含无冒号/中冒号变体）
    assert_eq!(thread_key_of("回复：明天开会"), "明天开会");
    assert_eq!(thread_key_of("转发: 会议"), "会议");
    assert_eq!(thread_key_of("答复 请查收"), "请查收");
    // 前缀链递归剥离
    assert_eq!(thread_key_of("Re: Fwd: 会议 纪要"), "会议纪要");
    // 无前缀：仅去空白 + ASCII 小写
    assert_eq!(thread_key_of(" 无前缀 主题 "), "无前缀主题");
    assert_eq!(thread_key_of("Meeting Notes"), "meetingnotes");
    // 空主题 / 剥空 → 空串（归组查询排除空串行，不串组）
    assert_eq!(thread_key_of(""), "");
    assert_eq!(thread_key_of("Re:"), "");
    assert_eq!(thread_key_of("   "), "");
}

/// 会话归组键存量回填（M2-2）：只补 NULL 行，已有键不被覆盖；空主题 → 空串
#[test]
fn backfill_thread_keys_fills_null_keys() {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE emails(
           id INTEGER PRIMARY KEY AUTOINCREMENT,
           subject TEXT NOT NULL DEFAULT '',
           thread_key TEXT)",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO emails(subject, thread_key) VALUES
         ('Re: 会议', NULL),
         ('复盘', 'meeting'),
         ('', NULL)",
        [],
    )
    .unwrap();

    backfill_thread_keys(&mut conn).unwrap();

    let keys: Vec<(String, Option<String>)> = conn
        .prepare("SELECT subject, thread_key FROM emails ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        keys,
        vec![
            ("Re: 会议".to_string(), Some("会议".to_string())),
            ("复盘".to_string(), Some("meeting".to_string())), // 已有键不覆盖
            ("".to_string(), Some("".to_string())),            // 空主题 → 空串
        ]
    );
}

/// 会话详情（M2-2）：按 id 定位 thread_key，正序串列组内往来；空主题 id → None
#[test]
fn thread_mails_returns_chronological_order() {
    let (state, dir) = temp_state("thread");
    state.with_conn(|c| {
        c.execute_batch(
            "INSERT INTO emails(direction, folder, status, from_addr, to_addrs, subject,
                                subject_tokens, body_tokens, thread_key, unread, created_at) VALUES
            ('in','inbox','received','a@x.cn','b@x.cn','会议','会议','会议','会议',1,1),
            ('out','sent','sent','b@x.cn','a@x.cn','Re: 会议','会议','内容','会议',0,2),
            ('out','draft','draft','a@x.cn','b@x.cn','会议','会议','内容','会议',0,3),
            ('in','inbox','received','a@x.cn','b@x.cn','','','','',0,4)",
        )
        .unwrap();
    });
    // 用组内任一 id（1 或 2）定位
    let detail = thread_mails(&state, 2, "chinatelecom.cn").unwrap().unwrap();
    assert_eq!(
        detail.subject, "Re: 会议",
        "主题取定位行原始主题（最新一封）"
    );
    assert_eq!(detail.thread_key, "会议");
    assert_eq!(detail.items.len(), 2, "草稿不入会");
    assert_eq!(detail.items[0].id, 1, "时间正序");
    assert_eq!(detail.items[1].id, 2);
    assert!(detail.items[0].unread, "未读保留在摘要上");
    // 空主题（id=4）不属于任何会话组
    let none = thread_mails(&state, 4, "chinatelecom.cn").unwrap();
    assert!(none.is_none(), "空主题组不提供会话详情");
    cleanup(&dir);
}

/// A2 列表排序：四种排序键的 ORDER BY 行为 + 星标只在默认态置顶
#[test]
fn list_orders_by_sort_key() {
    let (state, dir) = temp_state("sort");
    state.with_conn(|c| {
        c.execute_batch(
            "INSERT INTO emails(direction, folder, status, from_addr, from_name, to_addrs,
                                subject, body_text, subject_tokens, body_tokens, unread,
                                created_at, received_at, starred, thread_key)
             VALUES
             ('in','inbox','received','zeta@x.cn','Zoe','demo@chinatelecom.cn',
              'Bravo 主题','正文一','Bravo 主题','正文 一',1,100,100,1,'Bravo 主题'),
             ('in','inbox','received','alpha@x.cn','Alice','demo@chinatelecom.cn',
              'Alpha 主题','正文二','Alpha 主题','正文 二',1,200,200,0,'Alpha 主题'),
             ('in','inbox','received','beta@x.cn','Bob','demo@chinatelecom.cn',
              'Charlie 主题','正文三','Charlie 主题','正文 三',1,300,300,0,'Charlie 主题')",
        )
        .unwrap();
    });
    let base = |sort| ListQuery {
        folder: "inbox".into(),
        page: 1,
        unread_only: false,
        external_only: false,
        internal_domain: "chinatelecom.cn".into(),
        per: 10,
        sort,
        from_filter: String::new(),
        date_from: 0,
        date_to: 0,
        has_attach: false,
    };
    // 默认：星标置顶（id1），其余时间倒序（id3 → id2）
    let (items, total) = list(&state, &base(SortKey::DateDesc)).unwrap();
    assert_eq!(total, 3);
    assert_eq!(
        items.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![1, 3, 2],
        "默认排序应星标置顶 + 时间倒序"
    );
    // 时间正序：放弃置顶，id1 → id2 → id3
    let (items, _) = list(&state, &base(SortKey::DateAsc)).unwrap();
    assert_eq!(
        items.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![1, 2, 3],
        "时间正序应按时间升序且不置顶"
    );
    // 发件人升序：Alice(id2) → Bob(id3) → Zoe(id1)
    let (items, _) = list(&state, &base(SortKey::FromAsc)).unwrap();
    assert_eq!(
        items.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![2, 3, 1],
        "发件人排序应按姓名升序"
    );
    // 主题升序：Alpha(id2) → Bravo(id1) → Charlie(id3)
    let (items, _) = list(&state, &base(SortKey::SubjectAsc)).unwrap();
    assert_eq!(
        items.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![2, 1, 3],
        "主题排序应按主题升序"
    );
    // 搜索 + 非默认排序：按所选排序而非 BM25 相关度
    let (items, _) = search(&state, "主题", &base(SortKey::DateAsc))
        .unwrap()
        .unwrap();
    assert_eq!(
        items.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![1, 2, 3],
        "检索 + 时间正序应按时间排序"
    );
    // 搜索 + 默认排序：保持 BM25（此处无显式断言顺序，只验证有结果）
    let (items, _) = search(&state, "主题", &base(SortKey::DateDesc))
        .unwrap()
        .unwrap();
    assert_eq!(items.len(), 3);
    cleanup(&dir);
}

/// A2 排序键解析：未知/缺省回退默认，大小写与空白容错
#[test]
fn sort_key_parse_falls_back_to_default() {
    assert_eq!(SortKey::parse(None), SortKey::DateDesc);
    assert_eq!(SortKey::parse(Some("")), SortKey::DateDesc);
    assert_eq!(SortKey::parse(Some("bogus")), SortKey::DateDesc);
    assert_eq!(SortKey::parse(Some(" date_asc ")), SortKey::DateAsc);
    assert_eq!(SortKey::parse(Some("from_asc")), SortKey::FromAsc);
    assert_eq!(SortKey::parse(Some("subject_asc")), SortKey::SubjectAsc);
    assert_eq!(SortKey::DateDesc.as_str(), "date_desc");
}

/// A4 全部另存：多附件落盘、磁盘同名不覆盖（自动加序号）、detached 跳过
#[test]
fn save_all_attachments_writes_dir_without_overwrite() {
    let (state, dir) = temp_state("save-all");
    let id = save_draft(&state, &draft("附件汇总", "正文")).unwrap();
    let a = dir.join("src-a");
    let b = dir.join("src-b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    // 两个同名「报告.pdf」（来自不同目录）+ 一个「数据.xlsx」
    std::fs::write(a.join("报告.pdf"), b"AAA").unwrap();
    std::fs::write(b.join("报告.pdf"), b"BBB").unwrap();
    std::fs::write(a.join("数据.xlsx"), b"CCC").unwrap();
    add_attachments(
        &state,
        id,
        &[
            a.join("报告.pdf").to_str().unwrap().into(),
            b.join("报告.pdf").to_str().unwrap().into(),
            a.join("数据.xlsx").to_str().unwrap().into(),
        ],
    )
    .unwrap();

    let dest = dir.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    // 目标目录已有同名文件：不得覆盖，新文件改为「报告 (2).pdf」
    std::fs::write(dest.join("报告.pdf"), b"EXIST").unwrap();

    let (saved, skipped) = save_all_attachments(&state, id, dest.to_str().unwrap()).unwrap();
    assert_eq!((saved, skipped), (3, 0), "三个附件应全部保存、无跳过");
    assert_eq!(
        std::fs::read(dest.join("报告.pdf")).unwrap(),
        b"EXIST",
        "已有文件不得覆盖"
    );
    assert_eq!(std::fs::read(dest.join("报告 (2).pdf")).unwrap(), b"AAA");
    assert_eq!(std::fs::read(dest.join("报告 (3).pdf")).unwrap(), b"BBB");
    assert_eq!(std::fs::read(dest.join("数据.xlsx")).unwrap(), b"CCC");

    // 已清理（detached）的附件跳过，不阻断其他文件
    state.with_conn(|c| {
        c.execute(
            "UPDATE attachments SET detached = 1 WHERE filename = '数据.xlsx'",
            [],
        )
        .unwrap();
    });
    let (saved2, skipped2) = save_all_attachments(&state, id, dest.to_str().unwrap()).unwrap();
    assert_eq!((saved2, skipped2), (2, 1), "detached 应计入 skipped");
    cleanup(&dir);
}

/// R35 P2：目标目录内的悬空软链不能成为写入目标——exists() 看不到它，
/// std::fs::write 却会跟着链在目录外创建文件。
#[cfg(unix)]
#[test]
fn r35_save_all_attachments_does_not_follow_dangling_symlink() {
    use std::os::unix::fs::symlink;
    let (state, dir) = temp_state("r35-save-all-symlink");
    let id = save_draft(&state, &draft("符号链接", "正文")).unwrap();
    let src = dir.join("src.txt");
    std::fs::write(&src, b"REAL").unwrap();
    add_attachments(&state, id, &[src.to_str().unwrap().into()]).unwrap();

    let dest = dir.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    let outside = dir.join("outside.txt");
    symlink(&outside, dest.join("src.txt")).unwrap();

    let (saved, skipped) = save_all_attachments(&state, id, dest.to_str().unwrap()).unwrap();
    assert_eq!((saved, skipped), (1, 0), "软链名应视为已占用，改用序号名保存");
    assert!(!outside.exists(), "悬空软链的目标不得被创建");
    assert_eq!(std::fs::read(dest.join("src (2).txt")).unwrap(), b"REAL");
    cleanup(&dir);
}

/// R36/R37：批量另存必须 O_EXCL；结束锚点必须存在，且 EEXIST 应重试而非整批中止。
#[test]
fn r36_save_all_attachments_uses_create_new() {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/mail/mod.rs"
    ))
    .expect("mail/mod.rs 可读");
    let remainder = src
        .split("pub fn save_all_attachments(")
        .nth(1)
        .expect("save_all_attachments 必须存在");
    let parts: Vec<&str> = remainder.split("/// 目录内去重名").collect();
    assert!(parts.len() >= 2, "函数体结束锚点丢失，护栏会静默假绿");
    let body = parts[0];
    assert!(
        body.contains("write_new_at(&target"),
        "批量另存必须走 O_EXCL 原子创建，避免 guard 后 TOCTOU 覆盖"
    );
    assert!(
        body.contains("ErrorKind::AlreadyExists") && body.contains("attempt < 7"),
        "EEXIST 必须重试新名字，不能让整批另存中止"
    );
    assert!(
        !body.contains("std::fs::write("),
        "不得退回会跟随软链的 std::fs::write：{body}"
    );
    assert!(!body.contains("truncate(true)"), "不得退回 O_TRUNC：{body}");
}

#[test]
fn r37_write_new_at_uses_create_new() {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/mail/mod.rs"
    ))
    .expect("mail/mod.rs 可读");
    let body = src
        .split("fn write_new_at(")
        .nth(1)
        .expect("write_new_at 必须存在")
        .split("/// R37：原子替换写入")
        .next()
        .expect("write_new_at 函数体必须闭合");
    assert!(
        body.contains(".create_new(true)") && body.contains("remove_file(path)"),
        "O_EXCL 创建 + 写失败清理残缺文件：{body}"
    );
    assert!(body.contains("sync_all()"), "R39：落盘必须 fsync，避免掉电半截成品：{body}");
    assert!(!body.contains("truncate(true)"), "不得退回 O_TRUNC：{body}");
}

#[test]
fn r42_attachment_ingest_fsyncs_before_commit() {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/mail/mod.rs"
    ))
    .expect("mail/mod.rs 可读");
    // 定位附件 create_new + write_all(&gz) 块，必须紧随 sync_all。
    let at = src.find("file.write_all(&gz)").expect("附件写入块存在");
    let next = src[at..].find("ctx.tx").expect("DB 提交存在");
    let block = &src[at..at + next];
    assert!(
        block.contains("sync_all()"),
        "R42：附件落盘必须在 DB 提交前 fsync，否则掉电留下元数据在、内容空的附件：{block}"
    );
}

/// R37：单文件另存与 EML/MD 导出不得残留 guard→write 竞态软链窗口。
#[test]
fn r37_single_save_and_exports_use_atomic_replace() {
    let mail_src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/mail/mod.rs"
    ))
    .expect("mail/mod.rs 可读");
    let single = mail_src
        .split("pub fn save_attachment_to(")
        .nth(1)
        .expect("save_attachment_to 必须存在")
        .split("/// 全部另存")
        .next()
        .expect("单文件另存函数体必须闭合");
    assert!(
        single.contains("write_dest_replacing(state, &dest"),
        "单文件另存必须走原子替换：{single}"
    );
    assert!(!single.contains("std::fs::write("), "单文件另存不得裸写：{single}");

    let router_src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/ui/router.rs"
    ))
    .expect("router.rs 可读");
    let eml = router_src
        .split("fn email_export_eml(")
        .nth(1)
        .expect("email_export_eml 必须存在")
        .split("fn email_export_md(")
        .next()
        .expect("EML 导出函数体必须闭合");
    let md = router_src
        .split("fn email_export_md(")
        .nth(1)
        .expect("email_export_md 必须存在")
        .split("/// 标记已读")
        .next()
        .expect("MD 导出函数体必须闭合");
    for (name, body) in [("EML", eml), ("MD", md)] {
        assert!(
            body.contains("mail::write_dest_replacing(state, &dest"),
            "{name} 导出必须走原子替换：{body}"
        );
        assert!(!body.contains("std::fs::write("), "{name} 导出不得裸写：{body}");
    }
}

#[cfg(unix)]
#[test]
fn r37_write_replace_at_replaces_symlink_without_following() {
    use std::os::unix::fs::symlink;
    let (_state, dir) = temp_state("r37-write-replace");
    let outside = dir.join("outside.txt");
    let link = dir.join("dest.txt");
    std::fs::write(&outside, b"KEEP").unwrap();
    symlink(&outside, &link).unwrap();
    write_replace_at(&link, b"NEW").unwrap();
    assert_eq!(std::fs::read(&outside).unwrap(), b"KEEP", "软链目标不得被写穿");
    assert_eq!(std::fs::read(&link).unwrap(), b"NEW", "rename 应替换链目录项");
    assert!(
        std::fs::symlink_metadata(&link).unwrap().file_type().is_file(),
        "落盘结果必须是普通文件而非软链"
    );
    cleanup(&dir);
}

#[test]
fn r37_unique_file_name_fallback_stays_unique() {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/mail/mod.rs"
    ))
    .expect("mail/mod.rs 可读");
    let body = src
        .split("fn unique_file_name(")
        .nth(1)
        .expect("unique_file_name 必须存在")
        .split("/// 复制源邮件的全部附件")
        .next()
        .expect("unique_file_name 函数体必须闭合");
    assert!(
        body.contains("nanos"),
        "兜底名必须带时间戳，不能把已知占用名交给 create_new：{body}"
    );
    assert!(
        !body.contains("format!(\"{stem}-{}{ext}\", used.len() + 1)"),
        "不得退回未查重的兜底名：{body}"
    );
}

#[test]
fn r37_preview_kind_ignores_mime_parameters() {
    assert_eq!(preview_kind_of("text/html; charset=utf-8", "x.html"), "");
    assert_eq!(preview_kind_of("TEXT/HTML", "x.html"), "");
    assert_eq!(preview_kind_of("text/plain; charset=utf-8", "x.txt"), "text");
    assert_eq!(preview_kind_of("application/pdf; name=x.pdf", "x.pdf"), "pdf");
}

#[test]
fn r37_os_safe_name_windows_reserved_variants() {
    assert_eq!(os_safe_name("CONIN$.txt", true), "CONIN$_.txt");
    assert_eq!(os_safe_name("CONOUT$.log", true), "CONOUT$_.log");
    assert_eq!(os_safe_name("CLOCK$.dat", true), "CLOCK$_.dat");
    assert_eq!(os_safe_name("CON .txt", true), "CON_ .txt");
    assert_eq!(os_safe_name("LPT9.log", true), "LPT9_.log");
    assert_eq!(os_safe_name("COM0.log", true), "COM0.log");
}

/// R38 P2：Windows 把 ISO-8859-1 上标 ¹²³ 视为 COM/LPT 设备号，必须一并净化。
#[test]
fn r38_os_safe_name_windows_superscript_device_names() {
    assert_eq!(os_safe_name("COM\u{00b9}.txt", true), "COM\u{00b9}_.txt");
    assert_eq!(os_safe_name("LPT\u{00b2}.log", true), "LPT\u{00b2}_.log");
    assert_eq!(os_safe_name("COM\u{00b3}.dat", true), "COM\u{00b3}_.dat");
    // 非上标/非 1-9 的尾字符不得误伤
    assert_eq!(os_safe_name("COM4.txt", true), "COM4_.txt");
    assert_eq!(os_safe_name("COMX.txt", true), "COMX.txt");
}

/// A4 全部另存：目录不存在 / 无附件 的错误路径
#[test]
fn save_all_attachments_rejects_missing_dir_and_empty_mail() {
    let (state, dir) = temp_state("save-all-err");
    let id = save_draft(&state, &draft("无附件", "正文")).unwrap();
    let err = save_all_attachments(&state, id, dir.join("missing").to_str().unwrap()).unwrap_err();
    assert!(err.contains("目录不存在"), "{err}");
    let err = save_all_attachments(&state, id, dir.to_str().unwrap()).unwrap_err();
    assert!(err.contains("没有附件"), "{err}");
    cleanup(&dir);
}

/// B1 高级检索：发件人 / 日期区间 / 仅附件，三项可组合
#[test]
fn list_filters_by_sender_date_and_attachment() {
    let (state, dir) = temp_state("adv-filter");
    state.with_conn(|c| {
        c.execute_batch(
            "INSERT INTO emails(direction, folder, status, from_addr, from_name, to_addrs,
                                subject, body_text, subject_tokens, body_tokens, unread,
                                created_at, received_at, attach_cnt, thread_key)
             VALUES
             ('in','inbox','received','boss@chinatelecom.cn','王总','demo@chinatelecom.cn',
              '甲','x','甲','x',1,100,100,0,'甲'),
             ('in','inbox','received','market@partner.cn','合作方','demo@chinatelecom.cn',
              '乙','y','乙','y',1,200,200,2,'乙'),
             ('in','inbox','received','ops@partner.cn','运维','demo@chinatelecom.cn',
              '丙','z','丙','z',1,300,300,0,'丙')",
        )
        .unwrap();
    });
    let q = |from: &str, df: i64, dt: i64, att: bool| ListQuery {
        folder: "inbox".into(),
        page: 1,
        unread_only: false,
        external_only: false,
        internal_domain: "chinatelecom.cn".into(),
        per: 10,
        sort: SortKey::DateDesc,
        from_filter: from.into(),
        date_from: df,
        date_to: dt,
        has_attach: att,
    };
    let ids = |q: &ListQuery| {
        list(&state, q)
            .unwrap()
            .0
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>()
    };
    // 发件人包含 partner → id2 + id3
    assert_eq!(ids(&q("partner", 0, 0, false)), vec![3, 2]);
    // 姓名也参与匹配（「王总」）
    assert_eq!(ids(&q("王总", 0, 0, false)), vec![1]);
    // 日期区间 150..250 → id2
    assert_eq!(ids(&q("", 150, 250, false)), vec![2]);
    // 仅附件 → id2
    assert_eq!(ids(&q("", 0, 0, true)), vec![2]);
    // 组合：partner + 有附件 → id2
    assert_eq!(ids(&q("partner", 0, 0, true)), vec![2]);
    // 无命中
    assert!(ids(&q("nobody", 0, 0, false)).is_empty());
    cleanup(&dir);
}

/// B1 日期解析：YYYY-MM-DD → 本地当天 0 点 / 23:59:59；非法输入 None
#[test]
fn date_epoch_of_parses_day_bounds() {
    let start = date_epoch_of("2026-11-04", false).expect("合法日期");
    let end = date_epoch_of("2026-11-04", true).expect("合法日期");
    assert_eq!(end - start, 86_399, "结束应到当天 23:59:59");
    assert!(
        date_epoch_of("2026-02-30", false).is_none(),
        "非法日期应 None"
    );
    assert!(date_epoch_of("not-a-date", false).is_none());
    assert!(date_epoch_of("", false).is_none());
    assert!(
        date_epoch_of("2026-11-05", false).unwrap() > start,
        "后一天应更晚"
    );
}

/// B2 邮件模板 CRUD：新增/更新/删除、校验与预览摘录
#[test]
fn template_crud_and_validation() {
    use crate::mail::templates;
    let (state, dir) = temp_state("tpl");
    assert!(templates::list(&state).is_empty(), "初始无模板");
    let id = templates::save(&state, None, "  收到请回复  ", "收到，我核对后回复您。", "").unwrap();
    let list = templates::list(&state);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "收到请回复", "名称应 trim");
    assert!(list[0].preview.contains("收到"));
    // 更新
    templates::save(&state, Some(id), "改名", "新内容", "<p>新内容</p>").unwrap();
    let t = templates::get(&state, id).unwrap();
    assert_eq!(t.name, "改名");
    assert_eq!(t.body_html, "<p>新内容</p>");
    // 校验
    assert!(
        templates::save(&state, None, "  ", "x", "").is_err(),
        "名称必填"
    );
    assert!(
        templates::save(&state, None, "空内容", "", "").is_err(),
        "内容必填"
    );
    assert!(
        templates::save(&state, None, &"名".repeat(61), "x", "").is_err(),
        "名称超长"
    );
    assert!(
        templates::save(&state, Some(9999), "不存在", "x", "").is_err(),
        "更新不存在的 id 应报错"
    );
    // 删除幂等
    templates::delete(&state, id).unwrap();
    assert!(templates::get(&state, id).is_none());
    templates::delete(&state, id).unwrap();
    cleanup(&dir);
}

/// 模板 HTML 存储型 XSS（审计 R9）：入库前必须与草稿/收件同口径净化。
/// 模板 body_html 会被原样注入编辑器与该设置 pane，事件属性/脚本一旦落库
/// 就是持久化执行面；净化放在 `templates::save` 内部，任何调用方都绕不过。
#[test]
fn template_html_is_sanitized_on_save() {
    use crate::mail::templates;
    let (state, dir) = temp_state("tpl-xss");
    let id = templates::save(
        &state,
        None,
        "恶意模板",
        "正文",
        "<p onclick=\"alert(1)\">hi</p><script>alert(2)</script><img src=x onerror=alert(3)>",
    )
    .unwrap();
    let t = templates::get(&state, id).unwrap();
    assert!(!t.body_html.contains("onerror"), "{}", t.body_html);
    assert!(!t.body_html.contains("<script"), "{}", t.body_html);
    assert!(!t.body_html.contains("onclick"), "{}", t.body_html);
    assert!(
        t.body_html.contains("hi"),
        "正文文本应保留：{}",
        t.body_html
    );
    cleanup(&dir);
}

/// B2 模板内容上限：单字段 100KB
#[test]
fn template_rejects_oversized_body() {
    use crate::mail::templates;
    let (state, dir) = temp_state("tpl-big");
    let big = "x".repeat(100 * 1024 + 1);
    let err = templates::save(&state, None, "大", &big, "").unwrap_err();
    assert!(err.contains("过长"), "{err}");
    cleanup(&dir);
}

/// B4 .eml 重建：头字段（RFC 2047 主题）、alternative/mixed 结构、附件 base64 与 CRLF
#[test]
fn build_eml_rebuilds_headers_body_and_attachments() {
    use crate::mail::eml;
    let (state, dir) = temp_state("b4-eml");
    let id = save_draft_with_html(
        &state,
        &draft("季度报表 Q3", "纯文本版"),
        "<p>HTML 版正文</p>",
    )
    .unwrap();
    let f = dir.join("明细.txt");
    std::fs::write(&f, b"alpha").unwrap();
    add_attachments(&state, id, &[f.to_str().unwrap().into()]).unwrap();

    let bytes = eml::build_eml(&state, id).unwrap();
    let raw = String::from_utf8(bytes).unwrap();
    assert!(
        raw.contains("From: =?UTF-8?B?") && raw.contains("<demo@chinatelecom.cn>\r\n"),
        "非 ASCII 显示名应 RFC 2047 编码：{raw}"
    );
    assert!(raw.contains("To: peer@x.cn\r\n"), "{raw}");
    assert!(
        raw.contains("Subject: =?UTF-8?B?") && raw.contains("?=\r\n"),
        "非 ASCII 主题应 RFC 2047 编码：{raw}"
    );
    assert!(raw.contains("MIME-Version: 1.0\r\n"), "{raw}");
    assert!(
        raw.contains("multipart/alternative"),
        "有 HTML 应双版本：{raw}"
    );
    assert!(
        raw.contains("multipart/mixed"),
        "带附件应 mixed 包裹：{raw}"
    );
    assert!(raw.contains("Content-Disposition: attachment"), "{raw}");
    assert!(
        raw.contains("filename*=UTF-8''%E6%98%8E%E7%BB%86.txt"),
        "中文文件名应用 RFC 2231 编码：{raw}"
    );
    assert!(
        raw.contains("filename=\"__.txt\""),
        "应带 ASCII 回退名：{raw}"
    );
    // base64("alpha") = YWxwaGE=
    assert!(raw.contains("YWxwaGE="), "附件正文应 base64：{raw}");
    assert!(raw.contains("text/html"), "HTML 部分应保留：{raw}");
    assert!(
        raw.split("\r\n").all(|l| l.len() <= 998),
        "各行不得超过 RFC 5322 行宽上限"
    );
    assert!(
        raw.ends_with("--\r\n") || raw.ends_with("--"),
        "应以结束边界收尾"
    );
    cleanup(&dir);
}

/// B4 导出文件名清洗：非法字符替换、空主题回落 id、超长截断
#[test]
fn eml_suggested_filename_sanitizes() {
    use crate::mail::eml;
    assert_eq!(
        eml::suggested_filename("报表/2026:Q3?", 7),
        "报表 2026 Q3.eml"
    );
    assert_eq!(eml::suggested_filename("   ", 7), "corpmail-7.eml");
    let long = eml::suggested_filename(&"主".repeat(100), 7);
    assert_eq!(long.chars().count(), 64, "60 字主题 + .eml");
}

/// B6 作为附件转发：首次保存生成 message/rfc822 附件，重存不重复添加
#[test]
fn attach_eml_added_once_on_first_save() {
    use crate::mail::eml;
    let (state, dir) = temp_state("b6-attach-eml");
    let src = save_draft(&state, &draft("原始邮件", "原正文")).unwrap();
    let dst = save_draft(&state, &draft("Fwd: 原始邮件", "")).unwrap();
    let name = eml::suggested_filename("原始邮件", src);
    let bytes = eml::build_eml(&state, src).unwrap();
    add_attachment_bytes(&state, dst, &name, "message/rfc822", &bytes).unwrap();

    let d = get(&state, dst).unwrap();
    assert_eq!(d.attach_cnt, 1);
    assert_eq!(d.attachments[0].filename, name);
    assert_eq!(d.attachments[0].mime, "message/rfc822");

    // 重复附加前先做同名判定（与路由同口径），不得出现第二份
    let already = get(&state, dst)
        .unwrap()
        .attachments
        .iter()
        .any(|a| a.mime == "message/rfc822" && a.filename == name);
    assert!(already, "重存应能识别已附加");
    cleanup(&dir);
}

/// 安全：附件文件名净化（收件 MIME 头 filename 可控）——控制字符替换、
/// 路径/保留字符替换、按字节截断 200、空名回落 attachment
#[test]
fn safe_filename_strips_control_chars_and_bounds_length() {
    assert_eq!(safe_filename("a\u{0}b\r\nc.pdf"), "a_b__c.pdf");
    assert_eq!(safe_filename("../../etc/passwd"), ".._.._etc_passwd");
    assert_eq!(safe_filename("正常 报告.xlsx"), "正常 报告.xlsx");
    // 超长：中文 3 字节/字，按字节截到 ≤200
    let long = "长".repeat(100);
    let got = safe_filename(&long);
    assert!(got.len() <= 200, "应截断到 200 字节内：{}", got.len());
    assert!(got.chars().all(|c| c == '长'));
    // 空输入 → attachment
    assert_eq!(safe_filename(""), "attachment");
}

#[test]
fn html_escape_also_escapes_single_quote() {
    // 单引号属性上下文（如 hx-vals='...'）不能只靠 autoescape 二次转义
    assert_eq!(
        html_escape("<a href='x'>&\"</a>"),
        "&lt;a href=&#39;x&#39;&gt;&amp;&quot;&lt;/a&gt;"
    );
}

/// 分块修复的游标语义（审计 R52）：跨多批全部处理完、游标落在最大 id、
/// 再跑只处理新增行（不重扫历史）。用 1200 行覆盖 3 批（REPAIR_CHUNK=500）。
#[test]
fn chunked_repair_covers_all_batches_and_resumes_from_cursor() {
    let dir = std::env::temp_dir().join(format!("corpmail-repair-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut conn = crate::db::open(&dir.join("corpmail.db")).unwrap();
    // GBK「会议通知」按字节当 latin1 读入 = 典型 mojibake 主题
    let mojibake: String = [0xBBu8, 0xE1, 0xD2, 0xE9, 0xCD, 0xA8, 0xD6, 0xAA]
        .iter()
        .map(|b| *b as char)
        .collect();
    let insert = |conn: &rusqlite::Connection, n: usize| {
        for i in 0..n {
            conn.execute(
                "INSERT INTO emails(direction, folder, status, from_addr, to_addrs, subject,
                                    subject_tokens, body_tokens, created_at)
                 VALUES ('in','inbox','received',?1,'me@x.cn',?2,'','',1)",
                rusqlite::params![format!("m{i}@x.cn"), mojibake],
            )
            .unwrap();
        }
    };
    insert(&conn, 1200);
    repair_gbk_subjects(&mut conn).unwrap();
    let fixed: i64 = conn
        .query_row(
            "SELECT count(*) FROM emails WHERE subject = '会议通知'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fixed, 1200, "三轮批处理后应全部修好");
    let cursor = repair_mark_get(&conn, "gbk_subjects");
    assert_eq!(cursor, 1200, "游标应停在已处理的最大 id");
    // 新增一封后再跑：只处理新增（游标续跑，不重扫历史）
    insert(&conn, 1);
    repair_gbk_subjects(&mut conn).unwrap();
    let fixed: i64 = conn
        .query_row(
            "SELECT count(*) FROM emails WHERE subject = '会议通知'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fixed, 1201, "新增行也应被修复");
    assert_eq!(repair_mark_get(&conn, "gbk_subjects"), 1201);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 附件读取上限（审计 R55）：超大文件在读之前就被 metadata 挡住
/// （用稀疏文件造大小，不真占磁盘，也不进内存）
#[test]
fn oversized_attachment_file_is_rejected_before_read() {
    let dir = std::env::temp_dir().join(format!("corpmail-attcap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let big = dir.join("huge.gz");
    let f = std::fs::File::create(&big).unwrap();
    f.set_len(300 * 1024 * 1024).unwrap(); // 300 MB 稀疏文件
    drop(f);
    assert!(
        read_attach_file(&big).is_none(),
        "超过上限的附件文件应在读取前被判失败"
    );
    // 正常小文件照常读得到
    let small = dir.join("small.gz");
    std::fs::write(&small, b"abc").unwrap();
    assert_eq!(read_attach_file(&small).as_deref(), Some(&b"abc"[..]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 读不了 ≠ 已清理（审计 R58）：权限不足必须与「文件不存在」区分开，
/// 否则 UI 报「附件已被清理」，用户会去重新收件而不是修权限。
/// 只在 Unix 跑：Windows 的 chmod 语义不同（只读位不阻止读取）
#[cfg(unix)]
#[test]
fn attachment_read_distinguishes_permission_from_missing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("corpmail-attperm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let locked = dir.join("locked.gz");
    std::fs::write(&locked, b"data").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    match read_attach_gz(&locked) {
        Err(AttachIo::Unreadable(why)) => {
            assert!(why.contains("权限"), "应说明权限问题而不是笼统失败：{why}")
        }
        other => panic!("权限不足应判 Unreadable，实际：{:?}", other.is_ok()),
    }
    // 不存在 → Missing
    assert!(matches!(
        read_attach_gz(&dir.join("nope.gz")),
        Err(AttachIo::Missing)
    ));
    // 还原权限后清理（否则 remove_dir_all 会失败）
    let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o600));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 导出（审计 R61）：base64 逐块编码后仍按 76 列折行，且拼回来解码与原字节一致。
/// 旧实现把整段编码串拼成 String 再 join，单个大附件要占 4 份内存；改为按
/// 57 字节（= 76 字符、无 padding）切块直接追加，此用例钉住编码正确性
#[test]
fn eml_attachment_base64_wraps_at_76_cols_and_round_trips() {
    use crate::mail::eml;
    use base64::Engine as _;
    let (state, dir) = temp_state("r61-eml-b64");
    let id = save_draft(&state, &draft("多行附件", "正文")).unwrap();
    // 300 字节：跨 5 个 57 字节块，末块带 padding
    let payload: Vec<u8> = (0..300u32).map(|i| (i % 251) as u8).collect();
    add_attachment_bytes(&state, id, "blob.bin", "application/octet-stream", &payload).unwrap();

    let raw = String::from_utf8(eml::build_eml(&state, id).unwrap()).unwrap();
    let after = raw
        .split("Content-Disposition: attachment")
        .nth(1)
        .expect("应写出附件头");
    let block = after.split("\r\n\r\n").nth(1).expect("附件头后应有空行");
    let mut lines: Vec<&str> = Vec::new();
    for line in block.split("\r\n") {
        if line.starts_with("--") {
            break;
        }
        if !line.is_empty() {
            lines.push(line);
        }
    }
    assert!(lines.len() > 1, "300 字节必须折成多行：{lines:?}");
    assert!(
        lines.iter().all(|l| l.len() <= 76),
        "单行超 76 列：{lines:?}"
    );
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(lines.concat())
        .unwrap();
    assert_eq!(decoded, payload, "逐块编码后拼回必须与原字节一致");
    cleanup(&dir);
}

/// 导出（审计 R61）：附件已被清理时导出照样成功，且不再声明 multipart/mixed
/// （预检只查元数据/存在性，不读字节；写阶段读不到就跳过该附件）
#[test]
fn eml_export_skips_cleaned_attachment() {
    use crate::mail::eml;
    let (state, dir) = temp_state("r61-eml-detached");
    let id = save_draft(&state, &draft("带清理附件", "正文")).unwrap();
    add_attachment_bytes(&state, id, "big.bin", "application/octet-stream", b"abc").unwrap();
    state
        .with_conn(|conn| {
            conn.execute(
                "UPDATE attachments SET detached = 1 WHERE email_id = ?1",
                [id],
            )
            .map_err(|e| e.to_string())
        })
        .unwrap();

    let report = eml::build_eml_report(&state, id).unwrap();
    assert_eq!(report.skipped_attachments, 1, "必须回报被清理的附件数，禁止静默导出");
    let raw = String::from_utf8(report.bytes).unwrap();
    assert!(raw.starts_with("From: "), "导出应成功：{raw}");
    assert!(
        !raw.contains("multipart/mixed"),
        "无可用附件时不该声明 mixed：{raw}"
    );
    assert!(
        !raw.contains("Content-Disposition: attachment"),
        "已清理的附件不应出现在导出里"
    );
    cleanup(&dir);
}

/// 审计 R62：收件重试与已读回写共用同一指数退避口径
#[test]
fn backoff_secs_is_exponential_and_capped() {
    // 收件轮内重试：15s 起翻倍，120s 上限（旧实现 15·n 线性）
    assert_eq!(backoff_secs(1, 15, 120), 15);
    assert_eq!(backoff_secs(2, 15, 120), 30);
    assert_eq!(backoff_secs(3, 15, 120), 60);
    assert_eq!(backoff_secs(4, 15, 120), 120);
    assert_eq!(backoff_secs(30, 15, 120), 120, "必须封顶，不能无限翻倍");
    // 已读回写：60s 起 / 600s 上限（与 seen::backoff 序列一致）
    assert_eq!(backoff_secs(1, 60, 600), 60);
    assert_eq!(backoff_secs(3, 60, 600), 240);
    assert_eq!(backoff_secs(5, 60, 600), 600);
}

// ---------- A14（audit 2026-11-16）：Windows 保存白名单 ----------

/// A14：Windows 白名单抽成平台无关纯函数，macOS 上注入模拟环境量 + `sep='\'`
/// 断言行为（macOS 无法运行 Windows 测试二进制；windows-gnu 只做 clippy 门禁）。
/// 旧 4 变量黑名单在 `var_os` 取不到时退化成全放行：
/// `C:\inetpub\wwwroot\shell.aspx` 一路绿灯
#[test]
fn windows_save_whitelist_blocks_system_locations() {
    use std::collections::HashMap;
    use std::ffi::OsString;
    let env: HashMap<&str, &str> = [
        ("USERPROFILE", r"C:\Users\e2e"),
        ("TEMP", r"C:\Users\e2e\AppData\Local\Temp"),
        ("SystemRoot", r"C:\Windows"),
    ]
    .into_iter()
    .collect();
    let get = move |k: &str| env.get(k).map(|v| OsString::from(*v));
    let roots = windows_roots(&get);
    let judge = |p: &str| allowed(&p.to_lowercase(), &roots, '\\');

    assert!(!judge(r"C:\Windows\System32\x.txt"), "系统目录必须拒绝");
    assert!(
        !judge(r"C:\inetpub\wwwroot\shell.aspx"),
        "Web 根必须拒绝（旧黑名单取不到变量时此处放行）"
    );
    assert!(
        judge(r"C:\Users\e2e\Documents\x.txt"),
        "用户目录（USERPROFILE 下）放行"
    );
    assert!(
        judge(r"C:\Users\e2e\AppData\Local\Temp\eml\x.eml"),
        "临时目录放行"
    );
    assert!(
        judge(r"D:\out\x.txt"),
        "非系统盘任意路径放行（存到 D 盘是常见诉求）"
    );
    assert!(judge(r"E:\"), "非系统盘根放行");

    // 环境量全缺失（服务进程/精简环境）：非系统盘白名单兜底仍在，
    // 系统盘上未放大的位置继续被拦——黑名单形态会退化成全放行
    let roots2 = windows_roots(&|_| None);
    let judge2 = |p: &str| allowed(&p.to_lowercase(), &roots2, '\\');
    assert!(
        !judge2(r"C:\Windows\System32\x.txt"),
        "缺环境量时系统目录仍必须拒绝"
    );
    assert!(judge2(r"D:\out\x.txt"), "缺环境量时非系统盘仍可用");
}

/// 复查 N3：prune_empty_dirs 不得跟随软链月目录去删数据目录外的空目录。
/// 旧实现 is_dir() 跟随链接 → 递归进外部目录 → remove_dir 外部空子目录。
#[cfg(unix)]
#[test]
fn prune_empty_dirs_does_not_follow_symlinked_month_dir() {
    let base = std::env::temp_dir().join(format!("corpmail-n3-prune-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("attachments");
    std::fs::create_dir_all(&root).unwrap();

    // 外部目录：含一个空子目录（prune 若跟随软链会删它）
    let ext = base.join("external");
    let empty_child = ext.join("empty-child");
    std::fs::create_dir_all(&empty_child).unwrap();
    // 外部非空子目录（对照组：即便跟随也不会被删，确保断言只针对空目录）
    let non_empty = ext.join("non-empty");
    std::fs::create_dir_all(&non_empty).unwrap();
    std::fs::write(non_empty.join("keep.txt"), b"keep").unwrap();

    // 月目录软链 → 外部目录
    std::os::unix::fs::symlink(&ext, root.join("2026-01")).unwrap();

    prune_empty_dirs(&root);

    assert!(
        empty_child.exists(),
        "软链月目录外的空子目录绝不能被删（不跟随链接）"
    );
    assert!(non_empty.join("keep.txt").exists(), "外部文件不受影响");
    assert!(
        std::fs::symlink_metadata(root.join("2026-01"))
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false),
        "软链本身保留"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// 复查 N3 回归：正常真实目录的空目录仍应被回收（确认加软链判定未破坏主功能）
#[test]
fn prune_empty_dirs_still_removes_real_empty_dirs() {
    let base = std::env::temp_dir().join(format!("corpmail-n3-prune-real-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("attachments");
    let empty_edir = root.join("2026-01/123");
    std::fs::create_dir_all(&empty_edir).unwrap();

    prune_empty_dirs(&root);
    assert!(!empty_edir.exists(), "真实空目录应被回收");
    assert!(!root.join("2026-01").exists(), "变空后月目录也应回收");
    let _ = std::fs::remove_dir_all(&base);
}

/// P3-2：写失败必须上抛，不能被吞成「未翻转 / 行不存在」导致 UI 误判成功
#[test]
fn flag_writes_report_sql_failure() {
    let (state, dir) = temp_state("p32-writefail");
    let id = save_draft(&state, &draft("写失败", "正文")).unwrap();
    // 触发器拦 unread 与 starred 的 UPDATE（RAISE(ABORT) 让 execute 返回 Err）
    state
        .with_conn(|c| {
            c.execute_batch(
                "CREATE TRIGGER p32_no_unread BEFORE UPDATE OF unread ON emails
                 BEGIN SELECT RAISE(ABORT, 'injected-unread'); END;
                 CREATE TRIGGER p32_no_star BEFORE UPDATE OF starred ON emails
                 BEGIN SELECT RAISE(ABORT, 'injected-star'); END;",
            )
        })
        .unwrap();
    assert!(mark_unread(&state, id).is_err(), "标未读失败必须 Err");
    assert!(toggle_star(&state, id).is_err(), "星标失败必须 Err");
    cleanup(&dir);
}

#[test]
fn p72_thread_mails_external_flag_matches_is_external_addr() {
    // 第七轮 P2-1：ext_col 的 :dom 与 thread_mails 的 ?1 撞号，
    // 会让所有会话邮件误标「外部」（参数总数恰好匹配，静默错误）。
    let (state, dir) = temp_state("p72-thread-external");
    state.with_conn(|c| {
        c.execute_batch(
            "INSERT INTO emails(direction, folder, status, from_addr, to_addrs, subject,
                                subject_tokens, body_tokens, thread_key, unread, created_at) VALUES
            ('in','inbox','received','boss@chinatelecom.cn','me@chinatelecom.cn','会话','会话','会话','会话',0,1),
            ('in','inbox','received','peer@x.cn','me@chinatelecom.cn','Re: 会话','会话','会话','会话',0,2)",
        )
        .unwrap();
    });
    let detail = thread_mails(&state, 1, "@chinatelecom.cn").unwrap().unwrap();
    assert_eq!(detail.items.len(), 2);
    assert_eq!(
        detail.items[0].from_external,
        is_external_addr("boss@chinatelecom.cn", "@chinatelecom.cn"),
        "内部域邮件不得误标外部（基线 :dom 撞号会恒 true）"
    );
    assert_eq!(
        detail.items[1].from_external,
        is_external_addr("peer@x.cn", "@chinatelecom.cn"),
        "外部域邮件须标外部"
    );
    assert!(!detail.items[0].from_external);
    assert!(detail.items[1].from_external);
    cleanup(&dir);
}

#[test]
fn p72_empty_internal_domain_keeps_list_search_batch_working() {
    // 第七轮 P2-2：external_col 空域分支去掉 :dom，但 list/search/batch
    // 恒绑定/传位该参数 → InvalidParameterName / InvalidParameterCount。
    let (state, dir) = temp_state("p72-empty-domain");
    state.with_conn(|c| {
        c.execute_batch(
            "INSERT INTO emails(direction, folder, status, from_addr, to_addrs, subject,
                                subject_tokens, body_tokens, thread_key, unread, created_at) VALUES
            ('in','inbox','received','a@x.cn','me@x.cn','测试','测试','测试','测试',0,1)",
        )
        .unwrap();
    });
    let q = ListQuery {
        folder: "inbox".into(),
        page: 1,
        unread_only: false,
        external_only: false,
        internal_domain: String::new(),
        per: 10,
        sort: SortKey::DateDesc,
        from_filter: String::new(),
        date_from: 0,
        date_to: 0,
        has_attach: false,
    };
    let (items, total) = list(&state, &q).expect("空域 list 不得报参数错");
    assert_eq!(total, 1);
    assert!(items[0].from_external, "空内部域时所有来信均外部");
    assert!(
        search(&state, "测试", &q).expect("空域 search 不得报参数错").is_some(),
        "空域 search 须正常命中"
    );
    let n = batch_apply(
        &state,
        &BatchTarget::SelectAll {
            exclude: vec![],
            query: q,
        },
        BatchAction::MarkRead,
    )
    .expect("空域跨页全选不得报参数错");
    assert_eq!(n, 1);
    cleanup(&dir);
}

#[test]
fn p71_external_sql_escapes_like_wildcards_in_domain() {
    // 第七轮 P3-1：域名含 _ 时 SQL LIKE 会与 Rust ends_with 分叉。
    let (state, dir) = temp_state("p71-like-escape");
    state.with_conn(|c| {
        c.execute_batch(
            "INSERT INTO emails(direction, folder, status, from_addr, to_addrs, subject,
                                subject_tokens, body_tokens, thread_key, unread, created_at) VALUES
            ('in','inbox','received','u@corpXtelecom.cn','me@corp_telecom.cn','测试','测试','测试','测试',0,1),
            ('in','inbox','received','v@corp_telecom.cn','me@corp_telecom.cn','测试','测试','测试','测试',0,2)",
        )
        .unwrap();
    });
    let detail = thread_mails(&state, 1, "corp_telecom.cn").unwrap().unwrap();
    assert_eq!(detail.items.len(), 2);
    for item in &detail.items {
        assert_eq!(
            item.from_external,
            is_external_addr(&item.from_display, "corp_telecom.cn"),
            "含 _ 域名下 SQL 与 Rust 判定须一致（{:?}）",
            item.from_display
        );
    }
    // u@corpXtelecom.cn 的 _ 若未转义会被当成单字符通配命中，误判为内部
    assert!(detail.items[0].from_external, "corpXtelecom.cn 应判外部");
    assert!(!detail.items[1].from_external, "corp_telecom.cn 应判内部");
    cleanup(&dir);
}

#[test]
fn p74_outgoing_attachments_use_capped_file_read() {
    // 第七轮 P3-4：出站附件须与预览/另存同口径走 read_attach_gz（metadata
    // 预检 + 256MB 上限），不得裸 std::fs::read 把被篡改的大文件读进内存。
    const SRC: &str = include_str!("../mail/mod.rs");
    let start = SRC.find("pub fn outgoing_attachments(").unwrap();
    let body = &SRC[start..];
    let body = &body[..body.find("\n    let bytes = gunzip").unwrap_or(body.len())];
    assert!(
        body.contains("read_attach_gz(&root.join("),
        "出站 file 附件必须走有上限的 read_attach_gz"
    );
    assert!(
        !body.contains("std::fs::read("),
        "出站 file 附件不得裸 fs::read（无大小预检）"
    );
}

#[test]
fn p84_no_at_addr_external_flag_matches_rust() {
    // 第八轮 P3-4：无 @ 的地址（MAILER-DAEMON）与 user@（空域名）在
    // SQL external_col 与 Rust is_external_addr 两侧必须同口径。
    let (state, dir) = temp_state("p84-no-at-external");
    state.with_conn(|c| {
        c.execute_batch(
            "INSERT INTO emails(direction, folder, status, from_addr, to_addrs, subject,
                                subject_tokens, body_tokens, thread_key, unread, created_at) VALUES
            ('in','inbox','received','MAILER-DAEMON','me@chinatelecom.cn','退信1','退信1','退信1','退信1',0,1),
            ('in','inbox','received','user@','me@chinatelecom.cn','退信2','退信2','退信2','退信2',0,2),
            ('in','inbox','received','boss@chinatelecom.cn','me@chinatelecom.cn','正常','正常','正常','正常',0,3)",
        )
        .unwrap();
    });
    let q = ListQuery {
        folder: "inbox".into(), page: 1, unread_only: false, external_only: false,
        internal_domain: "@chinatelecom.cn".into(), per: 10, sort: SortKey::DateDesc,
        from_filter: String::new(), date_from: 0, date_to: 0, has_attach: false,
    };
    let (items, _) = list(&state, &q).unwrap();
    assert_eq!(items.len(), 3);
    for it in &items {
        assert_eq!(
            it.from_external,
            is_external_addr(&it.from_display, "@chinatelecom.cn"),
            "SQL 与 Rust 外部判定须一致：{:?}",
            it.from_display
        );
    }
    // 无 @ / 空域名都是非外部，正常内部域也非外部
    for it in &items { assert!(!it.from_external, "{} 不应标外部", it.from_display); }
    cleanup(&dir);
}

/// 第十轮 P2-3：标准 JSON/XML MIME 与扩展名兜底同口径，都能文本预览。
#[test]
fn p103_standard_json_xml_mime_previews_as_text() {
    assert_eq!(preview_kind_of("application/json", "data.json"), "text");
    assert_eq!(preview_kind_of("application/xml", "data.xml"), "text");
    assert_eq!(preview_kind_of("application/ld+json", "data.jsonld"), "text");
    assert_eq!(preview_kind_of("text/html", "x.html"), "", "HTML 仍不可内嵌");
}

/// 第十三轮 P1-1：Windows canonicalize 返回 `\\?\d:\...`，盘符白名单必须
/// 同时收 verbatim 与裸形态，否则「目录存在就拒绝、不存在就放行」。
#[test]
fn r131_windows_roots_cover_verbatim_drive_prefix() {
    use std::ffi::OsString;
    let roots = windows_roots(&|k| match k {
        "USERPROFILE" => Some(OsString::from(r"C:\Users\e2e")),
        "SystemRoot" => Some(OsString::from(r"C:\Windows")),
        _ => None,
    });
    assert!(roots.iter().any(|r| r == r"d:"), "裸盘符根须保留：{roots:?}");
    assert!(
        roots.iter().any(|r| r == r"\\?\d:"),
        "canonicalize 的 verbatim 盘符根须收录：{roots:?}"
    );
    // 两种形态都要能判进白名单
    assert!(allowed(r"\\?\d:\out\report.csv", &roots, '\\'));
    assert!(allowed(r"d:\out\new\report.csv", &roots, '\\'));
}

/// 第十三轮 P1-2：Windows 保留设备名（CON/PRN/NUL/COM1/LPT9）不得作另存名。
#[test]
fn r132_windows_reserved_device_names_are_sanitized() {
    for name in ["CON.txt", "nul.pdf", "Com1.csv", "LPT9.xlsx", "AUX", "prn.log"] {
        let fixed = os_safe_name(name, true);
        assert_ne!(&fixed, name, "保留设备名须改写：{name}");
        let base = fixed.split('.').next().unwrap_or("").to_ascii_uppercase();
        assert!(!matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "LPT9"),
            "改写后仍保留：{name} → {fixed}");
    }
    // 正常文件名不受影响
    assert_eq!(os_safe_name("报告.pdf", true), "报告.pdf");
    assert_eq!(os_safe_name("CONFERENCE.txt", true), "CONFERENCE.txt");
}

// ---------- R15：附件源类型守卫 / 附件写盘不可穿越符号链接 ----------

/// R15 P2：guard_attach_source 必须与 guard_save_dest 对称拒绝非普通文件
/// （FIFO/设备）。这类文件的 fs::read 会永久阻塞 UI（无超时）。可被注入
/// 的 IO 失败无法在单测稳定构造 FIFO，用源码护栏钉死该判定分支存在。
#[test]
fn r15_guard_attach_source_rejects_non_regular_file() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/mail/mod.rs"))
        .expect("源码可读");
    let at = src.find("pub fn guard_attach_source(").expect("守卫存在");
    let end = src[at..].find("\npub fn ").map(|p| at + p).unwrap_or(src.len());
    let body = &src[at..end];
    assert!(
        body.contains("!md.is_file()"),
        "guard_attach_source 必须拒绝 FIFO/设备（非普通文件）：{body}"
    );
    assert!(
        body.contains("symlink_metadata"),
        "类型判定必须走 symlink_metadata（不跟随链接）：{body}"
    );
}

/// R15 P2：写盘碰撞检测必须把符号链接（含悬空链接）视为已占用。旧实现
/// Path::exists() 跟随链接，悬空链接返回 false → fs::write 写穿到外部路径。
/// 用源码护栏钉死判定口径，并正向验证 symlink_metadata 与 exists 的差异。
#[test]
fn r15_attachment_collision_treats_symlink_as_occupied() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/mail/mod.rs"))
        .expect("源码可读");
    let at = src.find("fn insert_attachment(").expect("写盘函数存在");
    let end = src[at..].find("\n/// ").map(|p| at + p).unwrap_or(src.len());
    let body = &src[at..end];
    assert!(
        body.contains("candidate).symlink_metadata().is_err()"),
        "碰撞检测须用 symlink_metadata（链接视为占用）：{body}"
    );
    assert!(
        !body.contains("!ctx.root.join(&candidate).exists()"),
        "旧实现 exists() 跟随悬空链接，必须移除：{body}"
    );
    // 正向：悬空链接的 exists() 为 false 而 symlink_metadata 可见（Unix）
    #[cfg(unix)]
    {
        let base = std::env::temp_dir().join(format!("r15-attach-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let link = base.join("dangling.gz");
        std::os::unix::fs::symlink("/nonexistent/corpmail-r15", &link).unwrap();
        assert!(!link.exists(), "前置：悬空链接 exists() 为 false");
        assert!(link.symlink_metadata().is_ok(), "symlink_metadata 能看到链接");
        std::fs::remove_dir_all(&base).unwrap();
    }
}

#[test]
fn r24_timezone_cache_ttl_short_and_sched_uses_fresh_zone() {
    // R24：展示缓存 TTL 缩到 5 分钟；定时解析（civil→epoch）用 fresh 时区，
    // 不共享展示缓存——否则改时区后用户按本地时钟设的定时会偏移。
    let src = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/mail/mod.rs"),
    )
    .expect("mail/mod.rs 可读");
    let ttl: i64 = src
        .split("const TZ_TTL_SECS: i64 = ")
        .nth(1)
        .and_then(|s| s.split(';').next())
        .and_then(|s| s.trim().parse().ok())
        .expect("TTL 常量存在");
    assert!(ttl <= 300, "时区缓存 TTL 须 <= 300 秒，实际 {ttl}");
    let start = src.find("pub fn sched_epoch_of(").expect("sched_epoch_of 存在");
    let body = &src[start..];
    let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
    assert!(
        body.contains("jiff::Zoned::now().time_zone()"),
        "定时解析须用 fresh 时区：{body}"
    );
    assert!(
        !body.contains("local_tz()"),
        "定时解析不得用展示缓存时区：{body}"
    );
}

#[test]
fn r24_quick_check_detects_healthy_db() {
    // R24 D3：PRAGMA quick_check 健康库返回 ok；后台检查失败才写标记供 UI 提示。
    let dir = std::env::temp_dir().join(format!("mbx-qc-r24-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("corpmail.db");
    let conn = crate::db::open(&db_path).unwrap();
    assert!(crate::db::quick_check_report(&conn).is_ok(), "健康库须通过 quick_check");
    assert!(
        !crate::db::check_failed_marker(&db_path).exists(),
        "健康库不得留损坏标记"
    );
    drop(conn);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn r24_quick_check_runs_once_per_path_per_process() {
    // 独立复审 P2：notify::on_fetch_finished 每轮收件都 db::open，
    // quick_check 必须在同路径首次成功检查后短路，不能全库反复扫。
    let src = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db.rs"),
    )
    .expect("db.rs 可读");
    let start = src
        .find("fn quick_check_background(")
        .expect("quick_check_background 存在");
    let body = &src[start..];
    let body = &body[..body.find("\n}").unwrap_or(body.len())];
    let guard = body
        .find("if set.contains(&key)")
        .expect("同路径须短路已检查项");
    let check = body
        .find("quick_check_report(&conn)")
        .expect("未检查路径才执行 quick_check");
    assert!(
        guard < check,
        "必须先查已检查集合再跑 quick_check：{body}"
    );
    assert!(
        body.contains("QUICK_CHECKED"),
        "每进程检查集合必须存在，避免每轮收件全库扫描"
    );
}

#[test]
fn quick_check_lock_contention_is_not_corruption() {
    // FTS5 校验撞并发写锁报 `database is locked`（SQLITE_BUSY），与
    // `malformed inverted index` / `database disk image is malformed` 的真实
    // 损坏完全不同；误判会让用户看到假的「数据可能损坏」横幅。
    for err in [
        "unable to validate the inverted index for FTS5 table main.email_fts: database is locked",
        "database is locked",
        "database table is locked",
        "database is busy",
        "Database is LOCKED",
    ] {
        assert!(crate::db::is_lock_contention(err), "锁竞争须识别：{err}");
    }
    for err in [
        "malformed inverted index for FTS5 table main.email_fts",
        "database disk image is malformed",
        "database corruption",
        "ok",
    ] {
        assert!(
            !crate::db::is_lock_contention(err),
            "真实损坏不得当锁竞争放过：{err}"
        );
    }
}

#[test]
fn quick_check_lock_contention_never_writes_corruption_marker() {
    // 静态护栏：锁竞争分支只能退避重试 + 记日志，不得写损坏标记；
    // 只有兜底的真损坏分支才允许 std::fs::write(marker)。
    let src = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db.rs"),
    )
    .expect("db.rs 可读");
    let start = src
        .find("fn quick_check_background(")
        .expect("quick_check_background 存在");
    let body = &src[start..];
    let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
    let guard = body
        .find("is_lock_contention(&err)")
        .expect("须按锁竞争分类");
    let retry = body
        .find("QUICK_CHECK_RETRY_DELAYS")
        .expect("锁竞争须退避重试");
    let write = body
        .find("std::fs::write(")
        .expect("真损坏分支须写标记");
    assert!(
        guard < retry && retry < write,
        "分类→退避→真损坏写标记的顺序须固定：{body}"
    );
    let lock_branch = &body[guard..write];
    assert!(
        !lock_branch.contains("std::fs::write"),
        "锁竞争分支不得写损坏标记：{lock_branch}"
    );
    assert!(
        body.contains("return Ok(());"),
        "锁竞争耗尽须正常返回，不触发失败横幅"
    );
}

#[test]
fn quick_check_background_clears_stale_marker() {
    // 后台检查用独立只读连接跑通后必须清掉上次失败遗留的标记，
    // 否则横幅会长期滞留。用带进程号的独立目录避免污染 QUICK_CHECKED 集合。
    let dir = std::env::temp_dir().join(format!("mbx-qc-bg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("corpmail.db");
    {
        let conn = crate::db::open(&db_path).unwrap();
        drop(conn);
    }
    let marker = crate::db::check_failed_marker(&db_path);
    std::fs::write(&marker, "stale").unwrap();
    crate::db::spawn_quick_check(db_path.clone(), |_| {});

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while marker.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!marker.exists(), "健康库后台检查后须清除遗留损坏标记");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn quick_check_background_reports_failure_without_panic() {
    // 只读连接打不开时须走回调提示，不能 panic 或静默吞掉。
    let dir = std::env::temp_dir().join(format!("mbx-qc-fail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    // 传目录而非不存在的文件：普通 open 会自动建空库，目录才会真正打开失败。
    crate::db::spawn_quick_check(dir.clone(), move |err| {
        let _ = tx.send(err);
    });
    let err = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("打开失败必须回调上层出横幅");
    assert!(!err.trim().is_empty(), "失败回调须带 SQLite 原文错误");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn r39_write_replace_at_preserves_target_permissions() {
    // R39 P1：rename 用临时文件 inode 替换目标，R36 的 O_TRUNC 会保留 chmod
    // 600，R37 改 rename 后丢失变 644（共享机器上隐私面扩大）。覆盖已有
    // 普通文件前必须继承其权限；软链场景仍按 R37 只替换链目录项。
    use std::os::unix::fs::PermissionsExt;
    let (_state, dir) = temp_state("r39-perm");
    let dest = dir.join("dest.txt");
    std::fs::write(&dest, b"OLD").unwrap();
    let mut perms = std::fs::metadata(&dest).unwrap().permissions();
    perms.set_mode(0o600);
    std::fs::set_permissions(&dest, perms).unwrap();
    write_replace_at(&dest, b"NEW").unwrap();
    let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "覆盖写必须保留目标权限：{mode:o}");
    assert_eq!(std::fs::read(&dest).unwrap(), b"NEW");
    cleanup(&dir);
}

#[test]
fn r40_windows_perm_inherit_guard() {
    // R40 P2：Windows 的 std::fs::Permissions 只有 READONLY 一位。R39 把目标
    // 权限无差别复制到 tmp，会让覆盖只读目标失败后 tmp 也删不掉——邮件正文
    // 明文临时文件永久残留。权限继承必须被 #[cfg(not(windows))] 圈住，且
    // chmod 失败不得吞掉（静默放宽权限比保存失败更糟）。
    let src = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/mail/mod.rs"),
    )
    .expect("mod.rs 可读");
    let start = src
        .find("pub(crate) fn write_replace_at(")
        .expect("write_replace_at 存在");
    let body = &src[start..];
    let body = &body[..body.find("\n}\n").map(|i| i + 2).unwrap_or(body.len())];
    let inherit = body
        .find("std::fs::set_permissions(&tmp, md.permissions())")
        .expect("Unix 权限继承仍须存在");
    let cfg = body[..inherit]
        .rfind("#[cfg(not(windows))]")
        .expect("权限继承必须限定非 Windows，避免只读 tmp 残留");
    let guard = body[..inherit]
        .rfind("if let Ok(md) = std::fs::symlink_metadata(path)")
        .expect("继承前须 symlink_metadata 判普通文件");
    assert!(cfg < guard, "cfg 守卫必须在继承块之前：{body}");
    assert!(
        !body.contains("let _ = std::fs::set_permissions(&tmp"),
        "chmod 失败不得静默吞掉，否则覆盖写会放宽隐私文件权限：{body}"
    );
}

#[test]
fn r43_control_chars_in_url_variants_go_through_proxy() {
    // R43：WHATWG URL 解析忽略 ASCII tab/LF/CR，氨净化器据此放行
    // `htt\nps://`、`/\n/host` 等变体；代理判定必须同样剥除，否则
    // WebView 直连第三方、绕过代理 SSRF 校验与隐私开关。
    let cases = [
        ("lf-scheme", "htt\nps://tracker.example/p.png"),
        ("cr-scheme", "htt\rps://tracker.example/p.png"),
        ("entity-tab-scheme", "htt&#9;ps://tracker.example/p.png"),
        ("lf-slashes", "/\n/tracker.example/p.png"),
        ("tab-slashes", "/\t/tracker.example/p.png"),
        ("uppercase-scheme", "HTTPS://TRACKER.EXAMPLE/p.png"),
        ("extra-slashes", "https:///tracker.example/p.png"),
        ("backslash-mix", "https:\\tracker.example\\p.png"),
        ("protocol-relative", "//tracker.example/p.png"),
        ("userinfo", "https://user@tracker.example/p.png"),
        ("idna", "https://例子.测试/p.png"),
        ("ipv6", "https://[::1]/p.png"),
    ];
    for (label, raw) in cases {
        let html = format!(r#"<img src="{raw}">"#);
        let out = sanitize_html(&html);
        assert!(
            out.contains("/proxy/image?url="),
            "{label} 须走代理，不得直连：{out}"
        );
        assert!(
            !out.contains("tracker.example") || out.contains("tracker.example%2Fp.png"),
            "{label} 代理 URL 里编码主机名不算直连：{out}"
        );
    }
    // CSS url() 与 img src 共用同一真源
    let css = sanitize_html(
        r#"<div style="background:url('htt&#10;ps://tracker.example/b.png')">x</div>"#,
    );
    assert!(css.contains("/proxy/image?url="), "CSS 控制字符变体须走代理：{css}");

    // 负例：非远程形态不得被规范化函数误判（否则相对路径/内联图会被改写破图）
    for raw in ["data:image/png;base64,AA", "cid:inline1", "/local/x.png", "javascript:alert(1)"] {
        assert!(
            canonical_remote_url(raw).is_none(),
            "非远程形态不得规范化为代理 URL：{raw}"
        );
    }
}

/// R43 收敛：改写层输出与代理层解析必须同源同口径。
/// 旧实现两处各自解析（改写层手写前缀、代理层 Url::parse(&raw) 且拿 raw 建连），
/// 同一变体在两端可能得到不同结果；共享 canonical_remote_url 后必须完全一致。
#[test]
fn r43_canonical_url_shared_by_rewriter_and_proxy() {
    fn proxy_param(html: &str) -> String {
        let out = sanitize_html(html);
        let at = out.find("/proxy/image?url=").unwrap_or_else(|| panic!("须改写为代理：{out}"));
        let start = at + "/proxy/image?url=".len();
        let end = out[start..].find('"').map(|i| start + i).unwrap_or(out.len());
        let enc = out[start..end].replace("&amp;", "&");
        // enc 是「url=」之后的裸百分号串（无 '='），form_urlencoded 把它
        // 解析为 key，value 为空；必须取 key 才是原始 URL。
        url::form_urlencoded::parse(enc.as_bytes())
            .next()
            .map(|(k, _)| k.into_owned())
            .expect("url 参数存在")
    }

    for raw in [
        "htt\nps://tracker.example/p.png",
        "https:/\\tracker.example/p.png",
        "/\\tracker.example/p.png",
        "//tracker.example/p.png",
        "HTTPS://TRACKER.EXAMPLE/p.png",
        "https:///tracker.example/p.png",
        "https://user@tracker.example/p.png",
        "https://例子.测试/p.png",
    ] {
        let rewritten = proxy_param(&format!(r#"<img src="{raw}">"#));
        let from_proxy = canonical_remote_url(&rewritten).unwrap_or_else(|| panic!("代理层须能解析改写层输出：{rewritten}"));
        let direct = canonical_remote_url(raw).unwrap_or_else(|| panic!("原始变体须可规范化：{raw}"));
        assert_eq!(from_proxy.as_str(), direct.as_str(), "两端规范化必须一致：{raw}");
    }
    // IDNA host 由标准库转 punycode，代理层不再拿中文 host 直接建连
    let idna = canonical_remote_url("https://例子.测试/p.png").unwrap();
    assert_eq!(idna.as_str(), "https://xn--fsqu00a.xn--0zwm56d/p.png");
}
