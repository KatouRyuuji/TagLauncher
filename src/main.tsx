// ============================================================================
// main.tsx — React 应用入口
// ============================================================================
// 创建 React 根节点并挂载 App 组件。
// StrictMode 在开发模式下会额外检查潜在问题（如副作用重复执行）。
// ============================================================================

import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { AppErrorBoundary } from "./components/AppErrorBoundary";
import { loadSecondaryFonts } from "./lib/secondaryFonts";
// UI 字体必须在首卡之前：卡片/侧栏用 Noto Sans SC。正文与等宽见 loadSecondaryFonts。
import "@fontsource-variable/noto-sans-sc";
import "./index.css";

window.addEventListener("unhandledrejection", (event) => {
  console.error("[MainWindow] 未捕获的异步异常:", event.reason);
});

// 空库没有首卡标记：稍后再加载正文/等宽字体，避免在等待首屏查询的空闲间隙抢主线程。
window.addEventListener("tl:first-items-marked", () => loadSecondaryFonts(), { once: true });
window.setTimeout(() => loadSecondaryFonts(), 4000);

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <AppErrorBoundary>
      <App />
    </AppErrorBoundary>
  </React.StrictMode>
);
