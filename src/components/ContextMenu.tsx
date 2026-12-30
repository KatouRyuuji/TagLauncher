import { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { open } from "@tauri-apps/plugin-dialog";
import {
  ChevronRight,
  AppWindow,
  Copy,
  Eye,
  Files,
  FolderInput,
  FolderMinus,
  FolderOpen,
  ImagePlus,
  ImageOff,
  Link2,
  PencilLine,
  Type as TypeIcon,
  Radar,
  Play,
  Star,
  StickyNote,
  Tags,
  Trash2,
  TriangleAlert,
  type LucideIcon,
} from "lucide-react";
import { useEscapeKey } from "../hooks/useEscapeKey";
import { useFocusTrap } from "../hooks/useFocusTrap";
import {
  BATCH_CABINET_ADD_EVENT,
  BATCH_CABINET_REMOVE_EVENT,
  FOLDER_WATCH_CHANGED_EVENT,
  ITEM_REBIND_REQUEST_EVENT,
  ITEM_REFRESH_EVENT,
  ITEMS_REFRESH_EVENT,
  SET_FAVORITES_EVENT,
} from "../hooks/useItems";
import { BATCH_REMOVE_REQUEST_EVENT } from "../hooks/useItemRemoval";
import { pickRebindTarget } from "../lib/importDialogs";
import { stepMenuIndex, formatPathCopy } from "../lib/itemQuery";
import {
  deleteFilesLabel,
  libraryRemoveLabel,
  openMenuLabel,
  parentDirectoryPath,
  revealFailedToast,
  revealMenuLabel,
} from "../lib/itemActionCopy";
import * as db from "../lib/db";
import { isMacPlatform } from "../lib/platform";
import { showToast } from "../lib/toast";
import { copyText } from "../lib/clipboard";
import { useOverlayGate } from "../lib/overlayGate";
import { useAppStore } from "../stores/appStore";
import { isUnderDir } from "../lib/cabinetBrowse";
import type { Cabinet, ItemWithTags } from "../types";
import type { ContextSelectionInfo } from "./ItemCard";
import { cabinetPathLabel } from "../lib/cabinetTree";

interface ContextMenuProps {
  item: ItemWithTags;
  cabinets: Cabinet[];
  currentCabinetId: number | null;
  currentCabinetName: string | null;
  /** 右击项属于当前多选集时非 null：删除/收藏/复制路径作用于整个选中集 */
  contextSelection?: ContextSelectionInfo | null;
  position: { x: number; y: number };
  onClose: () => void;
  onLaunch: () => void;
  onRemove: () => void;
  onRemoveFiles?: () => void;
  onEditTags: () => void;
  onToggleFavorite: () => void;
  onPreview?: () => void;
  onAddItemToCabinet: (cabinetId: number, itemId: number) => Promise<void>;
  onRemoveItemFromCabinet: (cabinetId: number, itemId: number) => Promise<void>;
  onUpdateThumbnail: (itemId: number, iconPath: string | null) => Promise<void>;
}

export function ContextMenu({
  item,
  cabinets,
  currentCabinetId,
  currentCabinetName,
  contextSelection,
  position,
  onClose,
  onLaunch,
  onRemove,
  onRemoveFiles,
  onEditTags,
  onToggleFavorite,
  onPreview,
  onAddItemToCabinet,
  onRemoveItemFromCabinet,
  onUpdateThumbnail,
}: ContextMenuProps) {
  useOverlayGate();
  // null = 监视状态尚未读回：此时不能断言「未监视」，菜单项显示读取中且不可点
  const [folderWatched, setFolderWatched] = useState<boolean | null>(null);
  // 关联柜内的文件夹：「打开」改为进入子目录（App.handleOpenItem），另给出在资源管理器中打开
  const entersLinkedFolder = useAppStore((state) => {
    const root = state.cabinets.find((cabinet) => cabinet.id === state.selectedCabinetId)?.folder_path;
    return !contextSelection && item.type === "folder" && !item.is_missing && !!root && isUnderDir(item.path, root);
  });
  // 二级菜单同时只开一个：文件柜 / 缩略图共用同一套定位、悬停延时与键盘机制
  const [openSubmenu, setOpenSubmenu] = useState<"cabinet" | "thumbnail" | null>(null);
  const showCabinetSub = openSubmenu === "cabinet";
  // 关联文件夹的文件柜成员由文件夹决定，不出现在「添加到文件柜」里
  const manualCabinets = cabinets.filter((cabinet) => !cabinet.folder_path);
  const showThumbnailSub = openSubmenu === "thumbnail";
  const [submenuToLeft, setSubmenuToLeft] = useState(false);
  const menuRef = useFocusTrap<HTMLDivElement>({ active: true });
  const cabinetTriggerRef = useRef<HTMLButtonElement>(null);
  const thumbnailTriggerRef = useRef<HTMLButtonElement>(null);
  const submenuRef = useRef<HTMLDivElement>(null);
  const thumbnailSubmenuRef = useRef<HTMLDivElement>(null);
  const submenuHideTimerRef = useRef<number | null>(null);
  const [style, setStyle] = useState<React.CSSProperties>({
    position: "fixed",
    left: position.x,
    top: position.y,
    zIndex: "var(--z-context-menu)",
  });
  const [submenuStyle, setSubmenuStyle] = useState<React.CSSProperties>({
    position: "fixed",
    left: -9999,
    top: -9999,
    zIndex: "var(--z-context-submenu)",
  });

  useEffect(() => {
    if (item.type !== "folder") return;
    let cancelled = false;
    setFolderWatched(null);
    void db.getFolderWatchStatus().then((status) => {
      if (!cancelled) setFolderWatched(status.watchedItemIds.includes(item.id));
    }).catch(() => {
      // 读不到状态时退回「未监视」让用户仍可开启；set_folder_watch 返回的是权威状态
      if (!cancelled) setFolderWatched(false);
    });
    return () => {
      cancelled = true;
    };
  }, [item.id, item.type]);

  const updateMenuPosition = useCallback(() => {
    const menuEl = menuRef.current;
    if (!menuEl) return;

    const gap = 8;
    const subMenuWidth = 220;
    const rect = menuEl.getBoundingClientRect();
    const nextLeft = Math.min(
      Math.max(gap, position.x),
      Math.max(gap, window.innerWidth - rect.width - gap),
    );
    const nextTop = Math.min(
      Math.max(gap, position.y),
      Math.max(gap, window.innerHeight - rect.height - gap),
    );

    setStyle({
      position: "fixed",
      left: nextLeft,
      top: nextTop,
      zIndex: "var(--z-context-menu)",
    });

    const rightSpace = window.innerWidth - (nextLeft + rect.width);
    const leftSpace = nextLeft - gap;
    setSubmenuToLeft(rightSpace < subMenuWidth + gap && leftSpace > rightSpace);
  }, [position.x, position.y]);

  const clearSubmenuHideTimer = useCallback(() => {
    if (submenuHideTimerRef.current !== null) {
      window.clearTimeout(submenuHideTimerRef.current);
      submenuHideTimerRef.current = null;
    }
  }, []);

  const openSubmenuNow = useCallback((kind: "cabinet" | "thumbnail") => {
    clearSubmenuHideTimer();
    setOpenSubmenu(kind);
  }, [clearSubmenuHideTimer]);

  // 悬停展开时：把 roving focus 从「打开」等项挪到父项，去掉错位焦点环。
  // 焦点已在子菜单内则不动（键盘 ArrowRight 已把焦点交给首项）。
  const focusTriggerFromMainMenu = useCallback((trigger: HTMLButtonElement | null, submenu: HTMLDivElement | null) => {
    if (!trigger) return;
    const active = document.activeElement;
    if (active instanceof Node && submenu?.contains(active)) return;
    if (active === trigger || (active instanceof Node && trigger.contains(active))) return;
    trigger.focus({ preventScroll: true });
  }, []);

  const scheduleCloseSubmenu = useCallback(() => {
    clearSubmenuHideTimer();
    submenuHideTimerRef.current = window.setTimeout(() => {
      setOpenSubmenu(null);
    }, 120);
  }, [clearSubmenuHideTimer]);

  const updateSubmenuPosition = useCallback((kind: "cabinet" | "thumbnail") => {
    const triggerEl = kind === "cabinet" ? cabinetTriggerRef.current : thumbnailTriggerRef.current;
    if (!triggerEl) return;

    const viewportGap = 8;
    // 与父项顶部对齐，横向重叠 3px，避免子菜单像掉在网格里的便利贴。
    const overlap = 3;
    const fallbackWidth = 220;
    const fallbackHeight = kind === "cabinet" ? Math.min(320, manualCabinets.length * 40 + 20) : 100;
    const rect = triggerEl.getBoundingClientRect();
    const panelEl = kind === "cabinet" ? submenuRef.current : thumbnailSubmenuRef.current;
    const panelWidth = panelEl?.offsetWidth ?? fallbackWidth;
    const panelHeight = panelEl?.offsetHeight ?? fallbackHeight;

    const placeLeft =
      rect.right - overlap + panelWidth > window.innerWidth - viewportGap &&
      rect.left + overlap - panelWidth >= viewportGap;

    const left = placeLeft
      ? Math.max(viewportGap, rect.left - panelWidth + overlap)
      : Math.min(window.innerWidth - panelWidth - viewportGap, rect.right - overlap);

    const top = Math.min(
      Math.max(viewportGap, rect.top),
      Math.max(viewportGap, window.innerHeight - panelHeight - viewportGap),
    );

    setSubmenuToLeft(placeLeft);
    setSubmenuStyle({
      position: "fixed",
      left,
      top,
      zIndex: "var(--z-context-submenu)",
    });
  }, [manualCabinets.length]);

  useEffect(() => {
    setStyle({
      position: "fixed",
      left: position.x,
      top: position.y,
      zIndex: "var(--z-context-menu)",
    });
    const id = window.requestAnimationFrame(updateMenuPosition);
    return () => window.cancelAnimationFrame(id);
  }, [position.x, position.y, updateMenuPosition]);

  // 子菜单开合/柜数量变化只做原地夹取，不先复位到原始鼠标坐标：贴底打开时复位
  // 会让主菜单下跳一帧、父项滑出光标 → 子菜单收起 → 再复位，形成循环闪烁（BUG-06）。
  useEffect(() => {
    const id = window.requestAnimationFrame(updateMenuPosition);
    return () => window.cancelAnimationFrame(id);
  }, [updateMenuPosition, openSubmenu, cabinets.length]);

  useEffect(() => {
    const handleResize = () => {
      updateMenuPosition();
    };
    window.addEventListener("resize", handleResize);
    return () => window.removeEventListener("resize", handleResize);
  }, [updateMenuPosition]);

  // 菜单内容挂载后仍可能变高（异步状态、字体/图标加载等），只在挂载时测一次会让底边越界（BUG-13）：
  // 尺寸变化即重新夹回视口。
  useEffect(() => {
    const menuEl = menuRef.current;
    if (!menuEl || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => updateMenuPosition());
    observer.observe(menuEl);
    return () => observer.disconnect();
  }, [menuRef, updateMenuPosition]);

  useEffect(() => {
    if (!openSubmenu) return;

    const handleViewportChange = () => {
      updateSubmenuPosition(openSubmenu);
    };
    const frameId = window.requestAnimationFrame(handleViewportChange);
    window.addEventListener("resize", handleViewportChange);
    window.addEventListener("scroll", handleViewportChange, true);

    return () => {
      window.cancelAnimationFrame(frameId);
      window.removeEventListener("resize", handleViewportChange);
      window.removeEventListener("scroll", handleViewportChange, true);
    };
  }, [openSubmenu, updateSubmenuPosition]);

  useEffect(() => () => clearSubmenuHideTimer(), [clearSubmenuHideTimer]);

  const openSubmenuRef = useRef(openSubmenu);
  // 写 ref 属于副作用，放 effect 内同步（渲染期写入在并发渲染被丢弃时会残留脏数据）
  useEffect(() => {
    openSubmenuRef.current = openSubmenu;
  }, [openSubmenu]);
  const focusSubmenuOnOpenRef = useRef(false);

  const handleEscape = useCallback(() => {
    const openKind = openSubmenuRef.current;
    if (openKind) {
      setOpenSubmenu(null);
      (openKind === "cabinet" ? cabinetTriggerRef : thumbnailTriggerRef).current?.focus();
      return;
    }
    onClose();
  }, [onClose]);

  useEscapeKey(handleEscape);

  // 菜单/子菜单内容溢出时给底缘渐隐提示（仅实际可滚且未到底时生效）
  useBottomScrollFade(menuRef, [item, contextSelection, cabinets.length]);
  useBottomScrollFade(submenuRef, [showCabinetSub, cabinets.length]);

  useEffect(() => {
    if (!openSubmenu || !focusSubmenuOnOpenRef.current) return;
    focusSubmenuOnOpenRef.current = false;
    const panel = openSubmenu === "cabinet" ? submenuRef.current : thumbnailSubmenuRef.current;
    panel?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
  }, [openSubmenu]);

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.altKey || event.ctrlKey || event.metaKey) return;

      const menu = menuRef.current;
      if (!menu) return;

      const openKind = openSubmenuRef.current;
      const submenu = openKind === "cabinet" ? submenuRef.current : openKind === "thumbnail" ? thumbnailSubmenuRef.current : null;
      const active = event.target instanceof HTMLElement ? event.target : null;
      const inSubmenu = Boolean(submenu && active && submenu.contains(active));
      const container = inSubmenu && submenu ? submenu : menu;

      if (event.key === "ArrowRight" && !inSubmenu) {
        const triggerEntry = (["cabinet", "thumbnail"] as const)
          .map((kind) => ({ kind, el: kind === "cabinet" ? cabinetTriggerRef.current : thumbnailTriggerRef.current }))
          .find(({ el }) => el !== null && (active === el || (active !== null && el.contains(active))));
        if (triggerEntry) {
          event.preventDefault();
          focusSubmenuOnOpenRef.current = true;
          openSubmenuNow(triggerEntry.kind);
          return;
        }
      }

      if (event.key === "ArrowLeft" && inSubmenu && openKind) {
        event.preventDefault();
        setOpenSubmenu(null);
        (openKind === "cabinet" ? cabinetTriggerRef : thumbnailTriggerRef).current?.focus();
        return;
      }

      const items = Array.from(container.querySelectorAll<HTMLElement>('[role="menuitem"]'));
      const current = items.findIndex((el) => el === active || (active !== null && el.contains(active)));
      const next = stepMenuIndex(items.length, current, event.key);
      if (next == null) return;
      event.preventDefault();
      items[next]?.focus();
    };

    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [openSubmenuNow]);

  const handleOpenFolder = async () => {
    try {
      if (item.type === "folder") {
        const parent = parentDirectoryPath(item.path);
        if (!parent) {
          showToast("已经在磁盘根目录，没有上一级", "info");
          return;
        }
        await db.openInExplorer(parent);
      } else {
        // 按 id 打开：后端会先按文件ID重定位到当前真实路径
        try {
          await db.openInExplorerById(item.id);
        } finally {
          // 后端可能已写入新路径与名称，或在找不到文件时标记失效：无论成败都刷新该对象
          window.dispatchEvent(new CustomEvent(ITEM_REFRESH_EVENT, { detail: { id: item.id } }));
        }
      }
    } catch (e) {
      const detail = e instanceof Error ? e.message : String(e);
      showToast(`${revealFailedToast(item.type)}：${detail}`, "error");
    } finally {
      onClose();
    }
  };

  const handleChangeThumbnail = async () => {
    onClose();
    let selected: string | string[] | null;
    try {
      selected = await open({
        multiple: false,
        filters: [
          {
            name: "图片",
            extensions: ["png", "jpg", "jpeg", "webp", "bmp", "gif", "ico", "svg", "tif", "tiff", "avif", "heic", "heif"],
          },
        ],
      });
    } catch (e) {
      showToast(`选择缩略图失败：${e instanceof Error ? e.message : String(e)}`, "error");
      return;
    }
    if (!selected || Array.isArray(selected)) return;
    // 更新图标失败时由 useItems.updateItemIcon 内部的 withErrorToast 统一提示，避免双 toast
    await onUpdateThumbnail(item.id, selected);
  };

  const handleRebindTarget = () => {
    onClose();
    void (async () => {
      let picked: string | null;
      try {
        picked = await pickRebindTarget(item.type === "folder");
      } catch (e) {
        showToast(`无法打开选择框：${e instanceof Error ? e.message : String(e)}`, "error");
        return;
      }
      if (!picked) return;
      window.dispatchEvent(
        new CustomEvent(ITEM_REBIND_REQUEST_EVENT, { detail: { id: item.id, newPath: picked } }),
      );
    })();
  };

  const handleClearThumbnail = async () => {
    await onUpdateThumbnail(item.id, null);
    onClose();
  };

  // 右击项属于当前多选集时，复制路径/收藏/删除作用于整个选中集；
  // 打开/预览/文件柜等保持单对象语义（对齐资源管理器）。
  // 多选时第一项文案写「打开 N 项」（§6.I），动作仍打开右击项。
  const multi = contextSelection ?? null;

  const handleCopyPaths = () => {
    if (multi?.onCopyPaths) {
      multi.onCopyPaths();
      onClose();
      return;
    }
    const payload = formatPathCopy(multi ? multi.paths : [item.path]);
    if (payload) void copyText(payload.text, payload.message);
    onClose();
  };

  // 「复制文件」：多选时作用于整个选中集（与复制路径一致）；后端按路径优先/身份自愈重定位，完成后刷新状态
  const handleCopyFiles = () => {
    const ids = multi ? multi.ids : [item.id];
    onClose();
    void db.copyItemsAsFiles(ids).then(
      ({ copied, missing }) => {
        const head = ids.length === 1 ? (isMacPlatform() ? "已复制文件，可粘贴到访达或聊天窗口" : "已复制文件，可粘贴到资源管理器或聊天窗口") : `已复制 ${copied} 个文件`;
        showToast(missing > 0 ? `${head}（${missing} 个已丢失，未复制）` : head, missing > 0 ? "warning" : "success");
      },
      (error) => showToast(`复制文件失败：${error instanceof Error ? error.message : String(error)}`, "error"),
    ).finally(() => {
      window.dispatchEvent(new CustomEvent(ITEMS_REFRESH_EVENT, { detail: { ids } }));
    });
  };

  const handleOpenWith = () => {
    onClose();
    void db.openWithDialog(item.id)
      .catch((error) => {
        showToast(`打开方式失败：${error instanceof Error ? error.message : String(error)}`, "error");
      })
      .finally(() => {
        window.dispatchEvent(new CustomEvent(ITEM_REFRESH_EVENT, { detail: { id: item.id } }));
      });
  };

  const handleToggleFavoriteClick = () => {
    if (multi?.onToggleFavorite) {
      multi.onToggleFavorite();
    } else if (multi) {
      // 多选统一置为目标态（有未收藏项则全部收藏，否则全部取消）：由 useItems 监听执行
      window.dispatchEvent(
        new CustomEvent(SET_FAVORITES_EVENT, {
          detail: { ids: multi.ids, favorite: multi.favoriteTarget },
        }),
      );
    } else {
      onToggleFavorite();
    }
    onClose();
  };

  const handleRemoveClick = () => {
    if (multi) {
      // 删除整个选中集：事件由 useItemRemoval 监听，走同一套批量移除确认流
      window.dispatchEvent(new Event(BATCH_REMOVE_REQUEST_EVENT));
    } else {
      onRemove();
    }
    onClose();
  };

  const handleRemoveFilesClick = () => {
    if (multi) {
      window.dispatchEvent(new CustomEvent(BATCH_REMOVE_REQUEST_EVENT, { detail: { deleteFiles: true } }));
    } else {
      onRemoveFiles?.();
    }
    onClose();
  };

  // 通过 Portal 渲染到 body：彻底免疫祖先的 transform / will-change / overflow，
  // 保证 position:fixed 始终相对视口定位（虚拟化列表内右键也精准跟随鼠标）。
  return createPortal(
    <>
      <div
        data-context-menu=""
        data-workspace-overlay=""
        className="fixed inset-0"
        style={{ zIndex: "var(--z-context-overlay)" }}
        onClick={onClose}
        onContextMenu={(event) => {
          event.preventDefault();
          const x = event.clientX;
          const y = event.clientY;
          onClose();
          // 遮罩关掉后把右键转发给下层对象，才能直接在另一项上打开新菜单。
          requestAnimationFrame(() => {
            const under = document.elementFromPoint(x, y);
            if (!(under instanceof Element) || under.closest("[data-context-menu]")) return;
            under.dispatchEvent(
              new MouseEvent("contextmenu", {
                bubbles: true,
                cancelable: true,
                clientX: x,
                clientY: y,
                button: 2,
              }),
            );
          });
        }}
      />

      <div
        ref={menuRef}
        data-context-menu=""
        role="menu"
        // 菜单键 / Shift+F10 打开菜单后，原生 contextmenu 以已聚焦的菜单项为目标，经 portal 冒泡到
        // 对象卡片与 SelectionCanvas，会被当作空白区右键再叠开背景菜单（BUG-10）：菜单内部自行吞掉。
        onContextMenu={(event) => {
          event.preventDefault();
          event.stopPropagation();
        }}
        style={{ ...style, boxShadow: "var(--shadow-dropdown)" }}
        className="modal-surface w-[220px] max-h-[72vh] max-w-[72vw] overflow-y-auto p-1.5"
      >
        <MenuGroupLabel>操作</MenuGroupLabel>
        <MenuItem
          icon={item.type === "folder" ? FolderOpen : Play}
          label={entersLinkedFolder ? "进入此文件夹" : openMenuLabel(item.type, multi ? multi.ids.length : 1)}
          onClick={() => { onLaunch(); onClose(); }}
        />
        {entersLinkedFolder && (
          <MenuItem
            icon={FolderOpen}
            label={isMacPlatform() ? "在访达中打开" : "在资源管理器中打开"}
            onClick={() => {
              onClose();
              void db.openInExplorer(item.path).catch((error) => {
                showToast(`打开失败：${error instanceof Error ? error.message : String(error)}`, "error");
              });
            }}
          />
        )}
        {/* 快速预览与单对象路径/监视操作只服务单个对象：多选语义下隐藏 */}
        {onPreview && !multi && <MenuItem icon={Eye} label="快速预览" onClick={() => { onPreview(); onClose(); }} />}
        {!multi && <MenuItem icon={FolderOpen} label={revealMenuLabel(item.type)} onClick={() => void handleOpenFolder()} />}
        {!multi && item.type === "folder" && !item.is_missing && (
          <MenuItem
            icon={Radar}
            label={folderWatched == null ? "正在读取监视状态…" : folderWatched ? "停止监视此文件夹" : "监视此文件夹"}
            checked={folderWatched === true}
            disabled={folderWatched == null}
            onClick={async () => {
              if (folderWatched == null) return;
              try {
                const next = await db.setFolderWatch(item.id, !folderWatched);
                const watched = next.watchedItemIds.includes(item.id);
                setFolderWatched(watched);
                window.dispatchEvent(new Event(FOLDER_WATCH_CHANGED_EVENT));
                if (watched && !next.masterEnabled) {
                  showToast("已标记监视（监视总闸已暂停，开启后生效）", "warning");
                } else {
                  showToast(
                    watched
                      ? "已打开监视：此目录里新出现的文件会入库"
                      : "已停止监视，已入库对象保留",
                    "success",
                  );
                }
              } catch (error) {
                showToast(`设置监视失败：${error instanceof Error ? error.message : String(error)}`, "error");
              } finally {
                onClose();
              }
            }}
          />
        )}
        {item.is_missing && (
          <MenuItem
            icon={TriangleAlert}
            label="查看失效项目"
            onClick={() => {
              useAppStore.getState().setMissingReviewOpen(true);
              onClose();
            }}
          />
        )}
        {!multi && item.is_missing && (
          <MenuItem
            icon={Link2}
            label={item.type === "folder" ? "重新绑定文件夹…" : "重新绑定文件…"}
            onClick={handleRebindTarget}
          />
        )}
        {!multi && item.type !== "folder" && !item.is_missing && (
          <MenuItem icon={AppWindow} label="打开方式…" onClick={handleOpenWith} />
        )}
        <MenuItem
          icon={Files}
          label={multi ? `复制 ${multi.ids.length} 个文件` : "复制文件"}
          disabled={!multi && item.is_missing}
          onClick={handleCopyFiles}
        />
        <MenuItem
          icon={Copy}
          label={multi ? `复制 ${multi.ids.length} 条路径` : "复制路径"}
          onClick={handleCopyPaths}
        />
        <MenuDivider />

        <MenuGroupLabel>收藏与整理</MenuGroupLabel>
        <MenuItem
          icon={Star}
          label={
            multi
              ? multi.favoriteTarget
                ? `收藏 ${multi.ids.length} 个项目`
                : `取消收藏 ${multi.ids.length} 个项目`
              : item.is_favorite
              ? "取消收藏"
              : "加入收藏"
          }
          onClick={handleToggleFavoriteClick}
          accent={(multi ? !multi.favoriteTarget : item.is_favorite) ? "favorite" : undefined}
        />
        <MenuItem
          icon={Tags}
          label={multi ? "加入标签" : "管理标签"}
          onClick={() => {
            if (multi) {
              onClose();
              useAppStore.getState().setBatchAddTagOpen(true);
              return;
            }
            onEditTags();
            onClose();
          }}
        />
        {!multi && (
          <MenuItem
            icon={StickyNote}
            label="编辑备注…"
            onClick={() => {
              useAppStore.getState().setNoteEditorItemId(item.id);
              onClose();
            }}
          />
        )}
        {!multi && (
          <MenuItem
            icon={TypeIcon}
            label="设置显示别名…"
            onClick={() => {
              useAppStore.getState().setAliasEditorItemId(item.id);
              onClose();
            }}
          />
        )}
        {!multi && !item.is_missing && (
          <MenuItem
            icon={PencilLine}
            label="重命名…"
            onClick={() => {
              useAppStore.getState().setRenameItemId(item.id);
              onClose();
            }}
          />
        )}
        {!multi && !item.is_missing && (
          <MenuItem
            icon={Link2}
            label={item.type === "folder" ? "重新绑定文件夹…" : "重新绑定文件…"}
            onClick={handleRebindTarget}
          />
        )}
        {/* 缩略图仅作用于单个对象，多选时隐藏 */}
        {!multi && (
          <div
            onMouseEnter={() => {
              openSubmenuNow("thumbnail");
              focusTriggerFromMainMenu(thumbnailTriggerRef.current, thumbnailSubmenuRef.current);
            }}
            onMouseLeave={scheduleCloseSubmenu}
          >
            <button
              ref={thumbnailTriggerRef}
              type="button"
              role="menuitem"
              aria-haspopup="menu"
              aria-expanded={showThumbnailSub}
              onClick={(event) => {
                // 鼠标靠 hover 已展开子菜单，点击保持展开即可；
                // 键盘 Enter/Space（event.detail === 0）打开子菜单并把焦点移入首项。
                if (event.detail === 0) focusSubmenuOnOpenRef.current = true;
                openSubmenuNow("thumbnail");
              }}
              className={`flex min-h-9 w-full items-center gap-2.5 rounded-[var(--radius-sm)] px-2.5 py-2 text-left text-sm ${
                showThumbnailSub
                  ? "bg-[var(--accent-primary-bg)] text-[var(--text-primary)]"
                  : "text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
              }`}
            >
              <ImagePlus aria-hidden="true" size={15} strokeWidth={1.8} className="shrink-0 text-[var(--text-faint)]" />
              <span className="min-w-0 flex-1">缩略图</span>
              <ChevronRight aria-hidden="true" size={15} strokeWidth={1.8} className={`shrink-0 text-[var(--text-faint)] transition-transform ${submenuToLeft ? "rotate-180" : ""}`} />
            </button>
          </div>
        )}

        {(manualCabinets.length > 0 || currentCabinetId !== null) && (
          <>
            <MenuDivider />
            <MenuGroupLabel>文件柜</MenuGroupLabel>
          </>
        )}

        {manualCabinets.length > 0 && (
          <div
            onMouseEnter={() => {
              openSubmenuNow("cabinet");
              focusTriggerFromMainMenu(cabinetTriggerRef.current, submenuRef.current);
            }}
            onMouseLeave={scheduleCloseSubmenu}
          >
            <button
              ref={cabinetTriggerRef}
              type="button"
              role="menuitem"
              aria-haspopup="menu"
              aria-expanded={showCabinetSub}
              onClick={(event) => {
                // 鼠标靠 hover 已展开子菜单，点击保持展开即可；
                // 键盘 Enter/Space（event.detail === 0）打开子菜单并把焦点移入首项。
                if (event.detail === 0) focusSubmenuOnOpenRef.current = true;
                openSubmenuNow("cabinet");
              }}
              className={`flex min-h-9 w-full items-center gap-2.5 rounded-[var(--radius-sm)] px-2.5 py-2 text-left text-sm ${
                showCabinetSub
                  ? "bg-[var(--accent-primary-bg)] text-[var(--text-primary)]"
                  : "text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
              }`}
            >
              <FolderInput aria-hidden="true" size={15} strokeWidth={1.8} className="shrink-0 text-[var(--text-faint)]" />
              <span className="min-w-0 flex-1">{multi ? `将 ${multi.ids.length} 项添加到文件柜` : "添加到文件柜"}</span>
              <ChevronRight aria-hidden="true" size={15} strokeWidth={1.8} className={`shrink-0 text-[var(--text-faint)] transition-transform ${submenuToLeft ? "rotate-180" : ""}`} />
            </button>
          </div>
        )}

        {currentCabinetId !== null && (
          <MenuItem
            icon={FolderMinus}
            label={
              multi
                ? currentCabinetName
                  ? `移出 ${multi.ids.length} 项 · ${currentCabinetName}`
                  : `将 ${multi.ids.length} 项移出当前文件柜`
                : currentCabinetName
                ? `移出文件柜 · ${currentCabinetName}`
                : "移出当前文件柜"
            }
            onClick={async () => {
              if (multi) {
                window.dispatchEvent(
                  new CustomEvent(BATCH_CABINET_REMOVE_EVENT, {
                    detail: { cabinetId: currentCabinetId, itemIds: multi.ids },
                  }),
                );
                onClose();
                return;
              }
              await onRemoveItemFromCabinet(currentCabinetId, item.id);
              onClose();
            }}
            accent="warning"
          />
        )}

        <MenuDivider />
        <MenuGroupLabel>危险操作</MenuGroupLabel>
        <MenuItem
          icon={Trash2}
          label={libraryRemoveLabel(multi ? multi.ids.length : 1)}
          onClick={handleRemoveClick}
          accent="danger"
        />
        <MenuItem
          icon={Trash2}
          label={deleteFilesLabel(multi ? multi.ids.length : 1)}
          onClick={handleRemoveFilesClick}
          accent="danger"
        />
      </div>

      {showCabinetSub && (
        <div
          ref={submenuRef}
          role="menu"
          onContextMenu={(event) => { event.preventDefault(); event.stopPropagation(); }}
          style={{ ...submenuStyle, boxShadow: "var(--shadow-dropdown)" }}
          onMouseEnter={() => openSubmenuNow("cabinet")}
          onMouseLeave={scheduleCloseSubmenu}
          className="modal-surface w-[220px] max-h-[60vh] max-w-[72vw] overflow-y-auto p-1.5"
        >
          {manualCabinets.map((cabinet) => (
            <button
              key={cabinet.id}
              type="button"
              role="menuitem"
              onClick={async () => {
                if (multi) {
                  window.dispatchEvent(
                    new CustomEvent(BATCH_CABINET_ADD_EVENT, {
                      detail: { cabinetId: cabinet.id, itemIds: multi.ids, cabinetName: cabinet.name },
                    }),
                  );
                  onClose();
                  return;
                }
                try {
                  await onAddItemToCabinet(cabinet.id, item.id);
                  showToast(`已加入文件柜「${cabinet.name}」`, "success");
                  onClose();
                } catch {
                  // 失败提示已由 withErrorToast 统一弹出；菜单保持打开便于重试
                }
              }}
              className="flex min-h-9 w-full items-center gap-2.5 rounded-[var(--radius-sm)] px-2.5 py-2 text-left text-sm text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            >
              <span className="h-3 w-3 shrink-0 rounded-[4px]" style={{ backgroundColor: cabinet.color }} />
              <span className="truncate">{cabinetPathLabel(cabinets, cabinet.id)}</span>
            </button>
          ))}
        </div>
      )}

      {!multi && showThumbnailSub && (
        <div
          ref={thumbnailSubmenuRef}
          role="menu"
          onContextMenu={(event) => { event.preventDefault(); event.stopPropagation(); }}
          style={{ ...submenuStyle, boxShadow: "var(--shadow-dropdown)" }}
          onMouseEnter={() => openSubmenuNow("thumbnail")}
          onMouseLeave={scheduleCloseSubmenu}
          className="modal-surface w-[200px] max-h-[60vh] max-w-[72vw] overflow-y-auto p-1.5"
        >
          <MenuItem icon={ImagePlus} label={item.icon_path ? "更换缩略图" : "设置缩略图"} onClick={() => void handleChangeThumbnail()} />
          {item.icon_path && <MenuItem icon={ImageOff} label="清除缩略图" onClick={() => void handleClearThumbnail()} />}
        </div>
      )}
    </>,
    document.body,
  );
}

/**
 * 纵向滚动容器的底缘渐隐提示"下面还有内容"：仅在内容溢出（scrollHeight > clientHeight）
 * 且未滚到底时挂 menu-scroll-more 类。与 SearchBar 筛选区的 filter-scroll-more 同一思路（横向→纵向）。
 * 依赖由调用方按内容变化点给出（组件不按打开关闭重建，内容行数变化需触发重估）。
 */
function useBottomScrollFade(ref: React.RefObject<HTMLElement | null>, deps: React.DependencyList): void {
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const update = () => {
      const canScroll = el.scrollHeight > el.clientHeight + 1;
      const atEnd = el.scrollTop + el.clientHeight >= el.scrollHeight - 1;
      el.classList.toggle("menu-scroll-more", canScroll && !atEnd);
    };
    update();
    el.addEventListener("scroll", update, { passive: true });
    const observer = new ResizeObserver(update);
    observer.observe(el);
    return () => {
      observer.disconnect();
      el.removeEventListener("scroll", update);
    };
  }, deps);
}

export function MenuItem({
  icon: Icon,
  label,
  onClick,
  accent,
  checked,
  disabled,
}: {
  icon: LucideIcon;
  label: string;
  onClick: () => void | Promise<void>;
  accent?: "danger" | "warning" | "favorite";
  checked?: boolean;
  /** 用 aria-disabled 而非原生 disabled：仍可被键盘循环聚焦，只是不响应激活 */
  disabled?: boolean;
}) {
  const accentMap = {
    danger: {
      color: "var(--color-danger-ink)",
      hoverBg: "var(--color-danger-bg)",
    },
    warning: {
      color: "var(--color-warning-ink)",
      hoverBg: "var(--status-warning-bg)",
    },
    favorite: {
      color: "color-mix(in srgb, var(--text-primary) 72%, var(--color-favorite))",
      hoverBg: "color-mix(in srgb, var(--color-favorite) 14%, transparent)",
    },
  } as const;

  const accentStyle = accent ? accentMap[accent] : null;

  return (
    <button
      type="button"
      role="menuitem"
      aria-checked={checked}
      aria-disabled={disabled || undefined}
      // 菜单动作多为 async（启动/缩略图/文件柜操作），其底层链路（withErrorToast）
      // 已统一 toast 反馈；这里吞掉 rejection 避免未处理拒绝噪音（Promise.resolve 兼容同步返回）。
      onClick={() => {
        if (disabled) return;
        void Promise.resolve(onClick()).catch(() => {});
      }}
      className="flex min-h-9 w-full items-center gap-2.5 rounded-[var(--radius-sm)] px-2.5 py-2 text-left text-sm hover:text-[var(--text-primary)]"
      style={{
        color: disabled ? "var(--text-faint)" : accentStyle?.color ?? "var(--text-secondary)",
        cursor: disabled ? "default" : undefined,
      }}
      onMouseEnter={(event) => {
        if (disabled) return;
        event.currentTarget.style.backgroundColor = accentStyle?.hoverBg ?? "var(--bg-hover)";
      }}
      onMouseLeave={(event) => {
        event.currentTarget.style.backgroundColor = "";
      }}
    >
      <Icon aria-hidden="true" size={15} strokeWidth={1.8} className="shrink-0 opacity-80" />
      <span className="min-w-0 flex-1 truncate">{label}</span>
      {checked ? <span className="text-[length:calc(13px*var(--ui-font-scale,1))] text-[var(--text-muted)]" aria-hidden="true">✓</span> : null}
    </button>
  );
}

function MenuDivider() {
  return <div role="separator" className="my-1 h-px bg-[var(--border-subtle)]" />;
}

/**
 * 分组标题：仅视觉分组，不参与键盘导航（键盘循环只查 [role="menuitem"]），
 * aria-hidden 避免读屏把标题当可操作项播报。
 */
function MenuGroupLabel({ children }: { children: string }) {
  return (
    <div
      aria-hidden="true"
      className="instrument-label select-none px-2.5 pb-1 pt-1.5"
    >
      {children}
    </div>
  );
}
