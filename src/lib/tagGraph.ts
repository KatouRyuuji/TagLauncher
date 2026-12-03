// ============================================================================
// lib/tagGraph.ts — 标签 DAG（图状层级）计算工具
// ============================================================================
// 标签是集合，父标签是子标签的超集，可多继承（一个标签可有多个父）。
// 这里提供：邻接表构建、后代闭包（用于按父标签并入后代对象筛选）、分层布局（用于关系图视图）。
// 后端已保证关系无环，这里的递归仍带访问栈兜底以防御异常数据。
// ============================================================================

import type { TagRelation } from "../types";

/** 父 → 直接子 邻接表 */
export function buildChildrenMap(relations: readonly TagRelation[]): Map<number, number[]> {
  const map = new Map<number, number[]>();
  for (let i = 0; i < relations.length; i++) {
    const { parentId, childId } = relations[i];
    const arr = map.get(parentId);
    if (arr) arr.push(childId);
    else map.set(parentId, [childId]);
  }
  return map;
}

/** 子 → 直接父 邻接表 */
export function buildParentsMap(relations: readonly TagRelation[]): Map<number, number[]> {
  const map = new Map<number, number[]>();
  for (let i = 0; i < relations.length; i++) {
    const { parentId, childId } = relations[i];
    const arr = map.get(childId);
    if (arr) arr.push(parentId);
    else map.set(childId, [parentId]);
  }
  return map;
}

/** 单源逆向可达祖先（不含自身），供关系编辑器防环过滤在 O(V+E) 内完成 */
export function ancestorsOf(tagId: number, relations: readonly TagRelation[]): Set<number> {
  const parents = buildParentsMap(relations);
  const out = new Set<number>();
  const stack = [...(parents.get(tagId) ?? [])];
  while (stack.length > 0) {
    const id = stack.pop()!;
    if (id === tagId || out.has(id)) continue;
    out.add(id);
    const next = parents.get(id);
    if (next) {
      for (let i = 0; i < next.length; i++) stack.push(next[i]);
    }
  }
  return out;
}

/**
 * 为每个出现在关系中的标签计算「自身 + 所有后代」闭包集合。
 * 用于按父标签筛选时并入后代对象。未出现在任何关系里的标签由调用方回退为 {自身}。
 */
export function buildDescendantsMap(relations: readonly TagRelation[]): Map<number, Set<number>> {
  const children = buildChildrenMap(relations);
  const cache = new Map<number, Set<number>>();
  const stack = new Set<number>();

  const collect = (id: number): Set<number> => {
    const cached = cache.get(id);
    if (cached) return cached;
    // 环兜底：当前访问路径上再次遇到自身，返回 {自身} 但不写缓存，
    // 避免把"因成环而提前截断的不完整后代集"污染进缓存（后端已保证无环，仅防御）。
    if (stack.has(id)) return new Set<number>([id]);

    const result = new Set<number>([id]);
    stack.add(id);
    const kids = children.get(id);
    if (kids) {
      for (let i = 0; i < kids.length; i++) {
        for (const d of collect(kids[i])) result.add(d);
      }
    }
    stack.delete(id);
    cache.set(id, result);
    return result;
  };

  for (let i = 0; i < relations.length; i++) {
    const { parentId, childId } = relations[i];
    if (!cache.has(parentId)) collect(parentId);
    if (!cache.has(childId)) collect(childId);
  }
  return cache;
}

/**
 * 对 DAG 分层结果做层内 barycenter（重心）排序，减少层间连边交叉。
 * 保持层级不变，只重排每层内节点的水平顺序。
 * 算法：多轮自上而下 + 自下而上迭代，每轮按相邻层邻居的平均索引计算重心，
 * 重心小的排在左侧。重心相同时保持输入顺序（稳定）。
 */
export function orderLayersByBarycenter(
  layers: number[][],
  relations: TagRelation[],
  iterations = 3,
): number[][] {
  if (layers.length === 0) return [];
  const parents = buildParentsMap(relations);
  const children = buildChildrenMap(relations);

  // 深拷贝，避免 mutate 输入；同时检测是否可走紧凑正整数 TypedArray 快速路径
  let maxId = 0;
  let denseOk = true;
  let maxLayerLen = 0;
  const ordered: number[][] = new Array(layers.length);
  for (let i = 0; i < layers.length; i++) {
    const src = layers[i];
    const copy = src.slice();
    ordered[i] = copy;
    if (copy.length > maxLayerLen) maxLayerLen = copy.length;
    for (let j = 0; j < copy.length; j++) {
      const id = copy[j];
      if (id < 0 || !Number.isInteger(id)) denseOk = false;
      else if (id > maxId) maxId = id;
    }
  }
  if (maxId > 131072) denseOk = false;

  const baryBuf = new Float64Array(maxLayerLen);
  const idxBuf = new Int32Array(maxLayerLen);
  const scratchLayer: number[] = new Array(maxLayerLen);

  if (denseOk) {
    const posArr = new Int32Array(maxId + 1).fill(-1);
    for (let i = 0; i < ordered.length; i++) {
      const layer = ordered[i];
      for (let j = 0; j < layer.length; j++) posArr[layer[j]] = j;
    }

    const sortLayerDense = (layer: number[], adj: Map<number, number[]>) => {
      const len = layer.length;
      if (len <= 1) return;
      for (let k = 0; k < len; k++) {
        idxBuf[k] = k;
        const neighbors = adj.get(layer[k]);
        if (!neighbors || neighbors.length === 0) {
          baryBuf[k] = -1;
          continue;
        }
        let sum = 0;
        let count = 0;
        for (let m = 0; m < neighbors.length; m++) {
          const nid = neighbors[m];
          const pos = nid >= 0 && nid <= maxId ? posArr[nid] : -1;
          if (pos >= 0) {
            sum += pos;
            count++;
          }
        }
        baryBuf[k] = count === 0 ? -1 : sum / count;
      }
      // TypedArray.sort 默认按数值排，利用重心值相等时回退原索引 ia - ib 严格保证稳定排序
      idxBuf.subarray(0, len).sort((ia, ib) => {
        const diff = baryBuf[ia] - baryBuf[ib];
        return diff !== 0 ? diff : ia - ib;
      });
      for (let k = 0; k < len; k++) scratchLayer[k] = layer[idxBuf[k]];
      for (let k = 0; k < len; k++) {
        const id = scratchLayer[k];
        layer[k] = id;
        posArr[id] = k;
      }
    };

    for (let iter = 0; iter < iterations; iter++) {
      for (let i = 1; i < ordered.length; i++) sortLayerDense(ordered[i], parents);
      for (let i = ordered.length - 2; i >= 0; i--) sortLayerDense(ordered[i], children);
    }
    return ordered;
  }

  // 稀疏/负 ID 回退路径
  const posOf = new Map<number, number>();
  for (let i = 0; i < ordered.length; i++) {
    const layer = ordered[i];
    for (let j = 0; j < layer.length; j++) posOf.set(layer[j], j);
  }
  const sortLayerMap = (layer: number[], adj: Map<number, number[]>) => {
    const len = layer.length;
    if (len <= 1) return;
    for (let k = 0; k < len; k++) {
      idxBuf[k] = k;
      const neighbors = adj.get(layer[k]);
      if (!neighbors || neighbors.length === 0) {
        baryBuf[k] = -1;
        continue;
      }
      let sum = 0;
      let count = 0;
      for (let m = 0; m < neighbors.length; m++) {
        const pos = posOf.get(neighbors[m]);
        if (pos !== undefined && pos >= 0) {
          sum += pos;
          count++;
        }
      }
      baryBuf[k] = count === 0 ? -1 : sum / count;
    }
    idxBuf.subarray(0, len).sort((ia, ib) => {
      const diff = baryBuf[ia] - baryBuf[ib];
      return diff !== 0 ? diff : ia - ib;
    });
    for (let k = 0; k < len; k++) scratchLayer[k] = layer[idxBuf[k]];
    for (let k = 0; k < len; k++) {
      const id = scratchLayer[k];
      layer[k] = id;
      posOf.set(id, k);
    }
  };

  for (let iter = 0; iter < iterations; iter++) {
    for (let i = 1; i < ordered.length; i++) sortLayerMap(ordered[i], parents);
    for (let i = ordered.length - 2; i >= 0; i--) sortLayerMap(ordered[i], children);
  }

  return ordered;
}
// ── 图谱空态语义 ────────────────────────────────────────────────────────────
// 「没有标签」和「有标签但没建过关系」是两种语义不同的空态：
//   no-tags      — 图谱无从谈起，引导先创建标签；
//   no-relations — 节点可以画但没有层级信息，引导到「标签关系」建立父子关系；
//   null         — 有节点也有边，正常渲染图谱。

export type TagGraphEmptyState = "no-tags" | "no-relations" | null;

/** 根据标签数与（端点均存在的）关系数解析图谱空态语义。 */
export function resolveTagGraphEmptyState(tagCount: number, relationCount: number): TagGraphEmptyState {
  if (tagCount <= 0) return "no-tags";
  if (relationCount <= 0) return "no-relations";
  return null;
}

/**
 * 图谱打开时的默认选中：直接子节点最多的标签。
 * 只统计两端都在 tagIds 内的关系（与视图里的 validRelations 一致）；
 * 平局取 id 较小者；没有任何可用关系时返回 null。
 */
export function pickDefaultGraphNode(tagIds: number[], relations: TagRelation[]): number | null {
  if (tagIds.length === 0 || relations.length === 0) return null;

  const allowed = new Set(tagIds);
  const childCount = new Map<number, number>();
  for (let i = 0; i < relations.length; i++) {
    const { parentId, childId } = relations[i];
    if (!allowed.has(parentId) || !allowed.has(childId)) continue;
    childCount.set(parentId, (childCount.get(parentId) ?? 0) + 1);
  }

  let bestId: number | null = null;
  let bestCount = 0;
  for (const [id, count] of childCount) {
    if (count > bestCount || (count === bestCount && count > 0 && (bestId === null || id < bestId))) {
      bestId = id;
      bestCount = count;
    }
  }
  return bestCount > 0 ? bestId : null;
}

export function computeLayers(nodeIds: number[], relations: TagRelation[]): Map<number, number> {
  const parents = buildParentsMap(relations);
  const layer = new Map<number, number>();
  const visiting = new Set<number>();

  const depth = (id: number): number => {
    const cached = layer.get(id);
    if (cached !== undefined) return cached;
    if (visiting.has(id)) return 0; // 环兜底
    visiting.add(id);
    let d = 0;
    const ps = parents.get(id);
    if (ps) {
      for (let i = 0; i < ps.length; i++) {
        const pd = depth(ps[i]) + 1;
        if (pd > d) d = pd;
      }
    }
    visiting.delete(id);
    layer.set(id, d);
    return d;
  };

  for (let i = 0; i < nodeIds.length; i++) depth(nodeIds[i]);
  return layer;
}

export type GraphNodeRelation = "selected" | "parent" | "child" | "descendant";

export interface GraphHighlight {
  /** 节点 → 与选中标签的关系；不在表内的节点淡化 */
  nodes: Map<number, GraphNodeRelation>;
  /** 需高亮的连线（`${parentId}-${childId}`）：选中与直接父之间 + 选中整棵后代子树内的边 */
  edges: Set<string>;
  /** 后代数（不含自身） */
  descendantCount: number;
}

/**
 * 图谱选中高亮（F06）：除一层父/子外，高亮该标签的**全部后代**及子树内连线，
 * 便于看清一个父标签筛选时会并入哪些标签。父方向只取直接父（祖先链不展开，避免整图变亮）。
 * 单源 BFS + 直接子集合 O(V+E) 线性计算，避免构建全图闭包或二次遍历关系边。
 */
export function buildGraphHighlight(selectedId: number, relations: readonly TagRelation[]): GraphHighlight {
  const children = buildChildrenMap(relations);
  const directChildren = new Set<number>(children.get(selectedId) ?? []);
  const descendants = new Set<number>([selectedId]);
  const stack = [...directChildren];
  while (stack.length > 0) {
    const id = stack.pop()!;
    if (descendants.has(id)) continue;
    descendants.add(id);
    const kids = children.get(id);
    if (kids) {
      for (let i = 0; i < kids.length; i++) stack.push(kids[i]);
    }
  }

  const nodes = new Map<number, GraphNodeRelation>([[selectedId, "selected"]]);
  const edges = new Set<string>();
  for (let i = 0; i < relations.length; i++) {
    const { parentId, childId } = relations[i];
    if (childId === selectedId) {
      if (!nodes.has(parentId)) nodes.set(parentId, "parent");
      edges.add(`${parentId}-${childId}`);
    }
    if (descendants.has(parentId) && descendants.has(childId) && childId !== selectedId) {
      edges.add(`${parentId}-${childId}`);
    }
  }
  for (const id of descendants) {
    if (id === selectedId) continue;
    nodes.set(id, directChildren.has(id) ? "child" : "descendant");
  }
  return { nodes, edges, descendantCount: descendants.size - 1 };
}
