//! 主窗浏览视图的筛选与排序（迁移自前端 useItems 的非搜索分支，语义逐条对照）。
//!
//! 管线：视图域（全部 / 收藏 / 最近使用 / 文件柜）→ 标签筛选（正选 AND、反选排除，
//! 后代闭包由前端展开后传入）→ 目录层（关联柜按目录浏览 / 库内逐级浏览）或 All 隐藏夹内对象 →
//! 隐藏失效 → 类型筛选 → 排序（smart 可用冻结的最近使用时间）。
//! 搜索时不排序，改为把标签筛选后的范围交给搜索索引（见 `services::search_index`）。
//!
//! 名称排序与前端 `Intl.Collator("zh-CN", { numeric: true })` 一致（ICU4X 同一 CLDR 规则），
//! 为避免每次排序都做排序规则比较，索引重建时按显示名一次性排好、得到名次（比较为 0 的同名次）。

pub mod browse;
pub mod collation;
#[cfg(test)]
mod corpus_tests;

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::search::engine::{empty_arc_i64, empty_arc_str, type_matches};

/// 视图条目：只含筛选与排序需要的字段（全部采用 `Arc` 引用计数切片共享，跨快照增量重建零堆分配）。
#[derive(Debug, Clone)]
pub struct ViewEntry {
    pub id: i64,
    /// 显示名（别名优先）的排序名次
    pub name_rank: u32,
    pub item_type: Arc<str>,
    pub is_favorite: bool,
    pub is_missing: bool,
    pub hide_from_all: bool,
    pub last_used_at: Option<Arc<str>>,
    pub created_at: Arc<str>,
    pub fs_created_at: Option<i64>,
    pub fs_modified_at: Option<i64>,
    /// `dirKey(parentDir(path))`
    pub parent_key: Arc<str>,
    pub tag_ids: Arc<[i64]>,
}

impl Default for ViewEntry {
    fn default() -> Self {
        Self {
            id: 0,
            name_rank: 0,
            item_type: empty_arc_str(),
            is_favorite: false,
            is_missing: false,
            hide_from_all: false,
            last_used_at: None,
            created_at: empty_arc_str(),
            fs_created_at: None,
            fs_modified_at: None,
            parent_key: empty_arc_str(),
            tag_ids: empty_arc_i64(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    All,
    Favorites,
    Recent,
    /// 文件柜：成员（任意顺序，结果按索引顺序）与关联文件夹
    Cabinet {
        members: Vec<i64>,
        linked_folder: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct ViewParams {
    pub scope: Scope,
    /// 每个正选标签的命中集合（直接标签模式 = 仅自身；后代模式 = 自身 ∪ 后代）
    pub selected_groups: Vec<Vec<i64>>,
    pub excluded_groups: Vec<Vec<i64>>,
    pub type_filter: String,
    pub hide_missing: bool,
    pub sort_mode: String,
    pub show_nested_contents: bool,
    pub library_browse_root: Option<String>,
    pub library_browse_dir: Option<String>,
    pub cabinet_dir: Option<String>,
    pub cabinet_flat: bool,
    pub has_search: bool,
}

impl Default for ViewParams {
    fn default() -> Self {
        Self {
            scope: Scope::All,
            selected_groups: Vec::new(),
            excluded_groups: Vec::new(),
            type_filter: "all".into(),
            hide_missing: false,
            sort_mode: "smart".into(),
            show_nested_contents: false,
            library_browse_root: None,
            library_browse_dir: None,
            cabinet_dir: None,
            cabinet_flat: false,
            has_search: false,
        }
    }
}

/// 冻结的最近使用时间：id → 快照值（None = 当时未用过）。
pub type FrozenKeys = HashMap<i64, Option<Arc<str>>>;

#[derive(Debug, Clone, PartialEq)]
pub enum ViewPlan {
    /// 浏览：已排好的 ID
    Browse(Vec<i64>),
    /// 搜索：交给搜索索引的范围（None = 全部对象）
    Search(Option<Vec<i64>>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ViewOutput {
    pub plan: ViewPlan,
    /// 关联柜当前浏览目录（不按目录浏览时为 None）
    pub browse_dir: Option<String>,
}

/// 库统计快照结果（供 `SearchIndex::library_stats` 与基准测试共用）。
#[derive(Debug, Clone, Default)]
pub struct ComputedStats {
    pub total: usize,
    pub favorites: usize,
    pub recent: usize,
    pub untagged: usize,
    pub missing_ids: Vec<i64>,
    pub tag_counts: Vec<(i64, usize)>,
}

// ------------------------------------------------------------------ 路径（与 cabinetBrowse.ts 一致，零分配比较）

#[inline]
pub(crate) fn trim_dir_seps(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
}

#[inline(always)]
fn norm_ascii_dir_byte(b: u8) -> u8 {
    if b == b'/' {
        b'\\'
    } else {
        b.to_ascii_lowercase()
    }
}

fn dir_chars_lower(s: &str) -> impl Iterator<Item = char> + '_ {
    trim_dir_seps(s)
        .chars()
        .flat_map(|c| (if c == '/' { '\\' } else { c }).to_lowercase())
}

/// 零堆分配判断两个目录路径在规范化（`/`→`\`、去尾部斜杠、Unicode 小写）后是否完全相等。
pub(crate) fn dir_equals(a: &str, b: &str) -> bool {
    let pa = trim_dir_seps(a);
    let pb = trim_dir_seps(b);
    if pa.is_ascii() && pb.is_ascii() {
        let ba = pa.as_bytes();
        let bb = pb.as_bytes();
        if ba.len() != bb.len() {
            return false;
        }
        return ba
            .iter()
            .zip(bb.iter())
            .all(|(&x, &y)| norm_ascii_dir_byte(x) == norm_ascii_dir_byte(y));
    }
    if let (Some(&b0), Some(&b1)) = (pa.as_bytes().first(), pb.as_bytes().first()) {
        if b0 < 0x80 && b1 < 0x80 && norm_ascii_dir_byte(b0) != norm_ascii_dir_byte(b1) {
            return false;
        }
    }
    dir_chars_lower(pa).eq(dir_chars_lower(pb))
}

/// `normalizeDir`：Windows 路径统一为 `\`，POSIX 绝对路径（`/Users/...`）保留 `/`，去掉末尾分隔符
pub fn normalize_dir(path: &str) -> String {
    if path.starts_with('/') && !path.starts_with("//") {
        let trimmed = trim_dir_seps(path);
        if trimmed.is_empty() {
            return "/".to_string();
        }
        if !trimmed.as_bytes().contains(&b'\\') {
            return trimmed.to_string();
        }
        return trimmed.replace('\\', "/");
    }
    let trimmed = trim_dir_seps(path);
    if !trimmed.as_bytes().contains(&b'/') {
        return trimmed.to_string();
    }
    trimmed.replace('/', "\\")
}

pub fn dir_key(path: &str) -> String {
    let trimmed = trim_dir_seps(path);
    if trimmed.is_ascii() {
        let mut out = String::with_capacity(trimmed.len());
        for &b in trimmed.as_bytes() {
            out.push(norm_ascii_dir_byte(b) as char);
        }
        return out;
    }
    dir_chars_lower(trimmed).collect()
}

pub fn parent_dir(path: &str) -> String {
    let trimmed = trim_dir_seps(path);
    match trimmed.rfind(['/', '\\']) {
        Some(0) if trimmed.starts_with('/') && !trimmed.starts_with("//") => "/".to_string(),
        Some(i) => normalize_dir(&trimmed[..i]),
        None => String::new(),
    }
}

/// 零堆分配判断 `path` 是否位于 `root` 目录下（与 `dir_key(path).starts_with(&format!("{}\\", dir_key(root)))` 完全等价）。
pub(crate) fn is_under_dir(path: &str, root: &str) -> bool {
    let p = trim_dir_seps(path);
    let r = trim_dir_seps(root);
    if p.is_ascii() && r.is_ascii() {
        let pb = p.as_bytes();
        let rb = r.as_bytes();
        if rb.is_empty() {
            return pb.first().is_some_and(|&b| b == b'/' || b == b'\\');
        }
        if pb.len() <= rb.len() {
            return false;
        }
        let sep = pb[rb.len()];
        if sep != b'\\' && sep != b'/' {
            return false;
        }
        return pb[..rb.len()]
            .iter()
            .zip(rb.iter())
            .all(|(&x, &y)| norm_ascii_dir_byte(x) == norm_ascii_dir_byte(y));
    }
    if let (Some(&b0), Some(&b1)) = (p.as_bytes().first(), r.as_bytes().first()) {
        if b0 < 0x80 && b1 < 0x80 && norm_ascii_dir_byte(b0) != norm_ascii_dir_byte(b1) {
            return false;
        }
    }
    let mut p_it = dir_chars_lower(p);
    for rc in dir_chars_lower(r) {
        if p_it.next() != Some(rc) {
            return false;
        }
    }
    p_it.next() == Some('\\')
}

/// `currentBrowseDir`
pub fn current_browse_dir(root: &str, dir: Option<&str>) -> String {
    match dir {
        Some(d) if is_under_dir(d, root) => normalize_dir(d),
        _ => normalize_dir(root),
    }
}

pub fn parent_key_of(path: &str) -> String {
    let trimmed = trim_dir_seps(path);
    match trimmed.rfind(['/', '\\']) {
        Some(i) => dir_key(&trimmed[..i]),
        None => String::new(),
    }
}

// ------------------------------------------------------------------ 筛选加速结构

pub(crate) enum CompiledTagGroup {
    Empty,
    One(i64),
    Mask128(u128),
    Bits4096(Box<[u64; 64]>),
    Sorted(Vec<i64>),
}

impl CompiledTagGroup {
    pub(crate) fn compile(group: &[i64]) -> Self {
        match group {
            [] => Self::Empty,
            [only] => Self::One(*only),
            _ => {
                if group.iter().all(|&t| (0..128).contains(&t)) {
                    let mut mask = 0u128;
                    for &t in group {
                        mask |= 1u128 << (t as u32);
                    }
                    return Self::Mask128(mask);
                }
                if group.iter().all(|&t| (0..4096).contains(&t)) {
                    let mut bits = Box::new([0u64; 64]);
                    for &t in group {
                        let u = t as usize;
                        bits[u >> 6] |= 1u64 << (u & 63);
                    }
                    return Self::Bits4096(bits);
                }
                let mut sorted = group.to_vec();
                sorted.sort_unstable();
                sorted.dedup();
                Self::Sorted(sorted)
            }
        }
    }

    #[inline]
    pub(crate) fn matches(&self, item_tags: &[i64]) -> bool {
        if item_tags.is_empty() {
            return false;
        }
        match self {
            Self::Empty => false,
            Self::One(target) => item_tags.contains(target),
            Self::Mask128(mask) => item_tags
                .iter()
                .any(|&t| (0..128).contains(&t) && ((*mask >> (t as u32)) & 1) != 0),
            Self::Bits4096(bits) => item_tags.iter().any(|&t| {
                if !(0..4096).contains(&t) {
                    return false;
                }
                let u = t as usize;
                ((bits[u >> 6] >> (u & 63)) & 1) != 0
            }),
            Self::Sorted(sorted) => item_tags.iter().any(|t| sorted.binary_search(t).is_ok()),
        }
    }
}

pub(crate) enum MemberSet {
    Empty,
    Dense(Vec<u64>),
    Sparse(HashSet<i64>),
}

impl MemberSet {
    pub(crate) fn build(members: &[i64]) -> Self {
        if members.is_empty() {
            return Self::Empty;
        }
        let mut max_id = 0i64;
        let mut all_non_neg = true;
        for &id in members {
            if id < 0 {
                all_non_neg = false;
                break;
            }
            if id > max_id {
                max_id = id;
            }
        }
        if all_non_neg && max_id <= 524_288 {
            let mut bits = vec![0u64; (max_id as usize + 1).div_ceil(64)];
            for &id in members {
                let u = id as usize;
                bits[u >> 6] |= 1u64 << (u & 63);
            }
            Self::Dense(bits)
        } else {
            Self::Sparse(members.iter().copied().collect())
        }
    }

    #[inline]
    pub(crate) fn contains(&self, id: i64) -> bool {
        match self {
            Self::Empty => false,
            Self::Dense(bits) => {
                if id < 0 {
                    return false;
                }
                let u = id as usize;
                let word = u >> 6;
                word < bits.len() && ((bits[word] >> (u & 63)) & 1) != 0
            }
            Self::Sparse(set) => set.contains(&id),
        }
    }
}

// ------------------------------------------------------------------ 排序（与 itemQuery.compareItems 一致）

#[inline]
fn type_order(t: &str) -> u32 {
    match t {
        "folder" => 0,
        "image" => 1,
        "audio" => 2,
        "video" => 3,
        "text" => 4,
        "document" => 5,
        "exe" => 6,
        "bat" => 7,
        "ps1" => 8,
        _ => 9,
    }
}

/// 将 `Option<i64>` 文件时间戳编码为单调无分支 `u64` 排序键（`None` 恒排末尾 `u64::MAX`）。
#[inline(always)]
fn encode_file_time(t: Option<i64>, newest_first: bool) -> u64 {
    match t {
        None => u64::MAX,
        Some(v) => {
            let ordered = (v as u64) ^ (1u64 << 63);
            let dir = if newest_first { !ordered } else { ordered };
            dir.min(u64::MAX - 1)
        }
    }
}

/// 将任意字节串前 16 字节内联打包为大端 `u128` 寄存器键（不足 16 字节右侧补 `0`）：
/// 因 `0u8` 为最小字节值，任意两个字节串只要 `prefix16` 不等，其 `u128` 大小关系与字节字典序 **100% 严格等价**；
/// 仅当 `prefix16` 相等（例如同一分钟内的时间戳）时才回退比较完整切片，彻底消除 `O(N log N)` 排序中的随机堆指针解引用。
#[inline(always)]
fn prefix16_be(s: &[u8]) -> u128 {
    let mut buf = [0u8; 16];
    let n = s.len().min(16);
    buf[..n].copy_from_slice(&s[..n]);
    u128::from_be_bytes(buf)
}

#[derive(Clone, Copy)]
struct TsKey<'a> {
    p16: u128,
    tie: u64,
    id: i64,
    full: &'a [u8],
}

impl<'a> TsKey<'a> {
    #[inline(always)]
    fn new(full: &'a [u8], tie: u64, id: i64) -> Self {
        Self {
            p16: prefix16_be(full),
            tie,
            id,
            full,
        }
    }

    #[inline(always)]
    fn cmp_desc(&self, other: &Self) -> Ordering {
        other
            .p16
            .cmp(&self.p16)
            .then_with(|| {
                if self.full.len() > 16 || other.full.len() > 16 || self.full.len() != other.full.len() {
                    other.full.cmp(self.full)
                } else {
                    Ordering::Equal
                }
            })
            .then_with(|| self.tie.cmp(&other.tie))
    }

    #[inline(always)]
    fn cmp_asc(&self, other: &Self) -> Ordering {
        self.p16
            .cmp(&other.p16)
            .then_with(|| {
                if self.full.len() > 16 || other.full.len() > 16 || self.full.len() != other.full.len() {
                    self.full.cmp(other.full)
                } else {
                    Ordering::Equal
                }
            })
            .then_with(|| self.tie.cmp(&other.tie))
    }
}

#[inline(always)]
fn pack_tie(name_rank: u32, ord: u32) -> u64 {
    ((name_rank as u64) << 32) | (ord as u64)
}

#[inline(always)]
fn ts_bytes(a: &Option<Arc<str>>) -> &[u8] {
    a.as_deref().unwrap_or("").as_bytes()
}

#[inline(always)]
fn resolved_used_bytes<'a>(e: &'a ViewEntry, frozen: Option<&'a FrozenKeys>) -> &'a [u8] {
    match frozen.and_then(|f| f.get(&e.id)) {
        Some(v) => v.as_deref().unwrap_or("").as_bytes(),
        None => ts_bytes(&e.last_used_at),
    }
}

// ------------------------------------------------------------------ 管线

/// 跑一次视图管线。`entries` 为索引顺序（与后端 get_items / get_cabinet_items 的 ITEM_ORDER 一致）。
pub fn run_view(
    entries: &[ViewEntry],
    params: &ViewParams,
    frozen: Option<&FrozenKeys>,
) -> ViewOutput {
    let has_tags = !params.selected_groups.is_empty() || !params.excluded_groups.is_empty();

    // 全局无标签筛选搜索：范围即全库（None），零遍历直接返回
    if params.has_search && params.scope == Scope::All && !has_tags {
        return ViewOutput {
            plan: ViewPlan::Search(None),
            browse_dir: None,
        };
    }

    let members = match &params.scope {
        Scope::Cabinet { members, .. } => Some(MemberSet::build(members)),
        _ => None,
    };
    let sel_groups: Vec<CompiledTagGroup> = params
        .selected_groups
        .iter()
        .map(|g| CompiledTagGroup::compile(g))
        .collect();
    let exc_groups: Vec<CompiledTagGroup> = params
        .excluded_groups
        .iter()
        .map(|g| CompiledTagGroup::compile(g))
        .collect();

    let scope_and_tag_ok = |e: &ViewEntry| -> bool {
        let in_scope = match &params.scope {
            Scope::All => true,
            Scope::Favorites => e.is_favorite,
            Scope::Recent => e.last_used_at.as_deref().is_some_and(|s| !s.is_empty()),
            Scope::Cabinet { .. } => members.as_ref().is_some_and(|m| m.contains(e.id)),
        };
        in_scope
            && sel_groups.iter().all(|g| g.matches(&e.tag_ids))
            && !exc_groups.iter().any(|g| g.matches(&e.tag_ids))
    };

    if params.has_search {
        let scoped_ids: Vec<i64> = entries
            .iter()
            .filter(|e| scope_and_tag_ok(e))
            .map(|e| e.id)
            .collect();
        return ViewOutput {
            plan: ViewPlan::Search(Some(scoped_ids)),
            browse_dir: None,
        };
    }

    let browse_dir = match &params.scope {
        Scope::Cabinet {
            linked_folder: Some(root),
            ..
        } if !params.cabinet_flat && !has_tags => {
            Some(current_browse_dir(root, params.cabinet_dir.as_deref()))
        }
        _ => None,
    };
    let library_dir = match &params.library_browse_root {
        Some(root) if !has_tags => Some(current_browse_dir(
            root,
            params.library_browse_dir.as_deref(),
        )),
        _ => None,
    };
    let reveal_nested = params.show_nested_contents
        || has_tags
        || params.scope != Scope::All
        || params.library_browse_root.is_some();
    let layer_key = browse_dir
        .as_deref()
        .or(library_dir.as_deref())
        .map(dir_key);
    let all_types = params.type_filter.is_empty() || params.type_filter == "all";
    let hide_missing = params.hide_missing;

    let passes_all = |e: &ViewEntry| -> bool {
        if !scope_and_tag_ok(e) {
            return false;
        }
        let layer_ok = match &layer_key {
            Some(k) => e.parent_key.as_ref() == k.as_str(),
            None => reveal_nested || !e.hide_from_all,
        };
        layer_ok
            && !(hide_missing && e.is_missing)
            && (all_types || type_matches(&e.item_type, &params.type_filter))
    };

    let live = params.scope == Scope::Recent || params.sort_mode == "recent";
    let frozen = if live { None } else { frozen };

    let ids = match params.sort_mode.as_str() {
        "name" => {
            let mut keys: Vec<(u64, i64)> = Vec::new();
            let mut ord = 0u32;
            for e in entries {
                if passes_all(e) {
                    keys.push((pack_tie(e.name_rank, ord), e.id));
                    ord += 1;
                }
            }
            keys.sort_unstable_by_key(|k| k.0);
            keys.into_iter().map(|k| k.1).collect()
        }
        "name-desc" => {
            let mut keys: Vec<(u64, i64)> = Vec::new();
            let mut ord = 0u32;
            for e in entries {
                if passes_all(e) {
                    keys.push((pack_tie(u32::MAX - e.name_rank, ord), e.id));
                    ord += 1;
                }
            }
            keys.sort_unstable_by_key(|k| k.0);
            keys.into_iter().map(|k| k.1).collect()
        }
        "type" => {
            let mut keys: Vec<(u64, u32, i64)> = Vec::new();
            let mut ord = 0u32;
            for e in entries {
                if passes_all(e) {
                    let primary = ((type_order(&e.item_type) as u64) << 32) | (e.name_rank as u64);
                    keys.push((primary, ord, e.id));
                    ord += 1;
                }
            }
            keys.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            keys.into_iter().map(|k| k.2).collect()
        }
        "fs-created" | "fs-created-asc" => {
            let newest = params.sort_mode == "fs-created";
            let mut keys: Vec<(u64, u64, i64)> = Vec::new();
            let mut ord = 0u32;
            for e in entries {
                if passes_all(e) {
                    keys.push((
                        encode_file_time(e.fs_created_at, newest),
                        pack_tie(e.name_rank, ord),
                        e.id,
                    ));
                    ord += 1;
                }
            }
            keys.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            keys.into_iter().map(|k| k.2).collect()
        }
        "fs-modified" | "fs-modified-asc" => {
            let newest = params.sort_mode == "fs-modified";
            let mut keys: Vec<(u64, u64, i64)> = Vec::new();
            let mut ord = 0u32;
            for e in entries {
                if passes_all(e) {
                    keys.push((
                        encode_file_time(e.fs_modified_at, newest),
                        pack_tie(e.name_rank, ord),
                        e.id,
                    ));
                    ord += 1;
                }
            }
            keys.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            keys.into_iter().map(|k| k.2).collect()
        }
        "added" => {
            let mut keys: Vec<TsKey<'_>> = Vec::new();
            let mut ord = 0u32;
            for e in entries {
                if passes_all(e) {
                    keys.push(TsKey::new(
                        e.created_at.as_bytes(),
                        pack_tie(e.name_rank, ord),
                        e.id,
                    ));
                    ord += 1;
                }
            }
            keys.sort_unstable_by(TsKey::cmp_desc);
            keys.into_iter().map(|k| k.id).collect()
        }
        "added-desc" => {
            let mut keys: Vec<TsKey<'_>> = Vec::new();
            let mut ord = 0u32;
            for e in entries {
                if passes_all(e) {
                    keys.push(TsKey::new(
                        e.created_at.as_bytes(),
                        pack_tie(e.name_rank, ord),
                        e.id,
                    ));
                    ord += 1;
                }
            }
            keys.sort_unstable_by(TsKey::cmp_asc);
            keys.into_iter().map(|k| k.id).collect()
        }
        "recent" => {
            let mut used_bucket: Vec<TsKey<'_>> = Vec::new();
            let mut unused_bucket: Vec<(u64, i64)> = Vec::new();
            let mut ord = 0u32;
            for e in entries {
                if passes_all(e) {
                    let tie = pack_tie(e.name_rank, ord);
                    ord += 1;
                    let u = ts_bytes(&e.last_used_at);
                    if u.is_empty() {
                        unused_bucket.push((tie, e.id));
                    } else {
                        used_bucket.push(TsKey::new(u, tie, e.id));
                    }
                }
            }
            used_bucket.sort_unstable_by(TsKey::cmp_desc);
            unused_bucket.sort_unstable_by_key(|k| k.0);
            let mut out = Vec::with_capacity(used_bucket.len() + unused_bucket.len());
            out.extend(used_bucket.into_iter().map(|k| k.id));
            out.extend(unused_bucket.into_iter().map(|k| k.1));
            out
        }
        _ => {
            let mut favs: Vec<TsKey<'_>> = Vec::new();
            let mut used_non_favs: Vec<TsKey<'_>> = Vec::new();
            let mut unused_non_favs: Vec<(u64, i64)> = Vec::new();
            let mut ord = 0u32;
            for e in entries {
                if passes_all(e) {
                    let tie = pack_tie(e.name_rank, ord);
                    ord += 1;
                    let u = resolved_used_bytes(e, frozen);
                    if e.is_favorite {
                        favs.push(TsKey::new(u, tie, e.id));
                    } else if u.is_empty() {
                        unused_non_favs.push((tie, e.id));
                    } else {
                        used_non_favs.push(TsKey::new(u, tie, e.id));
                    }
                }
            }
            favs.sort_unstable_by(TsKey::cmp_desc);
            used_non_favs.sort_unstable_by(TsKey::cmp_desc);
            unused_non_favs.sort_unstable_by_key(|k| k.0);
            let mut out =
                Vec::with_capacity(favs.len() + used_non_favs.len() + unused_non_favs.len());
            out.extend(favs.into_iter().map(|k| k.id));
            out.extend(used_non_favs.into_iter().map(|k| k.id));
            out.extend(unused_non_favs.into_iter().map(|k| k.1));
            out
        }
    };

    ViewOutput {
        plan: ViewPlan::Browse(ids),
        browse_dir,
    }
}

/// 在只读视图切片上高效计算全库计数与标签闭包计数。
/// 对常规正整数标签 ID（`0..16384`）采用平坦数组与世代去重，免除每对象 `Vec` 排序与 `HashMap` 哈希。
pub fn compute_library_stats(
    views: &[ViewEntry],
    tag_groups: &[(i64, Vec<i64>)],
) -> ComputedStats {
    const DENSE_LIMIT: i64 = 16_384;
    let mut max_tid = 0i64;
    let mut dense_ok = true;
    for &(tag, ref members) in tag_groups {
        if !(0..DENSE_LIMIT).contains(&tag) {
            dense_ok = false;
            break;
        }
        max_tid = max_tid.max(tag);
        for &m in members {
            if !(0..DENSE_LIMIT).contains(&m) {
                dense_ok = false;
                break;
            }
            max_tid = max_tid.max(m);
        }
        if !dense_ok {
            break;
        }
    }
    if dense_ok {
        for v in views {
            for &t in v.tag_ids.iter() {
                if !(0..DENSE_LIMIT).contains(&t) {
                    dense_ok = false;
                    break;
                }
                if t > max_tid {
                    max_tid = t;
                }
            }
            if !dense_ok {
                break;
            }
        }
    }

    if dense_ok {
        let len = (max_tid as usize) + 1;
        let mut owners: Vec<Vec<u16>> = vec![Vec::new(); len];
        let mut has_group = vec![false; len];
        for (tag, members) in tag_groups {
            let owner = *tag as u16;
            for &m in members {
                let idx = m as usize;
                has_group[idx] = true;
                owners[idx].push(owner);
            }
        }
        for list in &mut owners {
            if list.len() > 1 {
                list.sort_unstable();
                list.dedup();
            }
        }

        let mut counts = vec![0usize; len];
        let mut seen_epoch = vec![0u32; len];
        let mut stats = ComputedStats::default();
        for (row_idx, v) in views.iter().enumerate() {
            stats.total += 1;
            stats.favorites += usize::from(v.is_favorite);
            stats.recent += usize::from(v.last_used_at.as_deref().is_some_and(|s| !s.is_empty()));
            if v.is_missing {
                stats.missing_ids.push(v.id);
            }
            match v.tag_ids.as_ref() {
                [] => {
                    stats.untagged += 1;
                }
                [only] => {
                    let ti = *only as usize;
                    if has_group[ti] {
                        for &o in &owners[ti] {
                            counts[o as usize] += 1;
                        }
                    } else {
                        counts[ti] += 1;
                    }
                }
                many => {
                    let epoch = (row_idx as u32).wrapping_add(1);
                    for &t in many {
                        let ti = t as usize;
                        if has_group[ti] {
                            for &o in &owners[ti] {
                                let oi = o as usize;
                                if seen_epoch[oi] != epoch {
                                    seen_epoch[oi] = epoch;
                                    counts[oi] += 1;
                                }
                            }
                        } else if seen_epoch[ti] != epoch {
                            seen_epoch[ti] = epoch;
                            counts[ti] += 1;
                        }
                    }
                }
            }
        }
        stats.tag_counts = counts
            .into_iter()
            .enumerate()
            .filter(|&(_, c)| c > 0)
            .map(|(tid, c)| (tid as i64, c))
            .collect();
        return stats;
    }

    let mut owners: HashMap<i64, Vec<i64>> = HashMap::new();
    for (tag, members) in tag_groups {
        for m in members {
            owners.entry(*m).or_default().push(*tag);
        }
    }
    let mut tag_counts: HashMap<i64, usize> = HashMap::new();
    let mut stats = ComputedStats::default();
    let mut credited: Vec<i64> = Vec::new();
    for v in views.iter() {
        stats.total += 1;
        stats.favorites += usize::from(v.is_favorite);
        stats.recent += usize::from(v.last_used_at.as_deref().is_some_and(|s| !s.is_empty()));
        stats.untagged += usize::from(v.tag_ids.is_empty());
        if v.is_missing {
            stats.missing_ids.push(v.id);
        }
        credited.clear();
        for t in v.tag_ids.iter() {
            match owners.get(t) {
                Some(os) => credited.extend(os),
                None => credited.push(*t),
            }
        }
        credited.sort_unstable();
        credited.dedup();
        for t in &credited {
            *tag_counts.entry(*t).or_default() += 1;
        }
    }
    stats.tag_counts = tag_counts.into_iter().collect();
    stats.tag_counts.sort_unstable();
    stats
}

#[cfg(test)]
mod hide_from_all_tests {
    use super::*;

    fn entry(id: i64, hide: bool) -> ViewEntry {
        ViewEntry {
            id,
            name_rank: id as u32,
            hide_from_all: hide,
            created_at: "2026-01-01".into(),
            ..ViewEntry::default()
        }
    }

    fn ids(entries: &[ViewEntry], show: bool) -> Vec<i64> {
        let mut params = ViewParams::default();
        params.show_nested_contents = show;
        params.sort_mode = "name".into();
        match run_view(entries, &params, None).plan {
            ViewPlan::Browse(ids) => ids,
            other => panic!("expected browse, got {other:?}"),
        }
    }

    #[test]
    fn all_view_toggle_hides_and_reveals_nested_items() {
        let entries = [entry(1, false), entry(2, true), entry(3, false)];
        assert_eq!(ids(&entries, false), vec![1, 3], "关上只列出未打标的项");
        assert_eq!(ids(&entries, true), vec![1, 2, 3], "打开后夹内文件重新出现");
        assert_eq!(ids(&entries, false), vec![1, 3], "再关上不丢数据、只藏列表");
    }
}
