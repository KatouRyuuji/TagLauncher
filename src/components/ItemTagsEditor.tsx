import { compareSortOrder } from "../lib/sidebarOrder";
import { memo, useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import { Check, X } from "lucide-react";
import { createPortal } from "react-dom";
import type { AddNewTagResult, ItemWithTags, Tag } from "../types";
import { useEscapeKey } from "../hooks/useEscapeKey";
import { useImeComposition } from "../hooks/useImeComposition";
import { useFocusTrap } from "../hooks/useFocusTrap";
import { isImeKeyboardEvent, compareNames } from "../lib/itemQuery";
import { itemDisplayName } from "../lib/itemDisplay";
import { tagFilterPlaceholder } from "../lib/itemActionCopy";
import { showToast } from "../lib/toast";
import { DialogHeader } from "./DialogHeader";
import { flattenTagTree, type TagTreeRow } from "../lib/tagTree";
import { useAppStore } from "../stores/appStore";
import { matchesNameQuery } from "../lib/nameMatch";
import { ensurePinyin, getPinyinFn } from "../lib/pinyinProvider";
import { scopedTagSearch, scopeSearchKey } from "../lib/tagScopeSearch";
import { TagScopeNotice } from "./TagScopeNotice";

// 标签数超过阈值才显示过滤框（与 BatchSelectionToolbar 的 TAG_MENU_FILTER_THRESHOLD 对齐）
const TAG_FILTER_THRESHOLD = 8;
// 大规模标签库虚拟滚动启用阈值（小列表及无真实视口高度的测试环境保持直接渲染）
const VIRTUAL_TAG_THRESHOLD = 100;
const TAG_ROW_HEIGHT = 38;

interface ItemTagsEditorProps {
  item: ItemWithTags;
  tags: Tag[];
  onSave: (tagIds: number[]) => Promise<void>;
  onAddNewTag: (name: string, baseTagIds: number[]) => Promise<AddNewTagResult>;
  /** 取消时回收本次会话新建但未落库的空标签 */
  onRecycleNewTags?: (tagIds: number[]) => Promise<void>;
  onClose: () => void;
}

interface TagOptionRowProps {
  tag: Tag;
  depth: 0 | 1 | 2;
  selected: boolean;
  disabled: boolean;
  onToggle: (id: number) => void;
}

const TagOptionRow = memo(function TagOptionRow({
  tag,
  depth,
  selected,
  disabled,
  onToggle,
}: TagOptionRowProps) {
  return (
    <button
      type="button"
      onClick={() => onToggle(tag.id)}
      disabled={disabled}
      aria-pressed={selected}
      aria-label={tag.name}
      className={`flex min-h-9 w-full items-center gap-2.5 rounded-[var(--radius-sm)] pr-3 text-left text-[length:calc(13px*var(--ui-font-scale,1))] transition-colors ${selected
        ? "bg-[var(--bg-hover)] font-medium text-[var(--text-primary)]"
        : "text-[var(--text-secondary)] hover:bg-[var(--bg-hover)]"}`}
      style={{
        paddingLeft: `${12 + depth * 18}px`,
      }}
    >
      <span aria-hidden="true" className={`flex h-4 w-4 shrink-0 items-center justify-center rounded-[var(--radius-sm)] border ${selected ? "border-[var(--accent-primary)] bg-[var(--accent-primary)] text-[var(--text-invert)]" : "border-[var(--border-strong)]"}`}>
        {selected && <Check size={11} strokeWidth={2.5} />}
      </span>
      <span className="tag-pill min-w-0 truncate px-2 py-0.5" style={{ "--tag-color": tag.color } as CSSProperties} title={tag.name}>{tag.name}</span>
    </button>
  );
});

const compareEditorTags = (a: Tag, b: Tag) => compareSortOrder(a, b) || compareNames(a.name, b.name);

export function ItemTagsEditor({ item, tags, onSave, onAddNewTag, onRecycleNewTags, onClose }: ItemTagsEditorProps) {
  const tagRelations = useAppStore((state) => state.tagRelations);
  // F04c：当前层 = 侧栏已选的正向标签；先在其下级里过滤，没有命中再提示转全局
  const scopeIds = useAppStore((state) => state.selectedTagIds);
  const [selectedIds, setSelectedIds] = useState<number[]>(() => item.tags.map((tag) => tag.id));
  const [saving, setSaving] = useState(false);
  const [creating, setCreating] = useState(false);
  const [newTagName, setNewTagName] = useState("");
  const [tagFilter, setTagFilter] = useState("");
  // IME 组合中只更新文本，组合结束才过滤（appliedTagFilter）
  const [appliedTagFilter, setAppliedTagFilter] = useState("");
  // 转全局只对当时的「当前层 + 过滤词」有效（见 scopeSearchKey）
  const [searchGlobalKey, setSearchGlobalKey] = useState<string | null>(null);
  const [pinyinReady, setPinyinReady] = useState(() => getPinyinFn() !== null);
  useEffect(() => {
    if (!appliedTagFilter.trim() || pinyinReady) return;
    let cancelled = false;
    void ensurePinyin().then(() => { if (!cancelled) setPinyinReady(true); }).catch(() => {});
    return () => { cancelled = true; };
  }, [appliedTagFilter, pinyinReady]);
  const tagFilterIme = useImeComposition<string>(setAppliedTagFilter);
  // 仅记录本次会话中通过 quick-create 实际新建的标签 id（复用同名已有标签或外部并发新增的标签绝不计入）
  const createdTagIdsRef = useRef<number[]>([]);
  const trapRef = useFocusTrap<HTMLDivElement>({ active: true });
  const listScrollRef = useRef<HTMLDivElement>(null);

  const handleClose = () => {
    if (saving || creating) return;
    if (createdTagIdsRef.current.length > 0) {
      void onRecycleNewTags?.(createdTagIdsRef.current);
      createdTagIdsRef.current = [];
    }
    onClose();
  };

  useEscapeKey(() => {
    if (tagFilter) {
      setTagFilter("");
      setAppliedTagFilter("");
      return;
    }
    handleClose();
  }, !saving && !creating);

  const toggleTag = useCallback((id: number) => {
    setSelectedIds((prev) => (prev.includes(id) ? prev.filter((value) => value !== id) : [...prev, id]));
  }, []);

  const handleSave = async () => {
    if (saving || creating) return;
    setSaving(true);
    try {
      const selectedSet = new Set(selectedIds);
      const originalIds = item.tags.map((tag) => tag.id);
      const kept = originalIds.filter((id) => selectedSet.has(id));
      const keptSet = new Set(kept);
      const added = selectedIds.filter((id) => !keptSet.has(id));
      await onSave([...kept, ...added]);
      createdTagIdsRef.current = [];
    } catch {
      // 失败提示已由 onSave 链路统一弹出
    } finally {
      setSaving(false);
    }
  };

  const handleAddNewTag = async () => {
    const name = newTagName.trim();
    if (!name || saving || creating) return;

    setCreating(true);
    try {
      const result = await onAddNewTag(name, selectedIds);
      const nextIds = Array.isArray(result) ? result : result.tagIds;
      const createdTagId = Array.isArray(result) ? undefined : result.createdTagId;
      if (createdTagId !== undefined && !createdTagIdsRef.current.includes(createdTagId)) {
        createdTagIdsRef.current.push(createdTagId);
      }
      setSelectedIds(nextIds);
      setNewTagName("");
    } catch (err) {
      showToast(`新建标签失败：${err instanceof Error ? err.message : String(err)}`, "error");
    } finally {
      setCreating(false);
    }
  };

  const tagById = useMemo(() => new Map(tags.map((t) => [t.id, t])), [tags]);
  const selectedIdSet = useMemo(() => new Set(selectedIds), [selectedIds]);
  const tagRows = useMemo(
    () => flattenTagTree(tags, tagRelations, compareEditorTags, { uniqueIds: true }),
    [tags, tagRelations],
  );

  const tagQuery = appliedTagFilter.trim().toLowerCase();
  const searchKey = scopeSearchKey(scopeIds, tagQuery);
  const searchGlobal = searchGlobalKey === searchKey;
  const setSearchGlobal = (global: boolean) => setSearchGlobalKey(global ? searchKey : null);

  const tagSearch = useMemo(
    () =>
      scopedTagSearch(
        tagRows,
        tagRelations,
        scopeIds,
        tagQuery,
        (name) => matchesNameQuery(name, tagQuery, pinyinReady),
        searchGlobal,
        true,
      ),
    [tagRows, tagRelations, scopeIds, tagQuery, pinyinReady, searchGlobal],
  );
  const visibleTagRows = tagSearch.rows;
  const scopeLabel = useMemo(
    () => scopeIds.map((id) => tagById.get(id)?.name).filter(Boolean).join("、"),
    [scopeIds, tagById],
  );
  const selectedTags = useMemo(
    () => selectedIds.map((id) => tagById.get(id)).filter((tag): tag is Tag => tag !== undefined),
    [selectedIds, tagById],
  );
  const showTagFilter = tags.length > TAG_FILTER_THRESHOLD;
  const disabled = saving || creating;

  const virtualizer = useVirtualizer({
    count: visibleTagRows.length,
    getScrollElement: () => listScrollRef.current,
    estimateSize: () => TAG_ROW_HEIGHT,
    overscan: 10,
  });
  const virtualItems = visibleTagRows.length > VIRTUAL_TAG_THRESHOLD ? virtualizer.getVirtualItems() : [];
  const useVirtual = visibleTagRows.length > VIRTUAL_TAG_THRESHOLD && virtualItems.length > 0;

  return createPortal(
    <div
      data-workspace-overlay=""
      className="fixed inset-0 flex items-center justify-center p-4"
      style={{ backgroundColor: "var(--overlay-bg)", zIndex: "var(--z-editor-panel)" }}
      onClick={handleClose}
    >
      <div
        ref={trapRef}
        className="modal-surface dialog-panel w-[480px] max-w-[calc(100vw-2rem)]"
        role="dialog"
        aria-modal="true"
        aria-label="管理项目标签"
        onClick={(event) => event.stopPropagation()}
      >
        <DialogHeader title={`${itemDisplayName(item)}的标签`} onClose={handleClose} disabled={disabled} />

        <div className="dialog-body">
        <section aria-label="已有标签">
          {showTagFilter && (
            <input
              type="search"
              aria-label={tagFilterPlaceholder}
              placeholder={tagFilterPlaceholder}
              disabled={disabled}
              value={tagFilter}
              onChange={(event) => { setTagFilter(event.target.value); tagFilterIme.onChange(event.target.value); }}
              onCompositionStart={tagFilterIme.onCompositionStart}
              onCompositionEnd={tagFilterIme.onCompositionEnd}
              onKeyDown={(event) => {
                if (event.key === "Enter" && tagSearch.scope === "subtree" && tagSearch.subtreeCount === 0 && tagSearch.globalCount > 0) {
                  event.preventDefault();
                  setSearchGlobal(true);
                }
              }}
              className="input-frame mb-2 w-full rounded-[var(--radius-sm)] border border-[var(--border-subtle)] bg-[var(--bg-input)] px-2 py-1.5 text-xs text-[var(--text-primary)] placeholder:text-[var(--text-placeholder)] outline-none"
            />
          )}
          {tagSearch.scope !== "all" && (
            <TagScopeNotice scope={tagSearch.scope} scopeLabel={scopeLabel} subtreeCount={tagSearch.subtreeCount}
              globalCount={tagSearch.globalCount} onGlobal={() => setSearchGlobal(true)} onSubtree={() => setSearchGlobal(false)} />
          )}
          <div className="mb-2 flex items-center justify-between text-xs text-[var(--text-muted)]">
            <span>已选 {selectedIds.length} 个标签</span>
            <span>按层级浏览</span>
          </div>
          {selectedIds.length > 0 && (
            <div className="mb-4 flex max-h-24 flex-wrap gap-1.5 overflow-y-auto" aria-label="已选标签">
              {selectedTags.map((tag) => (
                <button key={tag.id} type="button" className="tag-pill gap-1.5 px-2 py-1 text-[length:calc(12px*var(--ui-font-scale,1))]" style={{ "--tag-color": tag.color } as CSSProperties}
                  disabled={disabled} onClick={() => toggleTag(tag.id)} aria-label={`移除已选标签「${tag.name}」`}>
                  {tag.name}<X size={12} aria-hidden="true" />
                </button>
              ))}
            </div>
          )}

          {tags.length === 0 ? (
            <p className="py-6 text-center text-sm text-[var(--text-muted)]">当前还没有可用标签</p>
          ) : visibleTagRows.length === 0 ? (
            <p className="py-6 text-center text-sm text-[var(--text-muted)]">无匹配标签</p>
          ) : (
            <div ref={listScrollRef} className="max-h-64 space-y-0.5 overflow-y-auto pr-1" role="group" aria-label="按层级排列的标签">
              {useVirtual ? (
                <div className="relative w-full" style={{ height: virtualizer.getTotalSize() }}>
                  {virtualItems.map((vRow) => {
                    const row: TagTreeRow<Tag> = visibleTagRows[vRow.index];
                    return (
                      <div
                        key={row.tag.id}
                        className="absolute inset-x-0 top-0"
                        style={{ height: TAG_ROW_HEIGHT, transform: `translateY(${vRow.start}px)` }}
                      >
                        <TagOptionRow
                          tag={row.tag}
                          depth={row.depth}
                          selected={selectedIdSet.has(row.tag.id)}
                          disabled={disabled}
                          onToggle={toggleTag}
                        />
                      </div>
                    );
                  })}
                </div>
              ) : (
                visibleTagRows.map((row) => (
                  <TagOptionRow
                    key={row.tag.id}
                    tag={row.tag}
                    depth={row.depth}
                    selected={selectedIdSet.has(row.tag.id)}
                    disabled={disabled}
                    onToggle={toggleTag}
                  />
                ))
              )}
            </div>
          )}
        </section>

        <section className="mt-3" aria-label="新建标签">
          <h3 className="sr-only">新建标签</h3>
          <div className="flex gap-2">
            <input
              type="text"
              aria-label="新标签名称"
              disabled={disabled}
              value={newTagName}
              onChange={(event) => setNewTagName(event.target.value)}
              onKeyDown={(event) => {
                if (event.key !== "Enter") return;
                if (isImeKeyboardEvent(event)) return;
                event.preventDefault();
                void handleAddNewTag();
              }}
              placeholder="输入新标签名，按回车或点右侧创建"
              className="input-frame h-9 min-w-0 flex-1 rounded-[var(--radius-md)] border border-[var(--border-subtle)] bg-[var(--bg-input)] px-3 text-sm text-[var(--text-primary)] placeholder-[var(--text-placeholder)] focus:outline-none"
            />

            <button
              type="button"
              onClick={() => void handleAddNewTag()}
              disabled={!newTagName.trim() || disabled}
              className="action-button shrink-0 px-3.5 text-xs disabled:opacity-45"
            >
              {creating ? "创建中…" : "创建"}
            </button>
          </div>
        </section>
        </div>

        <div className="dialog-footer justify-end">
          <button type="button" disabled={disabled} onClick={handleClose} className="action-button">
            取消
          </button>
          <button
            type="button"
            onClick={() => void handleSave()}
            disabled={disabled}
            className="action-button action-button-primary disabled:opacity-40"
          >
            {saving ? "保存中…" : "保存"}
          </button>
        </div>
      </div>
    </div>,
    document.body,
  );
}
