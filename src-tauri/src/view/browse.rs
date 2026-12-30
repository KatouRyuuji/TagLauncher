//! 「打开」时的逐级浏览落点（与 nestedVisibility.ts 的 browseTargetForItem 一致）。
//! 直接在内存索引快照（或测试切片）上零堆分配扫描路径，无需每次双击扫描整张 SQLite 表。

use super::{dir_equals, dir_key, is_under_dir, normalize_dir, parent_dir, trim_dir_seps};
use serde::Serialize;

#[derive(Debug, Clone)]
pub struct PathEntry {
    pub id: i64,
    pub path: String,
    pub is_folder: bool,
    pub hide_from_all: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrowseTarget {
    pub root: String,
    pub dir: Option<String>,
}

/// 借用形态的路径视图条目（供 `SearchIndex` 快照直接迭代，免克隆 50,000 条 `PathEntry`）。
#[derive(Debug, Clone, Copy)]
pub struct PathRef<'a> {
    pub id: i64,
    pub path: &'a str,
    pub is_folder: bool,
    pub hide_from_all: bool,
}

/// 预编译的目录前缀匹配器：外提 `root` 规范化，并以偏移位置分隔符优先剪枝（O(1) 排除同盘符异长路径）。
struct CompiledDirPrefix {
    key: String,
    ascii_only: bool,
}

impl CompiledDirPrefix {
    fn new(root: &str) -> Self {
        let key = dir_key(root);
        let ascii_only = key.is_ascii();
        Self { key, ascii_only }
    }

    #[inline]
    fn has_child(&self, path: &str) -> bool {
        let p = trim_dir_seps(path);
        let rb = self.key.as_bytes();
        let rlen = rb.len();
        if self.ascii_only && p.is_ascii() {
            let pb = p.as_bytes();
            if rlen == 0 {
                return pb.first().is_some_and(|&b| b == b'/' || b == b'\\');
            }
            if pb.len() <= rlen {
                return false;
            }
            // 分隔符优先剪枝：同盘符下 99%+ 非子路径在此处仅用 1 次字节读取即刻淘汰
            let sep = pb[rlen];
            if sep != b'\\' && sep != b'/' {
                return false;
            }
            return pb[..rlen].iter().zip(rb.iter()).all(|(&x, &y)| {
                let nx = if x == b'/' {
                    b'\\'
                } else {
                    x.to_ascii_lowercase()
                };
                nx == y
            });
        }
        is_under_dir(p, &self.key)
    }
}

pub fn has_library_descendants(
    folder_path: &str,
    items: &[PathEntry],
    folder_id: Option<i64>,
) -> bool {
    has_library_descendants_iter(
        folder_path,
        folder_id,
        items.iter().map(|it| PathRef {
            id: it.id,
            path: &it.path,
            is_folder: it.is_folder,
            hide_from_all: it.hide_from_all,
        }),
    )
}

pub fn has_library_descendants_iter<'a>(
    folder_path: &str,
    folder_id: Option<i64>,
    mut items: impl Iterator<Item = PathRef<'a>>,
) -> bool {
    let prefix = CompiledDirPrefix::new(folder_path);
    items.any(|it| folder_id != Some(it.id) && prefix.has_child(it.path))
}

pub fn nearest_browse_root(path: &str, items: &[PathEntry]) -> String {
    nearest_browse_root_with(path, || {
        items.iter().map(|it| PathRef {
            id: it.id,
            path: &it.path,
            is_folder: it.is_folder,
            hide_from_all: it.hide_from_all,
        })
    })
}

pub fn nearest_browse_root_with<'a, I, F>(path: &str, make_iter: F) -> String
where
    I: Iterator<Item = PathRef<'a>>,
    F: Fn() -> I,
{
    let pick = |visible_only: bool| -> Option<String> {
        let mut best: Option<&'a str> = None;
        let mut best_len = 0usize;
        for f in make_iter().filter(|it| it.is_folder && (!visible_only || !it.hide_from_all)) {
            if dir_equals(f.path, path) || is_under_dir(path, f.path) {
                // `/` 与 `\` 均为单字节 ASCII，去尾部斜杠后的字节长度恒等于 `normalize_dir(f.path).len()`；
                // 严格更长才替换，与 TS 的 `>` 一致，同长取先出现者。
                let cand_len = trim_dir_seps(f.path).len();
                if best.is_none() || cand_len > best_len {
                    best = Some(f.path);
                    best_len = cand_len;
                }
            }
        }
        best.map(normalize_dir)
    };
    if let Some(b) = pick(true).or_else(|| pick(false)) {
        return b;
    }
    let parent = parent_dir(path);
    if parent.is_empty() {
        normalize_dir(path)
    } else {
        parent
    }
}

/// `item` 本身也须在 `items` 中（或至少按 id 排除自身）。
pub fn browse_target(
    item: &PathEntry,
    is_missing: bool,
    items: &[PathEntry],
) -> Option<BrowseTarget> {
    browse_target_ref(
        PathRef {
            id: item.id,
            path: &item.path,
            is_folder: item.is_folder,
            hide_from_all: item.hide_from_all,
        },
        is_missing,
        || {
            items.iter().map(|it| PathRef {
                id: it.id,
                path: &it.path,
                is_folder: it.is_folder,
                hide_from_all: it.hide_from_all,
            })
        },
    )
}

/// 零克隆引用版 `browse_target`：直接在 `SearchIndex` 只读快照上完成判定。
/// 只有未失效的文件夹才会进入库内逐级浏览；普通文件（含 `hide_from_all`）一律返回 `None` 直接启动。
pub fn browse_target_ref<'a, I, F>(
    item: PathRef<'a>,
    is_missing: bool,
    make_iter: F,
) -> Option<BrowseTarget>
where
    I: Iterator<Item = PathRef<'a>>,
    F: Fn() -> I,
{
    if is_missing || !item.is_folder {
        return None;
    }
    if item.hide_from_all {
        if !has_library_descendants_iter(item.path, Some(item.id), make_iter()) {
            return None;
        }
        let root = nearest_browse_root_with(item.path, &make_iter);
        let dir = normalize_dir(item.path);
        return Some(BrowseTarget {
            dir: (!dir.is_empty() && !dir_equals(&root, &dir)).then_some(dir),
            root,
        });
    }
    if has_library_descendants_iter(item.path, Some(item.id), make_iter()) {
        return Some(BrowseTarget {
            root: normalize_dir(item.path),
            dir: None,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(id: i64, path: &str, is_folder: bool, hide: bool) -> PathEntry {
        PathEntry {
            id,
            path: path.into(),
            is_folder,
            hide_from_all: hide,
        }
    }

    // 与 nestedVisibility.test.ts 的同名用例对应
    #[test]
    fn folder_enters_browse_and_files_launch_directly() {
        let hidden = e(2, "D:\\Lib\\Folder\\a.txt", false, true);
        let folder = e(1, "D:\\Lib\\Folder", true, false);
        let nested = e(3, "D:\\Lib\\Folder\\Sub", true, true);
        let nested_child = e(4, "D:\\Lib\\Folder\\Sub\\b.txt", false, true);
        let loose = e(5, "D:\\loose.exe", false, false);
        let standalone_folder = e(6, "D:\\Standalone", true, false);
        let items = vec![
            folder.clone(),
            nested.clone(),
            nested_child.clone(),
            hidden.clone(),
            loose.clone(),
            standalone_folder.clone(),
        ];
        assert!(has_library_descendants(&folder.path, &items, Some(1)));
        assert_eq!(
            browse_target(&folder, false, &items),
            Some(BrowseTarget {
                root: "D:\\Lib\\Folder".into(),
                dir: None
            })
        );
        // 隐藏子目录保留最近可见根，便于面包屑逐级返回
        assert_eq!(
            browse_target(&nested, false, &items),
            Some(BrowseTarget {
                root: "D:\\Lib\\Folder".into(),
                dir: Some("D:\\Lib\\Folder\\Sub".into())
            })
        );
        // 普通文件（即使 hide_from_all = true）不劫持为目录浏览，一律直接启动
        assert_eq!(browse_target(&hidden, false, &items), None);
        assert_eq!(browse_target(&nested_child, false, &items), None);
        assert_eq!(browse_target(&loose, false, &items), None);
        // 无库内后代的普通文件夹直接用资源管理器打开
        assert_eq!(browse_target(&standalone_folder, false, &items), None);
        assert_eq!(browse_target(&folder, true, &items), None);
        assert_eq!(
            nearest_browse_root(&hidden.path, &[folder, nested, loose]),
            "D:\\Lib\\Folder"
        );
    }

    #[test]
    fn hidden_root_folder_falls_back_to_self_and_file_launches() {
        let root = e(20, "D:\\Lib\\Docs", true, true);
        let sub = e(21, "D:\\Lib\\Docs\\Sub", true, true);
        let deep = e(22, "D:\\Lib\\Docs\\Sub\\a.txt", false, true);
        let items = vec![root.clone(), sub.clone(), deep.clone()];
        assert_eq!(browse_target(&deep, false, &items), None);
        let t = browse_target(&sub, false, &items).unwrap();
        assert_eq!(t.root, "D:\\Lib\\Docs\\Sub");
        assert_eq!(t.dir, None);
        let rt = browse_target(&root, false, &items).unwrap();
        assert_eq!(rt.root, "D:\\Lib\\Docs");
        assert_eq!(rt.dir, None);

        // 空的隐藏子目录（库内无后代）返回 None，双击直接用系统资源管理器打开而不进入空白浏览页
        let empty_hidden = e(23, "D:\\Lib\\Docs\\Empty", true, true);
        let items_with_empty = vec![root, sub, deep, empty_hidden.clone()];
        assert_eq!(browse_target(&empty_hidden, false, &items_with_empty), None);
    }
}
