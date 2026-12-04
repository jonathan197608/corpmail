# CorpMail · Microsoft Store 上架资产包

本目录是商店上架的**配置、文案与截图**资产（MSIX 包体由 `scripts/build-msix.ps1`（PowerShell）在 Windows 上构建）。

生产版本只发布两个渠道：NSIS 直装包与 Microsoft Store（MSIX）。macOS 仅用于本地开发与交叉构建 Windows 包，不产出 dmg、不作为分发目标。

## 目录结构

```
store-assets/
├── msix/
│   ├── AppxManifest.xml     # 商店包清单（Identity.Name=JonathanHuang.corpmail + Publisher CN 均已定稿）
│   ├── assets/              # 全套商店图标（蓝底白色信封，脚本 gen-icons.py 生成）
│   └── （out/ 构建产物，不入库）
├── listing/
│   └── store-listing.md     # Partner Center 逐字段对照表（中英双语）
│   （隐私声明正式版见仓库根 PRIVACY.zh-CN.md / PRIVACY.en-US.md，副本已去除）
├── hero/                    # 1920×1080 / 1080×1920 商店横幅大图 ×2（用打码截图拼装）
└── screenshots/             # 1920×1080 商店截图 ×5（真实页面渲染，已打码）
```

## 上架身份（已定稿）

- **Publisher**：`CN=3DAC9C91-AE75-4F8D-A413-16DBAF29757A`（已写入 manifest）
- **隐私政策 URL**：`https://github.com/jonathan197608/corpmail/blob/main/PRIVACY.zh-CN.md`
 （隐私文档已随仓库根目录公开）
- 本仓库为公开发布镜像：内部设计稿与内网样例不随仓库分发（`.gitignore` 拦截 `docs-private/` 与 `design/`）。构建与上架所需步骤均已在公开文档（README、本文件、`scripts/`）里自包含说明。

## 渠道共存说明（重要，写进提交备注已备）

- **NSIS 渠道**（官网/GitHub 直发）与 **Store 渠道**（MSIX）可同时装在一台机器上——
  两者身份标识不同，互不覆盖。
- MSIX 使用默认写虚拟化：对 `%APPDATA%` 的写入进包私有目录，
  与 NSIS 渠道的 `%APPDATA%\com.corpmail.desktop` **各自独立**——
  - 从 NSIS 切 Store：默认不会继承邮件/配置/密码；首次启动向导把数据目录选到
    与 NSIS 相同的外部路径即可共用存档（配置/凭据 still 按各渠道独立存放）
  - MSIX 卸载会清掉包私有目录里的数据；需要保留的邮件请放在外部数据目录
  - 单实例互斥体（tauri-plugin-single-instance）**不跨渠道生效**，
    请勿双渠道同时开应用；日常使用建议二选一。
- 不使用 `desktop6:*WriteVirtualization=disabled`：它必须配套 `unvirtualizedResources`
  受限能力，商店提交需额外审核，微软限定用途（部分桌面游戏/外部位置打包），
  不为数据互通承担上架被拒风险。
- Server 2016 无商店，公司内网验收环境固定走 NSIS 渠道，不受影响。

## 截图清单（提交到 Partner Center「截图」区）

| 文件 | 场景 |
|---|---|
| `01-main-inbox.png` | 收件箱（3 封种子：未读点、附件标记、侧栏计数） |
| `02-detail-attachments.png` | 邮件详情 + 附件区（置顶/转发/回复/删除顶栏） |
| `03-compose.png` | 撰写页（收件人/抄送/主题/正文/附件 + 模板下拉 + 定时发送） |
| `04-search.png` | 中文关键词检索，命中词高亮 |
| `05-storage.png` | 设置·存储管理（六 tab：发信/收信/收件同步/存储管理/模板/关于） |

截图取自当前版本的三阶段 E2E 实机渲染（`e2e/run.sh` 产物），从 2880×1802 的
HiDPI 截图缩放到 1920×1080，与发行代码同源。仓库内版本已遮挡测试账号邮箱、
示例姓名与开发机数据目录路径；直接上传即可。E2E 重跑后按下列命令再生成时，
**必须重新对同样位置打码**，否则会把测试账号与本机路径带进商店：

```bash
SRC=e2e/artifacts/<运行ID>
magick "$SRC/002-列表-取消未读过滤.png"       -resize 1920x -gravity north -crop 1920x1080+0+0 +repage store-assets/screenshots/01-main-inbox.png
magick "$SRC/001-读信-正文与附件.png"         -resize 1920x -gravity north -crop 1920x1080+0+0 +repage store-assets/screenshots/02-detail-attachments.png
magick "$SRC/002-撰写-初始态含模板下拉.png"   -resize 1920x -gravity north -crop 1920x1080+0+0 +repage store-assets/screenshots/03-compose.png
magick "$SRC/003-检索-中文关键词命中.png"     -resize 1920x -gravity north -crop 1920x1080+0+0 +repage store-assets/screenshots/04-search.png
magick "$SRC/004-设置-存储管理.png"           -resize 1920x -gravity north -crop 1920x1080+0+0 +repage store-assets/screenshots/05-storage.png
```

## 构建流程（Windows 机上）

```powershell
# 1) [macOS] scripts/build-windows.sh 出 NSIS → 拷到 Windows 机安装并测试
#    （功能验收在 NSIS 渠道完成；MSIX 只出商店提交包，无需本地测试证书）

# 2) [Windows] 装 WinApp CLI（一次性）：winget install Microsoft.winappcli --source winget

# 3) [每次] 打包（自动复制 manifest + 图标 + exe/dll 并调 winapp package）：
powershell -ExecutionPolicy Bypass -File scripts\build-msix.ps1
#    产物：store-assets\msix\out\CorpMail_0.3.0.0_x64.msix（未签名，微软代签）
#    （可 -InstallDir 覆盖安装目录；-WinApp 指定 winapp.exe 路径）

# 4) Partner Center 提交（商店认证后微软代签）
```

## 版本规则

- MSIX `Version` 四段制、末段恒 `0`（商店强制）；构建脚本从 `Cargo.toml` 注入
- 每次商店提交版本号必须高于历史提交
