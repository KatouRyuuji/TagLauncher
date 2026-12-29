# TagLauncher 项目手册

> 适用版本：v2.0.5-beta · 面向开发者 · 最终用户请见 [USER_GUIDE.md](./USER_GUIDE.md)

## 一、项目简介

TagLauncher 是一个基于 Tauri 2.x 的跨平台桌面应用（原生支持 Windows 10/11 与 macOS 11+），用于通过「标签」管理和快速启动本地文件夹、应用程序（含 macOS `.app` 包）、脚本（`.bat`/`.ps1`/`.sh`/`.zsh`/`.command`）、图片、音视频、办公文档等对象（folder/image/audio/video/text/document/exe/bat/ps1）。

核心理念：用标签代替传统的树形目录分类，支持一个项目挂多个标签，通过组合筛选快速定位。

### 现有能力概览

- 对象类型：`folder` / `image` / `audio` / `video` / `text` / `document` / `exe` / `bat` / `ps1`；纯文本与配置类扩展名（txt、md、json、yaml、ini、log、csv、xml、info 等 17 种）归入 `text`；PDF / Office / OpenDocument / EPUB 等办公与版式文档归入 `document`（v024 把已入库的此类 `exe` 迁为 `document`）；其他未知文件按可启动对象归入 `exe`（展示为「程序」）。
- 对象身份：Windows 以「NTFS 卷序列号 + 文件ID」、macOS 以「`st_dev` + `st_ino`（配合 Darwin `fsgetpath` 内核 O(1) 路径反查）」为唯一标识，跨重命名/同卷移动稳定，并内置 OneDrive 重解析点与 iCloud `SF_DATALESS` / `.icloud` 防拉取守卫；跨盘/跨卷移动时，以内容签名（文件大小 + 首/尾 16KB 的 FNV-1a 哈希）提供候选，用户确认后才更新关联，详见 `file_identity.rs`。
- 标签系统（图状层级，DAG）：标签是集合、可多父继承构成有向无环图；选中父标签筛选时并入其所有后代标签的对象。四类筛选（标签/文件柜/收藏夹/最近使用）互斥；标签多选取交集（正选 AND），顶部筛选条支持右键反选（灰色删除线态，排除含该标签的对象，正反选互斥，反选同样展开后代闭包）；提供关系编辑器与独立图谱视图。
- 工作台查询：范围过滤、标签组位图匹配、目录层级可见性、类型/失效筛选与 11 种排序（含智能排序冻结快照）统一在 Rust `src-tauri/src/view/` + `services/search_index.rs` 完成，前端通过 `view_query` 获取有序 ID 并由 `ItemStore`（`src/lib/itemView.ts`）按 50 条/页分页拉取；`src/lib/itemQuery.ts` 保留键盘几何步进、O(1) 选中集合运算、路径复制格式与同构排序工具。视图偏好写入 localStorage 键 `taglauncher.workspace_prefs`。
- 键盘优先：`/` 聚焦搜索，Ctrl+K 命令面板，空格预览（方向键/Home/End 切换），Enter 启动；网格方向键按列跳转；Ctrl+C 复制选中路径、Ctrl+D 收藏。
- 批量操作：主视图框选复选对象后，可批量加入/移除标签、加入文件柜、移出当前文件柜、批量收藏/取消收藏（与 Ctrl+D 同逻辑：有未收藏项则全部收藏）、批量重命名、复制路径、批量删除。框选默认正选（命中集替换选中集），Alt+框选为减选（虚线灰框，从既有选中集扣除命中项，结算纯函数 `applyMarqueeSelection`）。
- 失效对象可感知恢复：库内存在失效对象（文件丢失/跨盘移动）时，底部状态栏显示警示徽标，点击即手动触发按内容签名的跨盘找回扫描（含扫描中状态与「未找到」反馈）；自动扫描仍在刷新链路后台执行；弱签名结果只提供候选，不自动回写关联。
- 加载与通知体验：首屏按当前视图渲染与真实布局同构的骨架屏（`WorkspaceSkeleton`，reduced-motion 下静止）；Toast 悬停暂停自动关闭、错误/警告驻留更久（7s/5s）。
- 视图虚拟化：网格与列表视图均经 `@tanstack/react-virtual` 虚拟化（measureElement 动态测高），仅渲染可见项，大库滚动流畅、内存可控。
- 缩略图与系统图标：支持手动设置/更换/清除；Windows 经 4 路常驻 STA COM 池（`IShellItemImageFactory` + GDI+）提取 `.lnk` 无箭头目标图标与视频首帧；macOS 经 `plutil` + `sips` 解析 `.app` 包内 `.icns` 高清图标、经 QuickLook `qlmanage -t` 提取视频/文档缩略图，音频内嵌封面由跨平台 `lofty` 提取，统一缓存在 `Save/item-icons/`（内存 `IconCacheIndex` 8,192 上限 LRU）。
- 音视频：音频提供 `get_audio_preview`（时长/采样率/封面等元数据）；视频对象在快速预览中走独立播放器皮（首帧 poster 取系统缩略图；解码失败仍保留播放器外观）。
- AI 集成（CLI/TUI/AISkill）：随安装包附带 `tl` 命令行（externalBin sidecar），覆盖搜索/启动/添加/移除/标签/收藏/文件柜/统计全功能，全命令支持 `--json` 机器可读输出；`tl tui` 提供终端交互界面；`skills/tag-launcher/SKILL.md` 为 AI 使用本应用的行为准则。详见 §十七。
- 主题系统：内置主题 + 自定义 JSON 主题 + Mod 主题，支持变量/分层 token/组件 token/资源/字体/变体/自定义 CSS，以及导入、导出、刷新；启动时等待主题就绪再显示主窗口，避免闪烁。
- 自定义窗口栏：`decorations: false` 隐藏 Windows 原生标题栏，`TitleBar.tsx` 自绘窗口栏（`data-tauri-drag-region` 拖拽 + 双击最大化 + 最小化/最大化/关闭按钮），配色全部取主题 token 随主题联动；窗口权限见 `src-tauri/capabilities/default.json`。
- 顶层错误边界：`AppErrorBoundary.tsx` 捕获渲染期崩溃，替代白屏为可操作错误页（复制错误详情/重新加载）；崩溃早于主题就绪时强制移除 FOUC 门控并显示窗口，避免进程挂死不可见。列表加载失败时工作台呈现可重试错误面板而非"暂无项目"假象。
- Mod 扩展系统：支持 `css` / `css+js` / `theme` 三类 Mod，提供权限声明（能力/意图标注 + API 误用防呆，**非安全沙箱**——Mod 属可信扩展，JS 以完全权限运行于主 realm，启用前须确认来源可信）、生命周期回调、工具栏按钮、侧栏/浮动面板、卡片与列表行对等插槽、Mod 数据存储、文件读写、受约束的网络请求原语（`net.fetch` 经 Rust 后端代理）、只读标签关系等接口（API 版本 3.2.0）。
- AI 自动打标：兼容 Anthropic Messages API（官方或第三方兼容地址），在设置中填写 base URL / API key / 模型后，可为全部或未打标对象批量打标，支持「新对象自动打标」「允许创建新标签」「每对象最多标签数」等选项；请求体显式禁用思考（`thinking:{type:"disabled"}`，结构化输出任务不需要思考），「200 但无文本」瞬态响应有限重试；后端仅提供无状态「建议标签」原语，批量遍历/并发/进度/取消由前端编排。
- 数据管理：默认数据目录为系统用户数据目录（Windows：`%LOCALAPPDATA%\TagLauncher\Save\`；macOS：`~/Library/Application Support/TagLauncher/Save/`，并在 `.app/Contents/MacOS` 只读签名包内自动将配置/插件可写根重定向至 `Application Support`）；数据目录可自定义（`datapath.json` 记录重定向，仅重定向 `Save/`）；旧版本（exe 同级 `Save/`）数据首次启动自动复制到用户目录、原位置留底；支持一键备份、导出、导入，统一走 SQLite Online Backup API（页级一致快照），导入前自动安全备份、可回退；启动时每 24h 自动本机备份（保留 7 份，导入/恢复前安全备份各保留 5 份，一键备份不清理），实库损坏时按时间倒序校验健康度并跳过坏备份自愈；切换目录或导入后自动重启生效。
- 云同步（WebDAV）：备份/恢复到任意 WebDAV 服务（NAS/Nextcloud/坚果云），云端副本剔除敏感配置（`ai.*`/`sync.*`），恢复保留本机凭据；远端保留最近 10 份；可选启动时自动备份（24h 节流）。详见 §十一。
- 在线更新（GitHub Releases）：`update_check` 拉取 latest release，语义版本比较 + 按架构匹配安装包资产；设置页手动检查 + 启动后台自动检查（24h 节流、同版本只提示一次）。详见 §十一。
- NAS/UNC/软链接场景：对象身份重定位支持 UNC 共享根与扩展前缀路径形态（`\\server\share\`、`\\?\C:\`、`\\?\UNC\`）作为卷句柄候选；网络文件系统无文件 ID 时优雅回退按路径管理。

---

## 二、技术架构

```
┌─────────────────────────────────────────────┐
│                  用户界面                      │
│         React 19 + TypeScript + Tailwind CSS  │
│                                               │
│  ┌──────────┐ ┌──────────┐ ┌──────────────┐  │
│  │ Sidebar  │ │SearchBar │ │ ItemGrid/List│  │
│  │ (标签/   │ │ (搜索/   │ │ (项目卡片/  │  │
│  │  文件柜) │ │  模式)   │ │  列表行)    │  │
│  └────┬─────┘ └────┬─────┘ └──────┬───────┘  │
│       │            │               │          │
│  ┌────┴────────────┴───────────────┴───────┐  │
│  │           Zustand Store (appStore)      │  │
│  │  items / tags / cabinets / searchQuery  │  │
│  └────────────────┬────────────────────────┘  │
│                   │                           │
│  ┌────────────────┴────────────────────────┐  │
│  │         Custom Hooks 层                  │  │
│  │  useItems / useTags / useCabinets       │  │
│  │  useSearch                              │  │
│  └────────────────┬────────────────────────┘  │
│                   │                           │
│  ┌────────────────┴────────────────────────┐  │
│  │         lib 工具层                       │  │
│  │  db.ts (Tauri invoke 封装)              │  │
│  │  tagFilter.ts (标签筛选)                │  │
│  │  nameMatch.ts (列表名称匹配/拼音)       │  │
│  └────────────────┬────────────────────────┘  │
│                   │ invoke()                  │
├───────────────────┼───────────────────────────┤
│                   │ IPC 边界                  │
├───────────────────┼───────────────────────────┤
│                   ▼                           │
│  ┌─────────────────────────────────────────┐  │
│  │          Rust 后端 (Tauri)              │  │
│  │                                         │  │
│  │  commands/  ← 157 个 Tauri 命令（含桌面/快速窗/钉住/收纳/监视）         │  │
│  │             (按 item/cabinet/tag/mod/   │  │
│  │              net/ai/data/sync/update/   │  │
│  │              settings/synonym/launch/   │  │
│  │              recolor/watch/search/      │  │
│  │              object_preview 分模块)     │  │
│  │  db/        ← SQLite 连接/schema/迁移   │  │
│  │  services/  ← 业务服务层                │  │
│  │  extensions/← Mod 与主题加载            │  │
│  │  models/    ← Rust 数据模型             │  │
│  │  lib.rs     ← 应用启动/插件/命令注册    │  │
│  │  main.rs    ← 入口                      │  │
│  │                                         │  │
│  │  ┌───────────────────────────────────┐  │  │
│  │  │  SQLite (数据目录/taglauncher.db) │  │  │
│  │  │  items / tags / item_tags         │  │  │
│  │  │  cabinets / cabinet_items         │  │  │
│  │  │  items_fts (FTS5 全文搜索)        │  │  │
│  │  └───────────────────────────────────┘  │  │
│  └─────────────────────────────────────────┘  │
└─────────────────────────────────────────────┘
```

---

## 三、目录结构

```
tag-launcher/
├── src/                          # 前端源码
│   ├── main.tsx                  # React 入口，挂载 <App />
│   ├── App.tsx                   # 应用主容器，协调所有子组件
│   ├── index.css                 # 全局样式 (Tailwind)
│   ├── types/
│   │   └── index.ts              # TypeScript 类型定义
│   ├── stores/
│   │   └── appStore.ts           # Zustand 全局状态
│   ├── hooks/
│   │   ├── useItems.ts           # 主窗视图（后端 view_query 取有序 ID + ItemStore 分页缓存）与对象写操作
│   │   ├── useLoadedItems.ts     # 按 ID 从页缓存/后端取齐对象（选中集、编辑目标、预览）
│   │   ├── useTags.ts            # 标签 CRUD
│   │   ├── useCabinets.ts        # 文件柜 CRUD + 关联文件夹（随监视事件刷新状态）
│   │   ├── useSearch.ts          # 搜索防抖（清空立即生效）
│   │   └── useWorkspaceHotkeys.ts # 键盘优先（IME/弹层让路）
│   ├── lib/
│   │   ├── db.ts                 # Tauri invoke 封装层
│   │   ├── tagFilter.ts          # 标签筛选（DAG 后代并入、AND 逻辑）；对象搜索在 Rust（src-tauri/src/search）
│   │   ├── nameMatch.ts          # 侧栏/标签列表的名称与拼音匹配（不用于对象搜索）
│   │   ├── itemQuery.ts          # 排序 / 类型筛选 / 键盘选择 / 点选
│   │   ├── batchRename.ts        # 批量重命名规则纯函数（查找替换 / 模板）
│   │   ├── cabinetBrowse.ts      # 关联柜按目录浏览（当前层过滤、上一级、面包屑）
│   │   ├── untrack.ts            # 移除时判断哪些对象将不再追踪及连带移出项
│   │   ├── workspaceChrome.ts    # 工作台遮罩、选中锚点、网格列数
│   ├── components/
│   │   ├── TitleBar.tsx          # 自绘窗口栏（decorations: false，拖拽/最小化/最大化/关闭）
│   │   ├── AppErrorBoundary.tsx  # 顶层错误边界（崩溃时强制显示窗口 + 可复制错误详情）
│   │   ├── Sidebar.tsx           # 左侧导航（标签/文件柜/最近使用）
│   │   ├── SearchBar.tsx         # 搜索框 + 控制/筛选合并行（搜索范围/排序/视图/类型筛选/导入）
│   │   ├── WorkspaceScopeHeader.tsx # 主区范围标题（全部 / 收藏 / 柜 / 已筛）；关联柜附面包屑、状态提示、已忽略、清理失效、平铺开关
│   │   ├── TagFilterBar.tsx      # 主视图顶部标签筛选条（默认展开；芯片间写「且 / 且非」）
│   │   ├── ThemeFamilyGallery.tsx # 设置里官方四族主选择器
│   │   ├── SearchHighlightText.tsx # 搜索关键词高亮渲染
│   │   ├── CommandPalette.tsx    # Ctrl+K 命令面板（同名对象以路径第二行区分）
│   │   ├── QuickPreview.tsx      # 空格快速预览壳
│   │   ├── preview/              # 预览四主体（图 / 声 / 影 / 夹）
│   │   ├── StatusBar.tsx         # 底部状态栏
│   │   ├── ShortcutsHelp.tsx     # 快捷键一览
│   │   ├── ItemGrid.tsx          # 网格视图容器
│   │   ├── ItemListView.tsx      # 列表视图容器
│   │   ├── ItemCard.tsx          # 项目卡片 + 右键菜单 + 拖拽标签
│   │   ├── ItemRow.tsx           # 列表行（与卡片对等的 Mod 插槽）
│   │   ├── ItemTagsEditor.tsx    # 项目标签批量编辑弹窗
│   │   ├── ItemVisualIcon.tsx    # 对象缩略图/类型图标渲染
│   │   ├── ItemDragHandle.tsx    # 对象拖拽手柄
│   │   ├── FavoriteStar.tsx      # 收藏星标
│   │   ├── SelectionCanvas.tsx   # 框选画布（几何坐标全量命中）
│   │   ├── BatchSelectionToolbar.tsx # 批量操作工具条（打标/入柜/收藏/重命名/复制路径/移除）
│   │   ├── BatchRenameDialog.tsx    # 批量重命名（规则预览、dry_run、结果摘要与撤销）
│   │   ├── RenameDialog.tsx         # 单个对象重命名弹窗
│   │   ├── WorkspaceSkeleton.tsx # 首屏骨架屏（与真实布局同构）
│   │   ├── WorkspaceEmptyState.tsx # 空态引导（空库/搜索无结果/筛选无结果三态）
│   │   ├── InternalDragOverlays.tsx # 内部拖拽悬停落点提示层
│   │   ├── ContextMenu.tsx       # 右键菜单（Portal 渲染，键盘可导航）
│   │   ├── SelectMenu.tsx        # 主题化下拉选择器（替代原生 select，排序/主题/变体共用）
│   │   ├── DraggableTagList.tsx  # 对象内标签重排列表
│   │   ├── TagEditor.tsx         # 标签/文件柜编辑弹窗
│   │   ├── TagRelationsEditor.tsx # 标签父子关系编辑器（DAG 环冲突提示）
│   │   ├── TagGraphView.tsx      # 标签图谱视图
│   │   ├── SettingsPanel.tsx     # 设置面板（左侧区块导航，窄窗口移到顶部）
│   │   ├── AiSettingsSection.tsx # 设置 · AI 打标区
│   │   ├── DataSettingsSection.tsx # 设置 · 数据管理区
│   │   ├── SyncSettingsSection.tsx # 设置 · 云同步区
│   │   ├── UpdateSettingsSection.tsx # 设置 · 软件更新区
│   │   ├── AiTaggingModal.tsx    # AI 批量打标进度弹窗
│   │   ├── ModManagerPanel.tsx   # 设置 · 扩展（Mod 管理）区
│   │   ├── FloatingPanels.tsx    # Mod 浮动面板宿主
│   │   ├── ToastContainer.tsx    # Toast 通知容器
│   │   ├── MigrationDialog.tsx   # 版本迁移提示弹窗
│   │   ├── RemoveFromAppConfirmDialog.tsx # 移除对象确认弹窗（监视 / 关联文件夹内为「不再追踪」）
│   │   ├── IgnoredPathsButton.tsx # 「已忽略 N 项」入口与恢复追踪弹窗
│   │   ├── WelcomeModal.tsx      # 首次欢迎弹窗
│   │   └── ThemeProvider.tsx     # 主题加载与 FOUC 门控
│   └── data/
│       └── synonyms.json         # 同义词默认数据（编译时嵌入 Rust）
│
├── src-tauri/                    # Rust 后端（模块化目录，非单文件）
│   ├── src/
│   │   ├── main.rs               # 程序入口
│   │   ├── lib.rs                # Tauri 初始化、插件注册、命令注册
│   │   ├── commands/             # Tauri 命令（按业务域分模块，共注册 157 个命令）
│   │   │   ├── item_commands.rs
│   │   │   ├── cabinet_commands.rs
│   │   │   ├── tag_commands.rs
│   │   │   ├── mod_commands.rs
│   │   │   ├── net_commands.rs
│   │   │   ├── ai_commands.rs           # AI 自动打标（Anthropic 协议）
│   │   │   ├── data_commands.rs         # 数据目录/导入/导出/备份
│   │   │   ├── sync_commands.rs         # WebDAV 云同步
│   │   │   ├── update_commands.rs       # 在线更新检查
│   │   │   ├── settings_commands.rs
│   │   │   ├── synonym_commands.rs
│   │   │   ├── launch_commands.rs
│   │   │   ├── object_preview_commands.rs
│   │   │   ├── recolor_commands.rs
│   │   │   ├── search_commands.rs
│   │   │   └── watch_commands.rs
│   │   ├── db/                   # SQLite 连接、schema、建表与迁移
│   │   ├── services/             # 业务服务层
│   │   ├── extensions/           # Mod 与主题加载
│   │   └── models/               # Rust 数据模型
│   ├── Cargo.toml                # Rust 依赖
│   └── tauri.conf.json           # Tauri 配置（窗口、权限等）
│
├── package.json                  # 前端依赖和脚本
├── vite.config.ts                # Vite 构建配置
├── postcss.config.js             # PostCSS（Tailwind v4 CSS-first，配置在 src/index.css）
└── tsconfig.json                 # TypeScript 编译配置
```

---

## 四、数据模型

### 4.1 ER 关系图

```
items ──< item_tags >── tags ──< tag_relations >── tags（父子自关联，DAG）
  │
  └──< cabinet_items >── cabinets

items_fts (FTS5 虚拟表，自动同步 items 的 name/path)
```

### 4.2 表结构

#### items（项目表）
| 列名 | 类型 | 说明 |
|------|------|------|
| id | INTEGER PK | 自增主键 |
| name | TEXT NOT NULL | 文件/文件夹名（重定位后自动同步） |
| path | TEXT NOT NULL | 最近已知位置（不再唯一，随重命名/移动自动更新） |
| type | TEXT | 类型：folder/image/audio/video/text/document/exe/bat/ps1 |
| icon_path | TEXT | 自定义图标路径 |
| created_at | DATETIME | 添加时间 |
| last_used_at | DATETIME | 最后启动时间 |
| is_favorite | INTEGER | 是否收藏（0/1） |
| volume_serial | INTEGER | NTFS 卷序列号（对象特征，可空） |
| file_id | TEXT | NTFS 文件ID 十六进制（对象特征，可空）；`(volume_serial, file_id)` 为身份唯一索引 |
| is_missing | INTEGER | 文件是否丢失（0/1，删除/离线/跨盘移动且无法重定位；关联柜所在盘离线时暂停核对其下对象，盘恢复后自动重新核对） |
| sig_size | INTEGER | 内容签名：文件字节大小（仅文件，可空） |
| sig_head | INTEGER | 内容签名：首 16KB 的 FNV-1a 哈希（可空） |
| sig_tail | INTEGER | 内容签名：尾 16KB 的 FNV-1a 哈希（可空） |
| note | TEXT | 用户备注（纯文本，最多 2000 字，可空） |
| fs_created_at | INTEGER | 文件系统创建时间（Unix 秒，UTC；导入时写入、对账同步，可空） |
| fs_modified_at | INTEGER | 文件系统修改时间（Unix 秒，UTC；导入时写入、对账同步，可空） |
| hide_from_all | INTEGER | 默认不出现在 All 总览（0/1）。递归导入、文件夹监视与关联柜同步的夹内文件与中间目录为 1；投放根保持可见。打开监视或把文件夹关联到文件柜时，按与 v025 相同口径回填该根之下已有行（根对象本身不改，根外对象不改）。普通再次导入同一文件不覆盖已有可见性。搜索、打标、柜视图与「显示目录内文件」仍可见；该开关只出现在会过滤本列的默认「全部」总览。列由 v021 引入；v025 在升级时回填当时已在监视根或关联柜路径之下、但仍为 0 的旧行。v024 document type 已按 PR66/67 原文纳入本分支（位于 v023 与 v025 之间），本迁移不得改其版本或语义。 |
| alias | TEXT | 显示别名（可空）。只影响卡片/列表/预览/命令面板的显示名、名称排序与搜索；磁盘文件名仍是 name，F2 重命名、导出、复制路径不受影响。最多 120 字、不含控制字符。迁移 v022。 |

> 对象身份以 `(volume_serial, file_id)` 为准（NTFS 文件ID，跨重命名/同盘移动稳定）；`path` 为可更新的最近已知位置。取不到文件ID的对象回退按 `path` 去重。**跨盘符移动时文件ID失效，由内容签名 `(sig_size, sig_head, sig_tail)` 在候选盘查找候选，用户确认后才更新关联**。详见 `src-tauri/src/services/file_identity.rs` 与迁移 `v005_object_identity` / `v006_object_signature`。

#### tags（标签表）
| 列名 | 类型 | 说明 |
|------|------|------|
| id | INTEGER PK | 自增主键 |
| name | TEXT UNIQUE NOT NULL | 标签名（唯一） |
| color | TEXT | 颜色 hex 值，默认 #3b82f6 |

#### item_tags（项目-标签关联表）
| 列名 | 类型 | 说明 |
|------|------|------|
| item_id | INTEGER FK | 关联 items.id，级联删除 |
| tag_id | INTEGER FK | 关联 tags.id，级联删除 |
| position | INTEGER | 标签在对象内的展示顺序 |

#### tag_relations（标签父子关系表，图状 DAG）
| 列名 | 类型 | 说明 |
|------|------|------|
| parent_id | INTEGER FK | 父标签，关联 tags.id，级联删除 |
| child_id | INTEGER FK | 子标签，关联 tags.id，级联删除；`(parent_id, child_id)` 为主键 |

> 标签构成有向无环图（DAG，可多父继承）：父标签是子标签的超集。新增关系时服务层做环检测（`add_tag_relation`），筛选时用 `WITH RECURSIVE` 展开后代（`expand_with_descendants`）。侧栏「编辑层级」（标签区标题栏 ListTree 按钮，F14）：拖到标签上 = 加为它的下级（加边，保留原父级=多父）；按住 Alt 放下 = 从这一行所在的父级移过去（换边）；拖到顶部虚线框 = 移出这一行所在的父级。按路径行操作（与 F12 多父展示一致，行上 `data-tag-parent-id` 即来源父级）。落点语义在 `src/lib/tagHierarchyDrag.ts`（防环/自身/已是下级给出原因，行上标红、放下提示），写入走 `move_tag_parent(childId, fromParentId, toParentId)`：一个事务、与 `add_tag_relation` 同口径校验、来源边不存在时拒绝。编辑层级时拖动不排序、不打到对象；退出后恢复。E2E：E-TAG-F14-01。标签过滤范围（F04c，`src/lib/tagScopeSearch.ts`）：侧栏「过滤标签…」与「管理标签」弹窗在有已选正向标签（当前层）时先只在当前层及全部下级里过滤（多父标签只列走在当前层里的路径），提示命中数；当前层无命中而全部标签有时提示「全部标签中有 N 个」，点按钮或 Enter 转全局；清空过滤词或当前层变化即回到当前层。匹配规则两处统一为 `matchesNameQuery`（子串 + 拼音全拼/首字母前缀；弹窗原先只有子串）。E2E：E-TAG-F04C-01。

#### cabinets（文件柜表）
| 列名 | 类型 | 说明 |
|------|------|------|
| id | INTEGER PK | 自增主键 |
| name | TEXT UNIQUE NOT NULL | 文件柜名 |
| color | TEXT | 颜色 hex 值 |
| created_at | DATETIME | 创建时间 |
| folder_path | TEXT | 关联的磁盘文件夹；非空时柜内成员为库内路径位于该文件夹下的全部对象（不读 cabinet_items）。部分唯一索引 `idx_cabinets_folder`（NOCASE）保证同一文件夹只关联一个柜 |
| folder_truncated | INTEGER | 最近一次同步因单柜 50000 项上限截断 |
| parent_id | INTEGER | 父柜（v023，F16 嵌套，单父树）；NULL 为顶层。无外键：防环、关联文件夹柜只能是叶子、删除父柜时子柜上移一级由 `cabinet_service` 保证；父柜视图/计数/`tl cabinet items` 默认取本柜 ∪ 全部子孙柜成员（递归 CTE，`UNION` 去重防外部写出的环） |

#### cabinet_items（文件柜-项目关联表）
| 列名 | 类型 | 说明 |
|------|------|------|
| cabinet_id | INTEGER FK | 关联 cabinets.id |
| item_id | INTEGER FK | 关联 items.id |

#### items_fts（FTS5 全文搜索虚拟表）
- 索引字段：name, path
- 通过 3 个触发器（items_ai/items_ad/items_au）自动与 items 表同步

---

## 五、Tauri 命令清单

后端命令已模块化拆分到 `src-tauri/src/commands/` 下的多个文件中，命令使用 `#[tauri::command]` 或 `#[tauri::command(async)]` 声明，按业务域分布在 `item_commands` / `cabinet_commands` / `tag_commands` / `recolor_commands` / `mod_commands` / `net_commands` / `ai_commands` / `data_commands` / `sync_commands` / `update_commands` / `settings_commands` / `synonym_commands` / `launch_commands` / `object_preview_commands` / `search_commands` 等模块。下表列出对象/标签/文件柜/搜索/同义词等核心命令（Mod、设置、AI、数据管理、缩略图预览等命令未全部展开）：

| 命令名 | 参数 | 返回值 | 说明 |
|--------|------|--------|------|
| `add_item` | path: String | Item | 添加项目，自动检测类型 |
| `remove_item` | id: i64 | () | 删除项目；位于监视或关联文件夹内的路径记入忽略列表（`ignored_paths`），文件夹连同其下对象一起移出 |
| `get_items` | include_visuals: Option\<bool\> | Vec\<ItemWithTags\> | 获取所有项目及标签；自动图标默认开启。主窗浏览不再调用（分页见 6.1），仅 Mod 接口（`getItems` / `onItemsChanged`）、AI 全部打标与 AI 设置页、含未登记文件夹的移出规划临时整表取 |
| `get_items_by_ids` | ids: Vec\<i64\>, include_visuals: Option\<bool\> | Vec\<ItemWithTags\> | 批量获取指定项目（SQL，写连接）；自动图标默认开启。写操作后的按 ID 增量刷新、命令面板前 8 条、标签图谱/关系编辑器用 |
| `get_items_page` | ids: Vec\<i64\> | Vec\<ItemWithTags\> | 主窗取页：从内存索引按请求顺序组装（不含自动图标，已不存在的略去）；经只读连接校验 data_version，不争写连接 |
| `get_item_visual` | id: i64 | { path, icon_path } | 获取已登记对象图标，返回对象路径供异步请求核对 |
| `toggle_favorite` | id: i64 | bool | 切换收藏状态 |
| `set_item_note` | id: i64, note: String | () | 设置对象备注（去首尾空白，空白存 NULL，最多 2000 字） |
| `rename_items` | renames: Vec\<{ id, newName }\>, dry_run: bool | RenameReport { renamed, failed } | 同目录改名，磁盘与库内同步；目标已存在时拒绝且不覆盖（同一对象只改大小写除外）；同批目标正好是另一对象原名时按依赖顺序执行（互换、链式、成环经临时名）；文件夹改名同步更新库内子对象路径前缀；deep-first 排序；dry_run 只校验并返回计划 |
| `set_favorites` | ids: Vec\<i64\>, favorite: bool | () | 批量设置收藏状态（单事务，原子、幂等） |
| `clear_recent_items` | - | usize | 清除全部对象的最近使用时间，返回清除条数；设置 `recent.clear_on_exit` 为 "1" 时应用正常退出也会执行 |
| `get_tags` | - | Vec\<Tag\> | 获取所有标签 |
| `add_tag` | name, color | Tag | 新建标签 |
| `update_tag` | id, name, color | () | 更新标签 |
| `remove_tag` | id: i64 | () | 删除标签 |
| `reorder_tags` | ids: Vec\<i64\> | () | 按给定顺序写回全部标签的 `sort_order`（单事务）；新建标签排在末尾 |
| `set_item_tags` | item_id, tag_ids | () | 设置项目的标签列表 |
| `recolor_tags_and_cabinets` | tags, cabinets | () | 切官方家族时按色位批量写回 `tags.color` / `cabinets.color`（单事务） |
| `search_items` | query, tag_ids | Vec\<ItemWithTags\> | CLI 辅助搜索（FTS5 + LIKE 回退）；GUI 不经过此命令 |
| `view_query` | args: ViewQueryArgs | {ids, browseDir, libraryTotal} | 主窗视图：范围（全部/收藏/最近/文件柜/标签组/目录浏览）+ 搜索 + 类型/丢失筛选 + 排序（含冻结顺序）全在 Rust，返回该视图全部有序 ID |
| `library_stats` | tag_groups | LibraryStats | 侧栏/图谱计数：库内总数、收藏/最近/未打标、每个标签组（自身∪后代）的对象数、失效对象 ID |
| `view_typeahead` | args, text | Option\<i64\> | 视图内名称跳转：先前缀后子串，返回第一个命中 ID |
| `browse_target` | id | {root, dir} | 打开文件夹时的逐级浏览落点（普通文件一律返回 null 直接启动） |
| `quick_search` | query, mode?, hide_missing?, limit? | {total, indexed, items} | 快速窗：同一索引，只回传前 limit（默认 50）条对象 |
| `search_warm` / `search_index_stats` | — | IndexStats | 预建索引 / 读取索引统计（条目数、构建次数与耗时、估算内存） |
| `launch_item` | id: i64 | () | 启动项目（Windows 在 STA COM 下经 `ShellExecuteExW` 默认动词打开，失败回退 `"open"`，不经 cmd.exe，防 shell 元字符注入） |
| `open_in_explorer` | path: String | () | 在资源管理器中打开目录，或在所在目录中定位并选中文件（Windows 经 STA COM `SHOpenFolderAndSelectItems`） |
| `open_object_path` | path: String | () | 用默认程序打开文件夹预览中的文件（与 `launch_item` 共用系统打开链路）；路径须位于库内文件夹对象之下，含 `.` / `..` 段一律拒绝 |
| `read_synonyms` | - | Vec\<Vec\<String\>\> | 读取同义词字典 |
| `get_cabinets` | - | Vec\<Cabinet\> | 获取所有文件柜；关联柜附 `folder_state`（`ok` / `offline` 所在盘不可用 / `missing` 文件夹不存在），在锁外探测 |
| `add_cabinet` | name, color | Cabinet | 新建文件柜 |
| `update_cabinet` | id, name, color | () | 更新文件柜 |
| `remove_cabinet` | id: i64 | () | 删除文件柜（磁盘不受影响） |
| `reorder_cabinets` | ids: Vec\<i64\> | () | 按给定顺序写回全部文件柜的 `sort_order`（单事务）；新建文件柜排在末尾 |
| `set_cabinet_folder` | id, folder: Option\<String\> | () | 关联文件夹：清空手动成员，成员改由路径决定，随后后台同步（总闸控制，文件与子文件夹都入库）；传 null 解除：当前成员固化进 cabinet_items，柜恢复为普通柜 |
| `add_item_to_cabinet` | cabinet_id, item_id | () | 添加项目到文件柜；关联柜拒绝 |
| `remove_item_from_cabinet` | cabinet_id, item_id | () | 从文件柜移除项目；关联柜拒绝 |
| `get_cabinet_items` | cabinet_id: i64, include_visuals: Option\<bool\> | Vec\<ItemWithTags\> | 获取文件柜项目（关联柜按路径前缀取，不含文件夹本身）；自动图标默认开启 |
| `get_cabinet_item_counts` | - | Vec\<(i64, i64)\> | 各文件柜成员计数（普通柜单次 GROUP BY，关联柜各一次路径前缀计数；侧栏徽标用，不做对账与图标补齐） |
| `get_folder_watch_status` | - | FolderWatchStatus | 总闸、实际监视数、已勾选对象 id |
| `set_folder_watch_master` | enabled | FolderWatchStatus | 总闸；关则全部根（文件夹对象与关联柜）停止监视，对象勾选保留 |
| `set_folder_watch` | item_id, enabled | FolderWatchStatus | 仅 `folder` 且未失效可开；打开后立刻全量补扫并挂上系统变更通知 |
| `list_ignored_paths` | under: Option\<String\> | Vec\<String\> | 不再追踪的路径；传 under 只列其下 |
| `restore_ignored_paths` | paths | () | 移出忽略列表并立即补扫 |
| `get_shell_integration` | - | ShellIntegrationStatus | 资源管理器右键菜单实际注册状态（读 HKCU 与「发送到」快捷方式，不存设置）：enabled / partial / registeredExe / exeMatches / sendTo / verbs |
| `get_win11_menu` / `set_win11_menu` | enabled | Win11MenuStatus | Win11 一级右键菜单：supported / reason / enabled（设置 `shell.win11_menu`）/ registered / registeredVersion / bundledVersion；查询与注册都经 PowerShell Appx，异步命令 |
| `set_shell_integration` | enabled: bool | ShellIntegrationStatus | 开：先清再写 3 个经典动词 + 「发送到」快捷方式，失败整体回滚；关：全部删除 |
| `collect_session` | - | Option\<CollectSession\> | 当前收纳会话（快速窗创建后拉取，防错过事件） |
| `collect_finish` | id, handled | () | 处理完会话前 handled 条；处理期间新到的路径作为下一会话再弹出；快速搜索没开时收起并销毁快速窗 |
| `get_collect_preference` / `set_collect_preference` | preference: Option | Option\<CollectPreference\> | 「记住本次选择」（设置键 `collect.remember`，传 null 清除） |

---

## 六、搜索系统

### 6.1 搜索流程

对象搜索在 Rust 执行（`src-tauri/src/search/` 引擎 + `services/search_index.rs` 内存索引），主窗、命令面板与快速窗共用同一实现：

```
用户输入 → 150ms 防抖 → useSearch → appStore.searchQuery
              ↓
  useItems：把范围/标签组/搜索/类型/排序/浏览目录拼成 ViewQueryArgs
              ↓ invoke("view_query", {args})（latestOnly：只认最后一次请求）
  SearchIndex（双锁分离 state + rebuild_lock）：~0.5µs 读 read_data_version()，变更时借 query_pool 主键双游标流式增量归并（零阻塞并发读）
              ├─ view：范围 → 标签组筛选 → 目录可见性 → 类型/丢失筛选
              ├─ search：表达式解析（&& || 空格OR () @ !!）+ 同义词扩展 + 逐项打分
              └─ sort：字段排序 / 智能排序，refreeze=false 时沿用冻结顺序 → 全部有序 ID
              ↓
  ItemStore：只持有 ID 与 LRU 页缓存（页 50、上限 10000 条，≤ 上限的视图空闲补齐）；ItemGrid/ItemListView 在虚拟器滚动回调里
  ensureRange → get_items_page 取可视页，返回后再预取前后各一页；未到的格子渲染占位；
  总数/全选/批量/定位按 ID 进行
```

**主窗分页要点**（`src/lib/itemView.ts`、`src/hooks/useItems.ts`、`src/hooks/useLoadedItems.ts`）：

- 视图 = 后端给的有序 ID + 页缓存。页按 50 对齐；缓存超过 10000 条从最久未用的淘汰。视图总数 ≤ 上限时，空闲里每批 500 条补齐还没取过的对象（过期的不重取），跳转直接命中缓存；更大的视图只按可视区间取。
- `data-changed` / 刷新：缓存整体标记过期（epoch）但不清空，旧内容先显示，用到时重取；新视图 ID 到达后替换。写操作后按 ID 用 `get_items_by_ids` 回填（`upsert`）。
- 按 ID 取齐（`view.load` / `useLoadedItems`）：选中集、编辑目标、预览、右键多选；≤100 条顺带进缓存，更大的批量只返回，不挤掉可视页。
- 通知分两路：ID/代/写入变化换视图快照（工作台重渲染）；页数据到达只通知列表组件（`subscribeData`），落在可视区间外的预取到达不通知。
- 占位与未测量行按已加载行的真实行高估算（`useLoadedRowHeight`），页到达时行高不变，避免 ResizeObserver 回调里连带挂载新行。
- 计数不取对象：侧栏/图谱用 `library_stats`；失效对象只在审阅对话框打开时按 `missingIds` 取齐。
- 命令面板对象结果：同一 `view_query`（面板范围）+ 前 8 条 `get_items_by_ids`；typeahead 走 `view_typeahead`；打开文件夹的浏览落点走 `browse_target`。
- 测量：E2E `E-PERF-MAIN-MEM`（`e2e/tests/ui/test_main_perf.py`）记录分进程内存、JS 堆、首屏、跳转滚动（含每次跳转的取页起点与往返），阈值依据见该文件说明。

索引在首屏后 `search_warm` 预建（含后台线程构建 `ArenaAccel` 零碎片倒排加速表）；`data_sync` 检测到外部或跨连接变更时**先**调用 `refresh_if_built_db` 在锁外完成增量快照发布，**再**广播 `data-changed`，使各窗口随后的查询零等待直接命中新快照。拼音由 `pinyin.rs` 移植 pinyin-pro 的分词与多音字规则，字典 `pinyin_data.txt` 由 `scripts/search-corpus/export-pinyin-data.mjs` 从 pinyin-pro 导出；`src-tauri/tests/fixtures/search_corpus.json` 是旧 TS 实现生成的逐查询对照语料（`corpus_tests.rs`）。

### 6.2 搜索引擎能力（src-tauri/src/search/engine.rs）

不依赖第三方模糊搜索库，匹配策略：

- 前缀匹配：从词首开始的包含匹配（`prefixMatches`），大小写不敏感；CJK 查询词放宽为子串匹配（中文名常以品牌/艺术家等前缀开头）。
- 中文拼音：拼音全拼与拼音首字母前缀匹配（pinyin.rs，移植自 pinyin-pro）。
- 英文低容错：基于编辑距离（`isEnglishTypoMatch`），查询为 ≥3 的 `[a-z0-9_.-]+` 时生效；整名前缀编辑距离 ≤1，后段英文词（空格/CJK 为分隔）编辑距离恰好为 1。查询长度 <5 时要求前缀首字母一致。含空格、扩展名或中英文混合的名称走同一通道。
- 英文缩写弱命中：多词英文名的首字母前缀（`vsc`）与连写子序列（`vscode`），排序低于强命中。
- 同义词整词扩展：每个非严格子项命中同义词组时一并搜索同组词。
- 表达式语法：`&&`（与）、`||`（或）、空格（OR 别名）、`()`（结合顺序）、`@`（严格匹配，关闭拼音/模糊/同义词）、`!!`（排除）。
- 结果排序：收藏绝对置顶；收藏组与非收藏组内部，强命中（前缀/拼音/容错/CJK 子串/严格）排在弱命中（英文缩写/连写子序列）之前。

### 6.3 搜索模式

| 模式 | 匹配范围 |
|------|----------|
| all | 名称 + 路径（弱）+ 标签（任一命中） |
| name | 名称 + 路径（弱） |
| tag | 对象的每个标签（任一命中） |

### 6.4 同义词系统

- 同义词字典优先读取 exe 同级目录的 `synonyms.json`。
- 若该位置不可写/不可用，回退到应用数据目录（Windows 为 `%APPDATA%/com.taglauncher.app/synonyms.json`）。
- 首次运行时自动从内置默认数据生成。
- 用户可直接编辑该文件，保存后后端按文件 `(mtime, size)` 指纹自动热重载并更新内存同义词等价类，无需重启应用。
- 格式：`[["游戏","game","娱乐"], ["工具","tool","utility"], ...]`

---

## 七、拖拽交互系统

应用中有以下拖拽交互：

| 拖拽源 | 放置目标 | 实现方式 | 效果 |
|--------|----------|----------|------|
| 侧边栏标签 | 项目卡片/行 | `internalDragStore` + `beginInternalPointerDrag()` | 给项目添加标签 |
| 项目卡片/行的拖拽手柄 | 侧边栏收藏夹 | `internalDragStore` + `beginInternalPointerDrag()` | 将项目加入收藏 |
| 项目卡片/行的拖拽手柄 | 侧边栏文件柜 | `internalDragStore` + `beginInternalPointerDrag()` | 添加项目到文件柜 |
| 项目卡片/行的拖拽手柄 | 主视图底部左侧操作区 | `internalDragStore` + `beginInternalPointerDrag()` | 移除当前 active 标签，或移出当前文件柜 |
| 项目卡片/行的拖拽手柄 | 主视图底部右侧操作区 | `internalDragStore` + `beginInternalPointerDrag()` | 打开移除确认：从库中移除，或删除本地文件（进回收站） |
| 项目内标签 | 同项目其他标签位置 | `internalDragStore` + `beginInternalPointerDrag()` | 标签排序 |
| 项目内标签 | "拖拽到此移除"区域 | `internalDragStore` + `beginInternalPointerDrag()` | 移除标签 |
| 外部文件 | 应用窗口 | DOM `DragEvent` + Tauri `onDragDropEvent()` | 添加新项目 |

说明：

- 内部拖拽不再依赖 HTML5 `dataTransfer`，避免在 WebView2 / Tauri 下与外部文件拖拽互相干扰。
- `src/stores/internalDragStore.ts` 负责保存当前拖拽态与 hover 目标。
- `src/lib/internalPointerDrag.ts` 负责统一处理拖拽阈值、全局指针监听、落点判定与清理逻辑。
- 移除确认框为 `RemoveFromAppConfirmDialog.tsx`：可仅从库中移除（监视或关联文件夹内的对象为「不再追踪」），或把本地文件移到回收站。
- 「从库中移除时不再询问」使用 `localStorage` 键 `taglauncher.skip_remove_item_confirm`；删除本地文件始终逐次确认。

---

## 八、状态管理

使用 Zustand 管理全局状态，核心设计：

```typescript
// 标签可叠加在文件柜之上，收藏 / 最近使用与其余互斥
toggleTagSelection(id)    → 保留 selectedCabinetId，清空 showFavorites / showRecent
setSelectedCabinetId(id)  → 清空 selectedTagIds、showFavorites、showRecent，cabinetDir 归零
setShowFavorites(v)       → 清空 selectedCabinetId 和 selectedTagIds
```

侧栏分类标题处提供清空当前筛选入口：

- 标签页：清空当前 active 标签。
- 文件柜页：取消当前 active 文件柜。

数据流向：
1. Hooks 从 Rust 后端加载数据 → 写入 Store
2. 组件从 Store 读取数据
3. 用户操作 → Hooks 调用 db.ts → invoke Rust 命令 → 刷新数据

---

## 九、AI 自动打标（Anthropic 协议）

后端模块 `commands/ai_commands.rs` 提供无状态的「为一个对象建议标签」原语，批量遍历、并发、进度与取消由前端编排（KISS：进度/取消在 UI 侧最自然）。HTTP 采用 `ureq`（阻塞，与 `net_fetch` 一致，不引入 async 运行时）。

### 9.1 配置

- 配置项存于 `app_meta` KV 表，键名前缀 `ai.`：`ai.base_url` / `ai.api_key` / `ai.model` / `ai.auto_tag_on_add` / `ai.max_tags` / `ai.allow_new_tags` / `ai.extra_prompt`。
- 模型由用户填写（Anthropic 兼容模型名，必填、无内置默认）；每对象最多标签数默认 5（限制 1–20）。
- 前端入口：设置页 `AiSettingsSection`，填写 base URL / API key / 模型并可「测试连接」。

### 9.2 命令

| 命令名 | 参数 | 返回值 | 说明 |
|--------|------|--------|------|
| `ai_get_config` | - | AiConfig | 读取 AI 配置（**不含明文密钥**，仅回传 `hasApiKey` 是否已配置；明文密钥只在后端内部使用） |
| `ai_set_config` | config: AiConfig | () | 写入 AI 配置 |
| `ai_clear_api_key` | - | () | 仅清除已保存的 API 密钥（保留 base URL / 模型等其余配置） |
| `ai_test_connection` | - | String | 发一条极简消息测试连通性，返回模型回显 |
| `ai_suggest_tags` | name, path, item_type, existing_tags | Vec\<String\> | 为单个对象建议标签（去重并按配置裁剪数量） |

### 9.3 协议兼容与解析

- **端点归一化**：`ai.base_url` 结尾自动补全为 `/v1/messages`（`.../v1/messages` 原样；`.../v1` 补 `/messages`；其它补 `/v1/messages`）。鉴权同时发送 `x-api-key` 与 `Authorization: Bearer`（官方 Anthropic 认前者，Kimi Code / `ANTHROPIC_AUTH_TOKEN` 风格网关认后者），另带 `anthropic-version`；请求体固定 `stream: false`。`ai.base_url` 强制 https（本机 `http://localhost` 除外），防止密钥明文过网；重定向不跟随。
- **响应解析**：优先取 Anthropic `content[].text`（跳过 `thinking` 块），其次 `content` 字符串，再兜底 OpenAI 风格 `choices[].message.content`（字符串或分段数组）。HTTP 200 的 `error.message` 按 API 错误返回。测试连接与打标请求的 `max_tokens` 均为 1024，HTTP 超时 120 秒，以容纳思考模型先输出 thinking 再输出正文。
- **标签解析**：优先解析首个 JSON 数组；失败时按逗号/全角逗号/换行/顿号回退切分；统一去重、去空、超长（>40 字符）丢弃并裁剪到上限。

### 9.4 前端编排

- Hook `hooks/useAiTagging.ts`：并发池（`CONCURRENCY = 3`）加速慢速 API；标签「创建 + 应用」串行化，避免并发下重复建标；提供进度与取消。
- 「新对象自动打标」：导入新对象后，`useItems` 派发 `taglauncher-items-added` 事件，`App` 监听后以 silent 后台模式调用 AI 打标。
- 组件 `components/AiTaggingModal.tsx`：批量打标进度弹窗。

---

## 十、数据管理与数据目录

后端模块 `commands/data_commands.rs`。设计要点：导出/备份/迁移统一走 **SQLite Online Backup API**（`rusqlite` 的 `backup` feature，页级一致快照，不受 WAL 未 checkpoint、文件句柄占用影响）；数据目录「指针」不能存于数据库自身，因此放在 exe 旁的 `datapath.json`。

### 10.1 数据目录重定向

- 默认数据目录为 `%LOCALAPPDATA%\TagLauncher\Save\`（`path_service::default_save_dir`；数据与程序目录解耦，升级/重装/删除程序目录均不影响数据；`LOCALAPPDATA` 缺失时兜底 exe 同级 `Save/`）。用户可切换到自定义目录，重定向路径记录在 exe 旁 `datapath.json`（`read_data_dir_redirect` / `write_data_dir_redirect`）。
- 从旧版本（v1.0~1.7.4，默认 exe 同级 `Save/`）升级：新版首次启动在默认位置无库（或仅有 schema_version=0 的迁移残骸）时，自动把旧位置**最新且健康**的库复制到用户目录（`lib.rs::probe_db` 三态判定 → `find_legacy_db`（仅接受健康候选）→ `migrate_legacy_db` VACUUM INTO 一致快照；历史备份 `Backups/` 随之一并复制，原位置留底不删）。真损坏（打不开/读不了 sqlite_master）的库不触发该覆盖——交 `open_or_recover` 走安全备份自愈并留存 `.corrupt-*` 现场。
- **仅重定向 `Save/`**（应用原生数据：数据库、备份等）；`Builtin/`、`Plugins_Theme/`、`Plugins_Mods/` 仍固定 exe 同级。
- 自动本机备份和云备份通过独立只读事务固定快照，备份期间主连接可继续写入。
- 切换目录或导入数据后通过 `app.request_restart()` **重启应用**生效。普通退出等待目录切换或整库恢复完成。系统查询关机时暂缓重启，取消关机后继续。

### 10.2 命令

| 命令名 | 参数 | 返回值 | 说明 |
|--------|------|--------|------|
| `get_data_directory_info` | - | DataDirectoryInfo | 当前目录 / 默认目录 / 是否自定义 / DB 大小 / 备份目录 |
| `set_data_directory` | new_dir, migrate | () | 切换数据目录（migrate=true 时快照当前库到新目录；目标已有库则拒绝覆盖）|
| `reset_data_directory` | - | () | 恢复默认目录（清除重定向）|
| `backup_data` | - | String | 一键备份当前库到 `Save/Backups/`，返回备份路径（本机灾备，**保留** AI 密钥以支持完整恢复）|
| `export_data` | target_path | () | 导出当前库到用户指定 `.db`（对外分享出口，**自动剔除 `ai.*` 密钥并 VACUUM 重写**）|
| `import_data` | source_path | String | 校验来源库 → 自动安全备份当前库 → 灌入当前库，返回安全备份路径 |
| `restart_app` | - | () | 重启应用（切目录/导入后调用）|

- 前端入口：设置页 `DataSettingsSection`，展示当前目录 / DB 大小 / 是否自定义，并提供 切换 / 恢复默认 / 一键备份 / 导出 / 导入 / 打开备份目录。切换目录时若目标已存在数据库，后端拒绝迁移覆盖，前端转为内联确认，提供「直接使用该目录数据」（`migrate=false`，不复制当前数据）与「取消」两个选择。

---

## 十一、云同步与在线更新

### 11.1 云同步（WebDAV）

后端模块 `commands/sync_commands.rs`。协议选 WebDAV：NAS（群晖/威联通）、Nextcloud、坚果云等主流个人云原生支持、无厂商锁定，契合「全部本地化 + 可自建」定位。HTTP 用 `ureq`（与 `net_fetch`/AI 一致），PROPFIND multistatus 解析为手写实现（命名空间前缀/大小写不敏感，免第三方 XML 依赖）。

| 命令名 | 参数 | 返回值 | 说明 |
|--------|------|--------|------|
| `sync_get_config` | - | SyncConfig | 读取配置（**不含明文密码**，仅回传 `hasPassword`；含 `lastSyncTs`） |
| `sync_set_config` | config | () | 写入配置（事务化；密码留空=不修改） |
| `sync_clear_password` | - | () | 显式清除已存密码 |
| `sync_test_connection` | - | String | PROPFIND 根验证凭据 → 逐级 MKCOL 确保远端目录 |
| `sync_list_backups` | - | Vec\<RemoteBackup\> | PROPFIND Depth:1 列出远端 `taglauncher_*.db`（新到旧） |
| `sync_backup_now` | - | String 或 null | 脱敏快照 PUT 到 `.part` 后 MOVE 为终名（不支持 MOVE 时直接 PUT，瞬时错误退避重试）。保留最近 10 份并记录成功时间，退出取消时返回 null。 |
| `sync_restore` | file_name | String | GET 下载 → 校验 schema → 本地安全备份 → 覆盖（失败自动回滚）→ 回填本机凭据 |

设计要点：

- **云端副本剔除敏感配置**：`strip_cloud_secrets` 删除 `ai.*` 与 `sync.*` 后 VACUUM 重写（明文不残留空闲页）——第三方 WebDAV 服务不应拿到密钥。
- **恢复保留本机凭据**：覆盖前 `read_local_secrets` 快照本机 `ai.*`/`sync.*`，覆盖后 `reapply_local_secrets` 回填（本机值优先于副本内嵌值）——恢复操作不得让云同步配置自身失效。
- **允许 `http://`**（局域网 NAS 常无 TLS；凭据只发往用户自己填的服务器，UI 明示风险）；不启用 Mod `net_fetch` 的 SSRF 拦截——那是针对不可信 Mod 的防线，云同步目标本就常在内网。
- 配置存 `app_meta`（键前缀 `sync.`）：`webdav_url` / `username` / `password` / `remote_dir` / `auto` / `last_ts`。
- 前端：设置页 `SyncSettingsSection`（配置/测试/立即备份/云端列表内联恢复确认）；`useStartupMaintenance` 启动 15s 后检查自动备份（`sync.auto=1` 且距上次 >24h）。

### 11.2 在线更新（GitHub Releases）

后端模块 `commands/update_commands.rs`：

- `update_check`：GET `https://api.github.com/repos/KatouRyuuji/TagLauncher/releases/latest`（需 User-Agent 头；10s 超时、2MB 上限）→ `parse_release_response` 解析 tag（兼容 `v` 前缀）→ `semver_gte` 比较 → `pick_installer_asset` 按编译期架构（x86_64→`_x64-setup.exe`、aarch64→`_arm64-setup.exe`）匹配资产，未命中回退 Release 页链接。
- 只做「检查 + 引导下载」，不做静默自更新：规避更新签名密钥管理与后台替换二进制的攻击面（轻量定位）。
- 前端：设置页 `UpdateSettingsSection`（当前版本/检查/发布说明/下载）；`useStartupMaintenance` 启动 8s 后自动检查（localStorage 节流 24h，同版本只 toast 一次）。
- 仓库迁移时须同步改 `GITHUB_REPO` 常量（见 MAINTENANCE.md §3）。

---

## 十二、构建与部署

### 环境准备

- `setup.bat`：一键检测并安装 Node / Rust(rustup) / VS C++ BuildTools / WebView2，并执行 `npm install`（全英文 + UTF-8 + CRLF）。
- `dev.bat` / `build.bat`：自动注入 `%USERPROFILE%\.cargo\bin` 到 PATH 并做环境前置检查；`build.bat` 支持可选 target 参数。
- `build-arm64.bat`：面向 `aarch64-pc-windows-msvc` 的 ARM64 构建，会自动 `rustup target add`。

### 开发模式
```bash
npm run dev          # 启动 Vite dev server (端口 3456)
npm run tauri dev    # 启动 Tauri 开发窗口
```

### 生产构建
```bash
npm run pack           # 一键：构建 tl 命令行 + tauri build + 便携 zip（本机架构）
npm run tauri build    # 仅编译 + 打包 NSIS 安装包（本机架构）
npm run pack:portable  # 仅便携版 zip（含 GUI、tl 与 win11-menu，请保留完整目录；--target aarch64-pc-windows-msvc 打 ARM64）
```

产物位置：
- NSIS 安装包：`src-tauri/target/release/bundle/nsis/TagLauncher_<version>_x64-setup.exe`
- 便携版 zip：`src-tauri/target/release/bundle/TagLauncher_<version>_x64-portable.zip`

`build.bat` 在 `tauri build` 成功后自动调用 `pack:portable`（含可选 target 透传），一次产出安装包 + 便携 zip；便携版由 `scripts/build-portable.mjs` 实现（PowerShell `Compress-Archive`，无新增 npm 依赖）。

ARM64 构建：`build-arm64.bat`（`aarch64-pc-windows-msvc`），产物为 `src-tauri/target/aarch64-pc-windows-msvc/release/bundle/` 下的 `..._arm64-setup.exe` 与 `..._arm64-portable.zip`。

### 测试

```bash
npm test                  # tsc + 前端纯逻辑测试 + vitest
npm run test:all          # 再加 cargo 单元与集成测试（CI 同款）
npm run test:unit         # 仅 vitest
npm run demo:shots        # 演示模式 UI 交互断言 + 截图（见 §十六）
npm run verify:candidate  # 候选提交复验，证据写入 .tmp-test/evidence/
npm run test:native       # 真实 exe 的 WebView2 冒烟（隔离数据目录）
npm run test:migrate      # 真实 exe 的数据目录迁移与自愈场景
```

`src/lib/contract.test.ts` 校验前端 `db.ts` 调用与 `lib.rs` 注册命令双向一致、演示后端覆盖全部命令、版本号三处一致。需要真机验证的项目见 `测试计划.md`。

### CI 与发版

- `.github/workflows/ci.yml`：push/PR 自动跑 `npm run test:all` + 前端生产构建校验（windows-latest，与本地同一套测试脚本）。
- `.github/workflows/release.yml`：推送版本 tag 自动构建 x64 + ARM64 双架构安装包与便携版 zip 并生成草稿 Release；发版流程清单见 `MAINTENANCE.md`。

### 部署
- 安装包部署：运行 NSIS `-setup.exe` 完成安装（安装语言可选 English / SimpChinese，`installMode: currentUser` 免管理员）。
- 便携版部署：解压 `-portable.zip` 到任意目录直接运行 `tag-launcher.exe`（zip 内固定顶层目录 `TagLauncher/`，覆盖解压到原位置即升级），不写注册表；应用数据落在用户数据目录，与解压位置无关。便携版不引导安装 WebView2，需系统已预装。
- 运行时依赖：Windows 10 1803+ 或 Windows 11（需要 WebView2）；支持 x64 与 ARM64。
- 数据存储：默认 `%LOCALAPPDATA%\TagLauncher\Save\taglauncher.db`；数据目录可在设置中自定义（U 盘随身携带等场景），重定向记录于 exe 旁 `datapath.json`（仅重定向 `Save/`）。
- 同义词字典：优先 exe 同级目录的 `synonyms.json`，不可用时回退到应用数据目录（`%APPDATA%/com.taglauncher.app/synonyms.json`），首次运行自动生成。
- 开始菜单快捷方式默认创建，桌面快捷方式可在安装功能选择页中选择。

---

## 十三、关键依赖

### 前端
| 包名 | 版本 | 用途 |
|------|------|------|
| react | 19.x | UI 框架 |
| zustand | 5.x | 状态管理 |
| pinyin-pro | 3.x | 前端侧栏/标签列表、高亮与命令过滤的拼音匹配；对象搜索的拼音在 Rust（字典自 pinyin-pro 导出） |
| tailwindcss | 4.x | CSS 工具类 |
| @tauri-apps/api | 2.x | Tauri 前端 API |
| @tauri-apps/plugin-dialog | 2.x | 系统文件/目录选择器 |
| @tauri-apps/plugin-shell | 2.x | 启动对象、打开所在文件夹 |

### 后端
| crate | 版本 | 用途 |
|-------|------|------|
| tauri | 2.x | 应用框架 |
| tauri-plugin-single-instance | 2.x | 单实例：再次启动只把已有主窗口唤到前台；`restart_app` 重启前先释放实例锁 |
| tauri-plugin-window-state | 2.4 | 记住主窗口大小、位置与最大化；主窗口启动时隐藏，大小与位置在 setup 恢复，最大化在前端主题就绪显示窗口时恢复；`restart_app` 重启前先落盘 |
| tauri-plugin-log / log | 2.x / 0.4 | 后端诊断与 panic 写入系统应用日志目录 `logs/TagLauncher.log`（Info 级，5 MB 轮转，另留 5 份）；`tl` 将同一日志打印到 stderr |
| notify-debouncer-full | 0.7 | 文件夹监视：系统变更通知（经其导出的 notify 8.2，Windows 底层 ReadDirectoryChangesW）与防抖 |
| rusqlite | 0.31 | SQLite 驱动（`bundled` + `backup` feature：Online Backup 用于导入/导出/备份） |
| ureq | 2.x | 阻塞式 HTTP（Mod `net_fetch`、AI 打标、WebDAV 云同步、更新检查） |
| clap | 4.x | tl CLI 参数解析（derive） |
| ratatui / crossterm | 0.29 / 0.28 | tl tui 终端界面 |
| serde / serde_json | 1.x | 序列化/反序列化 |

---

## 十四、安全模型与性能要点

### 安全

- **对象启动在 STA COM 下经 `ShellExecuteExW`（优先默认动词、失败回退 `"open"`），不经 `cmd.exe`**：从根上杜绝路径中 `&` / `^` / `(` 等 shell 元字符导致的命令注入，同时兼容 Windows 10/11 依赖 STA COM 或自定义默认动词的文件关联。见 `services/launch_service.rs`。
- **AI 密钥最小暴露面**：明文密钥只存后端 `app_meta`，`ai_get_config` 不下发明文（仅回传 `hasApiKey`）；鉴权发送 `x-api-key` 与 `Authorization: Bearer`（兼容官方 Anthropic 与 AUTH_TOKEN 风格网关）；`ai.base_url` 强制 https（本机 `localhost` 除外），重定向不跟随；**导出 `export_data` 自动剔除 `ai.*` 密钥并 VACUUM 重写**，本机备份 / 迁移则保留密钥以支持完整恢复。
- **Mod `net.fetch` SSRF 防御**：自定义 DNS 解析器（`SsrfGuardResolver`）在解析层拦截环回 / 私网 / 链路本地 / 保留地址，fail-closed，重定向每一跳重新校验；仅 http/https、默认 30s（上限 120s）超时、10MB 体积上限。见 `commands/net_commands.rs`。
- **WebView CSP**：`tauri.conf.json` 配置 `csp` / `devCsp`（`default-src 'self'`、`connect-src` 限本机 IPC/asset、`object-src 'none'`、`frame-src 'none'` 等），收敛脚本 / 网络 / 框架来源，作为纵深防御。
- **Mod / 主题为「可信扩展」**：其 `permissions` 是能力声明（运行时由 JS 宿主据此约束可调用的 API 面），**并非操作系统级安全沙箱边界**——Mod 与应用同处一个 WebView，请仅安装可信来源的扩展。
- **云同步凭据最小暴露面**：WebDAV 密码只存后端 `app_meta`，`sync_get_config` 不下发明文（仅 `hasPassword`）；云端副本剔除 `ai.*`/`sync.*` 并 VACUUM；恢复回填本机凭据。Mod 文件读写有 32MiB 上限，目录复制跳过符号链接，`import_mod` 校验 id 合法性防目录逃逸。
- **通用 KV 命令收紧**：`get_setting` / `set_setting` 拒绝读写 `ai.*` / `sync.*` 前缀——这两类凭据只能走各自的专用脱敏通道（`ai_get_config` / `sync_get_config` 均不下发明文），通用原语不再是绕过脱敏的旁路；读敏感键按「键不存在」处理（不泄露存在性），写敏感键明确报错并引导至专用入口。

### 性能与全生命周期高可用

- **SQLite 1 写 + 5 只读连接池与极速冷启动（`db/connection.rs`、`db/schema.rs`）**：1 路写连接（WAL、`synchronous=NORMAL`、64MB cache、256MB mmap）搭配 1 路新鲜度探针连接 `read`（`read_data_version` 仅 ~0.5µs）与 4 路轮询 `query_pool`（`query_only=ON`、256MB mmap、32MB cache），所有纯读命令（标签、文件柜、统计、监视状态、设置、Mod 读取、AI 候选、剪贴板路径解析等）全部走只读池，写事务期间读请求零锁等待。干净退出时持久化 `clean_shutdown=(schema_version, db_size)` 哨兵并将 WAL 归零，下次启动免除全库 `quick_check`（50k 库冷开仅 ~4ms）；异常退出自动回退完整自检，按时间倒序校验健康度跳过坏备份自愈。路径表同时建有 `idx_items_path` 与 `idx_items_path_nocase`，使监视补扫与关联目录计数走覆盖索引区间查找。
- **双锁无阻塞 `SearchIndex` 与 `ArenaAccel` 倒排加速（`search/`、`services/search_index.rs`）**：快照发布锁 `state`（持锁低于 1µs）与重建锁 `rebuild_lock` 分离；重建通过主键 `items` 与 `idx_item_tags_item_position` 双游标线性归并及上一代 `id_sorted_slots` 游标直接复用未变对象的 `Arc<Record>`、`Entry`（含预计算 `fp` 指纹）、`ViewEntry`（`Arc<str>` + `Arc<[i64]>`）与 `Arc<PathLookup>`，配合自适应排序与密集 `PosIndex` 数组寻址，后台刷新期间读端零阻塞。`ArenaAccel` 以连续字节池 + 64K 双字节目录 + 6.25KB L1 位图 `CandBits` 在毫秒内完成布尔、拼音、容错与缩写候选收窄；`pin_items` 与 `registered_preview_owner` 直接命中内存快照。
- **4 路常驻 STA COM 图标工作池与首帧零 IPC 直出（`icon_service.rs`、`itemVisualCache.ts`）**：4 个常驻 STA 线程持有预初始化的 COM + GDI+ 环境并行提取系统图标、视频首帧与 `.lnk` 目标图标（单 `.lnk` ~1.5ms，不拉起任何子进程）；提取与哈希前检测 `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` / `OFFLINE` 跳过 OneDrive 未脱机占位文件防阻塞。列表与分页返回时顺带直出磁盘已落盘的 `auto_icon_path`（基于无 `stat` 目录名集合缓存），前端 `itemVisualCache` LRU 上限扩展至 8,192 项，仅未缓存项才经最大 4 路并发队列请求 `get_item_visual`。
- **工作台交互与侧栏虚拟化**：橡皮筋框选直接由虚拟滚动偏移与卡片网格行列几何数学反推命中区间，消除全量 DOM `querySelectorAll`；多选采用 `Set<number>` O(1) 判定；内部指针拖拽浮层由 `requestAnimationFrame` + GPU `translate3d` 直驱，拖拽帧内零 Zustand 重渲染；侧栏标签数超阈值自动启用 `@tanstack/react-virtual` 虚拟滚动，图谱支持视口裁剪与拖拽防环位图预计算。
- **退出与 Windows 会话结束**（`lifecycle.rs`）在 WebView 创建前接管 Tao 消息窗的会话通知。查询期间暂停到期任务，取消后恢复。确认退出后拒绝新的应用命令，事件循环继续处理系统消息。普通退出先等待正在进行的整库恢复或目录切换完成，再按 SQLite 的等锁时长为退出写入预留 5 秒。写入完成或等待到期后，再给后台最多 2 秒收尾。Windows 确认关机时复用同一次收尾，包含写入在内最多等待后台 2 秒。窗口与托盘由事件循环释放。
- **原子写入**（`fs_util.rs`）通过同卷临时文件、`sync_all()` 和 `MoveFileExW(WRITE_THROUGH)` 保存 JSON 配置、Mod、主题与脱敏导出。

---

## 十五、Mod 与主题开发

仓库内附完整可运行示例：Mod 示例 `ExampleMod/preview/`（对象预览弹窗）、主题示例 `ExampleTheme/SkyCloudTheme/`（蓝天白云）。本节以两者为实例说明开发要点；完整的字段与 API 参考见 [MOD_GUIDE.md](./MOD_GUIDE.md) 与 [THEME_GUIDE.md](./THEME_GUIDE.md)，运行期行为以 `src/lib/modApi.ts` / `src/lib/modRuntime.ts` / `src/types/mod.ts` 为准。

### 15.1 Mod manifest 字段

每个 Mod 是 `Plugins_Mods/<id>/` 下的一个目录，必须含 `manifest.json`。实例（`ExampleMod/preview/manifest.json`）：

```json
{
  "id": "example-object-preview",
  "name": "对象预览示例",
  "version": "1.1.0",
  "author": "RyuuJi Soft",
  "description": "悬浮在对象上按 P 打开按类型区分的预览弹窗（已适配虚拟化列表的光标命中）。",
  "type": "css+js",
  "api_version": "3.2.0",
  "permissions": ["items:read", "dom", "objects:preview"],
  "entrypoints": { "css": "preview.css", "js": "preview.js" }
}
```

| 字段 | 必填 | 说明 |
|---|---|---|
| `id` | 是 | Mod 唯一标识（目录名须一致；仅限安全字符，导入时校验防目录逃逸） |
| `name` | 是 | 显示名 |
| `version` | 是 | Mod 自身版本 |
| `author` | 是 | 作者 |
| `description` | 是 | 一句话说明（启用确认弹窗展示） |
| `type` | 是 | `css`（纯样式）/ `theme`（主题包）/ `css+js`（带脚本） |
| `entrypoints` | 是 | 入口文件：`css?` / `js?` / `theme?`（按 type 提供对应入口） |
| `api_version` | 否 | 针对的 Mod API 版本（当前 3.2.0）；不声明则跳过版本协商 |
| `permissions` | 否 | 权限声明列表（见 §15.2）；未声明不限、空数组 `[]` 则经 createScope 的调用无任何权限 |
| `min_app_version` / `max_app_version` | 否 | 兼容的宿主版本区间（边界值本身兼容，即 min/max 均为 inclusive；超出由后端标记不兼容） |
| `events` | 否 | Mod 间通信事件约定：`exports`（会发出的事件名）/ `imports`（会监听的事件名） |
| `dependencies` | 否 | 依赖的其他 mod（modId → 语义版本表达式），加载时校验已启用 mod 是否满足 |
| `contributes` | 否 | 宿主 UI 贡献点声明（菜单、路由、状态栏、设置页、快捷键、后台任务等）；当前仅作声明保留，宿主尚无消费方，实际 UI 贡献走 `createPanel` / `createToolbarButton` / `registerItemSlot` 等 API |

### 15.2 api_version 兼容规则（当前 3.2.0）

协商在前端 `modApi.ts` 注入前完成，规则为**只告警、从不阻断**：

- 未声明 `api_version`：跳过检查；
- 主版本不一致：判定不兼容，toast 提示「API 主版本不兼容」；
- 次版本高于宿主：提示「部分功能可能不可用」；
- 其余（同主次或更低）：静默兼容（纯增量原则，如 3.1.0 Mod 在 3.2.0 宿主上完全可用）。

### 15.3 权限清单（17 种）

权限声明**不是安全沙箱边界**：Mod JS 运行于应用主 realm，与宿主能力相同，可绕过本层直接调后端命令。权限的作用是面向用户的能力/意图标注（启用前 UI 展示）+ 对 `createScope` 调用的 API 误用防呆。安装/启用 Mod 前须确认来源可信。定义见 `src/types/mod.ts`：

| 权限 | 说明 |
|---|---|
| `items:read` | 调用 getItems() / onItemsChanged() |
| `items:write` | addItem() / removeItem() / setItemTags() / toggleFavorite() |
| `tags:read` | getTags() / onTagsChanged() |
| `tags:write` | addTag() / updateTag() / removeTag() |
| `cabinets:read` | getCabinets() / onCabinetsChanged() |
| `cabinets:write` | addCabinet() / updateCabinet() / removeCabinet() / 对象入柜出柜 |
| `launch` | launchItem() 启动对象 |
| `storage` | mod 专属 localStorage 空间 |
| `dom` | 操作 DOM 结构 |
| `theme` | 读写 CSS 变量（setThemeVariable） |
| `fs:read` | 读取 mod 自身目录内文件 |
| `fs:write` | 写入 mod 自身目录内文件 |
| `net` | 网络访问（net.fetch） |
| `events:emit` | 发送 mod 间事件 |
| `events:receive` | 接收 mod 间事件 |
| `objects:preview` | 读取被管理对象的预览信息和资源 URL |
| `data` | mod 专属数据库存储 |

### 15.4 常用 API 概览

Mod JS 入口内调用 `createScope(__MOD_ID__)` 获取专属作用域（`__MOD_ID__` 由宿主注入）。常用面（完整定义见 `src/lib/modApi.ts`）：

- **数据读写**：`getItems` / `getTags` / `getTagRelations` / `getCabinets`，及对应的写入与批量方法（`addItem` / `setItemTags` / `toggleFavorite` / 文件柜 CRUD 与批量入出柜等）；
- **变更事件**：`onItemsChanged` / `onTagsChanged` / `onCabinetsChanged` / `onCabinetItemsChanged` / `onSelectionChanged` / `onSearchInput` / `onItemLaunched`，均返回取消订阅函数；
- **UI 贡献**：`createPanel`（侧栏/浮动面板）、`createToolbarButton`（工具栏按钮）、`registerItemSlot`（卡片与列表行 header/actions/footer 三插槽）、`ui`（Mod UI Kit）、`notify`（Toast）；
- **对象预览**：`preview.*`（读取预览信息与资源 URL，配合 `objects:preview` 权限）；
- **网络**：`net.fetch(url, init?)`——经 Rust 后端代理绕开 WebView CORS，返回标准 Fetch Response；仅 http/https，SSRF 拦截（见 §十四）；
- **文件与存储**：`fs.*`（限 mod 自身目录）、`storage`（KV）、`data`（数据库）；
- **主题变量**：`getThemeVariable` / `setThemeVariable` / `getThemeId` / `onThemeChange`；
- **生命周期**：`onLifecycle(type, cb)`（启用/禁用等回调）；
- **Mod 间事件**：`events.*`（按 manifest `events` 约定收发）。

### 15.5 data-region 全集（主题定位锚点）

宿主在关键区域根节点上设置了稳定的 `data-region` 属性，主题 CSS 应以 `[data-region="..."]` 选择器定位，而非依赖类名或 DOM 层级：

| data-region | 位置 | 说明 |
|---|---|---|
| `root` | 应用最外层容器 | 全局背景、字体基线 |
| `titlebar` | 顶部自绘窗口栏 | 主题化窗口栏（`decorations: false`） |
| `app-body` | 窗口栏之下的主体容器 | 包覆侧栏与主区 |
| `sidebar` | 左侧栏整体 | 标签/文件柜/最近使用 |
| `sidebar-nav` | 侧栏导航区 | 集合入口列表 |
| `sidebar-panels` | 侧栏面板区 | Mod 面板宿主 |
| `searchbar` | 顶部搜索/工具栏 | 搜索框、排序、视图切换 |
| `main` | 主视图区 | 对象网格/列表所在区域 |
| `filterbar` | 控制/筛选合并行 | 搜索范围/排序/视图切换/类型筛选 chips/导入按钮 |
| `tagfilterbar` | 主视图顶部标签筛选条 | 标签筛选 chips 单行横向滚动（仅全部项目视图且有标签时渲染） |
| `statusbar` | 底部状态栏 | 可见数量/范围/已选/排序 |
| `item-grid-inner` | 网格内部容器 | 虚拟化网格内容层 |
| `bg-decoration` | 背景装饰层 | 主题背景动画/渐变挂点（z-index 最低） |
| `workspace-skeleton` | 骨架屏 | 加载占位（reduced-motion 下静止） |

### 15.6 主题 theme.json 结构

主题是单个 JSON 文件（自定义主题放 `Plugins_Theme/`，或经设置页导入）。实例为 `ExampleTheme/SkyCloudTheme/theme.json`（版本 2.1.0）：

| 字段 | 说明 |
|---|---|
| `id` / `name` / `author` / `version` | 主题标识与元信息；`id` 全局唯一（推荐 uuid），不得使用保留清单（14 套内置 uuid + 全部停用字符串 id，见 `theme_loader.rs` 的 `RESERVED_THEME_IDS` 与 [THEME_GUIDE.md](./THEME_GUIDE.md)） |
| `isPreset` | 是否内置预设（自定义主题固定 `false`） |
| `variables` | 扁平 CSS 变量表（颜色/字体/间距/圆角/阴影/z-index 等全量 token，缺省项由宿主默认值补齐） |
| `tokens` | 分层 token：`primitive`（原始色板）→ `semantic`（语义层）→ `component`（组件层）→ `motion` / `layout` |
| `components` | 组件级覆盖（如 `itemCard` / `searchBar` 的背景与边框） |
| `variants` | 主题变体：每个变体可覆盖部分 `variables` 并附加 `css`（如 SkyCloud 的「静止云层」变体关闭动画） |
| `css` | 自定义 CSS 文本；非内置主题会经消毒（去 `@import`、中和远程 `url()`、放行 asset/ipc 协议） |

内置主题（`src/themes/`）为「配色家族 × 亮/暗模式」模型：4 个家族（霜靛 / 藤色 / 樱花 / 素墨）注册于 `src/themes/index.ts` 的 `THEME_FAMILIES`，每个家族声明亮、暗两个具体主题 id。**主题唯一标识为固定 uuid**，与显示名、家族、功能语义完全解耦；显示名是面向用户的自由文本，身份识别只认 uuid。4 个家族共 8 套：霜靛亮色保存在 `src/themes/sakura.ts`，其余由 `src/themes/ryuuji.ts` 工厂生成。每套主题定义自己的纸面冷暖、文字墨色、强调色和 10 个标签色位；同一色位跨主题保持分类色相。字号、间距、圆角、阴影和动效令牌由 `src/themes/shapeLang.ts` 提供；z 层级、拖拽、标签透明度、边框与面板规格等壳层共享令牌统一来自 `src/themes/chromeTokens.ts`。

**亮/暗模式开关**：外观模式（亮色 / 暗色 / 跟随系统）独立于主题，偏好持久化于 localStorage（`taglauncher.color-mode`，单一来源 `src/lib/colorMode.ts`）；`useTheme` 监听偏好与系统亮暗变化，把当前内置家族解析到对应模式的具体主题并持久化。自定义 / Mod 主题自带固定配色方案，外观模式仅作用于内置家族（窗口栏快捷开关对内置家族以外的主题禁用）。**造型语言由主题自身声明**（`ThemeDefinition.lang`），随主题生效——`lib/theme.ts` 的 `applyShapeLang` 在每次 `applyTheme` 时按主题声明写入 `data-shape` / `data-scheme`（`index.css` 据此渲染装饰签名：A 的浮层顶唇、B 的丝印字距/切角/倒角高光/双线内框，纹样仅作点缀）。自定义主题建议以 `toExportableTheme` 导出格式为准，或直接从示例主题改起。

### 15.7 安全说明：CSP 与 assetProtocol 的有意取舍

`src-tauri/tauri.conf.json` 中两处看似宽松的配置是**有意取舍**，而非疏漏：

- **CSP 保留 `script-src 'unsafe-inline'`**：Mod JS 经内联 `<script>` 注入执行（`src/lib/modRuntime.ts`），去掉 `unsafe-inline` 会破坏整个 Mod 体系。在「Mod 属可信扩展」的信任模型下（见 §十四），这是可接受的；CSP 其余条目（`default-src 'self'`、`object-src 'none'`、`frame-src 'none'` 等）仍作为纵深防御保留。
- **`assetProtocol.scope: ["**"]`**：对象预览需要读取任意磁盘路径的图片/音频/图标（文件管理器核心功能），故 asset 协议不限定目录范围。该能力仅用于本地资源加载，不开放网络来源。
- **`dangerousDisableAssetCspModification: ["script-src", "style-src"]`**：默认情况下 Tauri 会把 CSP 合并进 asset 协议响应，使 `asset:` 来源的脚本/样式被 CSP 阻断；Mod 主题包与预览资源需要经 asset 协议加载样式/脚本，故对这两项豁免。豁免仅限 asset 协议响应头，主文档 CSP 不受影响。




---

## 十六、演示模式与自动截图（src/demo/）

演示模式让应用**无需 Rust 后端即可在浏览器中完整运行**，用于功能演示、UI 走查与自动截图；业务不触碰真实文件系统与网络，但 UI 表现与真实应用一致。

### 16.1 原理

- `vite --mode demo` 时 `vite.config.ts` 用 `resolve.alias` 把 5 个 Tauri 模块（`api/core`、`api/window`、`api/webview`、`plugin-dialog`、`plugin-shell`）替换为 `src/demo/tauri/` 下的浏览器内替身，前端代码零改动。
- `src/demo/backend.ts` 是内存演示后端，覆盖 `lib/db.ts` 全部命令：数据读写、标签 DAG（含成环检测）、文件柜、设置、AI 打标建议、云同步、更新检查、Mod 管理等，并带模拟 IPC 延迟让加载态可见。页面刷新后数据重置。
- `src/demo/data.ts` 是演示数据集：11 个对象覆盖 7 种类型（folder/image/audio/video/exe/bat/ps1），模拟知名软件/游戏/音乐/影片/图片（如 VS Code、原神、周杰伦专辑、星际穿越），全部挂匹配标签；标签构成 DAG（如 娱乐⊃音乐⊃华语流行）；含 2 个文件柜与 1 个失效对象（演示找回流程）。
- `src/demo/assets.ts` 把虚构路径确定性地生成为内联 SVG data URL（缩略图/专辑封面/视频首帧占位）；音频路径喂给 `<audio>` 的是生成的静音 WAV，保证播放器正常加载。仓库不含任何第三方版权素材。

### 16.2 用法

```bash
npm run demo        # 浏览器打开 http://127.0.0.1:3456 即完整应用
npm run demo:shots  # 自动截图：功能巡演 + 全部内置主题主要页面
```

`scripts/demo-screenshots.mjs` 启动 demo 服务器后用 Playwright 驱动真实 UI 交互（搜索/拼音、标签筛选、文件柜、命令面板、快速预览、右键菜单、标签编辑器、框选批量、图谱、设置各区块、AI 打标、快捷键、失效找回）——功能截图以**霜靛（A1 家族）主题全覆盖**；再遍历全部 4 个内置配色家族各截一张主界面并列对比。

**产物边界**：截图输出到 `screenshots/`（已 gitignore，不上云）；工具本身（`src/demo/` + 脚本）随仓库分发，clone 后 `npm i && npx playwright install chromium` 即可复现同一套截图。可选参数：`--out <目录>`、`--port <端口>`。

---

## 十七、CLI / TUI 与 AI 集成

应用级 AI 集成：随安装包附带 `tl` 命令行（与 GUI 共享同一 SQLite 实库），AI 客户端与终端脚本可原生驱动本应用。

### 17.1 tl 命令行

- **分发**：`tl.exe` 以 Tauri `externalBin` sidecar 形式打进安装包并落入主程序同级目录；便携版 zip 同样附带。sidecar 构建由 `scripts/prepare-cli-bin.mjs` 完成（pack/CI 已接线）；`node scripts/prepare-cli-bin.mjs --placeholder` 在首次编译前只创建占位文件（tauri-build 会校验 externalBin 存在，全新克隆缺它会编译失败，dev.bat/setup.bat/CI 已接线）。
- **数据库定位**：与 GUI 同一套解析——exe 旁 `datapath.json` 重定向优先，否则 `%LOCALAPPDATA%\TagLauncher\Save\taglauncher.db`（`src-tauri/src/cli/mod.rs`）。数据库不存在时拒绝静默新建并提示先运行主程序。
- **并发**：WAL 模式下与 GUI 并发安全；两边同时写时后到者最多排队等待 5 秒，超时报「database is locked」且不触发损坏自愈；CLI 的写操作由 GUI 的 data_sync 线程经 `PRAGMA data_version` 检测（主窗可见时 100ms 一轮，隐藏时 2s，获焦/唤出立即检测），广播 `data-changed`（origin=external）后各数据 hook 自动重载；本应用自身提交以 origin=app 广播，主窗忽略。只读第二连接 `Database::read_conn()` 按需打开，供检测与快速窗使用。
- **快速搜索窗（阶段②）**：`src-tauri/src/quick.rs` + `quick.html`/`src/quick/`（Vite 第二入口）。热键动作 `open_quick`（设置键 `hotkey.open_quick`，默认空）绑定即在启动后 1.5s 预创建隐藏窗口 `quick`（无边框、置顶、不进任务栏，能力文件 `capabilities/quick.json`），清除即销毁；主窗销毁时一并销毁。唤出：定位到鼠标所在显示器工作区 → show → focus → 发 `quick-shown {t0Ms}`；失焦/CloseRequested 只隐藏。搜索走 `quick_search`（与主窗同一 Rust 索引，只回传前 50 条对象，前端不加载全量）；快速窗监听任意来源的 `data-changed` 重新查询；它的写入（打标签、启动）发 `window-data-written {source, itemIds, tagsChanged}`，主窗按 ID 用 `get_items_by_ids` 增量刷新。主题经 `taglauncher.theme_snapshot`（localStorage，applyTheme 末尾写入）跟随，不跑 useTheme。「在主窗定位」由 `quick_locate_in_main` 显示主窗并发 `quick-locate {id}`，主窗 `useQuickLocate` 清空筛选后选中滚动。结果行只给前 20 条取图标（`ItemVisualIcon`，与主窗同一缓存与 `get_item_visual`），其余行只画类型图标、不发 IPC。快速窗隐藏满 5 分钟仍未唤出时，经 `with_webview` 取 `ICoreWebView2_19` 把 `MemoryUsageTargetLevel` 设为 Low（WebView2 Runtime ≥ 114；拿不到接口只记日志），唤出时先恢复 Normal 再 show；每次隐藏/唤出递增代号，作废旧计时。切换成功后给快速窗发 `quick-memory-level {level, atMs}`（记入 `__tlQuickPerf.memory`）；debug 构建可用 `TAGLAUNCHER_E2E_QUICK_LOW_MS` 缩短等待（E-QUICK-MEM-01）。不用 TrySuspend：恢复慢，与唤出 ≤ 80ms 冲突。快速窗选项（设置页「桌面驻留 → 快速搜索窗」，命令 `set_quick_options`，键 `quick.hide_on_blur` / `quick.keep_input`（默认 1，只有 "0" 关闭）/ `quick.monitor`（`cursor` 默认、`main`），`DesktopSettings.quick` 回传）：失焦不隐藏时只由 Esc / 处理完 / 再按热键收起；`quick-shown` 带 `keepInput`，为 false 时前端清空输入；`main` 时定位到主窗所在显示器（取不到退回鼠标所在）。D-RES-07 真实热键 + 前台切换验证前两项；显示器选项 runner 只有一块屏，无法自动区分。
- **钉住视图 / 边缘抽屉（F-PIN）**：`src-tauri/src/pin.rs` + `src/quick/PinView.tsx`、`pinModel.ts`，设置 `src/components/PinSettingsSection.tsx`。不新建 WebView：它是 quick 窗口的第二个「表面」（Search / Pin，事件 `pin-surface {surface, settings, drawer}`，前端设 `html[data-surface]`）；`quick::show` 切到 Search，`quick::hide` 在钉住开启时回到 Pin（`pin::restore`）。设置键 `pin.enabled`（默认关）/ `pin.source`（`tag:<id>` / `cabinet:<id>`）/ `pin.mode`（float / drawer）/ `pin.edge`（默认 right）/ `pin.topmost`（默认开），位置 `pin.float_rect`（物理左上 + 逻辑宽高）、`pin.drawer_monitor` + `pin.drawer_offset`（显示器名 + 上下比例）。命令 `get_pin_settings` / `set_pin_settings`（开启须有效来源）/ `pin_state` / `pin_items`（柜走 `get_cabinet_items(.., include_children=true)`，标签走 `expand_with_descendants`，排序同 `sort_like_cabinet`，截断 500）/ `pin_expand` / `pin_collapse` / `pin_diag`。抽屉收起 = quick 窗口隐藏，贴工作区边缘显示原生把手 `pin_strip.rs`（4 逻辑 px、不小于 3 物理 px 的 WS_POPUP 置顶条，TOOLWINDOW|NOACTIVATE|LAYERED，颜色取主题 `--accent`，经 `pin_handle_color`；不用 WebView 缩窄——CI 实测 WebView2 视口有最小宽度，极窄时收不到可靠悬停）；系统 `TrackMouseEvent(TME_HOVER, 120ms)` 判定停留（或点击）后滑出：quick 窗口从面板宽 1/4 起，SetWindowPos（SWP_NOACTIVATE）约 240ms、按时间插值（约 16ms 一帧）的宽度动画，每帧同步 WebView 边界；mouseleave 400ms 或失焦收回。无轮询、无输入钩子：仅抽屉模式在主线程装 `SetWinEventHook(EVENT_SYSTEM_FOREGROUND, OUTOFCONTEXT|SKIPOWNPROCESS)`——前台在抽屉所在显示器全屏时隐藏把手，展开前再判一次全屏；另装只订阅本进程的 `EVENT_SYSTEM_MOVESIZEEND`，拖动松手时吸附到最近显示器左/右边并记位置。已知限制：同一窗口原地进入全屏（如浏览器 F11）不产生前台事件，把手可能仍在，但碰边不会展开。`data_sync` 不把收起的把手算作可见窗口（不提高轮询频率）。托盘菜单项 `tray-pin`（选了来源才出现）。关闭钉住且快速搜索未开时销毁 quick 窗口。E2E：E-PIN-01..04、E-PERF-PIN（5k 库常驻内存增量 ≤60MB、浮动/抽屉收起各静置 120s 空闲 CPU ≤ 单核 1%，release 作业也跑）、D-PIN-01..04（真实鼠标碰边、划过不弹、离开收回、全屏不弹、拖动换边与重启记忆、托盘开关）。
- **右键菜单收纳（阶段③）**：`src-tauri/src/shell_integration.rs` + `collect.rs`，快速窗 `src/quick/QuickCollect.tsx`，规划逻辑 `src/lib/collect.ts`。设置 → 桌面驻留 →「资源管理器」开关，默认关闭。开启后写入 HKCU 的经典动词 `Software\Classes\{*, Directory, Directory\Background}\shell\TagLauncher.Collect`（「用 TagLauncher 收纳…」，`MultiSelectModel=Player`，命令 `"exe" --collect "%1"`，空白处用 `%V`），另在 `%APPDATA%\Microsoft\Windows\SendTo` 放「用 TagLauncher 收纳.lnk」。经典动词在 Win11 的「显示更多选项」里（一级菜单见下一条）。关闭时全部删除；`tag-launcher.exe --shell-integration remove` 可从命令行清理（`add` 从命令行注册，供安装后脚本与 CI 用）；NSIS 卸载钩子（非更新模式）删除这 3 个键和快捷方式。注册状态以注册表为准，不存设置；便携版挪位后提示「修复为当前位置」。调用链：`--collect` 启动的首个实例在后台启动，不显示主窗；之后的进程把参数转给主实例：`--collect` 启动在建 Tauri 运行时之前就按单实例插件的窗口类名与数据格式直接发 WM_COPYDATA 并退出（`collect_forward.rs`，多选 50 项时省掉 50 次运行时初始化），找不到主实例的消息窗口时才走插件。`collect::submit` 只把参数当路径数据处理（去引号，要求是存在的绝对路径，不区分大小写去重，上限 1000）。静默 400ms 后合并成一个会话再弹快速窗，所以多选只弹一次；第二实例启动时调用 `AllowSetForegroundWindow(ASFW_ANY)` 把资源管理器传给它的前台权让给主实例，快速窗才能真正到前台；会话进行中又来的路径并入同一会话。快速窗选动作：打标签（可多选）、放入普通文件柜（关联柜不列出）、仅导入。含文件夹时选导入方式，与主窗导入对话框同义，夹内内容 hide_from_all。全部动作都是一次 `add_items` + 导入上下文：既有项追加标签或叠加柜归属。写后发 `window-data-written`，主窗按 ID 增量刷新；data_sync 照常广播 `data-changed`。「记住本次选择」存入 `collect.remember`，下次直接执行，结果条和设置里都可以改回每次询问；记住的标签或文件柜被删后，这条记忆失效，回到询问。快速搜索没开时，收纳完销毁快速窗，不常驻。
- **Win11 一级右键菜单（实验，默认关闭）**：`src-tauri/src/win11_menu.rs` + `shell-ext/win11-menu/`（C++ `IExplorerCommand` 进程外 COM `tl_menu.dll` 与稀疏包清单模板），构建 `scripts/prepare-win11-menu.mjs`（MSVC + makeappx，产物 `src-tauri/win11-menu/`，经 `bundle.resources` 落到 `<程序目录>\win11-menu\`；`--placeholder` 只放 0 字节占位，程序视为「此构建未附带」）。开启时 `Add-AppxPackage -Path …\TagLauncher.ShellMenu.msix -ExternalLocation <程序目录> -AllowUnsigned`：Publisher 末尾是 Unsigned OID（`OID.2.25.311729368913984317654407730594956997722=1`），不签名、不导入证书、不改系统全局「经典菜单」注册表；CI 实测（`win11-menu-probe.yml`）Win11 26100/26200 在开发者模式关闭时可注册，Server 2022（20348）报 0x80073D2B，故要求 build ≥ 22000；**注册须管理员权限**：系统中无人注册时，非提权进程注册报 0x80073D19「an unsigned package cannot include Executable activations」（去掉 `Application@Executable` 也只是换成「not a valid unsigned package」），与微软文档「含可执行内容的未签名包须管理员安装」一致。故按令牌区分：已提权/UAC 关闭的管理员直接注册；UAC 受限的管理员经 `runas` 弹一次 UAC；标准用户账户通常不可用（设置页明示）。移除自己的注册无需提权；启动补注册只在不需弹 UAC 时进行。菜单 DLL 运行在带包标识的 dllhost 里：Invoke 经桌面 explorer 的 `IShellDispatch2::ShellExecute` 启动 `tag-launcher.exe --collect …`，TagLauncher 不继承包标识（直接 ShellExecute 会继承，且默认把 AppData 写虚拟化到 `Packages\…\LocalCache`，清单已用 desktop6 关闭虚拟化兜底）。设置存意图 `shell.win11_menu`，系统实际注册状态另查；NSIS 安装前钩子先卸包释放 DLL 锁（覆盖安装/升级），启动时意图为开且未注册或版本不符则后台补注册（意图为关时不起 PowerShell）。关闭、`--win11-menu remove`、`--shell-integration remove` 与 NSIS 卸载都会 `Remove-AppxPackage`：菜单即时消失，PackagedCom 键与 DLL 锁一并释放。与经典菜单独立，可同时开启。E2E：D-SHELL-06（注册 → explorer 新菜单第一层可见并可点 → 主实例收纳 → 重启补注册 → 关闭后无残留）、D-NSIS-01（安装目录带组件、覆盖安装时 DLL 不被占用、卸载后无包）。
- **其他收纳入口（阶段③）**：①热键 B「收纳资源管理器选中项」（动作 `collect_selection`，`src-tauri/src/explorer_selection.rs`）：热键回调先取前台窗口，在 STA 线程里经 IShellWindows 找到同一顶层窗口的资源管理器（Win11 多标签取可见标签；前台是桌面时用 `FindWindowSW(SWC_DESKTOP)`），读 `IFolderView2::GetSelection` 的文件系统路径；读不到时改收剪贴板里的文件，都没有则提示音。②拖入快速窗：快速窗听 webview 级原生拖放，松开即 `collect_submit`（搜索态开新会话，收纳态并入当前会话）；快速窗失焦即隐藏，所以从资源管理器拖动时先按快速搜索热键唤出再松开。③剪贴板：快速搜索窗唤出时读一次剪贴板（CF_HDROP，或一行一个的存在路径），有则显示「收纳剪贴板中的 N 项（Ctrl+Shift+V）」。三者都走 `collect::submit_now`：立即并入并弹出，不等 400ms 静默窗口；路径校验与右键参数相同。设置页注明右键菜单一次最多 100 项（Windows 对 Player 动词的限制，超出时菜单项不出现），更多用「发送到」或拖入，单次上限 1000。
- **应用内「复制文件」「打开方式…」**（`src-tauri/src/shell_clipboard.rs`）：复制文件把对象（多选为整个选中集，按文件ID重定位，丢失的跳过）以 CF_HDROP 写入剪贴板，附 `Preferred DropEffect=复制` 与纯文本路径；打开方式只对单个存在的文件显示，在独立 STA 线程调用 `SHOpenWithDialog(OAIF_ALLOW_REGISTRATION|OAIF_EXEC)`。
- **命令面**：`search` / `list` / `get` / `add` / `remove` / `launch`（id 或搜索词首命中）/ `tag list|add|set|clear` / `fav [--off]` / `cabinet list|items` / `stats` / `tui`。全局 `--json` 输出机器可读 JSON（脚本与 AI 消费）。实现：`src-tauri/src/bin/tl.rs`（clap derive）。

### 17.2 tl tui 终端界面

`tl tui` 进入 ratatui 单屏界面：挂载与桌面端完全同构的 `SearchIndex` 内存索引（支持中文拼音/首字母、英文容错、多词缩写、同义词扩展与布尔表达式实时过滤）并采用按需脏标记重绘（空闲零 CPU 占用），↑/↓/PgUp/PgDn 选择，Enter 启动，Ctrl+D 收藏切换（对齐 GUI），Esc/Ctrl+C 退出。实现：`src-tauri/src/cli/tui.rs`（ratatui + crossterm）。

### 17.3 AISkill

`skills/tag-launcher/SKILL.md` 面向通过 `tl` 命令行操作本应用的 AI：常用命令示例与行为准则（启动前确认、id 优先、标签整体替换、只读优先、失败重试节制），可被 Claude Code 等支持 Skills 的客户端直接装载。设置页「AI 自动打标 → 命令行」展示并允许复制 `tl.exe` 路径（`get_cli_integration_info` 命令；0 字节 sidecar 占位不算可用）。

### 17.4 IM 平台集成（可选扩展）

桥接进程经官方机器人通道接入 IM，回调调用 `tl --json`。飞书/钉钉可行，微信/QQ/网易popo 无合规官方通道不投入。

---

## 十八、常见开发任务

### 18.1 新增对象类型

1. 后端类型识别：`services/item_service.rs` 的 `detect_type`。
2. 数据库约束：新增迁移重建 `items.type` 的 CHECK（参照 `v020_text_type` / `v024_document_type`，按现有建表语句改写 CHECK 并保留索引与触发器；已入库对象若需改判，只更新原为 `exe` 且扩展名匹配的行）。
3. 前端类型映射：类型名、图标、筛选项。
4. 同步本手册与 `USER_GUIDE.md`。

### 18.2 调整搜索权重

入口在 `src-tauri/src/search/engine.rs`：`Scorer` 打分 2 为强命中（前缀 / 拼音 / 英文容错 / CJK 子串 / 严格），1 为弱命中（英文首字母缩写 / 连写子序列 / 备注）；`run` 按收藏置顶、同组内强命中先于弱命中分桶输出。调整语义后需同步对照语料（`scripts/search-corpus/gen-corpus.ts` 依赖已删除的旧实现，需从迁移前提交取回后运行，或直接修改 `search_corpus.json` 期望并说明原因），并跑 `cargo test --lib search`。

### 18.3 欢迎弹窗

- 组件 `src/components/WelcomeModal.tsx`：上手步骤 `STEPS`、赞助二维码 `src/assets/QRCode.png`、B 站链接 `BILIBILI_URL`，版本号经 `getAppVersion()` 获取。
- 「下次不再显示」由 `App.tsx` 写入 `localStorage` 键 `taglauncher.hide_welcome_modal`。

### 18.4 工作台排序、筛选与快捷键

- 纯函数 `src/lib/itemQuery.ts`（排序、类型筛选、键盘步进、点选/右键选择、路径复制格式、IME 判断），单测 `itemQuery.test.ts`。
- 状态在 `appStore`：`sortMode` / `typeFilter` / `showRecent`。
- 快捷键入口 `src/hooks/useWorkspaceHotkeys.ts`：IME 组字（`isComposing` / `Process`）跳过；Delete 不含 Backspace；Enter / 空格需已选中。
- 遮罩与层级 `src/lib/workspaceChrome.ts`：全屏弹层带 `data-workspace-overlay`，Mod 模态带 `data-mod-modal`；空格预览 `--z-quick-preview: 160`，不得盖住 Mod 模态。新增 z-index 变量不写入 Rust `REQUIRED_VARIABLES`，以免旧自定义主题校验失败。
- 选择 `SelectionCanvas.tsx`：单击替换、Ctrl 加选、Shift 范围；可见列表变化时修剪已选 id。

### 18.5 回归覆盖建议

自动化测试之外，改动涉及以下流程时建议手测：对象新增/删除/启动；标签与文件柜增删改及拖动排序；拖拽打标、归档、移出当前筛选与从库移除；搜索（中文、拼音、英文容错、同义词，输入法组字不误筛）；快捷键（方向键 / Home / End、Ctrl+C、Ctrl+D，Mod 模态下不穿透）；点选与右键菜单键盘操作；缩略图设置与回退；云同步备份与恢复（需真实 WebDAV 端点）及检查更新。
