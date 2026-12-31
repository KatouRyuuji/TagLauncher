// 失效项目对话框：全盘找回与「在选定文件夹中找回」两条入口的参数口径
import { describe, it, expect, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { MissingItemsReviewDialog } from "./MissingItemsReviewDialog";
import type { ItemWithTags } from "../types";

const items: ItemWithTags[] = [
  { id: 1, name: "失效.txt", path: "E:\\a\\失效.txt", type: "file", created_at: "2026-01-01T00:00:00Z", is_favorite: false, is_missing: true, tags: [] },
];

function setup(pick: () => Promise<string[] | null>, extra: Partial<Parameters<typeof MissingItemsReviewDialog>[0]> = {}) {
  const onRelocate = vi.fn(async (_roots?: string[]) => {});
  render(
    <MissingItemsReviewDialog
      open
      items={items}
      relocating={false}
      lastRelocateResult={null}
      onClose={() => {}}
      onRelocate={onRelocate}
      onPickRelocateRoots={pick}
      onRemove={async () => {}}
      {...extra}
    />,
  );
  return onRelocate;
}

describe("MissingItemsReviewDialog 找回范围", () => {
  it("全部找回不带范围（全盘，原行为）", () => {
    const onRelocate = setup(async () => null);
    fireEvent.click(screen.getByRole("button", { name: "尝试找回全部失效项" }));
    expect(onRelocate).toHaveBeenCalledTimes(1);
    expect(onRelocate.mock.calls[0]).toEqual([]);
  });

  it("选定文件夹后只在这些文件夹内找回", async () => {
    const onRelocate = setup(async () => ["D:\\Games", "E:\\Tools"]);
    fireEvent.click(screen.getByRole("button", { name: "在选定文件夹中找回…" }));
    await waitFor(() => expect(onRelocate).toHaveBeenCalledWith(["D:\\Games", "E:\\Tools"]));
  });

  it("取消选择不触发扫描", async () => {
    const pick = vi.fn(async () => null);
    const onRelocate = setup(pick);
    fireEvent.click(screen.getByRole("button", { name: "在选定文件夹中找回…" }));
    await waitFor(() => expect(pick).toHaveBeenCalled());
    expect(onRelocate).not.toHaveBeenCalled();
  });

  it("扫描进行中显示进度（已扫描 N 万项 / 当前盘 / 用时与上限）并可停止", () => {
    const onStopScan = vi.fn();
    setup(async () => null, {
      scanProgress: { scanId: 1, scanned: 123_456, root: "C:\\", scoped: false, elapsedMs: 65_000, limitMs: 300_000 },
      onStopScan,
    });
    const status = screen.getByTestId("relocate-progress");
    expect(status.textContent).toContain("正在全盘找回：已扫描 12.3 万项（C:\\）· 1:05 / 5:00");
    fireEvent.click(screen.getByRole("button", { name: "停止扫描" }));
    expect(onStopScan).toHaveBeenCalledTimes(1);
  });

  it("后台自动全盘扫描进行中，仍允许点击「在选定文件夹中找回…」", async () => {
    const onRelocate = setup(async () => ["D:\\Quick"], {
      relocating: false,
      scanProgress: { scanId: 2, scanned: 5_000, root: "C:\\", scoped: false, elapsedMs: 3_000, limitMs: 300_000 },
    });
    const scopedBtn = screen.getByRole("button", { name: "在选定文件夹中找回…" });
    expect(scopedBtn).not.toBeDisabled();
    fireEvent.click(scopedBtn);
    await waitFor(() => expect(onRelocate).toHaveBeenCalledWith(["D:\\Quick"]));
  });

  it("停止/超时说明以横幅显示，超时为警示", () => {
    setup(async () => null, { relocateNote: { kind: "warning", text: "扫描超过时间上限（5 分钟，已扫描 9 项）：未完成唯一性核验" } });
    expect(screen.getByRole("alert").textContent).toContain("未完成唯一性核验");
  });

  it("弱签名候选需确认后才回写，默认选中唯一路径", async () => {
    const onConfirm = vi.fn(async () => 1);
    setup(async () => null, {
      relocateCandidates: [
        { id: 1, missingPath: "E:\\a\\失效.txt", paths: ["D:\\moved\\失效.txt"] },
      ],
      onConfirmRelocations: onConfirm,
    });
    expect(screen.getByTestId("relocate-candidates").textContent).toContain("找到 1 项候选");
    fireEvent.click(screen.getByTestId("relocate-confirm"));
    await waitFor(() =>
      expect(onConfirm).toHaveBeenCalledWith([{ id: 1, path: "D:\\moved\\失效.txt" }]),
    );
  });

  it("支持逐行点击「重新绑定…」并显示别名", async () => {
    const onRebind = vi.fn(async () => {});
    const withAlias: ItemWithTags[] = [
      { ...items[0], alias: "我的编辑器" },
    ];
    setup(async () => null, { items: withAlias, onRebind });
    expect(screen.getByText("我的编辑器")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "重新绑定…" }));
    await waitFor(() => expect(onRebind).toHaveBeenCalledWith(withAlias[0]));
  });

  it("打开期间列表缩减时保留用户的手动勾选，不重置为全选", () => {
    const twoItems: ItemWithTags[] = [
      items[0],
      { id: 2, name: "另一个.exe", path: "E:\\b\\另一个.exe", type: "exe", created_at: "2026-01-01T00:00:00Z", is_favorite: false, is_missing: true, tags: [] },
    ];
    const { rerender } = render(
      <MissingItemsReviewDialog
        open
        items={twoItems}
        relocating={false}
        lastRelocateResult={null}
        onClose={() => {}}
        onRelocate={async () => {}}
        onPickRelocateRoots={async () => null}
        onRemove={async () => {}}
      />,
    );
    // 取消勾选第 1 项（保留第 2 项勾选）
    fireEvent.click(screen.getByText("失效.txt"));
    expect(screen.getByText("已选 1 / 2")).toBeInTheDocument();

    // 模拟第 2 项被单条重新绑定恢复，列表只剩第 1 项：第 1 项应保持未勾选（已选 0 / 1）
    rerender(
      <MissingItemsReviewDialog
        open
        items={[twoItems[0]]}
        relocating={false}
        lastRelocateResult={null}
        onClose={() => {}}
        onRelocate={async () => {}}
        onPickRelocateRoots={async () => null}
        onRemove={async () => {}}
      />,
    );
    expect(screen.getByText("已选 0 / 1")).toBeInTheDocument();
  });

  it("打开首帧 items 仍在异步加载（空数组）时，真实数据到达后应默认全选", () => {
    const twoItems: ItemWithTags[] = [
      items[0],
      { id: 2, name: "另一个.exe", path: "E:\\b\\另一个.exe", type: "exe", created_at: "2026-01-01T00:00:00Z", is_favorite: false, is_missing: true, tags: [] },
    ];
    const { rerender } = render(
      <MissingItemsReviewDialog
        open
        items={[]}
        relocating={false}
        lastRelocateResult={null}
        onClose={() => {}}
        onRelocate={async () => {}}
        onPickRelocateRoots={async () => null}
        onRemove={async () => {}}
      />,
    );
    expect(screen.getByText("已选 0 / 0")).toBeInTheDocument();

    rerender(
      <MissingItemsReviewDialog
        open
        items={twoItems}
        relocating={false}
        lastRelocateResult={null}
        onClose={() => {}}
        onRelocate={async () => {}}
        onPickRelocateRoots={async () => null}
        onRemove={async () => {}}
      />,
    );
    expect(screen.getByText("已选 2 / 2")).toBeInTheDocument();
  });
});
