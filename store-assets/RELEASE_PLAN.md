# CorpMail · Microsoft Store 上架方案

> 版本：v1.5（2026-12-07）｜目标版本 0.3.1｜保留名 JonathanHuang.corpmail
> 本文档为执行总纲：阶段、步骤、责任分工、提交物与回退策略。
> v1.5 修订：0.3.0 已于 2026-12-07 在 Microsoft Store 上架；后续修复走 0.3.1 补丁版本，NSIS 与 MSIX 均须从新 HEAD 重构建，禁止复用 0.3.0 产物。
> v1.4 修订：明确生产版本只发布 NSIS（GitHub Release / 内网）与 Microsoft Store（MSIX）两个渠道；macOS 仅用于本地开发与交叉构建 Windows 包，不产出 dmg、不作为分发目标。
> v1.3 修订：商店截图 5 张全部换为当前版本 E2E 实机渲染（原图为 2026-10-29
> 旧 UI，设置页 4 tab / mailbox.toml，与 0.3.0 不符）；listing 隐私描述对齐
> `PRIVACY.zh-CN.md`（远程图片默认关闭、凭据降级）、图标描述改为蓝白信封。
> v1.2 修订：打包改用 WinApp CLI（免装 Windows SDK，只出未签名包）；
> WACK 预检移除（非必要，商店认证自带检测），tag 收尾改为商店提交后。

---

## 一、总体路线

```
[阶段 0] 资产定稿（已完成，见第七节状态清单）
    ↓
[阶段 1] 构建商店包（Windows 机，你执行）
    ↓
[阶段 2] Partner Center 提交（你执行，我提供逐字段清单）
    ↓
[阶段 3] 认证等待（1~7 天，通常 1~3 天）
    ↓
[阶段 4] 发布与双渠道并存管理
```

**渠道策略**：生产版本只发布 NSIS（GitHub Release / 内网）与 Microsoft Store（MSIX）两个渠道，长期并存。
NSIS 面向公司内网/Server 2016 等无商店环境；Store 面向公网用户。
macOS 仅作为本地开发与交叉构建 Windows 包的宿主，不产出 dmg、不进入生产发布交付。
MSIX 使用默认写虚拟化，与 NSIS 渠道数据各自独立（首次启动向导可把数据目录选到同一外部路径共用存档）；单实例互斥不跨渠道，文档已注明"同机勿双渠道同时运行"。不为数据互通声明 `unvirtualizedResources` 受限能力——商店提交需额外审核且微软限定用途。

## 二、阶段 1：构建商店包（Windows 机）

### 前置（一次性）
1. Windows 10/11 机器装 **WinApp CLI**（微软官方 microsoft/winappCli）：
   `winget install Microsoft.winappcli --source winget`
   （打包引擎 makeappx 由 CLI 自动从 NuGet 拉取，无需任何 Windows SDK 组件）
2. 该机已用 `CorpMail_0.3.1_x64-setup.exe` 安装并验证应用（NSIS 渠道，
   记下安装目录，默认 `C:\Program Files\CorpMail`，下文以 `D:\CorpMail` 为例）

> **禁止复用磁盘上的旧 NSIS 产物**：已上架的 `CorpMail_0.3.0_x64-setup.exe`
> 不含 0.3.1 的完整性检查误报修复，直接从它重打 MSIX 会把已修缺陷带进商店包。
> 必须从当前 HEAD 重跑 `scripts/build-windows.sh`，再用新 NSIS 重打 MSIX。

> 本机测试与功能验收均在 NSIS 渠道完成，MSIX 只出未签名商店提交包
> （商店认证后微软代签，上传时的签名一律被替换，无需本地证书）

### 部署链路（已确认：macOS 编译，Windows 打商店包）

```
[macOS]   scripts/build-windows.sh
   └→ 产物 CorpMail_0.3.1_x64-setup.exe（NSIS）→ 拷贝到 Windows 机
[Windows] 运行安装器，安装并测试 CorpMail（默认 C:\Program Files\CorpMail）
[Windows] 装 WinApp CLI（winget install Microsoft.winappcli --source winget）
[Windows] git clone 本仓库最新 main
   └→ powershell -ExecutionPolicy Bypass -File scripts\build-msix.ps1
          （自动探测安装目录与版本，出未签名商店提交包；
           -InstallDir / -WinApp 可覆盖）
   └→ 产物 store-assets\msix\out\CorpMail_0.3.1.0_x64.msix（未签名，微软代签）
```

### 步骤
```powershell
# 1) 从 GitHub 拉取本仓库最新 main（含 store-assets/）
git clone https://github.com/jonathan197608/corpmail && cd corpmail

# 2) 安装并测试 NSIS 包（功能验收在本机 NSIS 渠道完成）
#    验证点：① 首启向导正常 ② 数据目录 = %APPDATA%\com.corpmail.desktop

# 3) 出商店提交包（复制 manifest + 图标 + exe/dll 到同一目录 → winapp package）
powershell -ExecutionPolicy Bypass -File scripts\build-msix.ps1
# 产物：store-assets/msix/out/CorpMail_0.3.1.0_x64.msix（未签名，微软代签）
```

### 提交物
- `CorpMail_0.3.1.0_x64.msix`（上传商店）

### 收尾（商店提交后）
- 打版本基线 tag（商店包提交后）：
   `git tag v0.3.1 && git push origin v0.3.1`
   （遵循 v0.1.0 / v0.2.3 / v0.3.0 惯例；tag 落在提交商店的最终 commit 上）

## 三、阶段 2：Partner Center 逐字段提交（按 store-listing.md）

> 全字段中英文本已备好在 `store-assets/listing/store-listing.md`，
> 此处仅列操作顺序与易错点。

| # | 页面 | 关键动作 | 易错点 |
|---|---|---|---|
| 1 | 定价和可用性 | 市场=全部默认；受众=公共；基价=免费 | 无 |
| 2 | 属性 | 类别=Productivity（子类别 Email 如有）；**隐私策略 URL 填** `https://github.com/jonathan197608/corpmail/blob/main/PRIVACY.zh-CN.md`；网站 `https://github.com/jonathan197608/corpmail`；支持联系方式=邮箱 | 隐私 URL 必须先推 GitHub 生效再提交 |
| 3 | 年龄分级 | 问卷全"否" → 3+ | 无 |
| 4 | 包 | 上传 `.msix`（未签名，商店代签） | 拒收时先查 Publisher 逐字符 |
| 5 | 商店一览 | 按 store-listing.md 粘贴 zh-CN/en-US 两份；5 张截图按清单上传 | 截图 ≥1366×768（我们 1920×1080） |
| 6 | 提交选项 | **认证备注粘贴 store-listing.md §2 英文 note** | 不写备注，审核员可能因"需账号"给"无法验证" |
| 7 | 提交认证 | — | 提交后状态"认证"即进入等待 |

## 四、阶段 3：认证期

- 新应用通常 **1~3 个工作日**（最长 7 天）
- 遭驳回的 TOP 原因与预案：
  - `身份不一致`：Publisher/Name 逐字比对 Partner Center 产品标识页
  - `隐私`：确认 URL 公网可访问
  - `WebView2 缺失启动失败`：商店测试机一般已装；备注已说明 + 兜底引导
- 收到审核意见 48h 内可回复解释或改包重提

## 五、阶段 4：发布

- 生产发布渠道固定为 NSIS（GitHub Release / 内网）与 Microsoft Store（MSIX）；无 macOS/dmg 发布物
- 认证通过默认即发布（也可选手动发布）
- 发布后动作：
  1. README 加商店徽章与链接（`https://apps.microsoft.com/detail/<Store ID>`，Store ID 在 Partner Center 的产品页查看后替换此处，未上架前不写死）
  2. store-assets/msix/README.md 记录 Store ID
  3. 后续版本走同链路：bump 版本 → NSIS → MSIX → 提交（版本号必须递增）

## 六、回退策略

| 场景 | 处置 |
|---|---|
| 商店包有致命缺陷 | Partner Center「停止获取」→ 修后提新版本（版本号+1） |
| 想下架 | 提交里选"停止提供"，已装用户不受影响 |
| MSIX 与 NSIS 数据各自独立 | 默认写虚拟化下两渠道不共享 `%APPDATA%`；需要共用存档时首次启动向导把数据目录选到同一外部路径；若出现双写冲突：停止商店渠道分发，回归 NSIS 单渠道 |

## 七、当前状态清单（Assets readiness）

| 项 | 状态 |
|---|---|
| AppxManifest（Identity/Publisher/语言 zh-CN/默认写虚拟化，无受限能力） | ✅ 定稿 |
| 商店图标 6 规格（44/50/150/310/620 + Wide） | ✅ |
| listing 中英双语 + 认证备注英文 | ✅ |
| 隐私声明（zh-CN 主用 + en-US 备用） | ✅ 仓库根目录公开路径，listing 描述已对齐 |
| 截图 5 张 1920×1080 | ✅ 2026-12-04 用当前 HEAD 的三阶段 E2E 实机渲染重生成（列表行内按钮移除、顶栏跨页全选归位、侧栏收取状态与高亮均为最新版；原 11-26 旧 UI 截图已弃用）；测试账号邮箱、示例姓名、开发机数据目录路径已打码 |
| 商店大图 1920×1080 / 1080×1920 | ✅ 2026-12-04 用打码后的截图拼装，位于 `store-assets/hero/` |
| build-msix.ps1（PowerShell 原生，WinApp CLI 打包） | ✅ |
| 版本 0.3.1 全链统一（Cargo.toml / Cargo.lock / tauri.conf.json / AppxManifest.xml） | ✅ |
| identifier/数据目录 com.corpmail.desktop | ✅ 本版统一（无存量用户，无需迁移） |
| 品牌（productName=CorpMail；窗口标题/托盘菜单中文名「企业邮箱客户端」） | ✅ 本版统一 |
| 公开隐私文档路径（仓库根） | ✅ 已修复（原 docs/ 整体在 .gitignore，链接会 404） |
| GitHub 仓库迁移至 corpmail（原 mailbox 仓库停用为历史归档） | ✅ 已迁移（商店隐私链接等全链指向新仓库） |
