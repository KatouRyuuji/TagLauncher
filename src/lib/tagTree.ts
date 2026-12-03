// ============================================================================
// lib/tagTree.ts — 侧栏标签 DAG 展平（最多两级浅缩进）
// ============================================================================
// 把多继承 DAG 收成侧栏行序：根按调用方 order 排，子紧跟父，深度封顶 2。
// 默认按「完整路径出现」重复列出多父标签（A→C←B 展开后两支都显示 C）。
// 打标器 / 关系编辑器传 uniqueIds，保持「每个 tag id 一行」，避免把选择面扩成路径。
// 筛选闭包仍由 filterItemsByTags / buildDescendantsMap 负责；计数、选标签仍按 tag id。
// ============================================================================

import type { TagRelation } from "../types";
import { buildChildrenMap, buildParentsMap } from "./tagGraph";

export interface TagTreeRow<T extends { id: number }> {
  tag: T;
  depth: 0 | 1 | 2;
  hasChildren: boolean;
  /** 本行所在的父标签；根为 null */
  parentId: number | null;
  /** 本行出现身份：根到此节点的 tag id 路径，用于折叠与 React key，避免 parentId+tagId 碰撞 */
  pathKey: string;
}

export interface FlattenTagTreeOptions {
  /**
   * true：每个 tag id 只出现一次（首个遇到的父下），供打标器 / 关系编辑器。
   * false（默认）：多父按路径重复列出，供侧栏。
   */
  uniqueIds?: boolean;
}

/**
 * 把标签 DAG 展平成侧栏行序：根（无父）按 order 排，子紧跟父后面缩进一级，最多两级（更深的压到 depth 2）。
 * 默认多父标签在每个父下各出现一次；环用当前路径防死循环。同一层内用调用方给的 order。
 */
export function flattenTagTree<T extends { id: number }>(
  tags: T[],
  relations: TagRelation[],
  order: (a: T, b: T) => number,
  options: FlattenTagTreeOptions = {},
): TagTreeRow<T>[] {
  if (tags.length === 0) return [];

  const uniqueIds = options.uniqueIds === true;
  const byId = new Map<number, T>();
  for (let i = 0; i < tags.length; i++) {
    const tag = tags[i];
    if (!byId.has(tag.id)) byId.set(tag.id, tag);
  }

  // 全局仅对全部标签排一次名次（O(V log V) 次 Intl.Collator 调用），
  // 后续根列表与任意父节点的子列表均按预计算整数名次比较，彻底避免多父 DAG 重复调用 Collator。
  const sortedAll = Array.from(byId.values()).sort(order);
  const rankById = new Map<number, number>();
  for (let i = 0; i < sortedAll.length; i++) {
    rankById.set(sortedAll[i].id, i);
  }
  const byRank = (a: T, b: T): number => (rankById.get(a.id)! - rankById.get(b.id)!);

  if (relations.length === 0) {
    const flatRows: TagTreeRow<T>[] = new Array(sortedAll.length);
    for (let i = 0; i < sortedAll.length; i++) {
      const tag = sortedAll[i];
      flatRows[i] = { tag, depth: 0, hasChildren: false, parentId: null, pathKey: String(tag.id) };
    }
    return flatRows;
  }

  const childrenMap = buildChildrenMap(relations);
  const parentsMap = buildParentsMap(relations);

  // 每个父节点的去重可见子数组只构建并按整数名次排序一次
  const sortedChildrenCache = new Map<number, T[]>();
  const getVisibleChildren = (id: number): T[] => {
    const cached = sortedChildrenCache.get(id);
    if (cached !== undefined) return cached;
    const childIds = childrenMap.get(id);
    if (!childIds || childIds.length === 0) {
      sortedChildrenCache.set(id, []);
      return [];
    }
    const children: T[] = [];
    if (childIds.length === 1) {
      const child = byId.get(childIds[0]);
      if (child) children.push(child);
    } else {
      const seen = new Set<number>();
      for (let i = 0; i < childIds.length; i++) {
        const cid = childIds[i];
        if (seen.has(cid)) continue;
        seen.add(cid);
        const child = byId.get(cid);
        if (child) children.push(child);
      }
      if (children.length > 1) children.sort(byRank);
    }
    sortedChildrenCache.set(id, children);
    return children;
  };

  // sortedAll 已按全局 order 排好，直接按序提取根节点无需二次排序
  const roots: T[] = [];
  for (let i = 0; i < sortedAll.length; i++) {
    const tag = sortedAll[i];
    const parents = parentsMap.get(tag.id);
    if (!parents || parents.length === 0) {
      roots.push(tag);
      continue;
    }
    let hasVisibleParent = false;
    for (let j = 0; j < parents.length; j++) {
      if (byId.has(parents[j])) {
        hasVisibleParent = true;
        break;
      }
    }
    if (!hasVisibleParent) roots.push(tag);
  }

  const visitedIds = new Set<number>();
  const activePath = new Set<number>();
  const rows: TagTreeRow<T>[] = [];

  const walk = (tag: T, depth: 0 | 1 | 2, parentId: number | null, prefix: string): void => {
    if (activePath.has(tag.id)) return;
    if (uniqueIds && visitedIds.has(tag.id)) return;
    const pathKey = prefix === "" ? String(tag.id) : `${prefix}/${tag.id}`;
    visitedIds.add(tag.id);

    const children = getVisibleChildren(tag.id);
    rows.push({ tag, depth, hasChildren: children.length > 0, parentId, pathKey });
    if (children.length === 0) return;

    const nextDepth: 0 | 1 | 2 = depth === 0 ? 1 : 2;
    activePath.add(tag.id);
    for (let i = 0; i < children.length; i++) {
      walk(children[i], nextDepth, tag.id, pathKey);
    }
    activePath.delete(tag.id);
  };

  for (let i = 0; i < roots.length; i++) {
    walk(roots[i], 0, null, "");
  }

  // 环或异常数据可能没有「无父根」；尚未出现过的节点仍按 order 以根列出，避免侧栏丢行
  if (visitedIds.size < sortedAll.length) {
    for (let i = 0; i < sortedAll.length; i++) {
      const tag = sortedAll[i];
      if (!visitedIds.has(tag.id)) walk(tag, 0, null, "");
    }
  }

  return rows;
}

/**
 * 按路径折叠：折起 A 不影响 B 路径上的同一子标签。
 * 利用深度优先前序排列的局部性维护当前激活折叠前缀 `activeHiddenPrefix`，
 * 既实现 O(N) 零切片线性过滤，也彻底修复 depth 封顶为 2 后折叠深层父节点无法隐藏第 4 层及以上后代的缺陷。
 */
export function filterCollapsedTagRows<T extends { id: number }>(
  rows: TagTreeRow<T>[],
  collapsedPathKeys: ReadonlySet<string>,
): TagTreeRow<T>[] {
  if (collapsedPathKeys.size === 0) return rows;
  const visible: TagTreeRow<T>[] = [];
  let activeHiddenPrefix: string | null = null;
  for (let i = 0; i < rows.length; i++) {
    const row = rows[i];
    if (activeHiddenPrefix !== null) {
      if (row.pathKey.startsWith(activeHiddenPrefix)) {
        continue;
      }
      activeHiddenPrefix = null;
    }
    visible.push(row);
    if (row.hasChildren && collapsedPathKeys.has(row.pathKey)) {
      activeHiddenPrefix = `${row.pathKey}/`;
    }
  }
  return visible;
}
