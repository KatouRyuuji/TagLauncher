import { StickyNote } from "lucide-react";
import { SearchHighlightText } from "./SearchHighlightText";

/** 名称旁或图标角上的备注标记：有备注时醒目展示，悬停看全文，点击打开查看/编辑。 */
export function ItemNoteIcon({
  note,
  onClick,
  compact = false,
}: {
  note?: string | null;
  onClick?: () => void;
  /** 大图标模式封面角标形态 */
  compact?: boolean;
}) {
  if (!note) return null;
  return (
    <span
      role="img"
      aria-label="有备注"
      data-note-action=""
      title={onClick ? `${note}\n（点击查看或编辑备注）` : note}
      onClick={
        onClick
          ? (event) => {
              event.stopPropagation();
              onClick();
            }
          : undefined
      }
      onDoubleClick={onClick ? (event) => event.stopPropagation() : undefined}
      className={`inline-flex shrink-0 items-center justify-center rounded-[var(--radius-sm)] text-[var(--accent-primary)] transition-colors ${
        compact
          ? "h-5 w-5 bg-[color-mix(in_srgb,var(--bg-card)_92%,transparent)] shadow-[var(--shadow-sm)] backdrop-blur-[2px] hover:bg-[var(--bg-card)]"
          : "h-[18px] w-[18px] bg-[var(--accent-primary-bg)] hover:bg-[color-mix(in_srgb,var(--accent-primary)_22%,transparent)]"
      } ${onClick ? "cursor-pointer" : ""}`}
    >
      <StickyNote size={compact ? 11 : 12} strokeWidth={2} aria-hidden="true" />
    </span>
  );
}

/** 「显示备注」开启时在卡片 / 列表 / 大图标中内联展示的只读备注摘要条（不拦截卡片单击选中、双击启动或拖拽）。 */
export function ItemNoteSnippet({
  note,
  query = "",
  lines = 2,
  className = "",
}: {
  note?: string | null;
  query?: string;
  lines?: 1 | 2;
  className?: string;
}) {
  if (!note) return null;
  const singleLine = note.replace(/\s+/g, " ").trim();
  if (!singleLine) return null;
  return (
    <div
      data-item-note-snippet=""
      title={note}
      className={`flex w-full max-w-full items-start gap-1.5 rounded-[var(--radius-sm)] bg-[var(--surface-recessed)] px-2 py-1 text-left text-[length:calc(12px*var(--ui-font-scale,1))] leading-4 text-[var(--text-secondary)] ${className}`}
    >
      <StickyNote
        size={12}
        strokeWidth={1.9}
        aria-hidden="true"
        className="mt-0.5 shrink-0 text-[var(--accent-primary)]"
      />
      <span className={`min-w-0 flex-1 break-words ${lines === 1 ? "truncate" : "line-clamp-2"}`}>
        <SearchHighlightText text={singleLine} query={query} />
      </span>
    </div>
  );
}
