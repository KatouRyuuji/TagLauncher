// ============================================================================
// lib/viewQueryBootstrap.ts — 在 React 首屏提交前发出默认 view_query
// ============================================================================
// 主窗首屏计时从 timeOrigin 到首卡提交后的下一帧。今天要等整棵工作台
// 首次 commit 后，useItems 的 effect 才发 IPC。把同一套参数的查询提前到
// 入口执行，让索引/首页组装与 React 首屏提交重叠。
// useItems 仅在参数键完全一致时复用这份 Promise，避免 latestOnly 再发一条
// 并把在途首屏丢掉。参数不一致或已经过了首轮（dataEpoch/reload 变化）则不用。
// ============================================================================
import { useAppStore } from "../stores/appStore";
import * as db from "./db";
import { buildViewQueryArgs, viewQueryArgsKey } from "./viewArgs";

interface BootQuery {
  key: string;
  promise: Promise<db.ViewQueryResult>;
}

let boot: BootQuery | null = null;

export function startBootViewQuery(): void {
  if (boot) return;
  if (typeof window === "undefined") return;
  const args: db.ViewQueryArgs = { ...buildViewQueryArgs(useAppStore.getState()), refreeze: true };
  const key = viewQueryArgsKey(args);
  boot = {
    key,
    promise: db.viewQuery(args).catch((error: unknown) => {
      if (boot?.key === key) boot = null;
      throw error;
    }),
  };
}

/** 参数键一致则返回启动预取（可多次读取，供 StrictMode 双挂载）。否则 null。 */
export function adoptBootViewQuery(args: db.ViewQueryArgs): Promise<db.ViewQueryResult> | null {
  if (!boot || viewQueryArgsKey(args) !== boot.key) return null;
  return boot.promise;
}

export function resetBootViewQueryForTests(): void {
  boot = null;
}
