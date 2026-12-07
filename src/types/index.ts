import type { ItemView } from "../lib/itemView";
import type { ContextSelectionInfo } from "../components/ItemCard";
﻿export interface Item {
  id: number;
  name: string;
  path: string;
  type: "folder" | "image" | "audio" | "video" | "text" | "document" | "exe" | "bat" | "ps1";
  icon_path?: string | null;
  /** 后端分页/快搜直出的已缓存自动图标或缩略图路径（与自定义 icon_path 严格隔离） */
  auto_icon_path?: string | null;
  created_at: string;
  last_used_at?: string;
  is_favorite: boolean;
  /** 对象文件当前是否丢失（删除/离线/跨盘移动且无法重定位）。path 为最近已知位置。 */
  is_missing?: boolean;
  /** 用户备注（纯文本，未填写为 null）。 */
  note?: string | null;
  /** 文件系统创建/修改时间（Unix 秒，UTC；取不到为 null） */
  fs_created_at?: number | null;
  fs_modified_at?: number | null;
  /** 默认不出现在 All 总览（递归导入的夹内文件 / 中间目录）。旧对象缺省为 false。 */
  hide_from_all?: boolean;
  /** 显示别名（F07）：只影响显示与搜索，磁盘名仍是 name；未设为 null。 */
  alias?: string | null;
}

export interface Cabinet {
  id: number;
  name: string;
  color: string;
  created_at: string;
  /** 关联的磁盘文件夹；有值时成员由该文件夹内容决定 */
  folder_path: string | null;
  /** 关联文件夹超过同步上限（50000 项），只同步了一部分 */
  folder_truncated: boolean;
  /** 关联文件夹当前状态：ok / offline（所在磁盘未接入）/ missing（文件夹不存在） */
  folder_state?: "ok" | "offline" | "missing" | null;
  /** 侧栏手动顺序，升序；相同值按名称排 */
  sort_order?: number;
  /** 父柜（F16 嵌套，单父树）；null/缺省为顶层。父柜视图默认包含全部子孙柜成员 */
  parent_id?: number | null;
}

export interface Tag {
  id: number;
  name: string;
  color: string;
  /** 侧栏手动顺序，升序；相同值按界面默认规则排 */
  sort_order?: number;
}

/** 标签父子关系边（DAG，多继承）：parent 是 child 的超集。 */
export interface TagRelation {
  parentId: number;
  childId: number;
}

export type AddNewTagResult = number[] | { tagIds: number[]; createdTagId?: number };

export interface ItemWithTags extends Item {
  tags: Tag[];
}

export interface ItemViewProps {
  /** 分页视图：全部 ID + 按可视区间取页的对象缓存 */
  view: ItemView;
  /** 多选时右键菜单作用的选中集（App 统一按 ID 取齐对象后算出；单选/未选为 null） */
  contextSelection?: ContextSelectionInfo | null;
  tags: Tag[];
  cabinets: Cabinet[];
  loading: boolean;
  currentCabinetId: number | null;
  onLaunch: (id: number) => Promise<void>;
  onSetTags: (itemId: number, tagIds: number[]) => Promise<void>;
  onSetManyTags: (changes: Array<{ itemId: number; tagIds: number[] }>) => Promise<void>;
  onRemoveTagFromItem: (itemId: number, tagId: number) => Promise<void>;
  onAddNewTagToItem: (itemId: number, tagName: string, baseTagIds?: number[]) => Promise<AddNewTagResult>;
  /** 回收标签编辑器取消时未落库的新建空标签（避免点取消却已写入 DB 的残留） */
  onRecycleNewTags?: (tagIds: number[]) => Promise<void>;
  onToggleFavorite: (id: number) => Promise<void>;
  /** 批量收藏/取消（拖拽整组与批量工具条共用） */
  onSetFavorites?: (ids: number[], favorite: boolean) => Promise<void>;
  onAddItemToCabinet: (cabinetId: number, itemId: number) => Promise<void>;
  onAddItemsToCabinet: (cabinetId: number, itemIds: number[]) => Promise<void>;
  onRemoveItemFromCabinet: (cabinetId: number, itemId: number) => Promise<void>;
  onRemoveItemsFromCabinet: (cabinetId: number, itemIds: number[]) => Promise<void>;
  onClearCurrentFilter: (itemId: number) => Promise<void>;
  /** 批量清除当前筛选归类（整组拖拽落点用，单次 IPC/事务） */
  onClearCurrentFilters?: (itemIds: number[]) => Promise<void>;
  onRequestRemoveFromApp: (itemId: number, options?: { forceDialog?: boolean; preferDeleteFiles?: boolean }) => Promise<void>;
  /** 批量移除当前选中集（整组拖到移除区时调用；dragged ids 即选中集） */
  onRequestBatchRemoveFromApp?: () => Promise<void>;
  onUpdateThumbnail: (itemId: number, iconPath: string | null) => Promise<void>;
  selectedItemIds: number[];
  onSelectItems: (itemIds: number[]) => void;
  /** 整个对象库为空（非筛选导致的空） */
  libraryEmpty?: boolean;
  onClearFilters?: () => void;
  /** 空库引导的「添加文件/文件夹」入口，与顶栏添加按钮共用同一导入流程 */
  onAddItems?: (paths: string[]) => Promise<void>;
  /** 空白右键背景菜单的「刷新」入口（显式对账 + 图标重取） */
  onRefreshWorkspace?: () => Promise<void>;
}
