// ============================================================================
// demo/backend.ts — 演示模式内存后端（仅 demo 模式使用）
// ============================================================================
// 在浏览器内完整模拟 Rust 后端的全部 Tauri 命令：数据读写、标签 DAG、
// 文件柜、设置、AI 打标、云同步、更新检查、Mod 管理等。UI 的全部交互路径
// （增删改查、筛选、排序、打标、预览）都能像在真实应用中一样运转，
// 只是不触碰真实文件系统与网络。
//
// 数据在页面刷新后重置为初始演示数据集（demo 不追求持久化）。
// ============================================================================

import type { DesktopSettings } from "../lib/desktopShortcut";
import type { Cabinet, Item, ItemWithTags, Tag, TagRelation } from "../types";
import type { ModInfo } from "../types/mod";
import type { ThemeDefinition } from "../types/theme";
import pkg from "../../package.json";
import { demoAlbumCover } from "./assets";
import { isUnderDir } from "../lib/cabinetBrowse";
import { demoLibraryStats, demoView } from "./demoView";
import { browseTargetForItem } from "../lib/nestedVisibility";
import type { SortMode, TypeFilter } from "../lib/itemQuery";
import { planUntrack, watchRootPaths } from "../lib/untrack";
import { applySortOrder, compareSortOrder } from "../lib/sidebarOrder";
import { cabinetDescendants, cabinetPathLabel } from "../lib/cabinetTree";
import {
  DEMO_AUDIO_META,
  DEMO_CABINET_ITEMS,
  DEMO_CABINETS,
  DEMO_DIR_LISTINGS,
  DEMO_ITEMS,
  DEMO_TAG_RELATIONS,
  DEMO_TAGS,
  type DemoItemSeed,
} from "./data";

const VERSION: string = pkg.version;
const DATA_DIR = "C:\\DemoData\\TagLauncher";
/** 演示用的默认数据目录（与真实后端口径一致：%LOCALAPPDATA%\TagLauncher\Save） */
const DEMO_SAVE_DIR = "C:\\Users\\Demo\\AppData\\Local\\TagLauncher\\Save";

// ---- 内存状态 ----

interface DemoState {
  items: DemoItemSeed[];
  tags: Tag[];
  relations: TagRelation[];
  cabinets: Cabinet[];
  cabinetItems: Map<number, Set<number>>;
  settings: Map<string, string>;
  desktop: DesktopSettings;
  ai: {
    baseUrl: string;
    apiKey: string;
    model: string;
    autoTagOnAdd: boolean;
    maxTags: number;
    allowNewTags: boolean;
    extraPrompt: string;
  };
  sync: {
    url: string;
    username: string;
    password: string;
    remoteDir: string;
    autoSync: boolean;
    lastSyncTs: number;
  };
  mods: ModInfo[];
  modKv: Map<string, string>;
  modRecords: Map<string, Map<string, string>>;
  modFiles: Map<string, string>;
  nextItemId: number;
  nextTagId: number;
  nextCabinetId: number;
  folderWatchMaster: boolean;
  watchedFolderIds: Set<number>;
  ignoredPaths: string[];
}

/** URL 加 ?demo-extra=<n> 追加 n 个合成文本对象（分页/滚动巡检用，不改动任何命令契约） */
function extraDemoItems(): DemoItemSeed[] {
  const raw = Number(new URLSearchParams(window.location.search).get("demo-extra"));
  const n = Number.isFinite(raw) ? Math.min(Math.max(0, Math.floor(raw)), 100_000) : 0;
  return Array.from({ length: n }, (_, i) => ({
    id: 100_000 + i,
    name: `合成对象 ${String(i).padStart(5, "0")}`,
    path: `D:\\Demo\\合成\\${String(Math.floor(i / 1000)).padStart(2, "0")}\\obj${i}.txt`,
    type: "text",
    icon_path: null,
    created_at: "2025-01-01T00:00:00Z",
    is_favorite: false,
    tagIds: [],
  }));
}

function seedState(): DemoState {
  return {
    items: [...DEMO_ITEMS, ...extraDemoItems()].map((item) => ({ ...item, tagIds: [...item.tagIds] })),
    tags: DEMO_TAGS.map((tag) => ({ ...tag })),
    relations: DEMO_TAG_RELATIONS.map((rel) => ({ ...rel })),
    cabinets: DEMO_CABINETS.map((cabinet) => ({ ...cabinet })),
    cabinetItems: new Map(
      Object.entries(DEMO_CABINET_ITEMS).map(([id, ids]) => [Number(id), new Set(ids)]),
    ),
    desktop: {
      hotkeys: [
        { action: "toggle_main", label: "显示 / 隐藏主窗口", accelerator: null, error: null },
        { action: "open_quick", label: "打开快速搜索窗", accelerator: null, error: null },
        { action: "collect_selection", label: "收纳资源管理器选中项", accelerator: null, error: null },
      ],
      closeAction: "exit",
      minimizeToTray: false,
      autostart: false,
      autostartSupported: true,
      ignoreFullscreen: true,
      launchMode: "show",
      trayActive: false,
      quick: { hideOnBlur: true, keepInput: true, monitor: "cursor" },
      pin: { enabled: false, source: null, mode: "float", edge: "right", topmost: true },
    },
    settings: new Map([
      // 演示主用主题：樱花粉（功能巡演与截图全覆盖）
      ["theme", "7f47aab2-74bb-4c77-b99b-550f0acf3c9c"],
      ["last_known_version", VERSION],
    ]),
    ai: {
      baseUrl: "https://api.anthropic.com",
      apiKey: "sk-ant-demo-************************",
      model: "claude-sonnet-4-6",
      autoTagOnAdd: true,
      maxTags: 3,
      allowNewTags: false,
      extraPrompt: "",
    },
    sync: {
      url: "https://dav.example.com/dav",
      username: "demo-user",
      password: "demo-password",
      remoteDir: "/tag-launcher",
      autoSync: false,
      lastSyncTs: 0,
    },
    mods: [
      {
        id: "focus-dock",
        name: "Focus Dock",
        version: "1.2.0",
        author: "Community",
        description: "在侧栏显示一个专注面板：汇总今日待办与最近启动的对象。",
        type: "css+js",
        entrypoints: { css: "style.css", js: "main.js" },
        api_version: "3.2.0",
        permissions: ["items:read", "tags:read", "dom", "storage"],
        enabled: false,
        path: "C:\\DemoData\\Mods\\focus-dock",
        is_compatible: true,
      },
      {
        id: "midnight-glass",
        name: "Midnight Glass",
        version: "0.9.1",
        author: "ThemeLab",
        description: "玻璃拟态深色主题包，附带模糊背景与霓虹强调色。",
        type: "theme",
        entrypoints: { theme: "theme.json" },
        enabled: false,
        path: "C:\\DemoData\\Mods\\midnight-glass",
        is_compatible: true,
      },
    ],
    modKv: new Map(),
    modRecords: new Map(),
    modFiles: new Map(),
    nextItemId: 1000,
    nextTagId: 1000,
    nextCabinetId: 100,
    folderWatchMaster: true,
    watchedFolderIds: new Set<number>(),
    ignoredPaths: [],
  };
}

const state = seedState();

// ---- 工具 ----

function basename(path: string): string {
  const normalized = path.replace(/\\/g, "/");
  return normalized.slice(normalized.lastIndexOf("/") + 1);
}

function detectType(path: string): Item["type"] {
  const name = basename(path).toLowerCase();
  if (/\.(jpg|jpeg|png|gif|webp|bmp|svg|tif|tiff|avif|heic|heif|ico)$/.test(name)) return "image";
  if (/\.(aac|ape|aiff|aif|afc|aifc|mp3|mp2|mp1|wav|wave|wv|opus|flac|ogg|m4a|m4b|m4p|m4r|mpc|mpp|spx)$/.test(name)) return "audio";
  if (/\.(mp4|m4v|mkv|avi|mov|wmv|flv|webm|mpg|mpeg|mpe|m2v|3gp|3g2|mts|m2ts|vob|rm|rmvb|asf|divx|ogv|f4v|mxf)$/.test(name)) return "video";
  if (/\.(txt|md|markdown|json|jsonc|yaml|yml|toml|ini|cfg|conf|log|csv|tsv|xml|info|nfo)$/.test(name)) return "text";
  if (/\.(bat|cmd)$/.test(name)) return "bat";
  if (/\.ps1$/.test(name)) return "ps1";
  if (/\.[a-z0-9]+$/.test(name)) return "exe";
  return "folder";
}

function withTags(item: DemoItemSeed): ItemWithTags {
  const { tagIds, ...rest } = item;
  return {
    ...rest,
    hide_from_all: item.hide_from_all ?? false,
    tags: tagIds.map((id) => state.tags.find((tag) => tag.id === id)).filter((tag): tag is Tag => tag !== undefined),
  };
}

function pathKey(path: string): string {
  return path.replace(/\//g, "\\").replace(/\\+$/, "").toLowerCase();
}

function addDemoCabinetMember(cabinetId: number, itemId: number): void {
  let members = state.cabinetItems.get(cabinetId);
  if (!members) {
    members = new Set();
    state.cabinetItems.set(cabinetId, members);
  }
  members.add(itemId);
}

function sortItems(items: DemoItemSeed[]): DemoItemSeed[] {
  return [...items].sort((a, b) => {
    if (a.is_favorite !== b.is_favorite) return a.is_favorite ? -1 : 1;
    const aUsed = a.last_used_at ?? "";
    const bUsed = b.last_used_at ?? "";
    if (aUsed !== bUsed) return bUsed.localeCompare(aUsed);
    return a.name.localeCompare(b.name, "zh-Hans-CN");
  });
}

/** 演示桩搜索：名称/别名/标签名子串（不分大小写）；scope 给出时按其顺序，否则按默认排序 */
function demoSearch(query: string, scope: number[] | null, hideMissing: boolean, typeFilter: string): number[] {
  const q = query.trim().toLowerCase();
  const byId = new Map(state.items.map((item) => [item.id, item]));
  const base = scope ? scope.map((id) => byId.get(id)).filter((item): item is DemoItemSeed => item !== undefined) : sortItems(state.items);
  return base
    .filter((item) => {
      if (hideMissing && item.is_missing) return false;
      if (typeFilter === "script" ? item.type !== "bat" && item.type !== "ps1" : typeFilter !== "all" && item.type !== typeFilter) return false;
      if (!q) return true;
      const tags = item.tagIds.map((id) => state.tags.find((tag) => tag.id === id)?.name ?? "");
      return [item.name, item.alias ?? "", ...tags].some((text) => text.toLowerCase().includes(q));
    })
    .map((item) => item.id);
}

function requireItem(id: number): DemoItemSeed {
  const item = state.items.find((entry) => entry.id === id);
  if (!item) throw new Error(`对象不存在（id=${id}）`);
  return item;
}

function requireTag(id: number): Tag {
  const tag = state.tags.find((entry) => entry.id === id);
  if (!tag) throw new Error(`标签不存在（id=${id}）`);
  return tag;
}

/** 关联柜成员：路径位于文件夹之下（不含文件夹本身，大小写不敏感） */
function linkedMembers(folder: string): number[] {
  const prefix = `${folder.toLowerCase()}\\`;
  return state.items
    .filter((item) => item.path.replace(/\//g, "\\").toLowerCase().startsWith(prefix))
    .map((item) => item.id);
}

function requireCabinet(id: number): Cabinet {
  const cabinet = state.cabinets.find((entry) => entry.id === id);
  if (!cabinet) throw new Error(`文件柜不存在（id=${id}）`);
  return cabinet;
}

function descendantsOf(id: number): Set<number> {
  const childrenOf = new Map<number, number[]>();
  for (const rel of state.relations) {
    const list = childrenOf.get(rel.parentId) ?? [];
    list.push(rel.childId);
    childrenOf.set(rel.parentId, list);
  }
  const out = new Set<number>([id]);
  const stack = [id];
  while (stack.length > 0) {
    const current = stack.pop()!;
    for (const next of childrenOf.get(current) ?? []) {
      if (out.has(next)) continue;
      out.add(next);
      stack.push(next);
    }
  }
  return out;
}

/** 标签 DAG 成环检测：从 startId 沿父子边能否回到 targetId */
function createsCycle(parentId: number, childId: number): boolean {
  if (parentId === childId) return true;
  const childrenOf = new Map<number, number[]>();
  for (const rel of state.relations) {
    const list = childrenOf.get(rel.parentId) ?? [];
    list.push(rel.childId);
    childrenOf.set(rel.parentId, list);
  }
  const stack = [childId];
  const visited = new Set<number>();
  while (stack.length > 0) {
    const current = stack.pop()!;
    if (current === parentId) return true;
    if (visited.has(current)) continue;
    visited.add(current);
    for (const next of childrenOf.get(current) ?? []) stack.push(next);
  }
  return false;
}

/** AI 打标：按名称关键词给出确定性建议（限制在既有标签内） */
function aiSuggest(name: string, itemType: string, maxTags: number): string[] {
  const lower = name.toLowerCase();
  const pick = (names: string[]) =>
    names.filter((n) => state.tags.some((t) => t.name === n)).slice(0, maxTags);
  if (/code|vscode|studio/.test(lower)) return pick(["开发", "编辑器", "开源"]);
  if (/chrome|edge|firefox|浏览器/.test(lower)) return pick(["网络", "浏览器"]);
  if (/原神|genshin|游戏|game/.test(lower)) return pick(["游戏", "娱乐"]);
  if (/steam/.test(lower)) return pick(["游戏", "游戏平台"]);
  if (/周杰伦|晴天|华语/.test(lower)) return pick(["音乐", "华语流行"]);
  if (/贝多芬|古典|奏鸣曲/.test(lower)) return pick(["音乐", "古典"]);
  if (/lemon|米津/.test(lower)) return pick(["音乐", "J-Pop"]);
  if (/interstellar|原声|soundtrack/.test(lower)) return pick(["音乐", "电影原声"]);
  if (/备份|backup/.test(lower)) return pick(["系统工具", "备份", "自动化"]);
  if (/清理|垃圾/.test(lower)) return pick(["系统工具", "清理"]);
  if (/诊断|信息收集/.test(lower)) return pick(["系统工具", "诊断"]);
  if (/照片|旅行|日落|风景/.test(lower)) return pick(["生活", "照片", "摄影"]);
  if (/壁纸|星空/.test(lower)) return pick(["壁纸", "风景"]);
  if (/表情包|猫咪|搞笑/.test(lower)) return pick(["表情包", "搞笑"]);
  if (/文档|工作|汇报/.test(lower)) return pick(["工作", "文档"]);
  if (/源码|git|脚本|开发/.test(lower)) return pick(["开发", "自动化"]);
  if (/影视|电影|收藏/.test(lower)) return pick(["娱乐", "电影"]);
  if (itemType === "audio") return pick(["音乐"]);
  if (itemType === "image") return pick(["生活", "照片"]);
  if (itemType === "bat" || itemType === "ps1") return pick(["系统工具", "自动化"]);
  if (itemType === "folder") return pick(["工作", "文档"]);
  return pick(["娱乐"]);
}

type Args = Record<string, unknown>;
const num = (value: unknown): number => Number(value);
const str = (value: unknown): string => String(value);
const ids = (value: unknown): number[] => (value as number[]).map(Number);

/** 本柜自己的成员（关联柜按路径） */
function ownCabinetMembers(cabinetId: number): Set<number> {
  const folder = state.cabinets.find((entry) => entry.id === cabinetId)?.folder_path;
  return folder ? new Set(linkedMembers(folder)) : new Set(state.cabinetItems.get(cabinetId) ?? []);
}

/** 与后端 cabinet_member_ids 同口径：默认本柜 ∪ 全部子孙柜（F16） */
function cabinetMembers(cabinetId: number, includeDescendants = true): Set<number> {
  const out = ownCabinetMembers(cabinetId);
  if (!includeDescendants) return out;
  for (const id of cabinetDescendants(state.cabinets, cabinetId)) {
    for (const member of ownCabinetMembers(id)) out.add(member);
  }
  return out;
}

function demoViewQuery(raw: unknown) {
  const v = (raw ?? {}) as Record<string, unknown>;
  const cabinetId = typeof v.cabinetId === "number" ? v.cabinetId : null;
  const folder = v.scope === "cabinet" ? state.cabinets.find((entry) => entry.id === cabinetId)?.folder_path ?? null : null;
  const members = v.scope === "cabinet" ? cabinetMembers(cabinetId ?? -1, v.cabinetOnlySelf !== true) : null;
  const groups = (x: unknown) => (Array.isArray(x) ? x.map((g) => ids(g)) : []);
  const strOrNull = (x: unknown) => (typeof x === "string" ? x : null);
  return demoView(sortItems(state.items).map(withTags), {
    scope: str(v.scope) || "all",
    members,
    linkedFolder: folder,
    selectedGroups: groups(v.selectedGroups),
    excludedGroups: groups(v.excludedGroups),
    typeFilter: (str(v.typeFilter) || "all") as TypeFilter,
    hideMissing: v.hideMissing === true,
    sortMode: (str(v.sortMode) || "smart") as SortMode,
    showNestedContents: v.showNestedContents === true,
    libraryBrowseRoot: strOrNull(v.libraryBrowseRoot),
    libraryBrowseDir: strOrNull(v.libraryBrowseDir),
    cabinetDir: strOrNull(v.cabinetDir),
    cabinetFlat: v.cabinetFlat === true,
    query: str(v.query),
    search: (scope) => demoSearch(str(v.query), scope, v.hideMissing === true, str(v.typeFilter) || "all"),
  });
}

/** 新建排末尾，与后端 MAX(sort_order) + 1 一致 */
const nextSortOrder = (list: Array<{ sort_order?: number }>): number =>
  list.reduce((max, entry) => Math.max(max, entry.sort_order ?? 0), 0) + 1;

/** 模拟 IPC 往返延迟（毫秒）：默认 50ms 让加载态在演示中可感知；
 *  URL 加 ?demo-latency=<ms> 可拉大窗口（截图巡检捕获首屏骨架屏用），不改动任何命令契约 */
const LATENCY_MS = (() => {
  const raw = new URLSearchParams(window.location.search).get("demo-latency");
  const parsed = raw === null ? NaN : Number(raw);
  return Number.isFinite(parsed) && parsed >= 0 ? parsed : 50;
})();

function latency(ms = LATENCY_MS): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

// ---- 命令分发 ----

async function handle(cmd: string, args: Args): Promise<unknown> {
  switch (cmd) {
    // ---- 项目 ----
    case "get_items":
      return sortItems(state.items).map(withTags);
    case "get_item":
      return withTags(requireItem(num(args.id)));
    case "get_item_visual": {
      const item = requireItem(num(args.id));
      return { path: item.path, icon_path: item.icon_path ?? (item.is_missing ? null : item.path) };
    }
    case "get_items_page": {
      const byId = new Map(state.items.map((item) => [item.id, item] as const));
      return ids(args.ids).flatMap((id) => {
        const item = byId.get(id);
        return item ? [withTags(item)] : [];
      });
    }
    case "get_items_by_ids": {
      const wanted = new Set(ids(args.ids));
      return sortItems(state.items.filter((item) => wanted.has(item.id))).map(withTags);
    }
    case "add_item":
    case "add_items": {
      const paths = cmd === "add_item" ? [str(args.path)] : (args.paths as string[]);
      const context = (args.context ?? {}) as {
        hideFromAllPaths?: string[];
        cabinetId?: number | null;
        tagIds?: number[];
      };
      const hideKeys = new Set((context.hideFromAllPaths ?? []).map(pathKey));
      const cabinetId = typeof context.cabinetId === "number" ? context.cabinetId : null;
      if (cabinetId !== null) {
        const cabinet = requireCabinet(cabinetId);
        if (cabinet.folder_path) {
          const error = "关联文件夹的文件柜内容由文件夹决定";
          return cmd === "add_item"
            ? (() => { throw new Error(error); })()
            : { items: [], failed: paths.map((path) => ({ path, error })), createdCount: 0 };
        }
      }
      const added: Item[] = [];
      const failed: Array<{ path: string; error: string }> = [];
      let createdCount = 0;
      for (const path of paths) {
        // 与真实后端同口径：重复路径合并既有记录（计入 items 但非新建），不算失败
        const existing = state.items.find((item) => pathKey(item.path) === pathKey(path));
        if (existing) {
          if (cabinetId !== null) addDemoCabinetMember(cabinetId, existing.id);
          const extraTags = Array.isArray(context.tagIds) ? context.tagIds : [];
          for (const tagId of extraTags) {
            if (!existing.tagIds.includes(tagId)) existing.tagIds.push(tagId);
          }
          added.push(withTags(existing));
          continue;
        }
        const item: DemoItemSeed = {
          id: state.nextItemId++,
          name: basename(path).replace(/\.[^.]+$/, ""),
          path,
          type: detectType(path),
          icon_path: null,
          created_at: new Date().toISOString(),
          is_favorite: false,
          hide_from_all: hideKeys.has(pathKey(path)),
          tagIds: Array.isArray(context.tagIds) ? [...context.tagIds] : [],
        };
        state.items.push(item);
        if (cabinetId !== null) addDemoCabinetMember(cabinetId, item.id);
        added.push(withTags(item));
        createdCount += 1;
      }
      return cmd === "add_item" ? added[0] : { items: added, failed, createdCount };
    }
    case "remove_item":
    case "remove_items":
    case "remove_items_and_files": {
      const removing = new Set(cmd === "remove_item" ? [num(args.id)] : ids(args.ids));
      if (cmd !== "remove_items_and_files") {
        const roots = watchRootPaths(state.items, [...state.watchedFolderIds], state.cabinets);
        const untracked = planUntrack([...removing], state.items, roots);
        for (const item of state.items) {
          if (removing.has(item.id) && roots.some((root) => isUnderDir(item.path, root)) && !state.ignoredPaths.includes(item.path)) {
            state.ignoredPaths.push(item.path);
          }
        }
        for (const id of untracked.extraIds) removing.add(id);
      }
      state.items = state.items.filter((item) => !removing.has(item.id));
      for (const members of state.cabinetItems.values()) {
        for (const id of removing) members.delete(id);
      }
      if (cmd === "remove_items_and_files") {
        return { removedIds: [...removing], failed: [] };
      }
      return null;
    }
    case "classify_import_paths": {
      const files: string[] = [];
      const folders: string[] = [];
      for (const path of (args.paths as string[]) ?? []) {
        if (!path.trim()) continue;
        if (detectType(path) === "folder") folders.push(path);
        else files.push(path);
      }
      return { files, folders };
    }
    case "list_ignored_paths": {
      const under = args.under ? String(args.under) : null;
      return state.ignoredPaths.filter((path) => under === null || isUnderDir(path, under)).sort();
    }
    case "restore_ignored_paths": {
      const restoring = new Set((args.paths as string[]) ?? []);
      state.ignoredPaths = state.ignoredPaths.filter((path) => !restoring.has(path));
      return null;
    }
    case "get_folder_watch_status":
      return {
        masterEnabled: state.folderWatchMaster,
        activeCount: state.folderWatchMaster ? state.watchedFolderIds.size : 0,
        watchedItemIds: [...state.watchedFolderIds],
      };
    case "set_folder_watch_master":
      state.folderWatchMaster = Boolean(args.enabled);
      return {
        masterEnabled: state.folderWatchMaster,
        activeCount: state.folderWatchMaster ? state.watchedFolderIds.size : 0,
        watchedItemIds: [...state.watchedFolderIds],
      };
    case "set_folder_watch": {
      const item = state.items.find((entry) => entry.id === num(args.itemId));
      if (!item || item.type !== "folder") throw new Error("只能监视文件夹对象");
      if (args.enabled) state.watchedFolderIds.add(item.id);
      else state.watchedFolderIds.delete(item.id);
      return {
        masterEnabled: state.folderWatchMaster,
        activeCount: state.folderWatchMaster ? state.watchedFolderIds.size : 0,
        watchedItemIds: [...state.watchedFolderIds],
      };
    }
    case "expand_folder_import": {
      const paths = ((args.paths as string[]) ?? []).filter((path) => path.trim() && detectType(path) !== "folder");
      return { paths, truncated: false };
    }
    case "set_item_tags":
    case "set_many_item_tags": {
      const changes =
        cmd === "set_item_tags"
          ? [{ itemId: num(args.itemId), tagIds: ids(args.tagIds) }]
          : (args.changes as Array<{ itemId: number; tagIds: number[] }>);
      for (const change of changes) {
        for (const tagId of change.tagIds) requireTag(tagId);
        requireItem(change.itemId).tagIds = [...change.tagIds];
      }
      return null;
    }
    case "update_item_icon":
      requireItem(num(args.itemId)).icon_path = (args.iconPath as string | null) ?? null;
      return null;
    case "launch_item":
      requireItem(num(args.id)).last_used_at = new Date().toISOString();
      return null;
    case "toggle_favorite": {
      const item = requireItem(num(args.id));
      item.is_favorite = !item.is_favorite;
      return item.is_favorite;
    }
    case "set_favorites": {
      const favorite = args.favorite === true;
      for (const id of ids(args.ids)) requireItem(id).is_favorite = favorite;
      return null;
    }
    case "clear_recent_items": {
      let count = 0;
      for (const item of state.items) {
        if (item.last_used_at) {
          item.last_used_at = undefined;
          count += 1;
        }
      }
      return count;
    }
    case "set_item_note": {
      const note = str(args.note).trim();
      if ([...note].length > 2000) throw new Error(`备注最多 2000 字，当前 ${[...note].length} 字`);
      requireItem(num(args.id)).note = note || null;
      return null;
    }
    case "set_item_alias": {
      const alias = str(args.alias).trim();
      if ([...alias].length > 120) throw new Error(`别名最多 120 字，当前 ${[...alias].length} 字`);
      if (/[\u0000-\u001f\u007f]/.test(alias)) throw new Error("别名不能包含换行或控制字符");
      requireItem(num(args.id)).alias = alias || null;
      return null;
    }
    case "rename_items": {
      // 演示版按后端主要规则校验，不触碰磁盘；目标正好是同批另一对象的原名时允许（互换、链式、成环），
      // 内存中一次性计算所有新路径，文件夹改名时其下对象的路径前缀随之替换。
      const report: { renamed: { id: number; oldPath: string; newPath: string }[]; failed: { id: number; error: string }[] } = { renamed: [], failed: [] };
      let planned: { item: DemoItemSeed; newPath: string; newName: string; occupied: boolean }[] = [];
      const targets = new Set<string>();
      for (const { id, newName } of (args.renames as { id: number; newName: string }[]) ?? []) {
        const item = state.items.find((entry) => entry.id === id);
        const name = str(newName);
        const parent = item ? item.path.slice(0, item.path.length - basename(item.path).length) : "";
        const newPath = parent + name;
        let error = !item
          ? `对象不存在（id=${id}）`
          : item.is_missing
          ? "失效对象不能重命名，请先处理失效"
          : !name.trim()
          ? "名称不能为空"
          : /[<>:"/\\|?*\u0000-\u001f]/.test(name)
          ? '名称不能包含 \\ / : * ? " < > | 或控制字符'
          : /[ .]$/.test(name)
          ? "名称不能以空格或点结尾"
          : null;
        if (!error && item && name !== item.name) {
          if (targets.has(newPath.toLowerCase())) error = `与同批其他对象重名：「${name}」`;
          else targets.add(newPath.toLowerCase());
        }
        if (error || !item) {
          report.failed.push({ id, error: error ?? "" });
          continue;
        }
        if (name === item.name) continue;
        const occupied = state.items.some((entry) => entry.id !== id && entry.path.toLowerCase() === newPath.toLowerCase());
        planned.push({ item, newPath, newName: name, occupied });
      }
      // 目标被占用且占用者不是同批会改走的对象时判为已存在；判定会连锁，反复解析直到稳定
      for (;;) {
        const sources = new Set(planned.map((entry) => entry.item.path.toLowerCase()));
        const blocked = planned.filter((entry) => entry.occupied && !sources.has(entry.newPath.toLowerCase()));
        if (blocked.length === 0) break;
        for (const entry of blocked) report.failed.push({ id: entry.item.id, error: `「${entry.newName}」已存在` });
        planned = planned.filter((entry) => !blocked.includes(entry));
      }
      for (const entry of planned) report.renamed.push({ id: entry.item.id, oldPath: entry.item.path, newPath: entry.newPath });
      if (args.dryRun === true) return report;
      // 每个对象取最长的、已改名的祖先（或自身）路径前缀替换
      const moves = planned.map((entry) => ({ from: entry.item.path, to: entry.newPath }));
      const nextPaths = state.items.map((entry) => {
        let path = entry.path;
        let matched = -1;
        for (const move of moves) {
          const lower = entry.path.toLowerCase();
          const prefix = move.from.toLowerCase();
          const hit = lower === prefix || (lower.startsWith(prefix) && /^[\\/]/.test(entry.path.slice(move.from.length)));
          if (hit && move.from.length > matched) {
            matched = move.from.length;
            path = move.to + entry.path.slice(move.from.length);
          }
        }
        return path;
      });
      state.items.forEach((entry, index) => {
        entry.path = nextPaths[index];
      });
      for (const entry of planned) {
        entry.item.name = entry.newName;
        if (entry.item.type !== "folder") {
          // 与后端 classify_by_extension 一致：去掉扩展名的文件归为 exe
          const type = detectType(entry.newPath);
          entry.item.type = type === "folder" ? "exe" : type;
        }
      }
      return report;
    }
    case "rebind_item": {
      const id = num(args.id);
      const item = requireItem(id);
      const newPath = str(args.newPath).trim().replace(/[\\/]+$/, "");
      if (!newPath) throw new Error("目标路径无效，请选择本机可访问的文件或文件夹");
      const oldPath = item.path;
      const newType = detectType(newPath);
      const oldIsFolder = item.type === "folder";
      const newIsFolder = newType === "folder";
      if (oldIsFolder !== newIsFolder) {
        throw new Error(oldIsFolder ? "文件夹对象只能重新绑定到文件夹" : "文件对象不能重新绑定到普通文件夹");
      }
      const normKey = (p: string) => p.replace(/\//g, "\\").replace(/\\+$/, "").toLowerCase();
      const targetKey = normKey(newPath);
      const mergedIds: number[] = [];
      for (const other of [...state.items]) {
        if (other.id === id) continue;
        if ((other.type === "folder") !== newIsFolder) continue;
        if (normKey(other.path) !== targetKey) continue;
        for (const tagId of other.tagIds) {
          if (!item.tagIds.includes(tagId)) item.tagIds.push(tagId);
        }
        for (const [, members] of state.cabinetItems) {
          if (members.has(other.id)) {
            members.delete(other.id);
            members.add(id);
          }
        }
        item.is_favorite = item.is_favorite || other.is_favorite;
        if (!item.note && other.note) item.note = other.note;
        else if (item.note && other.note && item.note !== other.note) item.note = `${item.note}\n${other.note}`;
        if (!item.alias && other.alias) item.alias = other.alias;
        if (!item.icon_path && other.icon_path) item.icon_path = other.icon_path;
        item.hide_from_all = Boolean(item.hide_from_all && other.hide_from_all);
        if (other.last_used_at && (!item.last_used_at || other.last_used_at > item.last_used_at)) {
          item.last_used_at = other.last_used_at;
        }
        mergedIds.push(other.id);
      }
      if (mergedIds.length > 0) {
        const dropSet = new Set(mergedIds);
        state.items = state.items.filter((entry) => !dropSet.has(entry.id));
      }
      item.path = newPath;
      item.name = basename(newPath);
      item.type = newIsFolder ? "folder" : newType;
      item.is_missing = false;
      return {
        item: withTags(item),
        oldPath,
        mergedCount: mergedIds.length,
        mergedIds,
      };
    }
    case "cancel_relocate":
      return 0;
    case "relocate_missing":
      // 演示集中没有可找回的盘符/文件夹，模拟「未找到」；范围参数与桌面端同形（可省略）
      if (args.roots !== undefined && (!Array.isArray(args.roots) || args.roots.length === 0)) {
        throw new Error("请至少选择一个文件夹");
      }
      return { candidates: [] };
    case "confirm_signature_relocations":
      return 0;
    case "open_in_explorer":
    case "open_in_explorer_by_id":
    case "open_object_path":
    case "open_with_dialog":
      return null;
    case "copy_items_as_files":
      return { copied: ids(args.ids).length, missing: 0 };

    // ---- 对象预览 ----
    case "get_object_file_info": {
      const path = str(args.path);
      const type = detectType(path);
      return {
        name: basename(path),
        path,
        item_type: type,
        is_file: type !== "folder",
        is_dir: type === "folder",
        size: type === "folder" ? null : 1_500_000 + (path.length * 97_531) % 8_000_000,
        modified_at_secs: 1_756_000_000,
      };
    }
    case "list_object_directory": {
      const path = str(args.path);
      return (DEMO_DIR_LISTINGS[path] ?? []).map((entry) => ({
        ...entry,
        path: `${path}\\${entry.name}`,
      }));
    }
    case "get_audio_preview": {
      const path = str(args.path);
      const meta = DEMO_AUDIO_META[path];
      if (!meta) throw new Error("无法读取音频信息（演示数据未覆盖该文件）");
      return {
        duration_ms: meta.duration_ms,
        sample_rate: meta.sample_rate,
        encoding: meta.encoding,
        bitrate_kbps: meta.bitrate_kbps,
        bit_depth: meta.encoding === "FLAC" ? 24 : null,
        channels: meta.channels,
        title: meta.title,
        artist: meta.artist,
        album: meta.album,
        album_cover_data_url: demoAlbumCover(path),
      };
    }

    // ---- 标签 ----
    case "get_tags":
      return [...state.tags].sort((a, b) => compareSortOrder(a, b) || a.name.localeCompare(b.name, "zh-Hans-CN"));
    case "add_tag": {
      const tag: Tag = { id: state.nextTagId++, name: str(args.name), color: str(args.color), sort_order: nextSortOrder(state.tags) };
      state.tags.push(tag);
      return tag;
    }
    case "reorder_tags":
      state.tags = applySortOrder(state.tags, ids(args.ids));
      return null;
    case "update_tag": {
      const tag = requireTag(num(args.id));
      tag.name = str(args.name);
      tag.color = str(args.color);
      return null;
    }
    case "recolor_tags_and_cabinets": {
      const hex = /^#[0-9a-fA-F]{6}$/;
      const tagPatches = (Array.isArray(args.tags) ? args.tags : []) as Array<{ id: unknown; color: unknown }>;
      const cabinetPatches = (Array.isArray(args.cabinets) ? args.cabinets : []) as Array<{
        id: unknown;
        color: unknown;
      }>;
      for (const patch of [...tagPatches, ...cabinetPatches]) {
        if (!hex.test(str(patch.color))) {
          throw new Error(`颜色格式无效（须为 #RRGGBB）：${str(patch.color)}`);
        }
      }
      for (const patch of tagPatches) requireTag(num(patch.id));
      for (const patch of cabinetPatches) requireCabinet(num(patch.id));
      for (const patch of tagPatches) requireTag(num(patch.id)).color = str(patch.color);
      for (const patch of cabinetPatches) requireCabinet(num(patch.id)).color = str(patch.color);
      return null;
    }
    case "reconcile_items": {
      // demo 无真实文件系统，对账恒无写入（与真实后端的「无写入不发事件」对齐）
      return { changed: false, marked_missing: 0, relocated: 0, cleared: 0, elapsed_ms: 0 };
    }
    case "remove_tag": {
      const id = num(args.id);
      state.tags = state.tags.filter((tag) => tag.id !== id);
      state.relations = state.relations.filter((rel) => rel.parentId !== id && rel.childId !== id);
      for (const item of state.items) {
        item.tagIds = item.tagIds.filter((tagId) => tagId !== id);
      }
      return null;
    }
    case "get_tag_relations":
      return state.relations;
    case "add_tag_relation": {
      const parentId = num(args.parentId);
      const childId = num(args.childId);
      requireTag(parentId);
      requireTag(childId);
      if (createsCycle(parentId, childId)) throw new Error("无法添加：该关系会形成循环继承");
      if (!state.relations.some((rel) => rel.parentId === parentId && rel.childId === childId)) {
        state.relations.push({ parentId, childId });
      }
      return null;
    }
    case "move_tag_parent": {
      const childId = num(args.childId);
      const from = args.fromParentId == null ? null : num(args.fromParentId);
      const to = args.toParentId == null ? null : num(args.toParentId);
      if (from === to) return null;
      requireTag(childId);
      if (to !== null) {
        if (to === childId) throw new Error("标签不能成为自己的父级");
        requireTag(to);
        if (createsCycle(to, childId)) throw new Error("该关系会形成循环（目标标签是被拖标签的后代）");
      }
      if (from !== null && !state.relations.some((rel) => rel.parentId === from && rel.childId === childId)) {
        throw new Error("原父子关系已不存在，请刷新后重试");
      }
      state.relations = state.relations.filter((rel) => !(from !== null && rel.parentId === from && rel.childId === childId));
      if (to !== null && !state.relations.some((rel) => rel.parentId === to && rel.childId === childId)) {
        state.relations.push({ parentId: to, childId });
      }
      return null;
    }
    case "remove_tag_relation": {
      const parentId = num(args.parentId);
      const childId = num(args.childId);
      state.relations = state.relations.filter(
        (rel) => !(rel.parentId === parentId && rel.childId === childId),
      );
      return null;
    }

    // ---- 搜索 ----
    case "search_items": {
      const query = str(args.query).toLowerCase();
      const tagFilter = new Set(ids(args.tagIds));
      const includeDescendants = args.includeDescendants !== false;
      return sortItems(
        state.items.filter((item) => {
          const tags = state.tags.filter((tag) => item.tagIds.includes(tag.id));
          const matchesQuery =
            !query ||
            item.name.toLowerCase().includes(query) ||
            item.path.toLowerCase().includes(query) ||
            tags.some((tag) => tag.name.toLowerCase().includes(query));
          const matchesTags =
            tagFilter.size === 0 ||
            [...tagFilter].every((id) => {
              const allowed = includeDescendants ? descendantsOf(id) : new Set([id]);
              return item.tagIds.some((tagId) => allowed.has(tagId));
            });
          return matchesQuery && matchesTags;
        }),
      ).map(withTags);
    }
    case "read_synonyms":
      return [
        ["图片", "照片", "图像", "相片"],
        ["音乐", "歌曲", "音频", "歌"],
        ["游戏", "game"],
        ["电影", "影片", "影视"],
        ["文档", "文件", "资料"],
        ["浏览器", "browser"],
        ["源码", "代码", "编程"],
        ["清理", "垃圾"],
        ["备份", "backup"],
        ["壁纸", "桌面"],
      ];

    // ---- Mod 网络原语 ----
    case "net_fetch":
      return { status: 200, headers: { "content-type": "application/json" }, body: btoa("{}") };

    // ---- 文件柜 ----
    case "get_cabinets":
      return [...state.cabinets].sort((a, b) => compareSortOrder(a, b) || a.name.localeCompare(b.name, "zh-Hans-CN"));
    case "reorder_cabinets":
      state.cabinets = applySortOrder(state.cabinets, ids(args.ids));
      return null;
    case "add_cabinet": {
      const cabinet: Cabinet = {
        id: state.nextCabinetId++,
        name: str(args.name),
        color: str(args.color),
        created_at: new Date().toISOString(),
        folder_path: null,
        folder_truncated: false,
        sort_order: nextSortOrder(state.cabinets),
        parent_id: null,
      };
      state.cabinets.push(cabinet);
      state.cabinetItems.set(cabinet.id, new Set());
      return cabinet;
    }
    case "update_cabinet": {
      const cabinet = requireCabinet(num(args.id));
      cabinet.name = str(args.name);
      cabinet.color = str(args.color);
      return null;
    }
    case "remove_cabinet": {
      const id = num(args.id);
      const parent = requireCabinet(id).parent_id ?? null;
      state.cabinets = state.cabinets
        .filter((cabinet) => cabinet.id !== id)
        .map((cabinet) => (cabinet.parent_id === id ? { ...cabinet, parent_id: parent } : cabinet));
      state.cabinetItems.delete(id);
      return null;
    }
    case "set_cabinet_parent": {
      const cabinet = requireCabinet(num(args.id));
      const parent = args.parentId == null ? null : num(args.parentId);
      if (parent !== null) {
        const target = requireCabinet(parent);
        if (parent === cabinet.id) throw new Error("不能把文件柜放进它自己");
        if (target.folder_path) throw new Error("关联文件夹的文件柜只能在最底层，不能再放入子柜");
        if (cabinetDescendants(state.cabinets, cabinet.id).has(parent)) throw new Error("不能把文件柜放进它自己的子柜");
      }
      cabinet.parent_id = parent;
      return null;
    }
    case "set_cabinet_folder": {
      const cabinet = requireCabinet(num(args.id));
      const rawFolder = args.folder == null ? null : str(args.folder); const folder = rawFolder == null ? null : (rawFolder.startsWith("/") && !rawFolder.startsWith("//") ? (rawFolder.replace(/\/+$/, "") || "/") : rawFolder.replace(/\//g, "\\").replace(/\\+$/, ""));
      if (folder === null) {
        if (cabinet.folder_path !== null) state.cabinetItems.set(cabinet.id, new Set(linkedMembers(cabinet.folder_path)));
        cabinet.folder_path = null;
        cabinet.folder_state = null;
        return null;
      }
      if (state.cabinets.some((entry) => entry.parent_id === cabinet.id)) {
        throw new Error("该文件柜包含子柜；关联文件夹的文件柜只能在最底层，请先移走子柜");
      }
      if (state.cabinets.some((entry) => entry.id !== cabinet.id && entry.folder_path?.toLowerCase() === folder.toLowerCase())) {
        throw new Error("该文件夹已关联到其他文件柜");
      }
      cabinet.folder_path = folder;
      cabinet.folder_truncated = false;
      cabinet.folder_state = "ok";
      state.cabinetItems.set(cabinet.id, new Set());
      return null;
    }
    case "add_item_to_cabinet":
    case "add_items_to_cabinet": {
      const cabinetId = num(args.cabinetId);
      if (requireCabinet(cabinetId).folder_path !== null) throw new Error("关联文件夹的文件柜内容由文件夹决定");
      const members = state.cabinetItems.get(cabinetId)!;
      const itemIds = cmd === "add_item_to_cabinet" ? [num(args.itemId)] : ids(args.itemIds);
      for (const id of itemIds) {
        requireItem(id);
        members.add(id);
      }
      return null;
    }
    case "remove_item_from_cabinet":
    case "remove_items_from_cabinet": {
      const cabinetId = num(args.cabinetId);
      if (requireCabinet(cabinetId).folder_path !== null) throw new Error("关联文件夹的文件柜内容由文件夹决定");
      const members = state.cabinetItems.get(cabinetId);
      const itemIds = cmd === "remove_item_from_cabinet" ? [num(args.itemId)] : ids(args.itemIds);
      for (const id of itemIds) members?.delete(id);
      return null;
    }
    case "get_cabinet_items": {
      const members = cabinetMembers(num(args.cabinetId), args.includeDescendants !== false);
      return sortItems(state.items.filter((item) => members.has(item.id))).map(withTags);
    }
    case "get_cabinet_item_counts": {
      const pairs: [number, number][] = [];
      for (const cabinet of state.cabinets) pairs.push([cabinet.id, cabinetMembers(cabinet.id).size]);
      return pairs;
    }

    // ---- 设置 ----
    case "get_app_version":
      return VERSION;
    case "get_current_theme":
      return state.settings.get("theme") ?? "7f47aab2-74bb-4c77-b99b-550f0acf3c9c";
    case "set_current_theme":
      state.settings.set("theme", str(args.themeId));
      return null;
    case "get_desktop_settings":
      return structuredClone(state.desktop);
    case "get_launch_mode":
      return "show";
    // 收纳 / 资源管理器右键菜单：演示模式没有资源管理器与第二个实例
    case "collect_session":
    case "get_collect_preference":
      return null;
    case "clipboard_collect_candidates":
      return [];
    case "collect_submit":
      throw new Error("演示模式不支持收纳");
    case "collect_finish":
      return null;
    case "set_collect_preference":
      return (args?.preference as unknown) ?? null;
    case "get_shell_integration":
      return { supported: false, enabled: false, partial: false, registeredExe: null, currentExe: "", exeMatches: false, sendTo: false, verbs: [false, false, false] };
    case "set_shell_integration":
      throw new Error("演示模式不支持资源管理器右键菜单");
    case "get_win11_menu":
      return { supported: false, reason: "演示模式不支持", enabled: false, registered: false, registeredVersion: null, privilege: "standard", bundledVersion: "0.0.0.0" };
    case "set_win11_menu":
      throw new Error("演示模式不支持 Win11 右键菜单");
    // 钉住视图：演示模式只保存设置（没有第二个窗口）
    case "get_pin_settings":
      return structuredClone(state.desktop.pin);
    case "set_pin_settings": {
      const next = args.settings as DesktopSettings["pin"];
      if (next.source) {
        if (next.source.kind === "tag") requireTag(next.source.id);
        else requireCabinet(next.source.id);
      } else if (next.enabled) {
        throw new Error("请先选择钉住视图要显示的标签或文件柜");
      }
      state.desktop.pin = structuredClone(next);
      return structuredClone(next);
    }
    case "pin_state":
      return { surface: "search", settings: structuredClone(state.desktop.pin), drawer: "collapsed" };
    case "pin_diag":
      return { view: { surface: "search", settings: structuredClone(state.desktop.pin), drawer: "collapsed" }, hookInstalled: false, countsAsVisible: true };
    case "pin_items": {
      const source = state.desktop.pin.source;
      if (!source) return { source: null, title: null, total: 0, items: [] };
      let members: Set<number>;
      let title: string;
      if (source.kind === "cabinet") {
        const cabinet = state.cabinets.find((c) => c.id === source.id);
        if (!cabinet) return { source, title: null, total: 0, items: [] };
        members = cabinetMembers(source.id);
        title = cabinetPathLabel(state.cabinets, source.id);
      } else {
        const tag = state.tags.find((t) => t.id === source.id);
        if (!tag) return { source, title: null, total: 0, items: [] };
        const tagIds = descendantsOf(source.id);
        members = new Set(state.items.filter((item) => item.tagIds.some((id) => tagIds.has(id))).map((item) => item.id));
        title = tag.name;
      }
      const items = sortItems(state.items.filter((item) => members.has(item.id))).map(withTags);
      return { source, title, total: items.length, items: items.slice(0, 500) };
    }
    case "pin_expand":
    case "pin_collapse":
      return false;
    case "pin_handle_color":
    case "pin_handle_chrome":
      return null;
    case "set_glass_dark":
      if (typeof document !== "undefined") {
        document.documentElement.setAttribute("data-acrylic", "");
        document.documentElement.setAttribute("data-web-glass", "");
      }
      return null;
    // 快速搜索窗：演示模式没有第二个窗口
    case "quick_open":
    case "quick_hide":
    case "quick_locate_in_main":
      return null;
    // 演示模式没有 Rust 后端：搜索只做名称/别名/标签名的不分大小写子串匹配（演示桩，不是产品搜索语义）
    case "quick_search": {
      const hits = demoSearch(str(args.query), null, args.hideMissing === true, "all");
      const limit = typeof args.limit === "number" ? args.limit : 50;
      const byId = new Map(state.items.map((item) => [item.id, item]));
      return {
        total: hits.length,
        indexed: state.items.length,
        items: hits.slice(0, limit).map((id) => withTags(byId.get(id)!)),
      };
    }
    case "view_query": {
      const result = demoViewQuery(args.args);
      const byId = new Map(state.items.map((item) => [item.id, item] as const));
      const items = result.ids.slice(0, 50).flatMap((id) => {
        const item = byId.get(id);
        return item ? [withTags(item)] : [];
      });
      return { ...result, items };
    }
    case "view_typeahead": {
      const text = str(args.text);
      const { ids: viewIds } = demoViewQuery(args.args);
      const byId = new Map(state.items.map((item) => [item.id, item.name.toLowerCase()] as const));
      let substring: number | null = null;
      for (const id of viewIds) {
        const name = byId.get(id) ?? "";
        if (name.startsWith(text)) return id;
        if (substring === null && name.includes(text)) substring = id;
      }
      return substring;
    }
    case "browse_target": {
      const all = state.items.map(withTags);
      const item = all.find((it) => it.id === Number(args.id));
      return item ? browseTargetForItem(item, all) : null;
    }
    case "library_stats": {
      const groups = Array.isArray(args.tagGroups) ? (args.tagGroups as [number, number[]][]) : [];
      return demoLibraryStats(state.items.map(withTags), groups);
    }
    case "search_warm":
    case "search_index_stats":
      return { entries: state.items.length, builds: 0, lastBuildMs: 0, lastBuildNewTexts: 0, cachedTexts: 0, approxBytes: 0 };
    case "wake_data_sync":
      return null;
    case "set_hotkey": {
      const action = str(args.action);
      const entry = state.desktop.hotkeys.find((h) => h.action === action);
      if (!entry) throw new Error(`未知的快捷键动作「${action}」`);
      const next = typeof args.shortcut === "string" && args.shortcut.trim() ? args.shortcut.trim() : null;
      if (next && !/(^|\+)(Ctrl|Control|Alt|Super)(\+|$)/i.test(next)) {
        throw new Error(`全局快捷键「${next}」至少要包含 Ctrl、Alt 或 Win 之一，避免拦截日常输入`);
      }
      entry.accelerator = next;
      entry.error = null;
      return structuredClone(state.desktop);
    }
    case "set_close_action": {
      const action = str(args.action);
      if (action !== "exit" && action !== "tray") throw new Error(`未知的关闭行为「${action}」，只能是 exit 或 tray`);
      state.desktop.closeAction = action;
      state.desktop.trayActive = action === "tray" || state.desktop.minimizeToTray;
      return structuredClone(state.desktop);
    }
    case "set_minimize_to_tray": {
      const enabled = Boolean(args.enabled);
      state.desktop.minimizeToTray = enabled;
      state.desktop.trayActive = state.desktop.closeAction === "tray" || enabled;
      return structuredClone(state.desktop);
    }
    case "set_autostart": {
      state.desktop.autostart = Boolean(args.enabled);
      return structuredClone(state.desktop);
    }
    case "set_hotkey_ignore_fullscreen":
      state.desktop.ignoreFullscreen = Boolean(args.enabled);
      return structuredClone(state.desktop);
    case "set_quick_options": {
      const options = args.options as { hideOnBlur?: unknown; keepInput?: unknown; monitor?: unknown };
      if (options.monitor !== "cursor" && options.monitor !== "main") throw new Error(`未知的显示器选项「${String(options.monitor)}」`);
      state.desktop.quick = {
        hideOnBlur: Boolean(options.hideOnBlur),
        keepInput: Boolean(options.keepInput),
        monitor: options.monitor,
      };
      return structuredClone(state.desktop);
    }
    case "get_setting":
      return state.settings.get(str(args.key)) ?? null;
    case "set_setting":
      state.settings.set(str(args.key), str(args.value));
      return null;
    case "check_version_migration":
      // 演示模式无版本变迁，永不弹迁移提示
      return null;

    // ---- 数据目录 / 备份 ----
    case "get_data_directory_info":
      return {
        saveDir: DEMO_SAVE_DIR,
        defaultSaveDir: DEMO_SAVE_DIR,
        isCustom: false,
        dbSizeBytes: 188_416,
        backupsDir: `${DEMO_SAVE_DIR}\\Backups`,
      };
    case "set_data_directory":
    case "reset_data_directory":
      return null;
    case "backup_data":
      return `${DEMO_SAVE_DIR}\\Backups\\taglauncher-backup-${Date.now()}.db`;
    case "export_data":
      return null;
    case "import_data":
      return `${DEMO_SAVE_DIR}\\Backups\\taglauncher-backup-safety.db`;
    case "restart_app":
      return null;

    // ---- WebDAV 云同步 ----
    case "sync_get_config":
      return {
        url: state.sync.url,
        username: state.sync.username,
        password: "",
        hasPassword: state.sync.password.length > 0,
        remoteDir: state.sync.remoteDir,
        autoSync: state.sync.autoSync,
        lastSyncTs: state.sync.lastSyncTs,
      };
    case "sync_set_config": {
      const config = args.config as { url: string; username: string; password: string; remoteDir: string; autoSync: boolean };
      state.sync.url = config.url;
      state.sync.username = config.username;
      if (config.password) state.sync.password = config.password;
      state.sync.remoteDir = config.remoteDir;
      state.sync.autoSync = config.autoSync;
      return null;
    }
    case "sync_clear_password":
      state.sync.password = "";
      return null;
    case "sync_test_connection":
      return "连接成功，远端目录已就绪（演示环境模拟）";
    case "sync_list_backups":
      return [
        { name: "taglauncher-20260825-220000.db", sizeBytes: 184_320, modified: "Tue, 25 Aug 2026 22:00:00 GMT" },
        { name: "taglauncher-20260818-220000.db", sizeBytes: 180_224, modified: "Tue, 18 Aug 2026 22:00:00 GMT" },
      ];
    case "sync_backup_now": {
      const name = `taglauncher-${new Date().toISOString().slice(0, 10).replace(/-/g, "")}-demo.db`;
      state.sync.lastSyncTs = Math.floor(Date.now() / 1000);
      return name;
    }
    case "sync_restore":
      return `${DEMO_SAVE_DIR}\\Backups\\taglauncher-backup-safety.db`;

    // ---- 在线更新 ----
    case "update_check":
      return {
        currentVersion: VERSION,
        latestVersion: VERSION,
        hasUpdate: false,
        releaseUrl: "https://github.com/ryuuji3/tag-launcher/releases",
        releaseNotes: "",
        installerUrl: "",
        installerSize: 0,
      };

    // ---- AI 自动打标 ----
    // 演示环境没有随附的 tl 命令行
    case "get_cli_integration_info":
      return { cli_available: false, cli_path: "" };
    case "ai_get_config":
      return { ...state.ai, apiKey: "", hasApiKey: state.ai.apiKey.length > 0 };
    case "ai_set_config": {
      const config = args.config as typeof state.ai;
      if (config.apiKey) state.ai.apiKey = config.apiKey;
      state.ai.baseUrl = config.baseUrl;
      state.ai.model = config.model;
      state.ai.autoTagOnAdd = config.autoTagOnAdd;
      state.ai.maxTags = config.maxTags;
      state.ai.allowNewTags = config.allowNewTags;
      state.ai.extraPrompt = config.extraPrompt;
      return null;
    }
    case "ai_clear_api_key":
      state.ai.apiKey = "";
      return null;
    case "ai_test_connection":
      return `连接成功，模型回显：${state.ai.model}（演示环境模拟）`;
    case "ai_suggest_tags": {
      const existing = (args.existingTags as string[]) ?? [];
      const suggestions = aiSuggest(str(args.name), str(args.itemType), state.ai.maxTags);
      const allowed = new Set(existing);
      const filtered = suggestions.filter((name) => allowed.has(name));
      return state.ai.allowNewTags ? suggestions : filtered;
    }

    // ---- Mod 管理 ----
    case "get_mods":
      return state.mods;
    case "get_custom_themes":
      return { themes: [] as ThemeDefinition[], errors: [] };
    case "get_theme_directory_info":
      return {
        themes_dir: `${DATA_DIR}\\Themes`,
        root_dir: DATA_DIR,
        mods_dir: `${DATA_DIR}\\Mods`,
        save_dir: DEMO_SAVE_DIR,
      };
    case "install_theme_file":
      throw new Error("演示模式：主题导入已禁用（文件对话框为模拟环境）");
    case "export_theme_file": {
      const theme = args.theme as ThemeDefinition;
      return { theme, file_name: `${theme.id}.json`, json: JSON.stringify(theme, null, 2) };
    }
    case "get_mod_load_errors":
      return [];
    case "get_mod_content":
      return "";
    case "get_mod_dir":
      return state.mods.find((mod) => mod.id === str(args.modId))?.path ?? `${DATA_DIR}\\Mods\\${str(args.modId)}`;
    case "enable_mod":
    case "disable_mod": {
      const mod = state.mods.find((entry) => entry.id === str(args.modId));
      if (mod) mod.enabled = cmd === "enable_mod";
      return null;
    }
    case "delete_mod":
      state.mods = state.mods.filter((mod) => mod.id !== str(args.modId));
      return null;
    case "get_mod_install_state":
      return "unchanged";
    case "mark_mod_version":
      return null;
    case "import_mod":
      throw new Error("演示模式：Mod 导入已禁用（文件对话框为模拟环境）");
    case "export_mod":
      return `${DATA_DIR}\\Exports\\${str(args.modId)}.zip`;

    // ---- Mod 数据存储 ----
    case "mod_kv_get":
      return state.modKv.get(`${str(args.modId)}:${str(args.key)}`) ?? null;
    case "mod_kv_set":
      state.modKv.set(`${str(args.modId)}:${str(args.key)}`, str(args.value));
      return null;
    case "mod_kv_remove":
      state.modKv.delete(`${str(args.modId)}:${str(args.key)}`);
      return null;
    case "mod_records_list": {
      const records = state.modRecords.get(`${str(args.modId)}:${str(args.collection)}`);
      return records ? [...records.values()] : [];
    }
    case "mod_record_put": {
      const key = `${str(args.modId)}:${str(args.collection)}`;
      const records = state.modRecords.get(key) ?? new Map<string, string>();
      records.set(str(args.id), str(args.value));
      state.modRecords.set(key, records);
      return null;
    }
    case "mod_record_remove":
      state.modRecords.get(`${str(args.modId)}:${str(args.collection)}`)?.delete(str(args.id));
      return null;

    // ---- Mod 文件系统 ----
    case "read_mod_file":
      return state.modFiles.get(`${str(args.modId)}:${str(args.relativePath)}`) ?? "";
    case "read_mod_file_bytes":
      return [];
    case "write_mod_file":
      state.modFiles.set(`${str(args.modId)}:${str(args.relativePath)}`, str(args.content));
      return null;
    case "write_mod_file_bytes":
      return null;
    case "list_mod_files":
      return [];
    case "remove_mod_file":
      state.modFiles.delete(`${str(args.modId)}:${str(args.relativePath)}`);
      return null;

    // 手动刷新的图标失败标记清除：演示后端无图标负缓存，直接成功
    case "clear_icon_none_markers":
      return null;

    default:
      throw new Error(`演示后端未实现命令：${cmd}`);
  }
}

/** demo 版 invoke：统一加模拟延迟后分发到内存后端 */
export async function handleInvoke<T>(cmd: string, args?: Args): Promise<T> {
  await latency();
  return (await handle(cmd, args ?? {})) as T;
}
