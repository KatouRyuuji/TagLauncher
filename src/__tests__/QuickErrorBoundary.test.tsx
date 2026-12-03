import { describe, expect, it, vi, beforeEach } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { QuickErrorBoundary } from "../quick/QuickErrorBoundary";

const quickHideMock = vi.fn(() => Promise.resolve());

vi.mock("../lib/db", () => ({
  quickHide: () => quickHideMock(),
}));

function CrashableChild({ crash }: { crash: boolean }) {
  if (crash) {
    throw new Error("模拟快速窗渲染故障");
  }
  return <div data-testid="quick-healthy">快速搜索正常就绪</div>;
}

function Harness() {
  const [crash, setCrash] = useState(true);
  return (
    <div>
      <button type="button" onClick={() => setCrash(false)}>
        修复故障源
      </button>
      <QuickErrorBoundary>
        <CrashableChild crash={crash} />
      </QuickErrorBoundary>
    </div>
  );
}

describe("QuickErrorBoundary", () => {
  beforeEach(() => {
    quickHideMock.mockClear();
    document.documentElement.setAttribute("data-quick-hidden", "");
  });

  it("捕获渲染崩溃、移除隐藏门控，并支持 Esc 收起与一键重试自愈", () => {
    const errSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      render(<Harness />);
      expect(screen.getByRole("alertdialog")).toBeTruthy();
      expect(screen.getByText(/模拟快速窗渲染故障/)).toBeTruthy();
      expect(document.documentElement.hasAttribute("data-quick-hidden")).toBe(false);

      fireEvent.keyDown(window, { key: "Escape" });
      expect(quickHideMock).toHaveBeenCalledTimes(1);

      fireEvent.click(screen.getByText("修复故障源"));
      fireEvent.click(screen.getByText("重试恢复"));
      expect(screen.getByTestId("quick-healthy").textContent).toBe("快速搜索正常就绪");
    } finally {
      errSpy.mockRestore();
    }
  });
});
