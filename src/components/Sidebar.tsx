import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import {
  ChevronDown,
  ChevronRight,
  Clock,
  Folder,
  FolderSync,
  GitFork,
  Info,
  ListTree,
  Library,
  Network,
  Plus,
  RefreshCw,
  Star,
  Tag as TagIcon,
  X,
  type LucideIcon,
} from "lucide-react";
import { TagEditor } from "./TagEditor";
import { TagRelationsEditor } from "./TagRelationsEditor";
import { SidebarThemeSwitcher } from "./SidebarThemeSwitcher";
import { resolvePanel, destroyPanel } from "../lib/panelRegistry";
import { filterCollapsedTagRows, flattenTagTree } from "../lib/tagTree";
import { compareSortOrder, moveBeside } from "../lib/sidebarOrder";
import { cabinetPathLabel, canNestCabinet, flattenCabinetTree, parentCandidates } from "../lib/cabinetTree";
import { scopedTagSearch, scopeSearchKey } from "../lib/tagScopeSearch";
import { TagScopeNotice } from "./TagScopeNotice";
import {
  createHierarchyDropResolver,
  describeParentChange,
  type HierarchyDropTarget,
} from "../lib/tagHierarchyDrag";
import { compareNames } from "../lib/itemQuery";
import { matchesNameQuery } from "../lib/nameMatch";
import { findTagByNameInsensitive } from "../lib/tagNames";
import { ensurePinyin, getPinyinFn } from "../lib/pinyinProvider";
import { onCabinetItemsChanged } from "../lib/modApi";
import { useImeComposition } from "../hooks/useImeComposition";
import * as db from "../lib/db";
import {
  beginInternalPointerDrag,
  findClosestNumberDataAttribute,
} from "../lib/internalPointerDrag";
import { useAppStore } from "../stores/appStore";
import { showToast } from "../lib/toast";
import {
  shouldSuppressInternalDragClick,
  useInternalDragStore,
} from "../stores/internalDragStore";
import type { Cabinet, Tag } from "../types";
import type { LibraryStats } from "../lib/db";
import type { PanelDescriptor } from "../types/panel";

interface SidebarProps {
  mobileOpen?: boolean;
  /** 主工作区加载中：标签/文件柜列表渲染骨架行，不提前定论「暂无」 */
  loading?: boolean;
  tags: Tag[];
  cabinets: Cabinet[];
  onAddTag: (name: string, color: string) => Promise<Tag>;
  onUpdateTag: (id: number, name: string, color: string) => Promise<void>;
  onRemoveTag: (id: number) => Promise<void>;
  onAddCabinet: (name: string, color: string) => Promise<unknown>;
  onUpdateCabinet: (id: number, name: string, color: string) => Promise<void>;
  onRemoveCabinet: (id: number) => Promise<void>;
  /** 按给定 id 顺序写入侧栏手动顺序 */
  onReorderTags: (ids: number[]) => Promise<void>;
  onReorderCabinets: (ids: number[]) => Promise<void>;
  /** 关联 / 解除文件柜的磁盘文件夹 */
  onSetCabinetFolder?: (id: number, folder: string | null) => Promise<void>;
  /** 设置父柜（null = 顶层；F16 嵌套） */
  onSetCabinetParent?: (id: number, parentId: number | null) => Promise<void>;
  onAddTagToItem: (itemId: number, tagId: number) => Promise<void>;
  onAddTagRelation: (parentId: number, childId: number) => Promise<void>;
  onRemoveTagRelation: (parentId: number, childId: number) => Promise<void>;
  /** 「编辑层级」拖动：加边 / 换边 / 移到顶层（一个事务，F14） */
  onMoveTagParent: (childId: number, fromParentId: number | null, toParentId: number | null) => Promise<void>;
  /** 库计数（后端按全库算；侧栏不持有对象数据） */
  stats: LibraryStats | null;
  /** 数据代：对象数据变化时递增（关系编辑器的关联对象据此重取） */
  dataEpoch: number;
  modPanels?: PanelDescriptor[];
}

/** 标签区加载骨架条的宽度循环（错落宽度模拟真实标签行长度不一） */
const SIDEBAR_SKELETON_WIDTHS = ["w-[92%]", "w-[64%]", "w-[80%]", "w-[52%]"] as const;
/** 大规模标签列表虚拟化阈值：小列表与无视口高度的测试环境保持直接平铺渲染，超阈值且容器就绪时只挂载可视行 */
const SIDEBAR_TAG_VIRTUAL_THRESHOLD = 100;
const SIDEBAR_TAG_ROW_PITCH = 34;

const ACTIVE_TAG_STYLE = {
  borderColor: "transparent",
  backgroundColor: "var(--accent-primary-bg)",
} as const;

const ACTIVE_CABINET_STYLE = {
  boxShadow: "inset 3px 0 0 var(--accent-primary)",
} as const;

interface SidebarTagRowProps {
  tag: Tag;
  depth: 0 | 1 | 2;
  hasChildren: boolean;
  parentId: number | null;
  pathKey: string;
  active: boolean;
  excluded: boolean;
  collapsed: boolean;
  canCollapse: boolean;
  count: number;
  isDraggingAny: boolean;
  insertAfter: boolean | null;
  parentDropMode: "blocked" | "move" | "add" | null;
  parentDropBlocked: string | null;
  onToggleCollapse: (pathKey: string) => void;
  onPointerDown: (event: React.PointerEvent<HTMLElement>, tag: Tag, parentId: number | null) => void;
  onClick: (event: React.MouseEvent, tagId: number) => void;
  onEdit: (tag: Tag) => void;
}

const SidebarTagRow = memo(function SidebarTagRow({
  tag,
  depth,
  hasChildren,
  parentId,
  pathKey,
  active,
  excluded,
  collapsed,
  canCollapse,
  count,
  isDraggingAny,
  insertAfter,
  parentDropMode,
  parentDropBlocked,
  onToggleCollapse,
  onPointerDown,
  onClick,
  onEdit,
}: SidebarTagRowProps) {
  return (
    <div
      className={`relative flex h-8 min-w-0 items-center gap-0.5 ${depth === 1 ? "ml-3" : depth === 2 ? "ml-6" : ""}`}
    >
      {insertAfter !== null && <InsertLine after={insertAfter} />}
      {parentDropMode !== null && (
        <span
          data-tag-parent-drop={parentDropMode}
          title={parentDropBlocked ?? undefined}
          aria-hidden="true"
          className={`pointer-events-none absolute inset-0 rounded-[var(--radius-sm)] border-2 ${
            parentDropMode === "blocked" ? "border-[var(--color-danger-ink)]" : "border-[var(--accent-primary)]"
          }`}
        />
      )}
      {canCollapse ? (
        <button
          type="button"
          aria-label={`${collapsed ? "展开" : "折叠"} ${tag.name}的下级标签`}
          aria-expanded={!collapsed}
          onClick={() => onToggleCollapse(pathKey)}
          className="flex h-7 w-6 shrink-0 items-center justify-center rounded-[var(--radius-sm)] text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          {collapsed
            ? <ChevronRight className="h-3.5 w-3.5" strokeWidth={1.8} aria-hidden="true" />
            : <ChevronDown className="h-3.5 w-3.5" strokeWidth={1.8} aria-hidden="true" />}
        </button>
      ) : (
        <span className="w-6 shrink-0" aria-hidden="true" />
      )}
      <button
        type="button"
        data-tag-row-id={tag.id}
        data-tag-parent-id={parentId ?? ""}
        aria-pressed={active}
        aria-label={excluded ? `${tag.name}（已排除）` : undefined}
        style={active ? ACTIVE_TAG_STYLE : undefined}
        onPointerDown={(event) => onPointerDown(event, tag, parentId)}
        onClick={(event) => onClick(event, tag.id)}
        title={isDraggingAny ? undefined : `${tag.name}。${hasChildren ? "单击筛选并包含下级标签；Alt+单击排除" : "单击筛选；Alt+单击排除"}`}
        onKeyDown={(event) => {
          if (event.key === "F2" || event.key === "Delete") {
            event.preventDefault();
            onEdit(tag);
          }
        }}
        onContextMenu={(event) => {
          event.preventDefault();
          onEdit(tag);
        }}
        className={`group/tag flex h-8 min-w-0 flex-1 cursor-grab items-center gap-2 rounded-[var(--radius-sm)] border px-2.5 text-left transition-colors active:cursor-grabbing ${
          active
            ? "font-semibold text-[var(--text-primary)]"
            : excluded
              ? "border-transparent text-[var(--text-faint)]"
              : "border-transparent text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        }`}
      >
        <span
          data-tag-color-mark=""
          className="h-[10px] w-[10px] shrink-0 rounded-[3px]"
          style={{
            backgroundColor: excluded
              ? "var(--text-faint)"
              : tag.color,
          }}
          aria-hidden="true"
        />
        <span className={`min-w-0 flex-1 truncate text-[length:calc(13px*var(--ui-font-scale,1))] ${depth === 0 ? "font-medium" : "font-normal"} ${excluded ? "line-through" : ""}`}>{tag.name}</span>
        <NavCount value={count} />
      </button>
    </div>
  );
});

interface SidebarCabinetRowProps {
  cabinet: Cabinet;
  depth: number;
  hasChildren: boolean;
  collapsed: boolean;
  hasAnyNested: boolean;
  active: boolean;
  hovered: boolean;
  nestInto: boolean;
  insertAfter: boolean | null;
  count: number;
  onToggleCollapse: (id: number, collapse?: boolean) => void;
  onPointerDown: (event: React.PointerEvent<HTMLElement>, cabinet: Cabinet) => void;
  onClick: (id: number) => void;
  onEdit: (cabinet: Cabinet) => void;
}

const SidebarCabinetRow = memo(function SidebarCabinetRow({
  cabinet,
  depth,
  hasChildren,
  collapsed,
  hasAnyNested,
  active,
  hovered,
  nestInto,
  insertAfter,
  count,
  onToggleCollapse,
  onPointerDown,
  onClick,
  onEdit,
}: SidebarCabinetRowProps) {
  return (
    <div
      className="relative flex items-center"
      style={{ paddingLeft: depth * 14 }}
      data-cabinet-depth={depth}
    >
      {hasChildren ? (
        <button
          type="button"
          className="icon-button h-6 w-5 shrink-0"
          data-testid={`cabinet-toggle-${cabinet.id}`}
          aria-label={collapsed ? `展开「${cabinet.name}」的子柜` : `折叠「${cabinet.name}」的子柜`}
          aria-expanded={!collapsed}
          onClick={() => onToggleCollapse(cabinet.id)}
        >
          {collapsed
            ? <ChevronRight className="h-3.5 w-3.5" strokeWidth={1.8} aria-hidden="true" />
            : <ChevronDown className="h-3.5 w-3.5" strokeWidth={1.8} aria-hidden="true" />}
        </button>
      ) : (
        hasAnyNested && <span className="w-5 shrink-0" aria-hidden="true" />
      )}
      <button
        type="button"
        data-drop-item-cabinet-id={cabinet.id}
        data-cabinet-parent-id={cabinet.parent_id ?? ""}
        aria-pressed={active}
        aria-expanded={hasChildren ? !collapsed : undefined}
        style={active ? ACTIVE_CABINET_STYLE : undefined}
        onPointerDown={(event) => onPointerDown(event, cabinet)}
        onClick={() => onClick(cabinet.id)}
        onContextMenu={(event) => {
          event.preventDefault();
          onEdit(cabinet);
        }}
        onKeyDown={(event) => {
          if (event.key === "F2" || event.key === "Delete") {
            event.preventDefault();
            onEdit(cabinet);
          } else if (hasChildren && (event.key === "ArrowRight" || event.key === "ArrowLeft")) {
            event.preventDefault();
            onToggleCollapse(cabinet.id, event.key === "ArrowLeft");
          }
        }}
        className={`relative flex h-8 min-w-0 flex-1 cursor-grab items-center gap-2 rounded-[var(--radius-sm)] border px-2.5 text-left transition-colors active:cursor-grabbing ${
          nestInto
            ? "border-[var(--accent-primary)] bg-[var(--accent-primary-bg-light)] text-[var(--accent-primary-ink)]"
            : hovered
              ? "border-transparent bg-[var(--accent-primary-bg-light)] text-[var(--accent-primary-ink)]"
              : active
                ? "border-transparent bg-[var(--accent-primary-bg)] font-semibold text-[var(--text-primary)]"
                : "border-transparent text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        }`}
        data-nest-target={nestInto ? "" : undefined}
      >
        <span
          className="h-2.5 w-2.5 shrink-0 rounded-[2px] ring-1 ring-[color-mix(in_srgb,var(--border-strong)_42%,transparent)]"
          style={{ backgroundColor: cabinet.color }}
          aria-hidden="true"
        />
        <span className="min-w-0 flex-1 truncate text-[length:calc(13px*var(--ui-font-scale,1))] font-medium" title={cabinet.name}>{cabinet.name}</span>
        {cabinet.folder_path && <LinkedFolderMark cabinet={cabinet} />}
        {insertAfter !== null && <InsertLine after={insertAfter} />}
        <NavCount value={count} />
      </button>
    </div>
  );
});

export function Sidebar({
  mobileOpen = false,
  loading = false,
  tags,
  cabinets,
  onAddTag,
  onUpdateTag,
  onRemoveTag,
  onAddCabinet,
  onUpdateCabinet,
  onRemoveCabinet,
  onReorderTags,
  onReorderCabinets,
  onSetCabinetFolder,
  onSetCabinetParent,
  onAddTagToItem,
  onAddTagRelation,
  onRemoveTagRelation,
  onMoveTagParent,
  stats,
  dataEpoch,
  modPanels = [],
}: SidebarProps) {
  const selectedTagIds = useAppStore((state) => state.selectedTagIds);
  const excludedTagIds = useAppStore((state) => state.excludedTagIds);
  const tagRelations = useAppStore((state) => state.tagRelations);
  const toggleTagSelection = useAppStore((state) => state.toggleTagSelection);
  const toggleTagExclusion = useAppStore((state) => state.toggleTagExclusion);
  const setSelectedTagIds = useAppStore((state) => state.setSelectedTagIds);
  const setTagGraphOpen = useAppStore((state) => state.setTagGraphOpen);
  const selectedCabinetId = useAppStore((state) => state.selectedCabinetId);
  const setSelectedCabinetId = useAppStore((state) => state.setSelectedCabinetId);
  const sidebarTab = useAppStore((state) => state.sidebarTab);
  const setSidebarTab = useAppStore((state) => state.setSidebarTab);
  const sidebarHintDismissed = useAppStore((state) => state.sidebarHintDismissed);
  const setSidebarHintDismissed = useAppStore((state) => state.setSidebarHintDismissed);
  const showFavorites = useAppStore((state) => state.showFavorites);
  const setShowFavorites = useAppStore((state) => state.setShowFavorites);
  const showRecent = useAppStore((state) => state.showRecent);
  const setShowRecent = useAppStore((state) => state.setShowRecent);
  const setLibraryBrowseRoot = useAppStore((state) => state.setLibraryBrowseRoot);
  const activeDragKind = useInternalDragStore((state) => state.drag?.kind ?? null);
  const hoveredCabinetId = useInternalDragStore((state) =>
    state.drag?.kind === "item" && state.hoverTarget?.kind === "item-cabinet"
      ? state.hoverTarget.cabinetId
      : null,
  );
  const hoveredFavorites = useInternalDragStore((state) =>
    state.drag?.kind === "item" && state.hoverTarget?.kind === "item-favorites",
  );
  const tagInsert = useInternalDragStore((state) =>
    state.hoverTarget?.kind === "sidebar-tag" ? state.hoverTarget : null,
  );
  const parentDrop = useInternalDragStore((state) =>
    state.hoverTarget?.kind === "tag-parent" ? state.hoverTarget : null,
  );
  const rootDrop = useInternalDragStore((state) =>
    state.hoverTarget?.kind === "tag-root" ? state.hoverTarget : null,
  );
  const [hierarchyEditing, setHierarchyEditing] = useState(false);
  const cabinetInsert = useInternalDragStore((state) =>
    state.hoverTarget?.kind === "sidebar-cabinet" ? state.hoverTarget : null,
  );

  const [editingTag, setEditingTag] = useState<Tag | null>(null);
  const [showAddTag, setShowAddTag] = useState(false);
  const [editingCabinet, setEditingCabinet] = useState<Cabinet | null>(null);
  const [collapsedCabinets, setCollapsedCabinets] = useState<Set<number>>(loadCollapsedCabinets);
  const toggleCabinetCollapsed = useCallback((id: number, collapse?: boolean) => {
    setCollapsedCabinets((prev) => {
      const next = new Set(prev);
      if (collapse ?? !next.has(id)) next.add(id);
      else next.delete(id);
      saveCollapsedCabinets(next);
      return next;
    });
  }, []);
  const cabinetRows = useMemo(() => flattenCabinetTree(cabinets, collapsedCabinets), [cabinets, collapsedCabinets]);
  const hasNestedCabinets = useMemo(() => cabinets.some((entry) => entry.parent_id != null), [cabinets]);
  const cabinetById = useMemo(() => new Map(cabinets.map((c) => [c.id, c])), [cabinets]);

  const [showAddCabinet, setShowAddCabinet] = useState(false);
  const [relationsEditor, setRelationsEditor] = useState<{ initialTagId: number | null } | null>(null);
  const [collapsedTagPaths, setCollapsedTagPaths] = useState<Set<string>>(() => new Set());
  const toggleTagPathCollapsed = useCallback((pathKey: string) => {
    setCollapsedTagPaths((current) => {
      const next = new Set(current);
      if (next.has(pathKey)) next.delete(pathKey);
      else next.add(pathKey);
      return next;
    });
  }, []);

  const initializedTagTreeRef = useRef(false);
  const libraryTotal = stats?.total ?? 0;
  const wasLibraryEmptyRef = useRef(libraryTotal === 0);
  const visibleSection = activeDragKind === "item" ? "cabinets" : sidebarTab;
  const favoriteCount = stats?.favorites ?? 0;
  const recentCount = stats?.recent ?? 0;

  const tagById = useMemo(() => new Map(tags.map((t) => [t.id, t])), [tags]);
  const selectedTagIdSet = useMemo(() => new Set(selectedTagIds), [selectedTagIds]);
  const excludedTagIdSet = useMemo(() => new Set(excludedTagIds), [excludedTagIds]);
  const itemCountByTag = useMemo(() => new Map<number, number>(stats?.tagCounts ?? []), [stats]);

  const compareTagRows = useCallback(
    (a: Tag, b: Tag) =>
      compareSortOrder(a, b) ||
      (itemCountByTag.get(b.id) ?? 0) - (itemCountByTag.get(a.id) ?? 0) ||
      compareNames(a.name, b.name),
    [itemCountByTag],
  );
  const tagRows = useMemo(
    () => flattenTagTree(tags, tagRelations, compareTagRows),
    [tags, tagRelations, compareTagRows],
  );

  const [tagQuery, setTagQuery] = useState("");
  const [appliedTagQuery, setAppliedTagQuery] = useState("");
  const tagFilterIme = useImeComposition<string>(setAppliedTagQuery);
  const [pinyinReady, setPinyinReady] = useState(() => getPinyinFn() !== null);
  useEffect(() => {
    if (pinyinReady || !appliedTagQuery.trim()) return;
    let cancelled = false;
    void ensurePinyin().then(() => { if (!cancelled) setPinyinReady(true); }).catch(() => {});
    return () => { cancelled = true; };
  }, [appliedTagQuery, pinyinReady]);

  const [tagSearchGlobalKey, setTagSearchGlobalKey] = useState<string | null>(null);
  const tagSearchKey = scopeSearchKey(selectedTagIds, appliedTagQuery);
  const tagSearchGlobal = tagSearchGlobalKey === tagSearchKey;
  const setTagSearchGlobal = (global: boolean) => setTagSearchGlobalKey(global ? tagSearchKey : null);
  const tagSearch = useMemo(() => {
    const q = appliedTagQuery.trim().toLowerCase();
    return scopedTagSearch(tagRows, tagRelations, selectedTagIds, q, (name) => matchesNameQuery(name, q, pinyinReady), tagSearchGlobal);
  }, [tagRows, tagRelations, selectedTagIds, appliedTagQuery, pinyinReady, tagSearchGlobal]);
  const filteredTagRows = tagSearch.rows;
  const scopeLabel = useMemo(
    () => selectedTagIds.map((id) => tagById.get(id)?.name).filter(Boolean).join("、"),
    [selectedTagIds, tagById],
  );

  useEffect(() => {
    if (tags.length === 0) return;
    const libraryEmpty = libraryTotal === 0;
    if (!initializedTagTreeRef.current || libraryEmpty !== wasLibraryEmptyRef.current) {
      setCollapsedTagPaths(
        libraryEmpty
          ? new Set(tagRows.filter((row) => row.hasChildren).map((row) => row.pathKey))
          : new Set(),
      );
      initializedTagTreeRef.current = true;
      wasLibraryEmptyRef.current = libraryEmpty;
    }
  }, [libraryTotal, tags.length, tagRows]);

  const hasFilterQuery = appliedTagQuery.trim().length > 0;
  const visibleTagRows = useMemo(() => {
    if (hasFilterQuery) return filteredTagRows;
    return filterCollapsedTagRows(filteredTagRows, collapsedTagPaths);
  }, [hasFilterQuery, collapsedTagPaths, filteredTagRows]);

  const tagScrollRef = useRef<HTMLDivElement>(null);
  const tagListRef = useRef<HTMLDivElement>(null);

  const tagVirtualizer = useVirtualizer({
    count: visibleSection === "tags" && !loading ? visibleTagRows.length : 0,
    getScrollElement: () => tagScrollRef.current,
    estimateSize: () => SIDEBAR_TAG_ROW_PITCH,
    scrollMargin: tagListRef.current?.offsetTop ?? 0,
    overscan: 12,
  });
  const virtualTagItems = visibleTagRows.length > SIDEBAR_TAG_VIRTUAL_THRESHOLD
    ? tagVirtualizer.getVirtualItems()
    : [];
  const useVirtualTags = visibleTagRows.length > SIDEBAR_TAG_VIRTUAL_THRESHOLD && virtualTagItems.length > 0;

  useEffect(() => {
    const first = selectedTagIds[0];
    if (first == null) return;
    const existingEl = tagScrollRef.current?.querySelector(`[data-tag-row-id="${first}"]`);
    if (existingEl instanceof HTMLElement) {
      existingEl.scrollIntoView({ block: "nearest" });
      return;
    }
    if (visibleTagRows.length > SIDEBAR_TAG_VIRTUAL_THRESHOLD) {
      const idx = visibleTagRows.findIndex((r) => r.tag.id === first);
      if (idx >= 0) tagVirtualizer.scrollToIndex(idx, { align: "auto" });
    }
  }, [selectedTagIds, visibleTagRows, tagVirtualizer]);

  const [itemCountByCabinet, setItemCountByCabinet] = useState<Map<number, number>>(() => new Map());

  useEffect(() => {
    if (cabinets.length === 0) {
      setItemCountByCabinet(new Map());
      return;
    }
    let cancelled = false;
    const reload = async () => {
      try {
        const counts = await db.getCabinetItemCounts();
        if (!cancelled) setItemCountByCabinet(counts);
      } catch {
        if (!cancelled) setItemCountByCabinet(new Map());
      }
    };
    void reload();
    const unsubCabinetItems = onCabinetItemsChanged(() => { void reload(); });
    return () => {
      cancelled = true;
      unsubCabinetItems();
    };
  }, [cabinets, libraryTotal, dataEpoch]);

  const reorderWithToast = async (write: () => Promise<void>) => {
    try {
      await write();
    } catch (err) {
      showToast(`排序失败：${err instanceof Error ? err.message : String(err)}`, "error");
    }
  };

  // 用最新引用桥接回调，使 SidebarTagRow / SidebarCabinetRow 的事件处理器保持恒定函数身份
  const dragContextRef = useRef({
    hierarchyEditing,
    tags,
    tagById,
    cabinets,
    cabinetById,
    compareTagRows,
    onMoveTagParent,
    onAddTagToItem,
    onReorderTags,
    onSetCabinetParent,
    onReorderCabinets,
    selectedCabinetId,
  });
  dragContextRef.current = {
    hierarchyEditing,
    tags,
    tagById,
    cabinets,
    cabinetById,
    compareTagRows,
    onMoveTagParent,
    onAddTagToItem,
    onReorderTags,
    onSetCabinetParent,
    onReorderCabinets,
    selectedCabinetId,
  };

  const handleTagPointerDown = useCallback((event: React.PointerEvent<HTMLElement>, tag: Tag, parentId: number | null) => {
    const ctx = dragContextRef.current;
    if (ctx.hierarchyEditing) {
      // 按下瞬间预编译一次 O(V+E) 后代集合与直接父集合；拖动移动期间每帧以 O(1) 判定落点合法性
      let cachedRelations = useAppStore.getState().tagRelations;
      let resolver = createHierarchyDropResolver(tag.id, parentId, cachedRelations);
      const resolve = (target: HierarchyDropTarget) => {
        const latestRelations = useAppStore.getState().tagRelations;
        if (latestRelations !== cachedRelations) {
          cachedRelations = latestRelations;
          resolver = createHierarchyDropResolver(tag.id, parentId, latestRelations);
        }
        return resolver(target);
      };
      beginInternalPointerDrag({
        event,
        payload: { kind: "tag", tagId: tag.id, label: tag.name, color: tag.color },
        findHoverTarget: (pointerEvent) => {
          if (sidebarRowAt(pointerEvent, "[data-tag-root-drop]")) {
            const r = resolve({ kind: "root" });
            return { kind: "tag-root", blocked: r.ok ? null : r.reason };
          }
          const row = sidebarRowAt(pointerEvent, "[data-tag-row-id]");
          if (!row) return null;
          const targetId = Number(row.element.dataset.tagRowId);
          const move = pointerEvent.altKey;
          const r = resolve({ kind: "parent", parentId: targetId, move });
          return { kind: "tag-parent", tagId: targetId, move, blocked: r.ok ? null : r.reason };
        },
        onDrop: async (target) => {
          if (target?.kind !== "tag-parent" && target?.kind !== "tag-root") return;
          const r = resolve(target.kind === "tag-root" ? { kind: "root" } : { kind: "parent", parentId: target.tagId, move: target.move });
          if (!r.ok) {
            showToast(`无法调整层级：${r.reason}`, "info");
            return;
          }
          try {
            const latest = dragContextRef.current;
            await latest.onMoveTagParent(r.change.childId, r.change.fromParentId, r.change.toParentId);
            const nameOf = (id: number) => latest.tagById.get(id)?.name ?? String(id);
            showToast(describeParentChange(r.change, nameOf), "success");
          } catch (err) {
            showToast(`调整层级失败：${err instanceof Error ? err.message : String(err)}`, "error");
          }
        },
      });
      return;
    }

    beginInternalPointerDrag({
      event,
      payload: {
        kind: "tag",
        tagId: tag.id,
        label: tag.name,
        color: tag.color,
      },
      findHoverTarget: (pointerEvent) => {
        const itemId = findClosestNumberDataAttribute(
          pointerEvent.clientX,
          pointerEvent.clientY,
          "[data-drop-tag-item-id]",
          "dropTagItemId",
        );
        if (itemId !== null) return { kind: "tag-item", itemId };
        const row = sidebarRowAt(pointerEvent, "[data-tag-row-id]");
        if (!row) return null;
        const targetId = Number(row.element.dataset.tagRowId);
        const targetParent = row.element.dataset.tagParentId ?? "";
        if (targetId === tag.id || targetParent !== String(parentId ?? "")) return null;
        return { kind: "sidebar-tag", tagId: targetId, after: row.after };
      },
      onDrop: async (target) => {
        const latest = dragContextRef.current;
        if (target?.kind === "tag-item") {
          await latest.onAddTagToItem(target.itemId, tag.id);
        } else if (target?.kind === "sidebar-tag") {
          const current = [...latest.tags].sort(latest.compareTagRows).map((entry) => entry.id);
          const next = moveBeside(current, tag.id, target.tagId, target.after);
          if (next) await reorderWithToast(() => latest.onReorderTags(next));
        }
      },
    });
  }, []);

  const handleCabinetPointerDown = useCallback((event: React.PointerEvent<HTMLElement>, cabinet: Cabinet) => {
    beginInternalPointerDrag({
      event,
      payload: {
        kind: "cabinet",
        cabinetId: cabinet.id,
        label: cabinet.name,
        color: cabinet.color,
      },
      findHoverTarget: (pointerEvent) => {
        const latest = dragContextRef.current;
        const row = sidebarRowAt(pointerEvent, "[data-drop-item-cabinet-id]");
        if (!row) return null;
        const targetId = Number(row.element.dataset.dropItemCabinetId);
        if (targetId === cabinet.id) return null;
        const target = latest.cabinetById.get(targetId);
        if (latest.onSetCabinetParent && row.middle && canNestCabinet(latest.cabinets, cabinet.id, targetId)) {
          return { kind: "sidebar-cabinet", cabinetId: targetId, after: row.after, into: true };
        }
        const siblingParent = target?.parent_id ?? null;
        if (latest.onSetCabinetParent && siblingParent !== (cabinet.parent_id ?? null) && !canNestCabinet(latest.cabinets, cabinet.id, siblingParent)) {
          return null;
        }
        return { kind: "sidebar-cabinet", cabinetId: targetId, after: row.after };
      },
      onDrop: async (target) => {
        if (target?.kind !== "sidebar-cabinet") return;
        const latest = dragContextRef.current;
        if (target.into) {
          if (cabinet.parent_id === target.cabinetId) return;
          await reorderWithToast(() => latest.onSetCabinetParent!(cabinet.id, target.cabinetId));
          setCollapsedCabinets((prev) => {
            if (!prev.has(target.cabinetId)) return prev;
            const next = new Set(prev);
            next.delete(target.cabinetId);
            saveCollapsedCabinets(next);
            return next;
          });
          return;
        }
        const siblingParent = latest.cabinetById.get(target.cabinetId)?.parent_id ?? null;
        if (latest.onSetCabinetParent && siblingParent !== (cabinet.parent_id ?? null)) {
          await reorderWithToast(() => latest.onSetCabinetParent!(cabinet.id, siblingParent));
        }
        const next = moveBeside(latest.cabinets.map((entry) => entry.id), cabinet.id, target.cabinetId, target.after);
        if (next) await reorderWithToast(() => latest.onReorderCabinets(next));
      },
    });
  }, []);

  const handleTagClick = useCallback((event: React.MouseEvent, tagId: number) => {
    if (shouldSuppressInternalDragClick()) return;
    if (event.altKey) {
      toggleTagExclusion(tagId);
      return;
    }
    toggleTagSelection(tagId);
  }, [toggleTagExclusion, toggleTagSelection]);

  const handleCabinetClick = useCallback((cabinetId: number) => {
    if (shouldSuppressInternalDragClick()) return;
    const cur = dragContextRef.current.selectedCabinetId;
    setSelectedCabinetId(cur === cabinetId ? null : cabinetId);
  }, [setSelectedCabinetId]);

  const visibleModPanels = useMemo(
    () => modPanels.filter((panel) => panel.visible !== false),
    [modPanels],
  );
  const isDraggingAny = activeDragKind !== null;

  return (
    <aside
      id="workspace-sidebar"
      data-region="sidebar"
      aria-label="资源导航"
      className={`relative flex min-h-0 shrink-0 flex-col overflow-hidden bg-[var(--bg-base)] ${mobileOpen ? "is-mobile-open" : ""}`}
      style={{ width: "var(--sidebar-width)" }}
    >
      <div data-region="sidebar-nav" className="flex min-h-0 flex-1 flex-col">
      <nav
        aria-label="工作台导航"
        className="shrink-0 px-2 py-3"
      >
        <section aria-labelledby="sidebar-navigation-label">
          <h2 id="sidebar-navigation-label" className="sr-only">导航</h2>
          <div className="mt-1 space-y-0.5">
            <FilterNavButton
              active={selectedTagIds.length === 0 && excludedTagIds.length === 0 && selectedCabinetId === null && !showFavorites && !showRecent}
              title="全部项目"
              subtitle="查看库里的全部项目"
              icon={Library}
              count={libraryTotal}
              onClick={() => {
                setSelectedTagIds([]);
                setSelectedCabinetId(null);
                setLibraryBrowseRoot(null);
                setShowFavorites(false);
                setShowRecent(false);
              }}
            />
            <FilterNavButton
              active={showFavorites}
              title="收藏夹"
              subtitle="优先展示常用项目"
              accent={hoveredFavorites ? "favorite" : undefined}
              icon={Star}
              count={favoriteCount}
              onClick={() => setShowFavorites(!showFavorites)}
              data-drop-item-favorite={1}
            />
            <FilterNavButton
              active={showRecent}
              title="最近使用"
              subtitle="打开过的项目"
              icon={Clock}
              count={recentCount}
              onClick={() => setShowRecent(!showRecent)}
            />
          </div>
        </section>
      </nav>

      <div className="shrink-0 px-2 py-2">
        <div className="segmented-control flex w-full" role="group" aria-label="资源分类">
          <SidebarTabButton
            active={visibleSection === "tags"}
            label="标签"
            icon={TagIcon}
            onClick={() => setSidebarTab("tags")}
          />
          <SidebarTabButton
            active={visibleSection === "cabinets"}
            label="文件柜"
            icon={Folder}
            onClick={() => setSidebarTab("cabinets")}
          />
        </div>
      </div>

      {activeDragKind === "item" && sidebarTab !== "cabinets" && (
        <div
          role="status"
          className="mx-2 mt-2 flex shrink-0 items-center gap-2 border-l-2 border-[var(--accent-primary)] bg-[var(--accent-primary-bg-light)] px-2.5 py-2 text-[length:calc(13px*var(--ui-font-scale,1))] leading-4 text-[var(--accent-primary-ink)]"
        >
          <Info className="h-3.5 w-3.5 shrink-0" strokeWidth={1.8} aria-hidden="true" />
          <span>项目拖拽中，已显示文件柜</span>
        </div>
      )}

      <div ref={tagScrollRef} className="min-h-0 flex-1 overflow-y-auto px-2 py-3">
        {visibleSection === "tags" && (
          <div className="space-y-5">
            <section aria-labelledby="sidebar-tags-label">
              <SectionHeader id="sidebar-tags-label" label="标签" count={loading ? undefined : tags.length}>
                <button
                  type="button"
                  aria-pressed={hierarchyEditing}
                  aria-label="编辑层级"
                  title={hierarchyEditing ? "退出编辑层级" : "编辑层级：拖动标签调整父子关系"}
                  data-testid="tag-hierarchy-edit"
                  onClick={() => setHierarchyEditing((v) => !v)}
                  className={`inline-flex h-6 w-6 items-center justify-center rounded-[var(--radius-sm)] border ${
                    hierarchyEditing
                      ? "border-[var(--accent-primary)] bg-[var(--accent-primary-bg)] text-[var(--accent-primary)]"
                      : "border-transparent text-[var(--text-muted)] hover:border-[var(--border-subtle)] hover:bg-[var(--bg-hover)] hover:text-[var(--accent-primary)]"
                  }`}
                >
                  <ListTree className="h-3.5 w-3.5" strokeWidth={1.8} aria-hidden="true" />
                </button>
                <SidebarIconButton label="管理标签父子关系" onClick={() => setRelationsEditor({ initialTagId: selectedTagIds[0] ?? null })}>
                  <GitFork className="h-3.5 w-3.5" strokeWidth={1.8} aria-hidden="true" />
                </SidebarIconButton>
                <SidebarIconButton label="打开标签关系图" onClick={() => setTagGraphOpen(true)}>
                  <Network className="h-3.5 w-3.5" strokeWidth={1.8} aria-hidden="true" />
                </SidebarIconButton>
                <SidebarIconButton
                    disabled={selectedTagIds.length === 0 && excludedTagIds.length === 0}
                    label="清空标签筛选"
                    onClick={() => setSelectedTagIds([])}
                >
                  <RefreshCw className="h-3.5 w-3.5" strokeWidth={1.8} aria-hidden="true" />
                </SidebarIconButton>
              </SectionHeader>

              {loading ? (
                <div className="mt-1 space-y-0.5" aria-busy="true" aria-label="标签加载中">
                  {[0, 1, 2, 3, 4].map((row) => (
                    <div key={row} className="flex h-8 items-center gap-2 px-1">
                      <span className="skeleton-block h-3.5 w-1 shrink-0 rounded-sm" />
                      <span className={`skeleton-block h-3.5 rounded ${SIDEBAR_SKELETON_WIDTHS[row % SIDEBAR_SKELETON_WIDTHS.length]}`} />
                    </div>
                  ))}
                </div>
              ) : (
              <>
              {tags.length >= 10 && (
                <input
                  type="search"
                  value={tagQuery}
                  onChange={(event) => { setTagQuery(event.target.value); tagFilterIme.onChange(event.target.value); }}
                  onCompositionStart={tagFilterIme.onCompositionStart}
                  onCompositionEnd={tagFilterIme.onCompositionEnd}
                  onKeyDown={(event) => {
                    if (event.key === "Enter" && tagSearch.scope === "subtree" && tagSearch.subtreeCount === 0 && tagSearch.globalCount > 0) {
                      event.preventDefault();
                      setTagSearchGlobal(true);
                    }
                  }}
                  placeholder={selectedTagIds.length > 0 ? `在「${scopeLabel}」及下级中过滤…` : "过滤标签…"}
                  aria-label="过滤标签"
                  className="input-frame mb-1 h-7 w-full rounded-[var(--radius-sm)] border border-[var(--border-subtle)] bg-[var(--bg-input)] px-2 text-[length:calc(12px*var(--ui-font-scale,1))] text-[var(--text-primary)] placeholder-[var(--text-placeholder)]"
                />
              )}
              {tagSearch.scope !== "all" && (
                <TagScopeNotice
                  scope={tagSearch.scope}
                  scopeLabel={scopeLabel}
                  subtreeCount={tagSearch.subtreeCount}
                  globalCount={tagSearch.globalCount}
                  onGlobal={() => setTagSearchGlobal(true)}
                  onSubtree={() => setTagSearchGlobal(false)}
                />
              )}
              {hierarchyEditing && (
                <div data-testid="tag-hierarchy-hint" className="mb-1 space-y-1">
                  <p className="px-1.5 text-[length:calc(12px*var(--ui-font-scale,1))] leading-5 text-[var(--text-muted)]">
                    拖到另一个标签上 = 加为它的下级（保留原父级，可多父）；按住 Alt 放下 = 从当前父级移过去。
                  </p>
                  <div
                    data-tag-root-drop=""
                    data-testid="tag-root-drop"
                    data-active={rootDrop ? (rootDrop.blocked ? "blocked" : "ok") : undefined}
                    title={rootDrop?.blocked ?? undefined}
                    className={`flex h-8 items-center justify-center rounded-[var(--radius-sm)] border border-dashed text-[length:calc(12px*var(--ui-font-scale,1))] ${
                      rootDrop
                        ? rootDrop.blocked
                          ? "border-[var(--color-danger-ink)] text-[var(--color-danger-ink)]"
                          : "border-[var(--accent-primary)] bg-[var(--accent-primary-bg)] text-[var(--accent-primary-ink)]"
                        : "border-[var(--border-subtle)] text-[var(--text-faint)]"
                    }`}
                  >
                    {rootDrop?.blocked ?? "拖到这里：移出当前父级"}
                  </div>
                </div>
              )}
              <div ref={tagListRef} className={useVirtualTags ? "mt-1" : "mt-1 space-y-0.5"}>
                {useVirtualTags ? (
                  <div
                    className="relative w-full"
                    style={{ height: tagVirtualizer.getTotalSize() }}
                  >
                    {virtualTagItems.map((vRow) => {
                      const { tag, depth, hasChildren, parentId, pathKey } = visibleTagRows[vRow.index];
                      const isParentDrop = parentDrop?.tagId === tag.id;
                      return (
                        <div
                          key={pathKey}
                          className="absolute inset-x-0 top-0"
                          style={{
                            height: SIDEBAR_TAG_ROW_PITCH,
                            transform: `translateY(${vRow.start - tagVirtualizer.options.scrollMargin}px)`,
                          }}
                        >
                          <SidebarTagRow
                            tag={tag}
                            depth={depth}
                            hasChildren={hasChildren}
                            parentId={parentId}
                            pathKey={pathKey}
                            active={selectedTagIdSet.has(tag.id)}
                            excluded={excludedTagIdSet.has(tag.id)}
                            collapsed={collapsedTagPaths.has(pathKey)}
                            canCollapse={hasChildren && !hasFilterQuery}
                            count={itemCountByTag.get(tag.id) ?? 0}
                            isDraggingAny={isDraggingAny}
                            insertAfter={tagInsert?.tagId === tag.id ? tagInsert.after : null}
                            parentDropMode={isParentDrop ? (parentDrop.blocked ? "blocked" : parentDrop.move ? "move" : "add") : null}
                            parentDropBlocked={isParentDrop ? parentDrop.blocked : null}
                            onToggleCollapse={toggleTagPathCollapsed}
                            onPointerDown={handleTagPointerDown}
                            onClick={handleTagClick}
                            onEdit={setEditingTag}
                          />
                        </div>
                      );
                    })}
                  </div>
                ) : (
                  visibleTagRows.map(({ tag, depth, hasChildren, parentId, pathKey }) => {
                    const isParentDrop = parentDrop?.tagId === tag.id;
                    return (
                      <SidebarTagRow
                        key={pathKey}
                        tag={tag}
                        depth={depth}
                        hasChildren={hasChildren}
                        parentId={parentId}
                        pathKey={pathKey}
                        active={selectedTagIdSet.has(tag.id)}
                        excluded={excludedTagIdSet.has(tag.id)}
                        collapsed={collapsedTagPaths.has(pathKey)}
                        canCollapse={hasChildren && !hasFilterQuery}
                        count={itemCountByTag.get(tag.id) ?? 0}
                        isDraggingAny={isDraggingAny}
                        insertAfter={tagInsert?.tagId === tag.id ? tagInsert.after : null}
                        parentDropMode={isParentDrop ? (parentDrop.blocked ? "blocked" : parentDrop.move ? "move" : "add") : null}
                        parentDropBlocked={isParentDrop ? parentDrop.blocked : null}
                        onToggleCollapse={toggleTagPathCollapsed}
                        onPointerDown={handleTagPointerDown}
                        onClick={handleTagClick}
                        onEdit={setEditingTag}
                      />
                    );
                  })
                )}
              </div>

              {tags.length === 0 && (
                <div className="mt-1 border border-dashed border-[var(--border-subtle)] px-3 py-4 text-center text-[length:calc(13px*var(--ui-font-scale,1))] leading-5 text-[var(--text-muted)]">
                  暂无标签
                </div>
              )}
              </>
              )}

              <AddRowButton label="新建标签" onClick={() => setShowAddTag(true)} />
            </section>
          </div>
        )}

        {visibleSection === "cabinets" && (
          <div className="space-y-5">
            <section aria-labelledby="sidebar-cabinets-label">
              <SectionHeader id="sidebar-cabinets-label" label="文件柜" count={cabinets.length}>
                <SidebarIconButton
                    disabled={selectedCabinetId === null}
                    label="取消当前文件柜筛选"
                    onClick={() => setSelectedCabinetId(null)}
                >
                  <RefreshCw className="h-3.5 w-3.5" strokeWidth={1.8} aria-hidden="true" />
                </SidebarIconButton>
              </SectionHeader>

              <div className="mt-1 space-y-0.5">
                {cabinetRows.map(({ cabinet, depth, hasChildren, collapsed }) => {
                  const isInsertTarget = cabinetInsert?.cabinetId === cabinet.id;
                  return (
                    <SidebarCabinetRow
                      key={cabinet.id}
                      cabinet={cabinet}
                      depth={depth}
                      hasChildren={hasChildren}
                      collapsed={collapsed}
                      hasAnyNested={hasNestedCabinets}
                      active={selectedCabinetId === cabinet.id}
                      hovered={hoveredCabinetId === cabinet.id}
                      nestInto={Boolean(isInsertTarget && cabinetInsert.into)}
                      insertAfter={isInsertTarget && !cabinetInsert.into ? cabinetInsert.after : null}
                      count={itemCountByCabinet.get(cabinet.id) ?? 0}
                      onToggleCollapse={toggleCabinetCollapsed}
                      onPointerDown={handleCabinetPointerDown}
                      onClick={handleCabinetClick}
                      onEdit={setEditingCabinet}
                    />
                  );
                })}
              </div>

              {cabinets.length === 0 && (
                <div className="mt-1 border border-dashed border-[var(--border-subtle)] px-3 py-4 text-center text-[length:calc(13px*var(--ui-font-scale,1))] leading-5 text-[var(--text-muted)]">
                  暂无文件柜
                </div>
              )}

              <AddRowButton label="新建文件柜" onClick={() => setShowAddCabinet(true)} />
            </section>
          </div>
        )}
      </div>
      </div>

      {visibleModPanels.length > 0 && (
        <div
          data-region="sidebar-panels"
          className="max-h-[38%] shrink-0 overflow-y-auto border-t border-[var(--line-hairline)] px-2 py-2"
        >
          <div className="px-1.5 py-1">
            <span className="instrument-label">扩展面板</span>
          </div>
          {visibleModPanels.map((panel) => (
            <SidebarPanelSlot key={panel.id} panel={panel} />
          ))}
        </div>
      )}

      <SidebarThemeSwitcher />

      {((!sidebarHintDismissed && !activeDragKind) || activeDragKind === "item") && (
        <div
          data-region="sidebar-hint"
          className="flex h-8 shrink-0 items-center gap-2 px-3 text-[length:calc(12px*var(--ui-font-scale,1))] leading-4 text-[var(--text-muted)]"
        >
          <Info className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" strokeWidth={1.8} aria-hidden="true" />
          <span className="min-w-0 flex-1 truncate" title={activeDragKind === "item" ? "释放到收藏夹或文件柜完成归档（不会移动磁盘文件）" : "拖标签到项目打标，拖项目到文件柜。文件柜是分组，不是磁盘文件夹。"}>
            {activeDragKind === "item" ? "松开即归档，不移动文件" : "拖放打标，不移动文件"}
          </span>
          {activeDragKind !== "item" && (
            <button
              type="button"
              className="icon-button"
              aria-label="关闭提示"
              title="关闭提示"
              onClick={() => setSidebarHintDismissed(true)}
            >
              <X aria-hidden="true" className="h-3.5 w-3.5" strokeWidth={1.8} />
            </button>
          )}
        </div>
      )}

      {(showAddTag || editingTag) && (
        <TagEditor
          tag={editingTag}
          onAddChild={editingTag ? () => {
            setRelationsEditor({ initialTagId: editingTag.id });
            setEditingTag(null);
          } : undefined}
          onSave={async (name, color) => {
            if (editingTag) {
              await onUpdateTag(editingTag.id, name, color);
            } else {
              const existing = findTagByNameInsensitive(tags, name);
              if (existing) showToast(`标签「${existing.name}」已存在`, "info");
              else await onAddTag(name, color);
            }
            setEditingTag(null);
            setShowAddTag(false);
          }}
          onDelete={editingTag ? () => {
            void onRemoveTag(editingTag.id).catch((err: unknown) =>
              showToast(`删除标签失败：${err instanceof Error ? err.message : String(err)}`, "error"),
            );
            setEditingTag(null);
          } : undefined}
          onClose={() => {
            setEditingTag(null);
            setShowAddTag(false);
          }}
        />
      )}

      {(showAddCabinet || editingCabinet) && (
        <TagEditor
          tag={editingCabinet ? { id: editingCabinet.id, name: editingCabinet.name, color: editingCabinet.color } : null}
          label="文件柜"
          folderPath={onSetCabinetFolder ? editingCabinet?.folder_path ?? null : undefined}
          parentId={onSetCabinetParent ? editingCabinet?.parent_id ?? null : undefined}
          parentOptions={parentCandidates(cabinets, editingCabinet?.id ?? null)
            .map((entry) => ({ id: entry.id, label: cabinetPathLabel(cabinets, entry.id) }))}
          hasChildren={editingCabinet ? cabinets.some((entry) => entry.parent_id === editingCabinet.id) : false}
          onSave={async (name, color, folder, parentId) => {
            if (editingCabinet) {
              await onUpdateCabinet(editingCabinet.id, name, color);
              if (parentId !== undefined && parentId !== (editingCabinet.parent_id ?? null)) {
                await onSetCabinetParent?.(editingCabinet.id, parentId);
              }
              if (folder !== editingCabinet.folder_path) {
                await onSetCabinetFolder?.(editingCabinet.id, folder);
              }
            } else {
              const created = await onAddCabinet(name, color) as Cabinet;
              if (parentId != null) {
                await onSetCabinetParent?.(created.id, parentId).catch((err: unknown) =>
                  showToast(`文件柜已创建，但放入上级文件柜失败：${err instanceof Error ? err.message : String(err)}`, "error"),
                );
              }
              if (folder !== null) {
                await onSetCabinetFolder?.(created.id, folder).catch((err: unknown) =>
                  showToast(`文件柜已创建，但关联文件夹失败：${err instanceof Error ? err.message : String(err)}`, "error"),
                );
              }
            }
            setEditingCabinet(null);
            setShowAddCabinet(false);
          }}
          onDelete={editingCabinet ? () => {
            void onRemoveCabinet(editingCabinet.id).catch((err: unknown) =>
              showToast(`删除文件柜失败：${err instanceof Error ? err.message : String(err)}`, "error"),
            );
            setEditingCabinet(null);
          } : undefined}
          onClose={() => {
            setEditingCabinet(null);
            setShowAddCabinet(false);
          }}
        />
      )}

      {relationsEditor && (
        <TagRelationsEditor
          initialTagId={relationsEditor.initialTagId}
          tags={tags}
          dataEpoch={dataEpoch}
          onAddRelation={onAddTagRelation}
          onRemoveRelation={onRemoveTagRelation}
          onAddTag={onAddTag}
          onRemoveTag={onRemoveTag}
          onClose={() => setRelationsEditor(null)}
        />
      )}
    </aside>
  );
}

function SectionHeader({
  id,
  label,
  count,
  children,
}: {
  id: string;
  label: string;
  count?: number;
  children?: React.ReactNode;
}) {
  return (
    <div className="flex min-h-7 items-center gap-1 px-1.5">
      <h2 id={id} className="instrument-label truncate">
        {label}
      </h2>
      {typeof count === "number" && (
        <span className="data-readout text-[length:calc(13px*var(--ui-font-scale,1))] text-[var(--text-faint)]">{count}</span>
      )}
      {children && <div className="ml-auto flex shrink-0 items-center gap-0.5">{children}</div>}
    </div>
  );
}

function SidebarIconButton({
  disabled,
  label,
  onClick,
  children,
}: {
  disabled?: boolean;
  label: string;
  onClick: () => void;
  children: React.ReactNode;
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      title={label}
      aria-label={label}
      onClick={onClick}
      className="inline-flex h-6 w-6 items-center justify-center rounded-[var(--radius-sm)] border border-transparent text-[var(--text-muted)] hover:border-[var(--border-subtle)] hover:bg-[var(--bg-hover)] hover:text-[var(--accent-primary)] disabled:cursor-default disabled:opacity-30 disabled:hover:border-transparent disabled:hover:bg-transparent disabled:hover:text-[var(--text-muted)]"
    >
      {children}
    </button>
  );
}

function NavCount({ value }: { value: number }) {
  return (
    <span className={`min-w-6 shrink-0 text-right text-[length:calc(12px*var(--ui-font-scale,1))] tabular-nums text-[var(--text-muted)] ${value === 0 ? "opacity-40" : ""}`}>
      {value}
    </span>
  );
}

function AddRowButton({ label, onClick }: { label: string; onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="mt-1.5 flex h-8 w-full items-center justify-center gap-1.5 rounded-[var(--radius-sm)] bg-[var(--bg-hover)] px-2 text-[length:calc(13px*var(--ui-font-scale,1))] font-medium text-[var(--text-tertiary)] hover:bg-[var(--accent-primary-bg-light)] hover:text-[var(--accent-primary)]"
    >
      <Plus className="h-3.5 w-3.5" strokeWidth={1.8} aria-hidden="true" />
      <span>{label}</span>
    </button>
  );
}

function SidebarTabButton({
  active,
  label,
  icon: Icon,
  onClick,
}: {
  active: boolean;
  label: string;
  icon: LucideIcon;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      aria-pressed={active}
      onClick={onClick}
      className={`flex h-8 min-w-0 flex-1 items-center justify-center gap-1.5 rounded-[var(--radius-sm)] px-2 text-[length:calc(13px*var(--ui-font-scale,1))] font-medium transition-colors ${
        active
          ? "bg-[var(--surface-raised)] text-[var(--text-primary)] shadow-[var(--shadow-sm)]"
          : "text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
      }`}
    >
      <Icon className="h-3.5 w-3.5 shrink-0" strokeWidth={1.8} aria-hidden="true" />
      <span className="truncate">{label}</span>
    </button>
  );
}

function FilterNavButton({
  active,
  title,
  subtitle,
  onClick,
  accent,
  icon: Icon,
  count,
  className,
  style,
  ...props
}: React.ButtonHTMLAttributes<HTMLButtonElement> & {
  active?: boolean;
  title: string;
  subtitle: string;
  accent?: "favorite";
  icon: LucideIcon;
  count?: number;
}) {
  const accentStyle = accent === "favorite"
    ? {
        borderColor: "color-mix(in srgb, var(--color-favorite) 30%, transparent)",
        backgroundColor: "color-mix(in srgb, var(--color-favorite) 12%, transparent)",
        color: "var(--color-favorite)",
      }
    : undefined;

  return (
    <button
      type="button"
      onClick={onClick}
      aria-pressed={active}
      title={subtitle}
      className={`flex h-8 w-full items-center gap-2 rounded-[var(--radius-sm)] border px-2.5 text-left transition-colors ${
        active
          ? "border-transparent bg-[var(--accent-primary-bg)] font-semibold text-[var(--accent-primary-ink)]"
          : "border-transparent text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
      } ${className ?? ""}`}
      style={{
        ...style,
        ...accentStyle,
      }}
      {...props}
    >
      <Icon className="h-4 w-4 shrink-0" strokeWidth={1.8} aria-hidden="true" />
      <span className="min-w-0 flex-1 truncate text-[length:calc(13px*var(--ui-font-scale,1))] font-medium">{title}</span>
      {typeof count === "number" && <NavCount value={count} />}
    </button>
  );
}

function SidebarPanelSlot({ panel }: { panel: PanelDescriptor }) {
  const [collapsed, setCollapsed] = useState(false);
  const containerRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (containerRef.current) {
      resolvePanel(panel.id, containerRef.current);
    }
  }, [panel.id]);

  return (
    <div className="mt-1 border border-[var(--line-hairline)] bg-[color-mix(in_srgb,var(--bg-card)_72%,transparent)] p-1">
      {panel.collapsible ? (
        <button
          type="button"
          aria-expanded={!collapsed}
          onClick={() => setCollapsed((value) => !value)}
          className="flex h-8 w-full items-center gap-2 rounded-[var(--radius-sm)] px-2 text-[length:calc(13px*var(--ui-font-scale,1))] text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          {collapsed ? (
            <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-faint)]" strokeWidth={1.8} aria-hidden="true" />
          ) : (
            <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--text-faint)]" strokeWidth={1.8} aria-hidden="true" />
          )}
          <span className="truncate font-medium">{panel.title}</span>
        </button>
      ) : (
        <div className="flex h-8 items-center gap-2 px-2 text-[length:calc(13px*var(--ui-font-scale,1))] text-[var(--text-secondary)]">
          <span className="min-w-0 flex-1 truncate font-medium">{panel.title}</span>
          <button
            type="button"
            className="inline-flex h-6 w-6 items-center justify-center rounded-[var(--radius-sm)] text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            onClick={() => {
              destroyPanel(panel.id);
            }}
            title="关闭"
            aria-label={`关闭${panel.title}`}
          >
            <X className="h-3.5 w-3.5" strokeWidth={1.8} aria-hidden="true" />
          </button>
        </div>
      )}

      <div
        ref={containerRef}
        className="mx-1 min-h-10 px-1.5 py-1 text-[var(--text-primary)]"
        style={{ fontSize: "calc(var(--font-size-sm) * var(--ui-font-scale, 1))", display: collapsed ? "none" : undefined }}
      />
    </div>
  );
}

/** 关联文件夹的文件柜标记：悬停显示路径；磁盘未接入或文件夹不存在时附状态字样 */
function LinkedFolderMark({ cabinet }: { cabinet: Cabinet }) {
  const state = cabinet.folder_state === "offline" ? "离线" : cabinet.folder_state === "missing" ? "不存在" : null;
  const title = [`关联文件夹：${cabinet.folder_path}`, state && `（${state}）`, cabinet.folder_truncated && "（超过 50000 项，只同步了一部分）"]
    .filter(Boolean)
    .join("");
  return (
    <span title={title} className="flex shrink-0 items-center gap-1 text-[var(--text-faint)]">
      <FolderSync aria-label={title} size={13} strokeWidth={1.8} />
      {state && <span className="text-[length:calc(11px*var(--ui-font-scale,1))] text-[var(--color-warning-ink)]">{state}</span>}
    </span>
  );
}

/** 指针下最近的侧栏行，after 表示落在该行下半区 */
function sidebarRowAt(event: PointerEvent, selector: string): { element: HTMLElement; after: boolean; middle: boolean } | null {
  const hit = document.elementFromPoint(event.clientX, event.clientY);
  const element = hit instanceof Element ? hit.closest<HTMLElement>(selector) : null;
  if (!element) return null;
  const rect = element.getBoundingClientRect();
  const offset = event.clientY - rect.top;
  return { element, after: offset > rect.height / 2, middle: offset > rect.height / 4 && offset < (rect.height * 3) / 4 };
}

const CABINET_COLLAPSE_KEY = "tl.sidebar.collapsedCabinets";

function loadCollapsedCabinets(): Set<number> {
  try {
    const raw = JSON.parse(localStorage.getItem(CABINET_COLLAPSE_KEY) ?? "[]") as unknown;
    return new Set(Array.isArray(raw) ? raw.filter((v): v is number => typeof v === "number") : []);
  } catch {
    return new Set();
  }
}

function saveCollapsedCabinets(ids: Set<number>): void {
  try {
    localStorage.setItem(CABINET_COLLAPSE_KEY, JSON.stringify([...ids]));
  } catch {
    // 隐私模式等：折叠状态只在本次会话有效
  }
}

/** 拖动排序的插入位置线 */
function InsertLine({ after }: { after: boolean }) {
  return (
    <span
      data-sidebar-insert-line={after ? "after" : "before"}
      aria-hidden="true"
      className={`pointer-events-none absolute inset-x-1 h-0.5 rounded-full bg-[var(--accent-primary)] ${after ? "-bottom-px" : "-top-px"}`}
    />
  );
}
