import { useEffect, useState } from "react";
import { open as dialogOpen, save } from "@tauri-apps/plugin-dialog";
import * as db from "../lib/db";
import { FOLDER_WATCH_CHANGED_EVENT } from "../hooks/useItems";
import { IgnoredPathsButton } from "./IgnoredPathsButton";
import type { DataDirectoryInfo } from "../lib/db";
import { formatBytes } from "../lib/itemQuery";
import { showToast } from "../lib/toast";
import { useAppStore } from "../stores/appStore";
import { SettingsToggle } from "./SettingsField";

type BusyAction = "switch" | "reset" | "backup" | "export" | "import" | null;

/** 后端 set_data_directory(migrate=true) 拒绝覆盖已有数据库时的错误特征串 */
const TARGET_HAS_DB_MARKER = "已存在 TagLauncher 数据库";

export function DataSettingsSection() {
  const [info, setInfo] = useState<DataDirectoryInfo | null>(null);
  const [busy, setBusy] = useState<BusyAction>(null);
  const beginRestart = useAppStore((s) => s.beginRestart);
  // 用户选择的目标目录已有数据库时挂起，展示「迁移覆盖被拒」的内联确认，
  // 提供"直接使用该目录数据"（migrate=false）入口——否则该场景是死路：
  // 后端报错文案引导的选择在前端不存在。
  const [pendingAdoptDir, setPendingAdoptDir] = useState<string | null>(null);
  const [confirmingReset, setConfirmingReset] = useState(false);
  const [watchMaster, setWatchMaster] = useState(true);
  const [clearRecentOnExit, setClearRecentOnExit] = useState(false);

  const refresh = () => {
    void db
      .getDataDirectoryInfo()
      .then(setInfo)
      .catch((e) => showToast(`读取数据目录信息失败：${e instanceof Error ? e.message : String(e)}`, "error"));
  };

  useEffect(refresh, []);

  useEffect(() => {
    void db.getFolderWatchStatus()
      .then((status) => setWatchMaster(status.masterEnabled))
      .catch(() => {});
    void db.getSetting(db.CLEAR_RECENT_ON_EXIT_KEY)
      .then((value) => setClearRecentOnExit(value === "1"))
      .catch(() => {});
  }, []);

  const withBusy = async (action: BusyAction, fn: () => Promise<void>) => {
    setBusy(action);
    try {
      await fn();
    } catch (e) {
      showToast(e instanceof Error ? e.message : String(e), "error");
    } finally {
      setBusy(null);
    }
  };

  const handleSwitchDir = () =>
    withBusy("switch", async () => {
      const selected = await dialogOpen({ title: "选择新的数据目录", directory: true, multiple: false });
      if (!selected || Array.isArray(selected)) return;
      try {
        await db.setDataDirectory(selected, true);
      } catch (e) {
        const msg = e instanceof Error ? e.message : String(e);
        if (msg.includes(TARGET_HAS_DB_MARKER)) {
          // 转为内联确认：由用户选择"直接使用目标目录数据"或取消
          setPendingAdoptDir(selected);
          return;
        }
        throw e;
      }
      // 后端写入已冻结：阻断遮罩 + 自动重启（不再用 toast+延时 的软提示窗口）
      beginRestart("数据目录已切换");
    });

  // 目标目录已有数据库：不复制当前数据，直接改用该目录（重启生效）
  const handleAdoptDir = () =>
    withBusy("switch", async () => {
      if (!pendingAdoptDir) return;
      await db.setDataDirectory(pendingAdoptDir, false);
      setPendingAdoptDir(null);
      beginRestart("已切换到目标数据目录");
    });

  const handleReset = () =>
    withBusy("reset", async () => {
      if (!info || !info.isCustom) return;
      await db.resetDataDirectory();
      setConfirmingReset(false);
      beginRestart("已恢复默认数据目录");
    });

  const handleBackup = () =>
    withBusy("backup", async () => {
      const path = await db.backupData();
      showToast(`已备份到：${path}`, "success");
      refresh();
    });

  const handleExport = () =>
    withBusy("export", async () => {
      const path = await save({
        title: "导出数据",
        defaultPath: "taglauncher_export.db",
        filters: [{ name: "TagLauncher DB", extensions: ["db"] }],
      });
      if (!path) return;
      await db.exportData(path);
      showToast("数据已导出", "success");
    });

  const handleImport = () =>
    withBusy("import", async () => {
      const selected = await dialogOpen({
        title: "选择要导入的数据库",
        multiple: false,
        filters: [{ name: "TagLauncher DB", extensions: ["db"] }],
      });
      if (!selected || Array.isArray(selected)) return;
      try {
        const backup = await db.importData(selected);
        // 后端写入已冻结：阻断遮罩 + 自动重启
        beginRestart(`已导入（原数据已备份到 ${backup}）`);
      } catch (e) {
        const msg = e instanceof Error ? e.message : String(e);
        if (msg.includes("数据已导入") || msg.includes("请重启") || msg.includes("写入已冻结")) {
          beginRestart(msg);
          return;
        }
        throw e;
      }
    });

  const openBackupsDir = () => {
    if (info?.backupsDir) void db.openInExplorer(info.backupsDir).catch(() => showToast("打开目录失败", "error"));
  };

  return (
    <section className="surface-card-soft mt-6 p-5">
      <h3 className="text-lg font-semibold text-[var(--text-primary)]">数据管理</h3>
      <p className="mt-1 text-sm text-[var(--text-muted)]">自定义数据目录，导出、导入与备份应用数据</p>

      <div className="mt-4 flex flex-wrap items-center justify-between gap-3 rounded-[var(--radius-md)] border border-[var(--border-subtle)] bg-[var(--bg-input)] px-4 py-3">
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <span className="text-xs font-semibold text-[var(--text-muted)]">当前数据目录</span>
            {info?.isCustom && (
              <span className="rounded-[var(--radius-sm)] bg-[var(--accent-primary-bg)] px-2 py-0.5 text-[length:calc(12px*var(--ui-font-scale,1))] font-medium text-[var(--accent-primary)]">
                自定义
              </span>
            )}
            <span className="text-xs text-[var(--text-faint)]">{info ? formatBytes(info.dbSizeBytes) : "…"}</span>
          </div>
          <p className="mt-1 break-all text-sm text-[var(--text-primary)]" title={info?.saveDir}>
            {info?.saveDir ?? "读取中…"}
          </p>
        </div>
        <div className="flex shrink-0 items-center gap-2">
          <button type="button" onClick={() => void handleSwitchDir()} disabled={busy !== null} className="action-button min-h-8 px-3 text-xs disabled:opacity-50" title="将当前数据复制到新位置，重启后生效">
            {busy === "switch" ? "切换中…" : "切换目录"}
          </button>
          {info?.isCustom && (
            <button
              type="button"
              onClick={() => setConfirmingReset(true)}
              disabled={busy !== null}
              className="action-button min-h-8 px-3 text-xs disabled:opacity-50"
            >
              恢复默认
            </button>
          )}
        </div>
      </div>

      {confirmingReset && info?.isCustom && (
        <div className="mt-3 rounded-[var(--radius-md)] border border-[color-mix(in_srgb,var(--color-warning)_36%,transparent)] bg-[var(--status-warning-bg)] px-4 py-3">
          <p className="text-sm font-medium text-[var(--text-primary)]">确认恢复默认数据目录？</p>
          <p className="mt-1 break-all text-xs text-[var(--text-muted)]" title={info.defaultSaveDir}>
            将切换回默认目录：{info.defaultSaveDir}（当前自定义目录中的数据会保留，不会删除），确认后应用将重启。
          </p>
          <div className="mt-3 flex flex-wrap gap-2">
            <button
              type="button"
              onClick={() => void handleReset()}
              disabled={busy !== null}
              className="action-button action-button-primary px-4 text-xs disabled:opacity-50"
            >
              {busy === "reset" ? "切换中…" : "确认恢复并重启"}
            </button>
            <button
              type="button"
              onClick={() => setConfirmingReset(false)}
              disabled={busy !== null}
              className="action-button px-4 text-xs disabled:opacity-50"
            >
              取消
            </button>
          </div>
        </div>
      )}

      {pendingAdoptDir && (
        <div className="mt-3 rounded-[var(--radius-md)] border border-[color-mix(in_srgb,var(--color-warning)_36%,transparent)] bg-[var(--status-warning-bg)] px-4 py-3">
          <p className="text-sm font-medium text-[var(--text-primary)]">目标目录已存在 TagLauncher 数据库</p>
          <p className="mt-1 break-all text-xs text-[var(--text-muted)]" title={pendingAdoptDir}>{pendingAdoptDir}</p>
          <p className="mt-2 text-xs text-[var(--text-muted)]">
            不能迁移覆盖（会丢失该目录已有数据）。你可以直接改用该目录中的数据（当前数据保留在原目录，不受影响）。
          </p>
          <div className="mt-3 flex flex-wrap gap-2">
            <button
              type="button"
              onClick={() => void handleAdoptDir()}
              disabled={busy !== null}
              className="action-button action-button-primary px-4 text-xs disabled:opacity-50"
            >
              {busy === "switch" ? "切换中…" : "直接使用该目录数据"}
            </button>
            <button
              type="button"
              onClick={() => setPendingAdoptDir(null)}
              disabled={busy !== null}
              className="action-button px-4 text-xs disabled:opacity-50"
            >
              取消
            </button>
          </div>
        </div>
      )}

      <div className="mt-3 space-y-2.5">
        <SettingsToggle
          checked={watchMaster}
          title="允许文件夹监视"
          description="总闸默认开。各文件夹需在右键菜单打开「监视此文件夹」才收入新文件；关总闸暂停全部监视，勾选保留。"
          onChange={(enabled) => {
            void db.setFolderWatchMaster(enabled)
              .then((status) => {
                setWatchMaster(status.masterEnabled);
                window.dispatchEvent(new Event(FOLDER_WATCH_CHANGED_EVENT));
                showToast(status.masterEnabled ? "已允许文件夹监视" : "已暂停全部文件夹监视", "success");
              })
              .catch((error) => {
                showToast(`设置监视总闸失败：${error instanceof Error ? error.message : String(error)}`, "error");
              });
          }}
        />
        <IgnoredPathsButton className="action-button gap-1.5 px-3 text-xs" />

        <SettingsToggle
          checked={clearRecentOnExit}
          title="退出时清除最近使用"
          description="默认关。开启后每次退出应用都清空最近使用记录；也可在「最近使用」视图里随时手动清除。"
          onChange={(enabled) => {
            void db.setSetting(db.CLEAR_RECENT_ON_EXIT_KEY, enabled ? "1" : "0")
              .then(() => setClearRecentOnExit(enabled))
              .catch((error) => {
                showToast(`保存设置失败：${error instanceof Error ? error.message : String(error)}`, "error");
              });
          }}
        />

        <div className="flex flex-wrap items-center justify-between gap-3 rounded-[var(--radius-md)] border border-[var(--border-subtle)] bg-[var(--bg-input)] px-3 py-3">
          <div className="min-w-0 flex-1">
            <span className="block text-sm font-medium text-[var(--text-primary)]">备份与导出</span>
            <span className="mt-0.5 block text-xs leading-5 text-[var(--text-muted)]">备份文件保存在备份目录，导出生成独立副本，均不改动当前库。</span>
          </div>
          <div className="flex shrink-0 flex-wrap items-center gap-2">
            <button type="button" onClick={openBackupsDir} disabled={busy !== null} className="action-button min-h-8 px-3 text-xs disabled:opacity-50">
              打开备份目录
            </button>
            <button type="button" onClick={() => void handleExport()} disabled={busy !== null} className="action-button min-h-8 px-3 text-xs disabled:opacity-50">
              导出数据
            </button>
            <button type="button" onClick={() => void handleBackup()} disabled={busy !== null} className="action-button action-button-primary min-h-8 px-3.5 text-xs disabled:opacity-50">
              {busy === "backup" ? "备份中…" : "一键备份"}
            </button>
          </div>
        </div>

        <div className="flex flex-wrap items-center justify-between gap-3 rounded-[var(--radius-md)] border border-[var(--border-subtle)] bg-[var(--bg-input)] px-3 py-3">
          <div className="min-w-0 flex-1">
            <span className="block text-sm font-medium text-[var(--text-primary)]">导入数据</span>
            <span className="mt-0.5 block text-xs leading-5 text-[var(--text-muted)]">导入外部副本并覆盖当前数据（覆盖前自动备份），完成后重启生效。</span>
          </div>
          <button type="button" onClick={() => void handleImport()} disabled={busy !== null} className="action-button action-button-danger min-h-8 shrink-0 px-3.5 text-xs disabled:opacity-50">
            导入数据
          </button>
        </div>
      </div>
    </section>
  );
}
