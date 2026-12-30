// ============================================================================
// quick/PinView.tsx — 钉住视图 / 边缘抽屉（与快速搜索共用 quick 窗口的 WebView）
// ============================================================================

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import * as db from "../lib/db";
import { latestOnly, SKIPPED } from "../lib/latestOnly";
import { announceWindowWrite, onAnyDataChanged } from "../lib/dataSync";
import { itemDisplayName } from "../lib/itemDisplay";
import { isImeKeyboardEvent } from "../lib/itemQuery";
import { THEME_SNAPSHOT_KEY } from "../lib/themeSnapshot";
import type { PinViewState } from "../lib/desktopShortcut";
import { isMacPlatform } from "../lib/platform";
import { quickKeyAction, stepIndex } from "./quickModel";
import { filterPinItems, PIN_LEAVE_COLLAPSE_MS, pinCountText } from "./pinModel";
import { ItemTypeIcon } from "../components/ItemVisualIcon";

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

const EMPTY_PIN_ITEMS: db.PinItems["items"] = [];

export function PinView({ view }: { view: PinViewState }) {
  const { settings, drawer } = view;
  const isDrawer = settings.mode === "drawer";
  const collapsed = isDrawer && drawer !== "expanded";
  const sourceKey = settings.source ? `${settings.source.kind}:${settings.source.id}` : "";
  const [data, setData] = useState<db.PinItems | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [filter, setFilter] = useState("");
  const [selected, setSelected] = useState(0);
  const [tick, setTick] = useState(0);
  const [load] = useState(() => latestOnly((_: null) => db.pinItems()));
  const isMac = isMacPlatform();
  const leaveTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const enterTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const listRef = useRef<HTMLUListElement>(null);
  const selectionSourceRef = useRef<"keyboard" | "mouse">("keyboard");

  useEffect(() => {
    selectionSourceRef.current = "keyboard";
    setFilter("");
    setError(null);
    setSelected(0);
  }, [sourceKey]);

  useEffect(() => onAnyDataChanged(() => setTick((t) => t + 1)), []);
  useEffect(() => {
    let alive = true;
    load(null)
      .then((r) => {
        if (!alive || r === SKIPPED) return;
        setData(r);
        setError(null);
      })
      .catch((e: unknown) => alive && setError(errorText(e)));
    return () => {
      alive = false;
    };
  }, [load, sourceKey, tick]);

  const clearTimers = () => {
    if (leaveTimer.current) clearTimeout(leaveTimer.current);
    leaveTimer.current = null;
    if (enterTimer.current) clearTimeout(enterTimer.current);
    enterTimer.current = null;
  };

  useEffect(() => {
    if (!isDrawer) return;
    const resolve = (name: string): string => {
      const raw = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
      if (!raw) return "";
      const el = document.createElement("span");
      el.style.color = raw;
      document.body.appendChild(el);
      const rgb = getComputedStyle(el).color;
      el.remove();
      return rgb || raw;
    };
    const syncChrome = () => {
      const accent = resolve("--accent-primary");
      if (accent) void db.pinHandleColor(accent).catch(() => {});
      const bg = resolve("--bg-surface");
      const fg = resolve("--text-primary");
      const muted = resolve("--text-muted") || resolve("--text-secondary");
      const dark = document.documentElement.getAttribute("data-scheme") === "dark";
      if (bg || fg) void db.pinHandleChrome(bg, fg, muted, dark).catch(() => {});
    };
    syncChrome();
    // 边缘抽屉收起时 quick 窗口为 SW_HIDE 隐藏态，Chromium 会暂停隐藏窗口的 requestAnimationFrame，
    // 因此直接响应主题应用完成事件，并以 setTimeout(0) 兜底跨窗口 storage 事件，确保原生把手实时换色。
    let timerId: number | null = null;
    let appliedInTurn = false;
    const onThemeApplied = () => {
      appliedInTurn = true;
      queueMicrotask(() => {
        appliedInTurn = false;
      });
      if (timerId !== null) {
        window.clearTimeout(timerId);
        timerId = null;
      }
      syncChrome();
    };
    const onStorage = (e: StorageEvent) => {
      if (e.key !== THEME_SNAPSHOT_KEY || appliedInTurn) return;
      if (timerId !== null) window.clearTimeout(timerId);
      timerId = window.setTimeout(() => {
        timerId = null;
        syncChrome();
      }, 0);
    };
    window.addEventListener("taglauncher:theme-snapshot-applied", onThemeApplied);
    window.addEventListener("storage", onStorage);
    return () => {
      window.removeEventListener("taglauncher:theme-snapshot-applied", onThemeApplied);
      window.removeEventListener("storage", onStorage);
      if (timerId !== null) window.clearTimeout(timerId);
    };
  }, [isDrawer, drawer]);
  useEffect(() => clearTimers, []);
  useEffect(() => {
    clearTimers();
    setError(null);
  }, [collapsed]);

  useEffect(() => {
    if (!isDrawer || collapsed) return;
    const root = document.documentElement;
    const onLeave = () => {
      if (leaveTimer.current) clearTimeout(leaveTimer.current);
      leaveTimer.current = setTimeout(() => void db.pinCollapse(true).catch(() => {}), PIN_LEAVE_COLLAPSE_MS);
    };
    const onEnter = () => {
      if (leaveTimer.current) clearTimeout(leaveTimer.current);
      leaveTimer.current = null;
    };
    root.addEventListener("mouseleave", onLeave);
    root.addEventListener("mouseenter", onEnter);
    return () => {
      root.removeEventListener("mouseleave", onLeave);
      root.removeEventListener("mouseenter", onEnter);
    };
  }, [isDrawer, collapsed]);

  const items = data?.items ?? EMPTY_PIN_ITEMS;
  // 缓存过滤结果：鼠标在列表项间移动触发 setSelected 时不再重复扫描匹配整份钉住列表
  const shown = useMemo(() => filterPinItems(items, filter), [items, filter]);
  const current = shown.length > 0 ? shown[Math.max(0, Math.min(selected, shown.length - 1))] ?? null : null;

  useEffect(() => {
    if (selectionSourceRef.current !== "keyboard") return;
    listRef.current?.querySelector<HTMLElement>('[aria-selected="true"]')?.scrollIntoView?.({ block: "nearest" });
  }, [selected, filter]);

  const open = useCallback(async (id: number) => {
    setError(null);
    try {
      await db.launchItem(id);
      if (isDrawer) void db.pinCollapse().catch(() => {});
    } catch (e) {
      setError(`打开失败：${errorText(e)}`);
    } finally {
      announceWindowWrite({ source: "quick", itemIds: [id], tagsChanged: false });
    }
  }, [isDrawer]);

  const onKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (isImeKeyboardEvent(event)) return;
    const action = quickKeyAction(event);
    if (!action) return;
    if (action === "escape") {
      event.preventDefault();
      if (filter) {
        selectionSourceRef.current = "keyboard";
        setFilter("");
        setSelected(0);
      } else if (isDrawer) {
        void db.pinCollapse().catch(() => {});
      }
      return;
    }
    if (action === "up" || action === "down") {
      event.preventDefault();
      if (shown.length === 0) return;
      selectionSourceRef.current = "keyboard";
      setSelected((i) => stepIndex(shown.length, Math.max(0, Math.min(i, shown.length - 1)), action === "down" ? 1 : -1));
      return;
    }
    if (!current) return;
    if (action === "launch") {
      event.preventDefault();
      void open(current.id);
    } else if (action === "reveal") {
      event.preventDefault();
      setError(null);
      const id = current.id;
      void db.openInExplorerById(id)
        .catch((e: unknown) => setError(`显示位置失败：${errorText(e)}`))
        .finally(() => {
          announceWindowWrite({ source: "quick", itemIds: [id], tagsChanged: false });
        });
    }
  };

  const missing = data !== null && data.title === null;
  return (
    <div
      className="pin-shell pin-panel"
      data-testid="pin-panel"
      data-mode={settings.mode}
      data-edge={settings.edge}
      data-collapsed={collapsed ? "true" : undefined}
      style={isDrawer ? { width: isMac && collapsed ? "100%" : "var(--pin-drawer-width)" } : undefined}
    >
      {isMac && collapsed && drawer === "collapsed" && (
        <button
          type="button"
          className="pin-mac-peek"
          data-testid="pin-mac-peek"
          aria-label="展开边缘抽屉"
          onMouseEnter={() => {
            if (enterTimer.current) clearTimeout(enterTimer.current);
            enterTimer.current = setTimeout(() => void db.pinExpand().catch(() => {}), 120);
          }}
          onMouseLeave={() => {
            if (enterTimer.current) clearTimeout(enterTimer.current);
            enterTimer.current = null;
          }}
          onClick={() => void db.pinExpand().catch(() => {})}
        >
          <span className="pin-mac-peek-bar" aria-hidden="true" />
          <span className="pin-mac-peek-title">{missing ? "钉住" : (data?.title ?? "钉住")}</span>
          {data && !missing && <span className="pin-mac-peek-count">{data.total}</span>}
        </button>
      )}
      <div className="pin-chrome" data-tauri-drag-region data-testid="pin-header">
      <div className="pin-header" data-tauri-drag-region>
        <span className="pin-title" data-tauri-drag-region data-testid="pin-title" title={missing ? "来源已删除" : (data?.title ?? undefined)}>
          {missing ? "来源已删除" : data?.title ?? "正在加载…"}
        </span>
        {data && !missing && <span className="pin-count" data-tauri-drag-region data-testid="pin-count">{data.total}</span>}
      </div>
      </div>
      {missing ? (
        <p className="quick-empty" role="alert" data-testid="pin-missing">
          钉住的标签或文件柜已被删除。请在主窗口 设置 → 桌面驻留 → 钉住视图 里重新选择。
        </p>
      ) : (
        <>
          <input
            data-testid="pin-filter"
            className="quick-input quick-input-box"
            aria-label="筛选钉住视图"
            placeholder="筛选对象…"
            value={filter}
            spellCheck={false}
            autoComplete="off"
            onChange={(e) => {
              selectionSourceRef.current = "keyboard";
              setFilter(e.target.value);
              setSelected(0);
            }}
            onKeyDown={onKeyDown}
          />
          <ul ref={listRef} role="listbox" aria-label="钉住视图对象" className="quick-list" data-testid="pin-items">
            {data && shown.length === 0 && <li className="quick-empty">{filter ? "没有匹配的对象" : "这里还没有对象"}</li>}
            {shown.map((item, i) => (
              <li
                key={item.id}
                role="option"
                aria-selected={item === current}
                data-testid="pin-item"
                data-item-id={item.id}
                className={`quick-row pin-row${item.is_missing ? " quick-missing" : ""}`}
                title={item.path}
                onMouseDown={(e) => {
                  e.preventDefault();
                  selectionSourceRef.current = "mouse";
                  setSelected((prev) => (prev === i ? prev : i));
                }}
                onMouseEnter={() => {
                  selectionSourceRef.current = "mouse";
                  setSelected((prev) => (prev === i ? prev : i));
                }}
                onDoubleClick={() => void open(item.id)}
              >
                <span className="quick-icon">
                  <ItemTypeIcon item={item} emojiClass="" />
                </span>
                <span className="quick-name" title={itemDisplayName(item)}>{itemDisplayName(item)}</span>
              </li>
            ))}
          </ul>
        </>
      )}
      {current && !missing && (
        <div className="pin-preview" data-testid="pin-preview">
          <div className="pin-preview-meta">
            <div className="pin-preview-name" title={itemDisplayName(current)}>{itemDisplayName(current)}</div>
            <div className="pin-preview-path" title={current.path}>{current.path}</div>
          </div>
          <button type="button" className="quick-button quick-button-primary" data-testid="pin-preview-open" onClick={() => void open(current.id)}>
            打开
          </button>
        </div>
      )}
      {(error || (data && !missing && (Boolean(filter.trim()) || data.total > items.length))) && (
        <div className="pin-status">
          {error ? (
            <span role="alert" className="quick-error" data-testid="pin-error">{error}</span>
          ) : (
            <span data-testid="pin-footer">
              {data ? pinCountText(data.total, items.length, shown.length, filter) : ""}
            </span>
          )}
        </div>
      )}
    </div>
  );
}
