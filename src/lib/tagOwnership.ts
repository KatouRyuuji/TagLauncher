// ============================================================================
// lib/tagOwnership.ts — 选中对象对某个标签的拥有计数
// ============================================================================
// 批量「加入 / 移除标签」菜单要区分：全部已有（实心勾）、部分已有（k/N）、都没有（空）。
// selectedItemIds 在 App 本地 state，不在 Zustand；本函数只吃已经解析好的选中对象。
// 对中大型选中集按数组引用用 WeakMap 缓存一次单趟汇总表，避免 80+ 标签菜单每次重绘/过滤重跑 N×M 循环。
// ============================================================================

export interface TagOwnership {
  have: number;
  total: number;
}

export interface TaggableItem {
  tags: Array<{ id: number }>;
}

const ownershipCache = new WeakMap<readonly TaggableItem[], Map<number, number>>();

function buildOwnershipMap(selectedItems: readonly TaggableItem[]): Map<number, number> {
  const cached = ownershipCache.get(selectedItems);
  if (cached) return cached;
  const counts = new Map<number, number>();
  for (let i = 0; i < selectedItems.length; i += 1) {
    const tags = selectedItems[i].tags;
    for (let j = 0; j < tags.length; j += 1) {
      const id = tags[j].id;
      counts.set(id, (counts.get(id) ?? 0) + 1);
    }
  }
  ownershipCache.set(selectedItems, counts);
  return counts;
}

/** 选中对象里有多少个已经挂着 tagId。total = 选中数；都没有则 have = 0。 */
export function summarizeTagOwnership(selectedItems: TaggableItem[], tagId: number): TagOwnership {
  const total = selectedItems.length;
  if (total === 0) return { have: 0, total: 0 };
  if (total >= 16) {
    const counts = buildOwnershipMap(selectedItems);
    return { have: counts.get(tagId) ?? 0, total };
  }
  let have = 0;
  for (const item of selectedItems) {
    if (item.tags.some((tag) => tag.id === tagId)) have += 1;
  }
  return { have, total };
}
