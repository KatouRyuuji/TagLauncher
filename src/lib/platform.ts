// 平台环境识别纯函数（测试中可显式注入 navigator 快照）

export function isMacPlatform(nav?: { platform?: string; userAgent?: string } | null): boolean {
  const target = nav === undefined ? (typeof navigator !== "undefined" ? navigator : null) : nav;
  if (!target) return false;
  const platform = target.platform?.trim();
  if (platform) {
    return /\b(Mac|Macintosh|MacIntel|MacPPC|Mac68K|Darwin)\b/i.test(platform);
  }
  const ua = target.userAgent ?? "";
  return /\b(Mac|Macintosh|MacIntel|MacPPC|Mac68K|Darwin)\b/i.test(ua);
}
