import { useState, type CSSProperties } from "react";
import { createPortal } from "react-dom";
import { open as dialogOpen } from "@tauri-apps/plugin-dialog";
import { useMods } from "../hooks/useMods";
import { useEscapeKey } from "../hooks/useEscapeKey";
import { useFocusTrap } from "../hooks/useFocusTrap";
import { reloadModRuntime } from "../lib/modRuntime";
import { importMod, exportMod } from "../lib/db";
import { showToast } from "../lib/toast";
import type { ModPermission } from "../types/mod";
import { DialogHeader } from "./DialogHeader";

const PERMISSION_META: Record<ModPermission, { label: string; color: string }> = {
  "items:read": { label: "读取项目", color: "var(--accent-primary)" },
  "items:write": { label: "修改项目", color: "var(--color-warning)" },
  "tags:read": { label: "读取标签", color: "var(--accent-primary)" },
  "tags:write": { label: "修改标签", color: "var(--color-warning)" },
  "cabinets:read": { label: "读取文件柜", color: "var(--accent-primary)" },
  "cabinets:write": { label: "修改文件柜", color: "var(--color-warning)" },
  launch: { label: "启动项目", color: "var(--color-warning)" },
  storage: { label: "本地存储", color: "var(--color-success)" },
  data: { label: "数据存储", color: "var(--color-success)" },
  dom: { label: "DOM 访问", color: "var(--color-danger)" },
  theme: { label: "主题读写", color: "var(--color-success)" },
  "fs:read": { label: "文件读取", color: "var(--accent-primary)" },
  "fs:write": { label: "文件写入", color: "var(--color-warning)" },
  net: { label: "网络访问", color: "var(--color-danger)" },
  "events:emit": { label: "事件发送", color: "var(--accent-primary)" },
  "events:receive": { label: "事件接收", color: "var(--accent-primary)" },
  "objects:preview": { label: "对象预览", color: "var(--accent-primary)" },
};

export function ModManagerPanel() {
  const { mods, enableMod, disableMod, uninstallMod, refresh } = useMods();
  const [confirmJsMod, setConfirmJsMod] = useState<string | null>(null);
  const [confirmUninstallMod, setConfirmUninstallMod] = useState<string | null>(null);
  const [confirmBusy, setConfirmBusy] = useState(false);
  const [reloading, setReloading] = useState<string | null>(null);
  // 确认弹窗可访问性：焦点陷阱 + 栈式 Esc（后注册于 SettingsPanel，Esc 只关确认框不关设置）
  // 启用脚本/卸载两个确认框互斥（不会同时打开），共用同一套 trap/Esc
  const anyConfirmOpen = confirmJsMod !== null || confirmUninstallMod !== null;
  const confirmTrapRef = useFocusTrap<HTMLDivElement>({ active: anyConfirmOpen });
  useEscapeKey(() => {
    if (confirmBusy) return;
    setConfirmJsMod(null);
    setConfirmUninstallMod(null);
  }, anyConfirmOpen);

  const handleToggle = async (modId: string, modType: string, currentlyEnabled: boolean) => {
    if (currentlyEnabled) {
      await disableMod(modId);
      return;
    }
    if (modType === "css+js") {
      setConfirmJsMod(modId);
      return;
    }
    await enableMod(modId);
  };

  const handleConfirmEnable = async () => {
    if (!confirmJsMod || confirmBusy) return;
    setConfirmBusy(true);
    try { await enableMod(confirmJsMod); setConfirmJsMod(null); }
    finally { setConfirmBusy(false); }
  };

  const handleConfirmUninstall = async () => {
    if (!confirmUninstallMod || confirmBusy) return;
    setConfirmBusy(true);
    try { await uninstallMod(confirmUninstallMod); setConfirmUninstallMod(null); }
    finally { setConfirmBusy(false); }
  };

  // useMods 的 enable/disable 内部已 toast 并刷新列表，这里只吞掉 rejection 避免未处理拒绝噪音
  const runQuietly = (action: () => Promise<void>) => {
    void action().catch(() => {});
  };
  const handleReload = async (modId: string) => {
    setReloading(modId);
    try {
      const mod = mods.find((item) => item.id === modId);
      if (!mod) return;
      if (mod.is_compatible === false) {
        showToast(
          `Mod "${mod.name}" 不兼容当前版本，已拒绝加载：${mod.incompatible_reason ?? "版本不满足"}`,
          "error",
        );
        return;
      }
      // css 与 css+js 统一走 reload（先清理旧注入再重建）：
      // 纯 css 走 enableModRuntime 会被幂等守卫跳过，热重载成为空操作
      await reloadModRuntime(mod);
    } catch {
      // 失败提示已由 modRuntime 统一 toast，这里只吞掉 rejection 避免未处理拒绝噪音
    } finally {
      setReloading(null);
    }
  };

  const handleImport = async () => {
    try {
      const selected = await dialogOpen({
        title: "选择要导入的 Mod 文件夹",
        directory: true,
        multiple: false,
      });
      if (typeof selected !== "string") return;
      await importMod(selected);
      await refresh();
      showToast("Mod 导入成功", "success");
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      showToast(`Mod 导入失败：${msg}`, "error");
    }
  };

  const handleExport = async (modId: string) => {
    try {
      const selected = await dialogOpen({
        title: "选择导出目标文件夹",
        directory: true,
        multiple: false,
      });
      if (typeof selected !== "string") return;
      const targetPath = await exportMod(modId, selected);
      showToast(`Mod 已导出到 ${targetPath}`, "success");
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      showToast(`Mod 导出失败：${msg}`, "error");
    }
  };

  if (mods.length === 0) {
    return (
      <div className="space-y-4">
        <div className="flex flex-wrap items-start justify-between gap-4">
          <div>
            <h3 className="text-lg font-semibold text-[var(--text-primary)]">扩展</h3>
            <p className="mt-1 text-sm text-[var(--text-muted)]">安装主题与脚本扩展包，扩展界面与工作流能力</p>
          </div>
          <button
            type="button"
            onClick={() => void handleImport()}
            className="action-button action-button-primary min-h-9 px-4 text-xs"
          >
            导入 Mod
          </button>
        </div>
        <div className="rounded-[var(--radius-lg)] border border-dashed border-[var(--border-default)] bg-[var(--bg-surface)] px-5 py-8 text-center">
          <p className="text-sm font-medium text-[var(--text-primary)]">暂无已安装的扩展</p>
          <p className="mt-1 text-xs leading-6 text-[var(--text-faint)]">
            点击右上角导入，或将 mod 文件夹放入数据目录的 <code className="rounded bg-[var(--bg-hover)] px-1.5 py-0.5">mods/</code> 中。
          </p>
        </div>
      </div>
    );
  }

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h3 className="text-lg font-semibold text-[var(--text-primary)]">扩展</h3>
          <p className="mt-1 text-sm text-[var(--text-muted)]">安装主题与脚本扩展包，扩展界面与工作流能力</p>
        </div>
        <button
          type="button"
          onClick={() => void handleImport()}
          className="action-button action-button-primary min-h-9 shrink-0 px-4 text-xs"
        >
          导入 Mod
        </button>
      </div>
      {mods.map((mod) => {
        const permissions = (mod.permissions ?? []) as ModPermission[];
        const canReload = mod.type === "css" || mod.type === "css+js";

        return (
          <div
            key={mod.id}
            className="surface-card-soft p-4"
            style={{
              borderColor: mod.enabled
                ? "color-mix(in srgb, var(--accent-primary) 30%, transparent)"
                : "var(--border-subtle)",
            }}
          >
            <div className="flex flex-wrap items-start justify-between gap-3">
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="text-base font-semibold text-[var(--text-primary)]">{mod.name}</span>
                  <TypeBadge type={mod.type} />
                  {mod.enabled ? (
                    <span className="rounded-[var(--radius-full)] bg-[var(--status-success-bg)] px-2 py-1 text-[length:calc(13px*var(--ui-font-scale,1))] font-semibold text-[var(--color-success-ink)]">
                      已启用
                    </span>
                  ) : (
                    <span className="rounded-[var(--radius-full)] bg-[var(--bg-hover)] px-2.5 py-1 text-[length:calc(13px*var(--ui-font-scale,1))] font-semibold text-[var(--text-muted)]">
                      已禁用
                    </span>
                  )}
                  {mod.is_compatible === false && (
                    <span
                      title={mod.incompatible_reason ?? "与当前应用版本不兼容"}
                      className="rounded-[var(--radius-full)] bg-[var(--color-danger-bg)] px-2 py-1 text-[length:calc(13px*var(--ui-font-scale,1))] font-semibold text-[var(--color-danger-ink)]"
                    >
                      不兼容
                    </span>
                  )}
                </div>
                <p className="mt-1 text-xs text-[var(--text-secondary)]">
                  v{mod.version} · {mod.author}
                  {mod.api_version ? ` · API ${mod.api_version}` : ""}
                </p>
                {mod.is_compatible === false && mod.incompatible_reason && (
                  <p className="mt-1 text-xs text-[var(--color-danger-ink)]">{mod.incompatible_reason}</p>
                )}
                <p className="mt-3 text-sm leading-6 text-[var(--text-secondary)]">{mod.description}</p>
              </div>

              <div className="flex items-center gap-2">
                {canReload && mod.enabled && (
                  <button
                    type="button"
                    onClick={() => void handleReload(mod.id)}
                    disabled={reloading === mod.id}
                    className="action-button min-h-[36px] px-3 text-xs"
                  >
                    {reloading === mod.id ? "重载中..." : "热重载"}
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => void handleExport(mod.id)}
                  className="action-button min-h-[36px] px-3 text-xs"
                >
                  导出
                </button>
                <button
                  type="button"
                  onClick={() => runQuietly(() => handleToggle(mod.id, mod.type, mod.enabled))}
                  className="action-button min-h-[36px] px-3 text-xs"
                  style={mod.enabled ? {
                    color: "var(--color-danger-ink)",
                    backgroundColor: "var(--color-danger-bg)",
                  } : {
                    color: "var(--accent-primary-ink)",
                    backgroundColor: "var(--accent-primary-bg)",
                  }}
                >
                  {mod.enabled ? "禁用" : "启用"}
                </button>
                <button
                  type="button"
                  onClick={() => setConfirmUninstallMod(mod.id)}
                  className="action-button min-h-[36px] px-3 text-xs"
                  style={{
                    color: "var(--color-danger-ink)",
                    backgroundColor: "var(--color-danger-bg)",
                  }}
                >
                  卸载
                </button>
              </div>
            </div>

            {/* 权限行恒在：无权限也明示，卡片高度对齐、职责一眼可辨 */}
            <div className="mt-4 flex flex-wrap gap-2">
              {permissions.length === 0 ? (
                <span
                  className="tag-pill px-2.5 py-1 text-[length:calc(13px*var(--ui-font-scale,1))]"
                  style={{ "--tag-color": "var(--text-faint)" } as CSSProperties}
                >
                  无特殊权限
                </span>
              ) : (
                permissions.map((permission) => {
                  const meta = PERMISSION_META[permission] ?? { label: permission, color: "var(--text-muted)" };
                  return (
                    <span
                      key={permission}
                      className="tag-pill px-2.5 py-1 text-[length:calc(13px*var(--ui-font-scale,1))]"
                      style={{ "--tag-color": meta.color } as CSSProperties}
                    >
                      {meta.label}
                    </span>
                  );
                })
              )}
            </div>
          </div>
        );
      })}

      {confirmJsMod && (() => {
        const mod = mods.find((item) => item.id === confirmJsMod);
        const permissions = (mod?.permissions ?? []) as ModPermission[];
        const hasDangerPermission = permissions.includes("dom");

        return createPortal(
          <>
            <div
              data-workspace-overlay=""
              className="fixed inset-0"
              style={{ backgroundColor: "var(--overlay-bg)", zIndex: "var(--z-mod-confirm-overlay)" }}
              onClick={() => { if (!confirmBusy) setConfirmJsMod(null); }}
            />
            <div
              className="fixed inset-0 flex items-center justify-center p-4 pointer-events-none"
              style={{ zIndex: "var(--z-mod-confirm-panel)" }}
            >
              <div
                ref={confirmTrapRef}
                role="dialog"
                aria-modal="true"
                aria-label="启用脚本扩展"
                className="modal-surface dialog-panel pointer-events-auto w-[480px] max-w-[92vw]"
              >
                <DialogHeader title="启用脚本扩展" onClose={() => setConfirmJsMod(null)} disabled={confirmBusy} />
                <div className="dialog-body">
                <p className="text-sm leading-7 text-[var(--text-secondary)]">
                  此扩展包含 JavaScript 代码，启用后将以应用的完全权限在本机运行（可读写你的数据、访问网络、调用系统能力）。
                  请仅在信任来源时启用。
                </p>

                {permissions.length > 0 && (
                  <div className="mt-5 rounded-[var(--radius-md)] bg-[var(--surface-recessed)] p-4">
                    <div className="text-sm font-medium text-[var(--text-primary)]">声明的用途</div>
                    <p className="mt-2 text-xs leading-6 text-[var(--text-muted)]">
                      以下为扩展自行声明的用途，仅供参考，并非对其能力的安全限制。
                    </p>
                    <div className="mt-3 flex flex-wrap gap-2">
                      {permissions.map((permission) => {
                        const meta = PERMISSION_META[permission] ?? { label: permission, color: "var(--text-muted)" };
                        return (
                          <span
                            key={permission}
                            className="tag-pill px-2.5 py-1 text-[length:calc(13px*var(--ui-font-scale,1))]"
                            style={{ "--tag-color": meta.color } as CSSProperties}
                          >
                            {meta.label}
                          </span>
                        );
                      })}
                    </div>
                    {hasDangerPermission && (
                      <p className="mt-3 text-xs text-[var(--color-danger-ink)]">
                        此扩展申请了 DOM 访问权限，具备较高的界面操作能力。
                      </p>
                    )}
                  </div>
                )}

                </div>
                <div className="dialog-footer justify-end">
                  <button type="button" disabled={confirmBusy} onClick={() => setConfirmJsMod(null)} className="action-button">
                    取消
                  </button>
                  <button type="button" disabled={confirmBusy} onClick={() => runQuietly(handleConfirmEnable)} className="action-button action-button-primary">
                    {confirmBusy ? "启用中…" : "我信任此扩展"}
                  </button>
                </div>
              </div>
            </div>
          </>, document.body
        );
      })()}

      {confirmUninstallMod && (() => {
        const mod = mods.find((item) => item.id === confirmUninstallMod);
        return createPortal(
          <>
            <div
              data-workspace-overlay=""
              className="fixed inset-0"
              style={{ backgroundColor: "var(--overlay-bg)", zIndex: "var(--z-mod-confirm-overlay)" }}
              onClick={() => { if (!confirmBusy) setConfirmUninstallMod(null); }}
            />
            <div
              className="fixed inset-0 flex items-center justify-center p-4 pointer-events-none"
              style={{ zIndex: "var(--z-mod-confirm-panel)" }}
            >
              <div
                ref={confirmTrapRef}
                role="dialog"
                aria-modal="true"
                aria-label="卸载扩展"
                className="modal-surface dialog-panel pointer-events-auto w-[480px] max-w-[92vw]"
              >
                <DialogHeader title="卸载扩展" onClose={() => setConfirmUninstallMod(null)} disabled={confirmBusy} />
                <div className="dialog-body">
                <p className="text-sm leading-7 text-[var(--text-secondary)]">
                  将删除扩展「{mod?.name ?? confirmUninstallMod}」的全部文件与其本地存储数据，此操作不可恢复。
                </p>
                </div>
                <div className="dialog-footer justify-end">
                  <button type="button" disabled={confirmBusy} onClick={() => setConfirmUninstallMod(null)} className="action-button">
                    取消
                  </button>
                  <button
                    type="button"
                    disabled={confirmBusy}
                    onClick={() => runQuietly(handleConfirmUninstall)}
                    className="action-button action-button-danger"
                  >
                    {confirmBusy ? "卸载中…" : "确认卸载"}
                  </button>
                </div>
              </div>
            </div>
          </>, document.body
        );
      })()}
    </div>
  );
}

function TypeBadge({ type }: { type: string }) {
  const styles: Record<string, { label: string; color: string; bg: string }> = {
    css: { label: "CSS", color: "var(--accent-primary-ink)", bg: "var(--accent-primary-bg)" },
    "css+js": { label: "CSS + JS", color: "var(--color-warning-ink)", bg: "var(--status-warning-bg)" },
    theme: { label: "主题", color: "var(--color-success-ink)", bg: "var(--status-success-bg)" },
  };
  const style = styles[type] ?? { label: type, color: "var(--text-muted)", bg: "var(--bg-hover)" };

  return (
    <span
      className="rounded-[var(--radius-full)] px-2.5 py-1 text-[length:calc(13px*var(--ui-font-scale,1))] font-medium"
      style={{ color: style.color, backgroundColor: style.bg }}
    >
      {style.label}
    </span>
  );
}
