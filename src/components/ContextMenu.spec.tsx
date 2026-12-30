import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ContextMenu } from "./ContextMenu";
import {
  BATCH_CABINET_ADD_EVENT,
  BATCH_CABINET_REMOVE_EVENT,
  FOLDER_WATCH_CHANGED_EVENT,
  ITEM_REBIND_REQUEST_EVENT,
  ITEM_REFRESH_EVENT,
  ITEMS_REFRESH_EVENT,
} from "../hooks/useItems";
import { useAppStore } from "../stores/appStore";
import type { ItemWithTags } from "../types";
import * as db from "../lib/db";

vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
import { open as mockOpenDialog } from "@tauri-apps/plugin-dialog";
vi.mock("../lib/db", () => ({
  openInExplorer: vi.fn(async () => {}),
  openInExplorerById: vi.fn(),
  getFolderWatchStatus: vi.fn(async () => ({ masterEnabled: true, activeCount: 0, watchedItemIds: [] })),
  setFolderWatch: vi.fn(),
  copyItemsAsFiles: vi.fn(async (ids: number[]) => ({ copied: ids.length, missing: 0 })),
  openWithDialog: vi.fn(async () => {}),
}));
vi.mock("../lib/toast", () => ({ showToast: vi.fn() }));
import { showToast } from "../lib/toast";

// jsdom 不提供 ResizeObserver：菜单滚动提示只需能订阅
const resizeCallbacks: Array<() => void> = [];
vi.stubGlobal("ResizeObserver", class {
  constructor(cb: () => void) { resizeCallbacks.push(cb); }
  observe() {} unobserve() {} disconnect() {}
});

const item: ItemWithTags = { id: 5, name: "旧名称.exe", path: "D:/旧名称.exe", type: "exe", created_at: "2026-01-01", is_favorite: false, tags: [] };
const noop = vi.fn(async () => {});
const originalPlatform = Object.getOwnPropertyDescriptor(window.navigator, "platform");

function setMockPlatform(value: string) {
  Object.defineProperty(window.navigator, "platform", { value, configurable: true });
}

function restorePlatform() {
  if (originalPlatform) {
    Object.defineProperty(window.navigator, "platform", originalPlatform);
  } else {
    setMockPlatform("");
  }
}

function renderMenu(onClose = vi.fn(), target: ItemWithTags = item) {
  render(
    <ContextMenu
      item={target}
      cabinets={[]}
      currentCabinetId={null}
      currentCabinetName={null}
      position={{ x: 10, y: 10 }}
      onClose={onClose}
      onLaunch={vi.fn()}
      onRemove={vi.fn()}
      onEditTags={vi.fn()}
      onToggleFavorite={vi.fn()}
      onAddItemToCabinet={noop}
      onRemoveItemFromCabinet={noop}
      onUpdateThumbnail={noop}
    />,
  );
  return onClose;
}

describe("右键「打开所在文件夹」后刷新对象", () => {
  const refreshed: unknown[] = [];
  const listener = (event: Event) => refreshed.push((event as CustomEvent).detail);

  beforeEach(() => {
    vi.clearAllMocks();
    refreshed.length = 0;
    window.addEventListener(ITEM_REFRESH_EVENT, listener);
  });
  afterEach(() => window.removeEventListener(ITEM_REFRESH_EVENT, listener));

  it("成功时按 id 刷新，同步重定位后的名称", async () => {
    vi.mocked(db.openInExplorerById).mockResolvedValue(undefined);
    const onClose = renderMenu();
    await userEvent.click(screen.getByRole("menuitem", { name: /打开所在文件夹/ }));
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(db.openInExplorerById).toHaveBeenCalledWith(5);
    expect(refreshed).toEqual([{ id: 5 }]);
  });

  it("失败时也按 id 刷新，失效标记即时生效", async () => {
    vi.mocked(db.openInExplorerById).mockRejectedValue(new Error("对象已丢失，无法定位文件"));
    const onClose = renderMenu();
    await userEvent.click(screen.getByRole("menuitem", { name: /打开所在文件夹/ }));
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(refreshed).toEqual([{ id: 5 }]);
  });
});

describe("右键标签入口", () => {
  beforeEach(() => useAppStore.setState({ batchAddTagOpen: false }));

  it("单选仍是管理当前行标签", async () => {
    const onEditTags = vi.fn();
    render(
      <ContextMenu
        item={item}
        cabinets={[]}
        currentCabinetId={null}
        currentCabinetName={null}
        position={{ x: 10, y: 10 }}
        onClose={vi.fn()}
        onLaunch={vi.fn()}
        onRemove={vi.fn()}
        onEditTags={onEditTags}
        onToggleFavorite={vi.fn()}
        onAddItemToCabinet={noop}
        onRemoveItemFromCabinet={noop}
        onUpdateThumbnail={noop}
      />,
    );
    await userEvent.click(screen.getByRole("menuitem", { name: "管理标签" }));
    expect(onEditTags).toHaveBeenCalledTimes(1);
    expect(useAppStore.getState().batchAddTagOpen).toBe(false);
  });

  it("多选改为加入标签，不打开当前行编辑器", async () => {
    const onEditTags = vi.fn();
    const onClose = vi.fn();
    render(
      <ContextMenu
        item={item}
        cabinets={[]}
        currentCabinetId={null}
        currentCabinetName={null}
        contextSelection={{ ids: [5, 6], paths: ["D:/a", "D:/b"], favoriteTarget: true }}
        position={{ x: 10, y: 10 }}
        onClose={onClose}
        onLaunch={vi.fn()}
        onRemove={vi.fn()}
        onEditTags={onEditTags}
        onToggleFavorite={vi.fn()}
        onAddItemToCabinet={noop}
        onRemoveItemFromCabinet={noop}
        onUpdateThumbnail={noop}
      />,
    );
    expect(screen.queryByRole("menuitem", { name: "管理标签" })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("menuitem", { name: "加入标签" }));
    expect(onEditTags).not.toHaveBeenCalled();
    expect(onClose).toHaveBeenCalled();
    expect(useAppStore.getState().batchAddTagOpen).toBe(true);
  });
});

describe("右键「重命名…」", () => {
  beforeEach(() => useAppStore.setState({ renameItemId: null }));

  it("单个有效对象显示入口，点击打开重命名弹窗并关闭菜单", async () => {
    const onClose = renderMenu();
    await userEvent.click(screen.getByRole("menuitem", { name: /重命名/ }));
    expect(useAppStore.getState().renameItemId).toBe(5);
    expect(onClose).toHaveBeenCalled();
  });

  it("失效对象不显示入口", () => {
    renderMenu(vi.fn(), { ...item, is_missing: true });
    expect(screen.queryByRole("menuitem", { name: /重命名/ })).not.toBeInTheDocument();
  });
});

describe("右键「重新绑定」与写后刷新", () => {
  beforeEach(() => vi.clearAllMocks());

  it("单个失效对象点击「重新绑定文件…」选择新路径后派发重绑事件", async () => {
    vi.mocked(mockOpenDialog).mockResolvedValue("D:\\Apps\\新版.exe");
    const events: unknown[] = [];
    const onRebind = (e: Event) => events.push((e as CustomEvent).detail);
    window.addEventListener(ITEM_REBIND_REQUEST_EVENT, onRebind);
    try {
      const onClose = renderMenu(vi.fn(), { ...item, is_missing: true });
      await userEvent.click(screen.getByRole("menuitem", { name: "重新绑定文件…" }));
      await waitFor(() => expect(events).toEqual([{ id: 5, newPath: "D:\\Apps\\新版.exe" }]));
      expect(onClose).toHaveBeenCalled();
    } finally {
      window.removeEventListener(ITEM_REBIND_REQUEST_EVENT, onRebind);
    }
  });

  it("复制文件与打开方式完成后派发刷新事件，同步后端重定位/失效状态", async () => {
    const batchEvents: unknown[] = [];
    const singleEvents: unknown[] = [];
    const onBatch = (e: Event) => batchEvents.push((e as CustomEvent).detail);
    const onOne = (e: Event) => singleEvents.push((e as CustomEvent).detail);
    window.addEventListener(ITEMS_REFRESH_EVENT, onBatch);
    window.addEventListener(ITEM_REFRESH_EVENT, onOne);
    try {
      renderMenu();
      await userEvent.click(screen.getByRole("menuitem", { name: "复制文件" }));
      await waitFor(() => expect(batchEvents).toEqual([{ ids: [5] }]));

      await userEvent.click(screen.getByRole("menuitem", { name: "打开方式…" }));
      await waitFor(() => expect(singleEvents).toEqual([{ id: 5 }]));
    } finally {
      window.removeEventListener(ITEMS_REFRESH_EVENT, onBatch);
      window.removeEventListener(ITEM_REFRESH_EVENT, onOne);
    }
  });
});

describe("关联柜内的文件夹", () => {
  const folder: ItemWithTags = { id: 8, name: "Sub", path: "D:\\Photos\\Sub", type: "folder", created_at: "2026-01-01", is_favorite: false, tags: [] };

  beforeEach(() => {
    setMockPlatform("Win32");
    useAppStore.setState({
      cabinets: [{ id: 1, name: "照片", color: "#fff", created_at: "2026-10-10", folder_path: "D:\\Photos", folder_truncated: false, folder_state: "ok" }],
      selectedCabinetId: 1,
    });
  });
  afterEach(() => {
    restorePlatform();
    useAppStore.setState({ cabinets: [], selectedCabinetId: null });
  });

  it("「打开」改为进入此文件夹，另可在资源管理器中打开", async () => {
    renderMenu(vi.fn(), folder);
    expect(screen.getByRole("menuitem", { name: /进入此文件夹/ })).toBeInTheDocument();
    await userEvent.click(screen.getByRole("menuitem", { name: /在资源管理器中打开/ }));
    expect(db.openInExplorer).toHaveBeenCalledWith("D:\\Photos\\Sub");
  });

  it("macOS 下关联柜内文件夹显示「在访达中打开」", async () => {
    setMockPlatform("MacIntel");
    renderMenu(vi.fn(), folder);
    await userEvent.click(screen.getByRole("menuitem", { name: /在访达中打开/ }));
    expect(db.openInExplorer).toHaveBeenCalledWith("D:\\Photos\\Sub");
  });
});


describe("贴近窗口底部时悬停「添加到文件柜」", () => {
  const cabinet = { id: 2, name: "收纳", color: "#fff", created_at: "2026-10-10", folder_path: null, folder_truncated: false, folder_state: "ok" } as const;
  afterEach(() => vi.restoreAllMocks());

  it("子菜单展开不会让主菜单复位到原始坐标（不再循环闪烁）", async () => {
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(
      { x: 0, y: 0, top: 0, left: 0, right: 200, bottom: 300, width: 200, height: 300, toJSON: () => ({}) } as DOMRect,
    );
    const y = window.innerHeight - 20;
    render(
      <ContextMenu
        item={item}
        cabinets={[cabinet]}
        currentCabinetId={null}
        currentCabinetName={null}
        position={{ x: 10, y }}
        onClose={vi.fn()}
        onLaunch={vi.fn()}
        onRemove={vi.fn()}
        onEditTags={vi.fn()}
        onToggleFavorite={vi.fn()}
        onAddItemToCabinet={noop}
        onRemoveItemFromCabinet={noop}
        onUpdateThumbnail={noop}
      />,
    );
    const menu = screen.getAllByRole("menu")[0];
    const clamped = `${window.innerHeight - 300 - 8}px`;
    await waitFor(() => expect(menu.style.top).toBe(clamped));
    await userEvent.hover(screen.getByRole("menuitem", { name: /添加到文件柜/ }));
    expect(screen.getByRole("menuitem", { name: /收纳/ })).toBeInTheDocument();
    expect(menu.style.top).toBe(clamped);
  });
});

describe("BUG-10 菜单内部的原生 contextmenu 不外溢", () => {
  it("菜单项上的 contextmenu 被吞掉，不冒泡到外层（不会叠开空白区菜单）", () => {
    const outer = vi.fn();
    render(
      <div onContextMenu={outer}>
        <ContextMenu
          item={item} cabinets={[]} currentCabinetId={null} currentCabinetName={null}
          position={{ x: 10, y: 10 }} onClose={vi.fn()} onLaunch={vi.fn()} onRemove={vi.fn()}
          onEditTags={vi.fn()} onToggleFavorite={vi.fn()} onAddItemToCabinet={noop}
          onRemoveItemFromCabinet={noop} onUpdateThumbnail={noop}
        />
      </div>,
    );
    const first = screen.getAllByRole("menuitem")[0];
    const ev = new MouseEvent("contextmenu", { bubbles: true, cancelable: true });
    first.dispatchEvent(ev);
    expect(ev.defaultPrevented).toBe(true);
    expect(outer).not.toHaveBeenCalled();
  });
});

describe("BUG-13 菜单变高后重新夹回视口", () => {
  it("ResizeObserver 回调触发后按新高度重算 top", async () => {
    resizeCallbacks.length = 0;
    const origH = window.innerHeight;
    Object.defineProperty(window, "innerHeight", { configurable: true, value: 600 });
    let height = 100;
    const spy = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const h = this.getAttribute("role") === "menu" ? height : 0;
      return { x: 0, y: 0, left: 0, top: 0, right: 220, bottom: h, width: 220, height: h, toJSON() {} } as DOMRect;
    });
    try {
      render(
        <ContextMenu
          item={item} cabinets={[]} currentCabinetId={null} currentCabinetName={null}
          position={{ x: 10, y: 480 }} onClose={vi.fn()} onLaunch={vi.fn()} onRemove={vi.fn()}
          onEditTags={vi.fn()} onToggleFavorite={vi.fn()} onAddItemToCabinet={noop}
          onRemoveItemFromCabinet={noop} onUpdateThumbnail={noop}
        />,
      );
      const menu = screen.getAllByRole("menu")[0];
      await waitFor(() => expect(menu.style.top).toBe("480px"));
      // 等挂载时的 rAF 测量跑完，再模拟内容变高
      for (let i = 0; i < 3; i++) await new Promise<void>((r) => requestAnimationFrame(() => r()));
      expect(menu.style.top).toBe("480px");
      height = 300;
      resizeCallbacks.forEach((cb) => cb());
      await waitFor(() => expect(menu.style.top).toBe(`${600 - 300 - 8}px`));
    } finally {
      spy.mockRestore();
      Object.defineProperty(window, "innerHeight", { configurable: true, value: origH });
    }
  });
});

describe("文件夹监视菜单项：状态读回前不显示错误状态", () => {
  const folder: ItemWithTags = { id: 7, name: "工程", path: "D:/工程", type: "folder", created_at: "2026-01-01", is_favorite: false, tags: [] };
  const status = (ids: number[]) => ({ masterEnabled: true, activeCount: ids.length, watchedItemIds: ids });

  beforeEach(() => vi.clearAllMocks());

  it("读取中显示禁用的占位项，读回已监视后才显示「停止监视」", async () => {
    let resolve!: (v: ReturnType<typeof status>) => void;
    vi.mocked(db.getFolderWatchStatus).mockReturnValueOnce(new Promise((r) => { resolve = r; }));
    renderMenu(vi.fn(), folder);
    const pending = screen.getByRole("menuitem", { name: "正在读取监视状态…" });
    expect(pending).toHaveAttribute("aria-disabled", "true");
    expect(screen.queryByRole("menuitem", { name: "监视此文件夹" })).not.toBeInTheDocument();
    await userEvent.click(pending);
    expect(db.setFolderWatch).not.toHaveBeenCalled();
    resolve(status([7]));
    const ready = await screen.findByRole("menuitem", { name: "停止监视此文件夹" });
    expect(ready).not.toHaveAttribute("aria-disabled");
    expect(ready).toHaveAttribute("aria-checked", "true");
  });

  it("读回未监视显示「监视此文件夹」，点击开启", async () => {
    vi.mocked(db.getFolderWatchStatus).mockResolvedValueOnce(status([]));
    vi.mocked(db.setFolderWatch).mockResolvedValueOnce(status([7]));
    const onClose = renderMenu(vi.fn(), folder);
    await userEvent.click(await screen.findByRole("menuitem", { name: "监视此文件夹" }));
    expect(db.setFolderWatch).toHaveBeenCalledWith(7, true);
    await waitFor(() => expect(onClose).toHaveBeenCalled());
  });

  it("读取失败时退回可操作的「监视此文件夹」", async () => {
    vi.mocked(db.getFolderWatchStatus).mockRejectedValueOnce(new Error("boom"));
    renderMenu(vi.fn(), folder);
    const item = await screen.findByRole("menuitem", { name: "监视此文件夹" });
    expect(item).not.toHaveAttribute("aria-disabled");
  });
});

describe("右键「复制文件」与「打开方式…」", () => {
  beforeEach(() => {
    setMockPlatform("Win32");
    vi.clearAllMocks();
  });
  afterEach(() => restorePlatform());

  it("单个文件：复制文件按 id 放入剪贴板并提示；打开方式调用系统对话框", async () => {
    const onClose = renderMenu();
    await userEvent.click(screen.getByRole("menuitem", { name: "复制文件" }));
    expect(onClose).toHaveBeenCalled();
    expect(db.copyItemsAsFiles).toHaveBeenCalledWith([5]);
    await waitFor(() => expect(showToast).toHaveBeenCalledWith("已复制文件，可粘贴到资源管理器或聊天窗口", "success"));
    renderMenu();
    await userEvent.click(screen.getAllByRole("menuitem", { name: "打开方式…" })[0]);
    expect(db.openWithDialog).toHaveBeenCalledWith(5);
  });

  it("macOS 下单个文件复制提示指向访达", async () => {
    setMockPlatform("MacIntel");
    renderMenu();
    await userEvent.click(screen.getByRole("menuitem", { name: "复制文件" }));
    await waitFor(() => expect(showToast).toHaveBeenCalledWith("已复制文件，可粘贴到访达或聊天窗口", "success"));
  });

  it("多选：复制整个选中集的文件，部分丢失时警告；不显示打开方式", async () => {
    vi.mocked(db.copyItemsAsFiles).mockResolvedValueOnce({ copied: 1, missing: 1 });
    render(
      <ContextMenu
        item={item}
        cabinets={[]}
        currentCabinetId={null}
        currentCabinetName={null}
        contextSelection={{ ids: [5, 6], paths: ["D:/a", "D:/b"], favoriteTarget: true }}
        position={{ x: 10, y: 10 }}
        onClose={vi.fn()}
        onLaunch={vi.fn()}
        onRemove={vi.fn()}
        onEditTags={vi.fn()}
        onToggleFavorite={vi.fn()}
        onAddItemToCabinet={noop}
        onRemoveItemFromCabinet={noop}
        onUpdateThumbnail={noop}
      />,
    );
    expect(screen.queryByRole("menuitem", { name: "打开方式…" })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("menuitem", { name: "复制 2 个文件" }));
    expect(db.copyItemsAsFiles).toHaveBeenCalledWith([5, 6]);
    await waitFor(() => expect(showToast).toHaveBeenCalledWith("已复制 1 个文件（1 个已丢失，未复制）", "warning"));
  });

  it("文件夹没有打开方式；失效对象复制文件禁用", () => {
    renderMenu(vi.fn(), { ...item, type: "folder", path: "D:/目录" });
    expect(screen.queryByRole("menuitem", { name: "打开方式…" })).not.toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "复制文件" })).toBeEnabled();
  });

  it("失效对象：复制文件禁用、无打开方式", () => {
    renderMenu(vi.fn(), { ...item, is_missing: true });
    expect(screen.getByRole("menuitem", { name: "复制文件" })).toHaveAttribute("aria-disabled", "true");
    expect(screen.queryByRole("menuitem", { name: "打开方式…" })).not.toBeInTheDocument();
  });

  it("多选隐藏单对象入口，且添加到/移出文件柜派发整批选中 ID", async () => {
    const cab = { id: 3, name: "工具", color: "#3b82f6", created_at: "2026-10-10", folder_path: null, folder_truncated: false, folder_state: null } as const;
    const addEvents: unknown[] = [];
    const removeEvents: unknown[] = [];
    const onAdd = (e: Event) => addEvents.push((e as CustomEvent).detail);
    const onRemove = (e: Event) => removeEvents.push((e as CustomEvent).detail);
    window.addEventListener(BATCH_CABINET_ADD_EVENT, onAdd);
    window.addEventListener(BATCH_CABINET_REMOVE_EVENT, onRemove);
    try {
      const folder: ItemWithTags = { ...item, type: "folder", path: "D:/工程" };
      const { unmount } = render(
        <ContextMenu
          item={folder}
          cabinets={[cab]}
          currentCabinetId={3}
          currentCabinetName="工具"
          contextSelection={{ ids: [5, 6], paths: ["D:/a", "D:/b"], favoriteTarget: true }}
          position={{ x: 10, y: 10 }}
          onClose={vi.fn()}
          onLaunch={vi.fn()}
          onRemove={vi.fn()}
          onEditTags={vi.fn()}
          onToggleFavorite={vi.fn()}
          onAddItemToCabinet={noop}
          onRemoveItemFromCabinet={noop}
          onUpdateThumbnail={noop}
        />,
      );
      expect(screen.queryByRole("menuitem", { name: /打开所在文件夹/ })).not.toBeInTheDocument();
      expect(screen.queryByRole("menuitem", { name: /监视此文件夹/ })).not.toBeInTheDocument();
      expect(screen.queryByRole("menuitem", { name: "缩略图" })).not.toBeInTheDocument();
      await userEvent.click(screen.getByRole("menuitem", { name: "移出 2 项 · 工具" }));
      expect(removeEvents).toEqual([{ cabinetId: 3, itemIds: [5, 6] }]);
      unmount();

      render(
        <ContextMenu
          item={item}
          cabinets={[cab]}
          currentCabinetId={null}
          currentCabinetName={null}
          contextSelection={{ ids: [5, 6], paths: ["D:/a", "D:/b"], favoriteTarget: true }}
          position={{ x: 10, y: 10 }}
          onClose={vi.fn()}
          onLaunch={vi.fn()}
          onRemove={vi.fn()}
          onEditTags={vi.fn()}
          onToggleFavorite={vi.fn()}
          onAddItemToCabinet={noop}
          onRemoveItemFromCabinet={noop}
          onUpdateThumbnail={noop}
        />,
      );
      await userEvent.hover(screen.getByRole("menuitem", { name: "将 2 项添加到文件柜" }));
      await userEvent.click(screen.getByRole("menuitem", { name: "工具" }));
      expect(addEvents).toEqual([{ cabinetId: 3, itemIds: [5, 6], cabinetName: "工具" }]);
    } finally {
      window.removeEventListener(BATCH_CABINET_ADD_EVENT, onAdd);
      window.removeEventListener(BATCH_CABINET_REMOVE_EVENT, onRemove);
    }
  });

  it("总闸暂停时开启文件夹监视提示已暂停，并派发监视变更事件", async () => {
    const folder: ItemWithTags = { id: 9, name: "素材", path: "D:/素材", type: "folder", created_at: "2026-01-01", is_favorite: false, tags: [] };
    vi.mocked(db.getFolderWatchStatus).mockResolvedValueOnce({ masterEnabled: false, activeCount: 0, watchedItemIds: [] });
    vi.mocked(db.setFolderWatch).mockResolvedValueOnce({ masterEnabled: false, activeCount: 0, watchedItemIds: [9] });
    const onWatchChanged = vi.fn();
    window.addEventListener(FOLDER_WATCH_CHANGED_EVENT, onWatchChanged);
    try {
      renderMenu(vi.fn(), folder);
      await userEvent.click(await screen.findByRole("menuitem", { name: "监视此文件夹" }));
      await waitFor(() => expect(onWatchChanged).toHaveBeenCalledTimes(1));
      expect(showToast).toHaveBeenCalledWith("已标记监视（监视总闸已暂停，开启后生效）", "warning");
    } finally {
      window.removeEventListener(FOLDER_WATCH_CHANGED_EVENT, onWatchChanged);
    }
  });
});
