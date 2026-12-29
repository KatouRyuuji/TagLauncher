import { memo, useState, useRef, useEffect } from "react";
import { itemDisplayName, itemNameTitle } from "../lib/itemDisplay";
import { FolderOpen, Play, TriangleAlert } from "lucide-react";
import { ContextMenu } from "./ContextMenu";
import { DraggableTagList } from "./DraggableTagList";
import { FavoriteStar } from "./FavoriteStar";
import { ItemDragHandle } from "./ItemDragHandle";
import { ItemTagsEditor } from "./ItemTagsEditor";
import { ItemVisualIcon } from "./ItemVisualIcon";
import { useItemDragStart } from "./useItemDragStart";
import { cardOpenLabel } from "../lib/itemActionCopy";
import { getFileSuffix, getTypeLabel, getTypeDetail, formatRelativeTime } from "../lib/itemUtils";
import { useInternalDragStore } from "../stores/internalDragStore";
import { useAppStore } from "../stores/appStore";
import { useModItemSlots } from "../hooks/useModItemSlots";
import { SearchHighlightText } from "./SearchHighlightText";
import { ItemNoteIcon, ItemNoteSnippet } from "./ItemNoteIcon";
import type { AddNewTagResult, Cabinet, ItemWithTags, Tag } from "../types";
import type { ItemSlotDescriptor } from "../lib/modItemSlotRegistry";
import type { ListDensity } from "../lib/itemQuery";

/**
 * 右键命中多选集时注入的选中集信息：右键菜单的删除/收藏/复制路径据此
 * 作用于整个选中集而非仅右击项。由 ItemGrid/ItemListView 统一构造。
 */
export interface ContextSelectionInfo {
  ids: number[];
  paths: string[];
  /** 多选收藏目标态：有未收藏项则为 true（与 Ctrl+D 同口径） */
  favoriteTarget: boolean;
  /** 分页视图下按完整选中 ID 异步补全并切换收藏（避免未取齐时误判为全部取消收藏） */
  onToggleFavorite?: () => void;
  /** 分页视图下按完整选中 ID 异步补全并复制路径（避免大批量未取齐时漏复制） */
  onCopyPaths?: () => void;
}

/** 列表/网格容器层统一读取并下发的工作台 UI 快照，免除每张虚拟化卡片重复挂载 6 个外部 store 订阅 */
export interface ItemHostUiState {
  searchQuery: string;
  iconSizeScale: number;
  cardSizeScale: number;
  listDensity: ListDensity;
  showRecent: boolean;
  showNotes: boolean;
  modSlots: ReturnType<typeof useModItemSlots>;
}

export interface ItemCardProps {
  item: ItemWithTags;
  tags: Tag[];
  cabinets: Cabinet[];
  currentCabinetId: number | null;
  onLaunch: () => void;
  onRemoveTagFromItem: (itemId: number, tagId: number) => Promise<void>;
  onAddNewTagToItem: (itemId: number, tagName: string, baseTagIds?: number[]) => Promise<AddNewTagResult>;
  onRecycleNewTags?: (tagIds: number[]) => Promise<void>;
  onSetTags: (itemId: number, tagIds: number[]) => Promise<void>;
  onToggleFavorite: () => void;
  onAddItemToCabinet: (cabinetId: number, itemId: number) => Promise<void>;
  onRemoveItemFromCabinet: (cabinetId: number, itemId: number) => Promise<void>;
  onClearCurrentFilter: (itemId: number) => Promise<void>;
  /** 批量清除当前筛选归类（整组拖拽落点用，单次 IPC/事务） */
  onClearCurrentFilters?: (itemIds: number[]) => Promise<void>;
  onRequestRemoveFromApp: (itemId: number, options?: { forceDialog?: boolean; preferDeleteFiles?: boolean }) => Promise<void>;
  onUpdateThumbnail: (itemId: number, iconPath: string | null) => Promise<void>;
  selected: boolean;
  /** 活动项（roving focus）：仅活动项在 Tab 序中（tabIndex=0），其余卡片 -1 */
  active?: boolean;
  /** 右击项属于当前多选集时非 null；ContextMenu 据此把部分动作扩展到整个选中集 */
  contextSelection?: ContextSelectionInfo | null;
  /** 惰性读取多选集右键上下文（仅在用户真正弹出右键菜单时求值，避免多选变化时击穿已选卡片 memo） */
  getContextSelection?: (itemId: number) => ContextSelectionInfo | null;
  /** 大图标模式：封面为主，名称在下，不显示路径 */
  variant?: "card" | "icon";
  /** 拖拽起手 payload：拖动已选中项时 = 整个选中集（Explorer 语义），缺省 [item.id] */
  dragItemIds?: number[];
  /** 惰性读取整组拖拽 ID（仅在 pointerdown 起手时求值） */
  getDragItemIds?: (itemId: number) => number[];
  onAddItemsToCabinet?: (cabinetId: number, itemIds: number[]) => Promise<void>;
  onSetFavorites?: (ids: number[], favorite: boolean) => Promise<void>;
  onRequestBatchRemoveFromApp?: () => Promise<void>;
}

/** 将 Mod 插槽的 HTMLElement 挂载到 ref 指向的容器（卡片/行共用） */
export function useSlotContainer(slots: ItemSlotDescriptor[], item: ItemWithTags) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!ref.current || slots.length === 0) return;
    ref.current.innerHTML = "";
    for (const slot of slots) {
      try {
        const el = slot.render(item);
        el.setAttribute("data-mod-slot", slot.modId);
        ref.current.appendChild(el);
      } catch (err) {
        console.warn(`[ItemCard] Slot render error from mod "${slot.modId}":`, err);
      }
    }
  }, [slots, item]);
  return ref;
}

function ItemOpenButton({
  item,
  onLaunch,
  compact = false,
  inline = false,
}: {
  item: ItemWithTags;
  onLaunch: () => void;
  compact?: boolean;
  inline?: boolean;
}) {
  const label = cardOpenLabel(item.type);
  const Icon = item.type === "folder" ? FolderOpen : Play;
  return (
    <button
      type="button"
      // 卡片/行是单一 Tab 停点（roving focus）：启动按钮退出 Tab 序，键盘用 Enter 启动
      tabIndex={-1}
      onClick={(event) => {
        event.stopPropagation();
        onLaunch();
      }}
      onDoubleClick={(event) => {
        event.stopPropagation();
      }}
      title={label}
      aria-label={`${label} ${item.name}`}
      className={`inline-flex h-7 w-7 items-center justify-center rounded-[var(--radius-md)] text-[var(--accent-primary)] hover:bg-[var(--accent-primary)] hover:text-[var(--text-invert)] ${
        inline
          ? "bg-transparent"
          : `opacity-0 focus-visible:opacity-100 group-hover:opacity-100 group-focus-within:opacity-100 ${
              compact
                ? "bg-[color-mix(in_srgb,var(--bg-card)_88%,transparent)]"
                : "bg-[var(--accent-primary-bg)]"
            }`
      }`}
    >
      <Icon className="h-3 w-3" fill={item.type === "folder" ? "none" : "currentColor"} aria-hidden="true" />
    </button>
  );
}

function ItemCardBody({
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
  variant = "card",
  dragItemIds,
  getDragItemIds,
  onAddItemsToCabinet,
  onSetFavorites,
  onRequestBatchRemoveFromApp,
  ui,
}: ItemCardProps & { ui: ItemHostUiState }) {
  const iconLayout = variant === "icon";
  const [menuPos, setMenuPos] = useState<{ x: number; y: number } | null>(null);
  const [showTagEditor, setShowTagEditor] = useState(false);
  const tagDragOver = useInternalDragStore((state) =>
    state.drag?.kind === "tag" &&
    state.hoverTarget?.kind === "tag-item" &&
    state.hoverTarget.itemId === item.id,
  );
  const currentCabinetName =
    currentCabinetId === null ? null : cabinets.find((cabinet) => cabinet.id === currentCabinetId)?.name ?? null;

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
  const handleCardBodyPointerDown = (event: React.PointerEvent<HTMLElement>) => {
    const target = event.target;
    if (!(target instanceof Element)) return;
    if (target.closest("button,a,input,select,textarea,kbd,[role='button'],[data-tag-drag],[data-item-drag],[data-note-action]")) return;
    handleItemHandlePointerDown(event);
  };
  const fileSuffix = getFileSuffix(item);
  const { searchQuery, iconSizeScale, cardSizeScale, showRecent, showNotes, modSlots } = ui;
  const openNoteEditor = () => useAppStore.getState().setNoteEditorItemId(item.id);
  const showMetaLine = cardSizeScale >= 1.45 || showRecent;
  const lastUsedText = showMetaLine ? formatRelativeTime(item.last_used_at) : "";
  const metaLine = !showMetaLine
    ? ""
    : lastUsedText !== ""
      ? `上次使用 ${lastUsedText}`
      : item.is_missing
        ? "失效 · 可找回"
        : "";

  const headerSlotRef = useSlotContainer(modSlots.header, item);
  const actionsSlotRef = useSlotContainer(modSlots.actions, item);
  const footerSlotRef = useSlotContainer(modSlots.footer, item);

  const resolvedContextSelection = menuPos
    ? (contextSelection !== undefined ? contextSelection : getContextSelection?.(item.id) ?? null)
    : null;

  return (
    <>
      <article
        data-drop-tag-item-id={item.id}
        data-selectable-item-id={item.id}
        data-selected={selected ? "true" : "false"}
        role="listitem"
        aria-label={`${itemDisplayName(item)}${selected ? "，已选择" : ""}`}
        className={`@container card-hover-lift item-card-render-scope item-focus-ring group relative flex w-full cursor-pointer flex-col rounded-[var(--radius-lg)] border ${
          iconLayout ? "items-center p-2.5" : "p-4 @max-[220px]:p-3"
        } ${
          tagDragOver
            ? "border-[var(--accent-primary)] bg-[var(--accent-primary-bg-light)]"
            : selected
            ? "border-[var(--accent-primary)] bg-[color-mix(in_srgb,var(--accent-primary)_12%,var(--bg-surface))]"
            : "border-transparent bg-transparent hover:bg-[var(--bg-hover)]"
        }`}
        title={item.is_missing ? `最近已知位置：${item.path}` : item.path}
        onPointerDown={handleCardBodyPointerDown}
        onDoubleClick={onLaunch}
        onContextMenu={(event) => {
          event.preventDefault();
          setMenuPos({ x: event.clientX, y: event.clientY });
        }}
        tabIndex={active ? 0 : -1}
      >
        {iconLayout ? (
          <>
            <div className="relative w-full">
              <div className="aspect-square w-full overflow-hidden rounded-[var(--radius-lg)] bg-[var(--surface-recessed)] text-[length:calc(42px*var(--ui-font-scale,1))]">
                <ItemVisualIcon
                  item={item}
                  emojiClass="leading-none"
                  imageClass="h-full w-full object-cover"
                />
              </div>
              {item.is_missing && (
                <span
                  className="absolute left-1.5 top-1.5 inline-flex items-center gap-1 rounded-[var(--radius-sm)] border border-[color-mix(in_srgb,var(--color-warning)_65%,transparent)] bg-[var(--status-warning-bg)] px-1.5 py-0.5 text-[length:calc(12px*var(--ui-font-scale,1))] font-semibold text-[var(--color-warning-ink)]"
                  title="文件已丢失或移动到其他磁盘；应用内归类已保留，文件恢复后会自动重新关联"
                >
                  <TriangleAlert className="h-2.5 w-2.5" aria-hidden="true" />
                  失效
                </span>
              )}
              <div className="absolute right-1.5 top-1.5 flex items-center gap-0.5">
                <FavoriteStar active={item.is_favorite} onClick={onToggleFavorite} />
              </div>
              {item.note && (
                <div className="absolute bottom-1.5 left-1.5">
                  <ItemNoteIcon note={item.note} compact onClick={openNoteEditor} />
                </div>
              )}
              <div className="absolute bottom-1.5 right-1.5 flex items-center gap-1 opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100">
                <ItemOpenButton item={item} onLaunch={onLaunch} compact />
                <ItemDragHandle
                  onPointerDown={handleItemHandlePointerDown}
                  className="h-7 w-7 opacity-0 transition-opacity group-hover:opacity-100 focus-visible:opacity-100"
                />
              </div>
            </div>
            <h3
              className="mt-2 line-clamp-2 min-h-[calc(2*1.25*13px*var(--ui-font-scale,1))] w-full text-center text-[length:calc(13px*var(--ui-font-scale,1))] font-medium leading-[1.25] text-[var(--text-primary)]"
              title={itemNameTitle(item)}
            >
              <SearchHighlightText text={itemDisplayName(item)} query={searchQuery} />
            </h3>
            {showNotes && item.note && (
              <ItemNoteSnippet
                note={item.note}
                query={searchQuery}
                lines={2}
                className="mt-1.5"
              />
            )}
            {iconSizeScale >= 1.5 && (
              <div className="mt-1.5 w-full" onClick={(event) => event.stopPropagation()}>
                <DraggableTagList item={item} searchQuery={searchQuery} onReorder={onSetTags} onRemoveTag={onRemoveTagFromItem} maxVisible={cardSizeScale < 0.9 ? 1 : undefined} onAdd={() => setShowTagEditor(true)} />
              </div>
            )}
          </>
        ) : (
          <>
            <div className="flex min-w-0 items-start gap-3 @max-[220px]:gap-2">
              <div className="flex h-[var(--card-thumb-size)] w-[var(--card-thumb-size)] shrink-0 items-center justify-center overflow-hidden rounded-[var(--radius-md)] bg-[var(--surface-recessed)] text-[length:calc(26px*var(--ui-font-scale,1))]">
                <ItemVisualIcon
                  item={item}
                  emojiClass="leading-none"
                  imageClass="h-full w-full object-cover"
                />
              </div>

              <div className="min-w-0 flex-1">
                <div className="flex min-w-0 items-center gap-1.5">
                  <h3 className="min-w-0 truncate text-[length:calc(15px*var(--ui-font-scale,1))] font-semibold leading-5 text-[var(--text-primary)]" title={itemNameTitle(item)}>
                    <SearchHighlightText text={itemDisplayName(item)} query={searchQuery} />
                  </h3>
                  <ItemNoteIcon note={item.note} onClick={openNoteEditor} />
                  {item.is_missing && (
                    <span
                      className="inline-flex shrink-0 items-center gap-1 rounded-[var(--radius-sm)] border border-[color-mix(in_srgb,var(--color-warning)_65%,transparent)] bg-[var(--status-warning-bg)] px-1.5 py-0.5 text-[length:calc(13px*var(--ui-font-scale,1))] font-semibold leading-none text-[var(--color-warning-ink)]"
                      title="文件已丢失或移动到其他磁盘；应用内归类已保留，文件恢复后会自动重新关联"
                    >
                      <TriangleAlert className="h-2.5 w-2.5" aria-hidden="true" />
                      失效
                    </span>
                  )}
                </div>
                {showMetaLine && metaLine !== "" && (
                  <p className={`mt-0.5 truncate text-[length:calc(12px*var(--ui-font-scale,1))] leading-4 ${item.is_missing && lastUsedText === "" ? "text-[var(--color-warning-ink)]" : "text-[var(--text-faint)]"}`}>
                    {metaLine}
                  </p>
                )}
                <div className="mt-1 flex min-w-0 items-center gap-1.5 text-[length:calc(13px*var(--ui-font-scale,1))] leading-4 text-[var(--text-faint)]">
                  <span className="instrument-label truncate" title={getTypeDetail(item.type)}>
                    {getTypeLabel(item.type)}
                  </span>
                  {fileSuffix !== "无后缀" && (
                    <>
                      <span aria-hidden="true">·</span>
                      <span className="data-readout truncate" title={fileSuffix}>
                        {fileSuffix}
                      </span>
                    </>
                  )}
                </div>
              </div>

              <div className="-mr-1.5 -mt-1 flex shrink-0 items-center gap-0.5">
                {modSlots.header.length > 0 && <div ref={headerSlotRef} className="flex items-center gap-1" />}
                <div className="hidden items-center gap-0.5 group-hover:flex group-focus-within:flex">
                  {modSlots.actions.length > 0 && <div ref={actionsSlotRef} className="flex items-center gap-1" />}
                  <ItemOpenButton item={item} onLaunch={onLaunch} inline />
                  <ItemDragHandle
                    onPointerDown={handleItemHandlePointerDown}
                    className="h-7 w-7 opacity-100 @max-[220px]:hidden"
                  />
                </div>
                <span className={item.is_favorite ? "inline-flex" : "hidden group-hover:inline-flex group-focus-within:inline-flex"}>
                  <FavoriteStar active={item.is_favorite} onClick={onToggleFavorite} />
                </span>
              </div>
            </div>

            {showNotes && item.note && (
              <ItemNoteSnippet
                note={item.note}
                query={searchQuery}
                lines={2}
                className="mt-2"
              />
            )}

            <div className="mt-2 min-h-6">
              <DraggableTagList item={item} searchQuery={searchQuery} onReorder={onSetTags} onRemoveTag={onRemoveTagFromItem} maxVisible={cardSizeScale < 0.9 ? 1 : undefined} onAdd={() => setShowTagEditor(true)} />
            </div>

            {modSlots.footer.length > 0 && (
              <div ref={footerSlotRef} className="mt-2 border-t border-[var(--line-hairline)] pt-2" />
            )}
          </>
        )}
      </article>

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

/** 供虚拟化网格直接使用的无多余 store 订阅版本 */
export const ItemCardResolved = memo(ItemCardBody);

function ItemCardStandalone(props: ItemCardProps) {
  const searchQuery = useAppStore((state) => state.searchQuery);
  const iconSizeScale = useAppStore((state) => state.iconSizeScale);
  const cardSizeScale = useAppStore((state) => state.cardSizeScale);
  const listDensity = useAppStore((state) => state.listDensity);
  const showRecent = useAppStore((state) => state.showRecent);
  const showNotes = useAppStore((state) => state.showNotes);
  const modSlots = useModItemSlots();
  return (
    <ItemCardBody
      {...props}
      ui={{ searchQuery, iconSizeScale, cardSizeScale, listDensity, showRecent, showNotes, modSlots }}
    />
  );
}

export const ItemCard = memo(ItemCardStandalone);
