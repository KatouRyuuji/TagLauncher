//! 搜索打分与排序（主窗与快速搜索窗共用的唯一实现）。
//!
//! 语义逐条复刻迁移前的前端 `src/lib/search.ts`（对照语料 tests/fixtures/search_corpus.json）：
//! - 表达式：`&&` 与、`||` 或、`!!` 排除（左结合，可一元）、括号、空白=隐式或、`@词` 严格全名；
//! - 每个词项先按同义词等价类展开；名称/别名/标签各有「小写原文、全拼、首字母、英文分词」四个字段；
//! - 强命中（2）：前缀（原文/全拼/首字母）、CJK 子串、英文低容错（编辑距离 ≤1）、路径前缀；
//!   弱命中（1）：英文首字母缩写 / 连写子序列、备注子串（仅「全部」范围）；
//! - 排序：收藏强 → 收藏弱 → 其余强 → 其余弱，桶内保持索引顺序。
//!
//! 字符串规则按 JS 口径实现（`\s` 空白集合、`trim`、UTF-16 下标），保证与旧实现同结果。

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

use super::pinyin;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    All,
    Name,
    Tag,
}

impl Mode {
    pub fn parse(s: &str) -> Self {
        match s {
            "name" => Mode::Name,
            "tag" => Mode::Tag,
            _ => Mode::All,
        }
    }
}

/// 极速整数哈希（用于单次查询内多条目共享 `Arc<Text>` 的打分记忆化，零外部依赖）。
#[derive(Default)]
struct FastHasher(u64);

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = (h ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        self.0 = h;
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = (self.0 ^ (i as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.0 = (self.0 ^ u64::from(i)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;

// ------------------------------------------------------------------ JS 字符串口径

/// JS 正则 `\s` 与 `String.prototype.trim` 的空白集合。
pub fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

pub fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

/// 旧实现的 normalize：trim + toLowerCase。
pub fn normalize(s: &str) -> String {
    js_trim(s).to_lowercase()
}

#[inline]
fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}')
}

#[inline]
fn is_typo_byte(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
}

pub(crate) fn is_cjk_char(c: char) -> bool {
    is_cjk(c)
}

/// 64-bit 相邻字节对布隆掩码：若 `haystack.contains(needle)`，则 `(bloom(haystack) & bloom(needle)) == bloom(needle)` 恒成立。
#[inline]
pub(crate) fn byte_bigram_bloom(bytes: &[u8]) -> u64 {
    if bytes.len() < 2 {
        return 0;
    }
    let mut mask = 0u64;
    for w in bytes.windows(2) {
        let h = ((u64::from(w[0]).wrapping_mul(131)) ^ u64::from(w[1]))
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            >> 58;
        mask |= 1u64 << h;
    }
    mask
}

/// 英文缩写相邻字母转移哈希位（`a, b` 均为 `'a'..='z'`）。
#[inline]
fn abbr_pair_bit(a: u8, b: u8) -> u64 {
    let idx = (u64::from(a - b'a') * 31 + u64::from(b - b'a'))
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        >> 58;
    1u64 << idx
}

/// 零堆分配栈上遍历 `is_english_typo_match` 可能命中的前缀变体（严格保持零假阴性）。
///
/// 剪枝依据（与 `prefix_slice_edit_distance` 严格同构）：
/// 1. `q.len() < 3` 或含非 `[a-z0-9_.-]` 字节时不产生 typo 匹配；
/// 2. `q.len() < 5` 时首字节必须相同（`prefix[0] == query[0]`），故 0 号位禁止删/改/异字插入；
/// 3. 在末尾（`i == q.len()`）插入任意字符得到的串必以 `query` 为前缀，已被 `lookup_prefix(query)` 覆盖，无需重复查找。
pub(crate) fn for_each_typo_variant(query: &str, mut f: impl FnMut(&str)) {
    let q = query.as_bytes();
    if q.len() < 3 || q.len() > 62 || !q.iter().all(|&b| is_typo_byte(b)) {
        return;
    }
    const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_.-";
    let start_i = if q.len() < 5 { 1 } else { 0 };
    let mut buf = [0u8; 64];

    // 1) 删除 1 个字节（对应目标词长 q.len() - 1）
    for i in start_i..q.len() {
        if i > start_i && q[i] == q[i - 1] {
            continue;
        }
        buf[..i].copy_from_slice(&q[..i]);
        buf[i..q.len() - 1].copy_from_slice(&q[i + 1..]);
        let s = unsafe { std::str::from_utf8_unchecked(&buf[..q.len() - 1]) };
        f(s);
    }

    // 2) 替换 1 个字节（对应目标词长 q.len()）
    buf[..q.len()].copy_from_slice(q);
    for i in start_i..q.len() {
        let orig = q[i];
        for &b in ALPHA {
            if b == orig {
                continue;
            }
            buf[i] = b;
            let s = unsafe { std::str::from_utf8_unchecked(&buf[..q.len()]) };
            f(s);
        }
        buf[i] = orig;
    }

    // 3) 插入 1 个字节（位置 start_i..q.len()；末尾 i == q.len() 已被原串前缀覆盖）
    for i in start_i..q.len() {
        buf[..i].copy_from_slice(&q[..i]);
        buf[i + 1..=q.len()].copy_from_slice(&q[i..]);
        for &b in ALPHA {
            if i > start_i && b == q[i - 1] {
                continue;
            }
            buf[i] = b;
            let s = unsafe { std::str::from_utf8_unchecked(&buf[..=q.len()]) };
            f(s);
        }
    }
}

#[allow(dead_code)]
pub(crate) fn typo_variants(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    for_each_typo_variant(query, |s| out.push(s.to_string()));
    out.sort_unstable();
    out.dedup();
    out
}

#[allow(dead_code)]
pub(crate) fn query_is_abbr(q: &str) -> bool {
    is_abbr_query(q)
}

// ------------------------------------------------------------------ 字段

#[derive(Debug, Default, Clone)]
pub struct EnglishFields {
    pub(crate) initials: String,
    /// 连写串（UTF-16 码元，与旧实现的下标口径一致）
    pub(crate) compact: Vec<u16>,
    pub(crate) word_starts: Vec<usize>,
    /// 前 64 个 UTF-16 码元位置的词首标记位图（加速 `is_compact_subsequence`）
    pub(crate) word_starts_mask64: u64,
    /// 各英文词首字母位图（a-z -> bit 0..25）
    pub(crate) initials_mask: u32,
    /// 连写串全部出现过的字母位图（a-z -> bit 0..25）
    pub(crate) compact_mask: u32,
    /// 合法子序列相邻字母转移布隆：覆盖 `compact` 相邻对与 `(compact 任意字母 -> initials 词首字母)`
    pub(crate) transition_bloom: u64,
}

#[derive(Debug, Default, Clone)]
pub struct Text {
    pub(crate) name: String,
    pub(crate) pinyin_name: String,
    pub(crate) pinyin_initials: String,
    pub(crate) english: EnglishFields,
    /// `pinyin_name != name`（纯英文/数字文本为 false，跳过重复匹配与重复建索引）
    pub(crate) pinyin_differs: bool,
    /// `pinyin_initials != name && pinyin_initials != pinyin_name`
    pub(crate) initials_differs: bool,
    /// 拼音串中是否仍保留了非汉字 CJK 字符（如日文假名 \u{3040}..=\u{30FF}）
    pub(crate) pinyin_has_cjk: bool,
}

fn derive_english(name: &str) -> EnglishFields {
    if !name.bytes().any(|b| b.is_ascii_alphabetic()) {
        return EnglishFields::default();
    }
    // split(/[\s_-]+|(?<=[a-z])(?=[A-Z])/)
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev: Option<char> = None;
    for c in name.chars() {
        if js_space(c) || c == '_' || c == '-' {
            if !matches!(prev, Some(p) if js_space(p) || p == '_' || p == '-') {
                words.push(std::mem::take(&mut cur));
            }
        } else {
            if c.is_ascii_uppercase() && matches!(prev, Some(p) if p.is_ascii_lowercase()) {
                words.push(std::mem::take(&mut cur));
            }
            cur.push(c);
        }
        prev = Some(c);
    }
    words.push(cur);
    let mut out = EnglishFields::default();
    for word in words.iter().filter(|w| {
        w.as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic())
    }) {
        let first_lower = word.as_bytes()[0].to_ascii_lowercase();
        if first_lower.is_ascii_lowercase() {
            out.initials_mask |= 1u32 << (first_lower - b'a');
        }
        out.initials.push(first_lower as char);
        let ws = out.compact.len();
        out.word_starts.push(ws);
        if ws < 64 {
            out.word_starts_mask64 |= 1u64 << ws;
        }
        for u in word.to_lowercase().encode_utf16() {
            if u >= u16::from(b'a') && u <= u16::from(b'z') {
                out.compact_mask |= 1u32 << (u - u16::from(b'a'));
            }
            out.compact.push(u);
        }
    }
    // 构建零假阴性的缩写转移布隆：
    // 1) compact 内部任意相邻小写字母对 (a, b)
    for w in out.compact.windows(2) {
        if w[0] >= u16::from(b'a')
            && w[0] <= u16::from(b'z')
            && w[1] >= u16::from(b'a')
            && w[1] <= u16::from(b'z')
        {
            out.transition_bloom |= abbr_pair_bit(w[0] as u8, w[1] as u8);
        }
    }
    // 2) compact 任意已出现字母 -> 任意词首字母 (a in compact_mask, b in initials_mask)
    let mut cm = out.compact_mask;
    while cm != 0 {
        let a = b'a' + cm.trailing_zeros() as u8;
        let mut im = out.initials_mask;
        while im != 0 {
            let b = b'a' + im.trailing_zeros() as u8;
            out.transition_bloom |= abbr_pair_bit(a, b);
            im &= im - 1;
        }
        cm &= cm - 1;
    }
    out
}

/// 一段文本（名称/别名/标签名）的全部搜索字段。
pub fn build_text(raw: &str) -> Text {
    let name = normalize(raw);
    let (full, initials) = pinyin::full_and_initials(raw);
    let pinyin_name = normalize(&full);
    let pinyin_initials = normalize(&initials);
    let pinyin_differs = pinyin_name != name;
    let initials_differs = pinyin_initials != name && pinyin_initials != pinyin_name;
    let pinyin_has_cjk = (pinyin_differs && pinyin_name.chars().any(is_cjk))
        || (initials_differs && pinyin_initials.chars().any(is_cjk));
    Text {
        name,
        pinyin_name,
        pinyin_initials,
        english: derive_english(raw),
        pinyin_differs,
        initials_differs,
        pinyin_has_cjk,
    }
}

pub fn empty_arc_str() -> Arc<str> {
    use std::sync::OnceLock;
    static EMPTY: OnceLock<Arc<str>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::<str>::from("")))
}

pub fn empty_arc_i64() -> Arc<[i64]> {
    use std::sync::OnceLock;
    static EMPTY_IDS: OnceLock<Arc<[i64]>> = OnceLock::new();
    Arc::clone(EMPTY_IDS.get_or_init(|| Arc::from([] as [i64; 0])))
}

fn empty_arc_tags() -> Arc<[Arc<Text>]> {
    use std::sync::OnceLock;
    static EMPTY_TAGS: OnceLock<Arc<[Arc<Text>]>> = OnceLock::new();
    Arc::clone(EMPTY_TAGS.get_or_init(|| Arc::from([] as [Arc<Text>; 0])))
}

/// 常用 9 种内置对象类型共享单例 `Arc<str>`，消除 50,000 条目重复堆分配。
pub fn intern_item_type(raw: &str) -> Arc<str> {
    use std::sync::OnceLock;
    static KNOWN: OnceLock<[(&'static str, Arc<str>); 9]> = OnceLock::new();
    let table = KNOWN.get_or_init(|| {
        [
            ("folder", Arc::from("folder")),
            ("image", Arc::from("image")),
            ("audio", Arc::from("audio")),
            ("video", Arc::from("video")),
            ("text", Arc::from("text")),
            ("document", Arc::from("document")),
            ("exe", Arc::from("exe")),
            ("bat", Arc::from("bat")),
            ("ps1", Arc::from("ps1")),
        ]
    });
    for (k, v) in table {
        if *k == raw {
            return Arc::clone(v);
        }
    }
    Arc::from(raw)
}

/// 索引条目：一个对象的搜索字段。字符串与标签切片全部采用 `Arc` 引用计数共享，支持 O(1) 零拷贝跨快照增量复用。
#[derive(Debug, Clone)]
pub struct Entry {
    pub id: i64,
    pub is_favorite: bool,
    pub is_missing: bool,
    pub item_type: Arc<str>,
    pub(crate) name: Arc<Text>,
    pub(crate) alias: Option<Arc<Text>>,
    pub(crate) path_without_drive: Arc<str>,
    pub(crate) tags: Arc<[Arc<Text>]>,
    pub(crate) note: Arc<str>,
    pub(crate) note_bloom: u64,
    pub(crate) fp: u64,
}

/// 构建条目所需的原始字段。
pub struct EntrySource<'a> {
    pub id: i64,
    pub name: &'a str,
    pub path: &'a str,
    pub alias: Option<&'a str>,
    pub note: Option<&'a str>,
    pub is_favorite: bool,
    pub is_missing: bool,
    pub item_type: &'a str,
}

/// 去盘符：`/^[a-z]:[\\/]+/i`
fn strip_drive(path: &str) -> &str {
    let b = path.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
    {
        let rest = &path[2..];
        rest.trim_start_matches(['\\', '/'])
    } else {
        path
    }
}

fn compute_entry_fingerprint(
    id: i64,
    name: &Text,
    alias: Option<&Text>,
    path_without_drive: &str,
    note: &str,
    tags: &[Arc<Text>],
) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(&id.to_le_bytes());
    mix(name.name.as_bytes());
    if let Some(a) = alias {
        mix(a.name.as_bytes());
    } else {
        mix(&[0]);
    }
    mix(path_without_drive.as_bytes());
    mix(note.as_bytes());
    for t in tags {
        mix(t.name.as_bytes());
    }
    h
}

impl Entry {
    /// `text_of`：按原文取（可缓存的）字段，名称/别名/标签共用同一缓存。
    pub fn build(
        src: &EntrySource<'_>,
        tags: Vec<Arc<Text>>,
        text_of: &mut dyn FnMut(&str) -> Arc<Text>,
    ) -> Entry {
        let alias = src.alias.map(js_trim).filter(|a| !a.is_empty());
        let raw_note = src.note.map(js_trim).unwrap_or("");
        let (note, note_bloom) = if raw_note.is_empty() {
            (empty_arc_str(), 0)
        } else {
            let norm = raw_note.to_lowercase();
            let bloom = byte_bigram_bloom(norm.as_bytes());
            (Arc::<str>::from(norm), bloom)
        };
        let stripped = js_trim(strip_drive(src.path));
        let path_without_drive = if stripped.is_empty() {
            empty_arc_str()
        } else {
            Arc::<str>::from(stripped.to_lowercase())
        };
        let tags_arc = if tags.is_empty() {
            empty_arc_tags()
        } else {
            Arc::<[Arc<Text>]>::from(tags)
        };
        let name_t = text_of(src.name);
        let alias_t = alias.map(|a| text_of(a));
        let fp = compute_entry_fingerprint(
            src.id,
            &name_t,
            alias_t.as_deref(),
            &path_without_drive,
            &note,
            &tags_arc,
        );
        Entry {
            id: src.id,
            is_favorite: src.is_favorite,
            is_missing: src.is_missing,
            item_type: intern_item_type(src.item_type),
            name: name_t,
            alias: alias_t,
            path_without_drive,
            tags: tags_arc,
            note,
            note_bloom,
            fp,
        }
    }

    #[inline]
    pub(crate) fn with_flags(&self, is_favorite: bool, is_missing: bool) -> Entry {
        let mut out = self.clone();
        out.is_favorite = is_favorite;
        out.is_missing = is_missing;
        out
    }

    #[inline]
    pub(crate) fn note(&self) -> &str {
        &self.note
    }

    #[inline]
    pub(crate) fn note_bloom(&self) -> u64 {
        self.note_bloom
    }

    #[inline]
    pub(crate) fn path_without_drive(&self) -> &str {
        &self.path_without_drive
    }

    /// 供加速表按共享 `Arc<Text>` 去重建立倒排：返回 `(text_arc, is_tag)`。
    pub(crate) fn for_each_shared_text<'a>(&'a self, mut f: impl FnMut(&'a Arc<Text>, bool)) {
        f(&self.name, false);
        if let Some(alias) = &self.alias {
            f(alias, false);
        }
        for tag in self.tags.iter() {
            f(tag, true);
        }
    }

    /// 可做前缀 / CJK 子串 / typo 词匹配的原文派生串（不含备注）。
    #[allow(dead_code)]
    pub(crate) fn for_each_index_string(&self, mut f: impl FnMut(&str)) {
        let texts = std::iter::once(self.name.as_ref())
            .chain(self.alias.as_deref())
            .chain(self.tags.iter().map(|t| t.as_ref()));
        for t in texts {
            t.for_each_index_string(&mut f);
        }
        if !self.path_without_drive.is_empty() {
            f(&self.path_without_drive);
        }
    }

    /// 返回预计算的「影响加速表候选集」文本指纹（O(1) 寄存器读取，忽略纯元数据变更）。
    #[inline]
    pub(crate) fn searchable_fingerprint(&self) -> u64 {
        self.fp
    }
}

impl Text {
    pub(crate) fn for_each_index_string(&self, mut f: impl FnMut(&str)) {
        f(&self.name);
        if self.pinyin_differs {
            f(&self.pinyin_name);
        }
        if self.initials_differs {
            f(&self.pinyin_initials);
        }
        if !self.english.initials.is_empty()
            && self.english.initials != self.name
            && self.english.initials != self.pinyin_initials
        {
            f(&self.english.initials);
        }
    }
}

// ------------------------------------------------------------------ 同义词

/// 同义词等价类（与旧 buildSynonymMap 相同：共享词的组合并、成员保持首次出现顺序）。
#[derive(Debug, Default, Clone)]
pub struct Synonyms {
    map: HashMap<String, Arc<Vec<String>>>,
}

impl Synonyms {
    pub fn from_groups(groups: &[Vec<String>]) -> Self {
        let mut merged: Vec<Vec<String>> = Vec::new();
        let mut word_to_group: HashMap<String, usize> = HashMap::new();
        for group in groups {
            let normalized: Vec<String> = group
                .iter()
                .map(|w| w.trim_matches(js_space).to_lowercase())
                .filter(|w| !w.is_empty())
                .collect();
            if normalized.is_empty() {
                continue;
            }
            let mut hits: Vec<usize> = Vec::new();
            for word in &normalized {
                if let Some(&idx) = word_to_group.get(word) {
                    if !hits.contains(&idx) {
                        hits.push(idx);
                    }
                }
            }
            if hits.is_empty() {
                let mut unique: Vec<String> = Vec::new();
                for w in normalized {
                    if !unique.contains(&w) {
                        unique.push(w);
                    }
                }
                let idx = merged.len();
                for w in &unique {
                    word_to_group.insert(w.clone(), idx);
                }
                merged.push(unique);
                continue;
            }
            let target = hits[0];
            let mut members = std::mem::take(&mut merged[target]);
            let append = |w: &String, members: &mut Vec<String>| {
                if !members.contains(w) {
                    members.push(w.clone());
                }
            };
            for w in &normalized {
                append(w, &mut members);
            }
            for &idx in &hits[1..] {
                let moved = std::mem::take(&mut merged[idx]);
                for w in &moved {
                    append(w, &mut members);
                }
            }
            for w in &members {
                word_to_group.insert(w.clone(), target);
            }
            merged[target] = members;
        }
        let mut map = HashMap::new();
        for group in merged.into_iter().filter(|g| !g.is_empty()) {
            let group = Arc::new(group);
            for w in group.iter() {
                map.insert(w.clone(), Arc::clone(&group));
            }
        }
        Synonyms { map }
    }

    /// 旧 expandQuery：原词在前，其后为同组其它词。
    fn expand(&self, query: &str) -> Vec<String> {
        let key = normalize(query);
        if key.is_empty() {
            return vec![query.to_string()];
        }
        match self.map.get(&key) {
            None => vec![query.to_string()],
            Some(group) => {
                let mut out = vec![query.to_string()];
                out.extend(group.iter().filter(|w| **w != key).cloned());
                out
            }
        }
    }
}

// ------------------------------------------------------------------ 查询解析

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Term { value: String, strict: bool },
    And,
    Or,
    Not,
    LParen,
    RParen,
}

#[derive(Debug, Clone)]
enum Expr {
    Term { value: String, strict: bool },
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Exclude(Box<Expr>, Box<Expr>),
}

fn push_term(tokens: &mut Vec<Token>, raw: &str) {
    let value = js_trim(raw);
    if value.is_empty() {
        return;
    }
    if let Some(rest) = value.strip_prefix('@') {
        let strict = js_trim(rest);
        if !strict.is_empty() {
            tokens.push(Token::Term {
                value: strict.to_string(),
                strict: true,
            });
        }
        return;
    }
    tokens.push(Token::Term {
        value: value.to_string(),
        strict: false,
    });
}

fn tokenize(query: &str) -> Vec<Token> {
    let chars: Vec<char> = query.chars().collect();
    let starts =
        |i: usize, a: char, b: char| chars.get(i) == Some(&a) && chars.get(i + 1) == Some(&b);
    let mut tokens = Vec::new();
    let mut buffer = String::new();
    let mut i = 0;
    while i < chars.len() {
        let op = if starts(i, '&', '&') {
            Some(Token::And)
        } else if starts(i, '|', '|') {
            Some(Token::Or)
        } else if starts(i, '!', '!') {
            Some(Token::Not)
        } else {
            None
        };
        if let Some(op) = op {
            push_term(&mut tokens, &buffer);
            buffer.clear();
            tokens.push(op);
            i += 2;
            continue;
        }
        let c = chars[i];
        if c == '(' || c == ')' {
            push_term(&mut tokens, &buffer);
            buffer.clear();
            tokens.push(if c == '(' {
                Token::LParen
            } else {
                Token::RParen
            });
            i += 1;
            continue;
        }
        if js_space(c) {
            push_term(&mut tokens, &buffer);
            buffer.clear();
            let mut next = i;
            while next + 1 < chars.len() && js_space(chars[next + 1]) {
                next += 1;
            }
            let up = next + 1;
            let explicit = starts(up, '&', '&')
                || starts(up, '|', '|')
                || starts(up, '!', '!')
                || chars.get(up) == Some(&')');
            if !explicit && tokens.last().is_some_and(|t| *t != Token::Or) {
                tokens.push(Token::Or);
            }
            i += 1;
            continue;
        }
        buffer.push(c);
        i += 1;
    }
    push_term(&mut tokens, &buffer);
    let kept: Vec<bool> = (0..tokens.len())
        .map(|idx| {
            if tokens[idx] != Token::Or {
                return true;
            }
            let prev = idx.checked_sub(1).map(|p| &tokens[p]);
            let next = tokens.get(idx + 1);
            matches!(prev, Some(Token::Term { .. }) | Some(Token::RParen))
                && matches!(
                    next,
                    Some(Token::Term { .. }) | Some(Token::LParen) | Some(Token::Not)
                )
        })
        .collect();
    tokens
        .into_iter()
        .zip(kept)
        .filter(|(_, k)| *k)
        .map(|(t, _)| t)
        .collect()
}

struct Parser {
    tokens: Vec<Token>,
    index: usize,
}

fn empty_term() -> Box<Expr> {
    Box::new(Expr::Term {
        value: String::new(),
        strict: false,
    })
}

impl Parser {
    fn current(&self) -> Option<&Token> {
        self.tokens.get(self.index)
    }

    fn consume(&mut self, t: &Token) -> bool {
        if self.current() == Some(t) {
            self.index += 1;
            true
        } else {
            false
        }
    }

    fn parse_exclude(&mut self) -> Option<Expr> {
        if self.consume(&Token::Not) {
            let right = self.parse_exclude()?;
            return Some(Expr::Exclude(empty_term(), Box::new(right)));
        }
        let mut expr = self.parse_or();
        while self.consume(&Token::Not) {
            let right = self.parse_or();
            match (expr, right) {
                (Some(l), Some(r)) => expr = Some(Expr::Exclude(Box::new(l), Box::new(r))),
                (l, _) => return l,
            }
        }
        expr
    }

    fn parse_or(&mut self) -> Option<Expr> {
        let mut expr = self.parse_and();
        while self.consume(&Token::Or) {
            let right = self.parse_and();
            match (expr, right) {
                (Some(l), Some(r)) => expr = Some(Expr::Or(Box::new(l), Box::new(r))),
                (l, r) => return l.or(r),
            }
        }
        expr
    }

    fn parse_and(&mut self) -> Option<Expr> {
        let mut expr = self.parse_primary();
        while self.consume(&Token::And) {
            let right = self.parse_primary();
            match (expr, right) {
                (Some(l), Some(r)) => expr = Some(Expr::And(Box::new(l), Box::new(r))),
                (l, r) => return l.or(r),
            }
        }
        expr
    }

    fn parse_primary(&mut self) -> Option<Expr> {
        match self.current()?.clone() {
            Token::Not => {
                self.index += 1;
                let right = self.parse_primary()?;
                Some(Expr::Exclude(empty_term(), Box::new(right)))
            }
            Token::Term { value, strict } => {
                self.index += 1;
                Some(Expr::Term { value, strict })
            }
            Token::LParen => {
                self.index += 1;
                let expr = self.parse_exclude();
                self.consume(&Token::RParen);
                expr
            }
            _ => None,
        }
    }
}

// ------------------------------------------------------------------ 匹配

#[inline]
fn prefix_slice_edit_distance(prefix: &[u8], query: &[u8]) -> Option<u8> {
    if !prefix.iter().all(|&b| is_typo_byte(b)) {
        return None;
    }
    if prefix.len().abs_diff(query.len()) > 1 {
        return None;
    }
    if query.len() < 5 && prefix.first() != query.first() {
        return None;
    }
    let (mut si, mut qi, mut edits) = (0usize, 0usize, 0u8);
    while si < prefix.len() && qi < query.len() {
        if prefix[si] == query[qi] {
            si += 1;
            qi += 1;
            continue;
        }
        edits += 1;
        if edits > 1 {
            return Some(2);
        }
        if prefix.len() >= query.len() {
            si += 1;
        }
        if query.len() >= prefix.len() {
            qi += 1;
        }
    }
    Some(edits + u8::from(si < prefix.len() || qi < query.len()))
}

/// 见模块说明：查询为 ASCII，源串前缀须全为 `[a-z0-9_.-]`，因此按字节切片与 UTF-16 切片等价。
#[inline]
fn english_prefix_edit_distance(source: &[u8], query: &[u8]) -> Option<u8> {
    let mut best: Option<u8> = None;
    let q = query.len();
    for len in [q, q.wrapping_sub(1), q + 1] {
        if len < 1 || len == usize::MAX || len > source.len() {
            continue;
        }
        if let Some(d) = prefix_slice_edit_distance(&source[..len], query) {
            if best.is_none_or(|b| d < b) {
                best = Some(d);
            }
        }
        if best == Some(0) {
            break;
        }
    }
    best
}

fn is_english_typo_match_prechecked(source: &str, q: &[u8]) -> bool {
    let s = source.as_bytes();
    let first_ok = |w: &[u8]| match (w.first(), w.get(1)) {
        (Some(&w0), _) if q.len() < 5 => w0 == q[0],
        (Some(&w0), Some(&w1)) => w0 == q[0] || w1 == q[1] || w1 == q[0] || w0 == q[1],
        _ => false,
    };
    if first_ok(s) && english_prefix_edit_distance(s, q).is_some_and(|d| d <= 1) {
        return true;
    }
    let mut i = 0;
    while i < s.len() {
        if s[i].is_ascii_lowercase() {
            let start = i;
            i += 1;
            while i < s.len() && is_typo_byte(s[i]) {
                i += 1;
            }
            let word = &s[start..i];
            if word.len() + 1 < q.len() || !first_ok(word) {
                continue;
            }
            if english_prefix_edit_distance(word, q) == Some(1) {
                return true;
            }
        } else {
            i += 1;
        }
    }
    false
}

#[inline]
fn is_abbr_query(q: &str) -> bool {
    q.len() >= 2 && q.bytes().all(|b| b.is_ascii_lowercase())
}

#[inline]
fn is_word_start(f: &EnglishFields, i: usize) -> bool {
    if i < 64 {
        (f.word_starts_mask64 & (1u64 << i)) != 0
    } else {
        f.word_starts.contains(&i)
    }
}

fn is_compact_subsequence(f: &EnglishFields, query: &str) -> bool {
    let mut prev: isize = -1;
    for ch in query.bytes() {
        let ch = u16::from(ch);
        let mut hit: isize = -1;
        let mut i = (prev + 1) as usize;
        while i < f.compact.len() {
            if f.compact[i] == ch && (i as isize == prev + 1 || is_word_start(f, i)) {
                hit = i as isize;
                break;
            }
            i += 1;
        }
        if hit == -1 {
            return false;
        }
        prev = hit;
    }
    true
}

/// 预编译词项特征：在 `compile` 阶段一次性算清 CJK / typo / 缩写位图与备注布隆掩码，避免打分循环重复扫描查询串。
#[derive(Debug, Clone)]
pub struct CompiledTerm {
    pub text: String,
    pub(crate) id: u16,
    pub(crate) has_cjk: bool,
    pub(crate) first_cjk_offset: usize,
    pub(crate) is_typo: bool,
    pub(crate) is_abbr: bool,
    pub(crate) abbr_first_bit: u32,
    pub(crate) abbr_need_mask: u32,
    pub(crate) abbr_transition_bloom: u64,
    pub(crate) note_bloom: u64,
}

impl CompiledTerm {
    fn new(text: String, id: u16) -> Self {
        let bytes = text.as_bytes();
        let first_cjk = text.char_indices().find(|&(_, c)| is_cjk(c)).map(|(i, _)| i);
        let has_cjk = first_cjk.is_some();
        let first_cjk_offset = first_cjk.unwrap_or(0);
        let is_typo = !has_cjk && bytes.len() >= 3 && bytes.iter().all(|&b| is_typo_byte(b));
        let is_abbr = !has_cjk && is_abbr_query(&text);
        let (abbr_first_bit, abbr_need_mask, abbr_transition_bloom) = if is_abbr {
            let mut need = 0u32;
            for &b in bytes {
                need |= 1u32 << (b - b'a');
            }
            let mut tb = 0u64;
            for w in bytes.windows(2) {
                tb |= abbr_pair_bit(w[0], w[1]);
            }
            (1u32 << (bytes[0] - b'a'), need, tb)
        } else {
            (0, 0, 0)
        };
        let note_bloom = byte_bigram_bloom(bytes);
        Self {
            text,
            id,
            has_cjk,
            first_cjk_offset,
            is_typo,
            is_abbr,
            abbr_first_bit,
            abbr_need_mask,
            abbr_transition_bloom,
            note_bloom,
        }
    }
}

#[inline]
fn prefix_matches_compiled(value: &str, term: &CompiledTerm) -> bool {
    let q = term.text.as_str();
    if q.is_empty() || value.starts_with(q) {
        return true;
    }
    if term.has_cjk {
        return value.contains(q);
    }
    term.is_typo && is_english_typo_match_prechecked(value, q.as_bytes())
}

#[inline]
fn score_text_compiled(t: &Text, term: &CompiledTerm, strict: bool) -> u8 {
    let q = term.text.as_str();
    if strict {
        return if t.name == q { 2 } else { 0 };
    }
    if q.is_empty() {
        return 2;
    }
    // 1) 快速前缀短路：仅在派生拼音与原文不同时比对拼音，省去纯英文重复扫描
    if t.name.starts_with(q) {
        return 2;
    }
    if !term.has_cjk || t.pinyin_has_cjk {
        if (t.initials_differs && t.pinyin_initials.starts_with(q))
            || (t.pinyin_differs && t.pinyin_name.starts_with(q))
        {
            return 2;
        }
    }
    // 2) CJK 子串匹配：含 CJK 的查询词不可能命中纯 ASCII 拼音或英文缩写/typo
    if term.has_cjk {
        if t.name.contains(q)
            || (t.pinyin_has_cjk
                && ((t.pinyin_differs && t.pinyin_name.contains(q))
                    || (t.initials_differs && t.pinyin_initials.contains(q))))
        {
            return 2;
        }
        return 0;
    }
    // 3) 英文编辑距离 ≤ 1 容错
    if term.is_typo {
        let qb = q.as_bytes();
        if is_english_typo_match_prechecked(&t.name, qb)
            || (t.pinyin_differs && is_english_typo_match_prechecked(&t.pinyin_name, qb))
            || (t.initials_differs && is_english_typo_match_prechecked(&t.pinyin_initials, qb))
        {
            return 2;
        }
    }
    // 4) 英文首字母缩写与连写子序列（三重位图：首字母 + 全字母集 + 相邻转移布隆）
    if term.is_abbr {
        let f = &t.english;
        if (f.initials_mask & term.abbr_first_bit != 0)
            && (f.compact_mask & term.abbr_need_mask == term.abbr_need_mask)
            && (f.transition_bloom & term.abbr_transition_bloom == term.abbr_transition_bloom)
            && f.compact.len() >= q.len()
            && (f.initials.starts_with(q) || is_compact_subsequence(f, q))
        {
            return 1;
        }
    }
    0
}

#[inline]
fn score_arc_text(
    t: &Arc<Text>,
    term: &CompiledTerm,
    strict: bool,
    memo: &mut FastMap<(usize, u16), u8>,
) -> u8 {
    // 仅对跨多条目共享的 `Arc<Text>`（如标签、同名项）写入记忆表；
    // 独享名称（`strong_count <= 2`，即索引字典 + 当前 Entry）直接计算，零哈希表写入与扩容开销。
    if Arc::strong_count(t) <= 2 {
        return score_text_compiled(t, term, strict);
    }
    let key = (Arc::as_ptr(t) as usize, term.id);
    if let Some(&cached) = memo.get(&key) {
        return cached;
    }
    let s = score_text_compiled(t, term, strict);
    memo.insert(key, s);
    s
}

#[inline]
fn score_name(
    e: &Entry,
    term: &CompiledTerm,
    strict: bool,
    memo: &mut FastMap<(usize, u16), u8>,
) -> u8 {
    let mut score = score_arc_text(&e.name, term, strict, memo);
    if score != 2 {
        if let Some(alias) = &e.alias {
            score = score.max(score_arc_text(alias, term, strict, memo));
        }
    }
    if strict || score == 2 {
        return score;
    }
    if prefix_matches_compiled(&e.path_without_drive, term) {
        2
    } else {
        score
    }
}

#[inline]
fn score_tag(
    e: &Entry,
    term: &CompiledTerm,
    strict: bool,
    memo: &mut FastMap<(usize, u16), u8>,
) -> u8 {
    let mut best = 0;
    for t in e.tags.iter() {
        let s = score_arc_text(t, term, strict, memo);
        if s == 2 {
            return 2;
        }
        best = best.max(s);
    }
    best
}

// ------------------------------------------------------------------ 编译与执行

pub enum Scorer {
    Term {
        queries: Vec<CompiledTerm>,
        strict: bool,
    },
    And(Box<Scorer>, Box<Scorer>),
    Or(Box<Scorer>, Box<Scorer>),
    Exclude(Box<Scorer>, Box<Scorer>),
}

fn compile_expr(expr: Expr, syn: &Synonyms, next_id: &mut u16) -> Scorer {
    match expr {
        Expr::Term { value, strict } => {
            let raw = if strict {
                vec![value]
            } else {
                syn.expand(&value)
            };
            let queries = raw
                .into_iter()
                .map(|q| {
                    let id = *next_id;
                    *next_id = next_id.wrapping_add(1);
                    CompiledTerm::new(normalize(&q), id)
                })
                .collect();
            Scorer::Term { queries, strict }
        }
        Expr::And(l, r) => Scorer::And(
            Box::new(compile_expr(*l, syn, next_id)),
            Box::new(compile_expr(*r, syn, next_id)),
        ),
        Expr::Or(l, r) => Scorer::Or(
            Box::new(compile_expr(*l, syn, next_id)),
            Box::new(compile_expr(*r, syn, next_id)),
        ),
        Expr::Exclude(l, r) => Scorer::Exclude(
            Box::new(compile_expr(*l, syn, next_id)),
            Box::new(compile_expr(*r, syn, next_id)),
        ),
    }
}

impl Scorer {
    fn score(&self, e: &Entry, mode: Mode, memo: &mut FastMap<(usize, u16), u8>) -> u8 {
        match self {
            Scorer::Term { queries, strict } => {
                let strict = *strict;
                let mut best = 0;
                for term in queries {
                    if term.text.is_empty() {
                        return 2;
                    }
                    let mut s = if mode == Mode::Tag {
                        score_tag(e, term, strict, memo)
                    } else {
                        score_name(e, term, strict, memo)
                    };
                    if mode == Mode::All && s != 2 {
                        s = s.max(score_tag(e, term, strict, memo));
                    }
                    if mode == Mode::All
                        && s == 0
                        && !strict
                        && !e.note.is_empty()
                        && (e.note_bloom & term.note_bloom) == term.note_bloom
                        && e.note.contains(term.text.as_str())
                    {
                        s = 1;
                    }
                    if s == 2 {
                        return 2;
                    }
                    best = best.max(s);
                }
                best
            }
            Scorer::And(l, r) => {
                let left = l.score(e, mode, memo);
                if left == 0 {
                    0
                } else {
                    left.min(r.score(e, mode, memo))
                }
            }
            Scorer::Or(l, r) => {
                let left = l.score(e, mode, memo);
                if left == 2 {
                    2
                } else {
                    left.max(r.score(e, mode, memo))
                }
            }
            Scorer::Exclude(l, r) => {
                let left = l.score(e, mode, memo);
                if left > 0 && r.score(e, mode, memo) == 0 {
                    left
                } else {
                    0
                }
            }
        }
    }
}

/// 编译后的查询：空查询/无法解析 = 全部（原顺序）；单独一个 `@` = 无结果。
pub enum Query {
    All,
    Nothing,
    Expr(Scorer, Mode),
}

pub fn compile(query: &str, mode: Mode, syn: &Synonyms) -> Query {
    let q = js_trim(query);
    if q.is_empty() {
        return Query::All;
    }
    if q == "@" {
        return Query::Nothing;
    }
    let tokens = tokenize(q);
    if tokens.is_empty() {
        return Query::All;
    }
    let mut next_id = 0u16;
    match (Parser { tokens, index: 0 }).parse_exclude() {
        None => Query::All,
        Some(expr) => Query::Expr(compile_expr(expr, syn, &mut next_id), mode),
    }
}

/// 按排序契约返回命中条目（收藏强、收藏弱、其余强、其余弱；桶内保持输入顺序）。
pub fn run<'a, I>(query: &Query, entries: I) -> Vec<&'a Entry>
where
    I: IntoIterator<Item = &'a Entry>,
{
    collect_hits(query, entries)
}

/// 只对加速结构给出的候选打分，桶规则与 [`run`] 完全相同；候选须按「输入顺序」排好。
pub fn run_candidates<'a, I>(query: &Query, candidates: I) -> Vec<&'a Entry>
where
    I: IntoIterator<Item = &'a Entry>,
{
    collect_hits(query, candidates)
}

fn collect_hits<'a, I>(query: &Query, entries: I) -> Vec<&'a Entry>
where
    I: IntoIterator<Item = &'a Entry>,
{
    match query {
        Query::All => entries.into_iter().collect(),
        Query::Nothing => Vec::new(),
        Query::Expr(scorer, mode) => {
            let mut memo: FastMap<(usize, u16), u8> =
                HashMap::with_capacity_and_hasher(64, BuildHasherDefault::default());
            let mut buckets: [Vec<&'a Entry>; 4] = Default::default();
            for e in entries {
                let s = scorer.score(e, *mode, &mut memo);
                if s == 0 {
                    continue;
                }
                let b = match (e.is_favorite, s == 2) {
                    (true, true) => 0,
                    (true, false) => 1,
                    (false, true) => 2,
                    (false, false) => 3,
                };
                buckets[b].push(e);
            }
            let [a, b, c, d] = buckets;
            let mut out = a;
            out.extend(b);
            out.extend(c);
            out.extend(d);
            out
        }
    }
}

/// 类型筛选（与 itemQuery.itemMatchesType 一致）。
pub fn type_matches(item_type: &str, filter: &str) -> bool {
    match filter {
        "" | "all" => true,
        "script" => item_type == "bat" || item_type == "ps1",
        f => item_type == f,
    }
}

impl Text {
    /// 堆上占用（字符串/数组容量），供索引内存统计。
    pub fn heap_bytes(&self) -> usize {
        self.name.capacity()
            + self.pinyin_name.capacity()
            + self.pinyin_initials.capacity()
            + self.english.initials.capacity()
            + self.english.compact.capacity() * 2
            + self.english.word_starts.capacity() * std::mem::size_of::<usize>()
    }
}

impl Entry {
    /// 条目自身的堆上占用（不含共享的名称/标签字段）。
    pub fn heap_bytes(&self) -> usize {
        self.path_without_drive.len()
            + self.note.len()
            + self.tags.len() * std::mem::size_of::<Arc<Text>>()
    }
}

#[cfg(test)]
mod synonym_tests {
    //! 由迁移前的 src/lib/synonyms.design.test.ts 移植（期望值不变）。
    use super::Synonyms;

    fn syn(gs: &[&[&str]]) -> Synonyms {
        Synonyms::from_groups(
            &gs.iter()
                .map(|g| g.iter().map(|s| s.to_string()).collect())
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn expand_rules() {
        let s = syn(&[&["忍者神龟", "四小王八"]]);
        assert_eq!(s.expand("忍者神龟"), ["忍者神龟", "四小王八"]);
        assert_eq!(s.expand("四小王八"), ["四小王八", "忍者神龟"]);
        assert_eq!(s.expand("无关词"), ["无关词"]);
        let s = syn(&[&["a", "b"]]);
        assert_eq!(s.expand(""), [""]);
        assert_eq!(s.expand("   "), ["   "]);
        let s = syn(&[&["abc", "xyz"]]);
        assert_eq!(s.expand("ABC"), ["ABC", "xyz"]);
        assert_eq!(s.expand("  abc  "), ["  abc  ", "xyz"]);
        assert_eq!(syn(&[&["a", "b", "c"]]).expand("a"), ["a", "b", "c"]);
        assert_eq!(syn(&[&[" Foo ", "Bar"]]).expand("foo"), ["foo", "bar"]);
        assert_eq!(
            syn(&[&["foo", "", "  ", "bar"]]).expand("foo"),
            ["foo", "bar"]
        );
        assert_eq!(
            syn(&[&["", "  "], &["keep", "me"]]).expand("keep"),
            ["keep", "me"]
        );
    }

    #[test]
    fn overlapping_groups_merge_into_equivalence_classes() {
        let s = syn(&[&["游戏", "game"], &["game", "电竞"]]);
        assert_eq!(s.expand("游戏"), ["游戏", "game", "电竞"]);
        assert_eq!(s.expand("电竞"), ["电竞", "游戏", "game"]);
        assert_eq!(s.expand("game"), ["game", "游戏", "电竞"]);
        let s = syn(&[&["a", "b"], &["c", "d"], &["b", "c"]]);
        assert_eq!(s.expand("a"), ["a", "b", "c", "d"]);
        assert_eq!(s.expand("d"), ["d", "a", "b", "c"]);
    }
}
