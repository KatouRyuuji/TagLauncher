import { compareSortOrder } from "../lib/sidebarOrder";
import { memo, useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { createPortal } from "react-dom";
import type { Tag } from "../types";
import { useAppStore } from "../stores/appStore";
import { useEscapeKey } from "../hooks/useEscapeKey";
import { useImeComposition } from "../hooks/useImeComposition";
import { useFocusTrap } from "../hooks/useFocusTrap";
import { ItemVisualIcon } from "./ItemVisualIcon";
import { DialogHeader } from "./DialogHeader";
import { ancestorsOf } from "../lib/tagGraph";
import { descendantIds } from "../lib/tagHierarchyDrag";
import { flattenTagTree } from "../lib/tagTree";
import { compareNames, isImeKeyboardEvent } from "../lib/itemQuery";
import { findTagByNameInsensitive } from "../lib/tagNames";
import { pickRandomTagColor } from "../lib/tagColors";
import { useTagItems } from "../hooks/useTagItems";

/** 候选胶囊最大首屏渲染数量，超大标签集提示继续输入过滤词，防止数千按钮撑卡 DOM */
const MAX_VISIBLE_CANDIDATE_PILLS = 240;

interface TagRelationsEditorProps {
  tags: Tag[];
  /** 数据代：对象数据变化时重取关联对象 */
  dataEpoch: number;
  onAddRelation: (parentId: number, childId: number) => Promise<void>;
  onRemoveRelation: (parentId: number, childId: number) => Promise<void>;
  onAddTag: (name: string, color: string) => Promise<Tag>;
  onRemoveTag: (id: number) => Promise<void>;
  onClose: () => void;
  /** 打开时对准的标签（侧栏当前父标签 / 右键「添加子标签」）；缺省或已失效回退第一个 */
  initialTagId?: number | null;
}

const compareRelationTags = (a: Tag, b: Tag) => compareSortOrder(a, b) || compareNames(a.name, b.name);

interface RelationNavRowProps {
  tag: Tag;
  depth: 0 | 1 | 2;
  active: boolean;
  activeRef?: React.Ref<HTMLButtonElement>;
  onSelect: (id: number) => void;
}

const RelationNavRow = memo(function RelationNavRow({
  tag,
  depth,
  active,
  activeRef,
  onSelect,
}: RelationNavRowProps) {
  return (
    <button
      ref={activeRef}
      type="button"
      aria-current={active ? "true" : undefined}
      onClick={() => onSelect(tag.id)}
      style={{ paddingLeft: `${10 + depth * 14}px` }}
      className={`flex items-center gap-2 rounded-[var(--radius-sm)] py-1.5 pr-2.5 text-left text-sm ${
        active
          ? "bg-[var(--accent-primary-bg-light)] font-semibold text-[var(--text-primary)]"
          : "text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
      }`}
    >
      <span
        className="h-[10px] w-[10px] shrink-0 rounded-[3px]"
        style={{ backgroundColor: tag.color }}
      />
      <span className="min-w-0 flex-1 truncate">{tag.name}</span>
    </button>
  );
});

/**
 * 标签关系编辑器：为每个标签维护父标签（多继承），并预览该标签关联的对象。
 * 父标签是子标签的超集；筛选时选中父标签会并入其所有后代对象。后端拒绝成环关系。
 */
export function TagRelationsEditor({ tags, dataEpoch, onAddRelation, onRemoveRelation, onAddTag, onRemoveTag, onClose, initialTagId = null }: TagRelationsEditorProps) {
  const relations = useAppStore((s) => s.tagRelations);
  const tagById = useMemo(() => new Map(tags.map((t) => [t.id, t])), [tags]);
  const tagRows = useMemo(
    () => flattenTagTree(tags, relations, compareRelationTags, { uniqueIds: true }),
    [tags, relations],
  );
  const initialTarget = initialTagId != null && tagById.has(initialTagId) ? initialTagId : null;
  const [focusedId, setFocusedId] = useState<number | null>(initialTarget ?? tags[0]?.id ?? null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (focusedId != null && tagById.has(focusedId)) return;
    setFocusedId(tags[0]?.id ?? null);
  }, [tags, tagById, focusedId]);

  useEscapeKey(onClose);
  const contentRef = useFocusTrap<HTMLDivElement>({ active: true, autoFocus: initialTarget == null });
  const childInputRef = useRef<HTMLInputElement>(null);
  const childComposingRef = useRef(false);
  const focusedRowRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (initialTarget == null) return;
    focusedRowRef.current?.scrollIntoView({ block: "nearest" });
    childInputRef.current?.focus();
  }, []);

  const handleSelectFocused = useCallback((id: number) => {
    setFocusedId(id);
    setError(null);
  }, []);

  const focused = focusedId == null ? null : tagById.get(focusedId) ?? null;

  // 单源 O(V+E) 计算当前选中标签的直接父/子、全部后代与全部祖先，
  // 替代旧实现每次输入字符都全图构建 buildDescendantsMap(O(V*(V+E)))。
  const relationMeta = useMemo(() => {
    if (!focused) {
      return {
        parentIds: [] as number[],
        childIds: [] as number[],
        ancestorIds: new Set<number>(),
        candidates: [] as Tag[],
        childCandidates: [] as Tag[],
      };
    }
    const fid = focused.id;
    const parentIds: number[] = [];
    const childIds: number[] = [];
    for (let i = 0; i < relations.length; i++) {
      const r = relations[i];
      if (r.childId === fid) parentIds.push(r.parentId);
      if (r.parentId === fid) childIds.push(r.childId);
    }
    const parentSet = new Set(parentIds);
    const childSet = new Set(childIds);
    const focusedDescendants = descendantIds(fid, relations);
    const ancestorIds = ancestorsOf(fid, relations);
    const candidates = tags.filter(
      (t) => t.id !== fid && !parentSet.has(t.id) && !focusedDescendants.has(t.id),
    );
    const childCandidates = tags.filter(
      (t) => t.id !== fid && !childSet.has(t.id) && !ancestorIds.has(t.id),
    );
    return { parentIds, childIds, ancestorIds, candidates, childCandidates };
  }, [focused, relations, tags]);

  const { parentIds, childIds, ancestorIds, candidates, childCandidates } = relationMeta;
  const childCount = childIds.length;

  const [candidateFilter, setCandidateFilter] = useState("");
  const [appliedFilter, setAppliedFilter] = useState("");
  const filterIme = useImeComposition<string>(setAppliedFilter);
  const candidateQuery = appliedFilter.trim().toLowerCase();
  const visibleCandidates = useMemo(
    () => (candidateQuery ? candidates.filter((t) => t.name.toLowerCase().includes(candidateQuery)) : candidates),
    [candidates, candidateQuery],
  );

  const [childFilter, setChildFilter] = useState("");
  const [appliedChildFilter, setAppliedChildFilter] = useState("");
  const childFilterIme = useImeComposition<string>(setAppliedChildFilter);
  const childQuery = appliedChildFilter.trim().toLowerCase();
  const visibleChildCandidates = useMemo(
    () => (childQuery ? childCandidates.filter((t) => t.name.toLowerCase().includes(childQuery)) : childCandidates),
    [childCandidates, childQuery],
  );
  const [childName, setChildName] = useState("");

  useEffect(() => {
    childComposingRef.current = false;
    setChildName("");
    setChildFilter("");
    setAppliedChildFilter("");
    setCandidateFilter("");
    setAppliedFilter("");
  }, [focusedId]);

  const { count: focusedCount, items: focusedItems } = useTagItems(focused?.id ?? null, 30, dataEpoch);

  const runMutation = async (action: () => Promise<void>) => {
    setError(null);
    setBusy(true);
    try {
      await action();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const submitNewChild = async () => {
    if (!focused || busy) return;
    const name = childName.trim();
    if (!name) return;
    setError(null);
    setBusy(true);
    let createdId: number | null = null;
    try {
      const existing = findTagByNameInsensitive(tags, name);
      let childId: number;
      if (existing) {
        childId = existing.id;
      } else {
        const created = await onAddTag(name, pickRandomTagColor());
        createdId = created.id;
        childId = created.id;
      }
      if (childId === focused.id) {
        throw new Error("不能把标签设为自己的子标签");
      }
      if (ancestorIds.has(childId)) {
        throw new Error(`「${name}」是当前标签的上级，不能再设为子标签（会成环）`);
      }
      await onAddRelation(focused.id, childId);
      setChildName("");
      setChildFilter("");
      setAppliedChildFilter("");
    } catch (e) {
      if (createdId != null) {
        await onRemoveTag(createdId).catch(() => {});
      }
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const cappedCandidates = visibleCandidates.length > MAX_VISIBLE_CANDIDATE_PILLS
    ? visibleCandidates.slice(0, MAX_VISIBLE_CANDIDATE_PILLS)
    : visibleCandidates;
  const cappedChildCandidates = visibleChildCandidates.length > MAX_VISIBLE_CANDIDATE_PILLS
    ? visibleChildCandidates.slice(0, MAX_VISIBLE_CANDIDATE_PILLS)
    : visibleChildCandidates;

  return createPortal(
    <div
      data-workspace-overlay=""
      className="fixed inset-0 flex items-center justify-center p-4"
      style={{ backgroundColor: "var(--overlay-bg)", zIndex: "var(--z-editor-panel)" }}
      onClick={onClose}
    >
      <div
        ref={contentRef}
        className="modal-surface dialog-panel w-[min(880px,calc(100vw-2rem))]"
        role="dialog"
        aria-modal="true"
        aria-label="标签关系"
        onClick={(event) => event.stopPropagation()}
      >
        <DialogHeader title="管理父子层级" description="可为当前标签添加父标签或子标签。筛选父标签默认包含后代对象。每个标签可以关联多个父标签。" onClose={onClose} />

        <div className="dialog-body flex-1">
        {tags.length === 0 ? (
          <div className="surface-card-soft mt-5 flex flex-col items-center px-6 py-10 text-center">
            <div className="flex h-12 w-12 items-center justify-center rounded-[var(--radius-full)] bg-[var(--accent-primary-bg)] text-[var(--accent-primary)]">
              <svg className="h-6 w-6" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={1.6}>
                <path strokeLinecap="round" strokeLinejoin="round" d="M12 4.5a2 2 0 1 1 0 4 2 2 0 0 1 0-4Zm-6 11a2 2 0 1 1 0 4 2 2 0 0 1 0-4Zm12 0a2 2 0 1 1 0 4 2 2 0 0 1 0-4ZM12 8.5v3m0 0-4.5 3.6M12 11.5l4.5 3.6" />
              </svg>
            </div>
            <h3 className="mt-3 text-sm font-semibold text-[var(--text-primary)]">还没有标签</h3>
            <p className="mt-1.5 text-sm leading-relaxed text-[var(--text-muted)]">
              层级关系建立在标签之上——先在侧栏「标签」区新建标签，再回来把它们组织成父子层级。
            </p>
          </div>
        ) : (
          <div className="mt-2 grid gap-5 lg:grid-cols-[240px_minmax(0,1fr)]">
            <div>
              <div className="text-label">选择标签</div>
              <div className="mt-2 flex max-h-[280px] flex-col gap-0.5 overflow-y-auto [scrollbar-gutter:stable]">
                {tagRows.map(({ tag, depth }) => {
                  const active = tag.id === focusedId;
                  return (
                    <RelationNavRow
                      key={tag.id}
                      tag={tag}
                      depth={depth}
                      active={active}
                      activeRef={active ? focusedRowRef : undefined}
                      onSelect={handleSelectFocused}
                    />
                  );
                })}
              </div>
            </div>

            {focused && (
              <div>
              <div className="rounded-[var(--radius-lg)] border border-[var(--border-subtle)] bg-[color-mix(in_srgb,var(--bg-card)_70%,transparent)] p-4">
                <div className="flex items-center gap-2 text-sm font-semibold text-[var(--text-primary)]">
                  <span
                    className="h-4 w-1 rounded-full"
                    style={{ backgroundColor: focused.color }}
                  />
                  <span className="truncate">{focused.name}</span>
                  <span className="text-xs font-normal text-[var(--text-faint)]">
                    {parentIds.length} 个父 · {childCount} 个子
                  </span>
                </div>

                {/* 当前父标签 */}
                <div className="mt-3">
                  <div className="text-label">父标签（点击移除）</div>
                  <div className="mt-2 flex flex-wrap gap-2">
                    {parentIds.length === 0 ? (
                      <span className="text-xs text-[var(--text-faint)]">暂无父标签（此标签为顶层集合）</span>
                    ) : (
                      parentIds.map((pid) => {
                        const p = tagById.get(pid);
                        if (!p) return null;
                        return (
                          <button
                            key={pid}
                            type="button"
                            disabled={busy}
                            onClick={() => runMutation(() => onRemoveRelation(pid, focused.id))}
                            className="tag-pill group gap-1.5 px-2.5 py-1 text-xs disabled:opacity-50"
                            style={{ "--tag-color": p.color } as CSSProperties}
                            aria-label={`移除父标签「${p.name}」`}
                            title="点击移除该父标签"
                          >
                            <span className="max-w-[120px] truncate">{p.name}</span>
                            <svg className="h-3 w-3 opacity-60 group-hover:opacity-100" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={2.2}>
                              <path strokeLinecap="round" strokeLinejoin="round" d="M6 6l12 12M18 6 6 18" />
                            </svg>
                          </button>
                        );
                      })
                    )}
                  </div>
                </div>

                {/* 添加父标签 */}
                <div className="mt-4">
                  <div className="text-label">添加父标签</div>
                  {candidates.length > 8 && (
                    <input
                      type="search"
                      value={candidateFilter}
                      onChange={(event) => { setCandidateFilter(event.target.value); filterIme.onChange(event.target.value); }}
                      onCompositionStart={filterIme.onCompositionStart}
                      onCompositionEnd={filterIme.onCompositionEnd}
                      placeholder="过滤父标签"
                      aria-label="过滤父标签"
                      className="input-frame mt-2 w-full rounded-[var(--radius-sm)] border border-[var(--border-subtle)] bg-[var(--bg-input)] px-2 py-1.5 text-xs text-[var(--text-primary)] placeholder:text-[var(--text-placeholder)]"
                    />
                  )}
                  <div className="mt-2 flex max-h-[120px] flex-wrap gap-2 overflow-y-auto">
                    {cappedCandidates.length === 0 ? (
                      <span className="text-xs text-[var(--text-faint)]">
                        {candidates.length === 0 ? "没有可添加的父标签" : "无匹配标签"}
                      </span>
                    ) : (
                      <>
                        {cappedCandidates.map((c) => (
                          <button
                            key={c.id}
                            type="button"
                            disabled={busy}
                            onClick={() => runMutation(() => onAddRelation(c.id, focused.id))}
                            aria-label={`添加父标签「${c.name}」`}
                            className="flex items-center gap-1.5 rounded-[var(--radius-sm)] bg-[var(--bg-hover)] px-2.5 py-1 text-xs text-[var(--text-secondary)] hover:text-[var(--accent-primary)] disabled:opacity-50"
                          >
                            <span className="max-w-[120px] truncate">{c.name}</span>
                            <span className="text-[var(--text-faint)]">＋</span>
                          </button>
                        ))}
                        {visibleCandidates.length > MAX_VISIBLE_CANDIDATE_PILLS && (
                          <span className="self-center text-xs text-[var(--text-faint)]">
                            还有 {visibleCandidates.length - MAX_VISIBLE_CANDIDATE_PILLS} 个，请输入关键词过滤…
                          </span>
                        )}
                      </>
                    )}
                  </div>
                </div>

                <div className="mt-4">
                  <div className="text-label">子标签（点击移除）</div>
                  <div className="mt-2 flex flex-wrap gap-2">
                    {childIds.length === 0 ? (
                      <span className="text-xs text-[var(--text-faint)]">暂无子标签</span>
                    ) : (
                      childIds.map((cid) => {
                        const child = tagById.get(cid);
                        if (!child) return null;
                        return (
                          <button
                            key={cid}
                            type="button"
                            disabled={busy}
                            onClick={() => runMutation(() => onRemoveRelation(focused.id, cid))}
                            className="tag-pill group gap-1.5 px-2.5 py-1 text-xs disabled:opacity-50"
                            style={{ "--tag-color": child.color } as CSSProperties}
                            aria-label={`移除子标签「${child.name}」`}
                            title="点击移除该子标签关系"
                          >
                            <span className="max-w-[120px] truncate">{child.name}</span>
                            <svg className="h-3 w-3 opacity-60 group-hover:opacity-100" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={2.2}>
                              <path strokeLinecap="round" strokeLinejoin="round" d="M6 6l12 12M18 6 6 18" />
                            </svg>
                          </button>
                        );
                      })
                    )}
                  </div>
                </div>

                <div className="mt-4">
                  <div className="text-label">添加子标签</div>
                  <form
                    className="mt-2 flex gap-2"
                    onSubmit={(event) => {
                      event.preventDefault();
                      if (childComposingRef.current) return;
                      void submitNewChild();
                    }}
                  >
                    <input
                      ref={childInputRef}
                      type="text"
                      value={childName}
                      onChange={(event) => setChildName(event.target.value)}
                      onCompositionStart={() => { childComposingRef.current = true; }}
                      onCompositionEnd={() => { childComposingRef.current = false; }}
                      onBlur={() => { childComposingRef.current = false; }}
                      onKeyDown={(event) => {
                        if (event.key === "Enter" && isImeKeyboardEvent(event)) {
                          event.preventDefault();
                        }
                      }}
                      placeholder="新建或复用同名标签"
                      aria-label="新建子标签"
                      disabled={busy}
                      className="input-frame min-w-0 flex-1 rounded-[var(--radius-sm)] border border-[var(--border-subtle)] bg-[var(--bg-input)] px-2 py-1.5 text-xs text-[var(--text-primary)] placeholder:text-[var(--text-placeholder)]"
                    />
                    <button
                      type="submit"
                      disabled={busy || childName.trim() === ""}
                      className="action-button h-8 min-h-8 shrink-0 px-2.5 text-xs disabled:opacity-50"
                    >
                      添加
                    </button>
                  </form>
                  {childCandidates.length > 8 && (
                    <input
                      type="search"
                      value={childFilter}
                      onChange={(event) => { setChildFilter(event.target.value); childFilterIme.onChange(event.target.value); }}
                      onCompositionStart={childFilterIme.onCompositionStart}
                      onCompositionEnd={childFilterIme.onCompositionEnd}
                      placeholder="搜索已有标签"
                      aria-label="搜索已有子标签"
                      className="input-frame mt-2 w-full rounded-[var(--radius-sm)] border border-[var(--border-subtle)] bg-[var(--bg-input)] px-2 py-1.5 text-xs text-[var(--text-primary)] placeholder:text-[var(--text-placeholder)]"
                    />
                  )}
                  <div className="mt-2 flex max-h-[120px] flex-wrap gap-2 overflow-y-auto">
                    {cappedChildCandidates.length === 0 ? (
                      <span className="text-xs text-[var(--text-faint)]">
                        {childCandidates.length === 0 ? "没有可添加的子标签" : "无匹配标签"}
                      </span>
                    ) : (
                      <>
                        {cappedChildCandidates.map((c) => (
                          <button
                            key={c.id}
                            type="button"
                            disabled={busy}
                            onClick={() => runMutation(() => onAddRelation(focused.id, c.id))}
                            aria-label={`添加子标签「${c.name}」`}
                            className="flex items-center gap-1.5 rounded-[var(--radius-sm)] bg-[var(--bg-hover)] px-2.5 py-1 text-xs text-[var(--text-secondary)] hover:text-[var(--accent-primary)] disabled:opacity-50"
                          >
                            <span className="max-w-[120px] truncate">{c.name}</span>
                            <span className="text-[var(--text-faint)]">＋</span>
                          </button>
                        ))}
                        {visibleChildCandidates.length > MAX_VISIBLE_CANDIDATE_PILLS && (
                          <span className="self-center text-xs text-[var(--text-faint)]">
                            还有 {visibleChildCandidates.length - MAX_VISIBLE_CANDIDATE_PILLS} 个，请输入关键词过滤…
                          </span>
                        )}
                      </>
                    )}
                  </div>
                </div>

                {error && (
                  <div className="mt-3 rounded-[var(--radius-md)] border border-[color-mix(in_srgb,var(--color-danger)_30%,transparent)] bg-[var(--color-danger-bg)] px-3 py-2 text-xs text-[var(--color-danger-ink)]">
                    {error}
                  </div>
                )}
              </div>

              {focusedCount === 0 ? (
                <p className="mt-4 text-xs text-[var(--text-faint)]">关联对象 · 0 —— 还没有对象打上此标签</p>
              ) : (
                <div className="mt-4 rounded-[var(--radius-lg)] border border-[var(--border-subtle)] bg-[color-mix(in_srgb,var(--bg-card)_70%,transparent)] p-4">
                  <div className="text-label">关联对象 · {focusedCount}</div>
                  <div className="mt-2 grid max-h-[180px] grid-cols-2 gap-2 overflow-y-auto">
                    {focusedItems.slice(0, 30).map((it) => (
                      <div
                        key={it.id}
                        className="flex min-w-0 items-center gap-2 rounded-[var(--radius-md)] border border-[var(--border-subtle)] bg-[var(--bg-card)] px-2 py-1.5"
                        title={it.name}
                      >
                        <div className="flex h-7 w-7 shrink-0 items-center justify-center overflow-hidden rounded-[var(--radius-sm)] border border-[var(--border-subtle)] bg-[var(--bg-hover)] text-[length:calc(15px*var(--ui-font-scale,1))]">
                          <ItemVisualIcon item={it} emojiClass="leading-none" imageClass="h-full w-full object-cover" />
                        </div>
                        <span className="min-w-0 flex-1 truncate text-xs text-[var(--text-secondary)]">{it.name}</span>
                      </div>
                    ))}
                    {focusedCount > 30 && (
                      <div className="col-span-2 px-1 py-1 text-center text-xs text-[var(--text-faint)]">
                        还有 {focusedCount - 30} 个…
                      </div>
                    )}
                  </div>
                </div>
              )}
              </div>
            )}
          </div>
        )}
        </div>

        <div className="dialog-footer justify-end">
          <button type="button" onClick={onClose} className="action-button action-button-primary">
            完成
          </button>
        </div>
      </div>
    </div>,
    document.body,
  );
}
