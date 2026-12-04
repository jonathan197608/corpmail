# CorpMail · 企业邮箱客户端

CorpMail（中文名「企业邮箱客户端」）是一款本地优先的企业邮箱桌面客户端，基于
Tauri 2 + htmx 构建，Rust 端渲染，运行时无 Node 依赖。预置中国电信企业邮箱参数，
同时支持自定义标准 IMAP / SMTP 服务器。

邮件、附件与联系人全部保存在本机，不经过任何第三方邮件中转；密码优先存入系统凭据
保管（Windows 凭据管理器 / macOS 钥匙串），不可用时降级为独立密钥的本地加密。
内置中文全文检索、会话阅读、增量同步、草稿自动保存、富文本撰写、附件预览与导出、
定时发送与撤销、邮件模板、联系人补全、数据目录迁移与存储清理，邮箱数据始终由本机掌控。

## 功能特性

- **收发一体**：IMAP 收信 + SMTP 发信，本地 SQLite 存储（FTS5 全文检索 + jieba 中文分词）
- **中文全文检索**：按相关度搜索标题与正文，命中内容高亮；支持中文/英文/编号混合、多关键词 AND 组合
- **传输加密可选**：465/993 默认隐式 TLS，587/143 自动 STARTTLS，可在设置显式指定（含仅可信内网的明文模式）；连接失败会指出"当前端口按哪种方式连的、该改成什么"
- **收件体积保护**：单封超过上限（默认 50MB）只拉信头并保存占位邮件，正文与附件不下载；分批入库受封数与累计字节双阈值约束
- **增量同步**：IMAP 增量同步，本地阅读后批量回写已读状态（1.5s 合并窗口，一次连接覆盖多封）；手动 / 定时自动收取，可调整首拉范围并按需重新拉取
- **撰写与回复**：草稿自动保存、回复 / 全部回复 / 转发、富文本编辑、多附件添加与内联预览（图片 / PDF / 文本）、发送失败一键重新编辑
- **导出**：单封导出 `.eml` / Markdown（Markdown 带 front matter 供 AI 分析，短附件内嵌、大附件给路径）、批量"全部另存"
- **联系人管理**：首拉自动采集往来发件人，支持搜索、新增、删除与收件人补全联想（仅计直接往来，群发抄送不计次）
- **邮件模板**：设置页维护，撰写页一键插入（含富文本模板）
- **存储管理**：数据目录可迁移，自动清理策略可调（过期邮件 / 大附件 / 孤儿文件），存储占用与可释放空间一目了然
- **数据延续**：首设向导可沿用既有数据目录（仅当账号一致时，历史邮件与收件进度直接继承，删除操作同样延续）
- **凭据安全**：密码保存于操作系统凭据保管（Windows 凭据管理器 / macOS 钥匙串），钥匙串不可用时降级为本地加密（AES-256-GCM，密钥独立存放）
- **发件显示名**：未填写时自动从发件箱的历史发件人推断并写回配置；用户主动清空后不再自动回填
- **桌面体验**：系统托盘常驻（关窗隐藏、未读角标、托盘菜单），单实例运行，纯净运行时零 Node 依赖

## 安装

### Windows（生产版本仅商店 / 直发双渠道）

- **Microsoft Store（MSIX）**：商店渠道分发，认证后可从商店获取；安装包由 Microsoft 商店签名
- **GitHub Release / 内网（NSIS）**：见 [Releases](https://github.com/jonathan197608/corpmail/releases)，运行 `CorpMail_<version>_x64-setup.exe`（随 Cargo.toml 版本号，例如 `CorpMail_0.3.0_x64-setup.exe`）默认安装到 `C:\Program Files\CorpMail`。该安装器**未做代码签名**，首次运行时 Windows SmartScreen 会提示「未知发布者」，需点「更多信息 → 仍要运行」

> 两种渠道相互独立：MSIX 默认写虚拟化，`%APPDATA%` 写入进包私有目录，与 NSIS 渠道不共享数据；单实例互斥也不跨渠道，请勿同时运行两个渠道实例。若要在两渠道间共用邮件存档，首次启动向导里把数据目录选到同一个外部路径。安装器内嵌 WebView2 官方引导器（静默模式），无 Runtime 的机器会自动安装。

首次启动按向导填写邮箱账号（默认服务器已按中国电信企业邮箱预填：IMAP `imap.chinatelecom.cn:993` / SMTP `smtp.chinatelecom.cn:465`）。数据保存目录**默认为空且必须由用户选择**，未选择无法继续；集团邮箱的两条 OA 指引（生成客户端专用密码、选择拉取范围）只在首次设置且域名匹配 `chinatelecom.cn` 时展示在页面顶部。

### 从源码构建

要求：Rust stable、macOS/Linux（交叉编译 Windows 产物需 mingw-w64）或 Windows 原生。
运行时 crate `tauri` 为 2.12.5（见 Cargo.lock）；命令行 `tauri-cli` 独立发版，
当前为 2.12.4，两者版本号不同步属正常：

```bash
cargo install tauri-cli --version 2.12.4
```

交叉编译 Windows NSIS 安装器：

```bash
# macOS 宿主：必须用打包脚本，不能直接跑 cargo tauri build。
# 脚本前置两件必需事：patched makensis 的 PATH 注入、WebView2 Bootstrapper
# 打包缓存预置。缺前者 libiconv 在 "wchar_t" 通道对 C0/CJK/BOM 返回 EILSEQ，
# 标准 makensis 处理任意脚本即 bad_alloc 崩溃（中文语言文件另报 Bad text encoding）；
# 缺后者 bundler 会联网拉取 fwlink，内网拦截 go.microsoft.com 时打包失败。
scripts/build-windows.sh

# Linux / Windows 宿主：系统 nsis 即可（Linux 上 apt install nsis），无上述前置
cargo tauri build --target x86_64-pc-windows-gnu \
  --config '{"bundle":{"targets":["nsis"]}}'
```

> macOS 的 patched NSIS 工具链若尚未构建，先跑 `scripts/build-patched-nsis.sh`（从 NSIS 3.13 源码构建，约 1 分钟）；`build-windows.sh` 检测缺失会硬失败并给出该指引，不会静默回退到必崩的系统 makensis。

商店 MSIX 包由 `scripts/build-msix.ps1`（WinApp CLI）在 Windows 机上构建，详见 `store-assets/`。

### macOS 本地开发

首次需创建本地代码签名证书（每台机器一次）：

```bash
scripts/setup-macos-signing.sh   # 建自签名证书到登录钥匙串
scripts/dev-macos.sh             # 构建 → 重签 → 启动
```

不要直接用 `cargo tauri dev` 或 `cargo run`：链接器会给产物打 ad-hoc 签名，其 designated requirement 是 cdhash，每次重新链接都变；钥匙串条目的 ACL 按 DR 校验，于是每次构建后首次读密码都会弹授权窗口，点「始终允许」也只对当次 cdhash 生效。`dev-macos.sh` 在构建后用固定证书重签，DR 变为 `identifier + certificate leaf`，跨构建恒定。

`tauri build` 打包时使用 `tauri.conf.json` 的 `bundle.macOS.signingIdentity`（默认 `CorpMail Local`）；需要临时换证书时用环境变量 `APPLE_SIGNING_IDENTITY` 覆盖。该证书**不在信任链内**，仅供本地开发。生产版本只发布 Windows NSIS 与 Microsoft Store（MSIX），macOS 不产出 dmg、不作为分发目标。

## 技术栈

| 组件 | 选型 |
|---|---|
| 桌面框架 | Tauri 2（Rust 后端 + 系统 WebView） |
| 前端 | htmx + 服务端渲染（minijinja 模板） |
| 存储 | SQLite（rusqlite bundled，FTS5 + jieba 预分词） |
| 协议 | IMAP 3.0（收件）、lettre/SMTP（发件） |

## 隐私声明

[隐私声明（中文）](PRIVACY.zh-CN.md) · [Privacy Policy (English)](PRIVACY.en-US.md)：数据仅存储于本机，网络传输只发往您配置的 IMAP/SMTP 服务器，以及您打开的邮件正文里远程图片所在的服务器（应用仅代理取图，不带账号与正文）。

## 凭据存储

邮箱密码优先存系统钥匙串（Windows 凭据管理器 / macOS 钥匙串）。钥匙串不可用时
（权限受限、组策略禁用）降级为本地加密：密文存数据库 `settings` 表，**AES-256-GCM
密钥单独存 `<应用配置目录>/corpmail.key`（权限 0600）**，与数据库分开放置。
因此单独拿到 `corpmail.db`（备份、同步盘、误传）无法解出任何密码；密钥文件丢失
则需重新输入一次密码。

## Windows 生产发布物签名

生产版本只发布 Windows 两个渠道：NSIS 直装包与 Microsoft Store（MSIX）。

- **Microsoft Store（MSIX）**：由 Microsoft 商店在认证与分发时签名，安装时发布者为商店登记主体。
- **GitHub Release / 内网（NSIS 直装包）**：**不签名**。项目此前评估过第三方免费云签名（SignPath Foundation），该路线已废弃并从构建链移除。直装包首次运行会出现 SmartScreen「未知发布者」提示，请核对 Release 页给出的 SHA-256 后再安装。
- macOS 不作为生产发布渠道：本地自签名证书仅用于开发；仓库不产出或发布 dmg。

## 质量门禁与发布

### 本地门禁（改动必须全绿）

```bash
python3 e2e/check-mutation-anchors.py  # 先自检全部变异锚点唯一性（exit 1=锚点漂移须先修，不得算 KILL）
(cd src-tauri && cargo clippy --all-targets --offline -- -D warnings)
(cd src-tauri && cargo clippy --all-targets --offline --target x86_64-pc-windows-gnu -- -D warnings)  # Windows 交叉目标（build-windows.sh 同款，不可与上式并行）
(cd src-tauri && cargo test --lib --offline -- --test-threads=1)  # 单测各自持临时目录 + 钥匙串走 keyfile 分支，须串行
node --test e2e/unit/*.test.mjs  # 前端行为测试（Node vm 假 DOM/假时钟；已并入 run.sh 第 0 步）
./e2e/run.sh                     # 完整 GUI E2E（三阶段；第 0 步含前端行为测试）
```

门禁须在离线模式复现终值；两条 clippy 命令**不可并行**，变异验证不得与全量门禁并行，输出重定向后核对 `test result:` / `Finished`。依赖 CVE 扫描用 `cargo audit` 按需单独跑，不计入上述全绿终值。

E2E 三个阶段：主链路 `specs/*.spec.mjs` → 重装复用 `specs/phase2/08-*` → 生产后台迁移链
`specs/phase3/09-*`。前两阶段走同步迁移分支（95/90 断言同步响应），第三阶段由脚本临时注入
`CORPMAIL_E2E_BACKGROUND=1` / `CORPMAIL_E2E_NO_EXIT=1`，在 `--features e2e` 二进制里跑与生产
同构的后台线程并断言事件与落盘；这两个开关只在该阶段命令前缀上传，生产构建因
`cfg!(feature = "e2e")` 恒 false 而不受影响。

E2E 相关开关：

| 变量 | 作用 |
|---|---|
| `E2E_SKIP_PHASE2=1` | 单点调试单个 spec 时显式允许跳过阶段二（默认缺 marker 即失败） |
| `E2E_SKIP_PHASE3=1` | 单点调试时显式允许跳过阶段三（依赖阶段二的已配置终态） |
| `E2E_RUN_ID=<id>` | 固定产物目录名，便于复跑第三阶段（产物在 `e2e/artifacts/<id>-bg/`） |
| `E2E_ALLOW_UNSIGNED=1` | 没有固定签名身份时继续（本地默认直接退出） |
| `CORPMAIL_SIGN_IDENTITY` | 覆盖签名身份名，默认 `CorpMail Local` |

只重跑第三阶段（先用固定 ID 跑前两阶段并跳过第三阶段，再单点调起）：

```bash
E2E_RUN_ID=a3-debug E2E_SKIP_PHASE3=1 ./e2e/run.sh
cd e2e && CORPMAIL_E2E_BACKGROUND=1 CORPMAIL_E2E_NO_EXIT=1 CORPMAIL_E2E_HOME="$PWD/artifacts/a3-debug/home" CORPMAIL_E2E_SOURCE_DATA_DIR="$PWD/artifacts/a3-debug/reuse-data" E2E_RUN_ID="a3-debug-bg" ./node_modules/.bin/wdio run ./wdio.conf.mjs --spec ./specs/phase3/09-migration-background.spec.mjs
```

第三次复跑前需复位：迁移成功会把 `artifacts/a3-debug/home/.../corpmail.toml` 的
`data_dir_override` 改到 `a3-debug-bg/bg-moved-data`。把它改回 `a3-debug/reuse-data`
并删掉 `a3-debug-bg/`，否则断言的源目录与 app 实际数据目录不一致。

### 发版（本机手动）

仓库不跑任何云端流水线。生产发布只覆盖 Windows 两个渠道：NSIS 直装包手工挂到 GitHub Release，MSIX 提交 Microsoft Store；macOS 仅用于本地开发与交叉构建 Windows 包，不作为发布目标。

| 目标 | 命令 | 产物 |
|---|---|---|
| Windows 直发（NSIS） | `scripts/build-windows.sh` | `src-tauri/target/x86_64-pc-windows-gnu/release/bundle/nsis/*-setup.exe` |
| Microsoft Store（MSIX） | Windows 侧跑 `scripts/build-msix.ps1` | `*.msix` |

发版前先跑完上面的本地门禁；NSIS 产物由人工在 Releases 页上传并填写 SHA-256，MSIX 走 Partner Center 提交，提交后再打 `v*` 标签。每次发版必须从当前 HEAD 重新构建 NSIS，不得复用上次构建留下的安装器；MSIX 也必须从新 NSIS 安装后的目录打包。

### 应用内更新（暂未启用）

直发渠道**没有**接入 `tauri-plugin-updater`，原因有两条：

1. 打开 `bundle.createUpdaterArtifacts` 之后，**每一次**打包都要求提供更新签名私钥，否则构建直接失败——在密钥托管方式定下来之前，这会打断现有发版流程。
2. 更新检查要一个稳定托管的 `latest.json`（含每个平台的签名产物地址）。端点缺失或不可达时，界面上的「检查更新」只会永远报错，比没有这个按钮更糟。

真要做时的最小步骤：`cargo tauri signer generate` 生成密钥对（私钥离线保管，公钥入库）→ 在 `tauri.conf.json` 配 `plugins.updater.pubkey` 与 `endpoints`（例如 GitHub Releases 的 `latest.json`）→ 打包时注入私钥并开启 `createUpdaterArtifacts` → 发布流程产出并上传 `latest.json`。商店渠道（MSIX）的更新始终由 Microsoft Store 负责，与本项无关。

## 许可证

[MIT](LICENSE)