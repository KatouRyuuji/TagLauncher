use super::tag::Tag;
use serde::{Deserialize, Serialize};

/// 项目（文件/文件夹）数据结构
/// 与前端 TypeScript 的 Item 接口一一对应
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Item {
    pub id: i64,
    pub name: String,
    pub path: String,
    #[serde(rename = "type")]
    pub item_type: String,
    pub icon_path: Option<String>,
    /// 后端在内存分页/快搜阶段直出的已落盘自动图标或缩略图缓存路径；
    /// 与用户自定义 `icon_path` 严格隔离（不改变右键菜单“清除缩略图”与数据库存储语义）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_icon_path: Option<String>,
    pub created_at: String,
    pub last_used_at: Option<String>,
    pub is_favorite: bool,
    /// 对象的文件当前是否丢失（删除/离线/跨盘移动且无法重定位）。
    pub is_missing: bool,
    /// 用户备注（纯文本，未填写为 None）。
    pub note: Option<String>,
    /// 文件系统创建时间（Unix 秒，UTC；取不到为 None）。
    pub fs_created_at: Option<i64>,
    /// 文件系统修改时间（Unix 秒，UTC；取不到为 None）。
    pub fs_modified_at: Option<i64>,
    /// 默认不出现在 All 总览（递归导入的夹内文件 / 中间目录）。旧行默认 false。
    #[serde(default)]
    pub hide_from_all: bool,
    /// 显示别名（F07）：只影响显示与搜索；磁盘名仍是 `name`。未设为 None。
    #[serde(default)]
    pub alias: Option<String>,
}

/// 带标签的项目（用于前端展示）
#[derive(Debug, Serialize, Deserialize)]
pub struct ItemWithTags {
    #[serde(flatten)]
    pub item: Item,
    pub tags: Vec<Tag>,
}
