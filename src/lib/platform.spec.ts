import { describe, expect, it } from "vitest";
import { isMacPlatform } from "./platform";

describe("isMacPlatform", () => {
  it("优先识别明确的 navigator.platform", () => {
    expect(isMacPlatform({ platform: "MacIntel", userAgent: "Mozilla/5.0" })).toBe(true);
    expect(isMacPlatform({ platform: "Win32", userAgent: "Mozilla/5.0 (darwin) jsdom" })).toBe(false);
    expect(isMacPlatform({ platform: "Linux x86_64", userAgent: "Mozilla/5.0 (darwin) jsdom" })).toBe(false);
  });

  it("platform 为空时回退至 userAgent 检测", () => {
    expect(isMacPlatform({ platform: "", userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)" })).toBe(true);
    expect(isMacPlatform({ platform: "", userAgent: "Mozilla/5.0 (darwin) AppleWebKit/537.36 jsdom/29.0.0" })).toBe(true);
    expect(isMacPlatform({ platform: "", userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" })).toBe(false);
    expect(isMacPlatform(null)).toBe(false);
  });
});
