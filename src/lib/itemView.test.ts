import { assert, test, run } from "./__testutil";
import { ItemStore, MAX_CACHED, PAGE_SIZE, WARM_BATCH, orderByView, pageUsesCardAssetScope } from "./itemView";
import type { ItemWithTags } from "../types";

const make = (id: number, name = `o${id}`): ItemWithTags =>
  ({ id, name, path: `D:/${name}`, type: "text", created_at: "2026-01-01", is_favorite: false, tags: [] }) as ItemWithTags;

function backend(n: number) {
  const db = new Map(Array.from({ length: n }, (_, i) => [i + 1, make(i + 1)] as const));
  const calls: number[][] = [];
  const kinds: string[] = [];
  const fetch = async (ids: number[], kind: string = "visible") => {
    calls.push(ids);
    kinds.push(kind);
    return ids.flatMap((id) => db.get(id) ?? []);
  };
  return { db, calls, kinds, fetch };
}
const tick = () => new Promise((r) => setTimeout(r, 0));

test("按页对齐补取可视区间，已缓存的页不重取；可视页先取，前后相邻页随后单独预取", async () => {
  const b = backend(500);
  const store = new ItemStore(b.fetch);
  store.setIds(Array.from({ length: 500 }, (_, i) => i + 1));
  store.ensureRange(10, 30);
  await tick();
  assert.deepEqual(b.calls.map((c) => [c[0], c.length]), [[1, PAGE_SIZE], [51, PAGE_SIZE]]);
  store.ensureRange(0, 50);
  store.ensureRange(40, 60);
  await tick();
  assert.deepEqual(b.calls.map((c) => [c[0], c.length]), [[1, 50], [51, 50], [101, 50]]);
  assert.equal(store.getSnapshot().at(59)?.name, "o60");
  store.ensureRange(260, 270);
  await tick();
  assert.deepEqual(b.calls.slice(3).map((c) => [c[0], c.length]), [[251, 50], [201, 100]], "跳转：可视页在前，上一页与下一页合并在后");
});

test("setIds 可附带首页对象：立刻能读到 at(0)，ensureRange 不再为首页发取页", async () => {
  const b = backend(200);
  const store = new ItemStore(b.fetch);
  const primed = Array.from({ length: PAGE_SIZE }, (_, i) => make(i + 1));
  store.setIds(Array.from({ length: 200 }, (_, i) => i + 1), primed);
  assert.equal(store.getSnapshot().at(0)?.id, 1);
  assert.equal(store.fetchedItems, PAGE_SIZE);
  store.ensureRange(0, 30);
  await tick();
  assert.deepEqual(b.calls.map((c) => [c[0], c.length]), [[51, PAGE_SIZE]], "首页已在，只预取下一页");
});

test("取页到达只通知数据订阅者、不换视图快照；ID/写入变化换快照", async () => {
  const b = backend(100);
  const store = new ItemStore(b.fetch);
  store.setIds(Array.from({ length: 100 }, (_, i) => i + 1));
  const snap = store.getSnapshot();
  let full = 0;
  let data = 0;
  store.subscribe(() => full++);
  snap.subscribeData(() => data++);
  const v0 = snap.dataVersion();
  snap.ensureRange(0, 10);
  await tick();
  assert.equal(store.getSnapshot(), snap, "快照不变（工作台不因每页重渲染）");
  assert.equal(full, 0);
  assert.ok(data >= 1 && snap.dataVersion() > v0);
  assert.equal(snap.get(1)?.name, "o1");
  store.upsert([make(1, "改名")]);
  assert.notEqual(store.getSnapshot(), snap);
  assert.equal(full, 1);
});

test("相邻页预取等可视页返回后才发；预取到达不在可视区间时不通知列表", async () => {
  const db = new Map(Array.from({ length: 500 }, (_, i) => [i + 1, make(i + 1)] as const));
  const calls: number[][] = [];
  const pending: (() => void)[] = [];
  const store = new ItemStore((ids) => {
    calls.push(ids);
    return new Promise((resolve) => pending.push(() => resolve(ids.flatMap((id) => db.get(id) ?? []))));
  });
  store.setIds(Array.from({ length: 500 }, (_, i) => i + 1));
  const snap = store.getSnapshot();
  let data = 0;
  snap.subscribeData(() => data++);
  store.ensureRange(260, 270);
  await tick();
  assert.deepEqual(calls.map((c) => [c[0], c.length]), [[251, 50]], "可视页未返回前不发预取");
  pending.shift()!();
  await tick();
  assert.equal(data, 1, "可视页到达通知一次");
  assert.deepEqual(calls.map((c) => [c[0], c.length]), [[251, 50], [201, 100]]);
  pending.shift()!();
  await tick();
  assert.equal(data, 1, "预取页在可视区间外：不重渲染");
  assert.equal(snap.get(201)?.name, "o201", "但已进缓存");
  // 预取在途时滚到预取页：到达时在可视区间内，照常通知
  store.ensureRange(400, 410);
  await tick();
  pending.shift()!();
  await tick();
  assert.equal(data, 2);
  store.ensureRange(350, 360);
  await tick();
  assert.deepEqual(calls.at(-1)!.slice(0, 1), [351], "上一页预取在途");
  store.ensureRange(350, 360);
  pending.shift()!();
  await tick();
  assert.equal(data, 3, "在途预取页已进入可视区间：到达即通知");
});

test("小视图空闲补齐：分批只取没取过的，可视页在途时让路；补齐到达不通知；超过上限的视图不补齐", async () => {
  const n = WARM_BATCH * 2 + 10;
  const b = backend(n);
  const queue: (() => void)[] = [];
  const store = new ItemStore(b.fetch, { warm: true, maxCached: n, idle: (fn) => queue.push(fn) });
  let data = 0;
  store.getSnapshot().subscribeData(() => data++);
  store.setIds(Array.from({ length: n }, (_, i) => i + 1));
  store.ensureRange(0, 10);
  assert.equal(queue.length, 1);
  queue.shift()!(); // 可视页在途：本轮让路，重新排队
  assert.deepEqual(b.calls.map((c) => c.length), [PAGE_SIZE]);
  await tick();
  data = 0;
  while (queue.length) {
    queue.shift()!();
    await tick();
  }
  const sizes = b.calls.slice(2).map((c) => c.length);
  assert.deepEqual(sizes, [WARM_BATCH, n - 2 * PAGE_SIZE - WARM_BATCH], "跳过已取过的可视页与预取页");
  assert.deepEqual(b.kinds, ["visible", "ahead", "warm", "warm"], "补齐按 warm 取（后端只放行卡片直接显示的路径）");
  assert.equal(data, 0, "补齐的对象不在可视区间：不重渲染");
  assert.equal(store.stats().cached, n);
  // 全量刷新后只是过期：补齐不重取
  store.invalidateAll();
  store.setIds(store.getSnapshot().ids);
  while (queue.length) queue.shift()!();
  await tick();
  assert.equal(b.calls.length, 4);

  const big = backend(30);
  const q2: (() => void)[] = [];
  const s2 = new ItemStore(big.fetch, { warm: true, maxCached: 20, idle: (fn) => q2.push(fn) });
  s2.setIds(Array.from({ length: 30 }, (_, i) => i + 1));
  assert.equal(q2.length, 0, "视图大于上限：不补齐");
});

test("缓存有上限：超过 MAX_CACHED 时淘汰最久未用的页", async () => {
  const n = MAX_CACHED + 500;
  const b = backend(n);
  const store = new ItemStore(b.fetch);
  store.setIds(Array.from({ length: n }, (_, i) => i + 1));
  for (let start = 0; start < n; start += PAGE_SIZE) {
    store.ensureRange(start, start + PAGE_SIZE);
    await tick();
  }
  const view = store.getSnapshot();
  assert.equal(view.get(1), undefined, "最早的页已淘汰");
  assert.equal(view.get(n)?.id, n);
  let cached = 0;
  for (let id = 1; id <= n; id++) if (view.get(id)) cached++;
  assert.equal(cached, MAX_CACHED);
});

test("全量刷新只把缓存标为过期：旧数据先照常显示，用到时重取", async () => {
  const b = backend(60);
  const store = new ItemStore(b.fetch);
  store.setIds(Array.from({ length: 60 }, (_, i) => i + 1));
  store.ensureRange(0, 50);
  await tick();
  b.db.set(1, make(1, "renamed"));
  store.invalidateAll();
  assert.equal(store.getSnapshot().get(1)?.name, "o1", "过期数据仍可显示，不闪空");
  store.ensureRange(0, 50);
  await tick();
  assert.equal(store.getSnapshot().get(1)?.name, "renamed");
});

test("取回时已删除的对象去掉缓存；写入就地更新", async () => {
  const b = backend(3);
  const store = new ItemStore(b.fetch);
  store.setIds([1, 2, 3]);
  store.ensureRange(0, 3);
  await tick();
  b.db.delete(2);
  store.invalidateAll();
  store.ensureRange(0, 3);
  await tick();
  assert.equal(store.getSnapshot().get(2), undefined);
  store.upsert([make(3, "patched")]);
  assert.equal(store.getSnapshot().get(3)?.name, "patched");
});

test("大批量 load（全选后批量操作）按请求顺序返回全部对象，且不挤掉可视页", async () => {
  const n = MAX_CACHED + 1000;
  const b = backend(n);
  const store = new ItemStore(b.fetch);
  const ids = Array.from({ length: n }, (_, i) => i + 1);
  store.setIds(ids);
  store.ensureRange(0, 50);
  await tick();
  const all = await store.load([...ids].reverse());
  assert.equal(all.length, n);
  assert.equal(all[0].id, n);
  assert.equal(store.getSnapshot().get(1)?.id, 1, "可视页仍在缓存");
});

test("orderByView 按视图顺序排列并去掉不在视图里的 ID", () => {
  const b = backend(5);
  const store = new ItemStore(b.fetch);
  store.setIds([5, 3, 1]);
  assert.deepEqual(orderByView(store.getSnapshot(), [1, 9, 5]), [5, 1]);
});


test("列表取页（可视/邻页/空闲补齐）走卡片资产范围，批量 load 不走", () => {
  assert.equal(pageUsesCardAssetScope("visible"), true);
  assert.equal(pageUsesCardAssetScope("ahead"), true);
  assert.equal(pageUsesCardAssetScope("warm"), true);
  assert.equal(pageUsesCardAssetScope("load"), false);
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

async function drainMicrotasks(times = 16) {
  for (let i = 0; i < times; i++) await Promise.resolve();
}

test("旧分页不得覆盖更新后的对象；全量刷新后重取可见对象", async () => {
  const db = new Map<number, ItemWithTags>([[1, make(1, "old")], [2, make(2)]]);
  const first = deferred<void>();
  let calls = 0;
  const fetch = async (ids: number[]) => {
    calls += 1;
    if (calls === 1) await first.promise;
    return ids.flatMap((id) => db.get(id) ?? []);
  };
  const store = new ItemStore(fetch);
  store.setIds([1, 2]);
  store.ensureRange(0, 2);
  store.upsert([make(1, "local")]);
  assert.equal(store.getSnapshot().get(1)?.name, "local");
  db.set(1, make(1, "stale-from-server"));
  first.resolve();
  await drainMicrotasks();
  assert.equal(store.getSnapshot().get(1)?.name, "local", "rev 前进后旧分页不得覆盖");

  const gate = deferred<void>();
  let round = 0;
  const fetch2 = async (ids: number[]) => {
    round += 1;
    if (round === 1) await gate.promise;
    return ids.map((id) => make(id, `v${round}-${id}`));
  };
  const s2 = new ItemStore(fetch2);
  s2.setIds([1]);
  s2.ensureRange(0, 1);
  s2.invalidateAll();
  gate.resolve();
  await drainMicrotasks();
  assert.equal(s2.getSnapshot().get(1)?.name, "v2-1", "epoch 前进后应重取可见对象");
});

test("load 不得把被拒的过期对象交给写入方，应再取新鲜数据", async () => {
  const first = deferred<void>();
  let round = 0;
  const fetch = async (ids: number[]) => {
    round += 1;
    if (round === 1) await first.promise;
    return ids.map((id) => make(id, `r${round}-${id}`));
  };
  const store = new ItemStore(fetch);
  store.setIds([1, 2]);
  const pending = store.load([1]);
  store.invalidateAll();
  first.resolve();
  const loaded = await pending;
  assert.equal(loaded.length, 1);
  assert.equal(loaded[0]?.name, "r2-1", "load 必须等到刷新后的对象，不能返回第一轮过期数据");
  assert.ok(round >= 2, `应再取一次，实际 round=${round}`);
});

test("颜色 patch 不得把过期槽抬成新鲜，load 仍会重取", async () => {
  let round = 0;
  const fetch = async (ids: number[]) => {
    round += 1;
    return ids.map((id) => {
      const item = make(id, `r${round}-${id}`);
      return { ...item, tags: [{ id: 7, name: "色", color: "#111111" }] };
    });
  };
  const store = new ItemStore(fetch);
  store.setIds([1]);
  store.ensureRange(0, 1);
  await drainMicrotasks();
  assert.equal(store.getSnapshot().get(1)?.name, "r1-1");
  store.invalidateAll();
  store.patch((item) => (
    item.id === 1
      ? { ...item, tags: item.tags.map((tag) => ({ ...tag, color: "#abcdef" })) }
      : item
  ));
  const patched = store.getSnapshot().get(1);
  assert.equal(patched?.tags[0]?.color, "#abcdef", "本地换色应先可见");
  const loaded = await store.load([1]);
  assert.equal(loaded[0]?.name, "r2-1", "过期槽换色后仍须重取，不能靠抬升 epoch 跳过");
  assert.ok(round >= 2, `应重取，实际 round=${round}`);
});

test("getFresh 区分新鲜与过期槽；load 发现对象已删除时会清理过期旧槽", async () => {
  const b = backend(2);
  const store = new ItemStore(b.fetch);
  store.setIds([1, 2]);
  store.ensureRange(0, 2);
  await tick();
  assert.equal(store.getSnapshot().getFresh?.(1)?.name, "o1");
  store.invalidateAll();
  assert.equal(store.getSnapshot().get(1)?.name, "o1", "get 仍返回过期缓存避免列表闪空");
  assert.equal(store.getSnapshot().getFresh?.(1), undefined, "getFresh 拒绝过期槽，迫使写前/详情补取");

  b.db.delete(2);
  const loaded = await store.load([1, 2]);
  assert.deepEqual(loaded.map((item) => item.id), [1]);
  assert.equal(store.getSnapshot().getFresh?.(1)?.name, "o1");
  assert.equal(store.getSnapshot().get(2), undefined, "已删除项在 load 补取后必须从槽位移除");
});

await run("itemView");
