import { useEffect, useRef, type RefObject } from "react";

/**
 * 在捕获阶段监听滚动，用估算可视区间立即 ensureRange。
 * 赋值 scrollTop 时浏览器同步派发 scroll，可比虚拟器算完精确 range 更早发出可视页请求。
 */
export function useEarlyEnsureRange(
  scrollRef: RefObject<HTMLElement | null>,
  getItemRange: () => { start: number; end: number } | null,
  ensureRange: (start: number, end: number) => void,
  ready = true,
): void {
  const getRef = useRef(getItemRange);
  const ensureRef = useRef(ensureRange);
  getRef.current = getItemRange;
  ensureRef.current = ensureRange;
  useEffect(() => {
    if (!ready) return;
    const el = scrollRef.current;
    if (!el) return;
    const onScroll = () => {
      const range = getRef.current();
      if (!range || range.end <= range.start) return;
      ensureRef.current(range.start, range.end);
    };
    el.addEventListener("scroll", onScroll, { passive: true, capture: true });
    return () => el.removeEventListener("scroll", onScroll, { capture: true });
  }, [scrollRef, ready]);
}
