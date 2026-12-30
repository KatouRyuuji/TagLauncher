// ============================================================================
// stores/appStore.ts — Zustand 全局状态管理
// ============================================================================
// 使用 Zustand 管理应用的全局状态，包括数据缓存、筛选条件和 UI 状态。
// 核心设计：标签筛选、文件柜筛选、收藏夹、最近使用 四种模式互斥。
// 视图偏好（视图/搜索模式/排序/类型筛选/筛选条展开）持久化到 localStorage。
// ============================================================================

import { applyUiFontScale, DEFAULT_UI_FONT_SCALE, isUiFontScale, type UiFontScale } from "../lib/uiFontScale";
import { saveThemeSnapshot } from "../lib/themeSnapshot";
import { create } from "zustand";
import type { Tag, Cabinet, TagRelation } from "../types";
import * as db from "../lib/db";
import {
  isListDensity,
  isSortMode,
  isTagFilterMode,
  isTypeFilter,
  isViewMode,
  type ListDensity,
  type SortMode,
  type TagFilterMode,
  type TypeFilter,
  type ViewMode,
} from "../lib/itemQuery";
import {
  applyCardSizeVars,
  clampSizeScale,
  CARD_SIZE_SCALE_RANGE,
  ICON_SIZE_SCALE_RANGE,
} from "../lib/cardSizeVars";
import { SEARCH_RESET_EVENT } from "../lib/workspaceChrome";

function sameTags(a: Tag[], b: Tag[]): boolean {
  return a.length === b.length && a.every((tag, index) =>
    tag.id === b[index].id &&
    tag.name === b[index].name &&
    tag.color === b[index].color &&
    (tag.sort_order ?? null) === (b[index].sort_order ?? null),
  );
}

function sameRelations(a: TagRelation[], b: TagRelation[]): boolean {
  return a.length === b.length && a.every((rel, index) =>
    rel.parentId === b[index].parentId && rel.childId === b[index].childId,
  );
}

function sameCabinets(a: Cabinet[], b: Cabinet[]): boolean {
  return a.length === b.length && a.every((cabinet, index) =>
    cabinet.id === b[index].id &&
    cabinet.name === b[index].name &&
    cabinet.color === b[index].color &&
    cabinet.created_at === b[index].created_at &&
    cabinet.folder_path === b[index].folder_path &&
    cabinet.folder_truncated === b[index].folder_truncated &&
    cabinet.folder_state === b[index].folder_state &&
    (cabinet.sort_order ?? null) === (b[index].sort_order ?? null) &&
    (cabinet.parent_id ?? null) === (b[index].parent_id ?? null),
  );
}

function sameNumberArray(a: number[], b: number[]): boolean {
  return a.length === b.length && a.every((value, index) => value === b[index]);
}

/** 搜索模式：全部 / 仅名称路径 / 仅标签 */
export type SearchMode = "all" | "name" | "tag";

/** 侧边栏页签：标签 / 文件柜 */
export type SidebarTab = "tags" | "cabinets";

export type { SortMode, TypeFilter, ViewMode };

export const PREFS_KEY = "taglauncher.workspace_prefs";
const SIDEBAR_HINT_DISMISSED_KEY = "taglauncher.sidebar_hint_dismissed";

function loadSidebarHintDismissed(): boolean {
  try {
    return localStorage.getItem(SIDEBAR_HINT_DISMISSED_KEY) === "1";
  } catch {
    return false;
  }
}

function persistSidebarHintDismissed(dismissed: boolean): void {
  try {
    if (dismissed) {
      localStorage.setItem(SIDEBAR_HINT_DISMISSED_KEY, "1");
    } else {
      localStorage.removeItem(SIDEBAR_HINT_DISMISSED_KEY);
    }
  } catch {
    // 隐私模式或配额不足时忽略
  }
}

/** 侧栏拖拽教程展示次数上限：达到后自动收起，把侧栏底部还给内容 */
const SIDEBAR_HINT_SEEN_KEY = "taglauncher.sidebar_hint_seen";
const SIDEBAR_HINT_AUTO_DISMISS_AFTER = 6;

function countSidebarHintSeenAndAutoDismiss(): void {
  try {
    if (localStorage.getItem(SIDEBAR_HINT_DISMISSED_KEY) === "1") return;
    const seen = Number(localStorage.getItem(SIDEBAR_HINT_SEEN_KEY) ?? "0") + 1;
    localStorage.setItem(SIDEBAR_HINT_SEEN_KEY, String(seen));
    if (seen >= SIDEBAR_HINT_AUTO_DISMISS_AFTER) persistSidebarHintDismissed(true);
  } catch {
    // 隐私模式或配额不足时忽略
  }
}

interface WorkspacePrefs {
  viewMode?: ViewMode;
  searchMode?: SearchMode;
  sortMode?: SortMode;
  typeFilter?: TypeFilter;
  hideMissing?: boolean;
  showNotes?: boolean;
  showNestedContents?: boolean;
  workspaceFiltersOpen?: boolean;
  cardSizeScale?: number;
  iconSizeScale?: number;
  listDensity?: ListDensity;
  tagFilterMode?: TagFilterMode;
  uiFontScale?: UiFontScale;
  /** 父文件柜视图「仅本柜」（默认 false = 含全部子柜，F16） */
  cabinetOnlySelf?: boolean;
}

/** 读取持久化的缩放值：非法值丢弃（回退默认 1），合法值夹取到允许范围 */
function loadSizeScale(raw: unknown, range: { min: number; max: number }): number | undefined {
  if (typeof raw !== "number" || !Number.isFinite(raw)) return undefined;
  return clampSizeScale(raw, range);
}

export function loadWorkspacePrefs(): WorkspacePrefs {
  try {
    const raw = localStorage.getItem(PREFS_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    return {
      viewMode: isViewMode(parsed.viewMode) ? parsed.viewMode : undefined,
      searchMode: parsed.searchMode === "all" || parsed.searchMode === "name" || parsed.searchMode === "tag"
        ? parsed.searchMode
        : undefined,
      sortMode: isSortMode(parsed.sortMode) ? parsed.sortMode : undefined,
      typeFilter: isTypeFilter(parsed.typeFilter) ? parsed.typeFilter : undefined,
      hideMissing: typeof parsed.hideMissing === "boolean" ? parsed.hideMissing : undefined,
      showNotes: typeof parsed.showNotes === "boolean" ? parsed.showNotes : undefined,
      showNestedContents: typeof parsed.showNestedContents === "boolean" ? parsed.showNestedContents : undefined,
      workspaceFiltersOpen: typeof parsed.workspaceFiltersOpen === "boolean"
        ? parsed.workspaceFiltersOpen
        : undefined,
      cardSizeScale: loadSizeScale(parsed.cardSizeScale, CARD_SIZE_SCALE_RANGE),
      iconSizeScale: loadSizeScale(parsed.iconSizeScale, ICON_SIZE_SCALE_RANGE),
      listDensity: isListDensity(parsed.listDensity) ? parsed.listDensity : undefined,
      tagFilterMode: isTagFilterMode(parsed.tagFilterMode) ? parsed.tagFilterMode : undefined,
      uiFontScale: isUiFontScale(parsed.uiFontScale) ? parsed.uiFontScale : undefined,
      cabinetOnlySelf: typeof parsed.cabinetOnlySelf === "boolean" ? parsed.cabinetOnlySelf : undefined,
    };
  } catch {
    return {};
  }
}

function persistWorkspacePrefs(prefs: Required<WorkspacePrefs>): void {
  try {
    localStorage.setItem(PREFS_KEY, JSON.stringify(prefs));
  } catch {
    // 隐私模式或配额不足时忽略
  }
}

const initialPrefs = loadWorkspacePrefs();

// 启动即应用持久化的尺寸缩放，避免首帧按默认尺寸渲染后再跳变
applyCardSizeVars(initialPrefs.cardSizeScale ?? 1, initialPrefs.iconSizeScale ?? 1);
applyUiFontScale(initialPrefs.uiFontScale ?? DEFAULT_UI_FONT_SCALE);

// 侧栏拖拽教程计次：超过上限自动收起（须在读初始状态前执行）
countSidebarHintSeenAndAutoDismiss();

/** 阻断式重启遮罩状态（数据目录切换 / 导入 / 云端恢复成功后激活） */
export interface RestartOverlayState {
  /** 操作结果说明（如"数据目录已切换"） */
  message: string;
  /** 自动重启失败：转为提示用户手动重启，不再放回主界面 */
  restartFailed: boolean;
}

interface AppState {
  // ---- 数据缓存 ----
  tags: Tag[];
  tagRelations: TagRelation[];
  cabinets: Cabinet[];
  /** 侧栏文件柜列表至少拉取过一次（成功或失败）。柜视图用它区分「首次水合」与之后的树变化。 */
  cabinetsHydrated: boolean;

  // ---- 筛选状态（标签 / 文件柜可叠加，收藏、最近使用与其余互斥） ----
  /** 正选标签：结果须同时包含全部已选标签（AND） */
  selectedTagIds: number[];
  /** 反选标签：结果排除包含任一已反选标签的对象；与正选不重叠 */
  excludedTagIds: number[];
  selectedCabinetId: number | null;
  showFavorites: boolean;
  showRecent: boolean;
  /** 关联文件夹的文件柜当前浏览的子目录；null 表示关联文件夹本身，切换文件柜时归零 */
  cabinetDir: string | null;
  /** 关联文件夹的文件柜平铺显示全部层级（关闭时按目录逐层浏览） */
  cabinetFlat: boolean;
  /**
   * All 总览是否列出 hide_from_all 的目录内文件。
   * 关闭只影响默认总览，不删库；搜索 / 打标 / 柜视图仍能看到这些对象。
   */
  showNestedContents: boolean;
  /** 库内逐级浏览的根目录（投放文件夹）；null 表示不在目录浏览 */
  libraryBrowseRoot: string | null;
  /** 库内浏览的当前子目录；null 表示根 */
  libraryBrowseDir: string | null;

  // ---- UI 状态 ----
  sidebarTab: SidebarTab;
  searchQuery: string;
  /**
   * 搜索框中的即时输入值（未经防抖）。与 searchQuery 不一致时表示
   * 防抖窗口内还有待生效的搜索输入，StatusBar 据此显示"搜索中"指示。
   */
  searchInputValue: string;
  searchMode: SearchMode;
  viewMode: ViewMode;
  /** 列表行密度（仅 list 视图生效）：紧凑档一屏更多行 */
  listDensity: ListDensity;
  /** 界面字号档位（F03），只缩放文字 */
  uiFontScale: UiFontScale;
  /** 标签筛选是否展开后代；默认含后代，与历史行为兼容 */
  tagFilterMode: TagFilterMode;
  cabinetOnlySelf: boolean;
  sortMode: SortMode;
  typeFilter: TypeFilter;
  /** 隐藏失效对象（持久化）：只影响主区列表，失效计数与复核入口不受影响 */
  hideMissing: boolean;
  /** 在主视图卡片/列表/大图标中直接显示备注摘要（持久化，默认关闭） */
  showNotes: boolean;
  /** 卡片视图尺寸缩放（1 = 默认 256px 列宽） */
  cardSizeScale: number;
  /** 大图标视图尺寸缩放（1 = 默认 168px 列宽） */
  iconSizeScale: number;
  /** 主界面「筛选」条是否展开（搜索范围/类型/状态）；有生效筛选时 SearchBar 仍会显示该条 */
  workspaceFiltersOpen: boolean;
  /** 侧栏拖拽教程已关闭（持久化）；拖拽进行中的释放提示仍会显示 */
  sidebarHintDismissed: boolean;
  tagGraphOpen: boolean;
  commandPaletteOpen: boolean;
  shortcutsHelpOpen: boolean;
  previewItemId: number | null;
  /** 备注编辑弹窗的目标对象（右键 / 快速预览共用，由 App 统一挂载） */
  noteEditorItemId: number | null;
  /** 显示别名编辑弹窗的对象（F07） */
  aliasEditorItemId: number | null;
  renameItemId: number | null;
  /** 单选热键 / 命令面板打开的条目标签编辑器（由 App 统一挂载，避免虚拟化未挂载） */
  tagEditorItemId: number | null;
  /** 请求打开批量栏「加入标签」菜单（多选热键 / 右键） */
  batchAddTagOpen: boolean;
  /** 批量重命名弹窗是否打开（目标为打开时的选中项，由 App 按显示顺序传入） */
  batchRenameOpen: boolean;
  /** 最近一次批量重命名成功项的原名，供撤销使用；仅存内存，重启后清空 */
  lastBatchRename: Array<{ id: number; oldName: string }> | null;
  /** 状态栏 / 右键 / 命令面板共用的失效项目复核弹窗 */
  missingReviewOpen: boolean;
  /** 自动与手动找回共用的候选列表；代数用于丢弃过期扫描结果 */
  relocateScanGen: number;
  relocateCandidates: db.RelocateCandidate[];
  /** 状态栏即时反馈：正在打开、刷新结果、键盘跳转未命中。不持久化。 */
  activityNotice: string | null;
  /**
   * 阻断式重启遮罩：切换数据目录 / 导入数据 / 云端恢复成功后激活。
   * 这些操作后旧库写入已冻结、重启才生效，遮罩阻断一切交互并自动重启，
   * 避免 1.x 秒窗口内用户的操作被静默丢弃。
   */
  restartOverlay: RestartOverlayState | null;

  // ---- Actions ----
  setTags: (tags: Tag[]) => void;
  setTagRelations: (relations: TagRelation[]) => void;
  setCabinets: (cabinets: Cabinet[]) => void;
  setSelectedTagIds: (ids: number[]) => void;
  toggleTagSelection: (id: number) => void;
  /** 右键标签的反选切换：反选与正选互斥，加入反选时从正选移除 */
  toggleTagExclusion: (id: number) => void;
  setSelectedCabinetId: (id: number | null) => void;
  setCabinetDir: (dir: string | null) => void;
  setCabinetFlat: (flat: boolean) => void;
  setSidebarTab: (tab: SidebarTab) => void;
  setShowFavorites: (v: boolean) => void;
  setShowRecent: (v: boolean) => void;
  setSearchQuery: (query: string) => void;
  setSearchInputValue: (value: string) => void;
  setSearchMode: (mode: SearchMode) => void;
  setViewMode: (mode: ViewMode) => void;
  setListDensity: (density: ListDensity) => void;
  setUiFontScale: (scale: UiFontScale) => void;
  setTagFilterMode: (mode: TagFilterMode) => void;
  setCabinetOnlySelf: (onlySelf: boolean) => void;
  setSortMode: (mode: SortMode) => void;
  setTypeFilter: (filter: TypeFilter) => void;
  setHideMissing: (hide: boolean) => void;
  setShowNotes: (show: boolean) => void;
  setShowNestedContents: (show: boolean) => void;
  setLibraryBrowseRoot: (root: string | null) => void;
  setLibraryBrowseDir: (dir: string | null) => void;
  setCardSizeScale: (scale: number, options?: { persist?: boolean }) => void;
  setIconSizeScale: (scale: number, options?: { persist?: boolean }) => void;
  /** 立即持久化当前视图偏好（尺寸滑杆等 persist:false 写入后的显式落盘；值未变也可用） */
  persistWorkspacePrefsNow: () => void;
  setWorkspaceFiltersOpen: (open: boolean) => void;
  setActivityNotice: (notice: string | null) => void;
  setSidebarHintDismissed: (dismissed: boolean) => void;
  setTagGraphOpen: (open: boolean) => void;
  setCommandPaletteOpen: (open: boolean) => void;
  setShortcutsHelpOpen: (open: boolean) => void;
  setPreviewItemId: (id: number | null) => void;
  setNoteEditorItemId: (id: number | null) => void;
  setAliasEditorItemId: (id: number | null) => void;
  setRenameItemId: (id: number | null) => void;
  setTagEditorItemId: (id: number | null) => void;
  setBatchAddTagOpen: (open: boolean) => void;
  setBatchRenameOpen: (open: boolean) => void;
  setLastBatchRename: (entries: Array<{ id: number; oldName: string }> | null) => void;
  setMissingReviewOpen: (open: boolean) => void;
  beginRelocateScan: () => number;
  applyRelocateScanResult: (gen: number, candidates: db.RelocateCandidate[]) => void;
  removeRelocateCandidates: (ids: readonly number[]) => void;
  /** 激活重启遮罩并自动重启；重启失败时遮罩转为"请手动重启" */
  beginRestart: (message: string) => void;
  clearWorkspaceFilters: () => void;
}

let hasUnflushedPrefs = false;

export const useAppStore = create<AppState>((set, get) => {
  const persistNow = () => {
    hasUnflushedPrefs = false;
    const state = get();
    persistWorkspacePrefs({
      viewMode: state.viewMode,
      searchMode: state.searchMode,
      sortMode: state.sortMode,
      typeFilter: state.typeFilter,
      hideMissing: state.hideMissing,
      showNotes: state.showNotes,
      showNestedContents: state.showNestedContents,
      workspaceFiltersOpen: state.workspaceFiltersOpen,
      cardSizeScale: state.cardSizeScale,
      iconSizeScale: state.iconSizeScale,
      listDensity: state.listDensity,
      tagFilterMode: state.tagFilterMode,
      uiFontScale: state.uiFontScale,
      cabinetOnlySelf: state.cabinetOnlySelf,
    });
  };

  return {
  tags: [],
  tagRelations: [],
  cabinets: [],
  cabinetsHydrated: false,
  selectedTagIds: [],
  excludedTagIds: [],
  selectedCabinetId: null,
  cabinetDir: null,
  cabinetFlat: false,
  showNestedContents: initialPrefs.showNestedContents ?? false,
  libraryBrowseRoot: null,
  libraryBrowseDir: null,
  sidebarTab: "tags",
  showFavorites: false,
  showRecent: false,
  searchQuery: "",
  searchInputValue: "",
  searchMode: initialPrefs.searchMode ?? "all",
  viewMode: initialPrefs.viewMode ?? "grid",
  listDensity: initialPrefs.listDensity ?? "comfortable",
  uiFontScale: initialPrefs.uiFontScale ?? DEFAULT_UI_FONT_SCALE,
  tagFilterMode: initialPrefs.tagFilterMode ?? "descendants",
  cabinetOnlySelf: initialPrefs.cabinetOnlySelf ?? false,
  sortMode: initialPrefs.sortMode ?? "smart",
  typeFilter: initialPrefs.typeFilter ?? "all",
  hideMissing: initialPrefs.hideMissing ?? false,
  showNotes: initialPrefs.showNotes ?? false,
  cardSizeScale: initialPrefs.cardSizeScale ?? 1,
  iconSizeScale: initialPrefs.iconSizeScale ?? 1,
  workspaceFiltersOpen: initialPrefs.workspaceFiltersOpen ?? false,
  sidebarHintDismissed: loadSidebarHintDismissed(),
  tagGraphOpen: false,
  commandPaletteOpen: false,
  shortcutsHelpOpen: false,
  previewItemId: null,
  noteEditorItemId: null,
  aliasEditorItemId: null,
  renameItemId: null,
  tagEditorItemId: null,
  batchAddTagOpen: false,
  batchRenameOpen: false,
  lastBatchRename: null,
  activityNotice: null,
  missingReviewOpen: false,
  relocateScanGen: 0,
  relocateCandidates: [],
  restartOverlay: null,

  setTags: (tags) => set((state) => sameTags(state.tags, tags) ? state : { tags }),
  setTagRelations: (relations) => set((state) => sameRelations(state.tagRelations, relations) ? state : { tagRelations: relations }),
  setCabinets: (cabinets) => set((state) => sameCabinets(state.cabinets, cabinets) ? state : { cabinets }),
  setSelectedTagIds: (ids) => set((state) => {
    // 空列表 = 回到「全部标签」，正选反选一起清空；非空时剔除与反选的重叠，维持互斥
    const nextExcluded = ids.length === 0
      ? []
      : state.excludedTagIds.filter((id) => !ids.includes(id));
    // 标签筛选可叠加在文件柜之上（柜内再按标签收窄），与收藏 / 最近使用互斥
    const unchanged = sameNumberArray(state.selectedTagIds, ids) &&
      sameNumberArray(state.excludedTagIds, nextExcluded) &&
      !state.showFavorites &&
      !state.showRecent;
    return unchanged
      ? state
      : { selectedTagIds: ids, excludedTagIds: nextExcluded, showFavorites: false, showRecent: false };
  }),

  toggleTagSelection: (id) =>
    set((state) => ({
      selectedTagIds: state.selectedTagIds.includes(id)
        ? state.selectedTagIds.filter((i) => i !== id)
        : [...state.selectedTagIds, id],
      // 正选与反选互斥：点选即撤销该标签的反选
      excludedTagIds: state.excludedTagIds.filter((i) => i !== id),
      showFavorites: false,
      showRecent: false,
    })),

  toggleTagExclusion: (id) =>
    set((state) => ({
      excludedTagIds: state.excludedTagIds.includes(id)
        ? state.excludedTagIds.filter((i) => i !== id)
        : [...state.excludedTagIds, id],
      // 反选与正选互斥：加入反选时从正选移除
      selectedTagIds: state.selectedTagIds.filter((i) => i !== id),
      showFavorites: false,
      showRecent: false,
    })),

  setSelectedCabinetId: (id) => set((state) =>
    state.selectedCabinetId === id &&
    state.selectedTagIds.length === 0 &&
    state.excludedTagIds.length === 0 &&
    !state.showFavorites &&
    !state.showRecent
      ? state
      : { selectedCabinetId: id, selectedTagIds: [], excludedTagIds: [], showFavorites: false, showRecent: false, cabinetDir: null, libraryBrowseRoot: null, libraryBrowseDir: null },
  ),

  setCabinetDir: (dir) => set((state) => (state.cabinetDir === dir ? state : { cabinetDir: dir })),
  setCabinetFlat: (flat) => set((state) => (state.cabinetFlat === flat ? state : { cabinetFlat: flat })),

  setSidebarTab: (tab) =>
    set((state) => (state.sidebarTab === tab ? state : { sidebarTab: tab })),

  setShowFavorites: (v) => set((state) =>
    state.showFavorites === v &&
    state.selectedCabinetId === null &&
    state.selectedTagIds.length === 0 &&
    state.excludedTagIds.length === 0 &&
    !state.showRecent
      ? state
      : { showFavorites: v, selectedCabinetId: null, selectedTagIds: [], excludedTagIds: [], showRecent: false, libraryBrowseRoot: null, libraryBrowseDir: null },
  ),

  setShowRecent: (v) => set((state) =>
    state.showRecent === v &&
    state.selectedCabinetId === null &&
    state.selectedTagIds.length === 0 &&
    state.excludedTagIds.length === 0 &&
    !state.showFavorites
      ? state
      : { showRecent: v, selectedCabinetId: null, selectedTagIds: [], excludedTagIds: [], showFavorites: false, libraryBrowseRoot: null, libraryBrowseDir: null },
  ),

  // 直接设置搜索词（跳过防抖）时同步即时输入值，保证"防抖待生效"指示不会误亮。
  // 防抖路径（useSearch）会先单独写 searchInputValue，等定时器到期再走这里收敛。
  setSearchQuery: (query) => set((state) =>
    state.searchQuery === query && state.searchInputValue === query
      ? state
      : { searchQuery: query, searchInputValue: query },
  ),
  setSearchInputValue: (value) => set((state) => state.searchInputValue === value ? state : { searchInputValue: value }),
  setSearchMode: (mode) => {
    if (get().searchMode === mode) return;
    set({ searchMode: mode });
    persistNow();
  },
  setViewMode: (mode) => {
    if (get().viewMode === mode) return;
    set({ viewMode: mode });
    persistNow();
  },
  setListDensity: (density) => {
    if (get().listDensity === density) return;
    set({ listDensity: density });
    persistNow();
  },
  setUiFontScale: (scale) => {
    if (!isUiFontScale(scale) || get().uiFontScale === scale) return;
    set({ uiFontScale: scale });
    applyUiFontScale(scale);
    // 快速窗 / 钉住视图从主题快照取根变量（含 --ui-font-scale）：改字号后立即重写快照，两窗同步
    saveThemeSnapshot();
    persistNow();
  },
  setTagFilterMode: (mode) => {
    if (get().tagFilterMode === mode) return;
    set({ tagFilterMode: mode });
    persistNow();
  },
  setCabinetOnlySelf: (onlySelf) => {
    if (get().cabinetOnlySelf === onlySelf) return;
    set({ cabinetOnlySelf: onlySelf });
    persistNow();
  },
  setSortMode: (mode) => {
    if (get().sortMode === mode) return;
    set({ sortMode: mode });
    persistNow();
  },
  setTypeFilter: (filter) => {
    if (get().typeFilter === filter) return;
    set({ typeFilter: filter });
    persistNow();
  },
  setHideMissing: (hide) => {
    if (get().hideMissing === hide) return;
    set({ hideMissing: hide });
    persistNow();
  },
  setShowNotes: (show) => {
    if (get().showNotes === show) return;
    set({ showNotes: show });
    persistNow();
  },
  setShowNestedContents: (show) => {
    if (get().showNestedContents === show) return;
    set({ showNestedContents: show });
    persistNow();
  },
  setLibraryBrowseRoot: (root) => set((state) => {
    if (state.libraryBrowseRoot === root) {
      return root === null && state.libraryBrowseDir !== null
        ? { libraryBrowseRoot: null, libraryBrowseDir: null }
        : state;
    }
    return { libraryBrowseRoot: root, libraryBrowseDir: null };
  }),
  setLibraryBrowseDir: (dir) => set((state) => (state.libraryBrowseDir === dir ? state : { libraryBrowseDir: dir })),
  setCardSizeScale: (scale, options) => {
    const next = clampSizeScale(scale, CARD_SIZE_SCALE_RANGE);
    if (get().cardSizeScale === next) return;
    set({ cardSizeScale: next });
    // 同步写 CSS 变量：ItemGrid 的列数重算 effect 运行于本次渲染之后，读取的已是新值
    applyCardSizeVars(next, get().iconSizeScale);
    // 滑杆拖动期 rAF 节流调用传 persist:false，松手才序列化（拖一次只写一次盘）；
    // 若拖动中途触发窗口关闭或系统关机，由 pagehide/beforeunload 兜底刷盘。
    if (options?.persist !== false) persistNow();
    else hasUnflushedPrefs = true;
  },
  setIconSizeScale: (scale, options) => {
    const next = clampSizeScale(scale, ICON_SIZE_SCALE_RANGE);
    if (get().iconSizeScale === next) return;
    set({ iconSizeScale: next });
    applyCardSizeVars(get().cardSizeScale, next);
    if (options?.persist !== false) persistNow();
    else hasUnflushedPrefs = true;
  },
  persistWorkspacePrefsNow: () => {
    persistNow();
  },
  setWorkspaceFiltersOpen: (open) => {
    if (get().workspaceFiltersOpen === open) return;
    set({ workspaceFiltersOpen: open });
    persistNow();
  },
  setActivityNotice: (notice) => {
    if (get().activityNotice === notice) return;
    set({ activityNotice: notice });
  },
  setSidebarHintDismissed: (dismissed) => {
    if (get().sidebarHintDismissed === dismissed) return;
    set({ sidebarHintDismissed: dismissed });
    persistSidebarHintDismissed(dismissed);
  },
  setTagGraphOpen: (open) => set((state) => state.tagGraphOpen === open ? state : { tagGraphOpen: open }),
  setCommandPaletteOpen: (open) => set((state) => state.commandPaletteOpen === open ? state : { commandPaletteOpen: open }),
  setShortcutsHelpOpen: (open) => set((state) => state.shortcutsHelpOpen === open ? state : { shortcutsHelpOpen: open }),
  setPreviewItemId: (id) => set((state) => state.previewItemId === id ? state : { previewItemId: id }),
  setNoteEditorItemId: (id) => set((state) => state.noteEditorItemId === id ? state : { noteEditorItemId: id }),
  setAliasEditorItemId: (id) => set((state) => state.aliasEditorItemId === id ? state : { aliasEditorItemId: id }),
  setRenameItemId: (id) => set((state) => state.renameItemId === id ? state : { renameItemId: id }),
  setTagEditorItemId: (id) => set((state) => state.tagEditorItemId === id ? state : { tagEditorItemId: id }),
  setBatchAddTagOpen: (open) => set((state) => state.batchAddTagOpen === open ? state : { batchAddTagOpen: open }),
  setBatchRenameOpen: (open) => set((state) => state.batchRenameOpen === open ? state : { batchRenameOpen: open }),
  setLastBatchRename: (entries) => set({ lastBatchRename: entries && entries.length > 0 ? entries : null }),
  setMissingReviewOpen: (open) => set((state) => state.missingReviewOpen === open ? state : { missingReviewOpen: open }),
  beginRelocateScan: () => {
    const gen = get().relocateScanGen + 1;
    set({ relocateScanGen: gen, relocateCandidates: [] });
    return gen;
  },
  applyRelocateScanResult: (gen, candidates) => set((state) => {
    if (gen !== state.relocateScanGen) return state;
    return { relocateCandidates: candidates };
  }),
  removeRelocateCandidates: (ids) => set((state) => {
    if (ids.length === 0) return state;
    const drop = new Set(ids);
    const next = state.relocateCandidates.filter((candidate) => !drop.has(candidate.id));
    return next.length === state.relocateCandidates.length ? state : { relocateCandidates: next };
  }),
  beginRestart: (message) => {
    set({ restartOverlay: { message, restartFailed: false } });
    // 自动重启；失败时遮罩切换为"请手动重启"，不再放回主界面
    //（后端写入已冻结，放回主界面只会让用户操作被静默丢弃）
    void db.restartApp().catch(() =>
      set((state) =>
        state.restartOverlay
          ? { restartOverlay: { ...state.restartOverlay, restartFailed: true } }
          : state,
      ),
    );
  },
  clearWorkspaceFilters: () => {
    set({
      selectedTagIds: [],
      excludedTagIds: [],
      selectedCabinetId: null,
      cabinetDir: null,
      showFavorites: false,
      showRecent: false,
      typeFilter: "all",
      hideMissing: false,
      libraryBrowseRoot: null,
      libraryBrowseDir: null,
      searchMode: "all",
      searchQuery: "",
      searchInputValue: "",
    });
    persistNow();
    if (typeof window !== "undefined") {
      window.dispatchEvent(new Event(SEARCH_RESET_EVENT));
    }
  },
  };
});

if (typeof window !== "undefined") {
  const flushDirtyPrefsOnClose = () => {
    if (hasUnflushedPrefs) {
      useAppStore.getState().persistWorkspacePrefsNow();
    }
  };
  window.addEventListener("pagehide", flushDirtyPrefsOnClose);
  window.addEventListener("beforeunload", flushDirtyPrefsOnClose);
}
