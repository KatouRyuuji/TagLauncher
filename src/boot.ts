// ============================================================================
// boot.ts — 主窗入口：先观察首卡、先发默认 view_query，再加载工作台包
// ============================================================================
// 独立入口才能在解析 App / 字体 CSS 之前把 IPC 发出去。动态 import 的工作台
// 分片由 Vite 在 index.html 注入 modulepreload，与本模块并行拉取，避免额外
// 一次串行往返。
// ============================================================================
import { observeFirstItemPaint } from "./lib/startupTiming";
import { startBootViewQuery } from "./lib/viewQueryBootstrap";

observeFirstItemPaint();
startBootViewQuery();
void import("./main");
