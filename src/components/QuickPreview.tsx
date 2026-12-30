import { useEffect, useState } from "react";
import { itemDisplayName, itemNameTitle } from "../lib/itemDisplay";
import { createPortal } from "react-dom";
import { Copy, FolderOpen, Link2, Play, ScanSearch, StickyNote, TriangleAlert, X } from "lucide-react";
import { useEscapeKey } from "../hooks/useEscapeKey";
import { useFocusTrap } from "../hooks/useFocusTrap";
import { ITEM_REBIND_REQUEST_EVENT, ITEM_REFRESH_EVENT } from "../hooks/useItems";
import { useItemVisual } from "../hooks/useItemVisual";
import { copyText } from "../lib/clipboard";
import * as db from "../lib/db";
import { pickRebindTarget } from "../lib/importDialogs";
import { cardOpenLabel, openMenuLabel } from "../lib/itemActionCopy";
import { getTypeLabel } from "../lib/itemUtils";
import { showToast } from "../lib/toast";
import { useAppStore } from "../stores/appStore";
import type { ItemWithTags } from "../types";
import { AudioPreviewBody } from "./preview/AudioPreviewBody";
import { FolderPreviewBody } from "./preview/FolderPreviewBody";
import { ImagePreviewBody } from "./preview/ImagePreviewBody";
import { PreviewPropertyList } from "./preview/PreviewPropertyList";
import { VideoPreviewBody } from "./preview/VideoPreviewBody";
import { toAssetUrl } from "./preview/previewFormat";

interface QuickPreviewProps {
  /** 预览对象（App 按 previewItemId 取齐；可能不在当前视图里） */
  item: ItemWithTags | undefined;
  /** 已确认对象不存在（取回结果为空）：自动关闭预览 */
  gone: boolean;
  onLaunch: (id: number) => void;
  onAddItems?: (paths: string[]) => Promise<void>;
}

export function QuickPreview({ item: loadedItem, gone, onLaunch, onAddItems }: QuickPreviewProps) {
  const previewItemId = useAppStore((state) => state.previewItemId);
  const setPreviewItemId = useAppStore((state) => state.setPreviewItemId);
  const setSelectedTagIds = useAppStore((state) => state.setSelectedTagIds);
  const noteEditorOpen = useAppStore((state) => state.noteEditorItemId !== null);
  const [rebinding, setRebinding] = useState(false);
  const item = previewItemId != null && loadedItem?.id === previewItemId ? loadedItem : null;
  // 备注弹窗叠在预览之上时交出焦点陷阱，避免两层陷阱争抢 Tab 焦点
  const trapRef = useFocusTrap<HTMLDivElement>({ active: item !== null && !noteEditorOpen });

  useEscapeKey(() => setPreviewItemId(null), item !== null);

  useEffect(() => {
    if (previewItemId == null) return;
    if (gone) setPreviewItemId(null);
  }, [gone, previewItemId, setPreviewItemId]);

  useEffect(() => {
    setRebinding(false);
  }, [previewItemId]);

  if (!item) return null;

  const isFolder = item.type === "folder";

  const handleRebind = () => {
    if (rebinding) return;
    setRebinding(true);
    void (async () => {
      try {
        let picked: string | null;
        try {
          picked = await pickRebindTarget(isFolder);
        } catch (e) {
          showToast(`无法打开选择框：${e instanceof Error ? e.message : String(e)}`, "error");
          return;
        }
        if (!picked) return;
        window.dispatchEvent(
          new CustomEvent(ITEM_REBIND_REQUEST_EVENT, { detail: { id: item.id, newPath: picked } }),
        );
      } finally {
        setRebinding(false);
      }
    })();
  };

  return createPortal(
    <div
      data-quick-preview=""
      data-workspace-overlay=""
      className="fixed inset-0 flex items-center justify-center px-3 py-4 sm:px-6 sm:py-8"
      style={{ zIndex: "var(--z-quick-preview)", backgroundColor: "var(--overlay-bg)" }}
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) setPreviewItemId(null);
      }}
    >
      <div
        ref={trapRef}
        role="dialog"
        aria-modal="true"
        aria-label="快速预览"
        className="modal-surface flex max-h-[88vh] w-full max-w-[920px] flex-col overflow-hidden"
        onMouseDown={(event) => event.stopPropagation()}
      >
        <header className="flex min-h-[68px] items-start justify-between gap-3 border-b border-[var(--line-hairline)] px-4 py-3 sm:px-5">
          <div className="flex min-w-0 items-start gap-3">
            <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-[var(--radius-md)] bg-[var(--accent-primary-bg)] text-[var(--accent-primary)]">
              <ScanSearch aria-hidden="true" size={18} strokeWidth={1.8} />
            </div>
            <div className="min-w-0">
              <p className="instrument-label">{getTypeLabel(item.type)}</p>
              <h2 className="mt-1 truncate text-base font-semibold text-[var(--text-primary)]" title={itemNameTitle(item)}>
                {itemDisplayName(item)}
              </h2>
              <div className="mt-1 flex min-w-0 items-center gap-1.5">
                <p className="data-readout min-w-0 flex-1 truncate text-[length:calc(13px*var(--ui-font-scale,1))] text-[var(--text-faint)]" title={item.path}>
                  {item.path}
                </p>
                {isFolder && (
                  <button
                    type="button"
                    className="icon-button shrink-0"
                    title="复制路径"
                    aria-label="复制路径"
                    onClick={() => void copyText(item.path, "已复制路径")}
                  >
                    <Copy aria-hidden="true" size={15} strokeWidth={1.8} />
                  </button>
                )}
              </div>
            </div>
          </div>
          <button type="button" className="icon-button shrink-0" title="关闭" aria-label="关闭预览" onClick={() => setPreviewItemId(null)}>
            <X aria-hidden="true" size={17} strokeWidth={1.8} />
          </button>
        </header>

        <div className={previewContentClassName(item)}>
          {item.is_missing ? (
            <div role="alert" className="flex items-start gap-3 rounded-[var(--radius-md)] border border-[color-mix(in_srgb,var(--color-warning)_28%,transparent)] bg-[var(--status-warning-bg)] p-4 text-sm text-[var(--color-warning-ink)]">
              <TriangleAlert aria-hidden="true" size={18} strokeWidth={1.8} className="mt-0.5 shrink-0" />
              <div>
                <p>项目已失效，无法预览当前文件。归类仍保留，文件恢复后会自动关联，也可直接重新绑定到新位置。</p>
                <div className="mt-3 flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    className="action-button action-button-primary disabled:opacity-45"
                    disabled={rebinding}
                    onClick={handleRebind}
                  >
                    <Link2 aria-hidden="true" size={15} strokeWidth={1.8} />
                    {rebinding ? "选择中…" : isFolder ? "重新绑定文件夹…" : "重新绑定文件…"}
                  </button>
                  <button
                    type="button"
                    className="action-button"
                    onClick={() => {
                      setPreviewItemId(null);
                      useAppStore.getState().setMissingReviewOpen(true);
                    }}
                  >
                    查看失效项目
                  </button>
                </div>
              </div>
            </div>
          ) : (
            <PreviewBody
              key={`${item.id}:${item.path}`}
              item={item}
              onAddItems={onAddItems}
              onTagSelect={(tagId) => {
                setSelectedTagIds([tagId]);
                setPreviewItemId(null);
              }}
            />
          )}
        </div>

        <footer className="flex flex-wrap items-center justify-between gap-3 px-4 py-3 sm:px-5">
          <div aria-label="备注" className="flex min-w-0 flex-1 items-center gap-2">
            <StickyNote aria-hidden="true" size={15} strokeWidth={1.8} className="shrink-0 text-[var(--text-faint)]" />
            <p className={`max-h-12 min-w-0 flex-1 overflow-y-auto whitespace-pre-wrap break-words text-[length:calc(13px*var(--ui-font-scale,1))] leading-5 ${item.note ? "text-[var(--text-secondary)]" : "text-[var(--text-faint)]"}`}>
              {item.note || "暂无备注"}
            </p>
            <button type="button" className="action-button min-h-8 shrink-0 px-2.5 text-xs" onClick={() => useAppStore.getState().setNoteEditorItemId(item.id)}>
              {item.note ? "编辑备注" : "添加备注"}
            </button>
          </div>
          <div className="flex shrink-0 items-center gap-2">
            <button type="button" className="action-button" onClick={() => void copyText(item.path, "已复制路径")}>
              <Copy aria-hidden="true" size={15} strokeWidth={1.8} />
              复制路径
            </button>
            <button
              type="button"
              className="action-button action-button-primary disabled:opacity-45"
              disabled={item.is_missing}
              title={item.is_missing ? "对象已失效，请先重新绑定或找回" : undefined}
              onClick={() => {
                if (item.is_missing) return;
                void Promise.resolve(onLaunch(item.id)).finally(() => setPreviewItemId(null));
              }}
            >
              {isFolder ? (
                <FolderOpen aria-hidden="true" size={15} strokeWidth={1.9} />
              ) : (
                <Play aria-hidden="true" size={15} strokeWidth={1.9} />
              )}
              {isFolder ? openMenuLabel("folder") : cardOpenLabel(item.type)}
            </button>
          </div>
        </footer>
      </div>
    </div>,
    document.body,
  );
}

function previewContentClassName(item: ItemWithTags): string {
  const base = "min-h-0 flex-1 bg-[var(--surface-recessed)]";
  if (item.is_missing) return `${base} overflow-auto px-4 py-4 sm:px-5`;
  if (item.type === "folder") return `${base} flex flex-col overflow-hidden`;
  if (item.type === "image" || item.type === "video") return `${base} overflow-auto`;
  return `${base} overflow-auto px-4 py-4 sm:px-5`;
}

function PreviewBody({
  item,
  onTagSelect,
  onAddItems,
}: {
  item: ItemWithTags;
  onTagSelect: (tagId: number) => void;
  onAddItems?: (paths: string[]) => Promise<void>;
}) {
  const iconPath = useItemVisual(item);
  const [info, setInfo] = useState<db.ObjectPreviewFileInfo | null>(null);
  const [audio, setAudio] = useState<db.AudioPreviewInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  useEffect(() => {
    let cancelled = false;
    setError(null);
    setInfo(null);
    setAudio(null);
    setLoading(true);

    void (async () => {
      try {
        const fileInfo = await db.getObjectFileInfo(item.path, item.id);
        if (cancelled) return;
        setInfo(fileInfo);
        if (fileInfo.path !== item.path) {
          window.dispatchEvent(new CustomEvent(ITEM_REFRESH_EVENT, { detail: { id: item.id } }));
        }
        if (item.type === "audio") {
          const preview = await db.getAudioPreview(fileInfo.path, item.id);
          if (!cancelled) setAudio(preview);
        }
      } catch (e) {
        if (!cancelled) {
          setError(e instanceof Error ? e.message : String(e));
          // 预览读文件失败时后端 resolve_path_db 可能已写入 is_missing=1，立即刷新同步失效卡与徽标
          window.dispatchEvent(new CustomEvent(ITEM_REFRESH_EVENT, { detail: { id: item.id } }));
        }
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();

    return () => {
      cancelled = true;
    };
  }, [item.id, item.path, item.type]);

  const effectiveItem =
    info && info.path !== item.path ? { ...item, path: info.path, name: info.name } : item;
  const bodyKey = `${effectiveItem.id}:${effectiveItem.path}`;

  const fill = effectiveItem.type === "folder";

  if (loading && !error) {
    return <PreviewSkeleton type={effectiveItem.type} />;
  }

  if (error && !info) {
    return (
      <div className="px-4 py-3 text-sm text-[var(--color-danger-ink)]">
        <p>{error}</p>
      </div>
    );
  }

  return (
    <div className={fill ? "flex min-h-0 flex-1 flex-col" : "space-y-4"}>
      {error && <p className="px-4 text-sm text-[var(--color-danger-ink)]">{error}</p>}
      {effectiveItem.type === "image" && (
        <ImagePreviewBody key={bodyKey} item={effectiveItem} info={info} onTagSelect={onTagSelect} />
      )}
      {effectiveItem.type === "audio" && (
        <AudioPreviewBody
          key={bodyKey}
          item={effectiveItem}
          info={info}
          audio={audio}
          coverFallbackUrl={toAssetUrl(iconPath)}
          onTagSelect={onTagSelect}
        />
      )}
      {effectiveItem.type === "video" && (
        <VideoPreviewBody
          key={bodyKey}
          item={effectiveItem}
          info={info}
          posterUrl={toAssetUrl(iconPath)}
          onTagSelect={onTagSelect}
        />
      )}
      {effectiveItem.type === "folder" && (
        <FolderPreviewBody
          key={bodyKey}
          item={effectiveItem}
          info={info}
          onTagSelect={onTagSelect}
          onAddItems={onAddItems}
        />
      )}
      {effectiveItem.type !== "image" && effectiveItem.type !== "audio" && effectiveItem.type !== "video" && effectiveItem.type !== "folder" && (
        <PreviewPropertyList item={effectiveItem} info={info} onTagSelect={onTagSelect} />
      )}
    </div>
  );
}

function PreviewSkeleton({ type }: { type: string }) {
  if (type === "image") {
    return <div className="preview-image-stage skeleton-block rounded-none" aria-busy="true" aria-label="加载预览" />;
  }
  if (type === "video") {
    return <div className="preview-video-stage skeleton-block rounded-none" aria-busy="true" aria-label="加载预览" />;
  }
  if (type === "folder") {
    return (
      <div className="flex min-h-0 flex-1 flex-col gap-2 px-4 py-3" aria-busy="true" aria-label="加载预览">
        <div className="skeleton-block h-4 w-48 rounded" />
        <div className="skeleton-block h-3 w-72 rounded" />
        <div className="skeleton-block min-h-0 flex-1 rounded-[var(--radius-md)]" />
      </div>
    );
  }
  return (
    <div className="space-y-4" aria-busy="true" aria-label="加载预览">
      <div className="skeleton-block h-24 rounded-[var(--radius-md)]" />
      <div className="space-y-2">
        <div className="skeleton-block h-3 w-24 rounded" />
        <div className="skeleton-block h-3 w-full rounded" />
        <div className="skeleton-block h-3 w-2/3 rounded" />
      </div>
    </div>
  );
}
