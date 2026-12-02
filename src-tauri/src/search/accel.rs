//! 搜索候选加速：缩小打分集合，不改变 [`super::engine::run`] 的命中与排序。
//!
//! 假阳性可以接受（随后仍走完整 scorer）；假阴性会破坏业务等价，必须避免。
//! 无法证明完备时退回全量候选（调用方再全量打分）。

use super::engine::{is_cjk_char, query_is_abbr, typo_variants, Entry, Mode, Query, Scorer};

#[derive(Debug, Default, Clone)]
pub struct Accel {
    /// 已排序的 (字段串, 条目下标)。前缀查找、CJK 后缀、英文 typo 词都在这里。
    keys: Vec<(Box<str>, u32)>,
    notes: Vec<(Box<str>, u32)>,
    compact_masks: Vec<u32>,
}

impl Accel {
    pub fn build(entries: &[Entry]) -> Self {
        let mut keys: Vec<(Box<str>, u32)> = Vec::with_capacity(entries.len() * 6);
        let mut notes: Vec<(Box<str>, u32)> = Vec::new();
        let mut compact_masks = vec![0u32; entries.len()];
        for (i, e) in entries.iter().enumerate() {
            let idx = i as u32;
            compact_masks[i] = e.compact_letter_mask();
            e.for_each_index_string(|s| {
                if s.is_empty() {
                    return;
                }
                keys.push((s.into(), idx));
                push_cjk_suffixes(&mut keys, s, idx);
                push_typo_words(&mut keys, s, idx);
            });
            let note = e.note();
            if !note.is_empty() {
                notes.push((note.into(), idx));
            }
        }
        keys.sort_unstable_by(|a: &(Box<str>, u32), b: &(Box<str>, u32)| {
            a.0.cmp(&b.0).then(a.1.cmp(&b.1))
        });
        keys.dedup();
        notes.sort_unstable_by(|a: &(Box<str>, u32), b: &(Box<str>, u32)| {
            a.0.cmp(&b.0).then(a.1.cmp(&b.1))
        });
        Self {
            keys,
            notes,
            compact_masks,
        }
    }

    /// 可能命中的条目下标（已排序去重）。`None` 表示必须按输入顺序扫全部。
    pub fn candidates(&self, query: &Query, n: usize) -> Option<Vec<u32>> {
        match query {
            Query::All => None,
            Query::Nothing => Some(Vec::new()),
            Query::Expr(scorer, mode) => {
                let mut out = Vec::new();
                if !collect_scorer(self, scorer, *mode, &mut out) {
                    return None;
                }
                out.retain(|&i| (i as usize) < n);
                out.sort_unstable();
                out.dedup();
                Some(out)
            }
        }
    }
}

fn push_cjk_suffixes(keys: &mut Vec<(Box<str>, u32)>, s: &str, idx: u32) {
    if !s.chars().any(is_cjk_char) {
        return;
    }
    for (byte_i, c) in s.char_indices() {
        if byte_i == 0 {
            continue; // 完整串已入库
        }
        if is_cjk_char(c) {
            keys.push((s[byte_i..].into(), idx));
        }
    }
}

fn push_typo_words(keys: &mut Vec<(Box<str>, u32)>, s: &str, idx: u32) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_lowercase() {
            let start = i;
            i += 1;
            while i < b.len()
                && (b[i].is_ascii_lowercase()
                    || b[i].is_ascii_digit()
                    || matches!(b[i], b'_' | b'.' | b'-'))
            {
                i += 1;
            }
            // 线性 typo 在查询长度 ≥3 时能命中长度 ≥ q-1 的词（最短为 2）。
            // 只收 ≥3 会漏掉 "cck" 对 "Adobe Photoshop CC" 里 "cc" 的编辑距离 1。
            // start==0 的词已是整串前缀，lookup_prefix 能命中，不必再收。
            if i - start >= 2 && start != 0 {
                keys.push((s[start..i].into(), idx));
            }
        } else {
            i += 1;
        }
    }
}

fn collect_scorer(accel: &Accel, scorer: &Scorer, mode: Mode, out: &mut Vec<u32>) -> bool {
    match scorer {
        Scorer::Term { queries, strict } => {
            for term in queries {
                if term.is_empty() {
                    return false; // 空词项在 score 里等于强命中全部
                }
                push_term(accel, term, *strict, mode, out);
            }
            true
        }
        Scorer::And(l, r) => {
            let mut left = Vec::new();
            let mut right = Vec::new();
            if !collect_scorer(accel, l, mode, &mut left) {
                return false;
            }
            if !collect_scorer(accel, r, mode, &mut right) {
                return false;
            }
            left.sort_unstable();
            left.dedup();
            right.sort_unstable();
            right.dedup();
            let mut i = 0;
            let mut j = 0;
            while i < left.len() && j < right.len() {
                match left[i].cmp(&right[j]) {
                    std::cmp::Ordering::Less => i += 1,
                    std::cmp::Ordering::Greater => j += 1,
                    std::cmp::Ordering::Equal => {
                        out.push(left[i]);
                        i += 1;
                        j += 1;
                    }
                }
            }
            true
        }
        Scorer::Or(l, r) => {
            collect_scorer(accel, l, mode, out) && collect_scorer(accel, r, mode, out)
        }
        Scorer::Exclude(l, r) => {
            // 排除项仍由 scorer 过滤；候选取左式（可能略宽，不会漏）。
            let _ = r;
            collect_scorer(accel, l, mode, out)
        }
    }
}

fn push_term(accel: &Accel, term: &str, strict: bool, mode: Mode, out: &mut Vec<u32>) {
    lookup_prefix(&accel.keys, term, out);
    if strict {
        return;
    }
    if term.chars().any(is_cjk_char) {
        lookup_prefix(&accel.keys, term, out);
    }
    for v in typo_variants(term) {
        lookup_prefix(&accel.keys, &v, out);
    }
    if mode != Mode::Name {
        // 标签字段已在 keys 里；Name 模式不会靠标签命中。
    }
    if mode == Mode::All && !accel.notes.is_empty() {
        for (note, idx) in &accel.notes {
            if note.contains(term) {
                out.push(*idx);
            }
        }
    }
    if query_is_abbr(term) {
        let mut need = 0u32;
        let mut ok = true;
        for b in term.bytes() {
            if (b'a'..=b'z').contains(&b) {
                need |= 1 << (b - b'a');
            } else {
                ok = false;
                break;
            }
        }
        if ok && need != 0 {
            for (i, mask) in accel.compact_masks.iter().enumerate() {
                if mask & need == need {
                    out.push(i as u32);
                }
            }
        }
    }
}

fn lookup_prefix(keys: &[(Box<str>, u32)], prefix: &str, out: &mut Vec<u32>) {
    if prefix.is_empty() || keys.is_empty() {
        return;
    }
    let start = keys.partition_point(|(s, _)| s.as_ref() < prefix);
    let mut i = start;
    while i < keys.len() && keys[i].0.starts_with(prefix) {
        out.push(keys[i].1);
        i += 1;
    }
}
