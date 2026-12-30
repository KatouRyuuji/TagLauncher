// ============================================================================
// src/components/StatusBar.spec.tsx — 状态栏搜索"待生效"指示测试
// ============================================================================
// 搜索输入在 150ms 防抖窗口内时（searchInputValue !== searchQuery），
// 状态栏应显示"搜索中…"指示，提示当前计数对应的还是上一次搜索词。
// ============================================================================

import { describe, it, expect, beforeEach, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { StatusBar } from "./StatusBar";
import { FOLDER_WATCH_CHANGED_EVENT } from "../hooks/useItems";
import * as db from "../lib/db";
import { useAppStore } from "../stores/appStore";
import type { ItemWithTags } from "../types";

const missingItems: ItemWithTags[] = [
  {
    id: 1,
    name: "失效影片",
    path: "E:\\Videos\\gone.mp4",
    type: "video",
    created_at: "2026-01-01T00:00:00Z",
    is_favorite: false,
    is_missing: true,
    tags: [],
  },
  {
    id: 2,
    name: "失效程序",
    path: "E:\\Apps\\gone.exe",
    type: "exe",
    created_at: "2026-01-01T00:00:00Z",
    is_favorite: false,
    is_missing: true,
    tags: [],
  },
];

const noCandidates = { candidates: [] as const };

/** 与真实 hook 相同：开始时取代数，结束后按该代数写入，不得让组件再盖章。 */
function hookLikeRelocate(result: { candidates: ReadonlyArray<{ id: number; missingPath: string; paths: string[] }> }) {
  return async () => {
    const gen = useAppStore.getState().beginRelocateScan();
    useAppStore.getState().applyRelocateScanResult(gen, result.candidates.map((c) => ({ ...c, paths: [...c.paths] })));
    return { candidates: result.candidates.map((c) => ({ ...c, paths: [...c.paths] })) };
  };
}

function renderStatusBar() {
  return render(
    <StatusBar
      visibleCount={3}
      libraryCount={10}
      missingCount={0}
      missingItems={[]}
      onRelocateMissing={async () => noCandidates}
      onConfirmRelocations={async () => 0}
      onRemoveMissing={async () => {}}
    />,
  );
}

describe("StatusBar 搜索指示", () => {
  beforeEach(() => {
    useAppStore.setState({
      searchQuery: "",
      searchInputValue: "",
      sortMode: "smart",
      typeFilter: "all",
      showFavorites: false,
      showRecent: false,
      selectedTagIds: [],
      selectedCabinetId: null,
      relocateScanGen: 0,
      relocateCandidates: [],
    });
  });

  it("防抖窗口内（输入值与生效搜索词不一致）显示搜索中指示", () => {
    useAppStore.setState({ searchQuery: "旧词", searchInputValue: "旧词新增" });
    renderStatusBar();
    expect(screen.getByTestId("search-pending")).toBeInTheDocument();
    expect(screen.getByTestId("search-pending")).toHaveTextContent("搜索中");
  });

  it("搜索词已生效（两者一致）时不显示指示", () => {
    useAppStore.setState({ searchQuery: "游戏", searchInputValue: "游戏" });
    renderStatusBar();
    expect(screen.queryByTestId("search-pending")).not.toBeInTheDocument();
  });

  it("无搜索时不显示指示", () => {
    renderStatusBar();
    expect(screen.queryByTestId("search-pending")).not.toBeInTheDocument();
  });
});

describe("StatusBar 失效对象找回", () => {
  beforeEach(() => {
    useAppStore.setState({
      searchQuery: "",
      searchInputValue: "",
      sortMode: "smart",
      typeFilter: "all",
      showFavorites: false,
      showRecent: false,
      selectedTagIds: [],
      selectedCabinetId: null,
      missingReviewOpen: false,
      relocateScanGen: 0,
      relocateCandidates: [],
    });
  });

  it("找回 0 项时在对话框内显示失败文案", async () => {
    render(
      <StatusBar
        visibleCount={3}
          libraryCount={10}
        missingCount={missingItems.length}
        missingItems={missingItems}
        onRelocateMissing={hookLikeRelocate(noCandidates)}
        onConfirmRelocations={async () => 0}
        onRemoveMissing={async () => {}}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /失效项目/ }));
    fireEvent.click(screen.getByRole("button", { name: /尝试找回全部失效项/ }));
    await waitFor(() => {
      expect(screen.getByText(/这次没有找回任何项目/)).toBeInTheDocument();
    });
  });

  it("找回成功时在对话框内显示已找回 N 项", async () => {
    render(
      <StatusBar
        visibleCount={3}
          libraryCount={10}
        missingCount={missingItems.length}
        missingItems={missingItems}
        onRelocateMissing={hookLikeRelocate({
          candidates: [
            { id: 1, missingPath: missingItems[0].path, paths: ["D:\\found\\gone.mp4"] },
            { id: 2, missingPath: missingItems[1].path, paths: ["D:\\found\\gone.exe"] },
          ],
        })}
        onConfirmRelocations={async () => 2}
        onRemoveMissing={async () => {}}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /失效项目/ }));
    fireEvent.click(screen.getByRole("button", { name: /尝试找回全部失效项/ }));
    await waitFor(() => {
      expect(screen.getByTestId("relocate-candidates")).toBeInTheDocument();
      expect(screen.getByText(/找到 2 项候选/)).toBeInTheDocument();
      expect(screen.queryByText("已找回 2 项")).not.toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: /确认找回所选/ }));
    await waitFor(() => {
      expect(screen.getByText("已找回 2 项")).toBeInTheDocument();
    });
  });

  it("组件不得把过期扫描结果盖章为当前代数", async () => {
    const autoGen = useAppStore.getState().beginRelocateScan();
    useAppStore.getState().applyRelocateScanResult(autoGen, [
      { id: 9, missingPath: "D:\\auto\\old.mp4", paths: ["D:\\auto\\found.mp4"] },
    ]);
    render(
      <StatusBar
        visibleCount={3}
        libraryCount={10}
        missingCount={missingItems.length}
        missingItems={missingItems}
        onRelocateMissing={async () => ({
          candidates: [
            { id: 1, missingPath: missingItems[0].path, paths: ["D:\\stale\\gone.mp4"] },
          ],
        })}
        onConfirmRelocations={async () => 0}
        onRemoveMissing={async () => {}}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /失效项目/ }));
    fireEvent.click(screen.getByRole("button", { name: /尝试找回全部失效项/ }));
    await waitFor(() => {
      expect(screen.getByText(/找到 1 项候选/)).toBeInTheDocument();
    });
    expect(useAppStore.getState().relocateCandidates).toEqual([
      { id: 9, missingPath: "D:\\auto\\old.mp4", paths: ["D:\\auto\\found.mp4"] },
    ]);
  });

  it("找回失败时弹出错误 toast 并恢复按钮可用", async () => {
    const toasts: Array<{ message: string; type: string }> = [];
    const listener = (event: Event) => {
      toasts.push((event as CustomEvent<{ message: string; type: string }>).detail);
    };
    window.addEventListener("taglauncher-toast", listener);
    try {
      render(
        <StatusBar
          visibleCount={3}
              libraryCount={10}
          missingCount={missingItems.length}
          missingItems={missingItems}
          onRelocateMissing={async () => {
            throw new Error("磁盘不可读");
          }}
          onConfirmRelocations={async () => 0}
          onRemoveMissing={async () => {}}
        />,
      );
      fireEvent.click(screen.getByRole("button", { name: /失效项目/ }));
      const button = screen.getByRole("button", { name: /尝试找回全部失效项/ });
      fireEvent.click(button);
      await waitFor(() => {
        expect(toasts.some((t) => t.type === "error" && t.message.includes("磁盘不可读"))).toBe(true);
      });
      await waitFor(() => {
        expect(screen.getByRole("button", { name: /尝试找回全部失效项/ })).not.toBeDisabled();
      });
    } finally {
      window.removeEventListener("taglauncher-toast", listener);
    }
  });
});

describe("StatusBar 监视状态轮询与隐藏态降频", () => {
  it("页面隐藏时暂停 4s 轮询，恢复可见时立即刷新并恢复轮询", () => {
    vi.useFakeTimers();
    const origHidden = Object.getOwnPropertyDescriptor(document, "hidden");
    const spy = vi.spyOn(db, "getFolderWatchStatus").mockResolvedValue({
      masterEnabled: true,
      activeCount: 0,
      watchedItemIds: [],
    });
    const setHidden = (hidden: boolean) => {
      Object.defineProperty(document, "hidden", { value: hidden, configurable: true });
      document.dispatchEvent(new Event("visibilitychange"));
    };
    try {
      Object.defineProperty(document, "hidden", { value: false, configurable: true });
      const { unmount } = renderStatusBar();
      expect(spy).toHaveBeenCalledTimes(1);

      vi.advanceTimersByTime(4000);
      expect(spy).toHaveBeenCalledTimes(2);

      // 收到托盘 / 最小化隐藏：停止轮询，不再触发后台 IPC
      setHidden(true);
      vi.advanceTimersByTime(20000);
      expect(spy).toHaveBeenCalledTimes(2);

      // 恢复可见：立即刷新一次并恢复 4s 轮询
      setHidden(false);
      expect(spy).toHaveBeenCalledTimes(3);
      // 监视变更事件立即刷新计数，不必等待 4s
      window.dispatchEvent(new Event(FOLDER_WATCH_CHANGED_EVENT));
      expect(spy).toHaveBeenCalledTimes(4);
      vi.advanceTimersByTime(4000);
      expect(spy).toHaveBeenCalledTimes(5);

      // 瞬态状态提示 4 秒后自动消退
      act(() => {
        useAppStore.getState().setActivityNotice("列表已是最新");
      });
      act(() => {
        vi.advanceTimersByTime(4000);
      });
      expect(useAppStore.getState().activityNotice).toBeNull();

      unmount();
    } finally {
      spy.mockRestore();
      if (origHidden) {
        Object.defineProperty(document, "hidden", origHidden);
      } else {
        Object.defineProperty(document, "hidden", { value: false, configurable: true });
      }
      vi.useRealTimers();
    }
  });
});
