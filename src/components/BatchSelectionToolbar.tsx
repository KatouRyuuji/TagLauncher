import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useOverlayOpen } from "../lib/overlayGate";
import { createPortal } from "react-dom";
import {
  Check,
  CheckCheck,
  ChevronUp,
  Copy,
  FolderPlus,
  LoaderCircle,
  PencilLine,
  Star,
  Tag,
  Tags,
  Trash2,
  X,
  type LucideIcon,
} from "lucide-react";
import { useEscapeKey } from "../hooks/useEscapeKey";
import { useImeComposition } from "../hooks/useImeComposition";
import { stepMenuIndex } from "../lib/itemQuery";
import {
  batchAddTagTargetCopy,
  libraryRemoveNotDeleteHint,
  tagAlreadyOwnedTitle,
  tagFilterPlaceholder,
} from "../lib/itemActionCopy";
import { summarizeTagOwnership, type TaggableItem } from "../lib/tagOwnership";
import { useAppStore } from "../stores/appStore";
import { cabinetPathLabel } from "../lib/cabinetTree";

const TAG_MENU_FILTER_THRESHOLD = 8;

/** 主内容区底部的批量操作工具条。贴在状态栏上方，不盖住列表末行。右键菜单打开时不渲染。 */
export function BatchSelectionToolbar({
  suppressed = false,
  selectedCount,
  totalCount,
  tags,
  removableTags,
  selectedItems,
  cabinets,
  canRemoveFromCabinet,
  onAddTag,
  onRemoveTag,
  onAddToCabinet,
  onRemoveFromCabinet,
  onRemoveFromApp,
  favoriteLabel,
  onToggleFavorite,
  onRename,
  onCopyPaths,
  onSelectAll,
  onClearSelection,
}: {
  /** 预览 / 命令面板打开时不渲染，避免从覆盖层底下露出且保持键盘不可达。 */
  suppressed?: boolean;
  selectedCount: number;
  /** 当前结果集总数（用于"全选当前结果"兜底，覆盖虚拟化未渲染的条目）。 */
  totalCount: number;
  tags: Array<{ id: number; name: string; color: string }>;
  removableTags: Array<{ id: number; name: string; color: string }>;
  /** 当前选中对象（含各自 tags），由 useBatchSelection 导出后经 App 传入。 */
  selectedItems: TaggableItem[];
  cabinets: Array<{ id: number; name: string; color: string; folder_path?: string | null; parent_id?: number | null }>;
  canRemoveFromCabinet: boolean;
  onAddTag: (tagId: number) => Promise<void>;
  onRemoveTag: (tagId: number) => Promise<void>;
  onAddToCabinet: (cabinetId: number) => Promise<void>;
  onRemoveFromCabinet: () => Promise<void>;
  onRemoveFromApp: () => Promise<void>;
  /** 批量收藏按钮文案："收藏"（选中含未收藏项）或"取消收藏"（已全部收藏）。 */
  favoriteLabel: string;
  onToggleFavorite: () => void | Promise<void>;
  /** 选中 1 项打开单个重命名，2 项及以上打开批量重命名。 */
  onRename: () => void;
  onCopyPaths: () => void;
  onSelectAll: () => void;
  onClearSelection: () => void;
}) {
  const [openMenu, setOpenMenu] = useState<"add-tag" | "remove-tag" | "cabinet" | null>(null);
  const contextMenuOpen = useOverlayOpen();
  const batchAddTagOpen = useAppStore((state) => state.batchAddTagOpen);
  // 批量操作进行中：禁用全部操作入口防止重复提交（大批量写库有可感知耗时），
  // 并以 aria-busy + spinner 让用户知道操作正在执行而非无响应。
  const [busy, setBusy] = useState(false);
  const manualCabinets = useMemo(() => cabinets.filter((cabinet) => !cabinet.folder_path), [cabinets]);

  useEffect(() => {
    if (!batchAddTagOpen) return;
    if (selectedCount === 0 || suppressed || contextMenuOpen) {
      useAppStore.getState().setBatchAddTagOpen(false);
      return;
    }
    setOpenMenu("add-tag");
    useAppStore.getState().setBatchAddTagOpen(false);
  }, [batchAddTagOpen, selectedCount, suppressed, contextMenuOpen]);

  useEscapeKey(() => setOpenMenu(null), openMenu !== null);

  useEffect(() => {
    if ((selectedCount === 0 || suppressed || contextMenuOpen) && openMenu !== null) setOpenMenu(null);
  }, [selectedCount, suppressed, contextMenuOpen, openMenu]);

  useEffect(() => {
    if (!openMenu) return;

    const close = () => setOpenMenu(null);
    window.addEventListener("pointerdown", close);
    return () => window.removeEventListener("pointerdown", close);
  }, [openMenu]);

  useEffect(() => {
    if (!openMenu) return;

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.altKey || event.ctrlKey || event.metaKey) return;
      if (event.isComposing) return;
      const root = document.querySelector("[data-floating-menu]");
      if (!(root instanceof HTMLElement)) return;
      const active = event.target instanceof HTMLElement ? event.target : null;
      const inFilter = active instanceof HTMLInputElement;
      if (inFilter && (event.key === "Home" || event.key === "End" || event.key === "ArrowLeft" || event.key === "ArrowRight")) {
        return;
      }
      const items = Array.from(root.querySelectorAll<HTMLElement>("button:not([disabled])"));
      if (items.length === 0) return;
      const current = items.findIndex((el) => el === active || (active !== null && el.contains(active)));
      const next = stepMenuIndex(items.length, current, event.key);
      if (next == null) return;
      event.preventDefault();
      items[next]?.focus();
    };

    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [openMenu]);

  // 无选中或被覆盖层让位时走同一条卸载路径（不改 opacity，避免键盘仍能 Tab 到按钮）。
  if (selectedCount === 0 || suppressed || contextMenuOpen) return null;

  const runAction = (action: () => Promise<void>) => {
    if (busy) return;
    setOpenMenu(null);
    setBusy(true);
    // 失败提示已由批量动作链路（withErrorToast）统一弹出，吞掉 rejection 避免噪音
    void action()
      .catch(() => {})
      .finally(() => setBusy(false));
  };

  return (
    <div
      className="pointer-events-none z-30 flex shrink-0 justify-center bg-transparent px-4 pb-2.5 pt-1"
      onPointerDown={(event) => event.stopPropagation()}
    >
      <div
        data-testid="batch-toolbar"
        aria-busy={busy}
        className="pointer-events-auto flex max-w-full items-center gap-1.5 overflow-x-auto rounded-[var(--radius-xl)] border border-[var(--border-default)] bg-[var(--bg-elevated)] px-2.5 py-1.5 shadow-[var(--shadow-dropdown)] sm:max-w-[calc(100vw-var(--sidebar-width)-40px)]"
      >
        <div className="flex items-center gap-2 border-r border-[var(--border-subtle)] pr-3 text-sm font-semibold text-[var(--text-primary)]">
          <span className="data-readout flex h-7 min-w-7 items-center justify-center rounded-[var(--radius-sm)] bg-[var(--accent-primary)] px-2 text-xs text-[var(--text-invert)]">
            {busy ? (
              <LoaderCircle data-testid="batch-busy-spinner" aria-hidden="true" size={14} strokeWidth={2} className="animate-spin" />
            ) : (
              selectedCount
            )}
          </span>
          {busy ? "处理中…" : "已选中"}
        </div>

        {/* 安全出口贴左侧计数；危险动作统一收最右，物理隔开朗误点路径 */}
        <button type="button" onClick={onClearSelection} disabled={busy} className="action-button min-h-8 shrink-0 px-2.5 text-xs">
          <X aria-hidden="true" size={14} strokeWidth={1.8} />
          取消选择
        </button>

        <ToolbarMenuButton
          label="加入标签"
          icon={Tag}
          disabled={busy}
          open={openMenu === "add-tag"}
          onClick={() => setOpenMenu(openMenu === "add-tag" ? null : "add-tag")}
        >
          <TagOwnershipMenu
            tags={tags}
            selectedCount={selectedCount}
            selectedItems={selectedItems}
            showTargetHint
            emptyText="暂无标签"
            onPick={(tagId) => runAction(() => onAddTag(tagId))}
          />
        </ToolbarMenuButton>

        <ToolbarMenuButton
          label="移除标签"
          icon={Tags}
          disabled={busy}
          open={openMenu === "remove-tag"}
          onClick={() => setOpenMenu(openMenu === "remove-tag" ? null : "remove-tag")}
        >
          <TagOwnershipMenu
            tags={removableTags}
            selectedCount={selectedCount}
            selectedItems={selectedItems}
            emptyText="选中对象没有可移除标签"
            onPick={(tagId) => runAction(() => onRemoveTag(tagId))}
          />
        </ToolbarMenuButton>

        <ToolbarMenuButton
          label="文件柜"
          icon={FolderPlus}
          disabled={busy}
          open={openMenu === "cabinet"}
          onClick={() => setOpenMenu(openMenu === "cabinet" ? null : "cabinet")}
        >
          {manualCabinets.length === 0 ? (
            <MenuEmptyText>{cabinets.length === 0 ? "暂无文件柜" : "暂无可手动加入的文件柜"}</MenuEmptyText>
          ) : (
            manualCabinets.map((cabinet) => (
              <MenuOption key={cabinet.id} color={cabinet.color} label={`加入 ${cabinetPathLabel(cabinets, cabinet.id)}`} onClick={() => runAction(() => onAddToCabinet(cabinet.id))} />
            ))
          )}
          <button
            type="button"
            role="menuitem"
            disabled={!canRemoveFromCabinet}
            title={canRemoveFromCabinet ? "从当前文件柜移出" : "先打开一个文件柜，才能从中移出"}
            onClick={() => runAction(onRemoveFromCabinet)}
            className="mt-1 flex w-full items-center justify-between rounded-[var(--radius-sm)] px-3 py-2 text-left text-sm text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] disabled:cursor-not-allowed disabled:text-[var(--text-faint)] disabled:hover:bg-transparent"
          >
            从当前文件柜移出
          </button>
        </ToolbarMenuButton>

        {selectedCount < totalCount && (
          <button
            type="button"
            onClick={() => {
              setOpenMenu(null);
              onSelectAll();
            }}
            disabled={busy}
            className="action-button min-h-8 shrink-0 px-2.5 text-xs"
            title="选中当前筛选结果的全部项目（含虚拟化未渲染的条目）"
          >
            <CheckCheck aria-hidden="true" size={14} strokeWidth={1.8} />
            全选 {totalCount}
          </button>
        )}
        <button
          type="button"
          onClick={() => runAction(() => Promise.resolve(onToggleFavorite()))}
          disabled={busy}
          className="action-button min-h-8 shrink-0 px-2.5 text-xs"
          title={`${favoriteLabel}选中项目（Ctrl+D）`}
        >
          <Star aria-hidden="true" size={14} strokeWidth={1.8} fill={favoriteLabel === "收藏" ? "none" : "currentColor"} className="text-[var(--color-favorite)]" />
          {favoriteLabel}
        </button>
        <button
          type="button"
          onClick={() => {
            setOpenMenu(null);
            onRename();
          }}
          disabled={busy}
          className="action-button min-h-8 shrink-0 px-2.5 text-xs"
          title="重命名选中项目（F2）"
        >
          <PencilLine aria-hidden="true" size={14} strokeWidth={1.8} />
          重命名
        </button>
        <button
          type="button"
          onClick={() => {
            setOpenMenu(null);
            onCopyPaths();
          }}
          disabled={busy}
          className="action-button min-h-8 shrink-0 px-2.5 text-xs"
          title="复制选中路径（Ctrl+C，多项换行）"
        >
          <Copy aria-hidden="true" size={14} strokeWidth={1.8} />
          复制路径
        </button>
        <span className="mx-0.5 h-5 w-px shrink-0 self-center bg-[var(--border-subtle)]" aria-hidden="true" />
        <button
          type="button"
          onClick={() => runAction(onRemoveFromApp)}
          disabled={busy}
          title={libraryRemoveNotDeleteHint}
          className="action-button action-button-danger min-h-8 shrink-0 px-2.5 text-xs"
        >
          <Trash2 aria-hidden="true" size={14} strokeWidth={1.8} />
          从库中移除
        </button>
      </div>
    </div>
  );
}

function ToolbarMenuButton({
  label,
  icon: Icon,
  open,
  disabled,
  onClick,
  children,
}: {
  label: string;
  icon: LucideIcon;
  open: boolean;
  disabled?: boolean;
  onClick: () => void;
  children: React.ReactNode;
}) {
  // 菜单向上展开（bottom: 100%+8px），而工具条根是 overflow-x-auto——CSS 规范下
  // 一轴非 visible 时另一轴 visible 也按 auto 计，菜单会被整体裁切（DOM 展开但视觉
  // 不可见）。故菜单 portal 到 body 用 fixed 定位（与 SelectMenu 同一模式），
  // 打开时按按钮视口位置计算，向上展开且不超出视口顶部。
  const buttonRef = useRef<HTMLButtonElement>(null);
  const [menuPos, setMenuPos] = useState<{ bottom: number; left: number; maxHeight: number } | null>(null);

  useLayoutEffect(() => {
    if (!open) {
      setMenuPos(null);
      return;
    }
    const update = () => {
      const button = buttonRef.current;
      if (!button) return;
      const rect = button.getBoundingClientRect();
      const gutter = 8;
      const maxHeight = Math.max(120, Math.min(260, rect.top - gutter - 8));
      setMenuPos({
        bottom: window.innerHeight - rect.top + 8,
        left: Math.max(gutter, Math.min(rect.left, window.innerWidth - 200)),
        maxHeight,
      });
    };
    update();
    window.addEventListener("resize", update);
    return () => window.removeEventListener("resize", update);
  }, [open]);

  return (
    <div className="relative">
      <button
        ref={buttonRef}
        type="button"
        aria-expanded={open}
        aria-haspopup="menu"
        disabled={disabled}
        onClick={onClick}
        className={`action-button min-h-8 shrink-0 px-2.5 text-xs ${open ? "bg-[var(--accent-primary-bg)] text-[var(--accent-primary-ink)]" : ""}`}
      >
        <Icon aria-hidden="true" size={14} strokeWidth={1.8} />
        {label}
        <ChevronUp aria-hidden="true" size={12} strokeWidth={1.8} className={`transition-transform ${open ? "" : "rotate-180"}`} />
      </button>
      {open && menuPos &&
        createPortal(
          <div
            data-floating-menu=""
            data-workspace-overlay=""
            role="menu"
            // 菜单内 pointerdown 阻止冒泡：工具条根的 stopPropagation 保护不到
            // portal 出去的菜单，不拦则 window 的点击外部关闭会先卸载菜单导致 click 丢失
            onPointerDown={(event) => event.stopPropagation()}
            className="fixed min-w-[248px] overflow-auto rounded-[var(--radius-md)] border border-[var(--border-default)] bg-[var(--bg-elevated)] p-1 shadow-[var(--shadow-dropdown)]"
            style={{
              bottom: menuPos.bottom,
              left: menuPos.left,
              maxHeight: menuPos.maxHeight,
              zIndex: "var(--z-select-menu)",
            }}
          >
            {children}
          </div>,
          document.body,
        )}
    </div>
  );
}

function TagOwnershipMenu({
  tags,
  selectedCount,
  selectedItems,
  showTargetHint = false,
  emptyText,
  onPick,
}: {
  tags: Array<{ id: number; name: string; color: string }>;
  selectedCount: number;
  selectedItems: TaggableItem[];
  showTargetHint?: boolean;
  emptyText: string;
  onPick: (tagId: number) => void;
}) {
  const [filter, setFilter] = useState("");
  // IME 组合中只更新文本，组合结束才过滤（appliedFilter）
  const [appliedFilter, setAppliedFilter] = useState("");
  const filterIme = useImeComposition<string>(setAppliedFilter);
  // Esc 先清过滤词（再按才经工具条 handler 关菜单）：仅有过滤词时抢栈顶
  useEscapeKey(() => {
    setFilter("");
    setAppliedFilter("");
  }, filter !== "");
  const [onlyPartial, setOnlyPartial] = useState(false);
  const showFilter = tags.length > TAG_MENU_FILTER_THRESHOLD;
  const query = appliedFilter.trim().toLowerCase();
  const visible = (query ? tags.filter((tag) => tag.name.toLowerCase().includes(query)) : tags)
    // 「只看未标全」：只留还有选中对象没打上该标签的行
    .filter((tag) => {
      if (!onlyPartial) return true;
      const ownership = summarizeTagOwnership(selectedItems, tag.id);
      return ownership.have < ownership.total;
    });

  return (
    <>
      {showTargetHint && (
        <div className="px-3 py-1.5 text-[length:calc(11px*var(--ui-font-scale,1))] text-[var(--text-faint)]">
          {batchAddTagTargetCopy(selectedCount)}
        </div>
      )}
      {showFilter && (
        <div className="mb-1 space-y-1">
          <input
            type="search"
            autoFocus
            placeholder={tagFilterPlaceholder}
            value={filter}
            onChange={(event) => { setFilter(event.target.value); filterIme.onChange(event.target.value); }}
            onCompositionStart={filterIme.onCompositionStart}
            onCompositionEnd={filterIme.onCompositionEnd}
            className="input-frame w-full rounded-[var(--radius-sm)] border border-[var(--border-subtle)] bg-[var(--bg-input)] px-2 py-1.5 text-xs text-[var(--text-primary)] placeholder:text-[var(--text-placeholder)] outline-none"
          />
          {/* 开关独占一行：与过滤框同行时右缘会被弹层裁切 */}
          <label className="flex cursor-pointer items-center gap-1.5 px-0.5 text-[length:calc(11px*var(--ui-font-scale,1))] text-[var(--text-muted)]">
            <input
              type="checkbox"
              checked={onlyPartial}
              onChange={(event) => setOnlyPartial(event.target.checked)}
              className="h-3 w-3 accent-[var(--accent-primary)]"
            />
            只看未标全
          </label>
        </div>
      )}
      {visible.length === 0 ? (
        <MenuEmptyText>{tags.length === 0 ? emptyText : "无匹配标签"}</MenuEmptyText>
      ) : (
        visible.map((tag) => (
          <MenuOption
            key={tag.id}
            color={tag.color}
            label={tag.name}
            ownership={summarizeTagOwnership(selectedItems, tag.id)}
            onClick={() => onPick(tag.id)}
          />
        ))
      )}
    </>
  );
}

function MenuOption({
  color,
  label,
  onClick,
  ownership,
}: {
  color: string;
  label: string;
  onClick: () => void;
  ownership?: { have: number; total: number };
}) {
  const allOwned = ownership != null && ownership.total > 0 && ownership.have === ownership.total;
  const someOwned = ownership != null && ownership.have > 0 && ownership.have < ownership.total;

  return (
    <button
      type="button"
      role="menuitem"
      title={allOwned ? tagAlreadyOwnedTitle : undefined}
      onClick={onClick}
      className="flex min-h-8 w-full items-center gap-2 rounded-[var(--radius-sm)] px-3 py-1.5 text-left text-sm text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
    >
      {/* 颜色只作窄标记，归属状态由末端勾选和文字计数表达。 */}
      <span
        className="h-[10px] w-[10px] shrink-0 rounded-[3px]"
        style={{ backgroundColor: color }}
        aria-hidden="true"
      />
      <span className="min-w-0 flex-1 truncate">
        {label}
        {someOwned && (
          <span className="data-readout ml-1.5 text-[length:calc(11px*var(--ui-font-scale,1))] tabular-nums text-[var(--text-faint)]">
            已标 {ownership.have}/{ownership.total}
          </span>
        )}
      </span>
      {allOwned && <Check aria-hidden="true" size={14} strokeWidth={2} className="shrink-0 text-[var(--accent-primary)]" />}
    </button>
  );
}

function MenuEmptyText({ children }: { children: React.ReactNode }) {
  return <div className="px-3 py-2 text-sm text-[var(--text-faint)]">{children}</div>;
}
