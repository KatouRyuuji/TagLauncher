"""启动对象补充（E-LCH-04/07）。真实打开外部窗口的 LCH-03/08 在 tests/window（physical_input）。"""
from __future__ import annotations

import time

import pytest

from harness import files
from harness.app import wait_until
from tests.ui.conftest import add_via_menu, folder_dialog_confirm


@pytest.mark.case("E-LCH-04")
def test_double_click_folder_launches_by_id(app, sandbox):
    d = sandbox.files / "要打开的目录"
    d.mkdir()
    app.seed([d])
    app.stub("launch_item", None)  # 不真正拉起资源管理器
    iid = app.item("要打开的目录")["id"]
    app.card("要打开的目录").dblclick()
    calls = app.wait_ipc("launch_item")
    assert [c["args"].get("id") for c in calls] == [iid], calls
    assert app.page.get_by_role("dialog").count() == 0


@pytest.mark.case("E-LCH-09")
def test_nested_folder_browses_and_inner_file_launches(app, sandbox):
    """递归导入的夹内文件（hide_from_all）在库内浏览与搜索中，双击/Enter/启动按钮均直接启动而非卡在目录浏览。"""
    root = sandbox.files / "递归项目"
    files.write(root / "顶层文档.txt", "hello")
    files.write(root / "子目录" / "深层文档.txt", "world")
    add_via_menu(app, "添加文件夹…", [root])
    folder_dialog_confirm(app, "两者都加入")
    wait_until(lambda: len(app.items()) == 4, 8)
    assert app.item("顶层文档.txt")["hide_from_all"] is True
    assert app.item("深层文档.txt")["hide_from_all"] is True

    app.stub("launch_item", None)
    # 根文件夹双击进入库内目录浏览，不触发外部启动
    app.card("递归项目").dblclick()
    wait_until(lambda: set(app.visible_names()) == {"顶层文档.txt", "子目录"}, 5, lambda: app.visible_names())
    assert app.calls("launch_item") == []

    # 夹内文件：双击、Enter、卡片启动按钮均触发 launch_item
    top_id = app.item("顶层文档.txt")["id"]
    app.card("顶层文档.txt").dblclick()
    wait_until(lambda: [c["args"].get("id") for c in app.calls("launch_item")] == [top_id], 5)

    time.sleep(0.35)
    app.card("顶层文档.txt").click()
    app.page.keyboard.press("Enter")
    wait_until(lambda: [c["args"].get("id") for c in app.calls("launch_item")] == [top_id, top_id], 5)

    time.sleep(0.35)
    app.card("顶层文档.txt").get_by_role("button", name="打开 顶层文档.txt").click(force=True)
    wait_until(lambda: [c["args"].get("id") for c in app.calls("launch_item")] == [top_id, top_id, top_id], 5)

    # 子文件夹继续进入下一层浏览，且其内文件同样直接启动
    app.card("子目录").dblclick()
    wait_until(lambda: app.visible_names() == ["深层文档.txt"], 5, lambda: app.visible_names())
    deep_id = app.item("深层文档.txt")["id"]
    app.card("深层文档.txt").dblclick()
    wait_until(lambda: [c["args"].get("id") for c in app.calls("launch_item")][-1:] == [deep_id], 5)

    # 搜索命中 hide_from_all 文件同样直接启动，而不是跳转目录浏览
    search = app.page.locator("#workspace-search")
    search.fill("深层文档")
    wait_until(lambda: app.visible_names() == ["深层文档.txt"], 8, lambda: app.visible_names())
    time.sleep(0.35)
    before_len = len(app.calls("launch_item"))
    app.card("深层文档.txt").dblclick()
    wait_until(lambda: len(app.calls("launch_item")) == before_len + 1, 5)
    assert app.calls("launch_item")[-1]["args"].get("id") == deep_id


@pytest.mark.case("E-LCH-07")
def test_multi_select_enter_launches_primary_only(app, sandbox):
    """产品设计：Enter/右键“打开”只启动主选中项（itemActionCopy.ts 明确不承诺批量启动）。"""
    ps = [files.marker_exe(sandbox.files / "batch" / f"批{i}.exe") for i in range(3)]
    app.seed(ps)
    app.card("批0.exe").click()
    app.card("批1.exe").click(modifiers=["Control"])
    app.card("批2.exe").click(modifiers=["Control"])
    assert len(app.selected_ids()) == 3
    app.page.keyboard.press("Enter")
    wait_until(lambda: sum(files.marker_of(p).exists() for p in ps) >= 1, 10)
    time.sleep(2)
    assert sum(files.marker_of(p).exists() for p in ps) == 1, "多选 Enter 只应启动一个"


@pytest.mark.case("E-LCH-07")
def test_one_failure_does_not_block_others(app, sandbox):
    ok1 = files.marker_exe(sandbox.files / "mix" / "好一.exe")
    bad = files.write(sandbox.files / "mix" / "坏.bat", "x")
    ok2 = files.marker_exe(sandbox.files / "mix" / "好二.exe")
    app.seed([ok1, bad, ok2])
    bad.unlink()
    errs = 0
    for p in (ok1, bad, ok2):
        if app.invoke_error("launch_item", {"id": app.item(p.name)["id"]}):
            errs += 1
    assert errs == 1
    files.wait_marker(ok1)
    files.wait_marker(ok2)
    assert app.proc.poll() is None
