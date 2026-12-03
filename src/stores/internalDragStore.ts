import { create } from "zustand";

export type InternalDragHoverTarget =
  | { kind: "tag-item"; itemId: number }
  | { kind: "item-cabinet"; cabinetId: number }
  | { kind: "item-favorites" }
  | { kind: "item-clear-current-filter" }
  | { kind: "item-remove-from-app" }
  // targetIdx 为悬停的标签下标；after 表示指针落在该标签右半区（插入到其后）
  | { kind: "reorder-tag"; itemId: number; targetIdx: number; after: boolean }
  | { kind: "reorder-remove"; itemId: number }
  // 侧栏排序：落在该行的上半区插到其前，下半区（after）插到其后
  | { kind: "sidebar-tag"; tagId: number; after: boolean }
  // 文件柜（F16）：into = 落在行中部，成为它的子柜；否则按上/下半区排到它前/后（并与它同级）
  | { kind: "sidebar-cabinet"; cabinetId: number; after: boolean; into?: boolean }
  // 侧栏「编辑层级」（F14）：落到某标签上 = 成为它的子标签（move=按住 Alt 换边）；blocked 为不可放的原因
  | { kind: "tag-parent"; tagId: number; move: boolean; blocked: string | null }
  | { kind: "tag-root"; blocked: string | null }
  | null;

export type InternalDragPayload =
  | { kind: "tag"; tagId: number; label: string; color: string }
  // itemIds：整组拖时为整个选中集（缺省语义 = [itemId]）
  | { kind: "item"; itemId: number; label: string; itemIds?: number[] }
  | { kind: "cabinet"; cabinetId: number; label: string; color: string }
  | {
      kind: "reorder-tag";
      itemId: number;
      sourceIdx: number;
      tagId: number;
      label: string;
      color: string;
      tagIds: number[];
    };

export interface InternalDragState {
  drag: (InternalDragPayload & { x: number; y: number }) | null;
  hoverTarget: InternalDragHoverTarget;
  suppressClickUntil: number;
  startDrag: (payload: InternalDragPayload, x: number, y: number) => void;
  updateDrag: (x: number, y: number) => void;
  setHoverTarget: (target: InternalDragHoverTarget) => void;
  finishDrag: () => void;
  suppressClicks: () => void;
}

// ── 高频指针位置独立通道 ─────────────────────────────────────────────────────
// 拖拽移动期间（60-120Hz）只有 InternalDragGhost 需要感知 (x, y) 像素位移；
// 将其从 Zustand 根状态更新中解耦，避免每帧触发全屏卡片、标签胶囊与侧栏的百余个选择器重算。
let dragPointerX = 0;
let dragPointerY = 0;
const dragPositionListeners = new Set<(x: number, y: number) => void>();

export function getDragPointerPosition(): { x: number; y: number } {
  return { x: dragPointerX, y: dragPointerY };
}

export function subscribeDragPosition(listener: (x: number, y: number) => void): () => void {
  dragPositionListeners.add(listener);
  return () => {
    dragPositionListeners.delete(listener);
  };
}

function sameHoverTarget(a: InternalDragHoverTarget, b: InternalDragHoverTarget): boolean {
  if (a === b) return true;
  if (a === null || b === null || a.kind !== b.kind) return false;

  switch (a.kind) {
    case "tag-item":
      return b.kind === "tag-item" && a.itemId === b.itemId;
    case "item-cabinet":
      return b.kind === "item-cabinet" && a.cabinetId === b.cabinetId;
    case "item-favorites":
    case "item-clear-current-filter":
    case "item-remove-from-app":
      return true;
    case "reorder-tag":
      return (
        b.kind === "reorder-tag" &&
        a.itemId === b.itemId &&
        a.targetIdx === b.targetIdx &&
        a.after === b.after
      );
    case "reorder-remove":
      return b.kind === "reorder-remove" && a.itemId === b.itemId;
    case "sidebar-tag":
      return b.kind === "sidebar-tag" && a.tagId === b.tagId && a.after === b.after;
    case "sidebar-cabinet":
      return b.kind === "sidebar-cabinet" && a.cabinetId === b.cabinetId && a.after === b.after && !!a.into === !!b.into;
    case "tag-parent":
      return b.kind === "tag-parent" && a.tagId === b.tagId && a.move === b.move && a.blocked === b.blocked;
    case "tag-root":
      return b.kind === "tag-root" && a.blocked === b.blocked;
  }
}

export const useInternalDragStore = create<InternalDragState>((set, get) => ({
  drag: null,
  hoverTarget: null,
  suppressClickUntil: 0,
  startDrag: (payload, x, y) => {
    dragPointerX = x;
    dragPointerY = y;
    set({ drag: { ...payload, x, y }, hoverTarget: null });
    for (const listener of dragPositionListeners) listener(x, y);
  },
  updateDrag: (x, y) => {
    dragPointerX = x;
    dragPointerY = y;
    const current = get().drag;
    if (current) {
      current.x = x;
      current.y = y;
    }
    for (const listener of dragPositionListeners) listener(x, y);
  },
  setHoverTarget: (target) =>
    set((state) => (sameHoverTarget(state.hoverTarget, target) ? state : { hoverTarget: target })),
  finishDrag: () => set({ drag: null, hoverTarget: null }),
  suppressClicks: () => set({ suppressClickUntil: Date.now() + 250 }),
}));

export function shouldSuppressInternalDragClick(): boolean {
  return useInternalDragStore.getState().suppressClickUntil > Date.now();
}
