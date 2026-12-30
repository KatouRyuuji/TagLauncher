import { memo, useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { useAppStore } from "../stores/appStore";
import { useEscapeKey } from "../hooks/useEscapeKey";
import { useFocusTrap } from "../hooks/useFocusTrap";
import {
  buildGraphHighlight,
  computeLayers,
  orderLayersByBarycenter,
  pickDefaultGraphNode,
  resolveTagGraphEmptyState,
  type GraphNodeRelation,
} from "../lib/tagGraph";
import { compareNames } from "../lib/itemQuery";
import { ItemVisualIcon } from "./ItemVisualIcon";
import { itemDisplayName } from "../lib/itemDisplay";
import { DialogHeader } from "./DialogHeader";
import { libraryStats } from "../lib/db";
import { useTagItems } from "../hooks/useTagItems";
import type { Tag, TagRelation } from "../types";

/** 右侧关联对象列表每页展示数量（点击"显示更多"递增） */
const RIGHT_PANEL_PAGE_SIZE = 50;

interface NodePos {
  cx: number;
  top: number;
  bottom: number;
}

interface TagGraphViewProps {
  /** 数据代：对象数据变化时重取计数与关联对象 */
  dataEpoch: number;
}

interface GraphNodeButtonProps {
  tag: Tag;
  active: boolean;
  relation: GraphNodeRelation | undefined;
  dimmed: boolean;
  count: number;
  onRegisterNode: (id: number, el: HTMLElement | null) => void;
  onSelect: (id: number) => void;
  onApplyFilter: (id: number) => void;
}

const GraphNodeButton = memo(function GraphNodeButton({
  tag,
  active,
  relation,
  dimmed,
  count,
  onRegisterNode,
  onSelect,
  onApplyFilter,
}: GraphNodeButtonProps) {
  return (
    <button
      type="button"
      data-graph-node-id={tag.id}
      data-graph-relation={relation}
      aria-pressed={active}
      ref={(el) => onRegisterNode(tag.id, el)}
      onClick={() => onSelect(tag.id)}
      onDoubleClick={() => onApplyFilter(tag.id)}
      className={`graph-node-btn relative flex max-w-full shrink-0 items-center gap-2.5 rounded-[var(--radius-md)] border px-5 py-3 text-base shadow-[var(--shadow-card)]${dimmed ? " opacity-55" : ""}`}
      style={{
        borderColor: active
          ? "color-mix(in srgb, var(--accent-primary) 42%, var(--border-default))"
          : relation === "child" || relation === "descendant"
            ? "color-mix(in srgb, var(--accent-primary) 24%, transparent)"
            : "transparent",
        backgroundColor: active ? "var(--accent-primary-bg)" : "var(--bg-card)",
        color: `color-mix(in srgb, ${tag.color} 88%, var(--text-primary))`,
        fontWeight: 500,
      }}
      title={`${tag.name}（${count} 个对象）双击直接筛选`}
    >
      <span className="h-[10px] w-[10px] shrink-0 rounded-[3px]" style={{ backgroundColor: tag.color }} />
      <span className="min-w-0 max-w-[180px] truncate">{tag.name}</span>
      <span
        className="ml-1 inline-flex h-6 min-w-6 items-center justify-center rounded-[var(--radius-full)] px-1.5 text-[length:calc(13px*var(--ui-font-scale,1))] font-semibold"
        style={{
          backgroundColor: "var(--bg-hover)",
          color: "var(--text-muted)",
        }}
      >
        {count}
      </span>
    </button>
  );
});

interface TagGraphDetailDrawerProps {
  selectedTag: Tag;
  descendantCount: number;
  selectedParents: Tag[];
  selectedChildren: Tag[];
  dataEpoch: number;
  onClearSelection: () => void;
  onSelectNode: (id: number) => void;
  onApplyFilter: (id: number) => void;
}

/**
 * 右侧详情抽屉独立持有分页状态 `visibleCount` 与 `useTagItems` 异步结果，
 * 点击「显示更多」或对象加载完成时不再触发左侧数千个图谱节点与 SVG 连线重绘。
 */
const TagGraphDetailDrawer = memo(function TagGraphDetailDrawer({
  selectedTag,
  descendantCount,
  selectedParents,
  selectedChildren,
  dataEpoch,
  onClearSelection,
  onSelectNode,
  onApplyFilter,
}: TagGraphDetailDrawerProps) {
  const [visibleCount, setVisibleCount] = useState(RIGHT_PANEL_PAGE_SIZE);
  useEffect(() => {
    setVisibleCount(RIGHT_PANEL_PAGE_SIZE);
  }, [selectedTag.id]);

  const { count: selectedCount, items: selectedItems } = useTagItems(selectedTag.id, visibleCount, dataEpoch);

  return (
    <div className="graph-details flex w-80 shrink-0 flex-col border-l border-[var(--border-subtle)] bg-[var(--bg-surface)]" aria-label="标签详情">
      <div className="border-b border-[var(--border-subtle)] px-5 py-4">
        <div className="flex items-center gap-2">
          <span className="h-[10px] w-[10px] shrink-0 rounded-[3px]" style={{ backgroundColor: selectedTag.color }} />
          <h3 className="min-w-0 flex-1 truncate text-base font-semibold text-[var(--text-primary)]">{selectedTag.name}</h3>
          <button
            type="button"
            onClick={onClearSelection}
            className="icon-button h-7 w-7"
            title="收起"
            aria-label="收起标签详情"
          >
            <svg className="h-3.5 w-3.5" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={1.8}>
              <path strokeLinecap="round" strokeLinejoin="round" d="m9 5 7 7-7 7" />
            </svg>
          </button>
        </div>
        {descendantCount > 0 && (
          <p className="mt-2 text-xs text-[var(--text-muted)]" data-testid="graph-descendant-count">
            共 {descendantCount} 个后代标签（已在图中高亮）
          </p>
        )}
        {(selectedParents.length > 0 || selectedChildren.length > 0) && (
          <div className="mt-2 space-y-1 text-xs text-[var(--text-muted)]">
            {selectedParents.length > 0 && (
              <div className="flex flex-wrap items-center gap-1">
                <span className="text-[var(--text-faint)]">父：</span>
                {selectedParents.map((p) => (
                  <button
                    key={p.id}
                    type="button"
                    onClick={() => onSelectNode(p.id)}
                    className="tag-pill px-1.5 py-0.5"
                    style={{ "--tag-color": p.color } as CSSProperties}
                  >
                    {p.name}
                  </button>
                ))}
              </div>
            )}
            {selectedChildren.length > 0 && (
              <div className="flex flex-wrap items-center gap-1">
                <span className="text-[var(--text-faint)]">子：</span>
                {selectedChildren.map((c) => (
                  <button
                    key={c.id}
                    type="button"
                    onClick={() => onSelectNode(c.id)}
                    className="tag-pill px-1.5 py-0.5"
                    style={{ "--tag-color": c.color } as CSSProperties}
                  >
                    {c.name}
                  </button>
                ))}
              </div>
            )}
          </div>
        )}
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto px-3 py-3">
        <div className="px-2 pb-2 text-label">关联对象 · {selectedCount}</div>
        {selectedCount === 0 ? (
          <p className="px-2 text-xs text-[var(--text-faint)]">还没有对象打上此标签</p>
        ) : (
          <div className="space-y-1">
            {selectedItems.map((it) => (
              <div
                key={it.id}
                className="flex min-w-0 items-center gap-2.5 rounded-[var(--radius-md)] px-2 py-1.5 hover:bg-[var(--bg-hover)]"
                title={it.path}
              >
                <div className="flex h-8 w-8 shrink-0 items-center justify-center overflow-hidden rounded-[var(--radius-md)] bg-[var(--surface-recessed)] text-[length:calc(17px*var(--ui-font-scale,1))]">
                  <ItemVisualIcon item={it} emojiClass="leading-none" imageClass="h-full w-full object-cover" />
                </div>
                <span className="min-w-0 flex-1 truncate text-sm text-[var(--text-secondary)]">{itemDisplayName(it)}</span>
              </div>
            ))}
            {selectedCount > visibleCount && (
              <button
                type="button"
                onClick={() => setVisibleCount((n) => n + RIGHT_PANEL_PAGE_SIZE)}
                className="mt-1 w-full rounded-[var(--radius-md)] px-2 py-1.5 text-center text-xs text-[var(--accent-primary)] hover:bg-[var(--bg-hover)]"
              >
                显示更多（剩 {selectedCount - visibleCount}）
              </button>
            )}
          </div>
        )}
      </div>

      <div className="border-t border-[var(--border-subtle)] px-5 py-3">
        <button
          type="button"
          onClick={() => onApplyFilter(selectedTag.id)}
          className="action-button action-button-primary w-full justify-center"
        >
          筛选此标签
        </button>
      </div>
    </div>
  );
});

/**
 * 独立标签关系图视图（探索式）。
 * 左侧把标签 DAG 按层级自上而下分层绘制（节点=标签，边=父→子，节点带对象数量徽标）；
 * 点击节点在右侧面板展示该标签关联的对象（图标+名称）与父子关系，并可一键筛选。
 */
export function TagGraphView({ dataEpoch }: TagGraphViewProps) {
  const tags = useAppStore((s) => s.tags);
  const relations = useAppStore((s) => s.tagRelations);
  const setSelectedTagIds = useAppStore((s) => s.setSelectedTagIds);
  const setTagGraphOpen = useAppStore((s) => s.setTagGraphOpen);
  const arrowMarkerId = useId();

  const [selectedNodeId, setSelectedNodeId] = useState<number | null>(() => {
    const ids = tags.map((t) => t.id);
    const allowed = new Set(ids);
    return pickDefaultGraphNode(
      ids,
      relations.filter((r) => allowed.has(r.parentId) && allowed.has(r.childId)),
    );
  });
  const userClearedSelectionRef = useRef(false);
  const trapRef = useFocusTrap<HTMLDivElement>({ active: true });

  useEscapeKey(() => setTagGraphOpen(false));

  const sortedTags = useMemo(() => [...tags].sort((a, b) => compareNames(a.name, b.name)), [tags]);
  const tagById = useMemo(() => new Map(sortedTags.map((t) => [t.id, t])), [sortedTags]);

  const [directCounts, setDirectCounts] = useState<Map<number, number>>(() => new Map());
  useEffect(() => {
    let cancelled = false;
    void libraryStats(tags.map((t) => [t.id, [t.id]]))
      .then((stats) => {
        if (!cancelled && stats && Array.isArray(stats.tagCounts)) {
          setDirectCounts(new Map(stats.tagCounts));
        }
      })
      .catch((error: unknown) => console.error("读取标签计数失败:", error));
    return () => {
      cancelled = true;
    };
  }, [tags, dataEpoch]);

  const validRelations = useMemo(() => {
    const ids = new Set(sortedTags.map((t) => t.id));
    return relations.filter((r) => ids.has(r.parentId) && ids.has(r.childId));
  }, [sortedTags, relations]);

  const emptyState = resolveTagGraphEmptyState(tags.length, validRelations.length);

  useEffect(() => {
    if (selectedNodeId !== null || userClearedSelectionRef.current) return;
    const picked = pickDefaultGraphNode(sortedTags.map((t) => t.id), validRelations);
    if (picked != null) setSelectedNodeId(picked);
  }, [selectedNodeId, validRelations, sortedTags]);

  const layers = useMemo(() => {
    const layerOf = computeLayers(sortedTags.map((t) => t.id), validRelations);
    const byLayer = new Map<number, number[]>();
    for (const tag of sortedTags) {
      const l = layerOf.get(tag.id) ?? 0;
      const arr = byLayer.get(l);
      if (arr) arr.push(tag.id);
      else byLayer.set(l, [tag.id]);
    }
    const levelKeys = Array.from(byLayer.keys()).sort((a, b) => a - b);
    const layerIds = levelKeys.map((level) => byLayer.get(level)!);
    const orderedIds = orderLayersByBarycenter(layerIds, validRelations, 3);
    return orderedIds.map((ids, index) => ({
      level: levelKeys[index],
      tags: ids.map((id) => tagById.get(id)).filter((t): t is NonNullable<typeof t> => t != null),
    }));
  }, [sortedTags, validRelations, tagById]);

  const canvasRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const nodeRefs = useRef<Map<number, HTMLElement>>(new Map());
  const registerNode = useCallback((id: number, el: HTMLElement | null) => {
    if (el) nodeRefs.current.set(id, el);
    else nodeRefs.current.delete(id);
  }, []);
  const [positions, setPositions] = useState<Map<number, NodePos>>(new Map());

  const measure = useCallback(() => {
    const content = contentRef.current;
    if (!content) return;
    const base = content.getBoundingClientRect();
    const next = new Map<number, NodePos>();
    for (const [id, el] of nodeRefs.current) {
      const r = el.getBoundingClientRect();
      next.set(id, {
        cx: r.left - base.left + r.width / 2,
        top: r.top - base.top,
        bottom: r.top - base.top + r.height,
      });
    }
    setPositions((current) => {
      if (current.size === next.size) {
        let same = true;
        for (const [id, position] of next) {
          const previous = current.get(id);
          if (!previous || previous.cx !== position.cx || previous.top !== position.top || previous.bottom !== position.bottom) {
            same = false;
            break;
          }
        }
        if (same) return current;
      }
      return next;
    });
  }, []);

  useLayoutEffect(() => {
    measure();
    const content = contentRef.current;
    const canvas = canvasRef.current;
    if (typeof ResizeObserver === "undefined") return;
    let frame: number | null = null;
    const ro = new ResizeObserver(() => {
      if (frame === null) frame = requestAnimationFrame(() => { frame = null; measure(); });
    });
    if (content) ro.observe(content);
    if (canvas) ro.observe(canvas);
    // 节点数较少时保留单节点尺寸监听；大规模图谱仅监听容器并在 directCounts 变化时重测，避免数千个 ResizeObserver 拖慢布局
    if (nodeRefs.current.size <= 120) {
      for (const node of nodeRefs.current.values()) ro.observe(node);
    }
    return () => {
      ro.disconnect();
      if (frame !== null) cancelAnimationFrame(frame);
    };
  }, [layers, directCounts, measure]);

  const highlight = useMemo(
    () => (selectedNodeId == null ? null : buildGraphHighlight(selectedNodeId, validRelations)),
    [selectedNodeId, validRelations],
  );

  const highlightedRelations = useMemo<TagRelation[]>(() => {
    if (!highlight) return [];
    return validRelations.filter((rel) => highlight.edges.has(`${rel.parentId}-${rel.childId}`));
  }, [highlight, validRelations]);

  const clearSelection = useCallback(() => {
    userClearedSelectionRef.current = true;
    setSelectedNodeId(null);
  }, []);

  const selectNode = useCallback((tagId: number) => {
    setSelectedNodeId((current) => {
      if (current === tagId) {
        userClearedSelectionRef.current = true;
        return null;
      }
      userClearedSelectionRef.current = false;
      return tagId;
    });
  }, []);

  const handleCanvasBackgroundClick = useCallback((event: { target: EventTarget | null }) => {
    const target = event.target;
    if (!(target instanceof Element)) return;
    if (target.closest("[data-graph-node-id]")) return;
    if (selectedNodeId == null) return;
    clearSelection();
  }, [clearSelection, selectedNodeId]);

  const applyFilter = useCallback((tagId: number) => {
    setSelectedTagIds([tagId]);
    setTagGraphOpen(false);
  }, [setSelectedTagIds, setTagGraphOpen]);

  const selectedTag = selectedNodeId == null ? null : tagById.get(selectedNodeId) ?? null;
  const { selectedParents, selectedChildren } = useMemo(() => {
    if (selectedNodeId == null) return { selectedParents: [] as Tag[], selectedChildren: [] as Tag[] };
    const parents: Tag[] = [];
    const children: Tag[] = [];
    for (let i = 0; i < validRelations.length; i++) {
      const r = validRelations[i];
      if (r.childId === selectedNodeId) {
        const p = tagById.get(r.parentId);
        if (p) parents.push(p);
      }
      if (r.parentId === selectedNodeId) {
        const c = tagById.get(r.childId);
        if (c) children.push(c);
      }
    }
    return { selectedParents: parents, selectedChildren: children };
  }, [selectedNodeId, validRelations, tagById]);

  return (
    <div
      ref={trapRef}
      data-workspace-overlay=""
      className="fixed inset-x-0 bottom-0 top-[var(--titlebar-height)] flex flex-col"
      style={{ backgroundColor: "var(--overlay-bg)", zIndex: "var(--z-editor-panel)" }}
      role="dialog"
      aria-modal="true"
      aria-label="标签关系图"
    >
      <div className="m-4 flex min-h-0 flex-1 flex-col overflow-hidden modal-surface">
        <DialogHeader title="层级图谱" description="点击标签查看关系和关联对象，双击标签直接筛选。" onClose={() => setTagGraphOpen(false)} />

        <div className="relative flex min-h-0 flex-1">
          {/* 左：层级图谱 */}
          <div
            ref={canvasRef}
            data-region="tag-graph-canvas"
            className="flex min-h-0 min-w-0 flex-1 flex-col overflow-x-hidden overflow-y-auto bg-[var(--bg-base)] px-5 py-6 sm:px-8 sm:py-8"
            onClick={handleCanvasBackgroundClick}
          >
            {emptyState === "no-tags" ? (
              <div className="flex h-full items-center justify-center">
                <div className="surface-card-soft flex max-w-[420px] flex-col items-center px-8 py-12 text-center">
                  <div className="flex h-14 w-14 items-center justify-center rounded-[var(--radius-full)] bg-[var(--accent-primary-bg)] text-[var(--accent-primary)]">
                    <svg className="h-7 w-7" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={1.6}>
                      <path strokeLinecap="round" strokeLinejoin="round" d="M12 4.5a2 2 0 1 1 0 4 2 2 0 0 1 0-4Zm-6 11a2 2 0 1 1 0 4 2 2 0 0 1 0-4Zm12 0a2 2 0 1 1 0 4 2 2 0 0 1 0-4ZM12 8.5v3m0 0-4.5 3.6M12 11.5l4.5 3.6" />
                    </svg>
                  </div>
                  <h3 className="mt-4 text-base font-semibold text-[var(--text-primary)]">还没有标签</h3>
                  <p className="mt-2 text-sm leading-relaxed text-[var(--text-muted)]">
                    图谱以标签为节点、父子关系为连线。先在侧栏创建标签，再回来建立层级。
                  </p>
                  <button
                    type="button"
                    onClick={() => setTagGraphOpen(false)}
                    className="action-button action-button-primary mt-5"
                  >
                    返回工作台创建标签
                  </button>
                </div>
              </div>
            ) : (
              <div ref={contentRef} className="relative my-auto w-full min-w-0 pr-10 pb-6">
                {selectedNodeId == null && emptyState !== "no-relations" && (
                  <p className="mb-4 text-sm text-[var(--text-faint)]">点选一个标签查看它的父子连线。</p>
                )}
                {emptyState === "no-relations" && (
                  <div className="mb-6 flex items-start gap-2.5 rounded-[var(--radius-md)] border border-[color-mix(in_srgb,var(--accent-primary)_28%,transparent)] bg-[var(--accent-primary-bg)] px-4 py-3 text-sm text-[var(--text-secondary)]">
                    <svg className="mt-0.5 h-4 w-4 shrink-0 text-[var(--accent-primary)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={1.8}>
                      <path strokeLinecap="round" strokeLinejoin="round" d="M12 8v4m0 4h.01M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18Z" />
                    </svg>
                    <span>
                      尚未建立任何父子关系，所有标签都在同一层。到侧栏「标签关系」为标签设置父级后，这里会呈现层级连线。
                    </span>
                  </div>
                )}
                <svg className="pointer-events-none absolute inset-0 h-full w-full" style={{ overflow: "visible" }}>
                  <defs>
                    <marker id={arrowMarkerId} markerWidth="8" markerHeight="8" refX="6" refY="3" orient="auto">
                      <path d="M0,0 L6,3 L0,6 Z" fill="var(--border-strong)" />
                    </marker>
                    <marker id={`${arrowMarkerId}-active`} markerWidth="8" markerHeight="8" refX="6" refY="3" orient="auto">
                      <path d="M0,0 L6,3 L0,6 Z" fill="var(--accent-primary)" />
                    </marker>
                  </defs>
                  {highlightedRelations.map((rel) => {
                    const p = positions.get(rel.parentId);
                    const c = positions.get(rel.childId);
                    if (!p || !c) return null;
                    const x1 = p.cx;
                    const y1 = p.bottom;
                    const x2 = c.cx;
                    const y2 = c.top;
                    const channelY = y2 - 14;
                    const direct = rel.parentId === selectedNodeId || rel.childId === selectedNodeId;
                    return (
                      <path
                        key={`${rel.parentId}-${rel.childId}`}
                        data-graph-edge={`${rel.parentId}-${rel.childId}`}
                        d={`M ${x1} ${y1} C ${x1} ${channelY} ${x2} ${channelY} ${x2} ${y2}`}
                        fill="none"
                        stroke="var(--accent-primary)"
                        strokeWidth={direct ? 2 : 1.25}
                        strokeOpacity={direct ? 1 : 0.7}
                        style={{ transition: "stroke 150ms ease-out, stroke-width 150ms ease-out" }}
                        markerEnd={`url(#${arrowMarkerId}-active)`}
                      />
                    );
                  })}
                </svg>

                <div className="relative flex w-full min-w-0 flex-col gap-6">
                  {layers.map(({ level, tags: layerTags }) => (
                    <div
                      key={level}
                      className="flex w-full items-stretch gap-4 rounded-[var(--radius-md)] bg-[color-mix(in_srgb,var(--bg-surface)_60%,transparent)] px-2 py-3"
                    >
                      <div className="data-readout flex w-16 shrink-0 items-center justify-end whitespace-nowrap border-r border-[var(--line-hairline)] pr-3 text-right text-[length:calc(12px*var(--ui-font-scale,1))] font-medium text-[var(--text-secondary)]">
                        第 {level + 1} 层
                      </div>
                      <div className="flex min-w-0 flex-1 flex-wrap gap-6">
                        {layerTags.map((tag) => {
                          const relation = highlight?.nodes.get(tag.id);
                          return (
                            <GraphNodeButton
                              key={tag.id}
                              tag={tag}
                              active={selectedNodeId === tag.id}
                              relation={relation}
                              dimmed={highlight != null && relation == null}
                              count={directCounts.get(tag.id) ?? 0}
                              onRegisterNode={registerNode}
                              onSelect={selectNode}
                              onApplyFilter={applyFilter}
                            />
                          );
                        })}
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            )}
          </div>

          {/* 右：选中标签的对象面板（状态隔离，分页加载不重绘左侧画布） */}
          {selectedTag && (
            <TagGraphDetailDrawer
              selectedTag={selectedTag}
              descendantCount={highlight?.descendantCount ?? 0}
              selectedParents={selectedParents}
              selectedChildren={selectedChildren}
              dataEpoch={dataEpoch}
              onClearSelection={clearSelection}
              onSelectNode={selectNode}
              onApplyFilter={applyFilter}
            />
          )}
        </div>
      </div>
    </div>
  );
}
