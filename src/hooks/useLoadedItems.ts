// ============================================================================
// hooks/useLoadedItems.ts — 按 ID 取一组对象（选中集、编辑目标等）
// ----------------------------------------------------------------------------
// 主窗只缓存可视页；选中集可能含未缓存的对象（如 Ctrl+A 全选后批量操作）。
// 全在缓存里时同步给出；否则向后端补取，数据代（dataEpoch）变化时重取。
// 大规模连续框选（>200 项未缓存）时自动做 48ms 微合并，避免自动滚动期间每帧洪泛 IPC。
// ============================================================================
import { useEffect, useMemo, useState } from "react";
import type { ItemView } from "../lib/itemView";
import type { ItemWithTags } from "../types";

const EMPTY: ItemWithTags[] = [];
const LARGE_BATCH_COALESCE_THRESHOLD = 200;
const LARGE_BATCH_COALESCE_MS = 48;

export function useLoadedItems(view: ItemView, ids: readonly number[], dataEpoch: number): ItemWithTags[] {
  return useLoadedItemsState(view, ids, dataEpoch).items;
}

/** 同上，另给出 settled：当前 ID 集合（与数据代）的结果是否已取回（区分「还在取」与「已不存在」）。 */
export function useLoadedItemsState(
  view: ItemView,
  ids: readonly number[],
  dataEpoch: number,
): { items: ItemWithTags[]; settled: boolean } {
  const sync = useMemo(() => {
    if (ids.length === 0) return EMPTY;
    const out: ItemWithTags[] = [];
    for (let i = 0; i < ids.length; i += 1) {
      const id = ids[i];
      const item = view.getFresh ? view.getFresh(id) : view.get(id);
      if (!item) return null;
      out.push(item);
    }
    return out;
  }, [view, ids]);
  const needLoad = sync === null;
  const [loaded, setLoaded] = useState<{ ids: readonly number[]; epoch: number; byId: Map<number, ItemWithTags> } | null>(null);

  useEffect(() => {
    if (!needLoad) return;
    let cancelled = false;
    const run = () => {
      void view
        .load(ids)
        .then((items) => {
          if (cancelled) return;
          const byId = new Map<number, ItemWithTags>();
          for (let i = 0; i < items.length; i += 1) {
            byId.set(items[i].id, items[i]);
          }
          setLoaded({ ids, epoch: dataEpoch, byId });
        })
        .catch((error: unknown) => {
          console.error("取对象失败:", error);
          if (cancelled) return;
          // 补取失败也须落定 settled（同时保留当前视图中已有缓存项，避免已开弹窗因后台刷新瞬时失败丢失草稿），
          // 防止编辑/预览目标 ID 永久停在未落定态而锁死工作台热键。
          const byId = new Map<number, ItemWithTags>();
          for (let i = 0; i < ids.length; i += 1) {
            const existing = view.get(ids[i]);
            if (existing) byId.set(existing.id, existing);
          }
          setLoaded({ ids, epoch: dataEpoch, byId });
        });
    };
    if (ids.length > LARGE_BATCH_COALESCE_THRESHOLD) {
      const timer = setTimeout(run, LARGE_BATCH_COALESCE_MS);
      return () => {
        cancelled = true;
        clearTimeout(timer);
      };
    }
    run();
    return () => {
      cancelled = true;
    };
    // view 每次缓存变化都换引用：只在 ID 集合、数据代或新鲜度变化时重取
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [needLoad, ids, dataEpoch]);

  return useMemo(() => {
    if (sync) return { items: sync, settled: true };
    if (loaded && loaded.ids === ids && loaded.epoch === dataEpoch) {
      const out: ItemWithTags[] = [];
      for (let i = 0; i < ids.length; i += 1) {
        const id = ids[i];
        const fresh = view.getFresh ? view.getFresh(id) : undefined;
        const item = fresh ?? loaded.byId.get(id);
        if (item) out.push(item);
      }
      return { items: out, settled: true };
    }
    const out: ItemWithTags[] = [];
    for (let i = 0; i < ids.length; i += 1) {
      const id = ids[i];
      const item = view.get(id) ?? loaded?.byId.get(id);
      if (item) out.push(item);
    }
    return { items: out, settled: false };
  }, [sync, loaded, ids, view, dataEpoch]);
}

/** 单个对象（编辑弹窗目标等）；id 为 null 时 undefined。 */
export function useLoadedItem(view: ItemView, id: number | null, dataEpoch: number): ItemWithTags | undefined {
  return useLoadedItemState(view, id, dataEpoch).item;
}

export function useLoadedItemState(
  view: ItemView,
  id: number | null,
  dataEpoch: number,
): { item: ItemWithTags | undefined; settled: boolean } {
  const ids = useMemo(() => (id === null ? [] : [id]), [id]);
  const { items, settled } = useLoadedItemsState(view, ids, dataEpoch);
  return { item: items[0], settled };
}
