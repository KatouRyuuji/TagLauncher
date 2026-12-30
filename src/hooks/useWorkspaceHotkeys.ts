import { useEffect, useLayoutEffect, useRef } from "react";
import { copyText } from "../lib/clipboard";
import { showToast } from "../lib/toast";
import {
  formatPathCopy,
  isTypingTarget,
  nextSelectionIndex,
  selectionStep,
} from "../lib/itemQuery";
import {
  focusWorkspaceSearch,
  getWorkspaceGridLanes,
  getWorkspaceSelectionAnchor,
  isModModalOpen,
  isTransientMenuOpen,
  isWorkspaceOverlayOpen,
  openItemContextMenu,
  requestItemFocus,
  resetWorkspaceSearchInput,
  scrollItemIntoView,
  setWorkspaceSelectionAnchor,
} from "../lib/workspaceChrome";
import { requestEditItemTags } from "../lib/tagEditIntent";
import { useAppStore } from "../stores/appStore";
import { useInternalDragStore } from "../stores/internalDragStore";
import { requestSelectionScrollFollow } from "../components/SelectionCanvas";
import type { ItemWithTags } from "../types";
import type { ItemView } from "../lib/itemView";

interface WorkspaceHotkeysOptions {
  blocked: boolean;
  /** 当前分页视图（全部 ID + 已缓存对象） */
  view: ItemView;
  /** 选中对象（按视图顺序，已按 ID 取齐）：复制路径、F2 判失效用 */
  selectedItems: ItemWithTags[];
  /** 快速预览中的对象（可能不在当前视图里） */
  previewItem: ItemWithTags | undefined;
  /** 视图内名称跳转（后端在同一视图里找前缀/子串命中） */
  typeahead: (text: string) => Promise<number | null>;
  /** 按 ID 异步加载尚未进入前端分页缓存的对象（F2 重命名失效守卫用） */
  loadItems?: (ids: readonly number[]) => Promise<ItemWithTags[]>;
  selectedItemIds: number[];
  setSelectedItemIds: (ids: number[]) => void;
  onLaunch: (id: number) => void;
  /** 快速预览内按 Enter 的打开动作；缺省回退 onLaunch（供 App 与预览底栏主按钮保持一致） */
  onPreviewLaunch?: (id: number) => void;
  onRemoveSelected: () => void;
  onToggleSelectedFavorite: () => void;
  onToggleItemFavorite: (id: number) => void;
  onCopySelectedPaths?: () => void;
  onOpenSettings: () => void;
  /** Backspace 返回上一级目录（关联文件夹的文件柜）；已在顶层或不适用时返回 false */
  onNavigateUp?: () => boolean;
}

export function useWorkspaceHotkeys({
  blocked,
  view,
  selectedItems,
  previewItem,
  typeahead,
  loadItems,
  selectedItemIds,
  setSelectedItemIds,
  onLaunch,
  onPreviewLaunch,
  onRemoveSelected,
  onToggleItemFavorite,
  onToggleSelectedFavorite,
  onCopySelectedPaths,
  onOpenSettings,
  onNavigateUp,
}: WorkspaceHotkeysOptions): void {
  const commandPaletteOpen = useAppStore((state) => state.commandPaletteOpen);
  const setCommandPaletteOpen = useAppStore((state) => state.setCommandPaletteOpen);
  const shortcutsHelpOpen = useAppStore((state) => state.shortcutsHelpOpen);
  const setShortcutsHelpOpen = useAppStore((state) => state.setShortcutsHelpOpen);
  const previewItemId = useAppStore((state) => state.previewItemId);
  const setPreviewItemId = useAppStore((state) => state.setPreviewItemId);
  const viewMode = useAppStore((state) => state.viewMode);
  const setViewMode = useAppStore((state) => state.setViewMode);
  const searchQuery = useAppStore((state) => state.searchQuery);
  const setSearchQuery = useAppStore((state) => state.setSearchQuery);
  // typeahead 缓冲（裸打字母跳匹配项，600ms 窗）
  const typeaheadRef = useRef({ text: "", ts: 0 });

  const refs = useRef({
    blocked,
    commandPaletteOpen,
    view,
    selectedItems,
    previewItem,
    typeahead,
    loadItems,
    onLaunch,
    onPreviewLaunch,
    onNavigateUp,
    onOpenSettings,
    onRemoveSelected,
    onToggleItemFavorite,
    onToggleSelectedFavorite,
    onCopySelectedPaths,
    previewItemId,
    searchQuery,
    selectedItemIds,
    setCommandPaletteOpen,
    setPreviewItemId,
    setSearchQuery,
    setSelectedItemIds,
    setShortcutsHelpOpen,
    setViewMode,
    shortcutsHelpOpen,
    viewMode,
  });
  // 渲染期不写 ref（并发渲染被丢弃时会残留脏数据，项目标准见 ItemGrid 的同类注释），
  // 每次渲染后在布局阶段同步最新值；下方 keydown 监听 effect 挂载晚于首次布局，时序安全。
  useLayoutEffect(() => {
    refs.current = {
      blocked,
      commandPaletteOpen,
      view,
      selectedItems,
      previewItem,
      typeahead,
      loadItems,
      onLaunch,
      onPreviewLaunch,
      onNavigateUp,
      onOpenSettings,
      onRemoveSelected,
      onToggleItemFavorite,
      onToggleSelectedFavorite,
      onCopySelectedPaths,
      previewItemId,
      searchQuery,
      selectedItemIds,
      setCommandPaletteOpen,
      setPreviewItemId,
      setSearchQuery,
      setSelectedItemIds,
      setShortcutsHelpOpen,
      setViewMode,
      shortcutsHelpOpen,
      viewMode,
    };
  });

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      const ctx = refs.current;
      const typing = isTypingTarget(event.target);
      const onButton = event.target instanceof Element && event.target.closest("button, a, [role='menuitem']") !== null;
      const ctrl = event.ctrlKey || event.metaKey;
      const composing = event.isComposing || event.key === "Process";

      // Ctrl+K 有意保持在普通遮罩之前（命令面板/帮助打开时也需 Ctrl+K 关闭），
      // 但阻断式重启遮罩激活时数据写入已冻结，绝不再唤起命令面板。
      if (ctrl && event.key.toLowerCase() === "k") {
        if (useAppStore.getState().restartOverlay !== null) return;
        event.preventDefault();
        ctx.setCommandPaletteOpen(!ctx.commandPaletteOpen);
        return;
      }

      // 内部拖拽（标签/对象拖动）进行中，其余工作台热键整体让路：
      // 避免拖拽中 Esc 清空选中、Delete 弹移除确认等击穿。
      // 拖拽本身的 Esc 取消由 internalPointerDrag 在捕获阶段处理（并阻断传播）。
      if (useInternalDragStore.getState().drag !== null) return;

      // 尊重内层组件已消费的按键（preventDefault），避免双重响应；
      // 位于 Ctrl+K 之后：命令面板开关保持全局可用（面板打开时也需 Ctrl+K 关闭）。
      if (event.defaultPrevented) return;
      if (ctx.commandPaletteOpen || ctx.shortcutsHelpOpen) return;
      if (composing) return;
      if (isModModalOpen()) return;
      if (isTransientMenuOpen()) return;
      if (ctx.blocked) return;
      // 备注编辑弹窗可叠在快速预览之上：编辑期间工作台热键（含预览的方向键 / Enter）整体让路
      if (useAppStore.getState().noteEditorItemId !== null || useAppStore.getState().aliasEditorItemId !== null) return;

      // 快速预览分支必须位于遮罩守卫与背景组合键之前：QuickPreview 自身带
      // data-workspace-overlay（会被守卫拦截），且预览打开时 Ctrl+A/C/D 应
      // 作用于预览对象而非背景选中集。
      if (ctx.previewItemId !== null) {
        // 若有其它模态弹窗叠在快速预览之上（如备注/重命名/标签编辑），预览热键整体让路
        if (document.querySelector("[data-workspace-overlay]:not([data-quick-preview])")) return;
        // 焦点在预览内按钮上时 Enter/Space 让按钮原生激活（与主分支 onButton 守卫同口径）：
        // 否则想点「复制路径」会变成关预览+启动对象
        if (onButton && (event.key === "Enter" || event.key === " ")) return;
        // 焦点在音视频播放器或进度条滑块上时，把 Space / 方向键 / Home / End 让给原生播放控制
        const onMediaControl =
          event.target instanceof HTMLMediaElement ||
          (event.target instanceof HTMLInputElement && event.target.type === "range");
        if (
          onMediaControl &&
          (event.key === " " ||
            event.key === "Home" ||
            event.key === "End" ||
            event.key === "ArrowLeft" ||
            event.key === "ArrowRight" ||
            event.key === "ArrowUp" ||
            event.key === "ArrowDown")
        ) {
          return;
        }
        if (ctrl && !typing) {
          const previewItem = ctx.previewItem?.id === ctx.previewItemId ? ctx.previewItem : ctx.view.get(ctx.previewItemId);
          if (event.key.toLowerCase() === "a") {
            // 预览期间全选背景列表只会造成困惑，明确吞掉
            event.preventDefault();
            return;
          }
          if (event.key.toLowerCase() === "c" && previewItem) {
            event.preventDefault();
            const payload = formatPathCopy([previewItem.path]);
            if (payload) void copyText(payload.text, payload.message);
            return;
          }
          if (event.key.toLowerCase() === "d" && previewItem) {
            event.preventDefault();
            ctx.onToggleItemFavorite(previewItem.id);
            return;
          }
          if (event.key.toLowerCase() === "n" && !event.shiftKey && previewItem) {
            event.preventDefault();
            useAppStore.getState().setNoteEditorItemId(previewItem.id);
            return;
          }
        }
        if (event.key === " " && !typing) {
          event.preventDefault();
          ctx.setPreviewItemId(null);
          return;
        }
        // 预览对象在当前视图里：沿视图顺序切换；不在（如从命令面板打开）时只预览它自己
        const previewList: readonly number[] = ctx.view.indexOf(ctx.previewItemId) >= 0 ? ctx.view.ids : [ctx.previewItemId];
        if (event.key === "Home") {
          event.preventDefault();
          jumpPreview(previewList, ctx.view, 0, ctx.setPreviewItemId, ctx.setSelectedItemIds);
          return;
        }
        if (event.key === "End") {
          event.preventDefault();
          jumpPreview(previewList, ctx.view, previewList.length - 1, ctx.setPreviewItemId, ctx.setSelectedItemIds);
          return;
        }
        const previewDelta = selectionStep(ctx.viewMode, getWorkspaceGridLanes(), event.key);
        if (previewDelta != null) {
          event.preventDefault();
          movePreview(previewList, ctx.view, ctx.previewItemId, previewDelta, ctx.setPreviewItemId, ctx.setSelectedItemIds);
          return;
        }
        if (event.key === "Enter") {
          event.preventDefault();
          const currentPreview =
            ctx.previewItem?.id === ctx.previewItemId ? ctx.previewItem : ctx.view.get(ctx.previewItemId);
          if (currentPreview?.is_missing) {
            showToast("对象已失效，请先重新绑定或找回", "warning");
            return;
          }
          ctx.setPreviewItemId(null);
          (ctx.onPreviewLaunch ?? ctx.onLaunch)(ctx.previewItemId);
          return;
        }
        return;
      }

      // 组件内弹窗（TagEditor / ItemTagsEditor / TagRelationsEditor 等带
      // data-workspace-overlay 的宿主遮罩）打开时，背景热键整体让路：
      // Delete / Ctrl+A / G / L / 方向键等不得穿透到工作台选中集。
      if (isWorkspaceOverlayOpen()) return;

      // Ctrl+F / F3 / Ctrl+, 位于遮罩守卫之后：组件内弹窗打开时不得击穿焦点陷阱
      // 去聚焦背景搜索框或开设置（Ctrl+K 是有意豁免的唯一组合键，见上方注释）。
      if (ctrl && event.key.toLowerCase() === "f") {
        event.preventDefault();
        focusWorkspaceSearch();
        return;
      }

      // F3 随处搜索：与 Ctrl+F 同口径（输入中也可用），主流启动器惯例键位
      if (!ctrl && !event.altKey && !event.shiftKey && event.key === "F3") {
        event.preventDefault();
        focusWorkspaceSearch();
        return;
      }

      if (ctrl && event.key === ",") {
        event.preventDefault();
        ctx.onOpenSettings();
        return;
      }

      if (ctrl && event.key.toLowerCase() === "a" && !typing) {
        event.preventDefault();
        ctx.setSelectedItemIds([...ctx.view.ids]);
        setWorkspaceSelectionAnchor(ctx.view.ids[0] ?? null);
        return;
      }

      if (ctrl && event.key.toLowerCase() === "c" && !typing) {
        if (ctx.selectedItemIds.length === 0) return;
        if (ctx.onCopySelectedPaths) {
          event.preventDefault();
          ctx.onCopySelectedPaths();
          return;
        }
        const idSet = new Set(ctx.selectedItemIds);
        const payload = formatPathCopy(
          ctx.selectedItems.filter((item) => idSet.has(item.id)).map((item) => item.path),
        );
        if (payload) {
          event.preventDefault();
          void copyText(payload.text, payload.message);
        }
        return;
      }

      if (ctrl && event.key.toLowerCase() === "d" && !typing) {
        if (ctx.selectedItemIds.length > 0) {
          event.preventDefault();
          ctx.onToggleSelectedFavorite();
        }
        return;
      }

      if (typing) {
        if (event.key === "Escape" && event.target instanceof HTMLElement && event.target.id === "workspace-search") {
          event.preventDefault();
          if (ctx.searchQuery || (event.target instanceof HTMLInputElement && event.target.value)) {
            ctx.setSearchQuery("");
            resetWorkspaceSearchInput();
          }
          // 空查询聚焦时 Esc 也要有着落：仅移出焦点，回到全局热键语境
          event.target.blur();
        }
        return;
      }

      if (event.altKey) return;

      if (!ctrl && (event.key === "ContextMenu" || (event.key === "F10" && event.shiftKey))) {
        const id = pickSelectedId(ctx.view, ctx.selectedItemIds);
        if (id != null) {
          event.preventDefault();
          openItemContextMenu(id);
        }
        return;
      }

      if (!ctrl && !event.shiftKey && event.key === "F2") {
        if (ctx.selectedItemIds.length > 1) {
          event.preventDefault();
          useAppStore.getState().setBatchRenameOpen(true);
          return;
        }
        const id = pickSelectedId(ctx.view, ctx.selectedItemIds);
        if (id == null) return;
        event.preventDefault();
        const item = ctx.view.get(id) ?? ctx.selectedItems.find((entry) => entry.id === id);
        if (item) {
          if (item.is_missing) showToast("失效对象不能重命名", "warning");
          else useAppStore.getState().setRenameItemId(id);
          return;
        }
        if (ctx.loadItems) {
          void ctx.loadItems([id])
            .then(([loaded]) => {
              if (!loaded) return;
              if (loaded.is_missing) showToast("失效对象不能重命名", "warning");
              else useAppStore.getState().setRenameItemId(loaded.id);
            })
            .catch(() => {
              useAppStore.getState().setRenameItemId(id);
            });
        } else {
          useAppStore.getState().setRenameItemId(id);
        }
        return;
      }

      if (ctrl && event.key.toLowerCase() === "t" && !event.shiftKey) {
        if (requestEditItemTags(ctx.selectedItemIds)) event.preventDefault();
        return;
      }

      if (ctrl && event.key.toLowerCase() === "n" && event.shiftKey) {
        event.preventDefault();
        const store = useAppStore.getState();
        const next = !store.showNotes;
        store.setShowNotes(next);
        store.setActivityNotice(next ? "已显示备注" : "已隐藏备注");
        return;
      }

      if (ctrl && event.key.toLowerCase() === "n" && !event.shiftKey) {
        const id = pickSelectedId(ctx.view, ctx.selectedItemIds) ?? pickFocusedId(ctx.view);
        if (id != null) {
          event.preventDefault();
          useAppStore.getState().setNoteEditorItemId(id);
        }
        return;
      }

      if (event.key === "/" && !event.shiftKey) {
        event.preventDefault();
        focusWorkspaceSearch();
        return;
      }

      if (event.key === "?") {
        event.preventDefault();
        ctx.setShortcutsHelpOpen(true);
        return;
      }

      if (event.key === "Backspace" && !ctrl && !event.shiftKey) {
        if (ctx.onNavigateUp?.()) event.preventDefault();
        return;
      }

      if (event.key === "Escape") {
        // 防抖窗口内待生效的搜索也要可取消：searchInputValue 非空而 searchQuery 尚未
        // 更新时（useSearch 150ms 防抖），Escape 应优先取消搜索而非清空选择。
        // resetWorkspaceSearchInput 经事件让 SearchBar 调 handleSearch("")，
        // 一并取消待发的防抖定时器（否则词会在 150ms 后被写回）。
        if (ctx.searchQuery || useAppStore.getState().searchInputValue) {
          ctx.setSearchQuery("");
          resetWorkspaceSearchInput();
          return;
        }
        if (ctx.selectedItemIds.length > 0) {
          ctx.setSelectedItemIds([]);
          setWorkspaceSelectionAnchor(null);
        }
        return;
      }

      if (ctrl && (event.key === "g" || event.key === "G")) {
        event.preventDefault();
        ctx.setViewMode("grid");
        return;
      }
      if (ctrl && (event.key === "i" || event.key === "I")) {
        event.preventDefault();
        ctx.setViewMode("icons");
        return;
      }
      if (ctrl && (event.key === "l" || event.key === "L")) {
        event.preventDefault();
        ctx.setViewMode("list");
        return;
      }

      // typeahead（Explorer/Raycast 惯例）：裸打字母/数字/符号跳到名称匹配项。
      // IME 上屏文本不产生 keydown（组合期按键也被 isComposing 守卫拦截），
      // 汉字检索请用搜索框——此处只对直接按键生效。
      // 600ms 缓冲窗；前缀命中优先，其次子串命中；命中即单选并滚动跟随
      if (!ctrl && !event.altKey && !event.metaKey && event.key.length === 1 && !event.key.match(/[\s]/)) {
        const now = Date.now();
        const buffer = (now - typeaheadRef.current.ts < 600 ? typeaheadRef.current.text : "") + event.key.toLowerCase();
        typeaheadRef.current = { text: buffer, ts: now };
        // 名称数据不在前端（分页视图），由后端在同一视图里按「首个前缀命中，否则首个子串命中」找；
        // 结果回来时缓冲已变（继续打字）则丢弃，只认最新一次
        event.preventDefault();
        const asked = typeaheadRef.current;
        void ctx.typeahead(buffer).then((matchId) => {
          if (typeaheadRef.current !== asked) return;
          const latest = refs.current;
          if (matchId != null && latest.view.indexOf(matchId) >= 0) {
            useAppStore.getState().setActivityNotice(null);
            setWorkspaceSelectionAnchor(matchId);
            selectVisible(latest.view, matchId, latest.setSelectedItemIds);
            requestItemFocus(matchId);
            return;
          }
          useAppStore.getState().setActivityNotice(`没有名称匹配「${buffer}」`);
        }).catch(() => {});
        return;
      }
      // 非可打印键（方向键/Home/功能键）重置缓冲
      if (event.key.length > 1) {
        typeaheadRef.current = { text: "", ts: 0 };
      }

      if (event.key === "Home") {
        event.preventDefault();
        if (event.shiftKey) {
          extendSelection(ctx.view, ctx.selectedItemIds, 0, ctx.setSelectedItemIds);
        } else {
          jumpSelection(ctx.view, 0, ctx.setSelectedItemIds);
          setWorkspaceSelectionAnchor(ctx.view.ids[0] ?? null);
        }
        return;
      }
      if (event.key === "End") {
        event.preventDefault();
        const last = ctx.view.ids.length - 1;
        if (event.shiftKey) {
          extendSelection(ctx.view, ctx.selectedItemIds, last, ctx.setSelectedItemIds);
        } else {
          jumpSelection(ctx.view, last, ctx.setSelectedItemIds);
          setWorkspaceSelectionAnchor(ctx.view.ids[last] ?? null);
        }
        return;
      }

      const delta = selectionStep(ctx.viewMode, getWorkspaceGridLanes(), event.key);
      if (delta != null) {
        event.preventDefault();
        if (event.shiftKey) {
          const currentId = ctx.selectedItemIds[ctx.selectedItemIds.length - 1];
          const currentIndex = currentId == null ? -1 : ctx.view.indexOf(currentId);
          const nextIndex = nextSelectionIndex(ctx.view.ids.length, currentIndex, delta);
          extendSelection(ctx.view, ctx.selectedItemIds, nextIndex, ctx.setSelectedItemIds);
        } else {
          const nextId = moveSelection(ctx.view, ctx.selectedItemIds, delta, ctx.setSelectedItemIds);
          if (nextId != null) setWorkspaceSelectionAnchor(nextId);
        }
        return;
      }

      if (event.key === "Enter") {
        if (onButton) return;
        // 焦点卡未选中（方向键移动后 Esc 清选）时回退到焦点卡，Enter 不做死键
        const id = pickSelectedId(ctx.view, ctx.selectedItemIds) ?? pickFocusedId(ctx.view);
        if (id != null) {
          event.preventDefault();
          ctx.onLaunch(id);
        }
        return;
      }

      if (event.key === " ") {
        if (onButton) return;
        const id = pickSelectedId(ctx.view, ctx.selectedItemIds) ?? pickFocusedId(ctx.view);
        if (id != null) {
          event.preventDefault();
          ctx.setPreviewItemId(id);
        }
        return;
      }

      if (
        (event.key === "Delete" ||
          (event.metaKey && !event.ctrlKey && !event.shiftKey && event.key === "Backspace")) &&
        ctx.selectedItemIds.length > 0
      ) {
        event.preventDefault();
        ctx.onRemoveSelected();
      }
    };

    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, []);
}

function pickSelectedId(view: ItemView, selectedItemIds: number[]): number | undefined {
  const id = selectedItemIds[selectedItemIds.length - 1];
  if (id == null) return undefined;
  return view.indexOf(id) >= 0 ? id : undefined;
}

/** 焦点所在卡片/行的对象（roving focus 落点未选中时的回退取项） */
function pickFocusedId(view: ItemView): number | undefined {
  const host = document.activeElement instanceof HTMLElement
    ? document.activeElement.closest<HTMLElement>("[data-selectable-item-id]")
    : null;
  const raw = host?.dataset.selectableItemId;
  if (!raw) return undefined;
  const id = Number(raw);
  return view.indexOf(id) >= 0 ? id : undefined;
}

/** 从锚点到焦点的闭区间（含两端），焦点放在末尾（与 itemQuery.rangeSelectionIds 同语义，按视图下标算） */
function rangeIds(view: ItemView, anchorId: number | null | undefined, focusId: number): number[] {
  const focusIndex = view.indexOf(focusId);
  if (focusIndex < 0) return [];
  const anchorIndex = anchorId == null ? focusIndex : view.indexOf(anchorId);
  const from = Math.min(anchorIndex < 0 ? focusIndex : anchorIndex, focusIndex);
  const to = Math.max(anchorIndex < 0 ? focusIndex : anchorIndex, focusIndex);
  const ids = view.ids.slice(from, to + 1);
  if (ids.length > 1 && ids[ids.length - 1] !== focusId) {
    return [...ids.filter((id) => id !== focusId), focusId];
  }
  return ids;
}

function selectVisible(
  view: ItemView,
  id: number,
  setSelectedItemIds: (ids: number[]) => void,
): void {
  if (view.indexOf(id) < 0) return;
  requestSelectionScrollFollow(id);
  setSelectedItemIds([id]);
  scrollItemIntoView(id);
}

function jumpSelection(
  view: ItemView,
  index: number,
  setSelectedItemIds: (ids: number[]) => void,
): void {
  const next = view.ids[index];
  if (next === undefined) return;
  requestSelectionScrollFollow(next);
  requestItemFocus(next);
  setSelectedItemIds([next]);
  scrollItemIntoView(next);
}

function moveSelection(
  view: ItemView,
  selectedItemIds: number[],
  delta: number,
  setSelectedItemIds: (ids: number[]) => void,
): number | null {
  const currentId = selectedItemIds[selectedItemIds.length - 1];
  const currentIndex = currentId == null ? -1 : view.indexOf(currentId);
  const nextIndex = nextSelectionIndex(view.ids.length, currentIndex, delta);
  if (nextIndex < 0) return null;
  jumpSelection(view, nextIndex, setSelectedItemIds);
  return view.ids[nextIndex] ?? null;
}

function extendSelection(
  view: ItemView,
  selectedItemIds: number[],
  focusIndex: number,
  setSelectedItemIds: (ids: number[]) => void,
): void {
  const focus = view.ids[focusIndex];
  if (focus === undefined) return;
  let anchor = getWorkspaceSelectionAnchor();
  if (anchor == null) {
    anchor = selectedItemIds[0] ?? focus;
    setWorkspaceSelectionAnchor(anchor);
  }
  const ids = rangeIds(view, anchor, focus);
  if (ids.length === 0) return;
  requestSelectionScrollFollow(focus);
  requestItemFocus(focus);
  setSelectedItemIds(ids);
  scrollItemIntoView(focus);
}

function jumpPreview(
  list: readonly number[],
  view: ItemView,
  index: number,
  setPreviewItemId: (id: number | null) => void,
  setSelectedItemIds: (ids: number[]) => void,
): void {
  const next = list[index];
  if (next === undefined) return;
  setPreviewItemId(next);
  selectVisible(view, next, setSelectedItemIds);
}

function movePreview(
  list: readonly number[],
  view: ItemView,
  previewItemId: number,
  delta: number,
  setPreviewItemId: (id: number | null) => void,
  setSelectedItemIds: (ids: number[]) => void,
): void {
  const currentIndex = list.indexOf(previewItemId);
  const nextIndex = nextSelectionIndex(list.length, currentIndex, delta);
  jumpPreview(list, view, nextIndex, setPreviewItemId, setSelectedItemIds);
}
