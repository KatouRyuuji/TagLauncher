import { useEffect, useRef, useState, type CSSProperties } from "react";
import { isScanCancelled, isScanTimedOut, scanErrorMessage, useRelocateScan } from "../lib/relocateScan";
import { pickRelocateRoots } from "../lib/importDialogs";
import { notifyIgnoredPathsChanged } from "../lib/untrack";
import { LoaderCircle, TriangleAlert, ZoomIn, ZoomOut } from "lucide-react";
import { useAppStore } from "../stores/appStore";
import { useSearch } from "../hooks/useSearch";
import { FOLDER_WATCH_CHANGED_EVENT } from "../hooks/useItems";
import * as db from "../lib/db";
import {
  CARD_SIZE_SCALE_RANGE,
  CARD_SIZE_SCALE_STEP,
  ICON_SIZE_SCALE_RANGE,
} from "../lib/cardSizeVars";
import { showToast } from "../lib/toast";
import type { ItemWithTags } from "../types";
import { MissingItemsReviewDialog } from "./MissingItemsReviewDialog";

export function StatusBar({
  missingCount,
  missingItems,
  onRelocateMissing,
  onConfirmRelocations,
  onRebindMissing,
  onRemoveMissing,
}: {
  /** 失效对象总数（来自 library_stats，不需取齐对象） */
  missingCount: number;
  /** 失效对象本体：只在审阅对话框打开时由 App 按 ID 取齐 */
  missingItems: ItemWithTags[];
  onRelocateMissing: (roots?: string[]) => Promise<db.RelocateScanResult>;
  onConfirmRelocations: (choices: db.RelocateChoice[]) => Promise<number>;
  onRebindMissing?: (item: ItemWithTags) => Promise<void>;
  onRemoveMissing: (ids: number[]) => Promise<unknown>;
}) {
  const { searchQuery, inputValue } = useSearch();
  const reviewOpen = useAppStore((state) => state.missingReviewOpen);
  const setReviewOpen = useAppStore((state) => state.setMissingReviewOpen);
  const activityNotice = useAppStore((state) => state.activityNotice);
  const viewMode = useAppStore((state) => state.viewMode);
  const cardSizeScale = useAppStore((state) => state.cardSizeScale);
  const iconSizeScale = useAppStore((state) => state.iconSizeScale);
  const setCardSizeScale = useAppStore((state) => state.setCardSizeScale);
  const setIconSizeScale = useAppStore((state) => state.setIconSizeScale);
  const listDensity = useAppStore((state) => state.listDensity);
  const setListDensity = useAppStore((state) => state.setListDensity);
  const persistWorkspacePrefsNow = useAppStore((state) => state.persistWorkspacePrefsNow);
  const relocateCandidates = useAppStore((state) => state.relocateCandidates);
  const removeRelocateCandidates = useAppStore((state) => state.removeRelocateCandidates);
  const [relocating, setRelocating] = useState(false);
  const [lastRelocateResult, setLastRelocateResult] = useState<number | null>(null);
  // 停止 / 超时 / 失败的说明（显示在失效对话框横幅里）
  const [relocateNote, setRelocateNote] = useState<{ kind: "info" | "warning"; text: string } | null>(null);
  const scan = useRelocateScan();
  const [watchCount, setWatchCount] = useState(0);
  const prevReviewOpenRef = useRef(reviewOpen);

  useEffect(() => {
    let alive = true;
    let timer: number | null = null;
    const load = () => {
      void db.getFolderWatchStatus()
        .then((status) => {
          if (alive) setWatchCount(status.activeCount);
        })
        .catch(() => {});
    };
    const stopPolling = () => {
      if (timer !== null) {
        window.clearInterval(timer);
        timer = null;
      }
    };
    const startPolling = () => {
      if (timer === null) {
        timer = window.setInterval(load, 4000);
      }
    };
    const syncVisibility = () => {
      if (document.hidden) {
        // 主窗收到托盘/最小化时停止轮询，避免后台 WebView2 持续 IPC 唤醒拉高空闲 CPU
        stopPolling();
      } else {
        load();
        startPolling();
      }
    };
    const onWatchChanged = () => {
      if (!document.hidden) load();
    };
    syncVisibility();
    document.addEventListener("visibilitychange", syncVisibility);
    window.addEventListener(FOLDER_WATCH_CHANGED_EVENT, onWatchChanged);
    return () => {
      alive = false;
      stopPolling();
      document.removeEventListener("visibilitychange", syncVisibility);
      window.removeEventListener(FOLDER_WATCH_CHANGED_EVENT, onWatchChanged);
    };
  }, []);

  // 瞬态状态提示（「列表已是最新」「已显示备注」「没有名称匹配…」等）4 秒后自动消退，进行中提示保留至完成
  useEffect(() => {
    if (!activityNotice) return;
    if (activityNotice.startsWith("正在打开") || activityNotice === "正在刷新") return;
    const timer = window.setTimeout(() => {
      if (useAppStore.getState().activityNotice === activityNotice) {
        useAppStore.getState().setActivityNotice(null);
      }
    }, 4000);
    return () => window.clearTimeout(timer);
  }, [activityNotice]);

  useEffect(() => {
    const wasOpen = prevReviewOpenRef.current;
    prevReviewOpenRef.current = reviewOpen;
    if (missingCount === 0 && relocateCandidates.length > 0) {
      removeRelocateCandidates(relocateCandidates.map((c) => c.id));
    }
    if (reviewOpen && missingCount === 0) {
      // 仅在“无失效项时主动打开弹窗”提示；弹窗打开期间用户把最后一项修好/移除时静默关闭，避免压过成功提示
      if (!wasOpen) {
        showToast("当前没有失效项目", "info");
      }
      setReviewOpen(false);
    }
  }, [missingCount, reviewOpen, setReviewOpen, relocateCandidates, removeRelocateCandidates]);

  useEffect(() => {
    if (!reviewOpen) {
      setLastRelocateResult(null);
      setRelocateNote(null);
    }
  }, [reviewOpen]);

  const handleStopScan = async () => {
    try {
      await db.cancelRelocate();
    } catch (err) {
      showToast(`停止扫描失败：${err instanceof Error ? err.message : String(err)}`, "error");
    }
  };

  const handleRelocate = async (roots?: string[]) => {
    if (relocating) return;
    setLastRelocateResult(null);
    setRelocateNote(null);
    setRelocating(true);
    try {
      const result = await onRelocateMissing(roots);
      // 候选只由持有开始代数的 hook 写入。这里不得用当前代数给旧结果盖章。
      // 扫描不再自动回写：有候选时只展示待确认列表；无候选才显示「没有找回」。
      setLastRelocateResult(result.candidates.length === 0 ? 0 : null);
    } catch (err) {
      if (isScanCancelled(err)) {
        setRelocateNote({ kind: "info", text: scanErrorMessage(err) });
      } else if (isScanTimedOut(err)) {
        setRelocateNote({ kind: "warning", text: scanErrorMessage(err) });
      } else {
        setRelocateNote({ kind: "warning", text: `找回失效项目失败：${scanErrorMessage(err)}` });
        showToast(`找回失效项目失败：${scanErrorMessage(err)}`, "error");
      }
    } finally {
      setRelocating(false);
    }
  };

  const handleConfirmRelocations = async (choices: db.RelocateChoice[]) => {
    const recovered = await onConfirmRelocations(choices);
    if (recovered > 0) {
      setLastRelocateResult(recovered);
      removeRelocateCandidates(choices.map((choice) => choice.id));
    }
    return recovered;
  };

  const handleRemoveMissing = async (ids: number[]) => {
    await onRemoveMissing(ids);
    notifyIgnoredPathsChanged();
  };

  const searchPending = inputValue !== searchQuery;

  // 尺寸缩放控件仅服务卡片/大图标视图；列表视图行高固定不提供
  const iconsLayout = viewMode === "icons";
  const sizeRange = iconsLayout ? ICON_SIZE_SCALE_RANGE : CARD_SIZE_SCALE_RANGE;
  const sizeScale = iconsLayout ? iconSizeScale : cardSizeScale;
  const setSizeScale = iconsLayout ? setIconSizeScale : setCardSizeScale;
  const sizeLabel = iconsLayout ? "大图标尺寸" : "卡片尺寸";
  const sizePct = Math.round(sizeScale * 100);
  const sizeProgress = ((sizeScale - sizeRange.min) / (sizeRange.max - sizeRange.min)) * 100;
  const scaleRafRef = useRef<number | null>(null);
  const pendingScaleRef = useRef(sizeScale);
  useEffect(() => () => {
    if (scaleRafRef.current !== null) cancelAnimationFrame(scaleRafRef.current);
  }, []);
  // 外部改值（±按钮/重置/视图切换换尺度）后同步待写值，避免原地点松滑杆把挂载旧值写回
  useEffect(() => {
    pendingScaleRef.current = sizeScale;
  }, [sizeScale]);

  // 拖动期 rAF 写入均为 persist:false；松手/键盘调整结束时统一 flush + 显式落盘。
  // 值未变时 setSizeScale 等值早退会跳过 persist，故落盘独立调用。
  const flushScalePersist = () => {
    if (scaleRafRef.current !== null) {
      cancelAnimationFrame(scaleRafRef.current);
      scaleRafRef.current = null;
    }
    setSizeScale(pendingScaleRef.current, { persist: false });
    persistWorkspacePrefsNow();
  };

  return (
    <>
    <footer
      data-region="statusbar"
      aria-label="工作区状态"
      className="flex h-8 shrink-0 items-center justify-between gap-3 border-t border-[var(--line-hairline)] bg-[var(--bg-surface)] px-3 text-[length:calc(13px*var(--ui-font-scale,1))] text-[var(--text-faint)]"
    >
      <div className="flex min-w-0 items-center gap-2">
        {activityNotice && <span className="min-w-0 truncate text-[length:calc(12px*var(--ui-font-scale,1))] text-[var(--text-muted)]">{activityNotice}</span>}
        {searchPending && (
          <span
            data-testid="search-pending"
            role="status"
            aria-live="polite"
            aria-label="正在搜索"
            className="inline-flex shrink-0 items-center gap-1 text-[var(--accent-primary)]"
            title={`正在等待输入停顿后搜索“${inputValue.trim()}”`}
          >
            <LoaderCircle className="h-3 w-3 animate-spin" strokeWidth={2} aria-hidden="true" />
            搜索中…
          </span>
        )}
        {watchCount > 0 && (
          <span
            className="inline-flex shrink-0 items-center text-[var(--text-muted)]"
            title="已手动打开监视的文件夹正在收入新文件"
          >
            {`正在监视 ${watchCount} 个文件夹`}
          </span>
        )}
        {scan !== null && (
          <button
            type="button"
            onClick={() => setReviewOpen(true)}
            className="inline-flex h-6 min-h-6 shrink-0 cursor-pointer items-center gap-1 rounded-[var(--radius-sm)] border border-[var(--line-hairline)] bg-[var(--bg-surface)] px-1.5 text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
            title="正在扫描找回失效对象，点击查看进度或停止扫描"
          >
            <LoaderCircle className="h-3 w-3 animate-spin" strokeWidth={2} aria-hidden="true" />
            正在找回扫描…
          </button>
        )}
        {missingCount > 0 && (
          <button
            type="button"
            onClick={() => setReviewOpen(true)}
            aria-label={`${missingCount} 个失效项目，打开待处理`}
            className="inline-flex h-6 min-h-6 shrink-0 cursor-pointer items-center gap-1 rounded-[var(--radius-sm)] border border-[color-mix(in_srgb,var(--color-warning)_65%,transparent)] bg-[var(--status-warning-bg)] px-1.5 font-medium text-[var(--color-warning-ink)] hover:border-[var(--color-warning)] focus-visible:outline-none focus-visible:border-[var(--color-warning-ink)]"
            title="查看失效项目：可尝试找回全部，或勾选后从库中移除。"
          >
            <TriangleAlert className="h-3 w-3" strokeWidth={2} aria-hidden="true" />
            {`${missingCount} 个失效 · 待处理`}
          </button>
        )}
      </div>
      <div className="flex shrink-0 items-center gap-2">
        {viewMode === "list" && (
          /* 列表视图没有卡片尺寸，缩放槽位换成行密度：紧凑档一屏行数约 +21% */
          <div role="group" aria-label="行密度" className="segmented-control h-6">
            <button
              type="button"
              onClick={() => setListDensity("comfortable")}
              className={`control-chip h-5 min-h-5 rounded-[var(--radius-sm)] border-0 px-2 text-[length:calc(12px*var(--ui-font-scale,1))] font-medium ${
                listDensity === "comfortable" ? "control-chip-active" : ""
              }`}
              aria-pressed={listDensity === "comfortable"}
              title="舒适行高（64px）"
            >
              舒适
            </button>
            <button
              type="button"
              onClick={() => setListDensity("compact")}
              className={`control-chip h-5 min-h-5 rounded-[var(--radius-sm)] border-0 px-2 text-[length:calc(12px*var(--ui-font-scale,1))] font-medium ${
                listDensity === "compact" ? "control-chip-active" : ""
              }`}
              aria-pressed={listDensity === "compact"}
              title="紧凑行高（56px），一屏更多行"
            >
              紧凑
            </button>
          </div>
        )}
        {viewMode !== "list" && (
          <div className="flex items-center gap-1" role="group" aria-label={sizeLabel}>
            <button
              type="button"
              onClick={() => setSizeScale(sizeScale - CARD_SIZE_SCALE_STEP)}
              disabled={sizeScale <= sizeRange.min}
              className="icon-button h-6 w-6"
              title={`缩小${sizeLabel}`}
              aria-label={`缩小${sizeLabel}`}
            >
              <ZoomOut className="h-3 w-3" strokeWidth={1.8} aria-hidden="true" />
            </button>
            <input
              type="range"
              className="zoom-range"
              min={sizeRange.min * 100}
              max={sizeRange.max * 100}
              step={CARD_SIZE_SCALE_STEP * 100}
              value={sizePct}
              onChange={(event) => {
                // rAF 节流：拖动期每帧至多一次 store 写（且不序列化），松手才持久化
                pendingScaleRef.current = Number(event.target.value) / 100;
                if (scaleRafRef.current !== null) return;
                scaleRafRef.current = requestAnimationFrame(() => {
                  scaleRafRef.current = null;
                  setSizeScale(pendingScaleRef.current, { persist: false });
                });
              }}
              onPointerUp={flushScalePersist}
              onKeyUp={(event) => {
                // 键盘（方向键/Home/End/PageUp/PageDown）调滑杆无 pointerup 路径，keyup 时落盘
                if (/^(Arrow|Home$|End$|PageUp$|PageDown$)/.test(event.key)) flushScalePersist();
              }}
              aria-label={sizeLabel}
              aria-valuetext={`${sizePct}%`}
              style={{ "--range-progress": `${sizeProgress}%` } as CSSProperties}
            />
            <button
              type="button"
              onClick={() => setSizeScale(sizeScale + CARD_SIZE_SCALE_STEP)}
              disabled={sizeScale >= sizeRange.max}
              className="icon-button h-6 w-6"
              title={`放大${sizeLabel}`}
              aria-label={`放大${sizeLabel}`}
            >
              <ZoomIn className="h-3 w-3" strokeWidth={1.8} aria-hidden="true" />
            </button>
            <button
              type="button"
              onClick={() => setSizeScale(1)}
              className="data-readout w-9 text-right hover:text-[var(--text-secondary)]"
              title="重置为默认尺寸（100%）"
              aria-label={`重置${sizeLabel}为 100%`}
            >
              {`${sizePct}%`}
            </button>
          </div>
        )}
      </div>
    </footer>
    <MissingItemsReviewDialog
      open={reviewOpen}
      items={missingItems}
      relocating={relocating}
      lastRelocateResult={lastRelocateResult}
      relocateCandidates={relocateCandidates}
      onClose={() => setReviewOpen(false)}
      onRelocate={handleRelocate}
      onConfirmRelocations={handleConfirmRelocations}
      onPickRelocateRoots={pickRelocateRoots}
      onRebind={onRebindMissing}
      scanProgress={scan}
      relocateNote={relocateNote}
      onStopScan={handleStopScan}
      onRemove={handleRemoveMissing}
    />
    </>
  );
}
