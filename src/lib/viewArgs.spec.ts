import { describe, expect, it } from "vitest";
import { buildViewQueryArgs, viewQueryArgsKey, type ViewArgsSource } from "./viewArgs";

const base = (): ViewArgsSource => ({
  searchQuery: "",
  searchMode: "all",
  selectedTagIds: [],
  excludedTagIds: [],
  selectedCabinetId: null,
  cabinets: [],
  cabinetDir: null,
  cabinetFlat: false,
  showFavorites: false,
  showRecent: false,
  sortMode: "smart",
  typeFilter: "all",
  hideMissing: false,
  showNestedContents: false,
  libraryBrowseRoot: null,
  libraryBrowseDir: null,
  tagRelations: [],
  tagFilterMode: "descendants",
  cabinetOnlySelf: false,
});

describe("buildViewQueryArgs", () => {
  it("默认工作台是全部视图、空查询", () => {
    expect(buildViewQueryArgs(base())).toEqual(expect.objectContaining({
      scope: "all",
      cabinetId: null,
      query: "",
      mode: "all",
      selectedGroups: [],
      sortMode: "smart",
    }));
  });

  it("柜视图带上 cabinetId；无关联文件夹时不带 cabinetDir", () => {
    const args = buildViewQueryArgs({
      ...base(),
      selectedCabinetId: 7,
      cabinetDir: "D:/docs",
      cabinets: [{ id: 7, name: "柜", color: "#000", created_at: "2026-01-01", folder_path: null, folder_truncated: false, folder_state: null, parent_id: null }],
    });
    expect(args).toEqual(expect.objectContaining({ scope: "cabinet", cabinetId: 7, cabinetDir: null }));
  });

  it("后代筛选把父标签展开成组", () => {
    const args = buildViewQueryArgs({
      ...base(),
      selectedTagIds: [1],
      tagRelations: [{ parentId: 1, childId: 2 }],
    });
    expect(args.selectedGroups[0]).toEqual(expect.arrayContaining([1, 2]));
  });

  it("含 refreeze 的键区分重排与否", () => {
    const args = { ...buildViewQueryArgs(base()), refreeze: true };
    expect(viewQueryArgsKey(args)).not.toBe(viewQueryArgsKey({ ...args, refreeze: false }));
  });
});
