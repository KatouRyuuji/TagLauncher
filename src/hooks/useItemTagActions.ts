// ============================================================================
// hooks/useItemTagActions.ts — 单对象标签动作
// ============================================================================
// 承载"对单个对象增删标签 / 新建并追加标签 / 清除当前筛选归类"四类动作。
// 新建标签的重名查找直接读 store 最新态（大小写不敏感匹配，与 AI 打标路径一致），
// 回调仅依赖稳定的原语，引用稳定，避免击穿下游 viewProps memo。
// 从 App.tsx 抽离，行为完全保持一致。
// ============================================================================

import { useCallback } from "react";
import { useAppStore } from "../stores/appStore";
import { itemDisplayName } from "../lib/itemDisplay";
import { pickRandomTagColor } from "../lib/tagColors";
import { showToast } from "../lib/toast";
import type { ItemWithTags, Tag } from "../types";

interface UseItemTagActionsParams {
  /** 按 ID 取对象（缓存优先，缺的向后端取；分页视图下选中集可能含未缓存对象） */
  loadItems: (itemIds: readonly number[]) => Promise<ItemWithTags[]>;
  setItemTags: (itemId: number, tagIds: number[]) => Promise<void>;
  setManyItemTags: (changes: Array<{ itemId: number; tagIds: number[] }>) => Promise<void>;
  addTag: (name: string, color: string) => Promise<Tag>;
  removeItemFromCabinet: (cabinetId: number, itemId: number) => Promise<void>;
  removeItemsFromCabinet: (cabinetId: number, itemIds: number[]) => Promise<void>;
}

export interface UseItemTagActionsResult {
  addTagToItem: (itemId: number, tagId: number) => Promise<void>;
  removeTagFromItem: (itemId: number, tagId: number) => Promise<void>;
  addNewTagToItem: (itemId: number, tagName: string, baseTagIds?: number[]) => Promise<{ tagIds: number[]; createdTagId?: number }>;
  clearCurrentFilter: (itemId: number) => Promise<void>;
  /** 批量清除当前筛选归类（整组拖拽落点用）：标签筛选走一次 setManyItemTags，柜筛选走一次 removeItemsFromCabinet */
  clearCurrentFilterForItems: (itemIds: number[]) => Promise<void>;
}

export function useItemTagActions({
  loadItems,
  setItemTags,
  setManyItemTags,
  addTag,
  removeItemFromCabinet,
  removeItemsFromCabinet,
}: UseItemTagActionsParams): UseItemTagActionsResult {
  const selectedTagIds = useAppStore((state) => state.selectedTagIds);
  const selectedCabinetId = useAppStore((state) => state.selectedCabinetId);

  const addTagToItem = useCallback(
    async (itemId: number, tagId: number) => {
      const [item] = await loadItems([itemId]);
      if (!item) return;

      const existing = item.tags.map((t) => t.id);
      if (existing.includes(tagId)) {
        // 拖到已有该标签的对象：原本静默无效，给出 info 反馈
        const tagName = useAppStore.getState().tags.find((t) => t.id === tagId)?.name;
        showToast(tagName ? `「${itemDisplayName(item)}」已有「${tagName}」标签` : "该对象已有此标签", "info");
        return;
      }

      await setItemTags(itemId, [...existing, tagId]);
    },
    [loadItems, setItemTags],
  );

  const removeTagFromItem = useCallback(
    async (itemId: number, tagId: number) => {
      const [item] = await loadItems([itemId]);
      if (!item) return;

      await setItemTags(
        itemId,
        item.tags.filter((t) => t.id !== tagId).map((t) => t.id),
      );
    },
    [loadItems, setItemTags],
  );

  // 新建（或复用同名）标签并把它并入 baseTagIds，返回合并后的 id 列表——
  // 仅创建 Tag 记录、不立即写入对象标签。调用方（标签编辑器）负责在「保存」时统一落库，
  // 避免"新建标签即刻应用、点取消却已生效"的不一致。
  const addNewTagToItem = useCallback(
    async (itemId: number, tagName: string, baseTagIds?: number[]): Promise<{ tagIds: number[]; createdTagId?: number }> => {
      const normalizedName = tagName.trim();
      if (!normalizedName) {
        return { tagIds: baseTagIds ?? [] };
      }

      // 大小写不敏感复用：与 AI 打标路径（useAiTagOrchestration.ensureTagByName）一致——
      // DB 的 tags.name UNIQUE 是 BINARY 大小写敏感，精确匹配会造出 "Dev"/"dev" 并存标签。
      const existingTag = useAppStore
        .getState()
        .tags.find((t) => t.name.toLowerCase() === normalizedName.toLowerCase());
      let tagId: number;
      let createdTagId: number | undefined;

      if (existingTag) {
        tagId = existingTag.id;
      } else {
        const newTag = await addTag(normalizedName, pickRandomTagColor());
        tagId = newTag.id;
        createdTagId = newTag.id;
      }

      let sourceTagIds = baseTagIds;
      if (sourceTagIds === undefined) {
        const [item] = await loadItems([itemId]);
        sourceTagIds = item ? item.tags.map((t) => t.id) : [];
      }
      return { tagIds: Array.from(new Set([...sourceTagIds, tagId])), createdTagId };
    },
    [addTag, loadItems],
  );

  const clearCurrentFilter = useCallback(
    async (itemId: number) => {
      const [item] = await loadItems([itemId]);
      if (!item) return;

      if (selectedTagIds.length > 0) {
        const activeTagIds = new Set(selectedTagIds);
        const nextTagIds = item.tags
          .filter((tag) => !activeTagIds.has(tag.id))
          .map((tag) => tag.id);
        if (nextTagIds.length !== item.tags.length) {
          await setItemTags(itemId, nextTagIds);
        }
        return;
      }

      if (selectedCabinetId !== null) {
        await removeItemFromCabinet(selectedCabinetId, itemId);
      }
    },
    [loadItems, removeItemFromCabinet, selectedCabinetId, selectedTagIds, setItemTags],
  );

  const clearCurrentFilterForItems = useCallback(
    async (itemIds: number[]) => {
      if (itemIds.length === 0) return;

      if (selectedTagIds.length > 0) {
        const activeTagIds = new Set(selectedTagIds);
        const changes: Array<{ itemId: number; tagIds: number[] }> = [];
        for (const item of await loadItems(itemIds)) {
          const itemId = item.id;
          const nextTagIds = item.tags
            .filter((tag) => !activeTagIds.has(tag.id))
            .map((tag) => tag.id);
          if (nextTagIds.length !== item.tags.length) {
            changes.push({ itemId, tagIds: nextTagIds });
          }
        }
        if (changes.length > 0) {
          await setManyItemTags(changes);
        }
        return;
      }

      if (selectedCabinetId !== null) {
        await removeItemsFromCabinet(selectedCabinetId, itemIds);
      }
    },
    [loadItems, removeItemsFromCabinet, selectedCabinetId, selectedTagIds, setManyItemTags],
  );

  return { addTagToItem, removeTagFromItem, addNewTagToItem, clearCurrentFilter, clearCurrentFilterForItems };
}
