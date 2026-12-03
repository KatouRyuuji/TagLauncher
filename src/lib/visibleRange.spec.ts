import { describe, expect, it } from "vitest";
import { visibleRowRange } from "./visibleRange";

describe("visibleRowRange", () => {
  it("按行高和 overscan 给出不含端区间", () => {
    // 视口 200，行高 50，看到行 0–3，overscan 2 → [0, 6)
    expect(visibleRowRange(0, 200, 50, 2, 100)).toEqual({ start: 0, end: 6 });
    // 滚到 12500（50k 网格约一半，行高 50）：行 250，overscan 2 → [248, 256) 夹在视口 200 内
    expect(visibleRowRange(12500, 200, 50, 2, 25000)).toEqual({ start: 248, end: 256 });
  });

  it("夹紧到列表范围；非法行高得到空区间", () => {
    expect(visibleRowRange(0, 200, 50, 2, 3)).toEqual({ start: 0, end: 3 });
    expect(visibleRowRange(10000, 200, 50, 2, 10)).toEqual({ start: 10, end: 10 });
    expect(visibleRowRange(0, 200, 0, 2, 100)).toEqual({ start: 0, end: 0 });
    expect(visibleRowRange(-20, 200, 50, 2, 100)).toEqual({ start: 0, end: 6 });
  });
});
