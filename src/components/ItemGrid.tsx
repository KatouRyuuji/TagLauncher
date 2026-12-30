import type { ItemViewProps, ItemWithTags } from "../types";
import { ItemPlaceholder, useLoadedRowHeight } from "./ItemPlaceholder";
import { useViewData } from "../hooks/useViewData";
import { useEarlyEnsureRange } from "../hooks/useEarlyEnsureRange";
import { useModItemSlots } from "../hooks/useModItemSlots";
import { visibleRowRange } from "../lib/visibleRange";
import { ItemCardResolved, type ContextSelectionInfo, type ItemHostUiState } from "./ItemCard";
import { WorkspaceEmptyState } from "./WorkspaceEmptyState";
import { WorkspaceSkeleton } from "./WorkspaceSkeleton";
import { SelectionCanvas, SELECTION_SCROLL_FOLLOW_EVENT, consumeSelectionScrollFollow, type Rect } from "./SelectionCanvas";
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import { createMeasuredSizes } from "../lib/virtualMeasure";
import { registerVirtualDiag } from "../lib/virtualDiag";
import { gridOverscanRows, setWorkspaceGridLanes, peekPendingItemFocus, focusSelectableItem, clearPendingItemFocus } from "../lib/workspaceChrome";
import { useAppStore } from "../stores/appStore";

/** 网格行间距（16px），与骨架屏保持一致。 */
const GRID_GAP = 16;
/** 卡片行初始估算高度（含 gap）；真实高度由 measureElement 动态校正，避免标签裁剪 */
const GRID_ROW_EST = 200;
const ICONS_ROW_EST = 228;
const FALLBACK_ICON_COL_MIN = 168;

function measureGridRow(element: HTMLElement, entry: ResizeObserverEntry | undefined): number {
  const box = entry?.borderBoxSize?.[0];
  if (box) return Math.round(box.blockSize);
  return element.offsetHeight;
}

const FALLBACK_COL_MIN = 256;
function gridColMin(iconLayout: boolean): number {
  if (typeof window === "undefined") return iconLayout ? FALLBACK_ICON_COL_MIN : FALLBACK_COL_MIN;
  const raw = getComputedStyle(document.documentElement)
    .getPropertyValue(iconLayout ? "--grid-col-min-icons" : "--grid-col-min")
    .trim();
  const value = parseFloat(raw);
  const fallback = iconLayout ? FALLBACK_ICON_COL_MIN : FALLBACK_COL_MIN;
  return Number.isFinite(value) && value > 0 ? value : fallback;
}

/** 首帧前的列数粗估，避免 lanes=1 闪烁（useLayoutEffect 会立即精确校正） */
function estimateInitialLanes(iconLayout: boolean): number {
  if (typeof window === "undefined") return iconLayout ? 6 : 4;
  const approxContent = Math.max(320, window.innerWidth - 300);
  return Math.max(1, Math.floor((approxContent + GRID_GAP) / (gridColMin(iconLayout) + GRID_GAP)));
}

type ItemCardViewProps = Omit<
  ItemViewProps,
  | "view"
  | "contextSelection"
  | "loading"
  | "onSetManyTags"
  | "onRemoveItemsFromCabinet"
  | "selectedItemIds"
  | "onSelectItems"
> & {
  getDragItemIds: (itemId: number) => number[];
  getContextSelection: (itemId: number) => ContextSelectionInfo | null;
};

const ItemGridCard = memo(function ItemGridCard({
  item,
  viewProps,
  ui,
  selected,
  variant,
  active,
}: {
  item: ItemWithTags;
  viewProps: ItemCardViewProps;
  ui: ItemHostUiState;
  selected: boolean;
  variant: "card" | "icon";
  active: boolean;
}) {
  const {
    tags,
    cabinets,
    currentCabinetId,
    onLaunch,
    onSetTags,
    onRemoveTagFromItem,
    onAddNewTagToItem,
    onRecycleNewTags,
    onToggleFavorite,
    onSetFavorites,
    onAddItemToCabinet,
    onAddItemsToCabinet,
    onRemoveItemFromCabinet,
    onClearCurrentFilter,
    onClearCurrentFilters,
    onRequestRemoveFromApp,
    onRequestBatchRemoveFromApp,
    onUpdateThumbnail,
    getDragItemIds,
    getContextSelection,
  } = viewProps;
  const handleLaunch = useCallback(() => onLaunch(item.id), [item.id, onLaunch]);
  const handleToggleFavorite = useCallback(() => { void onToggleFavorite(item.id).catch(() => {}); }, [item.id, onToggleFavorite]);

  return (
    <ItemCardResolved
      item={item}
      ui={ui}
      tags={tags}
      cabinets={cabinets}
      currentCabinetId={currentCabinetId}
      onLaunch={handleLaunch}
      onSetTags={onSetTags}
      onRemoveTagFromItem={onRemoveTagFromItem}
      onAddNewTagToItem={onAddNewTagToItem}
      onRecycleNewTags={onRecycleNewTags}
      onToggleFavorite={handleToggleFavorite}
      onSetFavorites={onSetFavorites}
      onAddItemToCabinet={onAddItemToCabinet}
      onAddItemsToCabinet={onAddItemsToCabinet}
      onRemoveItemFromCabinet={onRemoveItemFromCabinet}
      onClearCurrentFilter={onClearCurrentFilter}
      onClearCurrentFilters={onClearCurrentFilters}
      onRequestRemoveFromApp={onRequestRemoveFromApp}
      onRequestBatchRemoveFromApp={onRequestBatchRemoveFromApp}
      onUpdateThumbnail={onUpdateThumbnail}
      selected={selected}
      getContextSelection={getContextSelection}
      variant={variant}
      getDragItemIds={getDragItemIds}
      active={active}
    />
  );
});

export function ItemGrid({
  view,
  contextSelection: contextSelectionInfo = null,
  tags,
  cabinets,
  loading,
  currentCabinetId,
  onLaunch,
  onSetTags,
  onRemoveTagFromItem,
  onAddNewTagToItem,
  onRecycleNewTags,
  onToggleFavorite,
  onSetFavorites,
  onAddItemToCabinet,
  onAddItemsToCabinet,
  onRemoveItemFromCabinet,
  onClearCurrentFilter,
  onClearCurrentFilters,
  onRequestRemoveFromApp,
  onRequestBatchRemoveFromApp,
  onUpdateThumbnail,
  selectedItemIds,
  onSelectItems,
  libraryEmpty,
  onClearFilters,
  onAddItems,
  onRefreshWorkspace,
}: ItemViewProps) {
  const viewMode = useAppStore((state) => state.viewMode);
  const iconLayout = viewMode === "icons";
  const cardSizeScale = useAppStore((state) => state.cardSizeScale);
  const iconSizeScale = useAppStore((state) => state.iconSizeScale);
  const uiFontScale = useAppStore((state) => state.uiFontScale);
  const searchQuery = useAppStore((state) => state.searchQuery);
  const listDensity = useAppStore((state) => state.listDensity);
  const showRecent = useAppStore((state) => state.showRecent);
  const showNotes = useAppStore((state) => state.showNotes);
  const modSlots = useModItemSlots();
  const hostUi = useMemo<ItemHostUiState>(
    () => ({ searchQuery, iconSizeScale, cardSizeScale, listDensity, showRecent, showNotes, modSlots }),
    [searchQuery, iconSizeScale, cardSizeScale, listDensity, showRecent, showNotes, modSlots],
  );
  const sizeScale = iconLayout ? iconSizeScale : cardSizeScale;
  const rowEstimate = iconLayout ? ICONS_ROW_EST : GRID_ROW_EST;

  const dataVersion = useViewData(view);
  const ids = view.ids;
  const count = ids.length;
  const fewResults = Boolean(!libraryEmpty && count > 0 && count <= 3 && !iconLayout);

  const selectedItemIdSet = useMemo(() => new Set(selectedItemIds), [selectedItemIds]);
  const selectionRef = useRef({
    ids: selectedItemIds,
    set: selectedItemIdSet,
    context: contextSelectionInfo,
  });
  useLayoutEffect(() => {
    selectionRef.current = {
      ids: selectedItemIds,
      set: selectedItemIdSet,
      context: contextSelectionInfo,
    };
  });

  // 稳定引用的惰性读取器：多选或框选每帧新增 1 张卡时，此前已选中的卡片 props 不变，零重绘级联
  const getDragItemIds = useCallback((itemId: number): number[] => {
    const { ids: sIds, set } = selectionRef.current;
    return set.has(itemId) && sIds.length > 1 ? sIds : [itemId];
  }, []);
  const getContextSelection = useCallback((itemId: number): ContextSelectionInfo | null => {
    const { set, context } = selectionRef.current;
    return set.has(itemId) ? context : null;
  }, []);

  const viewProps = useMemo(() => ({
    tags,
    cabinets,
    currentCabinetId,
    onLaunch,
    onSetTags,
    onRemoveTagFromItem,
    onAddNewTagToItem,
    onRecycleNewTags,
    onToggleFavorite,
    onSetFavorites,
    onAddItemToCabinet,
    onAddItemsToCabinet,
    onRemoveItemFromCabinet,
    onClearCurrentFilter,
    onClearCurrentFilters,
    onRequestRemoveFromApp,
    onRequestBatchRemoveFromApp,
    onUpdateThumbnail,
    getDragItemIds,
    getContextSelection,
  }), [
    tags,
    cabinets,
    currentCabinetId,
    onLaunch,
    onSetTags,
    onRemoveTagFromItem,
    onAddNewTagToItem,
    onRecycleNewTags,
    onToggleFavorite,
    onSetFavorites,
    onAddItemToCabinet,
    onAddItemsToCabinet,
    onRemoveItemFromCabinet,
    onClearCurrentFilter,
    onClearCurrentFilters,
    onRequestRemoveFromApp,
    onRequestBatchRemoveFromApp,
    onUpdateThumbnail,
    getDragItemIds,
    getContextSelection,
  ]);

  const itemIds = ids;

  const scrollRef = useRef<HTMLDivElement>(null);
  const [lanes, setLanes] = useState(() => estimateInitialLanes(iconLayout));
  const rowCount = Math.ceil(count / Math.max(1, lanes));

  // 记录每一行的虚拟化测量位置与高度；缺失行用 estimate 估算。
  const rowMetricsRef = useRef<Map<number, { start: number; size: number }>>(new Map());
  // 容器内边距缓存（ResizeObserver / 缩放变更时同步刷新，框选期间免同步 getComputedStyle 强制回流）
  const paddingRef = useRef<{ top: number; left: number; right: number } | null>(null);

  const computeLanes = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    const style = getComputedStyle(el);
    const pt = parseFloat(style.paddingTop) || 0;
    const pl = parseFloat(style.paddingLeft) || 0;
    const pr = parseFloat(style.paddingRight) || 0;
    paddingRef.current = { top: pt, left: pl, right: pr };
    const w = el.clientWidth - pl - pr;
    const next = Math.max(1, Math.floor((w + GRID_GAP) / (gridColMin(iconLayout) + GRID_GAP)));
    setLanes((prev) => (prev === next ? prev : next));
  }, [iconLayout]);

  useLayoutEffect(() => {
    computeLanes();
  }, [computeLanes, loading, fewResults, sizeScale]);

  useEffect(() => {
    const el = scrollRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    computeLanes();
    const ro = new ResizeObserver(() => computeLanes());
    ro.observe(el);
    return () => ro.disconnect();
  }, [computeLanes, loading, fewResults]);

  useEffect(() => {
    setWorkspaceGridLanes(fewResults ? count : lanes);
    return () => setWorkspaceGridLanes(1);
  }, [fewResults, count, lanes]);

  const loadedRowHeight = useLoadedRowHeight(scrollRef, rowEstimate);
  const viewRef = useRef(view);
  const lanesRef = useRef(lanes);
  const fewResultsRef = useRef(fewResults);
  useLayoutEffect(() => {
    viewRef.current = view;
    lanesRef.current = lanes;
    fewResultsRef.current = fewResults;
  });
  const rowHeightRef = useRef(loadedRowHeight);
  const rowCountRef = useRef(rowCount);
  rowHeightRef.current = loadedRowHeight;
  rowCountRef.current = rowCount;

  useEarlyEnsureRange(
    scrollRef,
    () => {
      if (fewResultsRef.current) return null;
      const el = scrollRef.current;
      const rowH = rowHeightRef.current;
      if (!el || !(rowH > 0)) return null;
      const n = Math.max(1, lanesRef.current);
      const { start, end } = visibleRowRange(el.scrollTop, el.clientHeight, rowH, gridOverscanRows(n), rowCountRef.current);
      return { start: start * n, end: end * n };
    },
    (start, end) => viewRef.current.ensureRange(start, end),
    !loading && count > 0,
  );

  const getRowKey = useCallback((index: number) => {
    const first = ids[index * lanes];
    return first !== undefined
      ? `${first}@${lanes}@${iconLayout ? "icons" : "grid"}@${sizeScale}@${uiFontScale}@${showNotes ? "n" : "0"}@${showRecent ? "r" : "0"}`
      : index;
  }, [ids, lanes, iconLayout, sizeScale, uiFontScale, showNotes, showRecent]);
  const [measured] = useState(createMeasuredSizes);
  const measureRow = useMemo(() => measured.wrap<HTMLDivElement, HTMLElement>(measureGridRow), [measured]);
  const virtualizer = useVirtualizer({
    count: rowCount,
    getScrollElement: () => scrollRef.current,
    estimateSize: (index) => measured.estimate(getRowKey(index), loadedRowHeight),
    measureElement: measureRow,
    useAnimationFrameWithResizeObserver: true,
    getItemKey: getRowKey,
    overscan: gridOverscanRows(lanes),
    onChange: (instance) => {
      const rows = instance.getVirtualIndexes();
      if (rows.length === 0 || fewResultsRef.current) return;
      const n = Math.max(1, lanesRef.current);
      viewRef.current.ensureRange(rows[0] * n, (rows[rows.length - 1] + 1) * n);
    },
  });

  useEffect(() => registerVirtualDiag("gridVirtual", virtualizer, () => scrollRef.current), [virtualizer]);

  const virtualItems = virtualizer.getVirtualItems();

  const activeId = selectedItemIds[selectedItemIds.length - 1] ?? null;
  const activeMounted = useMemo(() => {
    if (activeId == null) return false;
    const idx = view.indexOf(activeId);
    if (idx < 0 || view.get(activeId) === undefined) return false;
    if (fewResults) return true;
    const row = Math.floor(idx / Math.max(1, lanes));
    return virtualItems.some((v) => v.index === row);
    // dataVersion 触发页数据到达后重算（占位符替换为真实卡片后才有 tabIndex=0）
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeId, fewResults, view, lanes, virtualItems, dataVersion]);

  const firstRow = virtualItems[0]?.index ?? 0;
  const lastRow = virtualItems[virtualItems.length - 1]?.index ?? -1;
  useEffect(() => {
    if (fewResults) view.ensureRange(0, count);
    else if (lastRow >= firstRow) view.ensureRange(firstRow * lanes, (lastRow + 1) * lanes);
  }, [view, fewResults, count, firstRow, lastRow, lanes]);

  useEffect(() => {
    const pending = peekPendingItemFocus();
    if (pending == null) return;
    if (focusSelectableItem(pending)) clearPendingItemFocus();
  }, [virtualItems, dataVersion]);

  useEffect(() => {
    if (activeMounted) return;
    if (document.activeElement !== document.body) return;
    scrollRef.current?.focus({ preventScroll: true });
  }, [activeMounted]);
  useLayoutEffect(() => {
    rowMetricsRef.current.clear();
  }, [lanes, ids, iconLayout, sizeScale, uiFontScale, showNotes, showRecent]);

  useLayoutEffect(() => {
    for (const vRow of virtualItems) {
      rowMetricsRef.current.set(vRow.index, { start: vRow.start, size: vRow.size });
    }
  }, [virtualItems]);

  const lastSelectedId = selectedItemIds[selectedItemIds.length - 1];
  const skipScrollRef = useRef(true);
  const lastScrolledIdRef = useRef<number | null>(null);
  useEffect(() => {
    if (skipScrollRef.current) {
      skipScrollRef.current = false;
      lastScrolledIdRef.current = lastSelectedId ?? null;
      return;
    }
    if (lastSelectedId == null) {
      lastScrolledIdRef.current = null;
      return;
    }
    if (lastScrolledIdRef.current === lastSelectedId) return;
    lastScrolledIdRef.current = lastSelectedId;
    if (consumeSelectionScrollFollow() !== lastSelectedId) return;
    if (fewResults) return;
    const index = view.indexOf(lastSelectedId);
    if (index < 0) return;
    virtualizer.scrollToIndex(Math.floor(index / Math.max(1, lanes)), { align: "auto" });
  }, [lastSelectedId, view, lanes, virtualizer, fewResults]);

  // 快速定位目标恰好已被选中时，选中 ID 不会变化，通过显式事件强制滚入视口并聚焦
  useEffect(() => {
    const handler = (event: Event) => {
      const id = (event as CustomEvent<{ id?: unknown }>).detail?.id;
      if (typeof id !== "number") return;
      const index = view.indexOf(id);
      if (index < 0) return;
      consumeSelectionScrollFollow();
      if (!fewResults) {
        virtualizer.scrollToIndex(Math.floor(index / Math.max(1, lanes)), { align: "auto" });
      }
      if (focusSelectableItem(id)) clearPendingItemFocus();
    };
    window.addEventListener(SELECTION_SCROLL_FOLLOW_EVENT, handler);
    return () => window.removeEventListener(SELECTION_SCROLL_FOLLOW_EVENT, handler);
  }, [view, lanes, virtualizer, fewResults]);

  const renderItemGridCard = (id: number) => {
    const item = view.get(id);
    if (!item) {
      return (
        <ItemPlaceholder key={id} height={Math.max(40, loadedRowHeight - GRID_GAP)} />
      );
    }
    const isSelected = selectedItemIdSet.has(item.id);
    return (
      <ItemGridCard
        key={item.id}
        item={item}
        viewProps={viewProps}
        ui={hostUi}
        selected={isSelected}
        variant={iconLayout ? "icon" : "card"}
        active={item.id === activeId}
      />
    );
  };

  // O(可视行) 几何定位：带 band 区间时直接算出候选未测行区间并叠加已测行，免除每帧遍历全部 50,000 项与 getComputedStyle 回流。
  const getItemRects = useCallback((band?: { top: number; bottom: number }): Map<number, Rect> => {
    const container = scrollRef.current;
    if (!container || rowCount <= 0) return new Map();

    let pad = paddingRef.current;
    if (!pad) {
      const style = getComputedStyle(container);
      pad = {
        top: parseFloat(style.paddingTop) || 0,
        left: parseFloat(style.paddingLeft) || 0,
        right: parseFloat(style.paddingRight) || 0,
      };
      paddingRef.current = pad;
    }
    const paddingTop = pad.top;
    const paddingLeft = pad.left;
    const paddingRight = pad.right;
    const contentWidth = container.clientWidth - paddingLeft - paddingRight;
    const colWidth = (contentWidth - (lanes - 1) * GRID_GAP) / lanes;

    const map = new Map<number, Rect>();
    const emitRow = (rowIndex: number, rowStart: number, rowSize: number) => {
      const top = paddingTop + rowStart;
      const bottom = top + rowSize - GRID_GAP;
      const baseIdx = rowIndex * lanes;
      for (let colIndex = 0; colIndex < lanes; colIndex++) {
        const itemIndex = baseIdx + colIndex;
        if (itemIndex >= count) break;
        const left = paddingLeft + colIndex * (colWidth + GRID_GAP);
        map.set(ids[itemIndex], { left, top, right: left + colWidth, bottom });
      }
    };

    const fallbackRowH = loadedRowHeight > 0 ? loadedRowHeight : rowEstimate;
    if (!band) {
      for (let rowIndex = 0; rowIndex < rowCount; rowIndex++) {
        const metric = rowMetricsRef.current.get(rowIndex);
        emitRow(rowIndex, metric?.start ?? rowIndex * fallbackRowH, metric?.size ?? fallbackRowH);
      }
      return map;
    }

    const metrics = rowMetricsRef.current;
    const estFirst = Math.max(0, Math.floor((band.top - paddingTop) / fallbackRowH) - 1);
    const estLast = Math.min(rowCount - 1, Math.ceil((band.bottom - paddingTop) / fallbackRowH) + 1);
    const hitRows: number[] = [];

    for (let r = estFirst; r <= estLast; r++) {
      if (metrics.has(r)) continue;
      const rowTop = paddingTop + r * fallbackRowH;
      const rowBottom = rowTop + fallbackRowH;
      if (rowBottom >= band.top && rowTop <= band.bottom) {
        hitRows.push(r);
      }
    }
    for (const [r, metric] of metrics) {
      if (r < 0 || r >= rowCount) continue;
      const rowTop = paddingTop + metric.start;
      const rowBottom = rowTop + metric.size;
      if (rowBottom >= band.top && rowTop <= band.bottom) {
        hitRows.push(r);
      }
    }
    hitRows.sort((a, b) => a - b);
    for (let i = 0; i < hitRows.length; i++) {
      const r = hitRows[i];
      const metric = metrics.get(r);
      emitRow(r, metric?.start ?? r * fallbackRowH, metric?.size ?? fallbackRowH);
    }
    return map;
  }, [lanes, rowCount, ids, count, rowEstimate, loadedRowHeight]);

  if (loading) {
    return <WorkspaceSkeleton view={iconLayout ? "icons" : "grid"} />;
  }

  if (count === 0) {
    return (
      <SelectionCanvas
        dataRegion="item-grid"
        className="min-h-0 flex-1 overflow-y-auto"
        itemIds={itemIds}
        selectedItemIds={selectedItemIds}
        onSelectItems={onSelectItems}
        scrollElementRef={scrollRef}
        onAddItems={onAddItems}
        onRefreshWorkspace={onRefreshWorkspace}
        containerTabIndex={0}
      >
        <WorkspaceEmptyState kind={libraryEmpty ? "library" : "filter"} onClearFilters={onClearFilters} onAddItems={onAddItems} />
      </SelectionCanvas>
    );
  }

  return (
    <SelectionCanvas
      dataRegion="item-grid"
      className={fewResults ? "min-h-0 flex-1 overflow-y-auto" : "min-h-0 flex-1 overflow-y-auto p-5"}
      itemIds={itemIds}
      selectedItemIds={selectedItemIds}
      onSelectItems={onSelectItems}
      scrollElementRef={scrollRef}
      getItemRects={fewResults ? undefined : getItemRects}
      onAddItems={onAddItems}
      onRefreshWorkspace={onRefreshWorkspace}
      containerTabIndex={activeMounted ? -1 : 0}
    >
      {fewResults ? (
        <div data-region="item-grid-inner" role="list" aria-label="项目列表" className="item-grid-few">
          {ids.map((id) => (
            <div key={id} className="item-grid-few-card">
              {renderItemGridCard(id)}
            </div>
          ))}
        </div>
      ) : (
        <div
          data-region="item-grid-inner"
          role="list"
          aria-label="项目列表"
          style={{ height: virtualizer.getTotalSize(), position: "relative" }}
        >
          {virtualItems.map((vRow) => {
            const startIdx = vRow.index * lanes;
            const rowIds = ids.slice(startIdx, Math.min(startIdx + lanes, count));
            return (
              <div
                key={vRow.key}
                data-index={vRow.index}
                ref={virtualizer.measureElement}
                role="presentation"
                style={{
                  position: "absolute",
                  top: vRow.start,
                  left: 0,
                  right: 0,
                  paddingBottom: GRID_GAP,
                  display: "grid",
                  gridTemplateColumns: `repeat(${lanes}, minmax(0, 1fr))`,
                  gap: GRID_GAP,
                }}
              >
                {rowIds.map((id) => renderItemGridCard(id))}
              </div>
            );
          })}
        </div>
      )}
    </SelectionCanvas>
  );
}
