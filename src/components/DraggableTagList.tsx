import type { CSSProperties } from "react";
import { Plus, X } from "lucide-react";
import type { ItemWithTags } from "../types";
import { useInternalDragStore } from "../stores/internalDragStore";
import { useAppStore } from "../stores/appStore";
import { SearchHighlightText } from "./SearchHighlightText";
import {
  beginInternalPointerDrag,
  findClosestNumberDataAttribute,
} from "../lib/internalPointerDrag";

interface DraggableTagListProps {
  item: ItemWithTags;
  onReorder: (itemId: number, newTagIds: number[]) => Promise<void>;
  onRemoveTag: (itemId: number, tagId: number) => Promise<void>;
  compact?: boolean;
  /** 放不下时只露前几枚，其余收成 +N，不把胶囊切成半个。 */
  maxVisible?: number;
  /** 传入时在列表末尾显示「+」，点击打开该对象的管理标签。 */
  onAdd?: () => void;
  /** 由宿主卡片/行下发搜索词，省去每个标签列表单独订阅一次 appStore */
  searchQuery?: string;
}

/**
 * 将单对象标签重排的三种拖拽状态（dragIdx / highlightIdx / removeZoneActive）压缩为一个原始整数：
 * 99.99% 未处于本卡片重排态时恒返回 -1（原始值 Object.is 零分配相等），将每张卡的 3 个 store 订阅收口为 1 个。
 */
function encodeTagReorderState(
  dragIdx: number,
  highlightIdx: number | null,
  removeZoneActive: boolean,
): number {
  const d = (dragIdx + 1) & 0x3ff;
  const h = ((highlightIdx ?? -1) + 1) & 0x3ff;
  const r = removeZoneActive ? 1 : 0;
  return d | (h << 10) | (r << 20);
}

export function DraggableTagList({
  item,
  onReorder,
  onRemoveTag,
  compact,
  maxVisible,
  onAdd,
  searchQuery: searchQueryProp,
}: DraggableTagListProps) {
  const packedDrag = useInternalDragStore((state) => {
    const drag = state.drag;
    if (!drag || drag.kind !== "reorder-tag" || drag.itemId !== item.id) return -1;
    const dragIdx = drag.sourceIdx;
    const hover = state.hoverTarget;
    if (hover?.kind === "reorder-remove" && hover.itemId === item.id) {
      return encodeTagReorderState(dragIdx, null, true);
    }
    if (hover?.kind === "reorder-tag" && hover.itemId === item.id) {
      const overSlot = hover.after ? hover.targetIdx + 1 : hover.targetIdx;
      const highlightIdx =
        overSlot !== dragIdx && overSlot !== dragIdx + 1 ? hover.targetIdx : null;
      return encodeTagReorderState(dragIdx, highlightIdx, false);
    }
    return encodeTagReorderState(dragIdx, null, false);
  });

  // 独立单测直接渲染 DraggableTagList 时仍从 store 读；由卡片/行下发时走常量选择器免重复触发
  const fallbackSearchQuery = useAppStore((state) =>
    searchQueryProp !== undefined ? "" : state.searchQuery,
  );
  const searchQuery = searchQueryProp ?? fallbackSearchQuery;

  const dragIdx = packedDrag === -1 ? null : (packedDrag & 0x3ff) - 1;
  const rawHighlight = packedDrag === -1 ? 0 : (packedDrag >> 10) & 0x3ff;
  const highlightIdx = rawHighlight === 0 ? null : rawHighlight - 1;
  const removeZoneActive = packedDrag !== -1 && ((packedDrag >> 20) & 1) === 1;

  const handleTagPointerDown = (
    event: React.PointerEvent<HTMLElement>,
    idx: number,
  ) => {
    const tag = item.tags[idx];
    if (!tag) return;

    beginInternalPointerDrag({
      event,
      payload: {
        kind: "reorder-tag",
        itemId: item.id,
        sourceIdx: idx,
        tagId: tag.id,
        label: tag.name,
        color: tag.color,
        tagIds: item.tags.map((itemTag) => itemTag.id),
      },
      findHoverTarget: (pointerEvent) => {
        const removeItemId = findClosestNumberDataAttribute(
          pointerEvent.clientX,
          pointerEvent.clientY,
          "[data-reorder-remove-item-id]",
          "reorderRemoveItemId",
        );
        if (removeItemId === item.id) {
          return { kind: "reorder-remove", itemId: item.id };
        }

        const element = document.elementFromPoint(pointerEvent.clientX, pointerEvent.clientY);
        const pill = element instanceof HTMLElement
          ? element.closest<HTMLElement>("[data-reorder-tag-idx]")
          : null;
        if (pill) {
          const targetItemId = Number(pill.dataset.reorderTagItemId);
          const targetIdx = Number(pill.dataset.reorderTagIdx);
          if (targetItemId === item.id && Number.isInteger(targetIdx)) {
            const rect = pill.getBoundingClientRect();
            const after = pointerEvent.clientX > rect.left + rect.width / 2;
            return { kind: "reorder-tag", itemId: item.id, targetIdx, after };
          }
        }

        return null;
      },
      onDrop: async (target) => {
        if (target?.kind === "reorder-remove" && target.itemId === item.id) {
          await onRemoveTag(item.id, tag.id);
          return;
        }

        if (target?.kind !== "reorder-tag" || target.itemId !== item.id) {
          return;
        }

        const slot = target.after ? target.targetIdx + 1 : target.targetIdx;
        if (slot === idx || slot === idx + 1) {
          return;
        }

        const tagIds = item.tags.map((itemTag) => itemTag.id);
        const [moved] = tagIds.splice(idx, 1);
        const insertAt = slot > idx ? slot - 1 : slot;
        tagIds.splice(insertAt, 0, moved);
        await onReorder(item.id, tagIds);
      },
    });
  };

  if (item.tags.length === 0 && !onAdd) return null;

  const visibleTags = maxVisible != null && maxVisible > 0 ? item.tags.slice(0, maxVisible) : item.tags;
  const hiddenCount = item.tags.length - visibleTags.length;

  return (
    <div
      data-tag-drag="true"
      className={`item-tag-list flex min-w-0 flex-wrap ${compact ? "gap-1" : "gap-1.5"}`}
    >
      {visibleTags.map((tag, idx) => (
        <span
          key={tag.id}
          data-tag-drag="true"
          data-tag-badge=""
          data-reorder-tag-item-id={item.id}
          data-reorder-tag-idx={idx}
          onPointerDown={(event) => handleTagPointerDown(event, idx)}
          onDoubleClick={(event) => event.stopPropagation()}
          className={`item-tag cursor-grab active:cursor-grabbing group/tag ${
            dragIdx === idx ? "opacity-40" : ""
          } ${highlightIdx === idx ? "ring-1 ring-[var(--accent-primary)]" : ""}`}
          style={{ "--tag-color": tag.color } as CSSProperties}
          title={`标签：${tag.name}。拖动可调整顺序`}
        >
          <span className="min-w-0 truncate"><SearchHighlightText text={tag.name} query={searchQuery} /></span>
          <button
            type="button"
            tabIndex={-1}
            aria-label={`移除标签「${tag.name}」`}
            onPointerDown={(event) => event.stopPropagation()}
            onClick={(e) => {
              e.stopPropagation();
              void onRemoveTag(item.id, tag.id).catch(() => {});
            }}
            className="tag-remove"
          >
            <X size={12} strokeWidth={1.8} aria-hidden="true" />
          </button>
        </span>
      ))}
      {hiddenCount > 0 && (
        <span className="item-tag item-tag-overflow shrink-0" title={item.tags.slice(visibleTags.length).map((tag) => tag.name).join("、")}>
          +{hiddenCount}
        </span>
      )}
      {onAdd && dragIdx === null && (
        <button
          type="button"
          tabIndex={-1}
          aria-label="添加标签"
          title="管理标签（Ctrl+T）"
          onPointerDown={(event) => event.stopPropagation()}
          onDoubleClick={(event) => event.stopPropagation()}
          onClick={(event) => {
            event.stopPropagation();
            onAdd();
          }}
          className="item-tag-add shrink-0"
        >
          <Plus size={12} strokeWidth={1.8} aria-hidden="true" />
        </button>
      )}
      {dragIdx !== null && (
        <span
          data-reorder-remove-item-id={item.id}
          onDoubleClick={(event) => event.stopPropagation()}
          className={`inline-flex items-center rounded-[var(--radius-full)] border border-dashed px-2.5 py-1 text-[length:calc(13px*var(--ui-font-scale,1))] font-medium transition-colors ${
            removeZoneActive
              ? "border-[var(--color-danger)] bg-[var(--color-danger-bg)] text-[var(--color-danger-ink)]"
              : "border-[var(--border-medium)] text-[var(--text-faint)]"
          }`}
        >
          拖拽到此移除
        </span>
      )}
    </div>
  );
}
