// ============================================================================
// quick/QuickApp.tsx — 全局快速搜索窗
// ============================================================================
// 预创建、隐藏常驻：不加载全量对象，每次输入向后端 quick_search 取前 50 条
// （与主窗同一个 Rust 内存索引，结果从索引直接组装，不走 SQLite）；唤出时只做聚焦。
// 键位：↑↓ 选择 · Enter 打开 · Ctrl+Enter 显示位置 · Ctrl+Shift+C 复制路径 ·
//       Alt+Enter 在主窗定位 · Ctrl+T 打标签 · Esc 先清空再收起。
// ============================================================================

import { Fragment, memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import * as db from "../lib/db";
import { latestOnly, SKIPPED } from "../lib/latestOnly";
import { announceWindowWrite, onAnyDataChanged } from "../lib/dataSync";
import { formatPathCopy, isImeKeyboardEvent } from "../lib/itemQuery";
import { itemDisplayName } from "../lib/itemDisplay";
import { getTypeLabel, truncatePathMiddle } from "../lib/itemUtils";
import { loadWorkspacePrefs, PREFS_KEY, type SearchMode } from "../stores/appStore";
import { applyThemeSnapshot, parseThemeSnapshot, THEME_SNAPSHOT_KEY } from "../lib/themeSnapshot";
import type { ItemWithTags, Tag } from "../types";
import { filterTagChoices, QUICK_RESULT_LIMIT, quickKeyAction, stepIndex, toggledTagIds } from "./quickModel";
import { recordQuickLoad, recordQuickMemory, recordQuickQuery, recordQuickSummon } from "./quickPerf";
import { QUICK_COLLECT_EVENT, type CollectSession } from "../lib/collect";
import { QuickCollect } from "./QuickCollect";
import { ItemTypeIcon, ItemVisualIcon } from "../components/ItemVisualIcon";
import type { PinViewState } from "../lib/desktopShortcut";
import { isMacPlatform } from "../lib/platform";
import { PinView } from "./PinView";

export const QUICK_SHOWN_EVENT = "quick-shown";
/** 只给前 N 条取缩略图/程序图标（§3.3 数据投影），其余行只画类型图标，不发 IPC */
export const QUICK_ICON_LIMIT = 20;
/** 首帧只画刚满一屏的行（12×3.4em 已盖住 440 窗的列表区），下一帧再补屏外行。 */
export const FIRST_FRAME_ROWS = 12;
/** 后端切换 WebView2 内存目标后发来（只做记录，供 E2E 断言） */
export const QUICK_MEMORY_EVENT = "quick-memory-level";
export const THEME_SNAPSHOT_APPLIED_EVENT = "taglauncher:theme-snapshot-applied";

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

function readPrefs(): { searchMode: SearchMode; hideMissing: boolean } {
  const prefs = loadWorkspacePrefs();
  return { searchMode: prefs.searchMode ?? "all", hideMissing: prefs.hideMissing ?? false };
}

function useThemeFollower() {
  useEffect(() => {
    const apply = (raw: string | null) => {
      const snapshot = parseThemeSnapshot(raw);
      if (snapshot) {
        applyThemeSnapshot(snapshot);
        const dark = document.documentElement.getAttribute("data-scheme") === "dark";
        void db.setGlassDark(dark).catch(() => {});
        window.dispatchEvent(new Event(THEME_SNAPSHOT_APPLIED_EVENT));
        return;
      }
      void import("../themes/tokens").then(({ DEFAULT_THEME_VARIABLES }) => {
        if (localStorage.getItem(THEME_SNAPSHOT_KEY)) return;
        const vars = Object.fromEntries(Object.entries(DEFAULT_THEME_VARIABLES).map(([k, v]) => [`--${k}`, v]));
        applyThemeSnapshot({ vars, attrs: {} });
        const dark = document.documentElement.getAttribute("data-scheme") === "dark";
        void db.setGlassDark(dark).catch(() => {});
        window.dispatchEvent(new Event(THEME_SNAPSHOT_APPLIED_EVENT));
      });
    };
    apply(localStorage.getItem(THEME_SNAPSHOT_KEY));
    const onStorage = (e: StorageEvent) => {
      if (e.key === THEME_SNAPSHOT_KEY) apply(e.newValue);
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, []);
}

interface TagPickerState {
  item: ItemWithTags;
  filter: string;
  index: number;
  orderedIds: number[];
  activeIds: Set<number>;
  tags: Tag[];
}

/** 收纳会话：窗口刚创建时可能错过事件，挂载时先拉一次；之后按 quick-collect 事件更新 */
function useCollectSession(): [CollectSession | null, (id: number) => void, boolean] {
  const [session, setSession] = useState<CollectSession | null>(null);
  const [ready, setReady] = useState(false);
  useEffect(() => {
    let disposed = false;
    let stop: (() => void) | undefined;
    void db.collectSession().then((s) => {
      if (!disposed) {
        if (s) setSession(s);
        setReady(true);
      }
    }).catch(() => { if (!disposed) setReady(true); });
    void listen<CollectSession | null>(QUICK_COLLECT_EVENT, (event) => {
      setSession(event.payload ?? null);
      setReady(true);
    })
      .then((fn) => {
        if (disposed) fn();
        else stop = fn;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      stop?.();
    };
  }, []);
  return [session, useCallback((id: number) => setSession((s) => (s && s.id === id ? null : s)), []), ready];
}

function useQuickDrop(): { dragging: number | null; dropError: string | null } {
  const [dragging, setDragging] = useState<number | null>(null);
  const [dropError, setDropError] = useState<string | null>(null);
  useEffect(() => {
    let disposed = false;
    let stop: (() => void) | undefined;
    void getCurrentWebview()
      .onDragDropEvent((event) => {
        const p = event.payload;
        if (p.type === "enter") {
          setDropError(null);
          setDragging(p.paths.length);
        } else if (p.type === "over") {
          setDragging((n) => n ?? 0);
        } else if (p.type === "leave") {
          setDragging(null);
        } else if (p.type === "drop") {
          setDragging(null);
          if (p.paths.length === 0) return;
          void db.collectSubmit(p.paths).catch((e: unknown) => setDropError(errorText(e)));
        }
      })
      .then((fn) => {
        if (disposed) fn();
        else stop = fn;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      stop?.();
    };
  }, []);
  return { dragging, dropError };
}

export const PIN_SURFACE_EVENT = "pin-surface";

export function setSurface(surface: "search" | "pin"): void {
  document.documentElement.dataset.surface = surface;
}

function usePinView(): PinViewState | null {
  const [view, setView] = useState<PinViewState | null>(null);
  useEffect(() => {
    let disposed = false;
    let stop: (() => void) | undefined;
    let seq = 0;
    const apply = (v: PinViewState) => {
      if (disposed) return;
      setSurface(v.surface);
      setView(v);
    };
    void listen<PinViewState>(PIN_SURFACE_EVENT, (event) => {
      seq += 1;
      apply(event.payload);
    })
      .then((fn) => {
        if (disposed) {
          fn();
          return;
        }
        stop = fn;
        const fetchSeq = seq;
        void db.pinState().then((v) => {
          if (disposed || seq !== fetchSeq) return;
          apply(v);
        }).catch(() => {});
      })
      .catch(() => {
        if (disposed) return;
        const fetchSeq = seq;
        void db.pinState().then((v) => {
          if (disposed || seq !== fetchSeq) return;
          apply(v);
        }).catch(() => {});
      });
    return () => {
      disposed = true;
      stop?.();
    };
  }, []);
  return view;
}

const HighlightName = memo(function HighlightName({ text, query }: { text: string; query: string }) {
  const q = query.trim();
  if (!q) return <>{text}</>;
  const j = text.toLowerCase().indexOf(q.toLowerCase());
  if (j < 0) return <>{text}</>;
  return (
    <>
      {j > 0 ? text.slice(0, j) : null}
      <mark className="quick-mark">{text.slice(j, j + q.length)}</mark>
      {text.slice(j + q.length)}
    </>
  );
});

const QuickResultRow = memo(function QuickResultRow({
  item,
  highlightQuery,
  selected,
  showGroup,
  groupLabel,
  hoverIndex,
  visual,
  iconsReady,
  onHoverIndex,
  onLaunch,
}: {
  item: ItemWithTags;
  highlightQuery: string;
  selected: boolean;
  showGroup: boolean;
  groupLabel: string;
  hoverIndex: number;
  visual: boolean;
  iconsReady: boolean;
  onHoverIndex: (index: number) => void;
  onLaunch: (item: ItemWithTags) => void;
}) {
  const name = itemDisplayName(item);
  const pathShort = truncatePathMiddle(item.path);
  return (
    <Fragment>
      {showGroup && <li className="quick-group" role="presentation">{groupLabel}</li>}
      <li
        role="option"
        aria-selected={selected}
        data-testid="quick-result"
        data-item-id={item.id}
        className={`quick-row${item.is_missing ? " quick-missing" : ""}`}
        onMouseEnter={() => onHoverIndex(hoverIndex)}
        onMouseDown={(e) => e.preventDefault()}
        onDoubleClick={() => onLaunch(item)}
      >
        <span className="quick-icon" data-testid="quick-result-icon" data-visual={visual ? "visual" : "type"}>
          {visual && iconsReady
            ? <ItemVisualIcon item={item} emojiClass="" imageClass="quick-icon-img" />
            : <ItemTypeIcon item={item} emojiClass="" />}
        </span>
        <span className="quick-name" title={name}>
          <HighlightName text={name} query={highlightQuery} />
        </span>
        {item.tags.length > 0 && (
          <span className="quick-tags" title={item.tags.map((t) => t.name).join(" · ")}>{item.tags.slice(0, 3).map((t) => t.name).join(" · ")}</span>
        )}
        <span className="quick-path" title={item.path}>{pathShort}</span>
      </li>
    </Fragment>
  );
});

export function QuickApp() {
  const [collect, closeCollect, collectReady] = useCollectSession();
  const { dragging, dropError } = useQuickDrop();
  const pin = usePinView();
  const [searchArmed, setSearchArmed] = useState(false);
  useEffect(() => {
    if (pin && pin.surface === "search") setSearchArmed(true);
  }, [pin]);
  return (
    <>
      {pin && pin.settings.enabled && pin.settings.source && <PinView view={pin} />}
      {collect ? <QuickCollectShell session={collect} onClose={closeCollect} /> : <QuickSearch dropError={dropError} armed={searchArmed} collectReady={collectReady} />}
      {dragging !== null && (
        <div className="quick-drop-overlay" data-testid="quick-drop-overlay">
          {dragging > 0 ? `松开即收纳 ${dragging} 项` : "松开即收纳"}
        </div>
      )}
    </>
  );
}

function QuickCollectShell({ session, onClose }: { session: CollectSession; onClose: (id: number) => void }) {
  useThemeFollower();
  return <QuickCollect key={session.id} session={session} onClose={() => onClose(session.id)} />;
}

function useClipboardCandidates(): [string[], () => void] {
  const [paths, setPaths] = useState<string[]>([]);
  const refresh = useCallback(() => {
    void db.clipboardCollectCandidates().then(setPaths, () => setPaths([]));
  }, []);
  useEffect(() => {
    refresh();
    let disposed = false;
    let stop: (() => void) | undefined;
    void listen(QUICK_SHOWN_EVENT, refresh)
      .then((fn) => {
        if (disposed) fn();
        else stop = fn;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      stop?.();
    };
  }, [refresh]);
  return [paths, useCallback(() => setPaths([]), [])];
}

function QuickSearch({ dropError, armed: armedByApp, collectReady }: { dropError: string | null; armed: boolean; collectReady: boolean }) {
  useThemeFollower();
  const [clipboardPaths, clearClipboardPaths] = useClipboardCandidates();
  const inputRef = useRef<HTMLInputElement>(null);
  const tagInputRef = useRef<HTMLInputElement>(null);
  const resultsListRef = useRef<HTMLUListElement>(null);
  const tagListRef = useRef<HTMLUListElement>(null);
  const selectionSourceRef = useRef<"keyboard" | "mouse">("keyboard");
  const [prefs, setPrefs] = useState(readPrefs);
  const [res, setRes] = useState<{
    query: string;
    total: number;
    indexed: number;
    items: ItemWithTags[];
    rustMs?: number;
    rustSearchMs?: number;
    rustAssembleMs?: number;
    invokeMs?: number;
  } | null>(null);
  const [iconsReady, setIconsReady] = useState(false);
  const [rowsReady, setRowsReady] = useState(false);
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState(0);
  const [status, setStatus] = useState<{ text: string; tone: "info" | "error" } | null>(null);
  const [picker, setPicker] = useState<TagPickerState | null>(null);
  const pickerTrackerRef = useRef<{
    itemId: number;
    ids: number[];
    committed: number[];
    seq: number;
    inFlight: number;
    abortedBeforeSeq: number;
  } | null>(null);
  const pickerWriteChainRef = useRef<Promise<void>>(Promise.resolve());
  const pendingQueryStart = useRef<{ q: string; start: number } | null>(null);
  const searchSeq = useRef(0);
  const [runQuickSearch] = useState(() => latestOnly((args: Parameters<typeof db.quickSearch>[0]) => db.quickSearch(args)));
  const [dataTick, setDataTick] = useState(0);
  useEffect(() => onAnyDataChanged(() => setDataTick((t) => t + 1)), []);

  useEffect(() => {
    const onStorage = (e: StorageEvent) => {
      if (e.key === PREFS_KEY) setPrefs(readPrefs());
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, []);

  const [shown, setShown] = useState(false);
  const armed = armedByApp || shown;
  useLayoutEffect(() => {
    if (!armed || !collectReady) return;
    const seq = ++searchSeq.current;
    const started = performance.now();
    runQuickSearch({ query, mode: prefs.searchMode, hideMissing: prefs.hideMissing, limit: QUICK_RESULT_LIMIT })
      .then((r) => {
        if (r === SKIPPED || seq !== searchSeq.current) return;
        setRes({
          query,
          total: r.total,
          indexed: r.indexed,
          items: r.items,
          rustMs: r.rustMs,
          rustSearchMs: r.rustSearchMs,
          rustAssembleMs: r.rustAssembleMs,
          invokeMs: performance.now() - started,
        });
        setIconsReady(false);
        setRowsReady(false);
        if (!query.trim()) recordQuickLoad(r.indexed, performance.now() - started);
      })
      .catch((e: unknown) => {
        if (seq === searchSeq.current) setStatus({ text: `搜索失败：${errorText(e)}`, tone: "error" });
      });
  }, [armed, collectReady, query, prefs.searchMode, prefs.hideMissing, dataTick, runQuickSearch]);

  const results = res?.items ?? [];
  const painted = rowsReady ? results : results.slice(0, FIRST_FRAME_ROWS);
  const current = results.length > 0 ? results[Math.max(0, Math.min(selected, results.length - 1))] ?? null : null;

  useLayoutEffect(() => {
    const pending = pendingQueryStart.current;
    if (!pending || !res || pending.q !== res.query) return;
    pendingQueryStart.current = null;
    const { query: q, total, indexed, rustMs, rustSearchMs, rustAssembleMs, invokeMs } = res;
    requestAnimationFrame(() =>
      recordQuickQuery(q, total, performance.now() - pending.start, indexed, {
        rustMs,
        rustSearchMs,
        rustAssembleMs,
        invokeMs,
      }),
    );
  }, [res]);

  useLayoutEffect(() => {
    if (!res) return;
    const id = requestAnimationFrame(() => {
      setRowsReady(true);
      setIconsReady(true);
    });
    return () => cancelAnimationFrame(id);
  }, [res]);

  useEffect(() => {
    let disposed = false;
    let stop: (() => void) | undefined;
    void listen<{ t0Ms?: number; keepInput?: boolean }>(QUICK_SHOWN_EVENT, (event) => {
      setSurface("search");
      setShown(true);
      setPicker(null);
      setStatus(null);
      setPrefs(readPrefs());
      if (event.payload?.keepInput === false) {
        selectionSourceRef.current = "keyboard";
        setQuery("");
        setSelected(0);
      }
      const input = inputRef.current;
      input?.focus();
      input?.select();
      const t0 = typeof event.payload?.t0Ms === "number" ? event.payload.t0Ms : Date.now();
      requestAnimationFrame(() => recordQuickSummon(t0, Date.now(), document.activeElement === inputRef.current));
    })
      .then((fn) => {
        if (disposed) fn();
        else stop = fn;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      stop?.();
    };
  }, []);

  useEffect(() => {
    let disposed = false;
    let stop: (() => void) | undefined;
    void listen<{ level?: string; atMs?: number }>(QUICK_MEMORY_EVENT, (event) => {
      recordQuickMemory(String(event.payload?.level ?? ""), event.payload?.atMs ?? Date.now());
    })
      .then((fn) => {
        if (disposed) fn();
        else stop = fn;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      stop?.();
    };
  }, []);

  useEffect(() => {
    if (picker) tagInputRef.current?.focus();
    else inputRef.current?.focus();
  }, [picker]);

  const hide = useCallback(() => {
    void db.quickHide().catch(() => {});
  }, []);

  const run = useCallback(async (label: string, action: () => Promise<void>) => {
    try {
      await action();
    } catch (e) {
      setStatus({ text: `${label}失败：${errorText(e)}`, tone: "error" });
    }
  }, []);

  const onHoverIndex = useCallback((idx: number) => {
    selectionSourceRef.current = "mouse";
    setSelected((prev) => (prev === idx ? prev : idx));
  }, []);

  const onLaunchItem = useCallback((item: ItemWithTags) => {
    void run("打开", async () => {
      try {
        await db.launchItem(item.id);
        hide();
      } finally {
        // 启动失败时后端可能已写 is_missing=1 或回滚路径，无论成败都通知主窗同步
        announceWindowWrite({ source: "quick", itemIds: [item.id], tagsChanged: false });
      }
    });
  }, [run, hide]);

  const openTagPicker = useCallback(async (item: ItemWithTags) => {
    await run("读取标签", async () => {
      const tags = await db.getTags();
      const existingTracker = pickerTrackerRef.current;
      // 若同对象仍有在途标签写队列，沿用其乐观状态与已提交基线，避免关闭再重开时丢失未落库切换
      const orderedIds =
        existingTracker && existingTracker.itemId === item.id && existingTracker.inFlight > 0
          ? [...existingTracker.ids]
          : item.tags.map((t) => t.id);
      if (!existingTracker || existingTracker.itemId !== item.id || existingTracker.inFlight === 0) {
        pickerTrackerRef.current = {
          itemId: item.id,
          ids: orderedIds,
          committed: orderedIds,
          seq: existingTracker?.seq ?? 0,
          inFlight: 0,
          abortedBeforeSeq: existingTracker?.abortedBeforeSeq ?? 0,
        };
      }
      setPicker({ item, filter: "", index: 0, orderedIds, activeIds: new Set(orderedIds), tags });
    });
  }, [run]);

  const collectClipboard = useCallback(() => {
    if (clipboardPaths.length === 0) return;
    const paths = clipboardPaths;
    clearClipboardPaths();
    void run("收纳剪贴板", async () => {
      await db.collectSubmit(paths);
    });
  }, [clipboardPaths, clearClipboardPaths, run]);

  const isMac = isMacPlatform();
  const modLabel = isMac ? "⌘" : "Ctrl";
  const altLabel = isMac ? "⌥" : "Alt";

  const onKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (isImeKeyboardEvent(event)) return;
    if ((event.ctrlKey || event.metaKey) && event.shiftKey && !event.altKey && event.key.toLowerCase() === "v" && clipboardPaths.length > 0) {
      event.preventDefault();
      collectClipboard();
      return;
    }
    const action = quickKeyAction(event);
    if (!action) return;
    if (action === "escape") {
      event.preventDefault();
      if (query) {
        selectionSourceRef.current = "keyboard";
        setQuery("");
        setSelected(0);
      } else {
        hide();
      }
      return;
    }
    if (action === "up" || action === "down") {
      event.preventDefault();
      if (results.length === 0) return;
      selectionSourceRef.current = "keyboard";
      setSelected((i) => stepIndex(results.length, Math.max(0, Math.min(i, results.length - 1)), action === "down" ? 1 : -1));
      return;
    }
    if (!current) return;
    event.preventDefault();
    const id = current.id;
    switch (action) {
      case "launch":
        void run("打开", async () => {
          try {
            await db.launchItem(id);
            hide();
          } finally {
            announceWindowWrite({ source: "quick", itemIds: [id], tagsChanged: false });
          }
        });
        break;
      case "reveal":
        void run("显示位置", async () => {
          try {
            await db.openInExplorerById(id);
            hide();
          } finally {
            announceWindowWrite({ source: "quick", itemIds: [id], tagsChanged: false });
          }
        });
        break;
      case "copy": {
        const payload = formatPathCopy([current.path]);
        if (!payload) return;
        void run("复制", async () => {
          await navigator.clipboard.writeText(payload.text);
          setStatus({ text: payload.message, tone: "info" });
        });
        break;
      }
      case "locate":
        void run("在主窗定位", () => db.quickLocateInMain(id));
        break;
      case "tag":
        void openTagPicker(current);
        break;
    }
  };

  const choices = useMemo(
    () => (picker ? filterTagChoices(picker.tags, picker.filter, picker.activeIds) : []),
    [picker],
  );
  const visibleChoices = useMemo(() => choices.slice(0, 50), [choices]);

  useEffect(() => {
    if (picker || selectionSourceRef.current !== "keyboard") return;
    resultsListRef.current?.querySelector<HTMLElement>('[aria-selected="true"]')?.scrollIntoView?.({ block: "nearest" });
  }, [selected, picker, res]);

  useEffect(() => {
    if (!picker) return;
    tagListRef.current?.querySelector<HTMLElement>('[aria-selected="true"]')?.scrollIntoView?.({ block: "nearest" });
  }, [picker]);

  const togglePickerTag = useCallback((tag: Tag) => {
    if (!picker) return;
    const itemId = picker.item.id;
    let tracker = pickerTrackerRef.current;
    if (!tracker || tracker.itemId !== itemId) {
      tracker = {
        itemId,
        ids: [...picker.orderedIds],
        committed: [...picker.orderedIds],
        seq: tracker?.seq ?? 0,
        inFlight: 0,
        abortedBeforeSeq: tracker?.abortedBeforeSeq ?? 0,
      };
      pickerTrackerRef.current = tracker;
    }
    const target = { tags: tracker.ids.map((id) => ({ id, name: "", color: "" })) };
    const nextIds = toggledTagIds(target, tag.id);
    const nextActive = new Set(nextIds);
    const seq = ++tracker.seq;
    tracker.ids = nextIds;
    tracker.inFlight += 1;
    const added = nextActive.has(tag.id);
    // 乐观更新选中态，并让键盘高亮跟随刚刚切换的标签在重排后列表中的真实下标
    setPicker((p) => {
      if (!p || p.item.id !== itemId) return p;
      const reordered = filterTagChoices(p.tags, p.filter, nextActive).slice(0, 50);
      const nextIdx = reordered.findIndex((t) => t.id === tag.id);
      return {
        ...p,
        orderedIds: nextIds,
        activeIds: nextActive,
        index: nextIdx >= 0 ? nextIdx : Math.max(0, Math.min(p.index, reordered.length - 1)),
      };
    });
    const ownedTracker = tracker;
    pickerWriteChainRef.current = pickerWriteChainRef.current
      .catch(() => {})
      .then(async () => {
        try {
          // 若更早的串联写入失败，跳过同一失败链上的后续陈旧写请求，防止写回已被回滚的旧快照
          if (seq <= ownedTracker.abortedBeforeSeq) return;
          // 基于最近一次已提交状态计算本次增量切换，避免并发连点时中间请求失败导致快照错乱
          const base = { tags: ownedTracker.committed.map((id) => ({ id, name: "", color: "" })) };
          const appliedIds = toggledTagIds(base, tag.id);
          await db.setItemTags(itemId, appliedIds);
          ownedTracker.committed = appliedIds;
          announceWindowWrite({ source: "quick", itemIds: [itemId], tagsChanged: false });
          if (ownedTracker.seq === seq) {
            ownedTracker.ids = appliedIds;
            const syncedActive = new Set(appliedIds);
            setPicker((p) => (p && p.item.id === itemId ? { ...p, orderedIds: appliedIds, activeIds: syncedActive } : p));
            setStatus({ text: `${added ? "已添加" : "已移除"}标签「${tag.name}」`, tone: "info" });
          }
        } catch (e) {
          // 作废同批次中已排队的后续快照，把界面与本地状态统一回滚到最近一次已提交基线
          ownedTracker.abortedBeforeSeq = ownedTracker.seq;
          const fallback = [...ownedTracker.committed];
          ownedTracker.ids = fallback;
          const rollbackActive = new Set(fallback);
          setPicker((p) => (p && p.item.id === itemId ? { ...p, orderedIds: fallback, activeIds: rollbackActive } : p));
          setStatus({ text: `打标签失败：${errorText(e)}`, tone: "error" });
        } finally {
          ownedTracker.inFlight = Math.max(0, ownedTracker.inFlight - 1);
        }
      });
  }, [picker]);

  const onTagKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (!picker || isImeKeyboardEvent(event)) return;
    if (event.key === "Escape") {
      event.preventDefault();
      setPicker(null);
      return;
    }
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      if (visibleChoices.length === 0) return;
      setPicker({
        ...picker,
        index: stepIndex(
          visibleChoices.length,
          Math.max(0, Math.min(picker.index, visibleChoices.length - 1)),
          event.key === "ArrowDown" ? 1 : -1,
        ),
      });
      return;
    }
    if (event.key !== "Enter") return;
    event.preventDefault();
    if (visibleChoices.length === 0) return;
    const tag = visibleChoices[Math.max(0, Math.min(picker.index, visibleChoices.length - 1))];
    if (!tag) return;
    togglePickerTag(tag);
  };

  return (
    <div className="quick-shell" data-testid="quick-root">
      <div className="quick-search" hidden={Boolean(picker)}>
        <span className="quick-search-badge" aria-hidden="true">
          <svg width="15" height="15" viewBox="0 0 16 16">
            <circle cx="7" cy="7" r="4.5" fill="none" stroke="currentColor" strokeWidth="1.6" />
            <path d="M10.5 10.5L14 14" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
          </svg>
        </span>
        <input
          ref={inputRef}
          data-testid="quick-input"
          className="quick-input"
          aria-label="快速搜索"
          placeholder={res ? `搜索 ${res.indexed} 个对象…` : "正在加载…"}
          value={query}
          spellCheck={false}
          autoComplete="off"
          onChange={(event) => {
            pendingQueryStart.current = { q: event.target.value, start: event.timeStamp };
            selectionSourceRef.current = "keyboard";
            setQuery(event.target.value);
            setSelected(0);
            setStatus(null);
          }}
          onKeyDown={onKeyDown}
        />
      </div>
      {clipboardPaths.length > 0 && !picker && (
        <button type="button" className="quick-button quick-clipboard" data-testid="quick-clipboard" data-count={clipboardPaths.length} onMouseDown={(e) => e.preventDefault()} onClick={collectClipboard}>
          收纳剪贴板中的 {clipboardPaths.length} 项（{modLabel}+Shift+V）
        </button>
      )}
      {picker ? (
        <div className="quick-picker" data-testid="quick-tag-picker">
          <div className="quick-search">
            <span className="quick-search-badge" aria-hidden="true">
              <svg width="15" height="15" viewBox="0 0 16 16">
                <path d="M2.5 8.5V3.5a1 1 0 0 1 1-1h5l5 5-5 5-6-4Z" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinejoin="round" />
                <circle cx="5.5" cy="5.5" r="1" fill="currentColor" />
              </svg>
            </span>
            <input
              ref={tagInputRef}
              data-testid="quick-tag-input"
              className="quick-input"
              aria-label="筛选标签"
              placeholder="筛选标签…"
              value={picker.filter}
              onChange={(e) => setPicker({ ...picker, filter: e.target.value, index: 0 })}
              onKeyDown={onTagKeyDown}
            />
            <span className="quick-header-pill" title={itemDisplayName(picker.item)}>
              {itemDisplayName(picker.item)}
            </span>
          </div>
          <ul ref={tagListRef} role="listbox" aria-label="标签" className="quick-list">
            {visibleChoices.length === 0 && <li className="quick-empty">没有匹配的标签（新建标签请在主窗口操作）</li>}
            {visibleChoices.map((tag, i) => {
              const checked = picker.activeIds.has(tag.id);
              return (
                <li
                  key={tag.id}
                  role="option"
                  aria-selected={i === picker.index}
                  aria-checked={checked}
                  data-testid="quick-tag-option"
                  className="quick-row"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => togglePickerTag(tag)}
                >
                  <span className="quick-checkbox" aria-hidden="true">
                    {checked && (
                      <svg viewBox="0 0 12 12" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                        <path d="M2.5 6.2L5 8.7L9.5 3.5" />
                      </svg>
                    )}
                  </span>
                  <span className="quick-tag-dot" style={{ background: tag.color }} />
                  <span className="quick-name">{tag.name}</span>
                </li>
              );
            })}
          </ul>
        </div>
      ) : (
        <ul ref={resultsListRef} role="listbox" aria-label="搜索结果" className="quick-list" data-testid="quick-results" data-query={res?.query ?? ""}>
          {res && results.length === 0 && <li className="quick-empty">没有匹配的对象</li>}
          {painted.map((item, i) => {
            const label = getTypeLabel(item.type);
            const prev = i > 0 ? getTypeLabel(painted[i - 1].type) : null;
            return (
              <QuickResultRow
                key={item.id}
                item={item}
                highlightQuery={res?.query ?? ""}
                selected={item === current}
                showGroup={label !== prev}
                groupLabel={label}
                hoverIndex={i}
                visual={i < QUICK_ICON_LIMIT}
                iconsReady={iconsReady}
                onHoverIndex={onHoverIndex}
                onLaunch={onLaunchItem}
              />
            );
          })}
        </ul>
      )}
      <div className="quick-footer">
        {status || dropError ? (
          <span role={status?.tone === "info" ? "status" : "alert"} data-testid="quick-status" className={status?.tone === "info" ? "" : "quick-error"}>
            {status ? status.text : `收纳失败：${dropError}`}
          </span>
        ) : picker ? (
          <span className="quick-shortcuts">
            <span className="quick-kbd"><kbd>↑↓</kbd>选择</span>
            <span className="quick-kbd"><kbd>Enter</kbd>切换标签</span>
            <span className="quick-kbd"><kbd>Esc</kbd>返回搜索</span>
          </span>
        ) : (
          <span className="quick-shortcuts" title={`Enter 打开 · ${modLabel}+Enter 位置 · ${modLabel}+Shift+C 复制路径 · ${altLabel}+Enter 主窗定位 · ${modLabel}+T 标签 · Esc 收起`}>
            <span className="quick-kbd"><kbd>Enter</kbd>打开</span>
            <span className="quick-kbd"><kbd>{modLabel}+Enter</kbd>位置</span>
            <span className="quick-kbd quick-kbd-optional"><kbd>{modLabel}+Shift+C</kbd>复制</span>
            <span className="quick-kbd quick-kbd-optional"><kbd>{altLabel}+Enter</kbd>主窗</span>
            <span className="quick-kbd"><kbd>{modLabel}+T</kbd>标签</span>
            <span className="quick-kbd"><kbd>Esc</kbd>收起</span>
          </span>
        )}
      </div>
    </div>
  );
}
