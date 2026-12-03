import { beforeEach, describe, expect, it, vi } from "vitest";

const viewQuery = vi.fn(async (args: { scope: string }) => ({ ids: [1], browseDir: null, libraryTotal: 1, items: [] }));
vi.mock("./db", () => ({
  viewQuery: (args: { scope: string }) => viewQuery(args),
}));

import { useAppStore } from "../stores/appStore";
import { adoptBootViewQuery, resetBootViewQueryForTests, startBootViewQuery } from "./viewQueryBootstrap";
import { buildViewQueryArgs, viewQueryArgsKey } from "./viewArgs";

describe("viewQueryBootstrap", () => {
  beforeEach(() => {
    viewQuery.mockClear();
    resetBootViewQueryForTests();
    useAppStore.setState({
      searchQuery: "",
      searchMode: "all",
      selectedTagIds: [],
      excludedTagIds: [],
      selectedCabinetId: null,
      showFavorites: false,
      showRecent: false,
      cabinets: [],
      cabinetsHydrated: false,
    });
  });

  it("start 只发一次；相同参数可多次 adopt 同一 Promise", async () => {
    startBootViewQuery();
    startBootViewQuery();
    expect(viewQuery).toHaveBeenCalledTimes(1);
    const args = { ...buildViewQueryArgs(useAppStore.getState()), refreeze: true };
    const a = adoptBootViewQuery(args);
    const b = adoptBootViewQuery(args);
    expect(a).toBe(b);
    expect(a).not.toBeNull();
    await a;
  });

  it("参数不一致（例如已选文件柜）不 adopt，以免用错首屏结果", () => {
    startBootViewQuery();
    const args = { ...buildViewQueryArgs(useAppStore.getState()), refreeze: true, scope: "cabinet" as const, cabinetId: 7 };
    expect(viewQueryArgsKey(args)).not.toBe(viewQueryArgsKey({ ...buildViewQueryArgs(useAppStore.getState()), refreeze: true }));
    expect(adoptBootViewQuery(args)).toBeNull();
  });
});
