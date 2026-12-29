import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DesktopSettings } from "../lib/desktopShortcut";

const desktop = vi.hoisted(() => ({
  state: null as unknown as DesktopSettings,
  failNext: null as string | null,
  emit: null as ((payload: unknown) => void) | null,
}));

function fresh(over: Partial<DesktopSettings> = {}, accelerator: string | null = null, error: string | null = null): DesktopSettings {
  return {
    hotkeys: [{ action: "toggle_main", label: "显示 / 隐藏主窗口", accelerator, error }],
    closeAction: "exit",
    minimizeToTray: false,
    autostart: false,
    autostartSupported: true,
    ignoreFullscreen: true,
    launchMode: "show",
    trayActive: false,
    quick: { hideOnBlur: true, keepInput: true, monitor: "cursor" },
    pin: { enabled: false, source: null, mode: "float", edge: "right", topmost: true },
    ...over,
  };
}

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (_name: string, handler: (event: { payload: unknown }) => void) => {
    desktop.emit = (payload) => handler({ payload });
    return () => {};
  }),
}));

vi.mock("../lib/db", () => ({
  getDesktopSettings: vi.fn(async () => structuredClone(desktop.state)),
  setHotkey: vi.fn(async (_action: string, shortcut: string | null) => {
    if (desktop.failNext) {
      const message = desktop.failNext;
      desktop.failNext = null;
      throw new Error(message);
    }
    desktop.state.hotkeys[0] = { ...desktop.state.hotkeys[0], accelerator: shortcut, error: null };
    return structuredClone(desktop.state);
  }),
  setCloseAction: vi.fn(async (action: "exit" | "tray") => {
    desktop.state = { ...desktop.state, closeAction: action, trayActive: action === "tray" || desktop.state.minimizeToTray };
    return structuredClone(desktop.state);
  }),
  setMinimizeToTray: vi.fn(async (enabled: boolean) => {
    desktop.state = { ...desktop.state, minimizeToTray: enabled, trayActive: desktop.state.closeAction === "tray" || enabled };
    return structuredClone(desktop.state);
  }),
  setAutostart: vi.fn(async (enabled: boolean) => {
    desktop.state = { ...desktop.state, autostart: enabled };
    return structuredClone(desktop.state);
  }),
  setHotkeyIgnoreFullscreen: vi.fn(async (enabled: boolean) => {
    desktop.state = { ...desktop.state, ignoreFullscreen: enabled };
    return structuredClone(desktop.state);
  }),
  setQuickOptions: vi.fn(async (quick: DesktopSettings["quick"]) => {
    desktop.state = { ...desktop.state, quick };
    return structuredClone(desktop.state);
  }),
  // 右键菜单区块有自己的用例（ShellIntegrationSection.spec），这里让它按「不支持」不渲染
  getShellIntegration: vi.fn(async () => ({ supported: false, enabled: false, partial: false, registeredExe: null, currentExe: "", exeMatches: true, sendTo: false, verbs: [] })),
  // Win11 一级菜单区块有自己的用例（Win11MenuSection.spec），这里按「不支持」只显示原因
  getWin11Menu: vi.fn(async () => ({ supported: false, reason: "仅支持 Windows 11", enabled: false, registered: false, registeredVersion: null, privilege: "standard", bundledVersion: "1.0.0.0" })),
  setPinSettings: vi.fn(async (pin: DesktopSettings["pin"]) => {
    desktop.state = { ...desktop.state, pin };
    return structuredClone(pin);
  }),
  getCollectPreference: vi.fn(async () => null),
  getTags: vi.fn(async () => []),
  getCabinets: vi.fn(async () => []),
}));

import * as db from "../lib/db";
import { DesktopSettingsSection } from "./DesktopSettingsSection";
import { useAppStore } from "../stores/appStore";

const value = () => screen.getByTestId("hotkey-value-toggle_main");
const originalPlatform = Object.getOwnPropertyDescriptor(window.navigator, "platform");

function setMockPlatform(platform: string) {
  Object.defineProperty(window.navigator, "platform", { value: platform, configurable: true });
}

describe("桌面驻留设置", () => {
  beforeEach(() => {
    setMockPlatform("Win32");
    desktop.state = fresh();
    desktop.failNext = null;
    vi.clearAllMocks();
  });

  afterEach(() => {
    if (originalPlatform) {
      Object.defineProperty(window.navigator, "platform", originalPlatform);
    } else {
      setMockPlatform("");
    }
  });

  it("默认未启用快捷键、关闭即退出、全屏忽略默认开", async () => {
    render(<DesktopSettingsSection />);
    await waitFor(() => expect(value()).toHaveTextContent("未启用"));
    expect(screen.getByText("显示 / 隐藏主窗口")).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: /退出程序/ })).toHaveAttribute("aria-checked", "true");
    expect(screen.getByRole("switch", { name: "全屏时忽略全局快捷键" })).toHaveAttribute("aria-checked", "true");
    expect(screen.getByRole("switch", { name: "最小化窗口时隐藏到托盘" })).toHaveAttribute("aria-checked", "false");
    expect(screen.getByRole("switch", { name: "开机自动启动（后台静默）" })).toHaveAttribute("aria-checked", "false");
    expect(db.setHotkey).not.toHaveBeenCalled();
  });

  it("支持切换最小化到托盘与开机自启（后台静默）", async () => {
    render(<DesktopSettingsSection />);
    const minSwitch = await screen.findByRole("switch", { name: "最小化窗口时隐藏到托盘" });
    const autoSwitch = screen.getByRole("switch", { name: "开机自动启动（后台静默）" });
    await userEvent.click(minSwitch);
    await waitFor(() => expect(minSwitch).toHaveAttribute("aria-checked", "true"));
    expect(db.setMinimizeToTray).toHaveBeenCalledWith(true);

    await userEvent.click(autoSwitch);
    await waitFor(() => expect(autoSwitch).toHaveAttribute("aria-checked", "true"));
    expect(db.setAutostart).toHaveBeenCalledWith(true);
  });

  it("收纳选中项热键带用法说明，其他动作不带", async () => {
    desktop.state = fresh();
    desktop.state.hotkeys.push({ action: "collect_selection", label: "收纳资源管理器选中项", accelerator: null, error: null });
    render(<DesktopSettingsSection />);
    expect(await screen.findByTestId("hotkey-hint-collect_selection")).toHaveTextContent("没有选中项时，改为收纳剪贴板");
    expect(screen.getByTestId("hotkey-value-collect_selection")).toHaveTextContent("未启用");
    expect(screen.queryByTestId("hotkey-hint-toggle_main")).not.toBeInTheDocument();
  });

  it("录制组合键后按动作注册；退出模式下提示全局功能会失效；清除后回到未启用", async () => {
    render(<DesktopSettingsSection />);
    const record = await screen.findByRole("button", { name: "录制快捷键：显示 / 隐藏主窗口" });
    await userEvent.click(record);
    fireEvent.keyDown(record, { key: "Control", code: "ControlLeft", ctrlKey: true });
    fireEvent.keyDown(record, { key: "k", code: "KeyK", ctrlKey: true, altKey: true });
    await waitFor(() => expect(db.setHotkey).toHaveBeenCalledWith("toggle_main", "Ctrl+Alt+KeyK"));
    await waitFor(() => expect(value()).toHaveTextContent("Ctrl + Alt + K"));
    expect(screen.getByTestId("close-exit-warning")).toHaveTextContent("全局快捷键随之失效");
    await userEvent.click(screen.getByRole("button", { name: "清除：显示 / 隐藏主窗口" }));
    await waitFor(() => expect(value()).toHaveTextContent("未启用"));
    expect(db.setHotkey).toHaveBeenLastCalledWith("toggle_main", null);
    expect(screen.queryByTestId("close-exit-warning")).toBeNull();
  });

  it("单键不提交，冲突时显示错误并保持旧值", async () => {
    desktop.state = fresh({}, "Alt+Space");
    render(<DesktopSettingsSection />);
    const record = await screen.findByRole("button", { name: "重新录制：显示 / 隐藏主窗口" });
    await userEvent.click(record);
    fireEvent.keyDown(record, { key: "k", code: "KeyK" });
    expect(await screen.findByTestId("hotkey-error-toggle_main")).toHaveTextContent("至少要包含");
    expect(db.setHotkey).not.toHaveBeenCalled();

    desktop.failNext = "无法注册全局快捷键「Ctrl+KeyJ」，可能已被其他程序占用，已保留原快捷键「Alt+Space」";
    await userEvent.click(record);
    fireEvent.keyDown(record, { key: "j", code: "KeyJ", ctrlKey: true });
    expect(await screen.findByTestId("hotkey-error-toggle_main")).toHaveTextContent("已被其他程序占用");
    await waitFor(() => expect(value()).toHaveTextContent("Alt + 空格"));
  });

  it("切换关闭行为与全屏忽略", async () => {
    render(<DesktopSettingsSection />);
    const tray = await screen.findByRole("radio", { name: /最小化到托盘/ });
    await waitFor(() => expect(tray).toBeEnabled());
    await userEvent.click(tray);
    await waitFor(() => expect(tray).toHaveAttribute("aria-checked", "true"));
    expect(db.setCloseAction).toHaveBeenCalledWith("tray");
    await userEvent.click(screen.getByRole("switch", { name: "全屏时忽略全局快捷键" }));
    await waitFor(() => expect(db.setHotkeyIgnoreFullscreen).toHaveBeenCalledWith(false));
  });

  it("快速窗选项：失焦隐藏 / 保留输入 / 唤出显示器各自保存，其余选项不变", async () => {
    render(<DesktopSettingsSection />);
    const blur = await screen.findByRole("switch", { name: "失去焦点时自动隐藏" });
    await waitFor(() => expect(blur).toBeEnabled());
    expect(blur).toHaveAttribute("aria-checked", "true");
    await userEvent.click(blur);
    await waitFor(() => expect(db.setQuickOptions).toHaveBeenLastCalledWith({ hideOnBlur: false, keepInput: true, monitor: "cursor" }));
    await waitFor(() => expect(blur).toHaveAttribute("aria-checked", "false"));
    await userEvent.click(screen.getByRole("switch", { name: "保留上次输入" }));
    await waitFor(() => expect(db.setQuickOptions).toHaveBeenLastCalledWith({ hideOnBlur: false, keepInput: false, monitor: "cursor" }));
    const main = screen.getByRole("radio", { name: /主窗所在显示器/ });
    await waitFor(() => expect(main).toBeEnabled());
    await userEvent.click(main);
    await waitFor(() => expect(db.setQuickOptions).toHaveBeenLastCalledWith({ hideOnBlur: false, keepInput: false, monitor: "main" }));
    await waitFor(() => expect(main).toHaveAttribute("aria-checked", "true"));
    expect(screen.getByRole("radio", { name: /鼠标所在显示器/ })).toHaveAttribute("aria-checked", "false");
  });

  it("启动时注册失败的原因可见；后端广播的设置变化会同步", async () => {
    desktop.state = fresh({}, null, "无法注册全局快捷键「Ctrl+KeyK」");
    render(<DesktopSettingsSection />);
    expect(await screen.findByTestId("hotkey-error-toggle_main")).toHaveTextContent("无法注册");
    await waitFor(() => expect(desktop.emit).not.toBeNull());
    act(() => desktop.emit?.(fresh({ closeAction: "tray" }, "Ctrl+Alt+KeyT")));
    await waitFor(() => expect(value()).toHaveTextContent("Ctrl + Alt + T"));
    expect(screen.getByRole("radio", { name: /最小化到托盘/ })).toHaveAttribute("aria-checked", "true");
  });

  it("macOS 下展示 ⌃ Ctrl / ⌥ Option / ⌘ Cmd 修饰符与访达提示", async () => {
    setMockPlatform("MacIntel");
    desktop.state = fresh({}, "Ctrl+Alt+KeyK");
    desktop.state.hotkeys.push({ action: "collect_selection", label: "收纳访达选中项", accelerator: null, error: null });
    render(<DesktopSettingsSection />);
    await waitFor(() => expect(value()).toHaveTextContent("⌃ Ctrl + ⌥ Option + K"));
    expect(screen.getByTestId("hotkey-hint-collect_selection")).toHaveTextContent("在访达中选中文件后按下");
    expect(screen.getByText(/需包含 ⌘ Cmd、⌥ Option 或 ⌃ Ctrl/)).toBeInTheDocument();
  });

  it("钉住视图：默认关、未选来源不能开；选柜后可开，切到边缘抽屉出现贴边选项", async () => {
    useAppStore.setState({
      tags: [{ id: 5, name: "工作", color: "#000" }],
      cabinets: [
        { id: 1, name: "资料", color: "#000", created_at: "", folder_path: null, parent_id: null },
        { id: 2, name: "项目", color: "#000", created_at: "", folder_path: null, parent_id: 1 },
      ],
    });
    render(<DesktopSettingsSection />);
    const section = await screen.findByTestId("pin-options");
    const toggle = within(section).getAllByRole("switch")[0];
    expect(toggle).toBeDisabled();
    const select = within(section).getByTestId("pin-source-select");
    expect(within(select).getByRole("option", { name: "资料 / 项目" })).toBeInTheDocument();
    fireEvent.change(select, { target: { value: "cabinet:2" } });
    await waitFor(() => expect(db.setPinSettings).toHaveBeenLastCalledWith({ enabled: false, source: { kind: "cabinet", id: 2 }, mode: "float", edge: "right", topmost: true }));
    await waitFor(() => expect(toggle).not.toBeDisabled());
    fireEvent.click(toggle);
    await waitFor(() => expect(desktop.state.pin.enabled).toBe(true));
    fireEvent.click(within(section).getByTestId("pin-mode-drawer"));
    await waitFor(() => expect(within(section).getByTestId("pin-edge-left")).toBeInTheDocument());
    fireEvent.click(within(section).getByTestId("pin-edge-left"));
    await waitFor(() => expect(desktop.state.pin).toMatchObject({ enabled: true, mode: "drawer", edge: "left" }));
  });
});
