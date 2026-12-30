import { assert, test, run } from "./__testutil";
import { itemsInDir } from "./cabinetBrowse";
import {
  applyNestedVisibility,
  browseTargetForItem,
  hasLibraryDescendants,
  libraryBrowseDirOf,
  nearestBrowseRoot,
  shouldRevealNested,
  showsNestedContentsToggle,
} from "./nestedVisibility";

const hidden = { id: 2, name: "a.txt", path: "D:\\Lib\\Folder\\a.txt", type: "exe" as const, hide_from_all: true };
const folder = { id: 1, name: "Folder", path: "D:\\Lib\\Folder", type: "folder" as const, hide_from_all: false };
const nestedDir = { id: 3, name: "Sub", path: "D:\\Lib\\Folder\\Sub", type: "folder" as const, hide_from_all: true };
const otherCab = { id: 4, name: "shared.exe", path: "D:\\shared.exe", type: "exe" as const, hide_from_all: true };
const loose = { id: 5, name: "loose.exe", path: "D:\\loose.exe", type: "exe" as const, hide_from_all: false };

const allClosed = {
  showNestedContents: false,
  hasSearchQuery: false,
  selectedTagIds: [] as number[],
  excludedTagIds: [] as number[],
  selectedCabinetId: null as number | null,
  showFavorites: false,
  showRecent: false,
  libraryBrowseRoot: null as string | null,
};

test("All 默认藏起 hide_from_all，旧散文件（未打标）仍可见", () => {
  const listed = applyNestedVisibility([folder, hidden, loose], shouldRevealNested(allClosed));
  assert.deepEqual(listed.map((item) => item.id), [1, 5]);
});

test("显示目录内文件 / 搜索 / 标签 / 柜 / 收藏 / 最近 / 库内浏览都会揭示隐藏项", () => {
  const items = [folder, hidden];
  const cases = [
    { ...allClosed, showNestedContents: true },
    { ...allClosed, hasSearchQuery: true },
    { ...allClosed, selectedTagIds: [1] },
    { ...allClosed, excludedTagIds: [2] },
    { ...allClosed, selectedCabinetId: 7 },
    { ...allClosed, showFavorites: true },
    { ...allClosed, showRecent: true },
    { ...allClosed, libraryBrowseRoot: "D:\\Lib\\Folder" },
  ];
  for (const input of cases) {
    assert.equal(applyNestedVisibility(items, shouldRevealNested(input)).length, 2, JSON.stringify(input));
  }
});

test("仅类型筛选不揭示：类型过滤发生在可见性之后由调用方处理，本层仍隐藏", () => {
  assert.equal(shouldRevealNested(allClosed), false);
});

test("「显示目录内文件」开关只在默认全部总览出现", () => {
  assert.equal(showsNestedContentsToggle(allClosed), true);
  const hidden = [
    { ...allClosed, hasSearchQuery: true },
    { ...allClosed, selectedTagIds: [1] },
    { ...allClosed, excludedTagIds: [2] },
    { ...allClosed, selectedCabinetId: 7 },
    { ...allClosed, showFavorites: true },
    { ...allClosed, showRecent: true },
    { ...allClosed, libraryBrowseRoot: "D:\\Lib\\Folder" },
  ];
  for (const input of hidden) {
    assert.equal(showsNestedContentsToggle(input), false, JSON.stringify(input));
  }
});

test("关切换不丢对象：揭示后再藏回，集合只是过滤", () => {
  const source = [folder, hidden, loose];
  const shown = applyNestedVisibility(source, true);
  const hiddenAgain = applyNestedVisibility(shown, false);
  assert.equal(shown.length, 3);
  assert.deepEqual(hiddenAgain.map((item) => item.id), [1, 5]);
});

test("多柜：因总览隐藏不会把同一对象从柜视图抹掉（柜视图 reveal=true）", () => {
  const cabinetItems = applyNestedVisibility([otherCab, loose], shouldRevealNested({ ...allClosed, selectedCabinetId: 2 }));
  assert.equal(cabinetItems.length, 2);
});

test("库内浏览只展示当前层，搜索时退出目录层以便命中隐藏文件", () => {
  const dir = libraryBrowseDirOf("D:\\Lib\\Folder", "D:\\Lib\\Folder\\Sub", {
    hasSearchQuery: false,
    selectedTagIds: [],
    excludedTagIds: [],
  });
  assert.equal(dir, "D:\\Lib\\Folder\\Sub");
  const searching = libraryBrowseDirOf("D:\\Lib\\Folder", "D:\\Lib\\Folder\\Sub", {
    hasSearchQuery: true,
    selectedTagIds: [],
    excludedTagIds: [],
  });
  assert.equal(searching, null);
});

test("文件夹进入逐级浏览；普通文件（含 hide_from_all）一律返回 null 直接启动", () => {
  const nestedChild = { id: 6, name: "b.txt", path: "D:\\Lib\\Folder\\Sub\\b.txt", type: "text" as const, hide_from_all: true };
  const standaloneFolder = { id: 7, name: "Standalone", path: "D:\\Standalone", type: "folder" as const, hide_from_all: false };
  const items = [folder, nestedDir, nestedChild, hidden, loose, standaloneFolder];
  assert.equal(hasLibraryDescendants(folder.path, items, folder.id), true);
  assert.deepEqual(browseTargetForItem(folder, items), { root: "D:\\Lib\\Folder", dir: null });
  assert.deepEqual(browseTargetForItem(nestedDir, items), {
    root: "D:\\Lib\\Folder",
    dir: "D:\\Lib\\Folder\\Sub",
  });
  assert.equal(browseTargetForItem(hidden, items), null);
  assert.equal(browseTargetForItem(nestedChild, items), null);
  assert.equal(browseTargetForItem(loose, items), null);
  assert.equal(browseTargetForItem(standaloneFolder, items), null);
});

test("最近可见根取最长前缀，不把其他柜的路径当根", () => {
  assert.equal(nearestBrowseRoot(hidden.path, [folder, nestedDir, loose]), "D:\\Lib\\Folder");
});

test("contents 没有可见投放根时，中间目录可逐级列出，其下文件直接启动", () => {
  const hiddenRoot = { id: 20, name: "Docs", path: "D:\\Lib\\Docs", type: "folder" as const, hide_from_all: true };
  const hiddenSub = { id: 21, name: "Sub", path: "D:\\Lib\\Docs\\Sub", type: "folder" as const, hide_from_all: true };
  const deepFile = { id: 22, name: "a.txt", path: "D:\\Lib\\Docs\\Sub\\a.txt", type: "text" as const, hide_from_all: true };
  const library = [hiddenRoot, hiddenSub, deepFile];
  assert.deepEqual(applyNestedVisibility(library, false).map((item) => item.id), []);
  assert.equal(browseTargetForItem(deepFile, library), null);
  const target = browseTargetForItem(hiddenSub, library);
  assert.deepEqual(target, { root: "D:\\Lib\\Docs\\Sub", dir: null });
  const layer = itemsInDir(library, target.dir ?? target.root);
  assert.deepEqual(layer.map((item) => item.id), [22]);
  const parentLayer = itemsInDir(library, "D:\\Lib\\Docs");
  assert.deepEqual(parentLayer.map((item) => item.id), [21]);
  // 库内无后代的空隐藏子目录直接返回 null（打开系统资源管理器，不进入空白浏览页）
  const emptyHidden = { id: 23, name: "Empty", path: "D:\\Lib\\Docs\\Empty", type: "folder" as const, hide_from_all: true };
  assert.equal(browseTargetForItem(emptyHidden, [...library, emptyHidden]), null);
});

await run("nestedVisibility");
