import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { SelectionCanvas } from "./SelectionCanvas";

const originalPlatform = Object.getOwnPropertyDescriptor(window.navigator, "platform");

function setMockPlatform(value: string) {
  Object.defineProperty(window.navigator, "platform", {
    value,
    configurable: true,
  });
}

afterEach(() => {
  if (originalPlatform) {
    Object.defineProperty(window.navigator, "platform", originalPlatform);
  } else {
    setMockPlatform("");
  }
});

describe("SelectionCanvas 跨平台多选与 macOS Control+Click 右键保护", () => {
  it("Windows/默认平台下 Ctrl+Click 执行加选/反选", () => {
    setMockPlatform("Win32");
    const onSelectItems = vi.fn();
    render(
      <SelectionCanvas itemIds={[1, 2, 3]} selectedItemIds={[1, 2]} onSelectItems={onSelectItems}>
        <div data-selectable-item-id="1">Item 1</div>
        <div data-selectable-item-id="2">Item 2</div>
        <div data-selectable-item-id="3">Item 3</div>
      </SelectionCanvas>,
    );

    fireEvent.click(screen.getByText("Item 2"), { button: 0, ctrlKey: true });
    expect(onSelectItems).toHaveBeenCalledWith([1]);
  });

  it("macOS 下 Control+Click（右键手势）保持已有选集不被反选或清空，Command+Click 执行加选", () => {
    setMockPlatform("MacIntel");
    const onSelectItems = vi.fn();
    render(
      <SelectionCanvas
        itemIds={[1, 2, 3]}
        selectedItemIds={[1, 2]}
        onSelectItems={onSelectItems}
        dataRegion="test-canvas"
      >
        <div data-selectable-item-id="1">Item 1</div>
        <div data-selectable-item-id="2">Item 2</div>
        <div data-selectable-item-id="3">Item 3</div>
      </SelectionCanvas>,
    );

    const item2 = screen.getByText("Item 2");
    fireEvent.pointerDown(item2, { button: 0, ctrlKey: true, pointerId: 1 });
    fireEvent.contextMenu(item2, { button: 2, ctrlKey: true });
    fireEvent.click(item2, { button: 0, ctrlKey: true });
    expect(onSelectItems).not.toHaveBeenCalled();

    // 空白区域 Control+Click 打开背景菜单时同样不得误清空当前多选集
    const canvas = document.querySelector("[data-region='test-canvas']") as HTMLElement;
    fireEvent.pointerDown(canvas, { button: 0, ctrlKey: true, pointerId: 2 });
    fireEvent.contextMenu(canvas, { button: 2, ctrlKey: true });
    expect(onSelectItems).not.toHaveBeenCalled();

    // Command+Click（metaKey）在 macOS 下正常执行加选
    fireEvent.click(screen.getByText("Item 3"), { button: 0, metaKey: true });
    expect(onSelectItems).toHaveBeenCalledWith([1, 2, 3]);
  });

  it("框选回缩时即时取消移出选框的对象，列表变化裁剪时保留原有选中顺序", () => {
    setMockPlatform("Win32");
    const onSelectItems = vi.fn();
    const rects = new Map([
      [1, { left: 10, top: 10, right: 90, bottom: 90 }],
      [2, { left: 10, top: 110, right: 90, bottom: 190 }],
    ]);
    const { rerender } = render(
      <SelectionCanvas
        itemIds={[1, 2]}
        selectedItemIds={[]}
        onSelectItems={onSelectItems}
        getItemRects={() => rects}
        dataRegion="marquee-canvas"
      >
        <div data-selectable-item-id="1">Item 1</div>
        <div data-selectable-item-id="2">Item 2</div>
      </SelectionCanvas>,
    );

    const canvas = document.querySelector("[data-region='marquee-canvas']") as HTMLElement;
    canvas.setPointerCapture = vi.fn();
    canvas.releasePointerCapture = vi.fn();
    canvas.getBoundingClientRect = () => ({
      left: 0, top: 0, right: 400, bottom: 400, width: 400, height: 400, x: 0, y: 0, toJSON: () => ({}),
    });

    // 拖大选框覆盖 1 和 2，再回缩仅覆盖 1，松开后最终只选中 [1]
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 1, clientX: 5, clientY: 5 });
    fireEvent.pointerMove(canvas, { pointerId: 1, clientX: 95, clientY: 180 });
    fireEvent.pointerMove(canvas, { pointerId: 1, clientX: 95, clientY: 80 });
    fireEvent.pointerUp(canvas, { pointerId: 1, clientX: 95, clientY: 80 });
    expect(onSelectItems).toHaveBeenLastCalledWith([1]);

    // 视图重排但保留 3 与 1 时，原选中顺序 [3, 1]（末项活动焦点=1）不得被改写成 [1, 3]
    onSelectItems.mockClear();
    rerender(
      <SelectionCanvas
        itemIds={[1, 2, 3]}
        selectedItemIds={[3, 1, 99]}
        onSelectItems={onSelectItems}
        dataRegion="marquee-canvas"
      >
        <div data-selectable-item-id="1">Item 1</div>
        <div data-selectable-item-id="2">Item 2</div>
        <div data-selectable-item-id="3">Item 3</div>
      </SelectionCanvas>,
    );
    expect(onSelectItems).toHaveBeenCalledWith([3, 1]);
  });
});
