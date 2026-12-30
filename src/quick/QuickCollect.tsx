// ============================================================================
import { isMacPlatform } from "../lib/platform";
// quick/QuickCollect.tsx — 快速窗的收纳模式（右键菜单 / 发送到，阶段③）
// ============================================================================
// 后端合并好的一批路径（CollectSession）→ 选动作：打标签… / 放入文件柜… / 仅导入；
// 含文件夹时选导入方式（与主窗导入对话框同义，夹内内容默认不铺满总览）；可勾选「记住本次选择」，
// 下次直接按它执行（顶部显示执行结果，可改回每次询问）。写入走 add_items + 导入上下文，
// 写后广播 window-data-written，主窗按 ID 增量刷新；data_sync 照常广播 data-changed。
// 键位：T 打标签 · C 文件柜 · I 仅导入 · Esc 取消；标签列表 ↑↓ 选择、Enter 勾选、Ctrl+Enter 收纳。
// ============================================================================

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { FilePlus, FileText, Folder } from "lucide-react";
import * as db from "../lib/db";
import { announceWindowWrite } from "../lib/dataSync";
import {
  collectableCabinets,
  collectContext,
  describeChoice,
  FOLDER_MODE_HINTS,
  FOLDER_MODE_LABELS,
  pathName,
  planCollect,
  readFolderMode,
  toPreference,
  usablePreference,
  type CollectChoice,
  type CollectSession,
  type FolderMode,
} from "../lib/collect";
import { isImeKeyboardEvent } from "../lib/itemQuery";
import type { Cabinet, Tag } from "../types";
import { stepIndex } from "./quickModel";
import { buildCabinetPathLabels } from "../lib/cabinetTree";

type Step = "choose" | "tag" | "cabinet" | "running" | "done";

interface Outcome {
  text: string;
  created: number;
  existing: number;
  failed: number;
  auto: boolean;
}

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** 结果停留多久再收起（让用户看到结果；记住的选择多停一会儿，便于点「改为每次询问」） */
const DONE_MS = 900;
const AUTO_DONE_MS = 2500;

export function QuickCollect({ session, onClose }: { session: CollectSession; onClose: () => void }) {
  const [tags, setTags] = useState<Tag[]>([]);
  const [cabinets, setCabinets] = useState<Cabinet[]>([]);
  const [folders, setFolders] = useState<string[] | null>(null);
  const [step, setStep] = useState<Step>("choose");
  const [folderMode, setFolderMode] = useState<FolderMode>(() => readFolderMode());
  const [remember, setRemember] = useState(false);
  const [picked, setPicked] = useState<number[]>([]);
  const [filter, setFilter] = useState("");
  const [index, setIndex] = useState(0);
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [forgotten, setForgotten] = useState(false);
  const [initializedSessionId, setInitializedSessionId] = useState<number | null>(null);
  const autoTried = useRef<number | null>(null);
  const runningRef = useRef(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const filterRef = useRef<HTMLInputElement>(null);
  const tagListRef = useRef<HTMLUListElement>(null);
  const doneTimerRef = useRef<number | null>(null);
  const mountedRef = useRef(true);
  const sessionRef = useRef(session);
  sessionRef.current = session;
  const namesRef = useRef<{ tags: Tag[]; cabinets: Cabinet[] }>({ tags: [], cabinets: [] });

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (doneTimerRef.current !== null) {
        window.clearTimeout(doneTimerRef.current);
        doneTimerRef.current = null;
      }
    };
  }, []);

  const finish = useCallback((handled: number) => {
    void db.collectFinish(sessionRef.current.id, handled).catch(() => {}).finally(onClose);
  }, [onClose]);

  const execute = useCallback(async (choice: CollectChoice, auto: boolean, rememberIt: boolean) => {
    if (runningRef.current) return;
    runningRef.current = true;
    const paths = [...sessionRef.current.paths];
    setStep("running");
    setError(null);
    try {
      const classified = await db.classifyImportPaths(paths);
      let expanded: string[] = [];
      let truncated = false;
      if (classified.folders.length > 0 && choice.folderMode !== "folder") {
        const r = await db.expandFolderImport(paths);
        expanded = r.paths;
        truncated = r.truncated;
      }
      const plan = planCollect(classified, choice.folderMode, expanded);
      const res = await db.addItems(plan.paths, collectContext(choice, plan));
      if (rememberIt) await db.setCollectPreference(toPreference(choice, classified.folders.length > 0));
      const ids = res.items.map((item) => item.id);
      if (ids.length > 0) announceWindowWrite({ source: "quick", itemIds: ids, tagsChanged: false });
      if (!mountedRef.current) return;
      const existing = res.items.length - res.createdCount;
      const parts = [`已${describeChoice(choice, namesRef.current.tags, namesRef.current.cabinets)}：新建 ${res.createdCount} 项`];
      if (existing > 0) parts.push(`已存在 ${existing} 项`);
      if (res.failed.length > 0) parts.push(`失败 ${res.failed.length} 项（${pathName(res.failed[0].path)}：${res.failed[0].error}）`);
      if (truncated) parts.push("文件夹很大，只导入了前 2000 个文件");
      setOutcome({ text: parts.join("，"), created: res.createdCount, existing, failed: res.failed.length, auto });
      setStep("done");
      if (doneTimerRef.current !== null) window.clearTimeout(doneTimerRef.current);
      doneTimerRef.current = window.setTimeout(() => {
        doneTimerRef.current = null;
        if (mountedRef.current) finish(paths.length);
      }, auto ? AUTO_DONE_MS : DONE_MS);
    } catch (e) {
      runningRef.current = false;
      if (!mountedRef.current) return;
      setError(`收纳失败：${errorText(e)}`);
      setStep("choose");
    }
  }, [finish]);

  useEffect(() => {
    const w = window as unknown as { __tlCollectPerf?: unknown[] };
    (w.__tlCollectPerf ??= []).push({
      id: session.id,
      count: session.paths.length,
      invocations: session.invocations,
      startedMs: session.startedMs,
      renderedMs: Date.now(),
    });
  }, [session.id, session.paths.length, session.invocations, session.startedMs]);

  useEffect(() => {
    let disposed = false;
    void Promise.all([db.getTags(), db.getCabinets(), db.classifyImportPaths(session.paths), db.getCollectPreference()])
      .then(([t, c, cls, pref]) => {
        if (disposed) return;
        namesRef.current = { tags: t, cabinets: c };
        setTags(t);
        setCabinets(c);
        setFolders(cls.folders);
        setInitializedSessionId(session.id);
        if (autoTried.current === session.id) return;
        autoTried.current = session.id;
        const choice = usablePreference(pref, t, c);
        if (choice && session.paths.length > 0) void execute(choice, true, false);
      })
      .catch((e: unknown) => {
        if (!disposed) {
          setInitializedSessionId(session.id);
          setError(`读取失败：${errorText(e)}`);
        }
      });
    return () => { disposed = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [session.id, session.paths.length, execute]);

  useEffect(() => {
    if (step === "tag") filterRef.current?.focus();
    else if (step === "choose" || step === "cabinet") {
      const btn = rootRef.current?.querySelector<HTMLButtonElement>("button:not(:disabled)");
      if (btn) btn.focus();
      else rootRef.current?.focus();
    }
  }, [step]);

  const choiceBase = { folderMode, tagIds: [] as number[], cabinetId: null as number | null };
  const cancel = useCallback(() => finish(sessionRef.current.paths.length), [finish]);

  useEffect(() => {
    const onWindowKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.key === "Process") return;
      if (event.key !== "Escape") return;
      event.preventDefault();
      if (step === "tag" || step === "cabinet") setStep("choose");
      else if (step === "choose") cancel();
    };
    window.addEventListener("keydown", onWindowKeyDown);
    return () => window.removeEventListener("keydown", onWindowKeyDown);
  }, [step, cancel]);
  const runImport = () => void execute({ ...choiceBase, action: "import" }, false, remember);
  const runTag = () => {
    if (picked.length > 0) void execute({ ...choiceBase, action: "tag", tagIds: picked }, false, remember);
  };
  const runCabinet = (id: number) => void execute({ ...choiceBase, action: "cabinet", cabinetId: id }, false, remember);

  const visibleTags = useMemo(() => {
    const q = filter.trim().toLowerCase();
    return q ? tags.filter((t) => t.name.toLowerCase().includes(q)) : tags;
  }, [tags, filter]);
  const renderedTags = useMemo(() => visibleTags.slice(0, 80), [visibleTags]);
  const pickedSet = useMemo(() => new Set(picked), [picked]);
  const targets = useMemo(() => collectableCabinets(cabinets), [cabinets]);
  const cabinetLabels = useMemo(() => buildCabinetPathLabels(cabinets), [cabinets]);
  const togglePick = (id: number) => setPicked((p) => (p.includes(id) ? p.filter((x) => x !== id) : [...p, id]));

  useEffect(() => {
    if (step !== "tag") return;
    tagListRef.current?.querySelector<HTMLElement>('[aria-selected="true"]')?.scrollIntoView?.({ block: "nearest" });
  }, [step, index]);

  const onKeyDown = (event: React.KeyboardEvent) => {
    if (isImeKeyboardEvent(event)) return;
    if (event.key === "Escape") {
      event.preventDefault();
      if (step === "tag" || step === "cabinet") setStep("choose");
      else if (step === "choose") cancel();
      return;
    }
    if (initialized && step === "choose" && session.paths.length > 0 && !event.ctrlKey && !event.altKey && !event.metaKey) {
      const k = event.key.toLowerCase();
      if (k === "t") { event.preventDefault(); setIndex(0); setStep("tag"); }
      else if (k === "c") { event.preventDefault(); setIndex(0); setStep("cabinet"); }
      else if (k === "i") { event.preventDefault(); runImport(); }
    }
  };

  const onTagKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (isImeKeyboardEvent(event)) return;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      if (renderedTags.length === 0) return;
      setIndex((i) => stepIndex(renderedTags.length, Math.max(0, Math.min(i, renderedTags.length - 1)), event.key === "ArrowDown" ? 1 : -1));
    } else if (event.key === "Enter") {
      event.preventDefault();
      if (event.ctrlKey || event.metaKey) runTag();
      else {
        if (renderedTags.length === 0) return;
        const tag = renderedTags[Math.max(0, Math.min(index, renderedTags.length - 1))];
        if (tag) togglePick(tag.id);
      }
    }
  };

  const initialized = initializedSessionId === session.id;
  const count = session.paths.length;
  const hasFolders = (folders?.length ?? 0) > 0;
  const folderSet = useMemo(() => new Set(folders ?? []), [folders]);
  const busy = !initialized || step === "running" || step === "done";
  const showFooter = Boolean(error || outcome || step === "running");

  return (
    <div className="quick-shell quick-collect" data-testid="quick-collect" data-session-id={session.id} ref={rootRef} tabIndex={-1} onKeyDown={onKeyDown}>
      <div className="quick-collect-header">
        <div className="quick-collect-title" data-testid="collect-summary" data-count={count} data-invocations={session.invocations}>
          收纳 {count} 项{hasFolders ? `（含 ${folders!.length} 个文件夹）` : ""}
          {session.invocations > 1 && <span className="quick-collect-note">合并了 {session.invocations} 次右键调用</span>}
        </div>
        {(session.truncated || session.invalid > 0) && (
          <div className="quick-collect-note" data-testid="collect-warning">
            {session.truncated && "一次最多收纳 1000 项，其余已忽略。"}
            {session.invalid > 0 && `${session.invalid} 个路径不存在或无效，已忽略。`}
          </div>
        )}
      </div>
      <div className="quick-collect-body">
      {count === 0 ? (
        <div className="quick-empty">
          <span>没有可收纳的有效路径。</span>
          <div className="quick-collect-subbar">
            <button type="button" className="quick-button" onClick={cancel}>关闭</button>
          </div>
        </div>
      ) : step === "tag" ? (
        <div className="quick-picker" data-testid="collect-tag-picker">
          <div className="quick-picker-title">选标签（Enter 勾选，{isMacPlatform() ? "⌘" : "Ctrl"}+Enter 收纳，Esc 返回）</div>
          <input
            ref={filterRef}
            className="quick-input quick-input-box"
            aria-label="筛选标签"
            placeholder="筛选标签…"
            value={filter}
            onChange={(e) => { setFilter(e.target.value); setIndex(0); }}
            onKeyDown={onTagKeyDown}
          />
          <ul ref={tagListRef} role="listbox" aria-label="标签" aria-multiselectable="true" className="quick-list">
            {renderedTags.length === 0 && <li className="quick-empty">没有匹配的标签（新建标签请在主窗口操作）</li>}
            {renderedTags.map((tag, i) => {
              const checked = pickedSet.has(tag.id);
              return (
                <li
                  key={tag.id}
                  role="option"
                  aria-selected={i === index}
                  aria-checked={checked}
                  data-testid="collect-tag-option"
                  data-tag-id={tag.id}
                  className="quick-row"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => { setIndex(i); togglePick(tag.id); }}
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
          <div className="quick-collect-subbar">
            <button type="button" className="quick-button" onClick={() => setStep("choose")}>
              返回
            </button>
            <button type="button" className="quick-button quick-button-primary" data-testid="collect-confirm" disabled={picked.length === 0} onClick={runTag}>
              收纳并打上 {picked.length} 个标签
            </button>
          </div>
        </div>
      ) : step === "cabinet" ? (
        <div className="quick-picker" data-testid="collect-cabinet-picker">
          <div className="quick-picker-title">放入哪个文件柜（关联目录柜由磁盘文件夹决定成员，不在此列）</div>
          <div className="quick-list">
            {targets.length === 0 && <div className="quick-empty">没有可放入的普通文件柜（请先在主窗口新建）</div>}
            {targets.map((c) => (
              <button key={c.id} type="button" className="quick-button quick-row-button" data-testid="collect-cabinet-option" data-cabinet-id={c.id} onClick={() => runCabinet(c.id)}>
                <span className="quick-tag-dot" style={{ background: c.color }} /> {cabinetLabels.get(c.id) ?? c.name}
              </button>
            ))}
          </div>
          <div className="quick-collect-subbar">
            <button type="button" className="quick-button" onClick={() => setStep("choose")}>
              返回
            </button>
          </div>
        </div>
      ) : (
        <>
          <ul className="quick-collect-paths" aria-label="待收纳">
            {session.paths.slice(0, 8).map((p) => (
              <li key={p} className="collect-chip" data-testid="collect-path" title={p}>
                {folderSet.has(p) ? <Folder aria-hidden="true" strokeWidth={1.8} /> : <FileText aria-hidden="true" strokeWidth={1.8} />}
                <span className="quick-name">{pathName(p)}</span>
              </li>
            ))}
            {count > 8 && <li className="quick-collect-more">…还有 {count - 8} 项</li>}
          </ul>
          {hasFolders && (
            <div role="radiogroup" aria-label="文件夹导入方式" className="quick-collect-modes">
              {(Object.keys(FOLDER_MODE_LABELS) as FolderMode[]).map((mode) => {
                const checked = folderMode === mode;
                return (
                  <label key={mode} className="collect-mode-option" data-checked={checked ? "true" : "false"} title={FOLDER_MODE_HINTS[mode]}>
                    <input type="radio" name="collect-folder-mode" data-testid={`collect-folder-mode-${mode}`} checked={checked} disabled={busy} onChange={() => setFolderMode(mode)} />
                    {FOLDER_MODE_LABELS[mode]}
                  </label>
                );
              })}
            </div>
          )}
          <div className="quick-collect-actions">
            <button type="button" className="collect-card collect-card-rec" data-testid="collect-action-tag" disabled={busy} onClick={() => { setIndex(0); setStep("tag"); }}>
              <span className="collect-card-icon" aria-hidden="true"><FileText strokeWidth={1.8} /></span>
              <span className="collect-card-body">
                <span className="collect-card-title">打标签 <kbd className="collect-kbd">T</kbd></span>
                <span className="collect-card-desc">给文件打上标签后收入对象库</span>
              </span>
              <span className="collect-card-badge">推荐</span>
            </button>
            <button type="button" className="collect-card" data-testid="collect-action-cabinet" disabled={busy} onClick={() => { setIndex(0); setStep("cabinet"); }}>
              <span className="collect-card-icon" aria-hidden="true"><Folder strokeWidth={1.8} /></span>
              <span className="collect-card-body">
                <span className="collect-card-title">放入文件柜 <kbd className="collect-kbd">C</kbd></span>
                <span className="collect-card-desc">放到已有的普通文件柜里</span>
              </span>
            </button>
            <button type="button" className="collect-card" data-testid="collect-action-import" disabled={busy} onClick={runImport}>
              <span className="collect-card-icon" aria-hidden="true"><FilePlus strokeWidth={1.8} /></span>
              <span className="collect-card-body">
                <span className="collect-card-title">仅导入 <kbd className="collect-kbd">I</kbd></span>
                <span className="collect-card-desc">先入库，稍后再整理</span>
              </span>
            </button>
          </div>
          <label className="quick-collect-remember">
            <input type="checkbox" data-testid="collect-remember" checked={remember} disabled={busy} onChange={(e) => setRemember(e.target.checked)} />
            记住本次选择，下次直接执行
          </label>
        </>
      )}
      </div>
      {showFooter && (
        <div className="quick-footer">
          {error ? (
            <span role="alert" className="quick-error" data-testid="collect-error">{error}</span>
          ) : outcome ? (
            <span role="status" data-testid="collect-result" data-created={outcome.created} data-existing={outcome.existing} data-failed={outcome.failed} data-auto={outcome.auto}>
              {outcome.auto && !forgotten ? "按记住的选择" : ""}{outcome.text}
              {outcome.auto && (forgotten ? "（已改为每次询问）" : (
                <button type="button" className="quick-button quick-link" data-testid="collect-forget" onClick={() => {
                  void db.setCollectPreference(null).then(() => setForgotten(true)).catch(() => {});
                }}>改为每次询问</button>
              ))}
            </span>
          ) : (
            <span>正在收纳…</span>
          )}
        </div>
      )}
    </div>
  );
}
