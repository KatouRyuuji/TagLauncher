// ============================================================================
// hooks/useCabinets.ts — 文件柜数据管理 Hook
// ============================================================================
// 封装文件柜的 CRUD 操作，每次操作后自动刷新文件柜列表。
// 文件柜数据存储在 Zustand Store 中，供 Sidebar 和右键菜单使用。
// ============================================================================

import { onExternalDataChanged } from "../lib/dataSync";
import { useEffect, useCallback } from "react";
import { useAppStore } from "../stores/appStore";
import * as db from "../lib/db";
import { CABINETS_REFRESH_EVENT } from "./useItems";
import { notifyCabinetsChanged } from "../lib/modApi";
import { compareNames } from "../lib/itemQuery";
import { applySortOrder, compareSortOrder } from "../lib/sidebarOrder";
import { persistPickedThemeColor } from "../lib/persistThemeColor";
import { showToast } from "../lib/toast";
import type { Cabinet } from "../types";

/** 手动顺序在前、名称次之，与后端 get_cabinets 的返回顺序一致 */
function sortCabinets(list: Cabinet[]): Cabinet[] {
  return [...list].sort((a, b) => compareSortOrder(a, b) || compareNames(a.name, b.name));
}

export function useCabinets() {
  const setCabinets = useAppStore((state) => state.setCabinets);

  /** 从后端加载所有文件柜并写入 Store */
  const loadCabinets = useCallback(async () => {
    try {
      const data = await db.getCabinets();
      setCabinets(data);
      notifyCabinetsChanged(data);
    } catch (e) {
      console.error("Failed to load cabinets:", e);
      // 后端故障不得静默呈现为「暂无文件柜」假象（对齐 useItems 的错误提示范式）
      showToast(`加载文件柜列表失败：${e instanceof Error ? e.message : String(e)}`, "error");
    } finally {
      // 与 setCabinets 同一轮提交：柜视图据此把「空列表→首份快照」当成水合，而不是树被用户改了。
      useAppStore.setState({ cabinetsHydrated: true });
    }
  }, [setCabinets]);

  // 初始加载
  useEffect(() => {
    loadCabinets();
  }, [loadCabinets]);

  // 关联文件夹的状态（离线 / 不存在 / 超出上限）随后台同步与对账变化，事件到达时重读
  useEffect(() => {
    let cancelled = false;
    const stops: Array<() => void> = [];
    void import("@tauri-apps/api/event")
      .then(({ listen }) => Promise.all([
        listen("folder-watch-imported", () => { if (!cancelled) void loadCabinets(); }),
        listen("items-reconciled", () => { if (!cancelled) void loadCabinets(); }),
      ]))
      .then((handles) => {
        if (cancelled) handles.forEach((stop) => stop());
        else stops.push(...handles);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      stops.forEach((stop) => stop());
    };
  }, [loadCabinets]);

  // 外部进程写库（tl 建柜/入柜等）以及应用内文件夹改名/重绑/找回联动刷新
  useEffect(() => onExternalDataChanged(() => { void loadCabinets(); }), [loadCabinets]);
  useEffect(() => {
    const handler = () => { void loadCabinets(); };
    window.addEventListener(CABINETS_REFRESH_EVENT, handler);
    return () => window.removeEventListener(CABINETS_REFRESH_EVENT, handler);
  }, [loadCabinets]);

  /** 新建文件柜 */
  const addCabinet = useCallback(async (name: string, color: string) => {
    const cab = await db.addCabinet(name, color);
    const snapped = await persistPickedThemeColor("cabinets", cab.id, cab.color);
    const stored = snapped === cab.color ? cab : { ...cab, color: snapped };
    if (snapped !== cab.color) {
      await db.updateCabinet(cab.id, cab.name, snapped);
    }
    // 局部更新：把后端返回的文件柜追加进 store 并重排
    const next = sortCabinets([...useAppStore.getState().cabinets, stored]);
    setCabinets(next);
    notifyCabinetsChanged(next);
    return stored;
  }, [setCabinets]);

  /** 更新文件柜名称和颜色 */
  const updateCabinet = useCallback(async (id: number, name: string, color: string) => {
    const snapped = await persistPickedThemeColor("cabinets", id, color);
    await db.updateCabinet(id, name, snapped);
    // 局部更新：按 id 替换后重新排序（保留 created_at）
    const next = sortCabinets(
      useAppStore.getState().cabinets.map((c) => (c.id === id ? { ...c, name, color: snapped } : c)),
    );
    setCabinets(next);
    notifyCabinetsChanged(next);
  }, [setCabinets]);

  /** 删除文件柜（关联的 cabinet_items 记录会级联删除；子柜上移一级，与后端一致） */
  const removeCabinet = useCallback(async (id: number) => {
    await db.removeCabinet(id);
    // 局部更新：按 id 过滤，并把它的子柜挂到它的父柜
    const current = useAppStore.getState().cabinets;
    const removed = current.find((c) => c.id === id);
    const next = current
      .filter((c) => c.id !== id)
      .map((c) => (c.parent_id === id ? { ...c, parent_id: removed?.parent_id ?? null } : c));
    setCabinets(next);
    notifyCabinetsChanged(next);
    // 若删除的是当前选中文件柜，清除选中状态避免幽灵筛选
    if (useAppStore.getState().selectedCabinetId === id) {
      useAppStore.getState().setSelectedCabinetId(null);
    }
  }, [setCabinets]);

  /** 关联或解除磁盘文件夹，随后重读文件柜（含关联状态）并重置过期的子目录浏览位置 */
  const setCabinetFolder = useCallback(async (id: number, folder: string | null) => {
    await db.setCabinetFolder(id, folder);
    if (useAppStore.getState().selectedCabinetId === id) {
      useAppStore.getState().setCabinetDir(null);
    }
    await loadCabinets();
  }, [loadCabinets]);

  /** 设置父柜（null 移到顶层）；成功后局部更新，成员计数随之变化 */
  const setCabinetParent = useCallback(async (id: number, parentId: number | null) => {
    await db.setCabinetParent(id, parentId);
    const next = useAppStore.getState().cabinets.map((c) => (c.id === id ? { ...c, parent_id: parentId } : c));
    setCabinets(next);
    notifyCabinetsChanged(next);
  }, [setCabinets]);

  /** 按给定 id 顺序写入侧栏手动顺序 */
  const reorderCabinets = useCallback(async (ids: number[]) => {
    await db.reorderCabinets(ids);
    const next = applySortOrder(useAppStore.getState().cabinets, ids);
    setCabinets(next);
    notifyCabinetsChanged(next);
  }, [setCabinets]);

  return { refresh: loadCabinets, addCabinet, updateCabinet, removeCabinet, setCabinetFolder, setCabinetParent, reorderCabinets };
}
