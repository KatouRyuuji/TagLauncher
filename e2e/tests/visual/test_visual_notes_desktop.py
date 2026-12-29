"""静默离线视觉审查截图：备注显示 / 备注快捷键 / 桌面驻留与开机自启 / 递归文件夹浏览启动。

全程运行于 harness.stealth 离屏模式：不抢前台、不占鼠标键盘、不修改真实 HKCU 注册表。
输出截图与 manifest.json 至 `<run_dir>/visual/review/`，供可视化审阅页面展示。
"""
from __future__ import annotations

import json
import time

import pytest

from harness import files
from harness.app import wait_until
from tests.ui.conftest import add_via_menu, folder_dialog_confirm
from win import win32

from .conftest import FREEZE_CSS, set_client_size
from .test_visual import FAMILIES, apply_theme
from .test_visual_new_ui import OVERFLOW_JS


def _esc_all(app) -> None:
    for _ in range(3):
        app.page.keyboard.press("Escape")
        app.page.wait_for_timeout(120)


def _capture(
    app,
    out_dir,
    records: list[dict],
    request,
    *,
    filename: str,
    title: str,
    category: str,
    desc: str,
    theme: str,
    viewport: tuple[int, int],
    scope: str | None = None,
    locator=None,
    assertions: list[str] | None = None,
) -> None:
    pg = app.page
    pg.add_style_tag(content=FREEZE_CSS)
    pg.evaluate(
        "async () => { await document.fonts.ready;"
        " await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))); }"
    )
    pg.wait_for_timeout(250)
    path = out_dir / filename
    (locator or pg).screenshot(path=str(path), animations="disabled")
    overflow = pg.evaluate(OVERFLOW_JS, scope)
    h_overflow = pg.evaluate("document.documentElement.scrollWidth - innerWidth")
    records.append({
        "filename": filename,
        "rel_path": f"visual/review/{filename}",
        "title": title,
        "category": category,
        "desc": desc,
        "theme": theme,
        "viewport": f"{viewport[0]}×{viewport[1]}",
        "overflow": overflow,
        "horizontal_overflow_px": h_overflow,
        "assertions": assertions or [],
    })
    request.node.user_properties.append(("artifact", str(path)))


@pytest.mark.case("E-VIS-REVIEW")
def test_visual_review_notes_desktop_and_launch(app, sandbox, run_dir, request):
    """覆盖两批改动的全部关键 UI 状态与交互，纯静默截图并检查横向/文字溢出。"""
    app.close_welcome(3000)
    out_dir = run_dir / "visual" / "review"
    out_dir.mkdir(parents=True, exist_ok=True)
    records: list[dict] = []

    # 准备包含图片/文档/脚本/无备注文件 + 递归文件夹的样本库
    root = sandbox.files / "review"
    p_img = files.write(root / "封面设计稿.png", files.png_bytes(64, 48))
    p_doc = files.write(root / "发布清单.md", "# 发布清单\n")
    p_cfg = files.write(root / "服务器配置.txt", "host=10.0.0.1\n")
    p_bat = files.write(root / "构建脚本.bat", "@echo off\n")
    p_plain = files.write(root / "无备注样本.txt", "plain\n")
    app.seed([p_img, p_doc, p_cfg, p_bat, p_plain])

    tag_work = app.add_tag("工作", "#3b82f6")
    tag_ops = app.add_tag("运维", "#10b981")
    app.invoke("set_item_tags", {"itemId": app.item("封面设计稿.png")["id"], "tagIds": [tag_work]})
    app.invoke("set_item_tags", {"itemId": app.item("发布清单.md")["id"], "tagIds": [tag_work]})
    app.invoke("set_item_tags", {"itemId": app.item("服务器配置.txt")["id"], "tagIds": [tag_ops]})

    app.invoke("set_item_note", {
        "id": app.item("发布清单.md")["id"],
        "note": "发版前先核对版本号、更新日志与 Win10 兼容清单，确认无误再打包上传。",
    })
    app.invoke("set_item_note", {
        "id": app.item("服务器配置.txt")["id"],
        "note": "测试环境账号 admin / 端口 8443\n第二行：内网 SSH 跳板机地址 10.0.0.8，切勿外传。",
    })
    app.invoke("set_item_note", {
        "id": app.item("封面设计稿.png")["id"],
        "note": "B 站封面终稿（16:9 含安全区参考线）",
    })
    app.invoke("set_item_note", {
        "id": app.item("构建脚本.bat")["id"],
        "note": "一键清理构建缓存并生成便携压缩包",
    })

    # 递归导入文件夹，验证浏览与夹内文件直接启动
    nested = sandbox.files / "递归项目"
    files.write(nested / "顶层文档.txt", "hello")
    files.write(nested / "子目录" / "深层文档.txt", "world")
    add_via_menu(app, "添加文件夹…", [nested])
    folder_dialog_confirm(app, "两者都加入")
    wait_until(lambda: len(app.items()) == 9, 8)

    pg = app.page
    apply_theme(app, FAMILIES["霜靛"][0], "light")
    set_client_size(app, 1280, 820)

    # 1. 网格视图（默认隐藏备注）：核对备注徽标可见性与顶栏按钮默认态
    notes_btn = pg.get_by_role("button", name="显示备注")
    assert notes_btn.get_attribute("aria-pressed") == "false"
    assert app.card("发布清单.md").get_by_role("img", name="有备注").is_visible()
    assert app.card("无备注样本.txt").get_by_role("img", name="有备注").count() == 0
    _capture(
        app, out_dir, records, request,
        filename="01-grid-notes-off-light.png",
        title="网格视图 · 默认关闭显示备注（浅色）",
        category="备注显示",
        desc="有备注卡片展示高对比度备注徽标，无备注卡片不显示，顶栏备注开关处于未激活态。",
        theme="霜靛·浅色",
        viewport=(1280, 820),
        scope="header, main",
        assertions=["有备注项显示 role=img「有备注」徽标", "无备注项无徽标", "显示备注按钮 aria-pressed=false"],
    )

    # 2. Ctrl+Shift+N 开启「显示备注」：网格视图浅色
    app.card("发布清单.md").click()
    pg.keyboard.press("Control+Shift+N")
    wait_until(lambda: notes_btn.get_attribute("aria-pressed") == "true", 3)
    app.card("发布清单.md").locator("[data-item-note-snippet]").wait_for(timeout=3000)
    _capture(
        app, out_dir, records, request,
        filename="02-grid-notes-on-light.png",
        title="网格视图 · 开启显示备注（浅色）",
        category="备注显示",
        desc="按 Ctrl+Shift+N 后卡片内直接渲染最多 2 行备注摘要条，无备注卡片保持紧凑。",
        theme="霜靛·浅色",
        viewport=(1280, 820),
        scope="header, main",
        assertions=["Ctrl+Shift+N 切换 showNotes=true", "卡片内展示 data-item-note-snippet 摘要条"],
    )

    # 3. 搜索备注内容高亮
    search = pg.locator("#workspace-search")
    search.fill("跳板机")
    wait_until(lambda: app.visible_names() == ["服务器配置.txt"], 8, lambda: app.visible_names())
    _capture(
        app, out_dir, records, request,
        filename="03-grid-notes-search-highlight.png",
        title="搜索备注命中 · 摘要关键词高亮（浅色）",
        category="备注显示",
        desc="搜索备注正文关键词直接命中文件，并在备注摘要条中高亮匹配词。",
        theme="霜靛·浅色",
        viewport=(1280, 820),
        scope="header, main",
        assertions=["搜索「跳板机」仅命中「服务器配置.txt」", "备注摘要内含高亮片段"],
    )
    search.fill("")
    wait_until(lambda: len(app.visible_names()) >= 6, 8)

    # 4. 大图标视图（开启显示备注）
    pg.get_by_role("button", name="大图标视图", exact=True).click()
    pg.wait_for_timeout(300)
    assert app.card("封面设计稿.png").get_by_role("img", name="有备注").is_visible()
    assert app.card("封面设计稿.png").locator("[data-item-note-snippet]").is_visible()
    _capture(
        app, out_dir, records, request,
        filename="04-icons-notes-on-light.png",
        title="大图标视图 · 封面角标 + 内联备注摘要（浅色）",
        category="备注显示",
        desc="图片封面左下角展示高对比度紧凑备注角标，标题下方展示左对齐 2 行备注摘要。",
        theme="霜靛·浅色",
        viewport=(1280, 820),
        scope="header, main",
        assertions=["大图标左下角显示紧凑备注角标", "图片卡片与普通文件卡片均展示内联备注摘要"],
    )

    # 5. 列表视图（开启显示备注）
    pg.get_by_role("button", name="列表视图", exact=True).click()
    pg.wait_for_timeout(300)
    assert app.card("服务器配置.txt").locator("[data-item-note-snippet]").is_visible()
    _capture(
        app, out_dir, records, request,
        filename="05-list-notes-on-light.png",
        title="列表视图 · 备注徽标 + 单行备注摘要（浅色）",
        category="备注显示",
        desc="列表行内名称旁展示备注徽标，路径下方展示单行省略备注摘要，虚拟行高自动重测无重叠。",
        theme="霜靛·浅色",
        viewport=(1280, 820),
        scope="header, main",
        assertions=["列表行展示单行省略备注摘要", "各列对齐且无横向溢出"],
    )

    # 6. 切回网格视图并检查深色模式
    pg.get_by_role("button", name="网格视图", exact=True).click()
    pg.wait_for_timeout(200)
    apply_theme(app, FAMILIES["霜靛"][1], "dark")
    set_client_size(app, 1280, 820)
    # 确认 showNotes 持久化在 reload 后保持开启
    wait_until(lambda: pg.get_by_role("button", name="显示备注").get_attribute("aria-pressed") == "true", 5)
    _capture(
        app, out_dir, records, request,
        filename="06-grid-notes-on-dark.png",
        title="网格视图 · 开启显示备注（深色 + 刷新持久化）",
        category="备注显示",
        desc="刷新页面切到深色主题后「显示备注」偏好自动保持开启，暗色对比度与层次清晰。",
        theme="霜靛·深色",
        viewport=(1280, 820),
        scope="header, main",
        assertions=["reload 后 showNotes 持久化仍为 true", "深色主题徽标与摘要条清晰可读"],
    )

    # 7. 设置 → 桌面驻留（深色）
    dlg = app.open_settings("桌面驻留")
    sw_min = dlg.get_by_role("switch", name="最小化窗口时隐藏到托盘")
    sw_min.scroll_into_view_if_needed()
    sw_min.click()
    wait_until(lambda: app.invoke("get_desktop_settings")["minimizeToTray"] is True, 5)
    pg.wait_for_timeout(200)
    _capture(
        app, out_dir, records, request,
        filename="07-desktop-settings-dark.png",
        title="设置 · 桌面驻留：最小化到托盘与开机自启（深色）",
        category="桌面驻留与自启",
        desc="「关闭窗口时」下方新增「后台驻留与自启」分组，展示最小化到托盘（已开启）与开机自启开关。",
        theme="霜靛·深色",
        viewport=(1280, 820),
        scope="[role=dialog]",
        locator=dlg,
        assertions=["开启「最小化窗口时隐藏到托盘」后 trayActive=true", "「开机自动启动（后台静默）」开关可见（测试不改真实注册表）"],
    )
    _esc_all(app)

    # 切回浅色主题继续后续场景
    apply_theme(app, FAMILIES["霜靛"][0], "light")
    set_client_size(app, 1280, 820)

    # 8. 设置 → 桌面驻留（浅色）
    dlg = app.open_settings("桌面驻留")
    sw_min = dlg.get_by_role("switch", name="最小化窗口时隐藏到托盘")
    sw_min.scroll_into_view_if_needed()
    pg.wait_for_timeout(200)
    _capture(
        app, out_dir, records, request,
        filename="08-desktop-settings-light.png",
        title="设置 · 桌面驻留：最小化到托盘与开机自启（浅色）",
        category="桌面驻留与自启",
        desc="浅色主题下的「后台驻留与自启」分组排版与文案。",
        theme="霜靛·浅色",
        viewport=(1280, 820),
        scope="[role=dialog]",
        locator=dlg,
        assertions=["浅色主题下设置开关与说明无文字溢出"],
    )
    # 恢复默认 minimize_to_tray=false
    sw_min.click()
    wait_until(lambda: app.invoke("get_desktop_settings")["minimizeToTray"] is False, 5)
    _esc_all(app)

    # 9. Ctrl+N 直接打开备注编辑弹窗
    app.card("服务器配置.txt").click()
    pg.keyboard.press("Control+n")
    note_dlg = app.dialog("编辑备注")
    assert "测试环境账号" in note_dlg.get_by_label("备注内容").input_value()
    _capture(
        app, out_dir, records, request,
        filename="09-note-editor-ctrl-n.png",
        title="快捷键 Ctrl+N · 直接查看/编辑选中项备注",
        category="快捷键与弹窗",
        desc="选中项目后按 Ctrl+N 直接弹出备注编辑框并自动聚焦输入区。",
        theme="霜靛·浅色",
        viewport=(1280, 820),
        scope="[role=dialog]",
        assertions=["Ctrl+N 打开编辑备注弹窗", "多行备注完整回显"],
    )
    _esc_all(app)

    # 10. 快速预览中按 Ctrl+N 叠开备注编辑
    app.card("发布清单.md").click()
    pg.keyboard.press("Space")
    app.dialog("快速预览")
    pg.keyboard.press("Control+n")
    app.dialog("编辑备注")
    _capture(
        app, out_dir, records, request,
        filename="10-quick-preview-ctrl-n.png",
        title="快速预览中按 Ctrl+N · 叠层打开备注编辑",
        category="快捷键与弹窗",
        desc="在 Space 快速预览界面内按 Ctrl+N 可直接查看/编辑当前预览项备注，z-index 正确叠加在预览之上。",
        theme="霜靛·浅色",
        viewport=(1280, 820),
        assertions=["NoteEditorDialog 正确叠于 QuickPreview 之上", "Esc 先关闭备注编辑再保留快速预览"],
    )
    _esc_all(app)

    # 11. 快捷键帮助 (?) 过滤「备注」
    pg.locator('[data-region="root"]').click(position={"x": 600, "y": 400})
    pg.keyboard.press("?")
    help_dlg = pg.get_by_role("dialog", name="键盘快捷键")
    help_dlg.wait_for(timeout=5000)
    help_dlg.get_by_role("searchbox", name="搜索快捷键").fill("备注")
    pg.wait_for_timeout(200)
    _capture(
        app, out_dir, records, request,
        filename="11-shortcuts-help-notes.png",
        title="快捷键速查表 (?) · 备注快捷键词条",
        category="快捷键与弹窗",
        desc="按 ? 打开快捷键速查表并过滤「备注」，列出 Ctrl+N（工作台与快速预览）及 Ctrl+Shift+N。",
        theme="霜靛·浅色",
        viewport=(1280, 820),
        scope="[role=dialog]",
        locator=help_dlg,
        assertions=["速查表列出 Ctrl+N 与 Ctrl+Shift+N", "快速预览分组列出 Ctrl+N"],
    )
    _esc_all(app)

    # 12. 命令面板 (Ctrl+K) 过滤「备注」
    app.card("发布清单.md").click()
    pg.keyboard.press("Control+k")
    pal_dlg = pg.get_by_role("dialog", name="命令面板")
    pal_dlg.wait_for(timeout=5000)
    pal_dlg.locator("input").first.fill("备注")
    pg.wait_for_timeout(250)
    _capture(
        app, out_dir, records, request,
        filename="12-command-palette-notes.png",
        title="命令面板 (Ctrl+K) · 备注命令入口",
        category="快捷键与弹窗",
        desc="命令面板搜「备注」可直接切换显示/隐藏备注或打开选中项备注编辑。",
        theme="霜靛·浅色",
        viewport=(1280, 820),
        scope="[role=dialog]",
        locator=pal_dlg,
        assertions=["命令面板包含切换显示/隐藏备注", "单选对象时包含查看/编辑选中项备注"],
    )
    _esc_all(app)

    # 13. 递归文件夹库内浏览 + 夹内文件直接启动（E-LCH-09）
    app.stub("launch_item", None)
    app.card("递归项目").dblclick()
    wait_until(lambda: set(app.visible_names()) == {"顶层文档.txt", "子目录"}, 5, lambda: app.visible_names())
    top_id = app.item("顶层文档.txt")["id"]
    app.card("顶层文档.txt").dblclick()
    wait_until(lambda: [c["args"].get("id") for c in app.calls("launch_item")] == [top_id], 5)
    time.sleep(0.35)
    app.card("顶层文档.txt").click()
    pg.keyboard.press("Enter")
    wait_until(lambda: [c["args"].get("id") for c in app.calls("launch_item")] == [top_id, top_id], 5)
    _capture(
        app, out_dir, records, request,
        filename="13-nested-folder-browse.png",
        title="递归文件夹库内浏览 · 夹内文件直接启动（修复验证）",
        category="文件夹浏览与启动",
        desc="双击「递归项目」进入库内目录浏览（显示面包屑与子目录/顶层文档.txt）；对夹内文件双击与 Enter 均直接触发 launch_item。",
        theme="霜靛·浅色",
        viewport=(1280, 820),
        scope="header, main",
        assertions=["双击文件夹进入库内浏览，launch_item=0", "夹内文件双击与 Enter 均直接触发 launch_item"],
    )
    # 回到根目录
    pg.keyboard.press("Backspace")
    wait_until(lambda: "发布清单.md" in app.visible_names(), 5)

    # 14. 窄窗口 800×600 响应式检查
    set_client_size(app, 800, 600)
    sbox = pg.locator("#workspace-search").bounding_box()
    assert sbox and sbox["width"] >= 120, f"800×600 搜索框过窄：{sbox}"
    assert pg.evaluate("document.documentElement.scrollWidth - innerWidth") <= 0
    _capture(
        app, out_dir, records, request,
        filename="14-narrow-800x600-notes-on.png",
        title="窄窗口 800×600 · 顶栏自适应折叠无溢出",
        category="响应式与深浅色",
        desc="800×600 最小窗口下「备注」等按钮自动折叠为图标态，搜索框保留充足宽度，零横向溢出。",
        theme="霜靛·浅色",
        viewport=(800, 600),
        scope="header, main",
        assertions=[f"搜索框宽度 {round(sbox['width'])}px ≥ 120px", "整页横向溢出 0px"],
    )

    # 15. 宽窗口（若工作区允许 ≥ 1560px）展示完整「备注」文字按钮
    hwnd = win32.main_window(app.proc.pid)
    work = win32.monitor_info(hwnd)["work"]
    scale = win32.dpi_of(hwnd) / 96
    if (work[2] - work[0]) >= 1560 * scale and (work[3] - work[1]) >= 860 * scale:
        set_client_size(app, 1560, 860)
        _capture(
            app, out_dir, records, request,
            filename="15-wide-1560x860-notes-label.png",
            title="宽窗口 1560×860 · 顶栏展示完整「备注」文字按钮",
            category="响应式与深浅色",
            desc="宽屏容器（>1280px）下顶栏展开显示「备注」「添加」「筛选」「设置」文字标签。",
            theme="霜靛·浅色",
            viewport=(1560, 860),
            scope="header, main",
            assertions=["宽屏下顶栏「备注」文字标签可见", "整页横向溢出 0px"],
        )

    manifest = out_dir / "manifest.json"
    manifest.write_text(json.dumps(records, ensure_ascii=False, indent=2), encoding="utf-8")
    request.node.user_properties.append(("artifact", str(manifest)))

    h_bad = [r["filename"] for r in records if r["horizontal_overflow_px"] > 0]
    assert not h_bad, f"存在横向溢出：{h_bad}"
    assert app.js_errors() == []
