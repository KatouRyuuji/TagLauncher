import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { measureElement as measureRowElement, useVirtualizer } from "@tanstack/react-virtual";
import { createMeasuredSizes } from "../lib/virtualMeasure";
import { registerVirtualDiag } from "../lib/virtualDiag";
import { ArrowDown, ArrowUp } from "lucide-react";
import type { ItemViewProps, ItemWithTags } from "../types";
import { ItemPlaceholder, useLoadedRowHeight } from "./ItemPlaceholder";
import { useViewData } from "../hooks/useViewData";
import { useEarlyEnsureRange } from "../hooks/useEarlyEnsureRange";
import { useModItemSlots } from "../hooks/useModItemSlots";
import { visibleRowRange } from "../lib/visibleRange";
import { useAppStore } from "../stores/appStore";
import { scaledRowEstimate } from "../lib/uiFontScale";
import { isHeaderSortActive, isHeaderSortDesc, toggleHeaderSort, type ListHeaderColumn } from "../lib/itemQuery";
import { peekPendingItemFocus, focusSelectableItem, clearPendingItemFocus } from "../lib/workspaceChrome";
import { ITEM_LIST_BASE_ROW_HEIGHT, ITEM_LIST_COMPACT_ROW_HEIGHT, ITEM_LIST_GRID_TEMPLATE, ItemRowResolved } from "./ItemRow";
import { WorkspaceEmptyState } from "./WorkspaceEmptyState";
import { WorkspaceSkeleton } from "./WorkspaceSkeleton";
import { SelectionCanvas, SELECTION_SCROLL_FOLLOW_EVENT, consumeSelectionScrollFollow, type Rect } from "./SelectionCanvas";
import type { ContextSelectionInfo, ItemHostUiState } from "./ItemCard";

type ItemRowViewProps = Omit<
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

const ItemListRow = memo(function ItemListRow({
  item,
  viewProps,
  ui,
  selected,
  active,
}: {
  item: ItemWithTags;
  viewProps: ItemRowViewProps;
  ui: ItemHostUiState;
  selected: boolean;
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
    <ItemRowResolved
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
      getDragItemIds={getDragItemIds}
      active={active}
    />
  );
});

function SortableHeaderCell({
  column,
  label,
  align,
  className,
}: {
  column: ListHeaderColumn;
  label: string;
  align?: "right";
  className?: string;
}) {
  const sortMode = useAppStore((state) => state.sortMode);
  const setSortMode = useAppStore((state) => state.setSortMode);
  const active = isHeaderSortActive(sortMode, column);
  const desc = isHeaderSortDesc(sortMode, column);
  const Arrow = desc ? ArrowDown : ArrowUp;

  return (
    <button
      type="button"
      aria-pressed={active}
      onClick={() => setSortMode(toggleHeaderSort(sortMode, column))}
      title={
        column === "name"
          ? sortMode === "name"
            ? "再点一次按名称降序"
            : sortMode === "name-desc"
              ? "再点一次回到智能排序"
              : "按名称升序"
          : active
            ? "再点一次回到智能排序"
            : `按${label}排序`
      }
      className={`group inline-flex h-8 items-center gap-1 text-[length:calc(13px*var(--ui-font-scale,1))] font-semibold transition-colors ${
        align === "right" ? "justify-end text-right" : "text-left"
      } ${active ? "text-[var(--accent-primary)]" : "text-[var(--text-faint)] hover:text-[var(--text-secondary)]"} ${className ?? ""}`}
    >
      {label}
      <Arrow
        className={`h-3 w-3 transition-opacity ${active ? "opacity-100" : "opacity-0 group-hover:opacity-50"}`}
        strokeWidth={2}
        aria-hidden="true"
      />
    </button>
  );
}

export function ItemListView({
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
  const listDensity = useAppStore((state) => state.listDensity);
  const uiFontScale = useAppStore((state) => state.uiFontScale);
  const searchQuery = useAppStore((state) => state.searchQuery);
  const iconSizeScale = useAppStore((state) => state.iconSizeScale);
  const cardSizeScale = useAppStore((state) => state.cardSizeScale);
  const showRecent = useAppStore((state) => state.showRecent);
  const showNotes = useAppStore((state) => state.showNotes);
  const modSlots = useModItemSlots();
  const hostUi = useMemo<ItemHostUiState>(
    () => ({ searchQuery, iconSizeScale, cardSizeScale, listDensity, showRecent, showNotes, modSlots }),
    [searchQuery, iconSizeScale, cardSizeScale, listDensity, showRecent, showNotes, modSlots],
  );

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

  const dataVersion = useViewData(view);
  const ids = view.ids;
  const count = ids.length;
  const itemIds = ids;
  const rowHeightEstimate = scaledRowEstimate(
    listDensity === "compact" ? ITEM_LIST_COMPACT_ROW_HEIGHT : ITEM_LIST_BASE_ROW_HEIGHT,
    uiFontScale,
  );

  const scrollRef = useRef<HTMLDivElement>(null);
  const rowMetricsRef = useRef<Map<number, { start: number; size: number }>>(new Map());

  const loadedRowHeight = useLoadedRowHeight(scrollRef, rowHeightEstimate);
  const viewRef = useRef(view);
  useLayoutEffect(() => {
    viewRef.current = view;
  });
  const rowHeightRef = useRef(loadedRowHeight);
  const countRef = useRef(count);
  rowHeightRef.current = loadedRowHeight;
  countRef.current = count;
  useEarlyEnsureRange(
    scrollRef,
    () => {
      const el = scrollRef.current;
      const rowH = rowHeightRef.current;
      if (!el || !(rowH > 0)) return null;
      const { start, end } = visibleRowRange(el.scrollTop, el.clientHeight, rowH, 6, countRef.current);
      return { start, end };
    },
    (start, end) => viewRef.current.ensureRange(start, end),
    !loading && count > 0,
  );
  const getRowKey = useCallback(
    (index: number) => (
      ids[index] !== undefined
        ? `${ids[index]}@${listDensity}@${uiFontScale}@${showNotes ? "n" : "0"}@${showRecent ? "r" : "0"}`
        : index
    ),
    [ids, listDensity, uiFontScale, showNotes, showRecent],
  );
  const [measured] = useState(createMeasuredSizes);
  const measureRow = useMemo(() => measured.wrap(measureRowElement), [measured]);
  const virtualizer = useVirtualizer({
    count,
    getScrollElement: () => scrollRef.current,
    estimateSize: (index) => measured.estimate(getRowKey(index), loadedRowHeight),
    measureElement: measureRow,
    useAnimationFrameWithResizeObserver: true,
    getItemKey: getRowKey,
    overscan: 6,
    onChange: (instance) => {
      const rows = instance.getVirtualIndexes();
      if (rows.length > 0) viewRef.current.ensureRange(rows[0], rows[rows.length - 1] + 1);
    },
  });

  useEffect(() => registerVirtualDiag("listVirtual", virtualizer, () => scrollRef.current), [virtualizer]);

  const virtualItems = virtualizer.getVirtualItems();
  useLayoutEffect(() => {
    rowMetricsRef.current.clear();
  }, [ids, listDensity, uiFontScale, showNotes, showRecent]);

  useLayoutEffect(() => {
    for (const vRow of virtualItems) {
      rowMetricsRef.current.set(vRow.index, { start: vRow.start, size: vRow.size });
    }
  }, [virtualItems]);

  const firstRow = virtualItems[0]?.index ?? 0;
  const lastRow = virtualItems[virtualItems.length - 1]?.index ?? -1;
  useEffect(() => {
    if (lastRow >= firstRow) view.ensureRange(firstRow, lastRow + 1);
  }, [view, firstRow, lastRow]);

  const lastSelectedId = selectedItemIds[selectedItemIds.length - 1];

  const activeId = lastSelectedId ?? null;
  const activeMounted = useMemo(() => {
    if (activeId == null) return false;
    const idx = view.indexOf(activeId);
    if (idx < 0 || view.get(activeId) === undefined) return false;
    return virtualItems.some((v) => v.index === idx);
    // dataVersion 触发页数据到达后重算（占位符替换为真实行后才有 tabIndex=0）
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeId, view, virtualItems, dataVersion]);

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
    const index = view.indexOf(lastSelectedId);
    if (index < 0) return;
    virtualizer.scrollToIndex(index, { align: "auto" });
  }, [lastSelectedId, view, virtualizer]);

  // 快速定位目标恰好已被选中时，选中 ID 不会变化，通过显式事件强制滚入视口并聚焦
  useEffect(() => {
    const handler = (event: Event) => {
      const id = (event as CustomEvent<{ id?: unknown }>).detail?.id;
      if (typeof id !== "number") return;
      const index = view.indexOf(id);
      if (index < 0) return;
      consumeSelectionScrollFollow();
      virtualizer.scrollToIndex(index, { align: "auto" });
      if (focusSelectableItem(id)) clearPendingItemFocus();
    };
    window.addEventListener(SELECTION_SCROLL_FOLLOW_EVENT, handler);
    return () => window.removeEventListener(SELECTION_SCROLL_FOLLOW_EVENT, handler);
  }, [view, virtualizer]);

  // O(可视行) 几何定位：带 band 时直接按区间访问候选未测行与已测行，免除每帧扫描 50,000 行
  const rowContainerRef = useRef<HTMLDivElement>(null);
  const getItemRects = useCallback((band?: { top: number; bottom: number }): Map<number, Rect> => {
    const container = scrollRef.current;
    if (!container || count <= 0) return new Map();

    const rowContainer = rowContainerRef.current;
    const containerRect = container.getBoundingClientRect();
    const baseLeft = rowContainer
      ? rowContainer.getBoundingClientRect().left - containerRect.left + container.scrollLeft
      : 0;
    const baseTop = rowContainer
      ? rowContainer.getBoundingClientRect().top - containerRect.top + container.scrollTop
      : 0;
    const contentWidth = rowContainer?.clientWidth ?? container.clientWidth;
    const right = baseLeft + contentWidth;

    const map = new Map<number, Rect>();
    if (!band) {
      for (let index = 0; index < count; index++) {
        const metric = rowMetricsRef.current.get(index);
        const start = metric?.start ?? index * rowHeightEstimate;
        const size = metric?.size ?? rowHeightEstimate;
        map.set(ids[index], {
          left: baseLeft,
          top: baseTop + start,
          right,
          bottom: baseTop + start + size,
        });
      }
      return map;
    }

    const metrics = rowMetricsRef.current;
    const estFirst = Math.max(0, Math.floor((band.top - baseTop) / rowHeightEstimate) - 1);
    const estLast = Math.min(count - 1, Math.ceil((band.bottom - baseTop) / rowHeightEstimate) + 1);
    const hitRows: number[] = [];

    for (let index = estFirst; index <= estLast; index++) {
      if (metrics.has(index)) continue;
      const top = baseTop + index * rowHeightEstimate;
      const bottom = top + rowHeightEstimate;
      if (bottom >= band.top && top <= band.bottom) {
        hitRows.push(index);
      }
    }
    for (const [index, metric] of metrics) {
      if (index < 0 || index >= count) continue;
      const top = baseTop + metric.start;
      const bottom = top + metric.size;
      if (bottom >= band.top && top <= band.bottom) {
        hitRows.push(index);
      }
    }
    hitRows.sort((a, b) => a - b);
    for (let i = 0; i < hitRows.length; i++) {
      const index = hitRows[i];
      const metric = metrics.get(index);
      const start = metric?.start ?? index * rowHeightEstimate;
      const size = metric?.size ?? rowHeightEstimate;
      map.set(ids[index], {
        left: baseLeft,
        top: baseTop + start,
        right,
        bottom: baseTop + start + size,
      });
    }
    return map;
  }, [ids, count, rowHeightEstimate]);

  if (loading) {
    return <WorkspaceSkeleton view="list" />;
  }

  if (count === 0) {
    return (
      <SelectionCanvas
        dataRegion="item-list"
        className="min-h-0 flex-1 overflow-y-auto [scrollbar-gutter:stable]"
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
      dataRegion="item-list"
      className="min-h-0 flex-1 overflow-y-auto [scrollbar-gutter:stable]"
      itemIds={itemIds}
      selectedItemIds={selectedItemIds}
      onSelectItems={onSelectItems}
      scrollElementRef={scrollRef}
      getItemRects={getItemRects}
      onAddItems={onAddItems}
      onRefreshWorkspace={onRefreshWorkspace}
      containerTabIndex={activeMounted ? -1 : 0}
    >
      <div>
        <div
          className="sticky top-0 z-10 grid h-9 items-center gap-3 border-b border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-4"
          style={{ gridTemplateColumns: ITEM_LIST_GRID_TEMPLATE }}
        >
          <span aria-hidden="true" />
          <SortableHeaderCell column="name" label="名称" className="pl-[46px]" />
          <span className="instrument-label">标签</span>
          <SortableHeaderCell column="type" label="类型" align="right" />
        </div>

        <div ref={rowContainerRef} role="list" aria-label="项目列表" style={{ height: virtualizer.getTotalSize() + 12, position: "relative" }}>
          {virtualItems.map((vRow) => {
            const item = view.at(vRow.index);
            if (!item) {
              return (
                <div
                  key={vRow.key}
                  data-index={vRow.index}
                  ref={virtualizer.measureElement}
                  role="presentation"
                  style={{ position: "absolute", top: vRow.start, left: 0, right: 0 }}
                >
                  <ItemPlaceholder height={loadedRowHeight} />
                </div>
              );
            }
            const isSelected = selectedItemIdSet.has(item.id);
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
                }}
              >
                <ItemListRow
                  item={item}
                  viewProps={viewProps}
                  ui={hostUi}
                  selected={isSelected}
                  active={item.id === activeId}
                />
              </div>
            );
          })}
        </div>
      </div>
    </SelectionCanvas>
  );
}
