//! 搜索候选加速（Arena + 64K 双字节前缀目录 + 共享词项倒排 + 三重位图缩写过滤 + 位图候选求交）：
//! 缩小打分集合，严格不改变 [`super::engine::run`] 的命中与排序。
//!
//! 设计要点：
//! 1. **零碎片连续字节池（`arena`）**：所有可索引根串仅写入 `arena` 一次，CJK 后缀与英文词切片通过 `(offset, len)`
//!    直接共享父串字节区间，消除百万级 `Box<str>` 堆分配；
//! 2. **O(1) 双字节前缀目录（`head2_offsets`）+ 4 字节寄存器前缀头（`head: u32`）**：
//!    1~2 字节前缀直接 O(1) 定位区间免二分；≥3 字节前缀与 700+ typo 变体先用双字节目录拦截 >90% 空桶，
//!    非空桶仅在百量级局部切片内做寄存器二分；
//! 3. **L1 驻留位图候选集（`CandBits`）**：5 万条目仅占 6.25 KB 位图，候选写入 O(1) 原地去重、布尔 `&&` 直接按 64 位字按位与、
//!    硬件 `trailing_zeros` 线性保序输出，彻底消除重复 `Vec` 扩容与 `sort_unstable`；
//! 4. **按独立 `Text` 维护 `(initials_mask, compact_mask, transition_bloom)` + 作用域掩码**：彻底消除跨字段假阳性与逆序字母假阳性；
//! 5. **稳定对象 ID 重映射**：支持热度/收藏/失效状态变化重排后直接复用同一份 `Accel`，免除写后重建风暴。

use std::collections::HashMap;
use std::sync::Arc;

use super::engine::{
    for_each_typo_variant, is_cjk_char, CompiledTerm, Entry, Mode, Query, Scorer, Text,
};

const GROUP_FLAG: u32 = 0x8000_0000;
const SCOPE_NAME: u8 = 0b01;
const SCOPE_TAG: u8 = 0b10;

/// 紧凑前缀键（16 字节对齐，单条缓存行容纳 4 个键）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KeyEntry {
    /// 字符串前 4 字节大端序（不足补 0），加速二分查找与前缀初筛
    head: u32,
    offset: u32,
    len: u32,
    /// 最高位为 0 表示直接 `slot`；最高位为 1 表示共享词组 `group_id = target & !GROUP_FLAG`
    target: u32,
}

#[derive(Debug, Clone, Copy)]
struct AbbrEntry {
    initials_mask: u32,
    compact_mask: u32,
    transition_bloom: u64,
    target: u32,
    scopes: u8,
}

#[derive(Debug, Clone, Copy)]
struct NoteEntry {
    bloom: u64,
    offset: u32,
    len: u32,
    slot: u32,
}

#[derive(Debug, Default, Clone)]
pub struct Accel {
    arena: Box<[u8]>,
    keys: Box<[KeyEntry]>,
    /// 长度 65537（或空表时为空）：`head >> 16`（首 2 字节大端 `u16`）在 `keys` 中的起止偏移
    head2_offsets: Box<[u32]>,
    /// 共享 `Arc<Text>` 倒排区间：`group_offsets[g]..group_offsets[g + 1]` 对应 `group_slots` 中的 `slot` 切片
    group_offsets: Box<[u32]>,
    group_slots: Box<[u32]>,
    abbrs: Box<[AbbrEntry]>,
    notes: Box<[NoteEntry]>,
    /// 构建时每个 `slot` 对应的对象 `id`，供顺序变化但文本未变时 O(K) 重映射到新下标
    item_ids: Box<[i64]>,
    /// 构建时全部条目的可搜索内容指纹（顺序无关混合），用于判定是否可跨版本直接复用 `Accel`
    content_signature: u64,
}

#[inline]
fn pack_head4(bytes: &[u8]) -> u32 {
    let b0 = bytes.first().copied().unwrap_or(0);
    let b1 = bytes.get(1).copied().unwrap_or(0);
    let b2 = bytes.get(2).copied().unwrap_or(0);
    let b3 = bytes.get(3).copied().unwrap_or(0);
    u32::from_be_bytes([b0, b1, b2, b3])
}

#[inline]
fn slice_of<'a>(arena: &'a [u8], offset: u32, len: u32) -> &'a [u8] {
    let start = offset as usize;
    &arena[start..start + len as usize]
}

#[inline]
fn mix_commutative(sig: u64) -> u64 {
    let mut z = sig.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// 计算条目集合顺序无关的可搜索内容签名（`id` + 名称/别名/路径/备注/标签集合一致则签名必一致）。
pub fn entries_content_signature(entries: &[Entry]) -> u64 {
    let mut acc = 0u64;
    let mut sum = 0u64;
    for e in entries {
        let h = mix_commutative(e.searchable_fingerprint());
        acc ^= h;
        sum = sum.wrapping_add(h);
    }
    acc ^ sum.rotate_left(17) ^ (entries.len() as u64).wrapping_mul(0x517c_c1b7_2722_0a95)
}

struct CandBits {
    words: Vec<u64>,
    n: usize,
}

impl CandBits {
    #[inline]
    fn new(n: usize) -> Self {
        Self {
            words: vec![0u64; n.div_ceil(64)],
            n,
        }
    }

    #[inline]
    fn set(&mut self, slot: u32) {
        let idx = slot as usize;
        if idx < self.n {
            unsafe {
                *self.words.get_unchecked_mut(idx >> 6) |= 1u64 << (idx & 63);
            }
        }
    }

    #[inline]
    fn into_sorted_vec(self) -> Vec<u32> {
        let mut out = Vec::new();
        for (wi, &w0) in self.words.iter().enumerate() {
            let mut w = w0;
            let base = (wi * 64) as u32;
            while w != 0 {
                let tz = w.trailing_zeros();
                out.push(base + tz);
                w &= w - 1;
            }
        }
        out
    }
}

impl Accel {
    pub fn build(entries: &[Entry]) -> Self {
        let n = entries.len();
        let mut item_ids = Vec::with_capacity(n);
        for e in entries {
            item_ids.push(e.id);
        }
        let content_signature = entries_content_signature(entries);

        // 1) 聚合共享 `Arc<Text>`（标签及同名对象）：只对每个唯一 `Arc<Text>` 建一次索引与缩写位图
        struct SharedAcc<'a> {
            text: &'a Text,
            scopes: u8,
            slots: Vec<u32>,
        }
        let mut shared_map: HashMap<usize, usize> = HashMap::with_capacity(n + 64);
        let mut shared_list: Vec<SharedAcc<'_>> = Vec::with_capacity(n / 2 + 64);

        for (slot, e) in entries.iter().enumerate() {
            let slot_u32 = slot as u32;
            e.for_each_shared_text(|arc_text, is_tag| {
                let ptr = Arc::as_ptr(arc_text) as usize;
                let scope_bit = if is_tag { SCOPE_TAG } else { SCOPE_NAME };
                if let Some(&idx) = shared_map.get(&ptr) {
                    let acc = &mut shared_list[idx];
                    acc.scopes |= scope_bit;
                    if acc.slots.last().copied() != Some(slot_u32) {
                        acc.slots.push(slot_u32);
                    }
                } else {
                    let idx = shared_list.len();
                    shared_map.insert(ptr, idx);
                    shared_list.push(SharedAcc {
                        text: arc_text.as_ref(),
                        scopes: scope_bit,
                        slots: vec![slot_u32],
                    });
                }
            });
        }

        let mut arena: Vec<u8> = Vec::with_capacity(n * 36);
        let mut keys: Vec<KeyEntry> = Vec::with_capacity(n * 4);
        let mut group_offsets: Vec<u32> = vec![0];
        let mut group_slots: Vec<u32> = Vec::with_capacity(n * 2);
        let mut abbrs: Vec<AbbrEntry> = Vec::with_capacity(shared_list.len());
        let mut notes: Vec<NoteEntry> = Vec::new();

        // 将单个源串写入 arena 一次，并就地派生全部 CJK 后缀键与非首词 typo 键（共享字节偏移）
        let push_indexed_str =
            |s: &str, target: u32, arena: &mut Vec<u8>, keys: &mut Vec<KeyEntry>| {
                if s.is_empty() {
                    return;
                }
                let base_offset = arena.len() as u32;
                let bytes = s.as_bytes();
                arena.extend_from_slice(bytes);
                keys.push(KeyEntry {
                    head: pack_head4(bytes),
                    offset: base_offset,
                    len: bytes.len() as u32,
                    target,
                });
                // CJK 后缀共享同一段 arena 字节
                if s.chars().any(is_cjk_char) {
                    for (byte_i, c) in s.char_indices() {
                        if byte_i > 0 && is_cjk_char(c) {
                            let sub = &bytes[byte_i..];
                            keys.push(KeyEntry {
                                head: pack_head4(sub),
                                offset: base_offset + byte_i as u32,
                                len: sub.len() as u32,
                                target,
                            });
                        }
                    }
                }
                // 非起始位置的英文词（长度 ≥ 2）共享同一段 arena 字节
                let mut i = 0;
                while i < bytes.len() {
                    if bytes[i].is_ascii_lowercase() {
                        let start = i;
                        i += 1;
                        while i < bytes.len()
                            && (bytes[i].is_ascii_lowercase()
                                || bytes[i].is_ascii_digit()
                                || matches!(bytes[i], b'_' | b'.' | b'-'))
                        {
                            i += 1;
                        }
                        if i - start >= 2 && start != 0 {
                            let sub = &bytes[start..i];
                            keys.push(KeyEntry {
                                head: pack_head4(sub),
                                offset: base_offset + start as u32,
                                len: sub.len() as u32,
                                target,
                            });
                        }
                    } else {
                        i += 1;
                    }
                }
            };

        for acc in &shared_list {
            let target = if acc.slots.len() == 1 {
                acc.slots[0]
            } else {
                let gid = (group_offsets.len() - 1) as u32;
                group_slots.extend_from_slice(&acc.slots);
                group_offsets.push(group_slots.len() as u32);
                GROUP_FLAG | gid
            };
            acc.text.for_each_index_string(|s| {
                push_indexed_str(s, target, &mut arena, &mut keys);
            });
            let ef = &acc.text.english;
            if ef.initials_mask != 0 && ef.compact_mask != 0 {
                abbrs.push(AbbrEntry {
                    initials_mask: ef.initials_mask,
                    compact_mask: ef.compact_mask,
                    transition_bloom: ef.transition_bloom,
                    target,
                    scopes: acc.scopes,
                });
            }
        }

        // 2) 每条目独有的无盘符路径与非空备注
        for (slot, e) in entries.iter().enumerate() {
            let slot_u32 = slot as u32;
            let pwd = e.path_without_drive();
            if !pwd.is_empty() {
                push_indexed_str(pwd, slot_u32, &mut arena, &mut keys);
            }
            let note = e.note();
            if !note.is_empty() {
                let offset = arena.len() as u32;
                let nb = note.as_bytes();
                arena.extend_from_slice(nb);
                notes.push(NoteEntry {
                    bloom: e.note_bloom(),
                    offset,
                    len: nb.len() as u32,
                    slot: slot_u32,
                });
            }
        }

        let arena_ref = arena.as_slice();
        keys.sort_unstable_by(|a, b| {
            a.head
                .cmp(&b.head)
                .then_with(|| {
                    slice_of(arena_ref, a.offset, a.len).cmp(slice_of(arena_ref, b.offset, b.len))
                })
                .then_with(|| a.target.cmp(&b.target))
        });
        keys.dedup_by(|a, b| {
            a.target == b.target
                && a.head == b.head
                && a.len == b.len
                && slice_of(arena_ref, a.offset, a.len) == slice_of(arena_ref, b.offset, b.len)
        });

        let head2_offsets = if keys.is_empty() {
            Box::new([])
        } else {
            let mut offsets = vec![0u32; 65537];
            let mut cur_h2 = 0usize;
            for (idx, k) in keys.iter().enumerate() {
                let h2 = (k.head >> 16) as usize;
                while cur_h2 < h2 {
                    cur_h2 += 1;
                    offsets[cur_h2] = idx as u32;
                }
            }
            while cur_h2 < 65536 {
                cur_h2 += 1;
                offsets[cur_h2] = keys.len() as u32;
            }
            offsets.into_boxed_slice()
        };

        Self {
            arena: arena.into_boxed_slice(),
            keys: keys.into_boxed_slice(),
            head2_offsets,
            group_offsets: group_offsets.into_boxed_slice(),
            group_slots: group_slots.into_boxed_slice(),
            abbrs: abbrs.into_boxed_slice(),
            notes: notes.into_boxed_slice(),
            item_ids: item_ids.into_boxed_slice(),
            content_signature,
        }
    }

    #[inline]
    pub fn content_signature(&self) -> u64 {
        self.content_signature
    }

    /// 加速结构自身的堆内存字节估算（用于诊断统计）。
    pub fn approx_bytes(&self) -> usize {
        self.arena.len()
            + self.keys.len() * std::mem::size_of::<KeyEntry>()
            + self.head2_offsets.len() * std::mem::size_of::<u32>()
            + self.group_offsets.len() * std::mem::size_of::<u32>()
            + self.group_slots.len() * std::mem::size_of::<u32>()
            + self.abbrs.len() * std::mem::size_of::<AbbrEntry>()
            + self.notes.len() * std::mem::size_of::<NoteEntry>()
            + self.item_ids.len() * std::mem::size_of::<i64>()
    }

    #[inline]
    fn mark_target(&self, target: u32, bits: &mut CandBits) {
        if target & GROUP_FLAG == 0 {
            bits.set(target);
        } else {
            let gid = (target & !GROUP_FLAG) as usize;
            let start = self.group_offsets[gid] as usize;
            let end = self.group_offsets[gid + 1] as usize;
            for &slot in &self.group_slots[start..end] {
                bits.set(slot);
            }
        }
    }

    /// 可能命中的构建期条目下标（已排序去重）。`None` 表示必须按输入顺序扫全部。
    pub fn candidates(&self, query: &Query, n: usize) -> Option<Vec<u32>> {
        match query {
            Query::All => None,
            Query::Nothing => Some(Vec::new()),
            Query::Expr(scorer, mode) => {
                let mut bits = CandBits::new(n);
                if !collect_scorer(self, scorer, *mode, &mut bits) {
                    return None;
                }
                Some(bits.into_sorted_vec())
            }
        }
    }

    /// 将加速表候选映射为当前 `entries` 的有序位置：
    /// - 当条目顺序与构建时一致时零映射开销直接返回；
    /// - 当仅发生热度/收藏重排时，通过 `item_ids -> pos` 在微秒内映射到位图并保序输出，无需重建 `Accel`。
    pub fn candidates_for_current_order<F>(
        &self,
        query: &Query,
        entries: &[Entry],
        mut pos_of: F,
    ) -> Option<Vec<u32>>
    where
        F: FnMut(i64) -> Option<usize>,
    {
        let same_order = self.item_ids.len() == entries.len()
            && self
                .item_ids
                .iter()
                .zip(entries.iter())
                .all(|(&id, e)| id == e.id);
        if same_order {
            return self.candidates(query, entries.len());
        }
        match query {
            Query::All => None,
            Query::Nothing => Some(Vec::new()),
            Query::Expr(scorer, mode) => {
                let mut raw_bits = CandBits::new(self.item_ids.len());
                if !collect_scorer(self, scorer, *mode, &mut raw_bits) {
                    return None;
                }
                let mut cur_bits = CandBits::new(entries.len());
                for (wi, &w0) in raw_bits.words.iter().enumerate() {
                    let mut w = w0;
                    let base = wi * 64;
                    while w != 0 {
                        let slot = base + w.trailing_zeros() as usize;
                        if let Some(&id) = self.item_ids.get(slot) {
                            if let Some(cur_idx) = pos_of(id) {
                                cur_bits.set(cur_idx as u32);
                            }
                        }
                        w &= w - 1;
                    }
                }
                Some(cur_bits.into_sorted_vec())
            }
        }
    }
}

fn collect_scorer(accel: &Accel, scorer: &Scorer, mode: Mode, bits: &mut CandBits) -> bool {
    match scorer {
        Scorer::Term { queries, strict } => {
            for term in queries {
                if term.text.is_empty() {
                    return false; // 空词项在 score 里等于强命中全部
                }
                push_term(accel, term, *strict, mode, bits);
            }
            true
        }
        Scorer::And(l, r) => {
            let mut left = CandBits::new(bits.n);
            let mut right = CandBits::new(bits.n);
            if !collect_scorer(accel, l, mode, &mut left) {
                return false;
            }
            if !collect_scorer(accel, r, mode, &mut right) {
                return false;
            }
            for ((dst, &lw), &rw) in bits
                .words
                .iter_mut()
                .zip(left.words.iter())
                .zip(right.words.iter())
            {
                *dst |= lw & rw;
            }
            true
        }
        Scorer::Or(l, r) => {
            collect_scorer(accel, l, mode, bits) && collect_scorer(accel, r, mode, bits)
        }
        Scorer::Exclude(l, r) => {
            let _ = r;
            collect_scorer(accel, l, mode, bits)
        }
    }
}

fn push_term(accel: &Accel, term: &CompiledTerm, strict: bool, mode: Mode, bits: &mut CandBits) {
    let q = term.text.as_str();
    lookup_prefix(accel, q, bits);
    if strict {
        return;
    }
    if term.has_cjk && term.first_cjk_offset > 0 {
        lookup_prefix(accel, &q[term.first_cjk_offset..], bits);
    }
    if term.is_typo {
        for_each_typo_variant(q, |v| lookup_prefix(accel, v, bits));
    }
    if mode == Mode::All && !accel.notes.is_empty() {
        let q_bloom = term.note_bloom;
        let qb = q.as_bytes();
        let arena = &accel.arena;
        for n in &accel.notes {
            if (n.bloom & q_bloom) == q_bloom && (n.len as usize) >= qb.len() {
                let s = unsafe { std::str::from_utf8_unchecked(slice_of(arena, n.offset, n.len)) };
                if s.contains(q) {
                    bits.set(n.slot);
                }
            }
        }
    }
    if term.is_abbr {
        let req_scope = match mode {
            Mode::Name => SCOPE_NAME,
            Mode::Tag => SCOPE_TAG,
            Mode::All => SCOPE_NAME | SCOPE_TAG,
        };
        let first_bit = term.abbr_first_bit;
        let need = term.abbr_need_mask;
        let trans = term.abbr_transition_bloom;
        for a in &accel.abbrs {
            if (a.scopes & req_scope != 0)
                && (a.initials_mask & first_bit != 0)
                && (a.compact_mask & need == need)
                && (a.transition_bloom & trans == trans)
            {
                accel.mark_target(a.target, bits);
            }
        }
    }
}

fn lookup_prefix(accel: &Accel, prefix: &str, bits: &mut CandBits) {
    let pb = prefix.as_bytes();
    if pb.is_empty() || accel.keys.is_empty() {
        return;
    }

    // 1) 单字节前缀：直接通过双字节目录区间 `[b0<<8 .. (b0+1)<<8]` O(1) 定位，零二分查找
    if pb.len() == 1 {
        let b0 = pb[0] as usize;
        let lo = accel.head2_offsets[b0 << 8] as usize;
        let hi = accel.head2_offsets[(b0 + 1) << 8] as usize;
        for k in &accel.keys[lo..hi] {
            accel.mark_target(k.target, bits);
        }
        return;
    }

    // 2) 双字节前缀：直接通过 `head2_offsets[h2]` O(1) 定位
    let h2 = ((pb[0] as usize) << 8) | (pb[1] as usize);
    let lo = accel.head2_offsets[h2] as usize;
    let hi = accel.head2_offsets[h2 + 1] as usize;
    if lo == hi {
        return;
    }
    let bucket = &accel.keys[lo..hi];
    if pb.len() == 2 {
        for k in bucket {
            if k.len >= 2 {
                accel.mark_target(k.target, bits);
            }
        }
        return;
    }

    // 3) ≥3 字节前缀：仅在双字节分桶内部做寄存器优先二分
    let p_head = pack_head4(pb);
    let arena = &accel.arena;
    let start = bucket.partition_point(|k| {
        if k.head != p_head {
            k.head < p_head
        } else {
            slice_of(arena, k.offset, k.len) < pb
        }
    });

    if pb.len() <= 4 {
        let shift = (4 - pb.len()) * 8;
        let mask = !0u32 << shift;
        let masked_p = p_head & mask;
        for k in &bucket[start..] {
            if (k.head & mask) != masked_p {
                break;
            }
            if k.len as usize >= pb.len() {
                accel.mark_target(k.target, bits);
            }
        }
    } else {
        for k in &bucket[start..] {
            if k.head != p_head {
                break;
            }
            let ks = slice_of(arena, k.offset, k.len);
            if ks.starts_with(pb) {
                accel.mark_target(k.target, bits);
            } else if ks > pb {
                break;
            }
        }
    }
}

#[cfg(test)]
mod fuzz_tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use super::super::engine::{self, Entry, EntrySource, Mode, Synonyms, Text};
    use super::Accel;

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0
        }
        fn range(&mut self, upper: usize) -> usize {
            (self.next() >> 33) as usize % upper
        }
    }

    #[test]
    fn accel_fuzz_equivalence_against_linear_engine() {
        let mut rng = Lcg(0x2026_0200_57AB_1E00);
        let vocab = [
            "Visual Studio Code",
            "Google Chrome",
            "Adobe Photoshop",
            "QuickTimePlayer",
            "my-file_name.exe",
            "忍者神龟",
            "周杰伦 - 晴天",
            "重庆攻略_v2",
            "blender_studio",
            "2d游戏",
            "カタカナテスト",
            "node_app",
        ];
        let tag_pool = ["开发", "设计", "平面游戏", "Dev Tools", "归档", "重要", "阅读"];
        let mut cache: HashMap<String, Arc<Text>> = HashMap::new();
        let mut entries = Vec::new();
        for i in 0..300 {
            let w1 = vocab[rng.range(vocab.len())];
            let w2 = vocab[rng.range(vocab.len())];
            let name = format!("{w1} {w2} {i}");
            let path = format!("D:\\Dir{}\\{}\\{}", i % 7, w2, name);
            let alias = if i % 5 == 0 {
                Some(vocab[rng.range(vocab.len())])
            } else {
                None
            };
            let note = if i % 4 == 0 {
                Some(format!("备注 {} 账号 第{}页", vocab[rng.range(vocab.len())], i % 30))
            } else {
                None
            };
            let t1 = tag_pool[rng.range(tag_pool.len())];
            let t2 = tag_pool[rng.range(tag_pool.len())];
            let mut get_text = |s: &str| {
                cache
                    .entry(s.to_string())
                    .or_insert_with(|| Arc::new(engine::build_text(s)))
                    .clone()
            };
            let tags = vec![get_text(t1), get_text(t2)];
            let src = EntrySource {
                id: i as i64 + 1,
                name: &name,
                path: &path,
                alias,
                note: note.as_deref(),
                is_favorite: i % 6 == 0,
                is_missing: i % 11 == 0,
                item_type: if i % 2 == 0 { "exe" } else { "text" },
            };
            entries.push(Entry::build(&src, tags, &mut get_text));
        }

        let accel = Accel::build(&entries);
        // 同时验证乱序重排后的 `candidates_for_current_order` 等价性
        let mut reordered = entries.clone();
        reordered.reverse();
        let reordered_pos: HashMap<i64, usize> = reordered
            .iter()
            .enumerate()
            .map(|(idx, e)| (e.id, idx))
            .collect();
        assert_eq!(
            accel.content_signature(),
            super::entries_content_signature(&reordered)
        );

        let syn = Synonyms::from_groups(&[
            vec!["vscode".into(), "visual studio code".into()],
            vec!["ps".into(), "photoshop".into()],
            vec!["忍者神龟".into(), "四小王八".into()],
            vec!["2d游戏".into(), "平面游戏".into()],
        ]);

        let atoms = [
            "ps", "vsc", "vscode", "chorme", "chromr", "visul", "blnder", "qtp", "mfn", "dt",
            "rzsg", "cqgl", "晴天", "神龟", "四小王八", "平面游戏", "账号", "第12页", "カタ",
            "@忍者神龟", "@2d游戏", "d", "dir3", "a", "ab", "zzz", "", "@",
        ];
        let modes = [Mode::All, Mode::Name, Mode::Tag];

        for step in 0..5000 {
            let mode = modes[step % modes.len()];
            let q_str = match step % 6 {
                0 => atoms[rng.range(atoms.len())].to_string(),
                1 => format!("{} && {}", atoms[rng.range(atoms.len())], atoms[rng.range(atoms.len())]),
                2 => format!("{} || {}", atoms[rng.range(atoms.len())], atoms[rng.range(atoms.len())]),
                3 => format!("{} !! {}", atoms[rng.range(atoms.len())], atoms[rng.range(atoms.len())]),
                4 => format!(
                    "({} || {}) && !!{}",
                    atoms[rng.range(atoms.len())],
                    atoms[rng.range(atoms.len())],
                    atoms[rng.range(atoms.len())]
                ),
                _ => {
                    let alphabet = b"abcdefghijklmnopqrstuvwxyz0123456789_.-";
                    let len = 1 + rng.range(7);
                    (0..len)
                        .map(|_| alphabet[rng.range(alphabet.len())] as char)
                        .collect()
                }
            };

            let q = engine::compile(&q_str, mode, &syn);
            let lin: Vec<i64> = engine::run(&q, &entries).into_iter().map(|e| e.id).collect();
            let acc: Vec<i64> = match accel.candidates(&q, entries.len()) {
                None => engine::run(&q, &entries).into_iter().map(|e| e.id).collect(),
                Some(cands) => engine::run_candidates(&q, cands.iter().map(|&i| &entries[i as usize]))
                    .into_iter()
                    .map(|e| e.id)
                    .collect(),
            };
            assert_eq!(acc, lin, "mismatch on step={step} mode={mode:?} q={q_str:?}");

            // 验证乱序重映射结果同样 100% 等价
            let lin_rev: Vec<i64> = engine::run(&q, &reordered).into_iter().map(|e| e.id).collect();
            let acc_rev: Vec<i64> =
                match accel.candidates_for_current_order(&q, &reordered, |id| reordered_pos.get(&id).copied()) {
                    None => engine::run(&q, &reordered).into_iter().map(|e| e.id).collect(),
                    Some(cands) => {
                        engine::run_candidates(&q, cands.iter().map(|&i| &reordered[i as usize]))
                            .into_iter()
                            .map(|e| e.id)
                            .collect()
                    }
                };
            assert_eq!(
                acc_rev, lin_rev,
                "reordered mismatch on step={step} mode={mode:?} q={q_str:?}"
            );
        }
    }
}
