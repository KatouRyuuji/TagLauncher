// ============================================================================
// src/hooks/useWorkspaceHotkeys.spec.tsx — 工作台热键测试
// ============================================================================
// F3 / Ctrl+F 聚焦搜索（输入中也可用）；修饰键组合（Ctrl+Shift+F3 等）不触发。
// 备注弹窗叠在快速预览之上时，预览的方向键 / Enter 让路给输入框。
// F2 对单个选中项打开重命名，失效对象只提示；多选时打开批量重命名。
// Backspace 交给 onNavigateUp 返回上一级目录，输入框内不触发。
// ============================================================================

import { describe, it, expect, beforeEach, vi } from "vitest";
import { renderHook, waitFor } from "@testing-library/react";
import { fireEvent } from "@testing-library/react";
import { useWorkspaceHotkeys } from "./useWorkspaceHotkeys";
import { WORKSPACE_SEARCH_ID } from "../lib/workspaceChrome";
import { useAppStore } from "../stores/appStore";
import type { ItemWithTags } from "../types";
import { showToast } from "../lib/toast";
import { staticView } from "../lib/itemView";

vi.mock("../lib/toast", () => ({ showToast: vi.fn() }));

function setup(options: { items?: ItemWithTags[]; selectedItemIds?: number[]; onLaunch?: (id: number) => void; onRemoveSelected?: () => void; onNavigateUp?: () => boolean } = {}) {
  const input = document.createElement("input");
  input.id = WORKSPACE_SEARCH_ID;
  document.body.appendChild(input);

  renderHook(() =>
    useWorkspaceHotkeys({
      blocked: false,
      view: staticView(options.items ?? []),
      selectedItems: (options.items ?? []).filter((item) => (options.selectedItemIds ?? []).includes(item.id)),
      previewItem: (options.items ?? []).find((item) => item.id === useAppStore.getState().previewItemId),
      typeahead: async () => null,
      selectedItemIds: options.selectedItemIds ?? [],
      setSelectedItemIds: () => {},
      onLaunch: options.onLaunch ?? (() => {}),
      onRemoveSelected: options.onRemoveSelected ?? (() => {}),
      onToggleSelectedFavorite: () => {},
      onToggleItemFavorite: () => {},
      onOpenSettings: () => {},
      onNavigateUp: options.onNavigateUp,
    }),
  );
  return input;
}

describe("useWorkspaceHotkeys · 搜索聚焦", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
  });

  it("F3 聚焦全局搜索框", () => {
    const input = setup();
    fireEvent.keyDown(window, { key: "F3" });
    expect(document.activeElement).toBe(input);
  });

  it("输入框内按 F3 也聚焦搜索（不打断输入流之外的可用性）", () => {
    const input = setup();
    input.focus();
    fireEvent.keyDown(input, { key: "F3" });
    expect(document.activeElement).toBe(input);
  });

  it("Ctrl+F 聚焦搜索框", () => {
    const input = setup();
    fireEvent.keyDown(window, { key: "f", ctrlKey: true });
    expect(document.activeElement).toBe(input);
  });

  it("带 Shift/Alt 的 F3 不触发", () => {
    const input = setup();
    fireEvent.keyDown(window, { key: "F3", shiftKey: true });
    expect(document.activeElement).not.toBe(input);
    fireEvent.keyDown(window, { key: "F3", altKey: true });
    expect(document.activeElement).not.toBe(input);
  });
});

function previewItem(id: number): ItemWithTags {
  return { id, name: `对象${id}`, path: `D:\\对象${id}.exe`, type: "exe", created_at: "2026-10-08 00:00:00", is_favorite: false, tags: [] };
}

describe("useWorkspaceHotkeys · 快速预览上的备注弹窗", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
    useAppStore.setState({ previewItemId: 1, noteEditorItemId: 1 });
  });

  it("备注弹窗打开时，方向键与 Enter 不切换预览、不启动对象", () => {
    const onLaunch = vi.fn();
    setup({ items: [previewItem(1), previewItem(2)], onLaunch });
    const textarea = document.createElement("textarea");
    document.body.appendChild(textarea);
    textarea.focus();
    fireEvent.keyDown(textarea, { key: "ArrowRight" });
    fireEvent.keyDown(textarea, { key: "ArrowDown" });
    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(useAppStore.getState().previewItemId).toBe(1);
    expect(onLaunch).not.toHaveBeenCalled();
  });

  it("备注弹窗关闭后，预览的 Enter 恢复启动对象", () => {
    const onLaunch = vi.fn();
    setup({ items: [previewItem(1), previewItem(2)], onLaunch });
    useAppStore.setState({ noteEditorItemId: null });
    fireEvent.keyDown(window, { key: "Enter" });
    expect(onLaunch).toHaveBeenCalledWith(1);
  });
});

describe("useWorkspaceHotkeys · F2 重命名", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
    vi.mocked(showToast).mockClear();
    useAppStore.setState({ previewItemId: null, noteEditorItemId: null, renameItemId: null, batchRenameOpen: false });
  });

  it("单个选中项按 F2 打开重命名", () => {
    setup({ items: [previewItem(1), previewItem(2)], selectedItemIds: [2] });
    fireEvent.keyDown(window, { key: "F2" });
    expect(useAppStore.getState().renameItemId).toBe(2);
  });

  it("多选按 F2 打开批量重命名", () => {
    setup({ items: [previewItem(1), previewItem(2)], selectedItemIds: [1, 2] });
    fireEvent.keyDown(window, { key: "F2" });
    expect(useAppStore.getState().batchRenameOpen).toBe(true);
    expect(useAppStore.getState().renameItemId).toBeNull();
  });

  it("输入中按 F2 不触发", () => {
    const input = setup({ items: [previewItem(1), previewItem(2)], selectedItemIds: [1, 2] });
    input.focus();
    fireEvent.keyDown(input, { key: "F2" });
    expect(useAppStore.getState().batchRenameOpen).toBe(false);
    expect(useAppStore.getState().renameItemId).toBeNull();
  });

  it("失效对象按 F2 只提示不打开", () => {
    setup({ items: [{ ...previewItem(1), is_missing: true }], selectedItemIds: [1] });
    fireEvent.keyDown(window, { key: "F2" });
    expect(useAppStore.getState().renameItemId).toBeNull();
    expect(showToast).toHaveBeenCalledWith("失效对象不能重命名", "warning");
  });

  it("未缓存的失效对象按 F2 异步加载后拦截，不打开重命名弹窗", async () => {
    const view = {
      ids: [9],
      length: 1,
      indexOf: (id: number) => (id === 9 ? 0 : -1),
      get: () => undefined,
    } as unknown as ReturnType<typeof staticView>;
    const loadItems = vi.fn(async () => [{ ...previewItem(9), is_missing: true }]);
    renderHook(() =>
      useWorkspaceHotkeys({
        blocked: false,
        view,
        selectedItems: [],
        previewItem: undefined,
        typeahead: async () => null,
        loadItems,
        selectedItemIds: [9],
        setSelectedItemIds: () => {},
        onLaunch: () => {},
        onRemoveSelected: () => {},
        onToggleSelectedFavorite: () => {},
        onToggleItemFavorite: () => {},
        onOpenSettings: () => {},
      }),
    );
    fireEvent.keyDown(window, { key: "F2" });
    await waitFor(() => expect(showToast).toHaveBeenCalledWith("失效对象不能重命名", "warning"));
    expect(useAppStore.getState().renameItemId).toBeNull();
  });

  it("快速预览中的失效对象按 Enter 不启动并给出提示", () => {
    useAppStore.setState({ previewItemId: 1 });
    const onLaunch = vi.fn();
    setup({ items: [{ ...previewItem(1), is_missing: true }], onLaunch });
    fireEvent.keyDown(window, { key: "Enter" });
    expect(onLaunch).not.toHaveBeenCalled();
    expect(useAppStore.getState().previewItemId).toBe(1);
    expect(showToast).toHaveBeenCalledWith("对象已失效，请先重新绑定或找回", "warning");
  });
});

describe("useWorkspaceHotkeys · Ctrl+T 打标", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
    useAppStore.setState({
      previewItemId: null,
      noteEditorItemId: null,
      tagEditorItemId: null,
      batchAddTagOpen: false,
      commandPaletteOpen: false,
      shortcutsHelpOpen: false,
    });
  });

  it("单选打开条目标签编辑", () => {
    setup({ items: [previewItem(1), previewItem(2)], selectedItemIds: [2] });
    fireEvent.keyDown(window, { key: "t", ctrlKey: true });
    expect(useAppStore.getState().tagEditorItemId).toBe(2);
    expect(useAppStore.getState().batchAddTagOpen).toBe(false);
  });

  it("多选打开批量加入标签", () => {
    setup({ items: [previewItem(1), previewItem(2)], selectedItemIds: [1, 2] });
    fireEvent.keyDown(window, { key: "t", ctrlKey: true });
    expect(useAppStore.getState().batchAddTagOpen).toBe(true);
    expect(useAppStore.getState().tagEditorItemId).toBeNull();
  });

  it("输入中按 Ctrl+T 不触发", () => {
    const input = setup({ items: [previewItem(1)], selectedItemIds: [1] });
    input.focus();
    fireEvent.keyDown(input, { key: "t", ctrlKey: true });
    expect(useAppStore.getState().tagEditorItemId).toBeNull();
    expect(useAppStore.getState().batchAddTagOpen).toBe(false);
  });

  it("IME 组合中不触发", () => {
    setup({ items: [previewItem(1)], selectedItemIds: [1] });
    fireEvent.keyDown(window, { key: "t", ctrlKey: true, isComposing: true });
    expect(useAppStore.getState().tagEditorItemId).toBeNull();
  });
});

describe("useWorkspaceHotkeys · Backspace 返回上一级", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
  });

  it("工作台内按 Backspace 调用 onNavigateUp，处理时阻止默认行为", () => {
    const onNavigateUp = vi.fn(() => true);
    setup({ onNavigateUp });
    const event = new KeyboardEvent("keydown", { key: "Backspace", cancelable: true });
    window.dispatchEvent(event);
    expect(onNavigateUp).toHaveBeenCalledTimes(1);
    expect(event.defaultPrevented).toBe(true);
  });

  it("搜索框内的 Backspace 只删字，不返回上一级", () => {
    const onNavigateUp = vi.fn(() => true);
    const input = setup({ onNavigateUp });
    input.focus();
    fireEvent.keyDown(input, { key: "Backspace" });
    expect(onNavigateUp).not.toHaveBeenCalled();
  });

  it("Delete 与 macOS Command+Backspace 触发移除选中项且不触发返回上一级", () => {
    const onRemoveSelected = vi.fn();
    const onNavigateUp = vi.fn(() => true);
    setup({
      items: [previewItem(1)],
      selectedItemIds: [1],
      onRemoveSelected,
      onNavigateUp,
    });
    fireEvent.keyDown(window, { key: "Delete" });
    expect(onRemoveSelected).toHaveBeenCalledTimes(1);

    fireEvent.keyDown(window, { key: "Backspace", metaKey: true });
    expect(onRemoveSelected).toHaveBeenCalledTimes(2);
    expect(onNavigateUp).not.toHaveBeenCalled();

    // Ctrl+Backspace 不误触删除也不返回上一级
    fireEvent.keyDown(window, { key: "Backspace", ctrlKey: true });
    expect(onRemoveSelected).toHaveBeenCalledTimes(2);
    expect(onNavigateUp).not.toHaveBeenCalled();
  });
});

describe("useWorkspaceHotkeys · 重启遮罩、叠加弹窗与媒体控件守卫", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
    useAppStore.setState({
      restartOverlay: null,
      commandPaletteOpen: false,
      shortcutsHelpOpen: false,
      previewItemId: null,
      noteEditorItemId: null,
      aliasEditorItemId: null,
    });
  });

  it("重启遮罩激活时 Ctrl+K 不唤起命令面板", () => {
    useAppStore.setState({ restartOverlay: { kind: "import", phase: "restarting", detail: "准备重启" } });
    setup({ items: [previewItem(1)] });
    fireEvent.keyDown(window, { key: "k", ctrlKey: true });
    expect(useAppStore.getState().commandPaletteOpen).toBe(false);
  });

  it("快速预览上叠加其它模态弹窗时，预览热键整体让路", () => {
    useAppStore.setState({ previewItemId: 1 });
    const onLaunch = vi.fn();
    setup({ items: [previewItem(1), previewItem(2)], onLaunch });
    const previewEl = document.createElement("div");
    previewEl.setAttribute("data-workspace-overlay", "");
    previewEl.setAttribute("data-quick-preview", "");
    const stackedModal = document.createElement("div");
    stackedModal.setAttribute("data-workspace-overlay", "");
    document.body.append(previewEl, stackedModal);

    fireEvent.keyDown(window, { key: "ArrowRight" });
    fireEvent.keyDown(window, { key: "Enter" });
    fireEvent.keyDown(window, { key: " " });
    expect(useAppStore.getState().previewItemId).toBe(1);
    expect(onLaunch).not.toHaveBeenCalled();
  });

  it("焦点位于音视频播放器或进度滑块时，Space/方向键/Home/End 让给原生控件", () => {
    useAppStore.setState({ previewItemId: 1 });
    setup({ items: [previewItem(1), previewItem(2)] });
    const video = document.createElement("video");
    const slider = document.createElement("input");
    slider.type = "range";
    document.body.append(video, slider);

    for (const el of [video, slider]) {
      for (const key of [" ", "ArrowRight", "ArrowLeft", "Home", "End"]) {
        const ev = new KeyboardEvent("keydown", { key, cancelable: true, bubbles: true });
        el.dispatchEvent(ev);
        expect(ev.defaultPrevented).toBe(false);
        expect(useAppStore.getState().previewItemId).toBe(1);
      }
    }
  });
});

describe("useWorkspaceHotkeys · 备注快捷键", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
    useAppStore.setState({
      restartOverlay: null,
      commandPaletteOpen: false,
      shortcutsHelpOpen: false,
      previewItemId: null,
      noteEditorItemId: null,
      aliasEditorItemId: null,
      showNotes: false,
    });
  });

  it("Ctrl+N 打开选中项备注；Ctrl+Shift+N 切换显示备注", () => {
    setup({ items: [previewItem(1), previewItem(2)], selectedItemIds: [2] });
    fireEvent.keyDown(window, { key: "n", ctrlKey: true });
    expect(useAppStore.getState().noteEditorItemId).toBe(2);

    useAppStore.setState({ noteEditorItemId: null });
    fireEvent.keyDown(window, { key: "N", ctrlKey: true, shiftKey: true });
    expect(useAppStore.getState().showNotes).toBe(true);
    fireEvent.keyDown(window, { key: "N", ctrlKey: true, shiftKey: true });
    expect(useAppStore.getState().showNotes).toBe(false);
  });

  it("快速预览打开时 Ctrl+N 打开当前预览对象备注", () => {
    useAppStore.setState({ previewItemId: 1 });
    setup({ items: [previewItem(1), previewItem(2)] });
    fireEvent.keyDown(window, { key: "n", ctrlKey: true });
    expect(useAppStore.getState().noteEditorItemId).toBe(1);
  });
});
