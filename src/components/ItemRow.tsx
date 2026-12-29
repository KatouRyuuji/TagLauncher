import { memo, useState } from "react";
import { itemDisplayName, itemNameTitle } from "../lib/itemDisplay";
import { TriangleAlert } from "lucide-react";
import { ContextMenu } from "./ContextMenu";
import { DraggableTagList } from "./DraggableTagList";
import { FavoriteStar } from "./FavoriteStar";
import { ItemDragHandle } from "./ItemDragHandle";
import { ItemTagsEditor } from "./ItemTagsEditor";
import { ItemVisualIcon } from "./ItemVisualIcon";
import { useItemDragStart } from "./useItemDragStart";
import { getFileSuffix, getTypeLabel, getTypeDetail, truncatePathMiddle, formatRelativeTime } from "../lib/itemUtils";
import { useInternalDragStore } from "../stores/internalDragStore";
import { useAppStore } from "../stores/appStore";
import { useModItemSlots } from "../hooks/useModItemSlots";
import { useSlotContainer, type ItemCardProps, type ItemHostUiState } from "./ItemCard";
import { SearchHighlightText } from "./SearchHighlightText";
import { ItemNoteIcon, ItemNoteSnippet } from "./ItemNoteIcon";

/** 表头、数据行与骨架共同消费同一列模板，避免列宽漂移。
 *  名称列下限 160px、标签列下限 180px：长路径用中段折叠，不把标签列挤成只剩「+」。 */
export const ITEM_LIST_GRID_TEMPLATE = "28px minmax(160px,1.1fr) minmax(180px,0.9fr) 100px";
/** 普通行的稳定基准高度；Mod footer 与多行标签仍由虚拟化器动态测量。 */
export const ITEM_LIST_BASE_ROW_HEIGHT = 64;
/** 紧凑档行高：一屏行数约 +21%（11 行 → 13+ 行），信息结构不变只收留白 */
export const ITEM_LIST_COMPACT_ROW_HEIGHT = 56;

function ItemRowBody({
  item,
  tags,
  cabinets,
  currentCabinetId,
  onLaunch,
  onRemoveTagFromItem,
  onAddNewTagToItem,
  onRecycleNewTags,
  onSetTags,
  onToggleFavorite,
  onAddItemToCabinet,
  onRemoveItemFromCabinet,
  onClearCurrentFilter,
  onClearCurrentFilters,
  onRequestRemoveFromApp,
  onUpdateThumbnail,
  selected,
  active = false,
  contextSelection,
  getContextSelection,
  dragItemIds,
  getDragItemIds,
  onAddItemsToCabinet,
  onSetFavorites,
  onRequestBatchRemoveFromApp,
  ui,
}: ItemCardProps & { ui: ItemHostUiState }) {
  const [menuPos, setMenuPos] = useState<{ x: number; y: number } | null>(null);
  const [showTagEditor, setShowTagEditor] = useState(false);

  const { searchQuery, listDensity, showRecent, showNotes, modSlots } = ui;
  const openNoteEditor = () => useAppStore.getState().setNoteEditorItemId(item.id);
  const headerSlotRef = useSlotContainer(modSlots.header, item);
  const actionsSlotRef = useSlotContainer(modSlots.actions, item);
  const footerSlotRef = useSlotContainer(modSlots.footer, item);
  const tagDragOver = useInternalDragStore((state) =>
    state.drag?.kind === "tag" &&
    state.hoverTarget?.kind === "tag-item" &&
    state.hoverTarget.itemId === item.id,
  );
  const currentCabinetName =
    currentCabinetId === null ? null : cabinets.find((cabinet) => cabinet.id === currentCabinetId)?.name ?? null;
  const compact = listDensity === "compact";
  const rowHeight = compact ? ITEM_LIST_COMPACT_ROW_HEIGHT : ITEM_LIST_BASE_ROW_HEIGHT;
  const lastUsedText = showRecent ? formatRelativeTime(item.last_used_at) : "";
  const fileSuffix = getFileSuffix(item);

  const handleItemHandlePointerDown = useItemDragStart({
    item,
    cabinets,
    currentCabinetId,
    dragItemIds,
    getDragItemIds,
    onToggleFavorite,
    onSetFavorites,
    onAddItemToCabinet,
    onAddItemsToCabinet,
    onClearCurrentFilter,
    onClearCurrentFilters,
    onRequestRemoveFromApp,
    onRequestBatchRemoveFromApp,
  });
  const handleRowBodyPointerDown = (event: React.PointerEvent<HTMLElement>) => {
    const target = event.target;
    if (!(target instanceof Element)) return;
    if (target.closest("button,a,input,select,textarea,kbd,[role='button'],[data-tag-drag],[data-item-drag],[data-note-action]")) return;
    handleItemHandlePointerDown(event);
  };

  const resolvedContextSelection = menuPos
    ? (contextSelection !== undefined ? contextSelection : getContextSelection?.(item.id) ?? null)
    : null;

  return (
    <>
      <div
        data-drop-tag-item-id={item.id}
        data-selectable-item-id={item.id}
        data-selected={selected ? "true" : "false"}
        role="listitem"
        style={{ minHeight: rowHeight, gridTemplateColumns: ITEM_LIST_GRID_TEMPLATE }}
        className={`item-row-render-scope item-focus-ring group grid items-center gap-3 border-b border-transparent px-4 ${compact ? "py-1.5" : "py-2"} ${
          tagDragOver
            ? "bg-[var(--accent-primary-bg-light)]"
            : selected
            ? "bg-[var(--accent-primary-bg)]"
            : "hover:bg-[var(--bg-hover)]"
        }`}
        onPointerDown={handleRowBodyPointerDown}
        onDoubleClick={onLaunch}
        onContextMenu={(event) => {
          event.preventDefault();
          setMenuPos({ x: event.clientX, y: event.clientY });
        }}
        tabIndex={active ? 0 : -1}
      >
        <div className="flex items-center gap-1">
          <ItemDragHandle
            onPointerDown={handleItemHandlePointerDown}
            className="h-7 w-7 opacity-0 transition-opacity group-hover:opacity-100 focus-visible:opacity-100"
          />
          {modSlots.header.length > 0 && <div ref={headerSlotRef} className="flex min-w-0 items-center" />}
        </div>

        <div className="flex min-w-0 items-center gap-2.5">
          <div className={`flex shrink-0 items-center justify-center overflow-hidden rounded-[var(--radius-md)] bg-[var(--surface-recessed)] ${compact ? "h-8 w-8 text-base" : "h-9 w-9 text-xl"}`}>
            <ItemVisualIcon
              item={item}
              emojiClass="leading-none"
              imageClass="h-full w-full object-cover"
            />
          </div>
          <div className="min-w-0">
            <h3 className="flex items-center gap-1.5 truncate text-[length:calc(14px*var(--ui-font-scale,1))] font-semibold leading-5 text-[var(--text-primary)]" title={itemNameTitle(item)}>
              <span className="truncate">
                <SearchHighlightText text={itemDisplayName(item)} query={searchQuery} />
              </span>
              <ItemNoteIcon note={item.note} onClick={openNoteEditor} />
              {item.is_missing && (
                <span
                  className="inline-flex shrink-0 items-center gap-1 rounded-[var(--radius-sm)] border border-[color-mix(in_srgb,var(--color-warning)_65%,transparent)] bg-[var(--status-warning-bg)] px-1 py-0.5 text-[length:calc(13px*var(--ui-font-scale,1))] font-semibold leading-none text-[var(--color-warning-ink)]"
                  title="文件已丢失或移动到其他磁盘；应用内归类已保留，文件恢复后会自动重新关联"
                >
                  <TriangleAlert className="h-2.5 w-2.5" aria-hidden="true" />
                  失效
                </span>
              )}
            </h3>
            <p
              className={`mt-0.5 min-w-0 truncate text-[length:calc(13px*var(--ui-font-scale,1))] leading-4 ${item.is_missing ? "text-[var(--text-faint)] line-through" : "text-[var(--text-muted)]"}`}
              title={item.is_missing ? `最近已知位置：${item.path}` : item.path}
            >
              {truncatePathMiddle(item.path, 56)}
            </p>
            {(lastUsedText !== "" || item.is_missing) && (
              <p className={`mt-0.5 truncate text-[length:calc(12px*var(--ui-font-scale,1))] leading-4 ${item.is_missing && lastUsedText === "" ? "text-[var(--color-warning-ink)]" : "text-[var(--text-faint)]"}`}>
                {lastUsedText !== "" ? `上次使用 ${lastUsedText}` : "失效 · 可找回"}
              </p>
            )}
            {showNotes && item.note && (
              <ItemNoteSnippet
                note={item.note}
                query={searchQuery}
                lines={1}
                className="mt-1"
              />
            )}
          </div>
        </div>

        <div className="min-w-0 ">
          <DraggableTagList item={item} searchQuery={searchQuery} onReorder={onSetTags} onRemoveTag={onRemoveTagFromItem} compact onAdd={() => setShowTagEditor(true)} />
        </div>

        <div className="text-right">
          {modSlots.actions.length > 0 && <div ref={actionsSlotRef} className="mb-0.5 flex justify-end" />}
          <div className="flex items-center gap-2">
            <p className="min-w-0 flex-1 truncate text-right text-[length:calc(13px*var(--ui-font-scale,1))] font-semibold text-[var(--text-secondary)]" title={getTypeDetail(item.type)}>
              {getTypeLabel(item.type)}
            </p>
            <span className="inline-flex h-7 w-7 shrink-0 items-center justify-center [&_button]:bg-transparent">
              <FavoriteStar active={item.is_favorite} onClick={onToggleFavorite} />
            </span>
          </div>
          {fileSuffix !== "无后缀" && (
            <p className="data-readout mt-0.5 truncate text-[length:calc(13px*var(--ui-font-scale,1))] text-[var(--text-faint)]" title={fileSuffix}>
              {fileSuffix}
            </p>
          )}
        </div>
      </div>

      {modSlots.footer.length > 0 && (
        <div ref={footerSlotRef} className="border-b border-[var(--line-hairline)] px-3 py-1.5" />
      )}

      {menuPos && (
        <ContextMenu
          item={item}
          cabinets={cabinets}
          currentCabinetId={currentCabinetId}
          currentCabinetName={currentCabinetName}
          contextSelection={resolvedContextSelection}
          position={menuPos}
          onClose={() => setMenuPos(null)}
          onLaunch={onLaunch}
          onRemove={() => void onRequestRemoveFromApp(item.id)}
          onRemoveFiles={() => void onRequestRemoveFromApp(item.id, { forceDialog: true, preferDeleteFiles: true })}
          onEditTags={() => setShowTagEditor(true)}
          onToggleFavorite={onToggleFavorite}
          onPreview={() => useAppStore.getState().setPreviewItemId(item.id)}
          onAddItemToCabinet={onAddItemToCabinet}
          onRemoveItemFromCabinet={onRemoveItemFromCabinet}
          onUpdateThumbnail={onUpdateThumbnail}
        />
      )}

      {showTagEditor && (
        <ItemTagsEditor
          item={item}
          tags={tags}
          onSave={async (tagIds) => {
            await onSetTags(item.id, tagIds);
            setShowTagEditor(false);
          }}
          onAddNewTag={async (name, baseTagIds) => onAddNewTagToItem(item.id, name, baseTagIds)}
          onRecycleNewTags={onRecycleNewTags}
          onClose={() => setShowTagEditor(false)}
        />
      )}
    </>
  );
}

/** 供虚拟化列表直接使用的无多余 store 订阅版本 */
export const ItemRowResolved = memo(ItemRowBody);

function ItemRowStandalone(props: ItemCardProps) {
  const searchQuery = useAppStore((state) => state.searchQuery);
  const iconSizeScale = useAppStore((state) => state.iconSizeScale);
  const cardSizeScale = useAppStore((state) => state.cardSizeScale);
  const listDensity = useAppStore((state) => state.listDensity);
  const showRecent = useAppStore((state) => state.showRecent);
  const showNotes = useAppStore((state) => state.showNotes);
  const modSlots = useModItemSlots();
  return (
    <ItemRowBody
      {...props}
      ui={{ searchQuery, iconSizeScale, cardSizeScale, listDensity, showRecent, showNotes, modSlots }}
    />
  );
}

export const ItemRow = memo(ItemRowStandalone);
