// ============================================================================
// lib/viewArgs.ts — 从工作台状态组装 view_query 参数（启动预取与 useItems 共用）
// ============================================================================
import type { Cabinet, TagRelation } from "../types";
import type { SearchMode } from "../stores/appStore";
import type { SortMode, TagFilterMode, TypeFilter } from "./itemQuery";
import type { ViewQueryArgs } from "./db";
import { buildDescendantsMap } from "./tagGraph";
import { expandForTagFilter } from "./tagFilter";

/** 组装视图参数所需的工作台快照（启动时用 store.getState()，查询时传入当前 hook 值）。 */
export interface ViewArgsSource {
  searchQuery: string;
  searchMode: SearchMode;
  selectedTagIds: number[];
  excludedTagIds: number[];
  selectedCabinetId: number | null;
  cabinets: Cabinet[];
  cabinetDir: string | null;
  cabinetFlat: boolean;
  showFavorites: boolean;
  showRecent: boolean;
  sortMode: SortMode;
  typeFilter: TypeFilter;
  hideMissing: boolean;
  showNestedContents: boolean;
  libraryBrowseRoot: string | null;
  libraryBrowseDir: string | null;
  tagRelations: TagRelation[];
  tagFilterMode: TagFilterMode;
  cabinetOnlySelf: boolean;
}

export function viewScope(source: ViewArgsSource): ViewQueryArgs["scope"] {
  return source.showFavorites
    ? "favorites"
    : source.showRecent
      ? "recent"
      : source.selectedCabinetId !== null
        ? "cabinet"
        : "all";
}

/** 不含 refreeze：调用方按「首屏 / 排序切换 / 刷新」自行补上。 */
export function buildViewQueryArgs(source: ViewArgsSource): Omit<ViewQueryArgs, "refreeze"> {
  const descendantsMap = buildDescendantsMap(source.tagRelations);
  const hasSearchQuery = source.searchQuery.trim().length > 0;
  const scope = viewScope(source);
  const expand = expandForTagFilter(source.tagFilterMode !== "direct", descendantsMap);
  const group = (id: number) =>
    expand ? [...expand(id)].sort((a, b) => a - b) : [id];
  const canonicalizeTagIds = (ids: number[]) =>
    Array.from(new Set(ids)).sort((a, b) => a - b);
  const linkedFolder =
    source.selectedCabinetId === null
      ? null
      : source.cabinets.find((cabinet) => cabinet.id === source.selectedCabinetId)?.folder_path ?? null;
  return {
    scope,
    cabinetId: scope === "cabinet" ? source.selectedCabinetId : null,
    cabinetOnlySelf: scope === "cabinet" && source.cabinetOnlySelf,
    selectedGroups: canonicalizeTagIds(source.selectedTagIds).map(group),
    excludedGroups: canonicalizeTagIds(source.excludedTagIds).map(group),
    typeFilter: source.typeFilter,
    hideMissing: source.hideMissing,
    sortMode: source.sortMode,
    showNestedContents: source.showNestedContents,
    libraryBrowseRoot: source.libraryBrowseRoot,
    libraryBrowseDir: source.libraryBrowseDir,
    cabinetDir: linkedFolder !== null ? source.cabinetDir : null,
    cabinetFlat: source.cabinetFlat,
    query: hasSearchQuery ? source.searchQuery : "",
    mode: source.searchMode,
  };
}

export function viewQueryArgsKey(args: ViewQueryArgs): string {
  return JSON.stringify(args);
}
