import { useEffect, useState } from "react";
import * as db from "../lib/db";
import { describeChoice, type CollectPreference } from "../lib/collect";
import { isMacPlatform } from "../lib/platform";
import { showToast } from "../lib/toast";
import type { Cabinet, Tag } from "../types";
import { SettingsToggle } from "./SettingsField";

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/**
 * 设置 → 桌面驻留 → 系统菜单集成（阶段③）。默认关闭；状态以系统实际安装情况为准：
 * - Windows：注册表经典右键菜单 + Win11 一级菜单稀疏包 +「发送到」快捷方式；
 * - macOS：`~/Library/Services/用 TagLauncher 收纳.workflow` 访达「快速操作」服务。
 * 同时显示/清除收纳时「记住的选择」。
 */
export function ShellIntegrationSection({ disabled }: { disabled: boolean }) {
  const [status, setStatus] = useState<db.ShellIntegrationStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [pref, setPref] = useState<CollectPreference | null>(null);
  const [names, setNames] = useState<{ tags: Tag[]; cabinets: Cabinet[] }>({ tags: [], cabinets: [] });

  useEffect(() => {
    let disposed = false;
    void db.getShellIntegration().then((s) => { if (!disposed) setStatus(s); }).catch((e) => setError(errorText(e)));
    void db.getCollectPreference().then((p) => { if (!disposed) setPref(p); }).catch(() => {});
    void Promise.all([db.getTags(), db.getCabinets()])
      .then(([tags, cabinets]) => { if (!disposed) setNames({ tags, cabinets }); })
      .catch(() => {});
    return () => { disposed = true; };
  }, []);

  const isMac = status ? status.currentExe.startsWith("/") : isMacPlatform();

  const apply = async (enabled: boolean) => {
    setBusy(true);
    setError(null);
    try {
      const next = await db.setShellIntegration(enabled);
      setStatus(next);
      if (next.currentExe.startsWith("/") || isMac) {
        showToast(enabled ? "已添加访达快速操作「用 TagLauncher 收纳…」" : "已移除访达快速操作", "success");
      } else {
        showToast(enabled ? "已添加右键菜单「用 TagLauncher 收纳…」与「发送到」" : "已移除右键菜单与「发送到」", "success");
      }
    } catch (e) {
      setError(errorText(e));
      void db.getShellIntegration().then(setStatus).catch(() => {});
    } finally {
      setBusy(false);
    }
  };

  const clearPref = async () => {
    try {
      setPref(await db.setCollectPreference(null));
    } catch (e) {
      showToast(`清除失败：${errorText(e)}`, "error");
    }
  };

  if (status && !status.supported) return null;
  const on = Boolean(status?.enabled || status?.partial);

  return (
    <div className="mt-5 space-y-2" data-testid="shell-integration">
      <span className="instrument-label block">{isMac ? "访达（Finder）" : "资源管理器"}</span>
      <SettingsToggle
        checked={on}
        disabled={disabled || busy || !status}
        onChange={(checked) => void apply(checked)}
        title={isMac ? "访达快速操作「用 TagLauncher 收纳…」" : "右键菜单「用 TagLauncher 收纳…」"}
        description={
          isMac
            ? "在 ~/Library/Services 安装工作流服务，在访达选中文件或文件夹后通过右键「快速操作 → 用 TagLauncher 收纳…」弹出快速窗选择打标签、放入文件柜或仅导入。关闭时完全移除。"
            : "在文件、文件夹和文件夹空白处的右键菜单（Win11 在「显示更多选项」里）和「发送到」里加入收纳入口，选中后弹出快速窗选择打标签、放入文件柜或仅导入。关闭时完全移除。"
        }
      />
      {status?.partial && (
        <p data-testid="shell-integration-partial" className="text-sm text-[var(--color-warning-ink)]">
          只注册了一部分（可能被手动删过）。
          <button type="button" className="action-button ml-2" disabled={busy} onClick={() => void apply(true)}>修复</button>
          <button type="button" className="action-button ml-2" disabled={busy} onClick={() => void apply(false)}>全部清理</button>
        </p>
      )}
      {status && on && !status.exeMatches && (
        <p data-testid="shell-integration-moved" className="text-sm text-[var(--color-warning-ink)]">
          {isMac ? "快速操作指向的应用位置" : "右键菜单指向的程序位置"}（{status.registeredExe ?? "未知"}）与当前程序不一致，可能是应用被挪动过。
          <button type="button" className="action-button ml-2" disabled={busy} onClick={() => void apply(true)}>修复为当前位置</button>
        </p>
      )}
      {error && <p role="alert" className="text-sm text-[var(--color-danger-ink)]">{error}</p>}
      {pref && (
        <p data-testid="collect-preference" className="text-sm text-[var(--text-secondary)]">
          收纳时直接{describeChoice(pref, names.tags, names.cabinets)}（已记住）
          <button type="button" className="action-button ml-2" onClick={() => void clearPref()}>改为每次询问</button>
        </p>
      )}
      <p data-testid="shell-integration-limit" className="text-[length:calc(13px*var(--ui-font-scale,1))] text-[var(--text-faint)]">
        {isMac
          ? "支持在访达中多选文件或文件夹一键收纳；也可直接拖进快速窗或复制后按 ⌘+Shift+V，一次最多收纳 1000 项。"
          : "右键菜单一次最多选 100 项（Windows 限制，超过时菜单里不出现该项）；更多请用「发送到」或拖进快速窗，一次最多收纳 1000 项。"}
      </p>
      <p className="text-[length:calc(13px*var(--ui-font-scale,1))] text-[var(--text-faint)]">
        {isMac ? (
          <>卸载应用前请先关闭此项；也可运行 <code>tag-launcher --shell-integration remove</code> 清理服务工作流。</>
        ) : (
          <>便携版删除程序目录前请先关闭此项；也可运行 <code>tag-launcher.exe --shell-integration remove</code> 清理。</>
        )}
      </p>
    </div>
  );
}
