// ============================================================================
// lib/db.ts — Tauri 命令封装层
// ============================================================================
// 将所有 Rust 后端命令封装为类型安全的 TypeScript 函数。
// 前端代码通过此模块与后端通信，而不是直接调用 invoke()。
//
// 设计意图：
// - 集中管理所有 IPC 调用，方便查找和维护
// - 提供类型推断，避免手写泛型参数
// - 如果将来更换后端（如 HTTP API），只需修改此文件
//
// 注意：invoke 的参数名必须与 Rust 函数的参数名完全一致（Tauri 按名称匹配）
// ============================================================================

import { invoke } from "@tauri-apps/api/core";
import type { Item, Tag, TagRelation, ItemWithTags, Cabinet } from "../types";

/**
 * 统一的 invoke 包装：捕获后端错误并抛出带命令名的可读错误，
 * 便于上层 toast 与日志定位。返回类型与 invoke 一致。
 */
async function invokeCmd<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(cmd, args);
  } catch (err) {
    throw new Error(`[${cmd}] ${err instanceof Error ? err.message : String(err)}`);
  }
}
import type { ModInfo, ModLoadError } from "../types/mod";
import type { CloseAction, DesktopSettings, HotkeyAction, LaunchMode, PinSettings, PinSource, PinViewState, QuickOptions } from "./desktopShortcut";
import type { SearchMode } from "../stores/appStore";
import type { SortMode, TypeFilter } from "./itemQuery";
import type {
  CustomThemesResult,
  ThemeDefinition,
  ThemeDirectoryInfo,
  ThemeExportPayload,
  ThemeInstallResult,
} from "../types/theme";

// ---- 项目操作 ----

/** 获取所有项目及标签，按收藏→最近使用→名称排序；可按需省略自动图标。 */
export async function getItems(includeVisuals = true): Promise<ItemWithTags[]> {
  return invokeCmd("get_items", { includeVisuals });
}

export interface ReconcileSummary {
  changed: boolean;
  marked_missing: number;
  relocated: number;
  cleared: number;
  healed?: number;
  elapsed_ms: number;
}

/** 触发对账（失效检测/移动重命名重定位）。wait=true 同步跑完返回摘要；
 *  默认经 reconcile_runtime 调度（60s 节流、防重入），有写入时另发 items-reconciled。 */
export function reconcileItems(opts?: { force?: boolean; wait?: boolean }): Promise<ReconcileSummary> {
  return invokeCmd("reconcile_items", { force: opts?.force, wait: opts?.wait });
}

export interface ItemVisual {
  path: string;
  icon_path: string | null;
}

/** 读取已登记对象的自动图标，返回路径供调用方核对请求仍属于当前对象。 */
export async function getItemVisual(id: number): Promise<ItemVisual> {
  return invokeCmd("get_item_visual", { id });
}

/** 手动刷新时清除图标失败标记（.none 负缓存），下一次取图立即重试。 */
export async function clearIconNoneMarkers(): Promise<void> {
  return invokeCmd("clear_icon_none_markers");
}

/** 获取单个项目（含标签信息和自动图标） */
export async function getItem(id: number): Promise<ItemWithTags> {
  return invokeCmd("get_item", { id });
}

/** 批量获取指定项目及标签，自动图标默认开启。 */
export async function getItemsByIds(ids: number[], includeVisuals = true): Promise<ItemWithTags[]> {
  return invokeCmd("get_items_by_ids", { ids, includeVisuals });
}

/** 主窗取页：后端从内存索引按 ID 组装（不含自动图标），按请求顺序返回，已不存在的略去。
 *  warm=true：只放行卡片直接显示的路径（可视页、邻页预取、空闲补齐都应传 true）。 */
export async function getItemsPage(ids: number[], warm = false): Promise<ItemWithTags[]> {
  return invokeCmd("get_items_page", { ids, warm });
}

/** 添加项目，传入文件/文件夹的完整路径，后端自动检测类型 */
export async function addItem(path: string): Promise<Item> {
  return invokeCmd("add_item", { path });
}

export interface AddItemsResult {
  items: Item[];
  failed: Array<{ path: string; error: string }>;
  /** 本批实际新建记录数（items 中其余为命中既有记录的合并/重定位） */
  createdCount: number;
}

export interface AddItemsContext {
  hideFromAllPaths?: string[];
  cabinetId?: number | null;
  tagIds?: number[];
}

/** 批量添加项目，单条失败不会阻断整批导入 */
export async function addItems(paths: string[], context?: AddItemsContext): Promise<AddItemsResult> {
  return invokeCmd("add_items", { paths, context: context ?? null });
}

/** 删除项目（关联的标签记录会级联删除） */
export async function removeItem(id: number): Promise<void> {
  return invokeCmd("remove_item", { id });
}

/** 批量删除项目（后端单条 IN 语句，原子） */
export async function removeItems(ids: number[]): Promise<void> {
  return invokeCmd("remove_items", { ids });
}

export interface RemoveFileFailure {
  id: number;
  path: string;
  error: string;
}

export interface RemoveItemsAndFilesResult {
  removedIds: number[];
  failed: RemoveFileFailure[];
}

/** 将源文件移到回收站后再出库；回收站失败的条目会留在库里。 */
export async function removeItemsAndFiles(ids: number[]): Promise<RemoveItemsAndFilesResult> {
  return invokeCmd("remove_items_and_files", { ids });
}

export interface ImportPathClass {
  files: string[];
  folders: string[];
}

export interface ExpandFolderImportResult {
  paths: string[];
  truncated: boolean;
}

/** 导入前区分文件与文件夹。 */
export async function classifyImportPaths(paths: string[]): Promise<ImportPathClass> {
  return invokeCmd("classify_import_paths", { paths });
}

export interface FolderWatchStatus {
  masterEnabled: boolean;
  activeCount: number;
  watchedItemIds: number[];
}

/** 读取文件夹监视总闸、实际监视数、对象开关。 */
export async function getFolderWatchStatus(): Promise<FolderWatchStatus> {
  return invokeCmd("get_folder_watch_status");
}

/** 总闸：关掉后所有根停止补扫，对象勾选保留。 */
export async function setFolderWatchMaster(enabled: boolean): Promise<FolderWatchStatus> {
  return invokeCmd("set_folder_watch_master", { enabled });
}

/** 忽略名单（不再追踪的路径）；给定 under 时只列该监视目录之下的项。 */
export async function listIgnoredPaths(under?: string): Promise<string[]> {
  return invokeCmd("list_ignored_paths", { under: under ?? null });
}

/** 恢复追踪：移出忽略名单，随后补扫重新导入。 */
export async function restoreIgnoredPaths(paths: string[]): Promise<void> {
  return invokeCmd("restore_ignored_paths", { paths });
}

/** 在文件夹对象上打开或关闭监视（默认关）。 */
export async function setFolderWatch(itemId: number, enabled: boolean): Promise<FolderWatchStatus> {
  return invokeCmd("set_folder_watch", { itemId, enabled });
}

/** 把文件夹递归展开为文件路径；已是文件的项原样保留。 */
export async function expandFolderImport(paths: string[]): Promise<ExpandFolderImportResult> {
  return invokeCmd("expand_folder_import", { paths });
}

/** 批量设置多个对象的标签（后端整批一个事务，原子） */
export async function setManyItemTags(
  changes: Array<{ itemId: number; tagIds: number[] }>,
): Promise<void> {
  return invokeCmd("set_many_item_tags", { changes });
}

/** 设置项目缩略图路径（传 null 可清除） */
export async function updateItemIcon(itemId: number, iconPath: string | null): Promise<void> {
  return invokeCmd("update_item_icon", { itemId, iconPath });
}

// ---- 标签操作 ----

/** 获取所有标签，按名称排序 */
export async function getTags(): Promise<Tag[]> {
  return invokeCmd("get_tags");
}

/** 新建标签，返回含自增 ID 的 Tag 对象 */
export async function addTag(name: string, color: string): Promise<Tag> {
  return invokeCmd("add_tag", { name, color });
}

/** 更新标签的名称和颜色 */
export async function updateTag(id: number, name: string, color: string): Promise<void> {
  return invokeCmd("update_tag", { id, name, color });
}

/** 官方主题切家族：单事务批量只改标签/文件柜 color，禁止 N 次 update_tag。 */
export async function recolorTagsAndCabinets(
  tags: { id: number; color: string }[],
  cabinets: { id: number; color: string }[],
): Promise<void> {
  return invokeCmd("recolor_tags_and_cabinets", { tags, cabinets });
}

/** 删除标签 */
export async function removeTag(id: number): Promise<void> {
  return invokeCmd("remove_tag", { id });
}

/** 按给定顺序写入标签的侧栏手动顺序 */
export async function reorderTags(ids: number[]): Promise<void> {
  return invokeCmd("reorder_tags", { ids });
}

/** 设置项目的标签列表（全量替换：先删除所有旧标签，再插入新标签） */
export async function setItemTags(itemId: number, tagIds: number[]): Promise<void> {
  return invokeCmd("set_item_tags", { itemId, tagIds });
}

// ---- 标签层级关系（DAG，多继承） ----

/** 获取所有父子关系边 */
export async function getTagRelations(): Promise<TagRelation[]> {
  return invokeCmd("get_tag_relations");
}

/** 新增父子关系（后端会拒绝自环/成环关系，抛出错误） */
export async function addTagRelation(parentId: number, childId: number): Promise<void> {
  return invokeCmd("add_tag_relation", { parentId, childId });
}

/**
 * 拖动改层级（F14）：把 child 从 fromParentId 挪到 toParentId（一个事务）。
 * from=null 为加边（多父）；to=null 为移到顶层（只删 from 边）。成环 / 自环 / 原边已不存在时抛错且不改任何边。
 */
export async function moveTagParent(childId: number, fromParentId: number | null, toParentId: number | null): Promise<void> {
  return invokeCmd("move_tag_parent", { childId, fromParentId, toParentId });
}

/** 删除父子关系 */
export async function removeTagRelation(parentId: number, childId: number): Promise<void> {
  return invokeCmd("remove_tag_relation", { parentId, childId });
}

// ---- 搜索 ----

/** 后端搜索（保留路径：主界面使用前端内存搜索；此后端 FTS5 能力为有意保留的
 *  声明边界，见开发手册「items_fts（FTS5 全文搜索虚拟表）」。契约测试据此保留本封装，勿删。） */
export async function searchItems(
  query: string,
  tagIds: number[],
  includeDescendants = true,
): Promise<ItemWithTags[]> {
  return invokeCmd("search_items", { query, tagIds, includeDescendants });
}

export interface QuickSearchHit {
  id: number;
  name: string;
  path: string;
  type: ItemWithTags["type"];
  iconPath?: string | null;
  autoIconPath?: string | null;
  isFavorite: boolean;
  isMissing: boolean;
  alias?: string | null;
  tags: Array<{ id: number; name: string; color: string }>;
}

export interface QuickSearchResult {
  /** 命中总数（items 只含前 limit 条） */
  total: number;
  /** 索引中的对象总数 */
  indexed: number;
  items: ItemWithTags[];
  /** 后端本命令耗时（毫秒，始终采集；演示桩可缺省） */
  rustMs?: number;
  rustSearchMs?: number;
  rustAssembleMs?: number;
}

function hydrateQuickHit(row: QuickSearchHit | ItemWithTags): ItemWithTags {
  if ("created_at" in row && "is_favorite" in row) {
    return row as ItemWithTags;
  }
  const hit = row as QuickSearchHit;
  return {
    id: hit.id,
    name: hit.name,
    path: hit.path,
    type: hit.type,
    icon_path: hit.iconPath ?? null,
    auto_icon_path: hit.autoIconPath ?? null,
    created_at: "",
    last_used_at: undefined,
    is_favorite: hit.isFavorite,
    is_missing: hit.isMissing,
    note: null,
    fs_created_at: null,
    fs_modified_at: null,
    hide_from_all: false,
    alias: hit.alias ?? null,
    tags: hit.tags.map((t) => ({ id: t.id, name: t.name, color: t.color, sort_order: 0 })),
  };
}

/** 快速窗搜索：只取前 limit（默认 50）条；空查询 = 默认排序（收藏 → 最近使用 → 名称）的前若干项 */
export async function quickSearch(args: { query: string; mode: SearchMode; hideMissing: boolean; limit?: number }): Promise<QuickSearchResult> {
  const raw = await invokeCmd("quick_search", {
    query: args.query,
    mode: args.mode,
    hideMissing: args.hideMissing,
    limit: args.limit ?? 50,
  }) as Omit<QuickSearchResult, "items"> & { items: Array<QuickSearchHit | ItemWithTags> };
  return { ...raw, items: raw.items.map(hydrateQuickHit) };
}

export interface SearchIndexStats {
  entries: number;
  builds: number;
  lastBuildMs: number;
  lastBuildNewTexts: number;
  cachedTexts: number;
  approxBytes: number;
}

/** 预建后端搜索索引（主窗首屏加载后调用），第一次搜索不承担建索引耗时 */
export async function searchWarm(): Promise<SearchIndexStats> {
  return invokeCmd("search_warm");
}

/** 后端搜索索引统计（诊断 / E2E） */
export async function searchIndexStats(): Promise<SearchIndexStats> {
  return invokeCmd("search_index_stats");
}

// ---- 主窗视图（分页：后端给全部 ID，数据按可视区间取） ----

export interface ViewQueryArgs {
  scope: "all" | "favorites" | "recent" | "cabinet";
  cabinetId?: number | null;
  /** 父柜视图「仅本柜」；缺省 = 本柜 ∪ 全部子孙柜（F16） */
  cabinetOnlySelf?: boolean;
  /** 每个正选标签的命中集合（直接标签 = 仅自身；后代模式 = 自身 ∪ 后代） */
  selectedGroups: number[][];
  excludedGroups: number[][];
  typeFilter: TypeFilter;
  hideMissing: boolean;
  sortMode: SortMode;
  showNestedContents: boolean;
  libraryBrowseRoot: string | null;
  libraryBrowseDir: string | null;
  cabinetDir: string | null;
  cabinetFlat: boolean;
  query: string;
  mode: SearchMode;
  /** 显式重排点：重拍 smart 排序的冻结键 */
  refreeze: boolean;
}

export interface ViewQueryResult {
  ids: number[];
  browseDir: string | null;
  libraryTotal: number;
  /** 首页对象（与 get_items_page 可视页同形、至多 50 条）；缺省时仍按页取 */
  items?: ItemWithTags[];
}

/** 主窗当前视图的全部 ID（已筛选排序；搜索时为命中顺序）。 */
export async function viewQuery(args: ViewQueryArgs): Promise<ViewQueryResult> {
  return (await invokeCmd("view_query", { args })) as ViewQueryResult;
}

/** 主窗 typeahead：与 viewQuery 同参数的视图里名称（小写）前缀优先、子串兜底的首项 */
export async function viewTypeahead(args: ViewQueryArgs, text: string): Promise<number | null> {
  return (await invokeCmd("view_typeahead", { args, text })) as number | null;
}

export interface LibraryStats {
  total: number;
  favorites: number;
  recent: number;
  untagged: number;
  missingIds: number[];
  /** [标签, 计数]：对象拥有「自身 ∪ 后代」中任一标签即计一次 */
  tagCounts: [number, number][];
}

/** 侧栏/状态栏计数（不把全量对象交给前端）。 */
export async function libraryStats(tagGroups: [number, number[]][]): Promise<LibraryStats> {
  return (await invokeCmd("library_stats", { tagGroups })) as LibraryStats;
}

export interface BrowseTarget {
  root: string;
  dir: string | null;
}

/** 打开对象时的逐级浏览落点（后端按库内全部路径判定）；null = 照常启动 */
export async function browseTarget(id: number): Promise<BrowseTarget | null> {
  return (await invokeCmd("browse_target", { id })) as BrowseTarget | null;
}

/** 读取同义词分组（每组内词互为同义，供搜索扩展） */
export async function readSynonyms(): Promise<string[][]> {
  return invokeCmd("read_synonyms");
}

// ---- 启动/打开 ----

/** 启动项目（更新 last_used_at 并调用系统 start 命令） */
export async function launchItem(id: number): Promise<void> {
  return invokeCmd("launch_item", { id });
}

/** 在资源管理器中打开项目所在目录 */
export async function openInExplorer(path: string): Promise<void> {
  return invokeCmd("open_in_explorer", { path });
}

/** 按对象 id 打开所在目录（后端先按文件ID重定位到当前真实路径，避免路径已失效） */
export async function openInExplorerById(id: number): Promise<void> {
  return invokeCmd("open_in_explorer_by_id", { id });
}

export interface CopyFilesResult {
  copied: number;
  missing: number;
}

/** 「复制文件」：以文件形式（CF_HDROP）放进剪贴板，可直接粘贴到资源管理器或聊天软件 */
export async function copyItemsAsFiles(ids: number[]): Promise<CopyFilesResult> {
  return invokeCmd("copy_items_as_files", { ids });
}

/** 快速窗发起的收纳（拖入、剪贴板）：立即并入当前收纳会话并弹出收纳界面 */
export async function collectSubmit(paths: string[]): Promise<import("./collect").CollectSession> {
  return invokeCmd("collect_submit", { paths });
}

/** 剪贴板里可收纳的路径（复制的文件，或一行一个的存在路径） */
export async function clipboardCollectCandidates(): Promise<string[]> {
  return invokeCmd("clipboard_collect_candidates");
}

/** 系统「打开方式…」对话框（仅文件） */
export async function openWithDialog(id: number): Promise<void> {
  return invokeCmd("open_with_dialog", { id });
}

// ---- 对象预览 ----

export interface ObjectPreviewFileInfo {
  name: string;
  path: string;
  item_type: string;
  is_file: boolean;
  is_dir: boolean;
  size: number | null;
  modified_at_secs: number | null;
}

export interface ObjectDirectoryEntry {
  name: string;
  path: string;
  item_type: string;
  is_file: boolean;
  is_dir: boolean;
  size: number | null;
}

export interface AudioPreviewInfo {
  duration_ms: number | null;
  sample_rate: number | null;
  encoding: string | null;
  bitrate_kbps: number | null;
  bit_depth: number | null;
  channels: number | null;
  title: string | null;
  artist: string | null;
  album: string | null;
  album_cover_data_url: string | null;
}

export async function getObjectFileInfo(path: string, itemId?: number): Promise<ObjectPreviewFileInfo> {
  return invokeCmd("get_object_file_info", itemId != null ? { path, itemId } : { path });
}

export async function listObjectDirectory(path: string, itemId?: number): Promise<ObjectDirectoryEntry[]> {
  return invokeCmd("list_object_directory", itemId != null ? { path, itemId } : { path });
}

/** 用关联程序打开库内文件夹对象之下的文件（后端校验路径归属） */
export async function openObjectPath(path: string): Promise<void> {
  return invokeCmd("open_object_path", { path });
}

export async function getAudioPreview(path: string, itemId?: number): Promise<AudioPreviewInfo> {
  return invokeCmd("get_audio_preview", itemId != null ? { path, itemId } : { path });
}

// ---- 收藏 ----

/** 切换收藏状态，返回新的收藏状态 */
export async function toggleFavorite(id: number): Promise<boolean> {
  return invokeCmd("toggle_favorite", { id });
}

/** 批量设置收藏状态（后端单事务，原子、幂等） */
export async function setFavorites(ids: number[], favorite: boolean): Promise<void> {
  return invokeCmd("set_favorites", { ids, favorite });
}

/** 清除全部对象的最近使用时间，返回清除条数 */
export async function clearRecentItems(): Promise<number> {
  return invokeCmd("clear_recent_items");
}

/** 设置键：值为 "1" 时应用正常退出时清除最近使用 */
export const CLEAR_RECENT_ON_EXIT_KEY = "recent.clear_on_exit";

// ---- 备注 ----

/** 设置对象备注（后端去除首尾空白，空白存 NULL，超过 2000 字报错） */
export async function setItemNote(id: number, note: string): Promise<void> {
  return invokeCmd("set_item_note", { id, note });
}

/** 设置显示别名（只改显示，不改磁盘名）；空白即清除 */
export async function setItemAlias(id: number, alias: string): Promise<void> {
  return invokeCmd("set_item_alias", { id, alias });
}

// ---- 重命名 ----

export interface RenameRequest {
  id: number;
  newName: string;
}

export interface RenamedItem {
  id: number;
  oldPath: string;
  newPath: string;
}

export interface RenameFailure {
  id: number;
  error: string;
}

/** 重命名结果：dryRun 时 renamed 为可执行的计划；名称未变的对象不出现在任一列表 */
export interface RenameReport {
  renamed: RenamedItem[];
  failed: RenameFailure[];
}

/** 磁盘与库内同步改名（同目录、不覆盖已存在的目标）；dryRun 只校验并返回计划 */
export async function renameItems(renames: RenameRequest[], dryRun: boolean): Promise<RenameReport> {
  return invokeCmd("rename_items", { renames, dryRun });
}

export interface RebindItemResult {
  item: ItemWithTags;
  /** 重绑前的旧路径（后端返回，确保未缓存项也能同步浏览态路径） */
  oldPath?: string;
  /** 若目标文件/路径已在库中存在重复项，被合并并删除的重复项数量 */
  mergedCount: number;
  /** 被合并并删除的重复项 ID */
  mergedIds: number[];
}

/** 手动重新绑定对象到新文件/文件夹，保留标签/文件柜/收藏/备注/别名/自定义图标；目标已在库时自动合并元数据并删除重复项。 */
export async function rebindItem(id: number, newPath: string): Promise<RebindItemResult> {
  return invokeCmd("rebind_item", { id, newPath });
}

// ---- 跨盘符兜底找回 ----

/** 失效对象按内容签名找回；`roots` 省略 = 全部盘符，给定 = 只在这些文件夹内扫描候选。 */
/** 弱签名只返回候选，不自动回写；确认后再调用 confirmSignatureRelocations。 */
/** 停止所有在途的找回扫描（不回写）；返回被停止的扫描数 */
export async function cancelRelocate(): Promise<number> {
  return invokeCmd("cancel_relocate");
}

export interface RelocateCandidate {
  id: number;
  missingPath: string;
  paths: string[];
}

export interface RelocateScanResult {
  candidates: RelocateCandidate[];
}

export interface RelocateChoice {
  id: number;
  path: string;
}

export async function relocateMissing(roots?: string[]): Promise<RelocateScanResult> {
  return invokeCmd("relocate_missing", roots ? { roots } : undefined);
}

export async function confirmSignatureRelocations(choices: RelocateChoice[]): Promise<number> {
  return invokeCmd("confirm_signature_relocations", { choices });
}

// ---- Mod 网络 API ----

export interface NetFetchRequest {
  url: string;
  method?: string;
  headers?: Record<string, string>;
  body?: string;
  timeoutMs?: number;
}

export interface NetFetchResponse {
  status: number;
  headers: Record<string, string>;
  /** 响应体（base64 编码）*/
  body: string;
}

/**
 * Mod 网络原语：仅支持 http/https，强制超时与响应体大小上限（10MB）。
 * 供 modApi net.fetch 调用；业务逻辑由 Mod 自行实现。
 */
export async function netFetch(req: NetFetchRequest): Promise<NetFetchResponse> {
  return invokeCmd("net_fetch", { req });
}

// ---- 文件柜操作 ----

/** 获取所有文件柜 */
export async function getCabinets(): Promise<Cabinet[]> {
  return invokeCmd("get_cabinets");
}

/** 新建文件柜 */
export async function addCabinet(name: string, color: string): Promise<Cabinet> {
  return invokeCmd("add_cabinet", { name, color });
}

/** 更新文件柜名称和颜色 */
export async function updateCabinet(id: number, name: string, color: string): Promise<void> {
  return invokeCmd("update_cabinet", { id, name, color });
}

/** 删除文件柜 */
export async function removeCabinet(id: number): Promise<void> {
  return invokeCmd("remove_cabinet", { id });
}

/** 按给定顺序写入文件柜的侧栏手动顺序 */
export async function reorderCabinets(ids: number[]): Promise<void> {
  return invokeCmd("reorder_cabinets", { ids });
}

/** 关联或解除文件柜的磁盘文件夹（folder 为 null 时解除，当前成员保留为普通文件柜） */
export async function setCabinetFolder(id: number, folder: string | null): Promise<void> {
  return invokeCmd("set_cabinet_folder", { id, folder });
}

/** 设置父柜（null 移到顶层）；后端拒绝成环、以关联文件夹柜为父 */
export async function setCabinetParent(id: number, parentId: number | null): Promise<void> {
  return invokeCmd("set_cabinet_parent", { id, parentId });
}

/** 添加项目到文件柜（重复添加会被忽略） */
export async function addItemToCabinet(cabinetId: number, itemId: number): Promise<void> {
  return invokeCmd("add_item_to_cabinet", { cabinetId, itemId });
}

/** 从文件柜移除项目 */
export async function removeItemFromCabinet(cabinetId: number, itemId: number): Promise<void> {
  return invokeCmd("remove_item_from_cabinet", { cabinetId, itemId });
}

/** 批量将项目加入文件柜（后端整批一个事务，幂等） */
export async function addItemsToCabinet(cabinetId: number, itemIds: number[]): Promise<void> {
  return invokeCmd("add_items_to_cabinet", { cabinetId, itemIds });
}

/** 批量从文件柜移除项目（后端单条 IN 语句，原子） */
export async function removeItemsFromCabinet(cabinetId: number, itemIds: number[]): Promise<void> {
  return invokeCmd("remove_items_from_cabinet", { cabinetId, itemIds });
}

/** 获取文件柜内项目及标签，自动图标默认开启；默认含全部子孙柜成员（与父柜视图一致）。 */
export async function getCabinetItems(cabinetId: number, includeVisuals = true, includeDescendants = true): Promise<ItemWithTags[]> {
  return invokeCmd("get_cabinet_items", { cabinetId, includeVisuals, includeDescendants });
}

/** 各文件柜成员计数（侧栏徽标用；父柜 = 自身 ∪ 子孙柜去重，与默认视图一致） */
export async function getCabinetItemCounts(): Promise<Map<number, number>> {
  const pairs = await invokeCmd("get_cabinet_item_counts") as [number, number][];
  return new Map(pairs);
}

// ---- 设置 ----

/** 获取应用版本 */
export async function getAppVersion(): Promise<string> {
  return invokeCmd("get_app_version");
}

/** CLI 集成信息（tl 路径） */
export interface CliIntegrationInfo {
  cli_available: boolean;
  cli_path: string;
}

export async function getCliIntegrationInfo(): Promise<CliIntegrationInfo> {
  return invokeCmd("get_cli_integration_info");
}

/** 获取当前主题 ID */
export async function getCurrentTheme(): Promise<string> {
  return invokeCmd("get_current_theme");
}

/** 设置当前主题 */
export async function setCurrentTheme(themeId: string): Promise<void> {
  return invokeCmd("set_current_theme", { themeId });
}

/** 获取设置值 */
/** 桌面驻留（F18）：「动作 → 快捷键」表、关闭行为、全屏忽略，只能经专用命令修改 */
export async function getDesktopSettings(): Promise<DesktopSettings> {
  return invokeCmd("get_desktop_settings");
}

/** 主窗刚显示：通知后端立即检测外部写入（无焦点显示不触发获焦检测） */
export async function wakeDataSync(): Promise<void> {
  return invokeCmd("wake_data_sync");
}

// ---- 全局快速搜索窗（阶段②） ----

/** 唤出快速搜索窗（与热键同一入口）。t0Ms = 唤出请求时刻；activate=false 只供 E2E（不抢前台） */
export async function quickOpen(opts?: { t0Ms?: number; activate?: boolean }): Promise<void> {
  return invokeCmd("quick_open", { t0Ms: opts?.t0Ms, activate: opts?.activate });
}

export async function quickHide(): Promise<void> {
  return invokeCmd("quick_hide");
}

/** 收起快速窗、显示主窗并在主窗中定位该对象 */
export async function quickLocateInMain(id: number): Promise<void> {
  return invokeCmd("quick_locate_in_main", { id });
}

// ---- 收纳与资源管理器右键菜单（阶段③） ----

/** 当前收纳会话（右键菜单 / 发送到合并后的一批路径）；没有时为 null */
export async function collectSession(): Promise<import("./collect").CollectSession | null> {
  return invokeCmd("collect_session");
}

/** 处理完（或取消）会话的前 handled 条；之后到达的路径后端会作为下一个会话再弹出 */
export async function collectFinish(id: number, handled: number): Promise<void> {
  return invokeCmd("collect_finish", { id, handled });
}

export async function getCollectPreference(): Promise<import("./collect").CollectPreference | null> {
  return invokeCmd("get_collect_preference");
}

/** 保存（或 null 清除）「记住本次选择」 */
export async function setCollectPreference(
  preference: import("./collect").CollectPreference | null,
): Promise<import("./collect").CollectPreference | null> {
  return invokeCmd("set_collect_preference", { preference });
}

export interface ShellIntegrationStatus {
  supported: boolean;
  enabled: boolean;
  partial: boolean;
  registeredExe: string | null;
  currentExe: string;
  exeMatches: boolean;
  sendTo: boolean;
  verbs: boolean[];
}

/** 资源管理器右键菜单与「发送到」的实际注册状态 */
export async function getShellIntegration(): Promise<ShellIntegrationStatus> {
  return invokeCmd("get_shell_integration");
}

/** 开启（也用于修复为当前位置）/ 关闭并清理右键菜单与「发送到」 */
export async function setShellIntegration(enabled: boolean): Promise<ShellIntegrationStatus> {
  return invokeCmd("set_shell_integration", { enabled });
}

export interface Win11MenuStatus {
  /** Windows 11 且安装包带了菜单组件 */
  supported: boolean;
  /** 不可用原因（supported=false） */
  reason: string | null;
  /** 设置里的意图 */
  enabled: boolean;
  /** 稀疏包实际已注册 */
  registered: boolean;
  registeredVersion: string | null;
  bundledVersion: string;
  /** 当前进程权限：elevated 直接注册 / uac 注册时弹一次 UAC / standard 标准用户（通常无法注册） */
  privilege: "elevated" | "uac" | "standard";
}

/** Win11 一级右键菜单（未签名稀疏包）的状态；后台起一次 PowerShell 查询，约 0.5–1 秒 */
export async function getWin11Menu(): Promise<Win11MenuStatus> {
  return invokeCmd("get_win11_menu");
}

/** 开启（也用于重新注册修复）/ 关闭并移除 Win11 一级右键菜单 */
export async function setWin11Menu(enabled: boolean): Promise<Win11MenuStatus> {
  return invokeCmd("set_win11_menu", { enabled });
}

/** 首个实例的启动方式：background 时主题就绪后不显示主窗 */
export async function getLaunchMode(): Promise<LaunchMode> {
  return invokeCmd("get_launch_mode");
}

/** 设置/清除（null）某动作的全局快捷键；注册失败或冲突时报错，后端保持旧值 */
export async function setHotkey(action: HotkeyAction, shortcut: string | null): Promise<DesktopSettings> {
  return invokeCmd("set_hotkey", { action, shortcut });
}

export async function setCloseAction(action: CloseAction): Promise<DesktopSettings> {
  return invokeCmd("set_close_action", { action });
}

/** 最小化窗口时隐藏到托盘（不占任务栏） */
export async function setMinimizeToTray(enabled: boolean): Promise<DesktopSettings> {
  return invokeCmd("set_minimize_to_tray", { enabled });
}

/** 开关开机自启（后台静默驻托盘） */
export async function setAutostart(enabled: boolean): Promise<DesktopSettings> {
  return invokeCmd("set_autostart", { enabled });
}

export async function setHotkeyIgnoreFullscreen(enabled: boolean): Promise<DesktopSettings> {
  return invokeCmd("set_hotkey_ignore_fullscreen", { enabled });
}

/** 快速窗选项（失焦隐藏 / 保留输入 / 唤出显示器），立即生效 */
export async function setQuickOptions(options: QuickOptions): Promise<DesktopSettings> {
  return invokeCmd("set_quick_options", { options });
}

/** 钉住视图设置（默认关）；保存后立即按新设置显示 / 隐藏 */
export async function getPinSettings(): Promise<PinSettings> {
  return invokeCmd("get_pin_settings");
}

export async function setPinSettings(settings: PinSettings): Promise<PinSettings> {
  return invokeCmd("set_pin_settings", { settings });
}

/** quick 窗口当前表面（search / pin）与抽屉状态 */
export async function pinState(): Promise<PinViewState> {
  return invokeCmd("pin_state");
}

/** 诊断（E2E）：表面 + 前台事件钩子是否已装 + data_sync 是否计为可见 */
export async function pinDiag(): Promise<{ view: PinViewState; hookInstalled: boolean; countsAsVisible: boolean }> {
  return invokeCmd("pin_diag");
}

export interface PinItems {
  source: PinSource | null;
  /** 来源名（柜为「父 / 子」路径）；来源已删除时为 null */
  title: string | null;
  total: number;
  items: ItemWithTags[];
}

/** 钉住视图内容：柜含子柜、标签含子标签，最多 500 条 */
export async function pinItems(): Promise<PinItems> {
  return invokeCmd("pin_items");
}

/** 抽屉把手收到鼠标：滑出（前台全屏时返回 false 不弹） */
export async function pinExpand(): Promise<boolean> {
  return invokeCmd("pin_expand");
}

/** 收回抽屉；fromLeave = 鼠标离开计时触发（后端会核对光标是否真的离开了窗口） */
export async function pinCollapse(fromLeave = false): Promise<boolean> {
  return invokeCmd("pin_collapse", { fromLeave });
}

/** 告知后端主题强调色：边缘抽屉的原生把手用它着色 */
export async function pinHandleColor(color: string): Promise<void> {
  return invokeCmd("pin_handle_color", { color });
}

export async function pinHandleChrome(bg: string, fg: string, muted: string, dark: boolean): Promise<void> {
  return invokeCmd("pin_handle_chrome", { bg, fg, muted, dark });
}

/** 告知后端当前主题是否深色：Win11 系统瞬态背景跟随沉浸式深色模式。 */
export async function setGlassDark(dark: boolean): Promise<void> {
  return invokeCmd("set_glass_dark", { dark });
}

export async function getSetting(key: string): Promise<string | null> {
  return invokeCmd("get_setting", { key });
}

/** 写入设置值 */
export async function setSetting(key: string, value: string): Promise<void> {
  return invokeCmd("set_setting", { key, value });
}

/** 版本迁移检查：后端原子完成"读旧版本 → 比较 → 写新版本"，有版本变更时返回区间 */
export async function checkVersionMigration(): Promise<{ fromVersion: string; toVersion: string } | null> {
  return invokeCmd("check_version_migration");
}

// ---- 数据目录 / 导入导出备份 ----

export interface DataDirectoryInfo {
  saveDir: string;
  defaultSaveDir: string;
  isCustom: boolean;
  dbSizeBytes: number;
  backupsDir: string;
}

/** 获取当前数据目录信息 */
export async function getDataDirectoryInfo(): Promise<DataDirectoryInfo> {
  return invokeCmd("get_data_directory_info");
}

/** 切换数据目录（migrate=true 会把当前库快照到新目录）。返回后需重启生效。 */
export async function setDataDirectory(newDir: string, migrate: boolean): Promise<void> {
  return invokeCmd("set_data_directory", { newDir, migrate });
}

/** 恢复默认数据目录（%LOCALAPPDATA%\TagLauncher\Save\）。返回后需重启生效。 */
export async function resetDataDirectory(): Promise<void> {
  return invokeCmd("reset_data_directory");
}

/** 一键备份到 Save/Backups/，返回备份文件路径（本机灾备，保留完整配置以支持恢复） */
export async function backupData(): Promise<string> {
  return invokeCmd("backup_data");
}

/** 导出数据到指定 .db 文件（副本会剔除 AI 密钥等敏感配置，供安全分享） */
export async function exportData(targetPath: string): Promise<void> {
  return invokeCmd("export_data", { targetPath });
}

/** 导入数据（覆盖当前库，导入前自动备份）。返回自动备份路径。之后应重启应用。 */
export async function importData(sourcePath: string): Promise<string> {
  return invokeCmd("import_data", { sourcePath });
}

/** 重启应用 */
export async function restartApp(): Promise<void> {
  return invokeCmd("restart_app");
}

// ---- WebDAV 云同步 ----

export interface SyncConfig {
  url: string;
  username: string;
  /** 写入时的新密码（留空 = 不修改已存密码）；读取时恒为空串 */
  password: string;
  /** 仅读取时返回：后端是否已存有密码 */
  hasPassword?: boolean;
  remoteDir: string;
  autoSync: boolean;
  /** 仅读取时返回：上次成功同步的 epoch 秒（0 = 从未同步） */
  lastSyncTs?: number;
}

export interface RemoteBackup {
  name: string;
  sizeBytes: number;
  /** 服务器返回的最后修改时间原文（RFC 1123） */
  modified: string;
}

/** 读取云同步配置（不含明文密码，是否已配置见 hasPassword） */
export async function syncGetConfig(): Promise<SyncConfig> {
  return invokeCmd("sync_get_config");
}

/** 写入云同步配置（password 留空表示不修改已存密码） */
export async function syncSetConfig(config: SyncConfig): Promise<void> {
  return invokeCmd("sync_set_config", { config });
}

/** 显式清除已保存的 WebDAV 密码 */
export async function syncClearPassword(): Promise<void> {
  return invokeCmd("sync_clear_password");
}

/** 测试 WebDAV 连接并确保远端备份目录就绪 */
export async function syncTestConnection(): Promise<string> {
  return invokeCmd("sync_test_connection");
}

/** 列出远端备份（按时间新到旧） */
export async function syncListBackups(): Promise<RemoteBackup[]> {
  return invokeCmd("sync_list_backups");
}

/** 立即备份到云端，成功返回文件名，退出取消返回 null */
export async function syncBackupNow(): Promise<string | null> {
  return invokeCmd("sync_backup_now");
}

/** 从云端恢复指定备份（成功后需重启应用），返回本地安全备份路径 */
export async function syncRestore(fileName: string): Promise<string> {
  return invokeCmd("sync_restore", { fileName });
}

// ---- 在线更新检查 ----

export interface UpdateInfo {
  currentVersion: string;
  latestVersion: string;
  hasUpdate: boolean;
  releaseUrl: string;
  releaseNotes: string;
  installerUrl: string;
  installerSize: number;
}

/** 检查 GitHub Releases 上是否有新版本 */
export async function updateCheck(): Promise<UpdateInfo> {
  return invokeCmd("update_check");
}

// ---- AI 自动打标 ----

export interface AiConfig {
  baseUrl: string;
  /**
   * 写入方向：明文密钥；留空表示"不修改已存密钥"。
   * 读取方向（aiGetConfig）：后端不下发明文密钥，此字段恒为空串——请改用 hasApiKey 判断是否已配置。
   */
  apiKey: string;
  model: string;
  autoTagOnAdd: boolean;
  maxTags: number;
  allowNewTags: boolean;
  extraPrompt: string;
  /** 仅 aiGetConfig 返回：后端是否已存有密钥（明文密钥不下发前端）。写入时可省略。 */
  hasApiKey?: boolean;
}

/** 读取 AI 配置（不含明文密钥，是否已配置见 hasApiKey） */
export async function aiGetConfig(): Promise<AiConfig> {
  return invokeCmd("ai_get_config");
}

/** 写入 AI 配置（apiKey 留空表示不修改已存密钥） */
export async function aiSetConfig(config: AiConfig): Promise<void> {
  return invokeCmd("ai_set_config", { config });
}

/** 显式清除已保存的 API 密钥（"留空=不修改"语义下删除密钥的专用通道） */
export async function aiClearApiKey(): Promise<void> {
  return invokeCmd("ai_clear_api_key");
}

/** 测试 AI 连接，成功返回模型回显 */
export async function aiTestConnection(): Promise<string> {
  return invokeCmd("ai_test_connection");
}

/** 为单个对象建议标签名列表 */
export async function aiSuggestTags(
  name: string,
  path: string,
  itemType: string,
  existingTags: string[],
): Promise<string[]> {
  return invokeCmd("ai_suggest_tags", { name, path, itemType, existingTags });
}

// ---- Mod 操作 ----

/** 获取所有 mod 列表 */
export async function getMods(): Promise<ModInfo[]> {
  return invokeCmd("get_mods");
}

/** 获取自定义 JSON 主题列表（含加载错误） */
export async function getCustomThemes(): Promise<CustomThemesResult> {
  return invokeCmd("get_custom_themes");
}

/** 获取应用主题目录信息 */
export async function getThemeDirectoryInfo(): Promise<ThemeDirectoryInfo> {
  return invokeCmd("get_theme_directory_info");
}

/** 导入主题 JSON 文件到应用主题目录 */
export async function installThemeFile(sourcePath: string): Promise<ThemeInstallResult> {
  return invokeCmd("install_theme_file", { sourcePath });
}

/** 导出主题到指定路径 */
export async function exportThemeFile(theme: ThemeDefinition, targetPath: string): Promise<ThemeExportPayload> {
  return invokeCmd("export_theme_file", { theme, targetPath });
}

/** 获取启动时收集的 mod 加载错误 */
export async function getModLoadErrors(): Promise<ModLoadError[]> {
  return invokeCmd("get_mod_load_errors");
}

/** 获取 mod 入口文件内容 */
export async function getModContent(modId: string, entrypoint: string): Promise<string> {
  return invokeCmd("get_mod_content", { modId, entrypoint });
}

/** 获取 mod 的绝对目录路径（用于解析 mod 主题包内 assets/fonts 相对路径） */
export async function getModDir(modId: string): Promise<string> {
  return invokeCmd("get_mod_dir", { modId });
}

/** 启用 mod */
export async function enableMod(modId: string): Promise<void> {
  return invokeCmd("enable_mod", { modId });
}

/** 禁用 mod */
export async function disableMod(modId: string): Promise<void> {
  return invokeCmd("disable_mod", { modId });
}

/** 卸载 mod：从注册表和文件系统中彻底删除 */
export async function deleteMod(modId: string): Promise<void> {
  return invokeCmd("delete_mod", { modId });
}

/** 获取 mod 安装状态：new / updated:<oldVersion> / unchanged */
export async function getModInstallState(modId: string): Promise<string> {
  return invokeCmd("get_mod_install_state", { modId });
}

/** 标记 mod 版本已记录（install/update 生命周期触发后调用） */
export async function markModVersion(modId: string, version: string): Promise<void> {
  return invokeCmd("mark_mod_version", { modId, version });
}

// ---- Mod 数据存储 ----

export async function modKvGet(modId: string, key: string): Promise<string | null> {
  return invokeCmd("mod_kv_get", { modId, key });
}

export async function modKvSet(modId: string, key: string, value: string): Promise<void> {
  return invokeCmd("mod_kv_set", { modId, key, value });
}

export async function modKvRemove(modId: string, key: string): Promise<void> {
  return invokeCmd("mod_kv_remove", { modId, key });
}

export async function modRecordsList(modId: string, collection: string): Promise<string[]> {
  return invokeCmd("mod_records_list", { modId, collection });
}

export async function modRecordPut(modId: string, collection: string, id: string, value: string): Promise<void> {
  return invokeCmd("mod_record_put", { modId, collection, id, value });
}

export async function modRecordRemove(modId: string, collection: string, id: string): Promise<void> {
  return invokeCmd("mod_record_remove", { modId, collection, id });
}

// ---- Mod 文件系统 ----

export async function readModFile(modId: string, relativePath: string): Promise<string> {
  return invokeCmd("read_mod_file", { modId, relativePath });
}

export async function readModFileBytes(modId: string, relativePath: string): Promise<number[]> {
  return invokeCmd("read_mod_file_bytes", { modId, relativePath });
}

export async function writeModFile(modId: string, relativePath: string, content: string): Promise<void> {
  return invokeCmd("write_mod_file", { modId, relativePath, content });
}

export async function writeModFileBytes(modId: string, relativePath: string, bytes: number[]): Promise<void> {
  return invokeCmd("write_mod_file_bytes", { modId, relativePath, bytes });
}

export async function listModFiles(modId: string, relativePath: string): Promise<Array<{ name: string; is_file: boolean; is_dir: boolean }>> {
  return invokeCmd("list_mod_files", { modId, relativePath });
}

export async function removeModFile(modId: string, relativePath: string): Promise<void> {
  return invokeCmd("remove_mod_file", { modId, relativePath });
}

// ---- Mod 导入导出 ----

export async function importMod(sourcePath: string): Promise<ModInfo> {
  return invokeCmd("import_mod", { sourcePath });
}

export async function exportMod(modId: string, targetDir: string): Promise<string> {
  return invokeCmd("export_mod", { modId, targetDir });
}
