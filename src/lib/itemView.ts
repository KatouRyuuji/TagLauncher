// ============================================================================
// lib/itemView.ts — 主窗分页视图：后端给全部 ID，对象数据按可视区间分页取、有上限缓存
// ----------------------------------------------------------------------------
// - ids：当前视图（已筛选排序 / 搜索命中）的全部 ID，总数、全选、批量与定位都基于它；
// - 对象数据只缓存最近用到的若干页（LRU，上限 MAX_CACHED），可视区间变化时补取缺页；
// - 写入后按 ID 就地更新缓存；全量刷新把缓存标成过期：旧数据先照常显示，用到时重取；
// - 两路通知：ID/代/写入变化换新的视图快照（持有方整体重渲染）；只是页数据到达时只通知
//   订阅了数据版本的列表组件（subscribeData），不让整个工作台为每页重渲染一次；
// - 相邻页预取排在可视页返回之后（不与可视页抢 IPC），落在可视区间外的预取到达不通知；
// - 小视图常驻：视图总数 ≤ 缓存上限时，空闲里分批把还没取过的对象补齐（只补缺、不重取过期的），
//   跳转就不必等取页往返；大视图仍只按可视区间取，前端持有量始终 ≤ MAX_CACHED。
// ============================================================================
import type { ItemWithTags } from "../types";
import { registerPerfStats } from "./mainPerf";

export const PAGE_SIZE = 50;
/** 前端最多持有的对象数（LRU 上限，与库规模无关）；≤ 此数的视图会在空闲时补齐常驻 */
export const MAX_CACHED = 10000;
/** 空闲补齐每批条数 */
export const WARM_BATCH = 500;

/** kind 让取数方区分取页用途：visible/ahead/warm 只放行卡片直接显示的 asset 路径，load 走完整放行（见 get_items_page）。 */
export type FetchItems = (ids: number[], kind: FetchKind) => Promise<ItemWithTags[]>;
/** visible：可视区间缺页；ahead：相邻页预取；warm：小视图空闲补齐；load：按 ID 取（批量操作等） */
export type FetchKind = "visible" | "ahead" | "warm" | "load";

/** 列表跳转/预取/空闲补齐的取页只放行卡片要显示的路径。完整目录/文件放行留给预览命令按需做，避免每次缺页都对几十条路径做 is_dir 并编译 asset glob（这发生在滚动跳转的取页往返里）。 */
export function pageUsesCardAssetScope(kind: FetchKind): boolean {
  return kind !== "load";
}

export interface ItemStoreOptions {
  maxCached?: number;
  /** 空闲补齐：视图总数 ≤ maxCached 时分批取齐（默认关，测试按需打开） */
  warm?: boolean;
  /** 空闲调度（默认 requestIdleCallback，无则 setTimeout） */
  idle?: (fn: () => void) => void;
}

/** 只读视图：组件按它渲染（version 变即重渲染）。 */
export interface ItemView {
  readonly ids: readonly number[];
  readonly version: number;
  indexOf(id: number): number;
  get(id: number): ItemWithTags | undefined;
  /** 仅返回当前数据代仍新鲜的缓存项（全量刷新后过期槽返回 undefined，供编辑目标与批量操作校验新鲜度） */
  getFresh?(id: number): ItemWithTags | undefined;
  at(index: number): ItemWithTags | undefined;
  /** 请求 [start, end) 区间的对象（按页补取缺失或过期的） */
  ensureRange(start: number, end: number): void;
  /** 取指定对象（缓存优先，缺的向后端取），批量操作用 */
  load(ids: readonly number[]): Promise<ItemWithTags[]>;
  /** 页数据到达（快照不变）时通知；配合 dataVersion 用于 useSyncExternalStore */
  subscribeData(fn: () => void): () => void;
  dataVersion(): number;
}

interface Slot {
  item: ItemWithTags;
  /** 取到它时的数据代；小于当前代 = 过期（全量刷新后待重取） */
  epoch: number;
  /** 该对象本地写入代数；旧分页回来时若 rev 已前进则不得覆盖 */
  rev: number;
}

export class ItemStore {
  private slots = new Map<number, Slot>();
  private inflight = new Set<number>();
  private epoch = 0;
  private revs = new Map<number, number>();
  private listeners = new Set<() => void>();
  private dataListeners = new Set<() => void>();
  private dataVer = 0;
  private ids: readonly number[] = [];
  private index = new Map<number, number>();
  private version = 0;
  private readonly recentFetches: { start: number; end: number; count: number; kind: FetchKind }[] = [];
  /** 最近一次 ensureRange 的页对齐区间（含 overscan 行）：判断预取到达是否需要重渲染 */
  private visibleFrom = 0;
  private visibleTo = 0;
  private lastTouchedFrom = -1;
  private lastTouchedTo = -1;
  private lastTouchedVer = -1;
  private snapshot: ItemView;
  /** 统计：页请求次数与取回对象数 */
  fetches = 0;
  fetchedItems = 0;

  private readonly maxCached: number;
  private readonly warm: boolean;
  private readonly idle: (fn: () => void) => void;
  private warmScheduled = false;
  private visibleInflight = 0;

  constructor(private fetchItems: FetchItems, options: ItemStoreOptions | number = {}) {
    const o = typeof options === "number" ? { maxCached: options } : options;
    this.maxCached = o.maxCached ?? MAX_CACHED;
    this.warm = o.warm ?? false;
    this.idle = o.idle ?? defaultIdle;
    this.snapshot = this.makeView();
  }

  /** 规模统计（E2E 经 __tlMainPerf.stats.itemStore 读取；由持有方在挂载后登记） */
  stats() {
    return {
      ids: this.ids.length,
      cached: this.slots.size,
      fetches: this.fetches,
      fetchedItems: this.fetchedItems,
      // 最近几次取页的起止（performance.now）：E2E 拆分滚动耗时用
      recentFetches: this.recentFetches,
    };
  }

  registerPerf() {
    registerPerfStats("itemStore", () => this.stats());
  }

  subscribe = (fn: () => void) => {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  };

  getSnapshot = () => this.snapshot;

  private subscribeData = (fn: () => void) => {
    this.dataListeners.add(fn);
    return () => this.dataListeners.delete(fn);
  };

  private getDataVersion = () => this.dataVer;

  private emit() {
    this.version += 1;
    this.dataVer += 1;
    this.snapshot = this.makeView();
    for (const fn of this.listeners) fn();
    for (const fn of this.dataListeners) fn();
  }

  /** 只有缓存内容变了（取页到达）：快照不换，只通知列表组件 */
  private emitData() {
    this.dataVer += 1;
    for (const fn of this.dataListeners) fn();
  }

  private makeView(): ItemView {
    const ids = this.ids;
    const index = this.index;
    return {
      ids,
      version: this.version,
      indexOf: (id) => index.get(id) ?? -1,
      get: (id) => this.slots.get(id)?.item,
      getFresh: (id) => {
        const slot = this.slots.get(id);
        return slot && slot.epoch >= this.epoch ? slot.item : undefined;
      },
      at: (i) => {
        const id = ids[i];
        return id === undefined ? undefined : this.slots.get(id)?.item;
      },
      ensureRange: (start, end) => this.ensureRange(start, end),
      load: (want) => this.load(want),
      subscribeData: this.subscribeData,
      dataVersion: this.getDataVersion,
    };
  }

  setIds(ids: readonly number[], primed?: readonly ItemWithTags[]) {
    this.ids = ids;
    const nextIndex = new Map<number, number>();
    for (let i = 0; i < ids.length; i += 1) {
      nextIndex.set(ids[i], i);
    }
    this.index = nextIndex;
    this.lastTouchedFrom = -1;
    this.lastTouchedTo = -1;
    if (primed && primed.length > 0) {
      for (const item of primed) this.put(item);
      this.trim();
      this.fetchedItems += primed.length;
    }
    this.emit();
    this.scheduleWarm();
  }

  /** 安排下一批空闲补齐：视图小于上限、且没有可视页在途时才取 */
  private scheduleWarm() {
    if (!this.warm || this.warmScheduled || this.ids.length > this.maxCached) return;
    this.warmScheduled = true;
    this.idle(() => {
      this.warmScheduled = false;
      if (this.ids.length > this.maxCached) return;
      if (this.visibleInflight > 0) {
        this.scheduleWarm();
        return;
      }
      const batch: number[] = [];
      for (const id of this.ids) {
        // 只补从没取过的；过期的留给可视区间按需重取，免得每次写入都把整个视图重取一遍
        if (!this.slots.has(id) && !this.inflight.has(id)) batch.push(id);
        if (batch.length >= WARM_BATCH) break;
      }
      if (batch.length === 0) return;
      void this.fetch(batch, true, "warm")
        .catch((e: unknown) => console.error("补齐对象失败:", e))
        .then(() => this.scheduleWarm());
    });
  }

  /** 全量刷新：缓存整体过期（不清空，避免闪空）。 */
  invalidateAll() {
    this.epoch += 1;
    this.lastTouchedFrom = -1;
    this.lastTouchedTo = -1;
    this.emit();
  }

  upsert(items: readonly ItemWithTags[]) {
    if (items.length === 0) return;
    for (const item of items) this.put(item);
    this.trim();
    this.emit();
  }

  remove(ids: readonly number[]) {
    for (const id of ids) {
      this.bumpRev(id);
      this.slots.delete(id);
    }
    this.emit();
  }

  /** 就地改写已缓存对象（如标签换色），不向后端取。
   *  提高 rev 以免在途旧分页覆盖本地补丁，但不抬升 epoch：过期槽仍须重取，不能因换色被当成新鲜。 */
  patch(fn: (item: ItemWithTags) => ItemWithTags) {
    let changed = false;
    for (const slot of this.slots.values()) {
      const next = fn(slot.item);
      if (next !== slot.item) {
        slot.item = next;
        slot.rev = this.bumpRev(slot.item.id);
        changed = true;
      }
    }
    if (changed) this.emit();
  }

  private bumpRev(id: number): number {
    const next = (this.revs.get(id) ?? 0) + 1;
    this.revs.set(id, next);
    return next;
  }

  private put(item: ItemWithTags) {
    const rev = this.bumpRev(item.id);
    this.slots.delete(item.id);
    this.slots.set(item.id, { item, epoch: this.epoch, rev });
  }

  /** LRU：Map 迭代序即最近写入/使用序，超出上限时从最旧的删起（跳过当前可视区间不必要：区间远小于上限）。 */
  private trim() {
    if (this.slots.size <= this.maxCached) return;
    for (const id of this.slots.keys()) {
      if (this.slots.size <= this.maxCached) break;
      this.slots.delete(id);
    }
  }

  private touch(id: number) {
    const slot = this.slots.get(id);
    if (slot) {
      this.slots.delete(id);
      this.slots.set(id, slot);
    }
  }

  private needs(id: number) {
    const slot = this.slots.get(id);
    return !this.inflight.has(id) && (!slot || slot.epoch < this.epoch);
  }

  ensureRange(start: number, end: number) {
    const from = Math.max(0, Math.floor(start / PAGE_SIZE) * PAGE_SIZE);
    const to = Math.min(this.ids.length, Math.ceil(end / PAGE_SIZE) * PAGE_SIZE);
    this.visibleFrom = from;
    this.visibleTo = to;
    const shouldTouch =
      from !== this.lastTouchedFrom ||
      to !== this.lastTouchedTo ||
      this.version !== this.lastTouchedVer;
    const missing: number[] = [];
    for (let i = from; i < to; i++) {
      const id = this.ids[i];
      if (this.needs(id)) missing.push(id);
      else if (shouldTouch) this.touch(id);
    }
    if (shouldTouch) {
      this.lastTouchedFrom = from;
      this.lastTouchedTo = to;
      this.lastTouchedVer = this.version;
    }
    if (missing.length === 0) {
      this.prefetchAround(from, to);
      return;
    }
    // 可视页先单独取；返回后再预取相邻页，两次请求不并发争 IPC 与后端索引锁
    this.visibleInflight += 1;
    void this.fetch(missing, true, "visible")
      .catch((e: unknown) => console.error("取对象页失败:", e))
      .then(() => {
        this.visibleInflight -= 1;
        this.prefetchAround(from, to);
      });
  }

  /** 相邻页预取（前后各一页，合成一次请求）：连续滚动到下一页时通常已在缓存。可视区间已变则不再预取旧邻页。 */
  private prefetchAround(from: number, to: number) {
    if (from !== this.visibleFrom || to !== this.visibleTo) return;
    const ahead: number[] = [];
    const lo = Math.max(0, from - PAGE_SIZE);
    const hi = Math.min(this.ids.length, to + PAGE_SIZE);
    for (let i = lo; i < hi; i++) {
      if (i === from) i = to;
      if (i >= hi) break;
      const id = this.ids[i];
      if (this.needs(id)) ahead.push(id);
    }
    if (ahead.length > 0) void this.fetch(ahead, true, "ahead").catch((e: unknown) => console.error("预取对象页失败:", e));
  }

  /** 这批对象里是否有落在当前可视区间（含 overscan）内的 */
  private touchesVisible(ids: readonly number[]) {
    for (const id of ids) {
      const i = this.index.get(id);
      if (i !== undefined && i >= this.visibleFrom && i < this.visibleTo) return true;
    }
    return false;
  }

  /**
   * 取指定对象，按 want 的顺序返回（已不存在的略去）。
   * 小批量顺带进缓存；大批量（如全选后批量操作）只返回、不进缓存，免得把可视页挤出 LRU。
   */
  async load(want: readonly number[]): Promise<ItemWithTags[]> {
    const got = new Map<number, ItemWithTags>();
    const missing: number[] = [];
    for (const id of want) {
      const slot = this.slots.get(id);
      if (slot && slot.epoch >= this.epoch) got.set(id, slot.item);
      else missing.push(id);
    }
    if (missing.length > 0) {
      const items = await this.fetch(missing, missing.length <= PAGE_SIZE * 2, "load");
      for (const item of items) {
        const slot = this.slots.get(item.id);
        // fetch 已按当前 epoch/rev 解析；若槽已新鲜，以其为准，绝不回退到被拒的旧对象。
        if (slot && slot.epoch >= this.epoch) got.set(item.id, slot.item);
        else got.set(item.id, item);
      }
    }
    const out: ItemWithTags[] = [];
    for (const id of want) {
      const item = got.get(id);
      if (item) out.push(item);
    }
    return out;
  }

  private async fetch(ids: number[], cache: boolean, kind: FetchKind, retried = false): Promise<ItemWithTags[]> {
    if (cache) for (const id of ids) this.inflight.add(id);
    const epoch = this.epoch;
    const revAtStart = new Map(ids.map((id) => [id, this.revs.get(id) ?? 0]));
    let epochMoved = false;
    try {
      this.fetches += 1;
      const t0 = typeof performance === "undefined" ? 0 : performance.now();
      const items = await this.fetchItems(ids, kind);
      this.fetchedItems += items.length;
      if (typeof performance !== "undefined") {
        this.recentFetches.push({ start: t0, end: performance.now(), count: ids.length, kind });
        if (this.recentFetches.length > 8) this.recentFetches.shift();
      }
      epochMoved = this.epoch !== epoch;
      const got = new Map(items.map((item) => [item.id, item] as const));
      const accept = (id: number) => (this.revs.get(id) ?? 0) <= (revAtStart.get(id) ?? 0) && this.epoch === epoch;
      const accepted = new Map<number, ItemWithTags>();
      if (cache) {
        for (const item of items) {
          if (!accept(item.id)) continue;
          this.slots.delete(item.id);
          this.slots.set(item.id, { item, epoch, rev: this.revs.get(item.id) ?? 0 });
          accepted.set(item.id, item);
        }
        // 已从后端确认不存在的对象清掉过期缓存槽，避免外部删除后长期残留幽灵项
        for (const id of ids) {
          if (!got.has(id) && accept(id)) {
            this.slots.delete(id);
          }
        }
        this.trim();
      } else {
        // 不进缓存，但已缓存且未被本地更新的同一对象换成新数据
        for (const item of items) {
          if (!accept(item.id)) continue;
          const slot = this.slots.get(item.id);
          if (slot) this.slots.set(item.id, { item, epoch, rev: this.revs.get(item.id) ?? 0 });
          accepted.set(item.id, item);
        }
      }
      // 取回时已被删除的对象：去掉旧缓存，避免显示幽灵数据（本地已 bump 的删除除外）
      for (const id of ids) {
        if (!got.has(id) && accept(id)) this.slots.delete(id);
      }
      const unresolved = ids.filter((id) => {
        const slot = this.slots.get(id);
        const fresh = slot && slot.epoch >= this.epoch;
        return !fresh && !accepted.has(id) && got.has(id);
      });
      // 仍缺可接受的新鲜数据（epoch/rev 已变）时再取一次，避免把被拒旧对象交给 load。
      if (!retried && unresolved.length > 0) {
        const more = await this.fetch(unresolved, cache, kind, true);
        for (const item of more) accepted.set(item.id, item);
      }
      const resolved: ItemWithTags[] = [];
      const seen = new Set<number>();
      const push = (item: ItemWithTags) => {
        if (seen.has(item.id)) return;
        seen.add(item.id);
        resolved.push(item);
      };
      for (const id of ids) {
        const slot = this.slots.get(id);
        if (slot && slot.epoch >= this.epoch) push(slot.item);
        else {
          const item = accepted.get(id);
          if (item) push(item);
        }
      }
      return resolved;
    } finally {
      if (cache) for (const id of ids) this.inflight.delete(id);
      // 预取的页不在可视区间内：数据已进缓存，滚到那里时的渲染自然读到，不必现在重渲染列表
      if ((kind !== "ahead" && kind !== "warm") || this.touchesVisible(ids)) this.emitData();
      if (epochMoved) this.refetchVisibleIfNeeded();
    }
  }

  /** 全量刷新发生在在途分页返回之后：可见对象若仍过期，再取一页，避免一直显示过期槽。 */
  private refetchVisibleIfNeeded() {
    const missing: number[] = [];
    for (let i = this.visibleFrom; i < this.visibleTo; i++) {
      const id = this.ids[i];
      if (id !== undefined && this.needs(id)) missing.push(id);
    }
    if (missing.length === 0) return;
    void this.fetch(missing, true, "visible").catch((e: unknown) => console.error("刷新后重取可见对象失败:", e));
  }
}

function defaultIdle(fn: () => void) {
  const w = globalThis as { requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => number };
  if (typeof w.requestIdleCallback === "function") w.requestIdleCallback(fn, { timeout: 500 });
  else setTimeout(fn, 16);
}

/** 全部数据已在手的静态视图（演示/测试与小集合用）。 */
export function staticView(items: readonly ItemWithTags[]): ItemView {
  const ids = items.map((item) => item.id);
  const byId = new Map(items.map((item) => [item.id, item] as const));
  const index = new Map<number, number>();
  for (let i = 0; i < ids.length; i += 1) index.set(ids[i], i);
  return {
    ids,
    version: 0,
    indexOf: (id) => index.get(id) ?? -1,
    get: (id) => byId.get(id),
    getFresh: (id) => byId.get(id),
    at: (i) => items[i],
    ensureRange: () => {},
    load: async (want) => want.flatMap((id) => byId.get(id) ?? []),
    subscribeData: () => () => {},
    dataVersion: () => 0,
  };
}

const EMPTY_ORDERED: number[] = [];

/** 把一组 ID 按视图顺序排好（不在视图里的去掉）：已按序（如 Ctrl+A / 正向连选）时 O(N) 直出，乱序时预取下标避免比较器重复查表。 */
export function orderByView(view: ItemView, ids: readonly number[]): number[] {
  const len = ids.length;
  if (len === 0) return EMPTY_ORDERED;
  if (len === 1) {
    return view.indexOf(ids[0]) >= 0 ? [ids[0]] : EMPTY_ORDERED;
  }
  // Ctrl+A 直接传入 [...view.ids] 的超快单趟校验：同长且逐位全等时零哈希查表直接拷贝
  const viewIds = view.ids;
  if (len === viewIds.length) {
    let exactMatch = true;
    for (let i = 0; i < len; i += 1) {
      if (ids[i] !== viewIds[i]) {
        exactMatch = false;
        break;
      }
    }
    if (exactMatch) return ids.slice();
  }

  const kept: number[] = [];
  let prevPos = -1;
  let monotonic = true;
  for (let i = 0; i < len; i += 1) {
    const id = ids[i];
    const pos = view.indexOf(id);
    if (pos < 0) continue;
    if (pos < prevPos) monotonic = false;
    prevPos = pos;
    kept.push(id);
  }
  if (monotonic || kept.length <= 1) return kept;

  // 中大规模无重复选集（如反向框选）：按视图自然顺序单趟过滤，省去 O(K log K) 回调排序与元组分配
  if (kept.length >= 1024 && kept.length * 3 >= viewIds.length) {
    const want = new Set(kept);
    if (want.size === kept.length) {
      const out = new Array<number>(kept.length);
      let w = 0;
      for (let i = 0; i < viewIds.length; i += 1) {
        const vid = viewIds[i];
        if (want.has(vid)) out[w++] = vid;
      }
      return out;
    }
  }

  kept.sort((a, b) => view.indexOf(a) - view.indexOf(b));
  return kept;
}
