import { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { CheckSquare, FilePlus2, FolderPlus, RefreshCw, XSquare } from "lucide-react";
import { applyContextSelection, applyMarqueeSelection, applyPointerSelection, stepMenuIndex, type MarqueeMode } from "../lib/itemQuery";
import { getWorkspaceSelectionAnchor, setWorkspaceSelectionAnchor } from "../lib/workspaceChrome";
import { shouldSuppressInternalDragClick } from "../stores/internalDragStore";
import { useEscapeKey } from "../hooks/useEscapeKey";
import { pickFilesToAdd, pickFoldersToAdd } from "../lib/importDialogs";
import { useOverlayGate } from "../lib/overlayGate";
import { isMacPlatform } from "../lib/platform";
import { MenuItem } from "./ContextMenu";

interface SelectionCanvasProps {
  itemIds: readonly number[];
  selectedItemIds: number[];
  onSelectItems: (itemIds: number[]) => void;
  children: React.ReactNode;
  className?: string;
  dataRegion?: string;
  /** 将滚动容器的 DOM 元素同步到此 ref，供虚拟化器（virtualizer）使用 */
  scrollElementRef?: React.RefObject<HTMLDivElement | null>;
  /**
   * 返回每个 item 在滚动容器内容坐标系中的几何矩形。
   * 若提供，框选将基于这些逻辑坐标命中全部 item（包括虚拟化卸载的项），
   * 否则回退到 querySelectorAll 仅命中当前 DOM 中的项。
   */
  getItemRects?: (band?: { top: number; bottom: number }) => Map<number, Rect>;
  /** 空白右键背景菜单的「添加文件/文件夹」入口（与顶栏添加按钮同一导入流程） */
  onAddItems?: (paths: string[]) => Promise<void>;
  /** 空白右键背景菜单的「刷新」入口（显式对账 + 图标重取） */
  onRefreshWorkspace?: () => Promise<void>;
  /** 容器 Tab 停点（roving focus）：活动项未挂载时 0，活动项可见时 -1 */
  containerTabIndex?: number;
}

export interface Rect {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

interface SelectionBox {
  left: number;
  top: number;
  width: number;
  height: number;
  /** 减选（Alt+框选）时选框渲染为虚线灰调，与正选区分 */
  mode: MarqueeMode;
}

/** 距上/下边缘多少 px 内触发框选自动滚动 */
const EDGE_ZONE = 48;
/** 自动滚动每帧最大像素 */
const MAX_SCROLL_SPEED = 20;

let scrollFollowTargetId: number | null = null;
export const SELECTION_SCROLL_FOLLOW_EVENT = "taglauncher:selection-scroll-follow";

/** 键盘导航或快速定位前调用：声明本次选中变化需要滚动跟随；force=true 时即使目标已在当前选中集也会主动滚入视口。 */
export function requestSelectionScrollFollow(itemId: number, options?: { force?: boolean }): void {
  scrollFollowTargetId = itemId;
  if (options?.force && typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent(SELECTION_SCROLL_FOLLOW_EVENT, { detail: { id: itemId } }));
  }
}

/** 视图滚动效果消费一次标记：返回 null 表示本次选中变化无需滚动跟随。 */
export function consumeSelectionScrollFollow(): number | null {
  const id = scrollFollowTargetId;
  scrollFollowTargetId = null;
  return id;
}

function clientRectToContentRect(rect: Rect, container: HTMLElement): Rect {
  const containerRect = container.getBoundingClientRect();
  return {
    left: rect.left - containerRect.left + container.scrollLeft,
    top: rect.top - containerRect.top + container.scrollTop,
    right: rect.right - containerRect.left + container.scrollLeft,
    bottom: rect.bottom - containerRect.top + container.scrollTop,
  };
}

function rectsIntersect(a: Rect, b: Rect) {
  return a.left <= b.right && a.right >= b.left && a.top <= b.bottom && a.bottom >= b.top;
}

function getSelectionRect(startX: number, startY: number, currentX: number, currentY: number): Rect {
  return {
    left: Math.min(startX, currentX),
    top: Math.min(startY, currentY),
    right: Math.max(startX, currentX),
    bottom: Math.max(startY, currentY),
  };
}

function shouldStartSelection(target: EventTarget, container: HTMLElement) {
  if (!(target instanceof HTMLElement)) return false;
  if (target.closest("[data-selectable-item-id]")) return false;
  if (target.closest("button,a,input,select,textarea,[role='button'],[data-no-marquee-select]")) return false;
  return container.contains(target);
}

function sameNumberArray(a: readonly number[], b: readonly number[]) {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function sameIdSet(arr: number[], set: Set<number>) {
  if (arr.length !== set.size) return false;
  for (const id of arr) if (!set.has(id)) return false;
  return true;
}

export function SelectionCanvas({
  itemIds,
  selectedItemIds,
  onSelectItems,
  children,
  className,
  dataRegion,
  scrollElementRef,
  getItemRects,
  onAddItems,
  onRefreshWorkspace,
  containerTabIndex,
}: SelectionCanvasProps) {
  const [backgroundMenu, setBackgroundMenu] = useState<{ x: number; y: number } | null>(null);
  useEscapeKey(() => setBackgroundMenu(null), backgroundMenu !== null);
  const containerRef = useRef<HTMLDivElement>(null);
  const dragRef = useRef<{
    pointerId: number;
    startClientX: number;
    startClientY: number;
    startContentX: number;
    startContentY: number;
    lastX: number;
    lastY: number;
    active: boolean;
    mode: MarqueeMode;
    prevSelected: number[];
  } | null>(null);
  const selectedItemIdsRef = useRef(selectedItemIds);
  const itemIdsRef = useRef(itemIds);
  const prevItemIdsRef = useRef<readonly number[] | null>(null);
  const onSelectItemsRef = useRef(onSelectItems);
  const autoScrollRafRef = useRef<number | null>(null);
  const ignoreClickRef = useRef(false);
  const [selectionBox, setSelectionBox] = useState<SelectionBox | null>(null);

  useEffect(() => {
    selectedItemIdsRef.current = selectedItemIds;
  }, [selectedItemIds]);

  useEffect(() => {
    itemIdsRef.current = itemIds;
  }, [itemIds]);

  useEffect(() => {
    onSelectItemsRef.current = onSelectItems;
  }, [onSelectItems]);

  // 仅在 itemIds 集合真正变化且当前非空选集时清理失效选中项；
  // 空选集（日常浏览/搜索的默认态）直接跳过，免除每次视图变化对 50k ID 做全量比对与过滤。
  useEffect(() => {
    const currentSelected = selectedItemIdsRef.current;
    if (currentSelected.length === 0) {
      prevItemIdsRef.current = itemIds;
      return;
    }
    if (prevItemIdsRef.current !== null && sameNumberArray(prevItemIdsRef.current, itemIds)) return;
    prevItemIdsRef.current = itemIds;

    const valid = new Set(itemIds);
    // 保留用户既有的选中顺序与末项活动焦点，不因视图重排悄悄改变 activeId
    const next = currentSelected.filter((id) => valid.has(id));
    if (!sameNumberArray(next, currentSelected)) {
      onSelectItems(next);
    }
  }, [itemIds, onSelectItems]);

  const collectIntersectingItems = useCallback((contentRect: Rect) => {
    const container = containerRef.current;
    if (!container) return [] as number[];

    if (getItemRects) {
      const result: number[] = [];
      for (const [id, rect] of getItemRects({ top: contentRect.top, bottom: contentRect.bottom })) {
        if (rectsIntersect(contentRect, rect)) {
          result.push(id);
        }
      }
      return result;
    }

    return Array.from(container.querySelectorAll<HTMLElement>("[data-selectable-item-id]"))
      .filter((node) => {
        const rect = clientRectToContentRect(node.getBoundingClientRect(), container);
        return rectsIntersect(contentRect, rect);
      })
      .map((node) => Number(node.dataset.selectableItemId))
      .filter((id) => Number.isFinite(id));
  }, [getItemRects]);

  const applySelectionAt = useCallback((clientX: number, clientY: number) => {
    const drag = dragRef.current;
    const container = containerRef.current;
    if (!drag || !container) return;

    const containerRect = container.getBoundingClientRect();
    const curContentX = clientX - containerRect.left + container.scrollLeft;
    const curContentY = clientY - containerRect.top + container.scrollTop;
    const contentRect = getSelectionRect(drag.startContentX, drag.startContentY, curContentX, curContentY);
    setSelectionBox({
      left: contentRect.left,
      top: contentRect.top,
      width: contentRect.right - contentRect.left,
      height: contentRect.bottom - contentRect.top,
      mode: drag.mode,
    });

    // 每帧按当前选框实时重算命中集：回缩选框立即取消移出框外的对象，自动滚动时锚点也锁定在内容起点
    const hit = new Set(collectIntersectingItems(contentRect));
    const unchanged = drag.mode === "add"
      ? sameIdSet(selectedItemIdsRef.current, hit)
      : false;
    if (unchanged) return;
    const next = applyMarqueeSelection(drag.mode, drag.prevSelected, hit);
    if (!sameNumberArray(selectedItemIdsRef.current, next)) {
      selectedItemIdsRef.current = next;
      onSelectItemsRef.current(next);
    }
  }, [collectIntersectingItems]);

  const stopAutoScroll = useCallback(() => {
    if (autoScrollRafRef.current !== null) {
      cancelAnimationFrame(autoScrollRafRef.current);
      autoScrollRafRef.current = null;
    }
  }, []);

  const selectionRafRef = useRef<number | null>(null);
  const pendingPointerRef = useRef<{ x: number; y: number } | null>(null);
  const scheduleApplySelectionAt = useCallback((clientX: number, clientY: number) => {
    pendingPointerRef.current = { x: clientX, y: clientY };
    if (selectionRafRef.current !== null) return;
    selectionRafRef.current = requestAnimationFrame(() => {
      selectionRafRef.current = null;
      const pending = pendingPointerRef.current;
      if (pending) applySelectionAt(pending.x, pending.y);
    });
  }, [applySelectionAt]);

  const cancelScheduledSelection = useCallback(() => {
    if (selectionRafRef.current !== null) {
      cancelAnimationFrame(selectionRafRef.current);
      selectionRafRef.current = null;
    }
    pendingPointerRef.current = null;
  }, []);

  const autoScrollStep = useCallback(() => {
    autoScrollRafRef.current = null;
    const drag = dragRef.current;
    const container = containerRef.current;
    if (!drag || !drag.active || !container) return;

    const r = container.getBoundingClientRect();
    let vel = 0;
    if (drag.lastY < r.top + EDGE_ZONE) {
      const depth = Math.min(1, (r.top + EDGE_ZONE - drag.lastY) / EDGE_ZONE);
      vel = -Math.ceil(depth * MAX_SCROLL_SPEED);
    } else if (drag.lastY > r.bottom - EDGE_ZONE) {
      const depth = Math.min(1, (drag.lastY - (r.bottom - EDGE_ZONE)) / EDGE_ZONE);
      vel = Math.ceil(depth * MAX_SCROLL_SPEED);
    }
    if (vel === 0) return;

    const maxScroll = container.scrollHeight - container.clientHeight;
    const nextTop = Math.max(0, Math.min(maxScroll, container.scrollTop + vel));
    if (nextTop === container.scrollTop) return;

    container.scrollTop = nextTop;
    applySelectionAt(drag.lastX, drag.lastY);
    autoScrollRafRef.current = requestAnimationFrame(autoScrollStep);
  }, [applySelectionAt]);

  const maybeStartAutoScroll = useCallback(() => {
    const drag = dragRef.current;
    const container = containerRef.current;
    if (!drag || !container || autoScrollRafRef.current !== null) return;
    const r = container.getBoundingClientRect();
    if (drag.lastY < r.top + EDGE_ZONE || drag.lastY > r.bottom - EDGE_ZONE) {
      autoScrollRafRef.current = requestAnimationFrame(autoScrollStep);
    }
  }, [autoScrollStep]);

  const handlePointerDown = (event: React.PointerEvent<HTMLDivElement>) => {
    const mac = isMacPlatform();
    // macOS 下 Control+Click 为系统级辅助点按（右键菜单）手势，button 仍为 0，不得启动框选或清选
    if (event.button !== 0 || (mac && event.ctrlKey)) return;
    if (!shouldStartSelection(event.target, event.currentTarget)) return;

    const toggleMod = mac ? event.metaKey : event.ctrlKey || event.metaKey;
    const containerRect = event.currentTarget.getBoundingClientRect();
    dragRef.current = {
      pointerId: event.pointerId,
      startClientX: event.clientX,
      startClientY: event.clientY,
      startContentX: event.clientX - containerRect.left + event.currentTarget.scrollLeft,
      startContentY: event.clientY - containerRect.top + event.currentTarget.scrollTop,
      lastX: event.clientX,
      lastY: event.clientY,
      active: false,
      mode: event.altKey ? "subtract" : toggleMod ? "toggle" : "add",
      prevSelected: selectedItemIdsRef.current,
    };
    event.currentTarget.setPointerCapture(event.pointerId);
  };

  const handlePointerMove = (event: React.PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    const container = containerRef.current;
    if (!drag || drag.pointerId !== event.pointerId || !container) return;

    const moved = Math.hypot(event.clientX - drag.startClientX, event.clientY - drag.startClientY);
    if (!drag.active && moved < 6) return;
    drag.active = true;
    drag.lastX = event.clientX;
    drag.lastY = event.clientY;

    scheduleApplySelectionAt(event.clientX, event.clientY);
    maybeStartAutoScroll();
  };

  const endDrag = () => {
    stopAutoScroll();
    cancelScheduledSelection();
    const drag = dragRef.current;
    if (drag?.active) applySelectionAt(drag.lastX, drag.lastY);
    setSelectionBox(null);
    dragRef.current = null;
  };

  const handlePointerUp = (event: React.PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag || drag.pointerId !== event.pointerId) return;

    if (!drag.active) {
      if (selectedItemIdsRef.current.length > 0) {
        onSelectItemsRef.current([]);
      }
      setWorkspaceSelectionAnchor(null);
    } else {
      ignoreClickRef.current = true;
      endDrag();
      // 结算后找视图顺序首项设为锚点（find 命中即停，不再对 50k 数组全量 filter 分配）
      if (selectedItemIdsRef.current.length > 0) {
        const finalIds = new Set(selectedItemIdsRef.current);
        const firstAnchor = itemIdsRef.current.find((id) => finalIds.has(id));
        if (firstAnchor !== undefined) setWorkspaceSelectionAnchor(firstAnchor);
      }
      event.currentTarget.releasePointerCapture(event.pointerId);
      return;
    }

    endDrag();
    event.currentTarget.releasePointerCapture(event.pointerId);
  };

  const handlePointerCancel = (event: React.PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag || drag.pointerId !== event.pointerId) return;

    stopAutoScroll();
    cancelScheduledSelection();
    if (drag.active) {
      selectedItemIdsRef.current = drag.prevSelected;
      onSelectItemsRef.current(drag.prevSelected);
    }
    setSelectionBox(null);
    dragRef.current = null;
    event.currentTarget.releasePointerCapture(event.pointerId);
  };

  const handleClick = (event: React.MouseEvent<HTMLDivElement>) => {
    if (ignoreClickRef.current) {
      ignoreClickRef.current = false;
      return;
    }
    if (shouldSuppressInternalDragClick()) return;
    const mac = isMacPlatform();
    // macOS 下 Control+Click 交由 onContextMenu 处理选中集，click 阶段不得当成加选反选掉目标项
    if (event.button !== 0 || (mac && event.ctrlKey)) return;
    const target = event.target;
    if (!(target instanceof Element)) return;
    if (target.closest("button,a,input,select,textarea,[role='button'],[data-item-drag]")) return;
    const node = target.closest("[data-selectable-item-id]");
    if (!(node instanceof HTMLElement) || !event.currentTarget.contains(node)) return;
    const clickedId = Number(node.dataset.selectableItemId);
    if (!Number.isFinite(clickedId)) return;

    const result = applyPointerSelection(
      itemIdsRef.current,
      selectedItemIdsRef.current,
      clickedId,
      {
        shift: event.shiftKey,
        additive: mac ? event.metaKey : event.ctrlKey || event.metaKey,
        anchorId: getWorkspaceSelectionAnchor(),
      },
    );
    setWorkspaceSelectionAnchor(result.anchorId);
    if (!sameNumberArray(result.ids, selectedItemIdsRef.current)) {
      selectedItemIdsRef.current = result.ids;
      onSelectItemsRef.current(result.ids);
    }
  };

  const handleContextMenu = (event: React.MouseEvent<HTMLDivElement>) => {
    const target = event.target;
    if (!(target instanceof Element)) return;
    const node = target.closest("[data-selectable-item-id]");
    if (!(node instanceof HTMLElement) || !event.currentTarget.contains(node)) {
      event.preventDefault();
      setBackgroundMenu({ x: event.clientX, y: event.clientY });
      return;
    }
    const targetId = Number(node.dataset.selectableItemId);
    if (!Number.isFinite(targetId)) return;

    const result = applyContextSelection(
      selectedItemIdsRef.current,
      targetId,
      getWorkspaceSelectionAnchor(),
    );
    setWorkspaceSelectionAnchor(result.anchorId);
    if (!sameNumberArray(result.ids, selectedItemIdsRef.current)) {
      selectedItemIdsRef.current = result.ids;
      onSelectItemsRef.current(result.ids);
    }
  };

  useEffect(() => () => {
    stopAutoScroll();
    cancelScheduledSelection();
  }, [stopAutoScroll, cancelScheduledSelection]);

  return (
    <div
      ref={(el) => {
        containerRef.current = el;
        if (scrollElementRef) (scrollElementRef as React.MutableRefObject<HTMLDivElement | null>).current = el;
      }}
      data-region={dataRegion}
      className={`relative ${containerTabIndex === 0 ? "selection-canvas-focusable " : ""}${className ?? ""}`}
      tabIndex={containerTabIndex}
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={handlePointerUp}
      onPointerCancel={handlePointerCancel}
      onClick={handleClick}
      onContextMenu={handleContextMenu}
    >
      {children}
      {selectionBox && (
        <div
          className={selectionBox.mode === "subtract"
            ? "pointer-events-none absolute rounded-[var(--radius-sm)] border border-dashed border-[var(--border-strong)] bg-[color-mix(in_srgb,var(--text-faint)_10%,transparent)]"
            : "pointer-events-none absolute rounded-[var(--radius-sm)] border border-[color-mix(in_srgb,var(--accent-primary)_78%,transparent)] bg-[color-mix(in_srgb,var(--accent-primary)_12%,transparent)]"}
          style={{
            left: selectionBox.left,
            top: selectionBox.top,
            width: selectionBox.width,
            height: selectionBox.height,
            zIndex: "var(--z-context-overlay)",
          }}
        />
      )}
      {backgroundMenu && (
        <BackgroundContextMenu
          x={backgroundMenu.x}
          y={backgroundMenu.y}
          hasSelection={selectedItemIdsRef.current.length > 0}
          hasItems={itemIdsRef.current.length > 0}
          onClose={() => setBackgroundMenu(null)}
          onAddItems={onAddItems}
          onRefreshWorkspace={onRefreshWorkspace}
          onSelectAll={() => onSelectItemsRef.current([...itemIdsRef.current])}
          onClearSelection={() => onSelectItemsRef.current([])}
        />
      )}
    </div>
  );
}

function BackgroundContextMenu({
  x,
  y,
  hasSelection,
  hasItems,
  onClose,
  onAddItems,
  onRefreshWorkspace,
  onSelectAll,
  onClearSelection,
}: {
  x: number;
  y: number;
  hasSelection: boolean;
  hasItems: boolean;
  onClose: () => void;
  onAddItems?: (paths: string[]) => Promise<void>;
  onRefreshWorkspace?: () => Promise<void>;
  onSelectAll: () => void;
  onClearSelection: () => void;
}) {
  useOverlayGate();
  const menuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    menuRef.current?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
  }, []);

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.altKey || event.ctrlKey || event.metaKey) return;
      if (event.isComposing) return;
      const menu = menuRef.current;
      if (!menu) return;
      const items = Array.from(menu.querySelectorAll<HTMLElement>('[role="menuitem"]'));
      if (items.length === 0) return;
      const active = event.target instanceof HTMLElement ? event.target : null;
      const current = items.findIndex((el) => el === active || (active !== null && el.contains(active)));
      const next = stepMenuIndex(items.length, current, event.key);
      if (next == null) return;
      event.preventDefault();
      items[next]?.focus();
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, []);

  return createPortal(
    <>
      <div
        data-context-menu=""
        data-workspace-overlay=""
        className="fixed inset-0"
        style={{ zIndex: "var(--z-context-overlay)" }}
        onClick={onClose}
        onContextMenu={(event) => {
          event.preventDefault();
          onClose();
        }}
      />
      <div
        ref={menuRef}
        data-context-menu=""
        role="menu"
        className="modal-surface fixed w-[200px] overflow-y-auto p-1.5"
        style={{
          zIndex: "var(--z-context-menu)",
          left: Math.min(x, Math.max(8, window.innerWidth - 216)),
          top: Math.min(y, Math.max(8, window.innerHeight - 220)),
          boxShadow: "var(--shadow-dropdown)",
        }}
      >
        {onAddItems && (
          <>
            <MenuItem
              icon={FilePlus2}
              label="添加文件"
              onClick={async () => {
                onClose();
                const paths = await pickFilesToAdd();
                if (paths) await onAddItems(paths);
              }}
            />
            <MenuItem
              icon={FolderPlus}
              label="添加文件夹"
              onClick={async () => {
                onClose();
                const paths = await pickFoldersToAdd();
                if (paths) await onAddItems(paths);
              }}
            />
          </>
        )}
        {hasItems && (
          <MenuItem
            icon={CheckSquare}
            label="全选"
            onClick={() => {
              onSelectAll();
              onClose();
            }}
          />
        )}
        {hasSelection && (
          <MenuItem
            icon={XSquare}
            label="清空选择"
            onClick={() => {
              onClearSelection();
              onClose();
            }}
          />
        )}
        {onRefreshWorkspace && (
          <MenuItem
            icon={RefreshCw}
            label="刷新"
            onClick={() => {
              void onRefreshWorkspace();
              onClose();
            }}
          />
        )}
      </div>
    </>,
    document.body,
  );
}
