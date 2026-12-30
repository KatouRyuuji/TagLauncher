//! 收纳会话（全局极速阶段③）：资源管理器右键「用 TagLauncher 收纳…」、「发送到」把路径交给
//! 本进程，合并成一个会话后弹快速窗让用户选动作（打标签 / 放入文件柜 / 仅导入）。
//!
//! - 经典动词多选时每个选中项各起一个进程（`--collect "%1"`），单实例插件把参数转给主实例；
//!   主实例在 [`QUIET`] 静默窗口内把同一批合并成一个会话，只弹一次。「发送到」一次带全部路径。
//! - 会话进行中（快速窗还没处理完）又来的路径并入同一会话（去重），快速窗收到更新。
//! - 参数只当路径数据：去引号与空白、必须是存在的绝对路径、按不区分大小写去重，总数上限
//!   [`MAX_COLLECT`]，绝不执行。
//! - 写入不在这里做：快速窗按动作调用与主窗相同的导入命令（add_items + 导入上下文），
//!   提交后由 data_sync 广播 data-changed。
//! - 「记住本次选择」存设置 `collect.remember`，下次收纳由快速窗直接按它执行。

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::services::settings_service;
use crate::Database;

pub const QUICK_COLLECT_EVENT: &str = "quick-collect";
pub const COLLECT_ARG: &str = crate::shell_integration::COLLECT_ARG;
/// 每项一进程时，后续进程到达的间隔一般是几十毫秒；400ms 内没有新到达就算一批
pub const QUIET: Duration = Duration::from_millis(400);
/// 一次会话最多收纳的路径数
pub const MAX_COLLECT: usize = 1000;
pub const PREF_KEY: &str = "collect.remember";

/// 取出 `--collect` 之后的全部参数（它们都是路径数据）。没有 `--collect` 返回 None。
pub fn collect_args<I, S>(args: I) -> Option<Vec<String>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut it = args.into_iter();
    it.by_ref().find(|a| a.as_ref() == COLLECT_ARG)?;
    Some(it.map(|a| a.as_ref().to_string()).collect())
}

pub(crate) fn path_key(path: &str) -> String {
    path.replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

/// 规范化一个参数：去两端空白与引号；必须是绝对路径且存在。
pub fn normalize_arg(raw: &str) -> Option<String> {
    let s = raw.trim().trim_matches('"').trim();
    if s.is_empty() {
        return None;
    }
    let p = Path::new(s);
    if !p.is_absolute() || !p.exists() {
        return None;
    }
    // 去掉末尾分隔符（盘符根 "C:\" 保留）
    let trimmed = s.trim_end_matches(['\\', '/']);
    let out = if trimmed.ends_with(':') || trimmed.is_empty() {
        s.to_string()
    } else {
        trimmed.to_string()
    };
    Some(out)
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CollectSession {
    /// 会话编号：处理完（collect_finish）后下一批换新编号
    pub id: u64,
    pub paths: Vec<String>,
    /// 合并了几次调用（每项一进程时 = 选中项数）
    pub invocations: u32,
    /// 被丢弃的无效参数数（不存在、不是绝对路径）
    pub invalid: u32,
    /// 超过上限被截断
    pub truncated: bool,
    /// 第一批到达时刻（Unix 毫秒）
    pub started_ms: u64,
}

#[derive(Default)]
struct Inner {
    session: CollectSession,
    keys: HashSet<String>,
    /// 每次到达自增：静默窗口结束时只有最后一次到达负责弹出
    arrival: u64,
    next_id: u64,
    /// 当前会话是否已向用户弹出展示（避免隐藏搜索窗时误清仍在 QUIET 静默窗口内攒批的新会话）
    presented: bool,
}

impl Inner {
    /// 并入一批参数（纯逻辑，便于单测）。返回这次到达的序号。
    fn merge(&mut self, raw: &[String], now_ms: u64) -> u64 {
        if self.session.id == 0 {
            self.next_id += 1;
            self.session.id = self.next_id;
            self.session.started_ms = now_ms;
        }
        self.session.invocations += 1;
        for arg in raw {
            let Some(path) = normalize_arg(arg) else {
                self.session.invalid += 1;
                continue;
            };
            if !self.keys.insert(path_key(&path)) {
                continue;
            }
            if self.session.paths.len() >= MAX_COLLECT {
                self.session.truncated = true;
                continue;
            }
            self.session.paths.push(path);
        }
        self.arrival += 1;
        self.arrival
    }

    /// 处理完会话的前 `handled` 条；之后到达的保留为下一个会话。返回是否还有剩余。
    fn finish(&mut self, id: u64, handled: usize) -> bool {
        if self.session.id != id {
            return self.session.id != 0;
        }
        let rest: Vec<String> = self
            .session
            .paths
            .split_off(handled.min(self.session.paths.len()));
        self.keys = rest.iter().map(|p| path_key(p)).collect();
        if rest.is_empty() {
            self.session = CollectSession::default();
            self.presented = false;
            return false;
        }
        self.next_id += 1;
        self.presented = false;
        self.session = CollectSession {
            id: self.next_id,
            paths: rest,
            invocations: 1,
            invalid: 0,
            truncated: false,
            started_ms: crate::quick::now_ms(),
        };
        true
    }

    /// 若当前收纳会话已向用户弹出（非静默攒批期），清掉会话并返回 true。
    fn cancel_presented(&mut self) -> bool {
        if !self.presented || self.session.id == 0 {
            return false;
        }
        self.session = CollectSession::default();
        self.keys.clear();
        self.presented = false;
        true
    }
}

#[derive(Default)]
pub struct CollectState {
    inner: Mutex<Inner>,
}

impl CollectState {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn snapshot(&self) -> Option<CollectSession> {
        let inner = self.lock();
        (inner.session.id != 0).then(|| inner.session.clone())
    }
}

/// 本次 submit 的 merge 结果。不是 COPYDATA 窗口过程的 transport ACK（插件在 callback 后无条件返回 1）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeReceipt {
    pub merge_committed: bool,
    pub pending: bool,
    pub session_id: u64,
    pub path_count: usize,
    pub invalid: u32,
    pub arrival: u64,
    /// 新批次因队列已满被拒绝时的说明；成功/暂存时为 None。
    pub error: Option<String>,
}

impl MergeReceipt {
    fn from_inner(inner: &Inner, arrival: u64) -> Self {
        Self {
            merge_committed: inner.session.id != 0,
            pending: false,
            session_id: inner.session.id,
            path_count: inner.session.paths.len(),
            invalid: inner.session.invalid,
            arrival,
            error: None,
        }
    }

    fn pending() -> Self {
        Self {
            merge_committed: false,
            pending: true,
            session_id: 0,
            path_count: 0,
            invalid: 0,
            arrival: 0,
            error: None,
        }
    }

    fn rejected(error: String) -> Self {
        Self {
            merge_committed: false,
            pending: false,
            session_id: 0,
            path_count: 0,
            invalid: 0,
            arrival: 0,
            error: Some(error),
        }
    }
}

const PENDING_MAX_BATCHES: usize = 64;

fn pending_queue() -> &'static Mutex<Vec<(Option<String>, Vec<String>)>> {
    static Q: OnceLock<Mutex<Vec<(Option<String>, Vec<String>)>>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(Vec::new()))
}

fn pending_path_count(q: &[(Option<String>, Vec<String>)]) -> usize {
    q.iter().map(|(_, p)| p.len()).sum()
}

fn pending_overflow_error() -> String {
    format!(
        "收纳队列已满（最多 {PENDING_MAX_BATCHES} 批或 {MAX_COLLECT} 条路径），新的一批已被拒绝，已有队列未丢弃"
    )
}

fn try_push_pending(
    q: &mut Vec<(Option<String>, Vec<String>)>,
    req: Option<String>,
    raw: Vec<String>,
) -> Result<(), String> {
    // 有限容量：批次数与路径总数都封顶。满时拒绝新批并返回明确错误，不丢弃已有队列。
    if q.len() >= PENDING_MAX_BATCHES || pending_path_count(q) + raw.len() > MAX_COLLECT {
        return Err(pending_overflow_error());
    }
    q.push((req, raw));
    Ok(())
}

fn push_pending(req: Option<String>, raw: Vec<String>) -> Result<(), String> {
    let mut q = pending_queue().lock().unwrap_or_else(|e| e.into_inner());
    try_push_pending(&mut q, req, raw)
}

/// 冲刷暂存。正常启动里插件 init 时 state 已可 merge，队列应为空。
/// take 后再 submit，同一批不会被二次入队；merge 仍按 path_key 去重，避免双层兜底叠路径。
pub fn flush_pending(app: &AppHandle) {
    let batch = {
        let mut q = pending_queue().lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *q)
    };
    for (req, raw) in batch {
        let receipt = submit(app, raw, req.as_deref());
        crate::menu_delivery::record_merge(req.as_deref(), &receipt);
    }
}

/// E2E 用：debug 构建且设了 TAGLAUNCHER_E2E_NO_ACTIVATE 时弹快速窗不抢前台（测试机守护不允许）
fn activate_on_show() -> bool {
    !(cfg!(debug_assertions) && std::env::var_os("TAGLAUNCHER_E2E_NO_ACTIVATE").is_some())
}

/// 收到一批路径（首个实例的启动参数，或单实例转发来的参数）。静默窗口后弹出。
/// 返回本次 merge 的 receipt；CollectState 尚未注册时不丢弃，暂存待 flush。
pub fn submit(app: &AppHandle, raw: Vec<String>, req: Option<&str>) -> MergeReceipt {
    let Some(state) = app.try_state::<CollectState>() else {
        return match push_pending(req.map(str::to_string), raw) {
            Ok(()) => MergeReceipt::pending(),
            Err(error) => MergeReceipt::rejected(error),
        };
    };
    let (arrival, receipt) = {
        let mut inner = state.lock();
        let arrival = inner.merge(&raw, crate::quick::now_ms());
        let receipt = MergeReceipt::from_inner(&inner, arrival);
        log::info!(
            "[collect] submit arrival={arrival} session={} paths={} invalid={} truncated={} committed={}",
            receipt.session_id,
            receipt.path_count,
            receipt.invalid,
            inner.session.truncated,
            receipt.merge_committed
        );
        (arrival, receipt)
    };
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("tl-collect".into())
        .spawn(move || {
            std::thread::sleep(QUIET);
            let state = app.state::<CollectState>();
            if state.lock().arrival != arrival {
                return; // 之后又有到达，由最后一次负责
            }
            present(&app);
        });
    receipt
}

/// 立即并入并弹出：拖入、剪贴板、热键 B 的来源本身就是一份完整列表，不需要等静默窗口。
/// 只并入有效路径；一条有效路径都没有时不建会话，返回 None。
pub fn submit_now(app: &AppHandle, raw: Vec<String>) -> Option<CollectSession> {
    let state = app.try_state::<CollectState>()?;
    if !raw.iter().any(|p| normalize_arg(p).is_some()) {
        return None;
    }
    // 并入后递增 arrival：之前右键菜单留下的静默线程看到序号变化就不再弹出，由这里负责
    state.lock().merge(&raw, crate::quick::now_ms());
    let snapshot = state.snapshot();
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("tl-collect-now".into())
        .spawn(move || present(&app));
    snapshot
}

/// 快速窗收起（失焦隐藏 / Alt+F4）时取消已弹出的未提交收纳会话，避免下次唤出快速搜索或再次右键收纳时
/// 残留旧会话；仍在 QUIET 静默攒批窗口内的新到达会话不受影响。
pub(crate) fn cancel_presented(app: &AppHandle) -> bool {
    let Some(state) = app.try_state::<CollectState>() else {
        return false;
    };
    let cancelled = state.lock().cancel_presented();
    if cancelled {
        if let Some(w) = app.get_webview_window(crate::quick::QUICK_LABEL) {
            let _ = w.emit(QUICK_COLLECT_EVENT, Option::<CollectSession>::None);
        }
    }
    cancelled
}

/// 把当前会话交给快速窗（必要时创建窗口）。在非主线程调用。
fn present(app: &AppHandle) {
    let state = app.state::<CollectState>();
    let Some(session) = state.snapshot() else {
        log::info!("[collect] present skipped: no session");
        return;
    };
    // 既无有效路径也无无效路径反馈（如裸 `--collect` 空调用）：静默清理，不弹空收纳窗
    if session.paths.is_empty() && session.invalid == 0 {
        let _ = state.lock().finish(session.id, 0);
        return;
    }
    if session.paths.is_empty() {
        log::warn!(
            "[collect] present: session={} has no valid paths (invalid={})",
            session.id,
            session.invalid
        );
    }
    if let Err(e) = crate::quick::show(app, session.started_ms, activate_on_show()) {
        log::warn!("[collect] 弹出快速窗失败：{e}");
        return;
    }
    {
        let mut inner = state.lock();
        if inner.session.id == session.id {
            inner.presented = true;
        }
    }
    if let Some(w) = app.get_webview_window(crate::quick::QUICK_LABEL) {
        let _ = w.emit(QUICK_COLLECT_EVENT, &session);
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CollectAction {
    Tag,
    Cabinet,
    Import,
}

/// 记住的收纳选择
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CollectPreference {
    pub action: CollectAction,
    #[serde(default)]
    pub tag_ids: Vec<i64>,
    #[serde(default)]
    pub cabinet_id: Option<i64>,
    /// 含文件夹时的导入方式：folder / contents / both（与主窗导入对话框同义）
    #[serde(default)]
    pub folder_mode: Option<String>,
}

impl CollectPreference {
    pub fn validate(&self) -> Result<(), String> {
        match self.action {
            CollectAction::Tag if self.tag_ids.is_empty() => {
                return Err("记住「打标签」需要至少一个标签".into())
            }
            CollectAction::Cabinet if self.cabinet_id.is_none() => {
                return Err("记住「放入文件柜」需要指定文件柜".into())
            }
            _ => {}
        }
        match self.folder_mode.as_deref() {
            None | Some("folder" | "contents" | "both") => Ok(()),
            Some(other) => Err(format!("未知的文件夹导入方式「{other}」")),
        }
    }
}

pub fn read_preference(conn: &rusqlite::Connection) -> Option<CollectPreference> {
    let raw = settings_service::get_setting(conn, PREF_KEY)?;
    if raw.trim().is_empty() {
        return None;
    }
    serde_json::from_str::<CollectPreference>(&raw)
        .ok()
        .filter(|p| p.validate().is_ok())
}

// ───────────────────────────── 命令 ─────────────────────────────

/// 快速窗启动或收到事件时拉取当前会话（窗口刚创建时可能错过事件）
#[tauri::command]
pub fn collect_session(state: State<CollectState>) -> Option<CollectSession> {
    state.snapshot()
}

/// 判定收纳结束后的延迟销毁是否继续执行：仅当等待完整到期且未进入退出态时返回 true。
fn wait_before_collect_cleanup(delay: Duration) -> bool {
    crate::lifecycle::sleep_or_shutdown(delay)
}

/// 快速窗处理完（或取消）会话：清掉前 handled 条；处理期间新到的路径作为下一个会话再弹出。
/// 快速搜索功能没开时，收纳完销毁窗口，不常驻。
#[tauri::command]
pub fn collect_finish(app: AppHandle, state: State<CollectState>, id: u64, handled: usize) {
    let more = state.lock().finish(id, handled);
    if more {
        let app = app.clone();
        std::thread::spawn(move || present(&app));
        return;
    }
    crate::quick::hide(&app);
    if !crate::desktop::quick_window_needed(&app) {
        let app = app.clone();
        std::thread::spawn(move || {
            // 等本次 invoke 回包送达后再销毁；若应用进入退出态则立即中止
            if !wait_before_collect_cleanup(Duration::from_millis(300)) {
                return;
            }
            crate::quick::cleanup_collect_window(&app);
        });
    }
}

/// The callback only publishes the lifecycle decision; it must not do platform IO.
pub(crate) fn commit_idle_cleanup<T>(
    state: &CollectState,
    commit: impl FnOnce() -> T,
) -> Option<T> {
    crate::quick_executor::commit_if_idle(&state.inner, |inner| inner.session.id == 0, commit)
}

/// 快速窗发起的收纳（拖入文件、收纳剪贴板）：路径只当数据处理，与右键参数同一套校验。
#[tauri::command]
pub fn collect_submit(app: AppHandle, paths: Vec<String>) -> Result<CollectSession, String> {
    submit_now(&app, paths).ok_or_else(|| "没有可收纳的项目：需要是存在的文件或文件夹".to_string())
}

#[tauri::command]
pub fn get_collect_preference(db: State<Database>) -> Option<CollectPreference> {
    match db.query_conn() {
        Ok(ro) => read_preference(ro.conn()),
        Err(_) => read_preference(&db.get_conn()),
    }
}

/// 保存（Some）或清除（None）记住的收纳选择
#[tauri::command]
pub fn set_collect_preference(
    db: State<Database>,
    preference: Option<CollectPreference>,
) -> Result<Option<CollectPreference>, String> {
    crate::db::ensure_writes_allowed()?;
    let conn = db.get_conn();
    match &preference {
        Some(p) => {
            p.validate()?;
            let raw = serde_json::to_string(p).map_err(|e| e.to_string())?;
            settings_service::set_setting(&conn, PREF_KEY, &raw)?;
        }
        None => settings_service::set_setting(&conn, PREF_KEY, "")?,
    }
    Ok(read_preference(&conn))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_files(tag: &str, n: usize) -> (std::path::PathBuf, Vec<String>) {
        let dir = std::env::temp_dir().join(format!("tl_collect_{}_{tag}_{n}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let files = (0..n)
            .map(|i| {
                let p = dir.join(format!("f{i}.txt"));
                std::fs::write(&p, b"x").unwrap();
                p.to_string_lossy().to_string()
            })
            .collect();
        (dir, files)
    }

    #[test]
    fn cleanup_checks_live_session_at_commit_not_when_scheduled() {
        use std::sync::{Arc, Barrier};
        let state = Arc::new(CollectState::default());
        let scheduled = Arc::new(Barrier::new(2));
        let merged = Arc::new(Barrier::new(2));
        let worker_state = state.clone();
        let a = scheduled.clone();
        let b = merged.clone();
        let cleanup = std::thread::spawn(move || {
            assert!(worker_state.snapshot().is_none());
            a.wait();
            b.wait();
            commit_idle_cleanup(&worker_state, || {
                panic!("new collect must invalidate old cleanup")
            })
        });
        scheduled.wait();
        state.lock().merge(&[], 1);
        merged.wait();
        assert!(cleanup.join().unwrap().is_none());
        assert!(state.snapshot().is_some());
    }

    #[test]
    fn cleanup_publishes_destroy_before_allowing_a_new_merge() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Barrier,
        };
        let state = Arc::new(CollectState::default());
        let queued = Arc::new(AtomicBool::new(false));
        let attempt = Arc::new(Barrier::new(2));
        let worker_state = state.clone();
        let worker_queued = queued.clone();
        let a = attempt.clone();
        let merge = std::thread::spawn(move || {
            a.wait();
            let mut guard = worker_state.lock();
            assert!(worker_queued.load(Ordering::SeqCst));
            guard.merge(&[], 1);
        });
        assert!(commit_idle_cleanup(&state, || {
            attempt.wait();
            queued.store(true, Ordering::SeqCst);
        })
        .is_some());
        merge.join().unwrap();
        assert!(state.snapshot().is_some());
    }

    #[test]
    fn collect_args_take_everything_after_flag() {
        assert_eq!(collect_args(["--show"]), None);
        assert_eq!(
            collect_args(["--background", "--collect", "D:\\a b.txt", "--show"]),
            Some(vec!["D:\\a b.txt".to_string(), "--show".to_string()])
        );
        assert_eq!(collect_args(["--collect"]), Some(vec![]));
        // --tl-menu-req 必须在 --collect 之前；之后的全部参数仍只是路径数据
        assert_eq!(
            collect_args(["--tl-menu-req", "abc123", "--collect", r"D:\a.txt"]),
            Some(vec![r"D:\a.txt".to_string()])
        );
    }

    #[test]
    fn merge_receipt_comes_from_this_merge() {
        let (dir, files) = tmp_files("receipt", 1);
        let mut inner = Inner::default();
        let arrival = inner.merge(&[files[0].clone()], 1);
        let receipt = MergeReceipt::from_inner(&inner, arrival);
        assert!(receipt.merge_committed);
        assert!(!receipt.pending);
        assert_eq!(receipt.session_id, inner.session.id);
        assert_eq!(receipt.path_count, 1);
        assert_eq!(receipt.arrival, arrival);
        assert_ne!(receipt.session_id, 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn merge_dedupes_drops_invalid_and_keeps_one_session() {
        let (dir, files) = tmp_files("merge", 3);
        let mut inner = Inner::default();
        // 每项一进程：三次到达并入同一会话
        let a1 = inner.merge(&[files[0].clone()], 1);
        inner.merge(&[format!("\"{}\"", files[1])], 2);
        let a3 = inner.merge(
            &[
                files[2].clone(),
                files[0].clone(),
                "relative.txt".into(),
                "C:\\不存在\\x".into(),
            ],
            3,
        );
        assert!(a3 > a1);
        assert_eq!(inner.session.paths, files);
        assert_eq!(inner.session.invocations, 3);
        assert_eq!(inner.session.invalid, 2);
        assert_eq!(inner.session.started_ms, 1);
        let id = inner.session.id;
        // 处理了前 2 条时第 3 条才到：剩下的成为下一个会话
        assert!(inner.finish(id, 2));
        assert_ne!(inner.session.id, id);
        assert_eq!(inner.session.paths, vec![files[2].clone()]);
        assert!(!inner.finish(inner.session.id, 1));
        assert_eq!(inner.session.id, 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn merge_caps_session_size() {
        let (dir, files) = tmp_files("finish", 3);
        let mut inner = Inner::default();
        inner.session.paths = (0..MAX_COLLECT).map(|i| format!("X:\\{i}")).collect();
        inner.session.id = 1;
        inner.merge(&files, 0);
        assert_eq!(inner.session.paths.len(), MAX_COLLECT);
        assert!(inner.session.truncated);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn preference_requires_target_for_tag_and_cabinet() {
        let p = |action, tag_ids: Vec<i64>, cabinet_id| CollectPreference {
            action,
            tag_ids,
            cabinet_id,
            folder_mode: None,
        };
        assert!(p(CollectAction::Import, vec![], None).validate().is_ok());
        assert!(p(CollectAction::Tag, vec![], None).validate().is_err());
        assert!(p(CollectAction::Tag, vec![1], None).validate().is_ok());
        assert!(p(CollectAction::Cabinet, vec![], None).validate().is_err());
        let mut bad = p(CollectAction::Import, vec![], None);
        bad.folder_mode = Some("everything".into());
        assert!(bad.validate().is_err());
        let json = serde_json::to_string(&p(CollectAction::Cabinet, vec![], Some(3))).unwrap();
        assert_eq!(
            json,
            r#"{"action":"cabinet","tagIds":[],"cabinetId":3,"folderMode":null}"#
        );
    }

    #[test]
    fn pending_overflow_rejects_new_batch_and_keeps_existing() {
        let mut q = Vec::new();
        for i in 0..PENDING_MAX_BATCHES {
            try_push_pending(&mut q, Some(format!("r{i}")), vec![format!(r"D:\a{i}.txt")])
                .expect("under cap");
        }
        let err =
            try_push_pending(&mut q, Some("new".into()), vec![r"D:\new.txt".into()]).unwrap_err();
        assert!(err.contains("已满"), "{err}");
        assert!(err.contains("已被拒绝"), "{err}");
        assert_eq!(q.len(), PENDING_MAX_BATCHES, "不得丢弃最旧批次");
        assert_eq!(q[0].0.as_deref(), Some("r0"));
        let last_req = format!("r{}", PENDING_MAX_BATCHES - 1);
        assert_eq!(
            q[PENDING_MAX_BATCHES - 1].0.as_deref(),
            Some(last_req.as_str())
        );
        let receipt = MergeReceipt::rejected(err);
        assert!(!receipt.merge_committed && !receipt.pending);
        assert!(receipt.error.as_ref().unwrap().contains("已被拒绝"));
    }

    #[test]
    fn pending_path_cap_rejects_without_dropping_queued_paths() {
        let mut q = Vec::new();
        let first = vec![r"D:\keep.txt".to_string(); 10];
        try_push_pending(&mut q, Some("keep".into()), first).unwrap();
        let too_many = vec![r"D:\x.txt".to_string(); MAX_COLLECT];
        let err = try_push_pending(&mut q, Some("overflow".into()), too_many).unwrap_err();
        assert!(err.contains("已满"), "{err}");
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].0.as_deref(), Some("keep"));
        assert_eq!(q[0].1.len(), 10);
    }

    #[test]
    fn collect_cleanup_wait_proceeds_when_running_and_aborts_on_shutdown() {
        let _g = crate::lifecycle::test_serial()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::lifecycle::reset_for_test();
        assert!(
            wait_before_collect_cleanup(Duration::from_millis(2)),
            "正常运行期等待到期必须返回 true 以销毁收纳临时快速窗"
        );
        crate::lifecycle::begin_shutdown();
        assert!(
            !wait_before_collect_cleanup(Duration::from_secs(5)),
            "应用进入退出态必须立即返回 false 中止延迟销毁"
        );
        crate::lifecycle::reset_for_test();
    }
}
