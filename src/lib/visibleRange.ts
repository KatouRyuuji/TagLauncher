/**
 * 用当前行高估算可视行区间（含 overscan）。
 * 滚动事件可在虚拟器算完精确 range 之前按这个区间先发起取页，远距离跳转不必等测量。
 * `end` 为不含端（与 ItemStore.ensureRange / 虚拟器 indexes 的用法一致）。
 */
export function visibleRowRange(
  scrollTop: number,
  clientHeight: number,
  rowHeight: number,
  overscan: number,
  rowCount: number,
): { start: number; end: number } {
  if (!(rowHeight > 0) || rowCount <= 0 || !(clientHeight >= 0)) return { start: 0, end: 0 };
  const top = Math.max(0, scrollTop);
  const extra = Math.max(0, Math.floor(overscan));
  const start = Math.min(rowCount, Math.max(0, Math.floor(top / rowHeight) - extra));
  const end = Math.min(rowCount, Math.max(start, Math.ceil((top + clientHeight) / rowHeight) + extra));
  return { start, end };
}
