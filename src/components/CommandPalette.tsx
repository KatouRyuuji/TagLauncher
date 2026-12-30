import { useEffect, useMemo, useRef, useState } from "react";
import { itemDisplayName } from "../lib/itemDisplay";
import { createPortal } from "react-dom";
import {
  ArrowDownUp,
  Clock3,
  FilePlus2,
  Filter,
  FolderPlus,
  Grid3X3,
  Images,
  Info,
  Keyboard,
  List,
  PackageOpen,
  RefreshCw,
  RotateCcw,
  Undo2,
  Search,
  Settings2,
  Star,
  StickyNote,
  Tags,
  TriangleAlert,
  X,
  Zap,
  type LucideIcon,
} from "lucide-react";
import { useEscapeKey } from "../hooks/useEscapeKey";
import { useFocusTrap } from "../hooks/useFocusTrap";
import { pickFilesToAdd, pickFoldersToAdd } from "../lib/importDialogs";
import { filterCommandsByQuery, isImeKeyboardEvent, SORT_OPTIONS, TYPE_FILTERS, nextTypeFilter } from "../lib/itemQuery";
import { expandForTagFilter } from "../lib/tagFilter";
import { requestEditItemTags } from "../lib/tagEditIntent";
import { showToast } from "../lib/toast";
import { ensurePinyin, getPinyinFn } from "../lib/pinyinProvider";
import { buildDescendantsMap } from "../lib/tagGraph";
import { getItemsByIds, viewQuery, type ViewQueryArgs } from "../lib/db";
import { onCabinetItemsChanged } from "../lib/modApi";
import { focusWorkspaceSearch, resetWorkspaceSearchInput } from "../lib/workspaceChrome";
import { useAppStore } from "../stores/appStore";
import { getTypeLabel, getTypeDetail, truncatePathMiddle } from "../lib/itemUtils";
import { isMacPlatform } from "../lib/platform";
import type { ItemWithTags } from "../types";

const PALETTE_PRIMARY = new Set([
  "search",
  "grid",
  "icons",
  "list",
  "favorites",
  "recent",
  "clear",
  "missing-review",
  "add-files",
  "add-folders",
  "settings",
  "shortcuts",
  "edit-tags",
]);

/** 后端对象候选搜索防抖窗口（毫秒）：本地命令即时 0ms 响应，仅跨进程对象搜索做轻量合并 */
const ITEM_SEARCH_DEBOUNCE_MS = 80;

interface CommandDef {
  id: string;
  title: string;
  hint?: string;
  keywords: string;
  icon: LucideIcon;
  run: () => void;
}

interface CommandPaletteProps {
  selectedItemIds: number[];
  onLaunch: (id: number) => void;
  onAddItems: (paths: string[]) => Promise<void>;
  onRefresh: () => Promise<void>;
  onOpenSettings: () => void;
  onOpenAbout: () => void;
  /** 有可撤销的批量重命名时传入，命令列表显示「撤销上次批量重命名」 */
  onUndoBatchRename?: () => void;
}

/**
 * 外层门控：面板未打开时不挂载内部 15 个 store 订阅与 DAG 闭包计算，
 * 避免工作台每次单选/框选改变 `selectedItemIds` 时空转重算全部命令数组。
 */
export function CommandPalette(props: CommandPaletteProps) {
  const open = useAppStore((state) => state.commandPaletteOpen);
  if (!open) return null;
  return <CommandPaletteDialog {...props} />;
}

function CommandPaletteDialog({
  selectedItemIds,
  onLaunch,
  onAddItems,
  onRefresh,
  onOpenSettings,
  onOpenAbout,
  onUndoBatchRename,
}: CommandPaletteProps) {
  const setOpen = useAppStore((state) => state.setCommandPaletteOpen);
  const setViewMode = useAppStore((state) => state.setViewMode);
  const showNotes = useAppStore((state) => state.showNotes);
  const setShowNotes = useAppStore((state) => state.setShowNotes);
  const setNoteEditorItemId = useAppStore((state) => state.setNoteEditorItemId);
  const setShowFavorites = useAppStore((state) => state.setShowFavorites);
  const showFavorites = useAppStore((state) => state.showFavorites);
  const setShowRecent = useAppStore((state) => state.setShowRecent);
  const showRecent = useAppStore((state) => state.showRecent);
  const setSortMode = useAppStore((state) => state.setSortMode);
  const setTypeFilter = useAppStore((state) => state.setTypeFilter);
  const typeFilter = useAppStore((state) => state.typeFilter);
  const setTagGraphOpen = useAppStore((state) => state.setTagGraphOpen);
  const setShortcutsHelpOpen = useAppStore((state) => state.setShortcutsHelpOpen);
  const setPreviewItemId = useAppStore((state) => state.setPreviewItemId);
  const clearWorkspaceFilters = useAppStore((state) => state.clearWorkspaceFilters);
  const selectedTagIds = useAppStore((state) => state.selectedTagIds);
  const excludedTagIds = useAppStore((state) => state.excludedTagIds);
  const selectedCabinetId = useAppStore((state) => state.selectedCabinetId);
  const cabinetOnlySelf = useAppStore((state) => state.cabinetOnlySelf);
  const tagRelations = useAppStore((state) => state.tagRelations);
  const tagFilterMode = useAppStore((state) => state.tagFilterMode);

  const [query, setQuery] = useState("");
  // 非 IME 组合态下的即时本地过滤词（0ms 延迟过滤内存命令）
  const [commandQuery, setCommandQuery] = useState("");
  // 防抖后的对象搜索词（仅对 ≥2 字符触发单趟 viewQuery IPC）
  const [debouncedItemQuery, setDebouncedItemQuery] = useState("");
  const [pinyinReady, setPinyinReady] = useState(() => getPinyinFn() !== null);
  const [active, setActive] = useState(0);

  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const composingRef = useRef(false);
  const activeSourceRef = useRef<"keyboard" | "mouse">("keyboard");
  const debounceRef = useRef<ReturnType<typeof setTimeout>>(undefined);
  const lastScheduledRef = useRef("");
  const trapRef = useFocusTrap<HTMLDivElement>({ active: true, autoFocus: false });

  useEffect(() => {
    if (pinyinReady) return;
    let cancelled = false;
    void ensurePinyin()
      .then(() => {
        if (!cancelled) setPinyinReady(true);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [pinyinReady]);

  // 对象候选收窄与工作台同一口径：收藏 > 最近使用 > 文件柜 > 全量，再按选中标签（含后代闭包）
  // 与类型筛选；不隐藏夹内对象、关联柜不按目录分层（面板查的是「范围内全部」）。
  const descendantsMap = useMemo(() => buildDescendantsMap(tagRelations), [tagRelations]);
  const paletteArgs = useMemo((): Omit<ViewQueryArgs, "query"> => {
    const expand = expandForTagFilter(tagFilterMode !== "direct", descendantsMap);
    const group = (id: number) => (expand ? [...expand(id)] : [id]);
    const scope = showFavorites ? "favorites" : showRecent ? "recent" : selectedCabinetId !== null ? "cabinet" : "all";
    return {
      scope,
      cabinetId: scope === "cabinet" ? selectedCabinetId : null,
      cabinetOnlySelf: scope === "cabinet" && cabinetOnlySelf,
      selectedGroups: selectedTagIds.map(group),
      excludedGroups: excludedTagIds.map(group),
      typeFilter,
      hideMissing: false,
      sortMode: "smart",
      showNestedContents: true,
      libraryBrowseRoot: null,
      libraryBrowseDir: null,
      cabinetDir: null,
      cabinetFlat: true,
      mode: "all",
      refreeze: false,
    };
  }, [showFavorites, showRecent, selectedCabinetId, cabinetOnlySelf, selectedTagIds, excludedTagIds, descendantsMap, tagFilterMode, typeFilter]);

  const multiSelected = selectedItemIds.length > 1;
  const selectedIdsRef = useRef(selectedItemIds);
  selectedIdsRef.current = selectedItemIds;
  const isMac = isMacPlatform();

  const commands = useMemo<CommandDef[]>(() => [
    { id: "search", title: "聚焦搜索", hint: "/", keywords: "search 搜索 find", icon: Search, run: () => focusWorkspaceSearch() },
    { id: "grid", title: "网格视图", hint: isMac ? "⌘+G" : "Ctrl+G", keywords: "grid 网格", icon: Grid3X3, run: () => setViewMode("grid") },
    { id: "icons", title: "大图标视图", hint: isMac ? "⌘+I" : "Ctrl+I", keywords: "icons 大图标 封面", icon: Images, run: () => setViewMode("icons") },
    { id: "list", title: "列表视图", hint: isMac ? "⌘+L" : "Ctrl+L", keywords: "list 列表", icon: List, run: () => setViewMode("list") },
    { id: "favorites", title: showFavorites ? "退出收藏夹" : "打开收藏夹", keywords: "favorite 收藏 星标", icon: Star, run: () => setShowFavorites(!showFavorites) },
    { id: "recent", title: showRecent ? "退出最近使用" : "最近使用", keywords: "recent 最近 历史", icon: Clock3, run: () => setShowRecent(!showRecent) },
    { id: "clear", title: "清空筛选", keywords: "clear 重置 筛选", icon: RotateCcw, run: () => { clearWorkspaceFilters(); resetWorkspaceSearchInput(); } },
    { id: "missing-review", title: "查看失效项目", keywords: "missing 失效 丢失 找回", icon: TriangleAlert, run: () => useAppStore.getState().setMissingReviewOpen(true) },
    ...(onUndoBatchRename
      ? [{ id: "undo-batch-rename", title: "撤销上次批量重命名", keywords: "undo rename 撤销 重命名 改名", icon: Undo2, run: onUndoBatchRename }]
      : []),
    ...SORT_OPTIONS.map((option) => ({
      id: `sort-${option.value}`,
      title: `排序：${option.label}`,
      keywords: `sort 排序 ${option.label} ${option.value}`,
      icon: ArrowDownUp,
      run: () => setSortMode(option.value),
    })),
    ...TYPE_FILTERS.map((filter) => ({
      id: `type-${filter.value}`,
      title: filter.value === "all" ? "取消类型筛选" : `筛选${filter.label}`,
      keywords: `filter 类型 ${filter.label} ${filter.value}`,
      icon: Filter,
      run: () => setTypeFilter(nextTypeFilter(typeFilter, filter.value)),
    })),
    { id: "add-files", title: "添加文件", keywords: "import 导入 添加 文件", icon: FilePlus2, run: () => { void pickFilesToAdd().then((paths) => { if (paths) void onAddItems(paths); }); } },
    { id: "add-folders", title: "添加文件夹", keywords: "import 导入 添加 文件夹", icon: FolderPlus, run: () => { void pickFoldersToAdd().then((paths) => { if (paths) void onAddItems(paths); }); } },
    { id: "refresh", title: "刷新", keywords: "refresh 刷新 reload", icon: RefreshCw, run: () => { void onRefresh(); } },
    { id: "settings", title: "打开设置", hint: isMac ? "⌘+," : "Ctrl+,", keywords: "settings 设置 偏好", icon: Settings2, run: onOpenSettings },
    { id: "graph", title: "打开标签图谱", keywords: "graph 图谱 关系", icon: Tags, run: () => setTagGraphOpen(true) },
    { id: "edit-tags", title: multiSelected ? "为选中项加入标签" : "管理选中项标签", hint: isMac ? "⌘+T" : "Ctrl+T", keywords: "tag 标签 打标 批量", icon: Tags, run: () => {
      if (!requestEditItemTags(selectedIdsRef.current)) showToast("先选中要打标的对象", "info");
    } },
    { id: "toggle-notes", title: showNotes ? "隐藏备注" : "显示备注", hint: isMac ? "⌘+Shift+N" : "Ctrl+Shift+N", keywords: "note 备注 注释 显示 隐藏", icon: StickyNote, run: () => setShowNotes(!showNotes) },
    { id: "edit-note", title: "查看 / 编辑选中项备注", hint: isMac ? "⌘+N" : "Ctrl+N", keywords: "note 备注 注释 查看 编辑", icon: StickyNote, run: () => {
      const id = selectedIdsRef.current[selectedIdsRef.current.length - 1];
      if (id != null) setNoteEditorItemId(id);
      else showToast("先选中要查看或编辑备注的对象", "info");
    } },
    { id: "shortcuts", title: "快捷键一览", hint: "?", keywords: "shortcut 快捷键 help", icon: Keyboard, run: () => setShortcutsHelpOpen(true) },
    { id: "about", title: "关于 TagLauncher", keywords: "about 关于 欢迎", icon: Info, run: onOpenAbout },
  ], [
    clearWorkspaceFilters,
    isMac,
    multiSelected,
    onAddItems,
    onOpenAbout,
    onOpenSettings,
    onRefresh,
    onUndoBatchRename,
    setNoteEditorItemId,
    setShowFavorites,
    setShowNotes,
    setShowRecent,
    showFavorites,
    showNotes,
    showRecent,
    setSortMode,
    setTagGraphOpen,
    setTypeFilter,
    typeFilter,
    setShortcutsHelpOpen,
    setViewMode,
  ]);

  const matchedCommands = useMemo(() => {
    // 依赖 pinyinReady 确保首次分片就绪后自动重筛拼音词
    void pinyinReady;
    const q = commandQuery.trim();
    if (!q) return commands.filter((command) => PALETTE_PRIMARY.has(command.id));
    return filterCommandsByQuery(commands, q);
  }, [commands, commandQuery, pinyinReady]);

  // 对象候选搜索固定用「全部」模式（名称+标签均可命中），≥2 字符才起搜。
  // 直接复用后端 view_query 返回的首页 items（已填充缓存图标与 asset 范围），将两次串行 IPC 合并为单趟 IPC；
  // 仅当测试桩省略 items 字段时回退 getItemsByIds。
  const itemSearchQuery = debouncedItemQuery.trim().length >= 2 ? debouncedItemQuery.trim() : "";
  const [matchedItems, setMatchedItems] = useState<ItemWithTags[]>([]);
  const [cabinetEpoch, setCabinetEpoch] = useState(0);
  useEffect(() => {
    if (selectedCabinetId === null) return;
    return onCabinetItemsChanged((cabinetId) => {
      if (cabinetId === selectedCabinetId) setCabinetEpoch((n) => n + 1);
    });
  }, [selectedCabinetId]);

  useEffect(() => {
    if (!itemSearchQuery) {
      setMatchedItems([]);
      return;
    }
    let cancelled = false;
    void viewQuery({ ...paletteArgs, query: itemSearchQuery })
      .then(({ ids, items }) => {
        if (cancelled) return [];
        if (Array.isArray(items) && (items.length > 0 || ids.length === 0)) {
          return items.slice(0, 8);
        }
        return getItemsByIds(ids.slice(0, 8), false);
      })
      .then((items) => {
        if (!cancelled) setMatchedItems(items);
      })
      .catch(() => {
        if (!cancelled) setMatchedItems([]);
      });
    return () => {
      cancelled = true;
    };
  }, [itemSearchQuery, paletteArgs, cabinetEpoch]);

  type Row = { kind: "command"; command: CommandDef } | { kind: "item"; item: ItemWithTags };
  const rows = useMemo<Row[]>(() => {
    const next: Row[] = matchedCommands.map((command) => ({ kind: "command", command }));
    for (const entry of matchedItems) next.push({ kind: "item", item: entry });
    return next;
  }, [matchedCommands, matchedItems]);

  useEffect(() => {
    const frame = window.requestAnimationFrame(() => inputRef.current?.focus());
    return () => {
      window.cancelAnimationFrame(frame);
      if (debounceRef.current) clearTimeout(debounceRef.current);
    };
  }, []);

  const applyInputQuery = (value: string) => {
    activeSourceRef.current = "keyboard";
    setCommandQuery(value);
    setActive(0);
    lastScheduledRef.current = value;
    if (debounceRef.current) clearTimeout(debounceRef.current);
    if (value.trim().length < 2) {
      setDebouncedItemQuery("");
      return;
    }
    debounceRef.current = setTimeout(() => {
      if (lastScheduledRef.current !== value) return;
      setDebouncedItemQuery(value);
    }, ITEM_SEARCH_DEBOUNCE_MS);
  };

  useEffect(() => {
    if (activeSourceRef.current === "mouse") return;
    const row = listRef.current?.querySelector("[data-active-row]");
    if (row instanceof HTMLElement) {
      row.scrollIntoView({ block: "nearest" });
    }
  }, [active, rows]);

  // Esc 两级：有查询词先清空（再按才关面板），无词直接关
  useEscapeKey(() => {
    if (query) {
      if (debounceRef.current) clearTimeout(debounceRef.current);
      lastScheduledRef.current = "";
      setQuery("");
      setCommandQuery("");
      setDebouncedItemQuery("");
      setActive(0);
      return;
    }
    setOpen(false);
  }, true);

  const safeActive = rows.length === 0 ? 0 : Math.min(active, rows.length - 1);

  const runRow = (row: Row | undefined) => {
    if (!row) return;
    setOpen(false);
    if (row.kind === "command") {
      row.command.run();
      return;
    }
    onLaunch(row.item.id);
  };

  const handleKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (isImeKeyboardEvent(event)) return;
    if (event.key === "ArrowDown") {
      event.preventDefault();
      if (rows.length === 0) return;
      activeSourceRef.current = "keyboard";
      setActive((current) => (Math.min(current, rows.length - 1) + 1) % rows.length);
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      if (rows.length === 0) return;
      activeSourceRef.current = "keyboard";
      setActive((current) => (Math.min(current, rows.length - 1) - 1 + rows.length) % rows.length);
    } else if (event.key === "Enter") {
      event.preventDefault();
      runRow(rows[safeActive]);
    } else if (event.key === "Tab") {
      const row = rows[safeActive];
      if (row?.kind === "item") {
        event.preventDefault();
        setOpen(false);
        setPreviewItemId(row.item.id);
      }
    }
  };

  return createPortal(
    <div
      data-command-palette=""
      data-workspace-overlay=""
      role="dialog"
      aria-modal="true"
      aria-label="命令面板"
      className="fixed inset-0 flex items-start justify-center px-3 pt-[10vh] sm:px-4"
      style={{ backgroundColor: "var(--overlay-bg)", zIndex: "var(--z-command-palette)" }}
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) setOpen(false);
      }}
    >
      <div
        ref={trapRef}
        className="modal-surface flex w-full max-w-[620px] flex-col overflow-hidden shadow-[var(--shadow-dropdown)]"
        onMouseDown={(event) => event.stopPropagation()}
      >
        <div className="flex items-center gap-3 border-b border-[var(--line-hairline)] px-4 py-3">
          <div className="flex h-8 w-8 shrink-0 items-center justify-center rounded-[var(--radius-sm)] bg-[var(--accent-primary-bg)] text-[var(--accent-primary)]">
            <Zap aria-hidden="true" size={17} strokeWidth={1.8} />
          </div>
          <Search aria-hidden="true" size={17} strokeWidth={1.8} className="shrink-0 text-[var(--text-faint)]" />
          <input
            ref={inputRef}
            value={query}
            onCompositionStart={() => {
              composingRef.current = true;
            }}
            onCompositionEnd={(event) => {
              composingRef.current = false;
              const value = event.currentTarget.value;
              setQuery(value);
              applyInputQuery(value);
            }}
            onChange={(event) => {
              const value = event.target.value;
              setQuery(value);
              if (composingRef.current) return;
              applyInputQuery(value);
            }}
            onKeyDown={handleKeyDown}
            placeholder={
              selectedCabinetId !== null || selectedTagIds.length > 0 || excludedTagIds.length > 0 || showFavorites || showRecent || typeFilter !== "all"
                ? "在当前筛选范围内搜索命令或项目…"
                : "搜索命令或项目…"
            }
            aria-label="搜索命令或项目"
            className="min-w-0 flex-1 bg-transparent text-[length:calc(15px*var(--ui-font-scale,1))] text-[var(--text-primary)] placeholder-[var(--text-placeholder)] outline-none"
          />
          <button
            type="button"
            className="icon-button shrink-0"
            title="关闭命令面板"
            aria-label="关闭命令面板"
            onClick={() => setOpen(false)}
          >
            <X aria-hidden="true" size={16} strokeWidth={1.8} />
          </button>
        </div>
        <div ref={listRef} aria-label="命令 / 项目" className="max-h-[min(58vh,460px)] overflow-y-auto p-1.5">
          {rows.length === 0 && (
            <p className="px-3 py-6 text-center text-sm text-[var(--text-muted)]">没有匹配的命令或项目</p>
          )}
          {rows.map((row, index) => {
            const selected = index === safeActive;
            if (row.kind === "command") {
              const Icon = row.command.icon;
              return (
                <button
                  key={row.command.id}
                  type="button"
                  data-active-row={selected ? "" : undefined}
                  onMouseEnter={() => {
                    activeSourceRef.current = "mouse";
                    setActive((prev) => (prev === index ? prev : index));
                  }}
                  onClick={() => runRow(row)}
                  className={`flex min-h-10 w-full items-center gap-3 rounded-[var(--radius-sm)] px-3 py-2 text-left text-sm ${
                    selected ? "row-selected" : "text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                  }`}
                >
                  <Icon aria-hidden="true" size={16} strokeWidth={1.8} className="shrink-0" />
                  <span className="min-w-0 flex-1 truncate">{row.command.title}</span>
                  {row.command.hint && <kbd className="kbd shrink-0">{row.command.hint}</kbd>}
                </button>
              );
            }
            return (
              <button
                key={`item-${row.item.id}`}
                type="button"
                data-active-row={selected ? "" : undefined}
                onMouseEnter={() => {
                  activeSourceRef.current = "mouse";
                  setActive((prev) => (prev === index ? prev : index));
                }}
                onClick={() => runRow(row)}
                className={`flex min-h-12 w-full items-center gap-3 rounded-[var(--radius-sm)] px-3 py-2 text-left text-sm ${
                  selected ? "row-selected" : "text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                }`}
                title={row.item.path}
              >
                <PackageOpen aria-hidden="true" size={17} strokeWidth={1.8} className="row-sub shrink-0 text-[var(--text-faint)]" />
                <span className="min-w-0 flex-1">
                  <span className="flex items-center gap-1.5">
                    <span className="min-w-0 truncate">{itemDisplayName(row.item)}</span>
                    {row.item.is_missing && (
                      <span
                        className="inline-flex shrink-0 items-center gap-0.5 rounded-[var(--radius-sm)] border border-[color-mix(in_srgb,var(--color-warning)_65%,transparent)] bg-[var(--status-warning-bg)] px-1 py-0.5 text-[length:calc(11px*var(--ui-font-scale,1))] font-semibold leading-none text-[var(--color-warning-ink)]"
                        title="文件已丢失或移动到其他磁盘"
                      >
                        <TriangleAlert className="h-2.5 w-2.5" aria-hidden="true" />
                        失效
                      </span>
                    )}
                  </span>
                  <span
                    className={`row-sub mt-0.5 block truncate text-[length:calc(13px*var(--ui-font-scale,1))] leading-4 text-[var(--text-faint)] ${
                      row.item.is_missing ? "line-through" : ""
                    }`}
                  >
                    {truncatePathMiddle(row.item.path)}
                  </span>
                </span>
                <span className="row-sub shrink-0 text-[length:calc(13px*var(--ui-font-scale,1))] text-[var(--text-faint)]" title={getTypeDetail(row.item.type)}>{getTypeLabel(row.item.type)}</span>
              </button>
            );
          })}
        </div>
        <div className="flex min-h-8 items-center justify-between border-t border-[var(--line-hairline)] px-4 text-[length:calc(12px*var(--ui-font-scale,1))] text-[var(--text-faint)]">
          <span>↑↓ 选择 · Enter 执行 · Esc 关闭</span>
          <span className="data-readout">{matchedCommands.length} 命令 · {matchedItems.length} 项目</span>
        </div>
      </div>
    </div>,
    document.body,
  );
}
