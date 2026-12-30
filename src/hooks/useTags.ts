// ============================================================================
// hooks/useTags.ts — 标签数据管理 Hook
// ============================================================================
// 封装标签的 CRUD 操作，每次操作后自动刷新标签列表。
// 标签数据存储在 Zustand Store 中，供 Sidebar、SearchBar 等组件使用。
// ============================================================================

import { onExternalDataChanged, onWindowDataWritten } from "../lib/dataSync";
import { useState, useEffect, useCallback } from "react";
import { useAppStore } from "../stores/appStore";
import * as db from "../lib/db";
import { notifyTagsChanged } from "../lib/modApi";
import { compareNames } from "../lib/itemQuery";
import { applySortOrder, compareSortOrder } from "../lib/sidebarOrder";
import { persistPickedThemeColor } from "../lib/persistThemeColor";
import { showToast } from "../lib/toast";
import type { Tag } from "../types";

/** 标签改名/删除事件：useItems 监听后刷新对象列表，避免卡片标签 pill 残留旧值。 */
export const TAGS_WRITTEN_EVENT = "taglauncher-tags-written";

/** 手动顺序在前、名称次之，与后端 get_tags 的返回顺序一致 */
function sortTags(list: Tag[]): Tag[] {
  return [...list].sort((a, b) => compareSortOrder(a, b) || compareNames(a.name, b.name));
}

export function useTags() {
  const tags = useAppStore((state) => state.tags);
  const setTags = useAppStore((state) => state.setTags);
  const [loading, setLoading] = useState(true);

  /** 从后端加载所有标签并写入 Store */
  const refresh = useCallback(async (opts?: { silent?: boolean }) => {
    // silent：外部写入触发的后台同步不切 loading（避免标签区闪烁）
    if (!opts?.silent) setLoading(true);
    try {
      const data = await db.getTags();
      setTags(data);
      notifyTagsChanged(data);
    } catch (e) {
      console.error("Failed to load tags:", e);
      // 后端故障不得静默呈现为「暂无标签」假象（对齐 useItems 的错误提示范式）
      showToast(`加载标签失败：${e instanceof Error ? e.message : String(e)}`, "error");
    } finally {
      setLoading(false);
    }
  }, [setTags]);

  // 初始加载
  useEffect(() => {
    refresh();
  }, [refresh]);

  // 外部进程写库（tl 建标签/改名等）
  useEffect(() => onExternalDataChanged(() => { void refresh({ silent: true }); }), [refresh]);
  // 快速搜索窗新建了标签
  useEffect(() => onWindowDataWritten("main", ({ tagsChanged }) => {
    if (tagsChanged) void refresh({ silent: true });
  }), [refresh]);

  // 以下 CRUD 用 useCallback 保持引用稳定（仅依赖稳定的 setTags），
  // 避免向下传递时（如 App 的 handleAddNewTagToItem → viewProps）引发整列表重渲染。
  // 内部均以 useAppStore.getState() 读取最新 tags，无过期闭包风险。

  /** 新建标签，返回创建的 Tag 对象（含自增 ID） */
  const addTag = useCallback(async (name: string, color: string) => {
    const tag = await db.addTag(name, color);
    const snapped = await persistPickedThemeColor("tags", tag.id, tag.color);
    const stored = snapped === tag.color ? tag : { ...tag, color: snapped };
    if (snapped !== tag.color) {
      await db.updateTag(tag.id, tag.name, snapped);
    }
    // 局部更新：把后端返回的 tag 追加进 store 并重排
    const next = sortTags([...useAppStore.getState().tags, stored]);
    setTags(next);
    notifyTagsChanged(next);
    return stored;
  }, [setTags]);

  /** 更新标签名称和颜色 */
  const updateTag = useCallback(async (id: number, name: string, color: string) => {
    const snapped = await persistPickedThemeColor("tags", id, color);
    await db.updateTag(id, name, snapped);
    // 局部更新：按 id 替换后重新排序
    const next = sortTags(
      useAppStore.getState().tags.map((t) => (t.id === id ? { ...t, name, color: snapped } : t)),
    );
    setTags(next);
    notifyTagsChanged(next);
    // 对象卡片 pill 渲染自 item.tags：通知 useItems 刷新对象，避免幽灵标签
    window.dispatchEvent(new Event(TAGS_WRITTEN_EVENT));
  }, [setTags]);

  /** 删除标签（关联的 item_tags 记录会级联删除） */
  const removeTag = useCallback(async (id: number) => {
    await db.removeTag(id);
    // 局部更新：按 id 过滤
    const next = useAppStore.getState().tags.filter((t) => t.id !== id);
    setTags(next);
    notifyTagsChanged(next);
    // 若删除的标签在筛选（正选/反选）中，直接从对应列表剔除，避免删掉最后一个正选标签时误把反选标签一并清空
    const { selectedTagIds, excludedTagIds } = useAppStore.getState();
    const nextSelected = selectedTagIds.includes(id)
      ? selectedTagIds.filter((tagId) => tagId !== id)
      : selectedTagIds;
    const nextExcluded = excludedTagIds.includes(id)
      ? excludedTagIds.filter((tagId) => tagId !== id)
      : excludedTagIds;
    if (nextSelected !== selectedTagIds || nextExcluded !== excludedTagIds) {
      useAppStore.setState({ selectedTagIds: nextSelected, excludedTagIds: nextExcluded });
    }
    // 级联删除后对象卡片仍持有旧 item.tags：通知 useItems 刷新
    window.dispatchEvent(new Event(TAGS_WRITTEN_EVENT));
  }, [setTags]);

  /** 按给定 id 顺序写入侧栏手动顺序 */
  const reorderTags = useCallback(async (ids: number[]) => {
    await db.reorderTags(ids);
    const next = applySortOrder(useAppStore.getState().tags, ids);
    setTags(next);
    notifyTagsChanged(next);
  }, [setTags]);

  return { tags, loading, refresh, addTag, updateTag, removeTag, reorderTags };
}
