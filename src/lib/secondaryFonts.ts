// 正文（LXGW WenKai）与等宽（Cascadia）不参与首张对象卡片：主题把 body 字体
// 设为与 UI 相同的 Noto Sans SC，卡片走 --font-family。这两份 CSS 合计约 100KB+
// 且会注册大量 @font-face，放在入口静态导入会拖长主包解析、并与首屏抢主线程。
// 等首卡标记后再加载；空库则靠超时兜底，避免在等待 view_query 的空闲间隙抢跑。

let started = false;

export function loadSecondaryFonts(): void {
  if (started || typeof window === "undefined") return;
  started = true;
  void import("lxgw-wenkai-webfont/lxgwwenkai-regular.css");
  void import("@fontsource/cascadia-code/latin-400.css");
}

export function resetSecondaryFontsForTests(): void {
  started = false;
}
