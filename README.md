<div align="center">

# TagLauncher

用「标签 + 文件柜 + 收藏 + 搜索」管理并启动本地文件、文件夹、程序、脚本、图片、音视频和文档。默认只做索引与启动，不移动、不复制你的文件。

[![Release](https://img.shields.io/github/v/release/KatouRyuuji/TagLauncher?style=flat-square)](https://github.com/KatouRyuuji/TagLauncher/releases)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11%20%C2%B7%20x64%20%2F%20ARM64-0078D4?style=flat-square)](https://github.com/KatouRyuuji/TagLauncher/releases)
[![License](https://img.shields.io/github/license/KatouRyuuji/TagLauncher?style=flat-square)](./LICENSE)
[![CI](https://img.shields.io/github/actions/workflow/status/KatouRyuuji/TagLauncher/ci.yml?branch=main&style=flat-square)](https://github.com/KatouRyuuji/TagLauncher/actions/workflows/ci.yml)

[![GitHub Stars](https://img.shields.io/github/stars/KatouRyuuji/TagLauncher?style=social)](https://github.com/KatouRyuuji/TagLauncher/stargazers) · [Star 趋势](https://star-history.com/#KatouRyuuji/TagLauncher&Date)

</div>

---

## 界面一览

<!-- 以下均为真实截图（2880×1800，建议展示宽度 1280×800）；如需替换，保持同名文件即可 -->

<p align="center">
  <img alt="主界面 · 网格视图（霜靛亮色）" src="./assets/screenshot-main-light.png" width="880" />
</p>

<p align="center">
  <img alt="标签关系图谱（霜靛亮色）" src="./assets/screenshot-tag-graph.png" width="420" />&nbsp;&nbsp;
  <img alt="命令面板(Ctrl+K)（霜靛亮色）" src="./assets/screenshot-command-palette.png" width="420" />
</p>

<p align="center"><sub>主界面 · 标签关系图谱 · 命令面板（均为霜靛亮色）</sub></p>

## 核心能力

| | | |
|:---:|:---|:---|
| 🏷️ | **标签与文件柜** | 图状标签（DAG，选中父标签并入后代）；柜中柜；文件柜可关联磁盘文件夹并自动同步。 |
| 📂 | **全部总览** | 监视、关联柜和递归导入的夹内文件默认不铺满「全部」。开关「显示目录内文件」只出现在默认「全部」总览；搜索、标签和文件柜里仍能看到这些对象。 |
| 👀 | **文件夹监视** | 打开「监视此文件夹」，目录内增减会自动入库。打开监视或把文件夹关联到文件柜时，该根之下已有散文件也会藏出全部总览（根对象本身保持可见，根外对象不改）。 |
| ⚡ | **快速搜索与钉住** | 可绑定全局快捷键唤出快速搜索窗；可以把某个标签或文件柜钉成浮动窗或屏幕边缘抽屉。 |
| 🖱️ | **资源管理器收纳** | 可选在右键菜单加入「用 TagLauncher 收纳…」（Win11 在「显示更多选项」里），以及实验性的 Win11 一级菜单（通常需管理员授权）。没有 MCP 服务；命令行用随附的 `tl`。 |
| 🧭 | **文件身份追踪** | 以 NTFS 文件 ID 为身份，改名、同盘移动自动追踪；跨盘移动按内容签名提供候选，须你确认后才找回；支持 NAS / 网络盘。 |
| 🧩 | **Mod 与主题** | CSS / CSS+JS / Theme 三类 Mod，带权限管控；4 个配色家族（霜靛 / 藤色 / 樱花 / 素墨）× 亮/暗模式。 |
| 🤖 | **AI 自动打标** | 兼容 Anthropic 协议（需自行填写地址与密钥），一键或自动打标；密钥只存本机，导出自动剔除。 |
| 🔒 | **数据在本地** | SQLite 本地存储；WebDAV 云备份脱敏（远端保留最近 10 份）；可自定义数据目录，支持备份 / 导出 / 导入。 |

交互还包括大列表虚拟化、命令面板、空格预览图片/音频/视频、框选，以及启动时检查 GitHub Releases 的更新提示（x64 / ARM64）。更细的说明见 [使用手册](./USER_GUIDE.md)。

## 快速开始

### 我是用户

当前正式版本是 [2.0.0-beta](https://github.com/KatouRyuuji/TagLauncher/releases/tag/2.0.0-beta)（GitHub 上为正式 Release，不是 Pre-release）。请从 [Releases](https://github.com/KatouRyuuji/TagLauncher/releases) 按设备架构手动下载：

- **安装包**（NSIS）：`TagLauncher_2.0.0-beta_x64-setup.exe` / `…_arm64-setup.exe`
- **便携版**（zip，解压即用）：`TagLauncher_2.0.0-beta_x64-portable.zip` / `…_arm64-portable.zip`

安装包可选用中文或 English，可选桌面快捷方式。便携版请保留完整目录（含 `tag-launcher.exe`、`tl.exe` 和 `win11-menu/`），不要只拷走单个 exe。数据默认在 `%LOCALAPPDATA%\TagLauncher\Save\`，与解压位置无关。

> 已发布的 2.0.0-beta 安装包是 2026-11-19 的构建。「打开监视或关联柜时，把该根下已有散文件也藏出全部总览」是之后合入 main 的行为，该安装包里还没有；从本仓库后续构建安装后才会生效。

启动后拖入文件或文件夹，即可贴标签、归档并打开。

### 我是开发者

新设备双击仓库根目录的 `setup.bat`，自动检测并安装 Node.js、Rust、VS C++ Build Tools、WebView2 并完成 `npm install`；随后：

```bash
npm run tauri dev      # 桌面开发模式
npm run test:all       # 全量测试（tsc + 前端 + vitest + Rust）
npm run tauri build    # 打包 Release（NSIS 安装包）
npm run pack:portable  # 打便携版 zip（build.bat 会在构建后自动完成）
```

环境要求：Windows 10 / 11（x64 或 ARM64）· Node.js 20+ · Rust stable · Visual Studio C++ Build Tools · WebView2 Runtime。

## 功能总览

<details>
<summary><b>对象与身份</b></summary>

- 添加文件、文件夹、脚本、程序、图片、音频、视频与文档，支持批量导入、启动对象、打开所在文件夹。
- 视频对象自动识别类型并显示系统首帧缩略图，快速预览可直接播放；快捷方式（.lnk）图标取自目标、不带箭头角标。
- 以「卷序列号 + 文件 ID」识别对象：重命名 / 同盘移动自动追踪；跨盘移动以内容签名提供候选，确认后重定位；删除 / 离线标记失效但保留归类。
- 支持 UNC 路径与映射网络盘；NTFS 文件 ID 不可用时自动回退按路径管理；符号链接按目标语义处理。
- 文件柜归类（一对象可入多柜，支持柜中柜）、收藏夹置顶、最近使用集合；缩略图可手动设置 / 更换 / 清除。

</details>

<details>
<summary><b>标签系统（图状层级）</b></summary>

- 标签 CRUD、多标签交集筛选（正选 AND）+ 右键反选排除、拖拽打标、对象内标签重排与移除。
- 标签可多父继承构成 DAG，选中父标签自动并入其所有后代对象。
- 独立关系编辑器与图谱视图，层级展示父子关系。

</details>

<details>
<summary><b>监视、关联柜与全部总览</b></summary>

- 对「文件夹本身」打开监视后，该目录里新出现、改名、移出的文件会自动同步到库中（单根上限 50000 项）；设置里有总闸。
- 文件柜可关联一个磁盘文件夹，内容随磁盘自动同步，并可按子目录浏览。
- 递归导入、监视和关联柜得到的夹内文件默认不出现在「全部」总览，可双击文件夹逐级浏览；搜索、标签和文件柜视图里仍然可见。
- 「显示目录内文件」只出现在没有搜索、没有标签筛选、也不在柜 / 收藏 / 最近 / 库内浏览里的默认「全部」总览。
- 打开监视或把文件夹关联到文件柜时，还会按同一口径把该根之下已经在库里的散文件藏出全部总览（根对象本身不变，根外对象不变）。普通再次导入同一文件不会改掉已有可见性。

</details>

<details>
<summary><b>搜索与交互</b></summary>

- 搜索覆盖名称、路径、标签、备注、拼音、拼音首字母、英文轻度容错、英文缩写与同义词，支持表达式语法，150ms 防抖，关键词高亮。
- 网格 / 列表双视图均虚拟化渲染；排序（智能 / 名称 / 最近 / 添加时间 / 文件创建时间 / 文件修改时间 / 类型）并记忆偏好。
- 命令面板（Ctrl+K）、空格快速预览、鼠标框选（Alt+框选减选）、批量操作工具条、右键菜单完整键盘可达。
- 键盘优先：`/` 聚焦搜索，方向键选择，Enter 启动，Ctrl+C 复制路径，Ctrl+D 收藏，`?` 查看快捷键；中文输入法组字不误触。

</details>

<details>
<summary><b>桌面驻留与资源管理器</b></summary>

- 可绑定全局快捷键显示 / 隐藏主窗口，或唤出快速搜索窗（与主窗口同一套搜索规则）。
- 钉住视图：把一个标签或文件柜显示为浮动窗或屏幕边缘抽屉；与快速搜索共用小窗。
- 资源管理器：可选加入经典右键「用 TagLauncher 收纳…」和「发送到」（Win11 在「显示更多选项」里）；Win11 一级菜单为实验功能，开启时通常要管理员授权。两者均可关闭并完整移除。

</details>

<details>
<summary><b>Mod 与主题</b></summary>

- 三类 Mod：CSS、CSS+JS、Theme；提供权限管控、生命周期、工具栏按钮、侧栏 / 浮动面板、卡片与列表行插槽、Mod 数据存储、文件读写。
- 受约束的网络请求原语（`net.fetch`，经 Rust 后端代理）与只读标签关系接口。
- 主题系统：4 个内置配色家族（霜靛 / 藤色 / 樱花 / 素墨）；亮 / 暗为独立开关（可跟随系统）。另支持自定义 JSON 主题与 Mod 主题。
- 字体方案：UI 与阅读文字使用 Noto Sans SC，等宽信息使用 Cascadia Code，均为本地打包字体。

</details>

<details>
<summary><b>AI 自动打标</b></summary>

- 填写兼容 Anthropic 协议的 API 地址、密钥与模型（均需自行填写，无内置默认），即可一键为全部（或仅未打标）对象智能打标。
- 可开启「新对象自动打标」；支持限制标签数量、是否允许创建新标签、自定义打标偏好。
- 密钥仅存本机、不下发前端；导出 / 云备份自动剔除。

</details>

<details>
<summary><b>命令行（tl）</b></summary>

- 安装包 / 便携版附带 `tl.exe`：搜索 / 启动 / 添加 / 移除 / 标签 / 收藏 / 文件柜 / 统计，全命令支持 `--json` 输出。
- `tl tui` 终端交互界面（输入即搜索，Enter 启动，Ctrl+D 收藏）。
- 与 GUI 共享同一 SQLite 库；设置页可复制 `tl.exe` 路径。仓库提供 `skills/tag-launcher/SKILL.md` 供 AI 助手通过 `tl` 使用本应用。本应用不提供 MCP 服务。

</details>

<details>
<summary><b>数据与同步</b></summary>

- 数据全部本地存储（SQLite WAL + FTS5）；自定义数据目录（exe 旁 `datapath.json` 重定向）。
- 一键备份 / 导出 / 导入：SQLite 在线备份 API 生成页级一致快照，导入前自动备份可回退。
- WebDAV 云同步：群晖 / 威联通 / Nextcloud / 坚果云等；云端副本脱敏，远端保留最近 10 份。这是单机备份 / 迁移，不是多机实时同步。

</details>

<details>
<summary><b>更新与平台</b></summary>

- 启动自动检查 GitHub Releases（24h 节流、同版本只提醒一次）；设置页可手动检查，按当前架构直达安装包下载。`/releases/latest` 不含草稿和 Pre-release；当前 2.0.0-beta 是正式 Release，会被该检查看到。
- 安装包为 NSIS，另有便携版 zip（请保留完整目录）；支持 Windows 10 / 11，x64 与 ARM64。
- 流水线：push / PR 触发 CI 与 E2E；推送版本 tag 自动构建双架构安装包 + 便携 zip 并生成草稿 Release。

</details>

## 已知限制

- 安装包未附数字签名，Windows 可能提示未知发布者。
- 删除本地文件只走回收站；无法确认可安全回收时会拒绝删除，不降级为永久删除。从回收站还原未做专门验证。
- 真机毛玻璃视觉、旧 WebView2 运行时的拖动兼容路径未完成同等验证，不作已验证承诺。
- Win11 一级右键菜单受系统权限限制，标准用户账户通常无法注册。
- ARM64 提供官方交叉构建，不代表已完成 ARM64 真机运行验证。

## 文档导航

| 文档 | 说明 |
|:---|:---|
| [使用手册](./USER_GUIDE.md) | 面向用户的完整功能说明 |
| [开发手册](./PROJECT_MANUAL.md) | 架构、模块与开发要点 |
| [Mod 开发指南](./MOD_GUIDE.md) | Mod 清单、权限与 JS API 完整参考 |
| [主题开发指南](./THEME_GUIDE.md) | 主题 JSON 字段与变量契约 |
| [维护手册](./MAINTENANCE.md) | 测试、发版与维护流程 |
| [版本对比](./版本对比.md) | 2.0.0-beta 变化与历史版本对照 |

## Star History

<a href="https://www.star-history.com/?repos=KatouRyuuji%2FTagLauncher&type=date&legend=top-left">
 <picture>
   <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/chart?repos=KatouRyuuji/TagLauncher&type=date&theme=dark&legend=top-left&sealed_token=Geo4894px16_OyWAwwft6H4BqOZfv_6qXGe-ITYWhWluDq0MSTL3Pe5mAwfzv-NsjZ0tAdui-P6mk4Z6hJIXA89R8OFNtBCB3vnVlRZg7tfpFR-dVtv39ZerRb2Ddi2ASHsKUTkfhqs-8wWcBVxwLA8Ws0WqFgLG6-pCERumuhfT4lS0z9uvCgWt0p55" />
   <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/chart?repos=KatouRyuuji/TagLauncher&type=date&legend=top-left&sealed_token=Geo4894px16_OyWAwwft6H4BqOZfv_6qXGe-ITYWhWluDq0MSTL3Pe5mAwfzv-NsjZ0tAdui-P6mk4Z6hJIXA89R8OFNtBCB3vnVlRZg7tfpFR-dVtv39ZerRb2Ddi2ASHsKUTkfhqs-8wWcBVxwLA8Ws0WqFgLG6-pCERumuhfT4lS0z9uvCgWt0p55" />
   <img alt="Star History Chart" src="https://api.star-history.com/chart?repos=KatouRyuuji/TagLauncher&type=date&legend=top-left&sealed_token=Geo4894px16_OyWAwwft6H4BqOZfv_6qXGe-ITYWhWluDq0MSTL3Pe5mAwfzv-NsjZ0tAdui-P6mk4Z6hJIXA89R8OFNtBCB3vnVlRZg7tfpFR-dVtv39ZerRb2Ddi2ASHsKUTkfhqs-8wWcBVxwLA8Ws0WqFgLG6-pCERumuhfT4lS0z9uvCgWt0p55" />
 </picture>
</a>

---

<div align="center">

**[MIT License](./LICENSE)** · Copyright (c) 2026 RyuuJi Soft

致谢：Tauri、React、Vite 及所有开源依赖的作者与社区

如果 TagLauncher 帮到了你，欢迎点亮一颗 Star

</div>
