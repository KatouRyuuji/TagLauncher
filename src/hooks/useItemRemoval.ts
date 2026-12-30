// ============================================================================
// hooks/useItemRemoval.ts — 对象移除确认流（单个 / 批量）
// ============================================================================
// 统一"从应用移除对象"的确认交互：读取 localStorage 的"本次跳过"标记，
// 需要确认时挂起待删集合并交由 RemoveFromAppConfirmDialog 渲染，确认后落库
// 并把被删 id 从选中集清除。单个与批量统一走 removeItems 原子批量命令，
// 不再单删/批量两条路径落到不同后端命令。
// 「下次不再确认」只作用于从库中移除；删除本地文件始终弹确认。
// 目标位于监视 / 关联文件夹之下时「从库中移除」即「不再追踪」：始终弹确认，
// 被忽略文件夹之下的已入库对象一并移出（见 lib/untrack）。
// ============================================================================

import { useCallback, useEffect, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { isUnderDir } from "../lib/cabinetBrowse";
import * as db from "../lib/db";
import { itemDisplayName } from "../lib/itemDisplay";
import { showToast } from "../lib/toast";
import { notifyIgnoredPathsChanged, planUntrack, watchRootPaths, type UntrackPlan } from "../lib/untrack";
import { useAppStore } from "../stores/appStore";

const SKIP_REMOVE_ITEM_CONFIRM_KEY = "taglauncher.skip_remove_item_confirm";

/** 请求批量移除当前选中集事件：ContextMenu 多选删除走此通道（拿不到本 hook 的回调）。 */
export const BATCH_REMOVE_REQUEST_EVENT = "taglauncher-request-batch-remove";

export type RemoveFromAppMode = "library" | "files";

export interface RemoveConfirmItem {
  name: string;
  path: string;
  type: string;
}

export interface RemoveItemsOptions {
  deleteFiles?: boolean;
}

interface UseItemRemovalParams {
  removeItems: (ids: number[], options?: RemoveItemsOptions) => Promise<number[] | void>;
  selectedItemIds: number[];
  setSelectedItemIds: Dispatch<SetStateAction<number[]>>;
  /** 按 ID 取对象（缓存优先）；分页视图下前端不持有全量对象 */
  loadItems: (
    ids: readonly number[],
  ) => Promise<Array<{ id: number; name: string; alias?: string | null; path: string; type: string; is_missing?: boolean }>>;
}

export interface RemoveRequestOptions {
  forceDialog?: boolean;
  preferDeleteFiles?: boolean;
  /** 批量移除的目标；缺省为当前选中对象 */
  itemIds?: number[];
}

export interface RemoveConfirmDialogProps {
  open: boolean;
  items: RemoveConfirmItem[];
  busyLabel?: string | null;
  skipNextTime: boolean;
  preferDeleteFiles: boolean;
  untrack: UntrackPlan;
  onSkipNextTimeChange: (v: boolean) => void;
  onConfirm: (mode: RemoveFromAppMode) => Promise<void>;
  onCancel: () => void;
}

export interface UseItemRemovalResult {
  /** 请求移除单个对象（可能直接删除或弹确认）。 */
  requestRemoveFromApp: (itemId: number, options?: RemoveRequestOptions) => Promise<void>;
  /** 请求批量移除对象（缺省为当前选中对象；可能直接删除或弹确认）。 */
  requestBatchRemoveFromApp: (options?: RemoveRequestOptions) => Promise<void>;
  /** 直接展开给 RemoveFromAppConfirmDialog 的 props。 */
  removeDialog: RemoveConfirmDialogProps;
}

const NO_UNTRACK: UntrackPlan = { untrackedCount: 0, extraIds: [] };

function readSkipConfirm(): boolean {
  try {
    return localStorage.getItem(SKIP_REMOVE_ITEM_CONFIRM_KEY) === "1";
  } catch {
    return false;
  }
}

export function useItemRemoval({
  removeItems,
  selectedItemIds,
  setSelectedItemIds,
  loadItems,
}: UseItemRemovalParams): UseItemRemovalResult {
  const [pendingRemoveItemId, setPendingRemoveItemId] = useState<number | null>(null);
  const [pendingBatchRemoveItemIds, setPendingBatchRemoveItemIds] = useState<number[] | null>(null);
  const [skipRemoveItemConfirm, setSkipRemoveItemConfirm] = useState(false);
  const [removeBusyLabel, setRemoveBusyLabel] = useState<string | null>(null);
  const [preferDeleteFiles, setPreferDeleteFiles] = useState(false);
  const [untrack, setUntrack] = useState<UntrackPlan>(NO_UNTRACK);
  const [pendingItems, setPendingItems] = useState<RemoveConfirmItem[]>([]);
  const resolvingRef = useRef(false);

  const commitRemove = useCallback(
    async (itemIds: number[], deleteFiles: boolean, plan: UntrackPlan = NO_UNTRACK) => {
      const untracking = !deleteFiles && plan.untrackedCount > 0;
      const removing = untracking ? [...itemIds, ...plan.extraIds] : itemIds;
      const removed = await removeItems(removing, { deleteFiles });
      const actuallyRemoved = Array.isArray(removed) ? removed : removing;
      setSelectedItemIds((current) => current.filter((id) => !actuallyRemoved.includes(id)));
      if (untracking) notifyIgnoredPathsChanged();
    },
    [removeItems, setSelectedItemIds],
  );

  // 只取目标与监视根对象；仅当目标里有位于监视目录下的文件夹（要连带移出其下对象）时才临时取全库路径
  const resolveUntrack = useCallback(
    async (itemIds: number[]): Promise<{ plan: UntrackPlan; targets: RemoveConfirmItem[] }> => {
      const watchedItemIds = await db.getFolderWatchStatus().then((status) => status.watchedItemIds, () => []);
      const [targets, watched] = await Promise.all([loadItems(itemIds), loadItems(watchedItemIds)]);
      const roots = watchRootPaths(watched, watchedItemIds, useAppStore.getState().cabinets);
      let plan = planUntrack(itemIds, targets, roots);
      const untrackedFolder = targets.some(
        (item) => item.type === "folder" && !item.is_missing && roots.some((root) => isUnderDir(item.path, root)),
      );
      if (untrackedFolder) plan = planUntrack(itemIds, await db.getItems(false), roots);
      const confirmItems = targets.map((item) => ({ name: itemDisplayName(item), path: item.path, type: item.type }));
      return { plan, targets: confirmItems };
    },
    [loadItems],
  );

  const requestRemoveFromApp = useCallback(
    async (itemId: number, options?: RemoveRequestOptions) => {
      if (resolvingRef.current) return;
      resolvingRef.current = true;
      try {
        const { plan, targets } = await resolveUntrack([itemId]);
        const skipConfirm = !options?.forceDialog && !options?.preferDeleteFiles && plan.untrackedCount === 0 && readSkipConfirm();
        if (skipConfirm) {
          await commitRemove([itemId], false);
          return;
        }

        setSkipRemoveItemConfirm(false);
        setPreferDeleteFiles(options?.preferDeleteFiles === true);
        setUntrack(plan);
        setPendingItems(targets);
        setPendingRemoveItemId(itemId);
      } catch (err) {
        showToast(`准备移除失败：${err instanceof Error ? err.message : String(err)}`, "error");
      } finally {
        resolvingRef.current = false;
      }
    },
    [commitRemove, resolveUntrack],
  );

  const requestBatchRemoveFromApp = useCallback(async (options?: RemoveRequestOptions) => {
    const itemIds = options?.itemIds ?? selectedItemIds;
    if (itemIds.length === 0 || resolvingRef.current) return;

    resolvingRef.current = true;
    try {
      const { plan, targets } = await resolveUntrack(itemIds);
      const skipConfirm = !options?.forceDialog && !options?.preferDeleteFiles && plan.untrackedCount === 0 && readSkipConfirm();
      if (skipConfirm) {
        await commitRemove(itemIds, false);
        return;
      }

      setSkipRemoveItemConfirm(false);
      setPreferDeleteFiles(options?.preferDeleteFiles === true);
      setUntrack(plan);
      setPendingItems(targets);
      setPendingBatchRemoveItemIds(itemIds);
    } catch (err) {
      showToast(`准备批量移除失败：${err instanceof Error ? err.message : String(err)}`, "error");
    } finally {
      resolvingRef.current = false;
    }
  }, [commitRemove, resolveUntrack, selectedItemIds]);

  const handleConfirmRemoveFromApp = useCallback(async (mode: RemoveFromAppMode) => {
    const itemIds = pendingBatchRemoveItemIds ?? (pendingRemoveItemId === null ? [] : [pendingRemoveItemId]);
    if (itemIds.length === 0) return;

    const deleteFiles = mode === "files";
    setRemoveBusyLabel(deleteFiles ? "正在移到回收站…" : "正在从库中移除…");
    try {
      await commitRemove(itemIds, deleteFiles, untrack);
    } catch {
      setRemoveBusyLabel(null);
      return;
    }
    setRemoveBusyLabel(null);
    setPendingRemoveItemId(null);
    setPendingBatchRemoveItemIds(null);

    try {
      if (skipRemoveItemConfirm && !deleteFiles && untrack.untrackedCount === 0) {
        localStorage.setItem(SKIP_REMOVE_ITEM_CONFIRM_KEY, "1");
      }
    } catch {
      // ignore storage failures
    }

    setSkipRemoveItemConfirm(false);
    setPreferDeleteFiles(false);
    setUntrack(NO_UNTRACK);
  }, [commitRemove, pendingBatchRemoveItemIds, pendingRemoveItemId, skipRemoveItemConfirm, untrack]);

  const handleCancelRemoveFromApp = useCallback(() => {
    if (removeBusyLabel !== null) return;
    setPendingRemoveItemId(null);
    setPendingBatchRemoveItemIds(null);
    setSkipRemoveItemConfirm(false);
    setPreferDeleteFiles(false);
    setUntrack(NO_UNTRACK);
  }, [removeBusyLabel]);

  useEffect(() => {
    const handler = (event: Event) => {
      const detail = event instanceof CustomEvent ? event.detail as { deleteFiles?: boolean } | undefined : undefined;
      const deleteFiles = detail?.deleteFiles === true;
      void requestBatchRemoveFromApp({
        forceDialog: deleteFiles,
        preferDeleteFiles: deleteFiles,
      });
    };
    window.addEventListener(BATCH_REMOVE_REQUEST_EVENT, handler);
    return () => window.removeEventListener(BATCH_REMOVE_REQUEST_EVENT, handler);
  }, [requestBatchRemoveFromApp]);

  return {
    requestRemoveFromApp,
    requestBatchRemoveFromApp,
    removeDialog: {
      open: pendingRemoveItemId !== null || pendingBatchRemoveItemIds !== null,
      items: pendingItems,
      skipNextTime: skipRemoveItemConfirm,
      preferDeleteFiles,
      untrack,
      busyLabel: removeBusyLabel,
      onSkipNextTimeChange: setSkipRemoveItemConfirm,
      onConfirm: handleConfirmRemoveFromApp,
      onCancel: handleCancelRemoveFromApp,
    },
  };
}
