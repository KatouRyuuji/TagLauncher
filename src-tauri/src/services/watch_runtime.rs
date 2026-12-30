use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify_debouncer_full::notify::event::{ModifyKind, RenameMode};
use notify_debouncer_full::notify::{EventKind, RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{new_debouncer, DebounceEventResult, Debouncer, RecommendedCache};
use tauri::{AppHandle, Emitter, Manager};

use crate::db::Database;

use super::watch_service::RootKey;
use super::{reconcile_runtime, watch_service};

/// 变更通知防抖窗口：合并改名两段事件与连续写入。
const DEBOUNCE: Duration = Duration::from_millis(800);
/// 已挂上通知的根：低频全量补扫兜底；未挂上的根（离线/挂载失败）也按此间隔重试挂载。
const FULL_SCAN_INTERVAL: Duration = Duration::from_secs(600);
/// 根目录在线但挂不上通知（如部分网络盘）时退回轮询补扫的间隔。
const POLL_INTERVAL: Duration = Duration::from_secs(60);

/// 进程内监视调度：总闸/对象开关变化时整表重载；单个工作线程串行处理所有根的
/// 变更通知与到期补扫，写库不并发。
pub struct FolderWatchHub {
    inner: Mutex<HubInner>,
}

struct HubInner {
    stop: Arc<AtomicBool>,
    wake_tx: Option<Sender<(usize, DebounceEventResult)>>,
    done_rx: Option<Receiver<()>>,
    worker: Option<JoinHandle<()>>,
}

impl FolderWatchHub {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HubInner {
                stop: Arc::new(AtomicBool::new(false)),
                wake_tx: None,
                done_rx: None,
                worker: None,
            }),
        }
    }

    pub fn reload(&self, app: &AppHandle) {
        let mut inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        // 发停止信号并投递唤醒消息，让旧线程无需傻等 1s WAKE_INTERVAL 立即退出。
        inner.stop.store(true, Ordering::SeqCst);
        if let Some(tx) = inner.wake_tx.take() {
            let _ = tx.send((usize::MAX, Ok(Vec::new())));
        }
        inner.done_rx.take();
        inner.worker.take();

        if crate::lifecycle::is_shutting_down() || crate::db::writes_frozen() {
            return;
        }

        let stop = Arc::new(AtomicBool::new(false));
        inner.stop = stop.clone();

        let roots = {
            let db = app.state::<Database>();
            let conn = db.get_conn();
            watch_service::list_active_roots(&conn).unwrap_or_default()
        };
        if roots.is_empty() {
            return;
        }
        let (tx, rx): (Sender<(usize, DebounceEventResult)>, Receiver<_>) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        inner.wake_tx = Some(tx.clone());
        inner.done_rx = Some(done_rx);
        let app = app.clone();
        inner.worker = Some(thread::spawn(move || {
            worker_loop(app, roots, stop, tx, rx);
            let _ = done_tx.send(());
        }));
    }

    /// 退出或重启前同步停止全部文件夹监视并释放底层系统目录句柄（带 800ms 有界超时防离线网络盘卡死关机）。
    pub fn shutdown(&self) {
        let (worker, done_rx) = {
            let mut inner = match self.inner.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            inner.stop.store(true, Ordering::SeqCst);
            if let Some(tx) = inner.wake_tx.take() {
                let _ = tx.send((usize::MAX, Ok(Vec::new())));
            }
            (inner.worker.take(), inner.done_rx.take())
        };
        let completed = match done_rx {
            Some(rx) => rx.recv_timeout(Duration::from_millis(800)).is_ok(),
            None => true,
        };
        if completed {
            if let Some(worker) = worker {
                let _ = worker.join();
            }
        } else {
            // 扫描可能受离线文件系统阻塞；数据库 shutdown 的 query_only 闸门拒绝迟到写入。
            log::warn!("[folder-watch] 退出等待超过 800ms，迟到写入将由数据库 query_only 拒绝");
        }
    }
}

type RootDebouncer = Debouncer<RecommendedWatcher, RecommendedCache>;

struct RootState {
    key: RootKey,
    path: PathBuf,
    debouncer: Option<RootDebouncer>,
    next_scan: Instant,
}

/// 事件分类结果：需入库的路径、是否需对账（删除/移出/改名）、是否需全量补扫（通知溢出/报错）。
#[derive(Default, Debug, PartialEq)]
struct EventPlan {
    import: Vec<PathBuf>,
    reconcile: bool,
    rescan: bool,
}

fn plan_events(result: DebounceEventResult) -> EventPlan {
    let mut plan = EventPlan::default();
    let events = match result {
        Ok(events) => events,
        Err(_) => {
            plan.rescan = true;
            return plan;
        }
    };
    for event in events {
        if event.need_rescan() {
            plan.rescan = true;
            continue;
        }
        match event.kind {
            EventKind::Create(_) => plan.import.extend(event.paths.iter().cloned()),
            EventKind::Modify(ModifyKind::Name(mode)) => {
                plan.reconcile = true;
                if matches!(mode, RenameMode::To | RenameMode::Both) {
                    plan.import.extend(event.paths.last().cloned());
                }
            }
            EventKind::Remove(_) => plan.reconcile = true,
            _ => {}
        }
    }
    plan
}

fn attach(state: &mut RootState, index: usize, tx: &Sender<(usize, DebounceEventResult)>) {
    let tx = tx.clone();
    let mut debouncer = match new_debouncer(DEBOUNCE, None, move |result| {
        let _ = tx.send((index, result));
    }) {
        Ok(debouncer) => debouncer,
        Err(error) => {
            log::warn!("[folder-watch] {} 创建监视失败: {error}", state.key);
            return;
        }
    };
    match debouncer.watch(&state.path, RecursiveMode::Recursive) {
        Ok(()) => state.debouncer = Some(debouncer),
        Err(error) => log::warn!(
            "[folder-watch] {} 挂载变更通知失败，退回 {}s 轮询: {error}",
            state.key,
            POLL_INTERVAL.as_secs()
        ),
    }
}

fn emit_imported(app: &AppHandle, created_count: usize, touched_count: usize) {
    if created_count > 0 || touched_count > 0 {
        let _ = app.emit(
            "folder-watch-imported",
            serde_json::json!({ "createdCount": created_count }),
        );
    }
}

/// 检查或补扫一个监视根：
/// - 首次挂载、通知溢出（`force_rescan == true`）或降级为轮询模式（`debouncer.is_none()`）时执行全量扫描；
/// - 当系统通知（`ReadDirectoryChangesW`）已健康挂载且无溢出时，仅做轻量目录在线探活，不再每 600s 盲扫数万文件。
fn check_or_scan_root(
    app: &AppHandle,
    state: &mut RootState,
    index: usize,
    tx: &Sender<(usize, DebounceEventResult)>,
    stop: &AtomicBool,
    force_rescan: bool,
) {
    let online = state.path.is_dir();
    if !online {
        // 根目录离线（如移动硬盘拔出）：释放旧监视句柄，待盘重新接入时重新挂载并补扫
        state.debouncer = None;
        state.next_scan = Instant::now() + FULL_SCAN_INTERVAL;
        return;
    }
    let was_unattached = state.debouncer.is_none();
    if was_unattached {
        attach(state, index, tx);
    }
    let polling_fallback = state.debouncer.is_none();
    state.next_scan = Instant::now()
        + if polling_fallback {
            POLL_INTERVAL
        } else {
            FULL_SCAN_INTERVAL
        };

    if (was_unattached || polling_fallback || force_rescan)
        && !stop.load(Ordering::Acquire)
        && !crate::lifecycle::is_shutting_down()
        && !crate::db::writes_frozen()
    {
        let db = app.state::<Database>();
        match watch_service::scan_root_with_stop(&db, state.key, Some(stop)) {
            Ok(result) => emit_imported(app, result.created_count, result.items.len()),
            Err(error) => log::warn!("[folder-watch] {} 补扫失败: {error}", state.key),
        }
    }
}

fn worker_loop(
    app: AppHandle,
    roots: Vec<(RootKey, String)>,
    stop: Arc<AtomicBool>,
    tx: Sender<(usize, DebounceEventResult)>,
    rx: Receiver<(usize, DebounceEventResult)>,
) {
    let now = Instant::now();
    let mut states: Vec<RootState> = roots
        .into_iter()
        .map(|(key, path)| RootState {
            key,
            path: PathBuf::from(path),
            debouncer: None,
            next_scan: now,
        })
        .collect();

    while !stop.load(Ordering::Acquire)
        && !crate::lifecycle::is_shutting_down()
        && !crate::db::writes_frozen()
    {
        for (index, state) in states.iter_mut().enumerate() {
            if stop.load(Ordering::Acquire)
                || crate::lifecycle::is_shutting_down()
                || crate::db::writes_frozen()
            {
                break;
            }
            if Instant::now() >= state.next_scan {
                check_or_scan_root(&app, state, index, &tx, &stop, false);
            }
        }
        if stop.load(Ordering::Acquire)
            || crate::lifecycle::is_shutting_down()
            || crate::db::writes_frozen()
        {
            break;
        }
        // 精准阻塞至最近一个监视根的下次补扫时刻；reload/shutdown 会通过 wake_tx 立即唤醒，空闲期零 1Hz 轮询。
        let now = Instant::now();
        let wait = states
            .iter()
            .map(|s| s.next_scan.saturating_duration_since(now))
            .min()
            .unwrap_or(FULL_SCAN_INTERVAL);
        let (index, result) = match rx.recv_timeout(wait) {
            Ok(message) => message,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if stop.load(Ordering::Acquire)
            || crate::lifecycle::is_shutting_down()
            || crate::db::writes_frozen()
        {
            break;
        }
        let Some(state) = states.get_mut(index) else {
            continue;
        };
        let plan = plan_events(result);
        if plan.rescan {
            log::warn!(
                "[folder-watch] {} 变更通知溢出或报错，立即执行全量补扫",
                state.key
            );
            check_or_scan_root(&app, state, index, &tx, &stop, true);
        }
        if !plan.import.is_empty()
            && !stop.load(Ordering::Acquire)
            && !crate::lifecycle::is_shutting_down()
            && !crate::db::writes_frozen()
        {
            let db = app.state::<Database>();
            match watch_service::import_event_paths(&db, state.key, &plan.import) {
                Ok(result) => emit_imported(&app, result.created_count, result.items.len()),
                Err(error) => {
                    log::warn!("[folder-watch] {} 增量入库失败: {error}", state.key)
                }
            }
        }
        if plan.reconcile
            && !stop.load(Ordering::Acquire)
            && !crate::lifecycle::is_shutting_down()
            && !crate::db::writes_frozen()
        {
            reconcile_runtime::request_reconcile(&app, true);
        }
    }
    drop(states);
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify_debouncer_full::notify::event::{CreateKind, Flag, RemoveKind};
    use notify_debouncer_full::notify::Event;
    use notify_debouncer_full::DebouncedEvent;

    fn debounced(event: Event) -> DebouncedEvent {
        DebouncedEvent::new(event, Instant::now())
    }

    #[test]
    fn create_imports_and_remove_reconciles() {
        let plan = plan_events(Ok(vec![
            debounced(Event::new(EventKind::Create(CreateKind::Any)).add_path("D:/r/a.mp4".into())),
            debounced(Event::new(EventKind::Remove(RemoveKind::Any)).add_path("D:/r/b.mp4".into())),
        ]));
        assert_eq!(plan.import, vec![PathBuf::from("D:/r/a.mp4")]);
        assert!(plan.reconcile);
        assert!(!plan.rescan);
    }

    #[test]
    fn rename_imports_new_path_and_reconciles() {
        let plan = plan_events(Ok(vec![debounced(
            Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
                .add_path("D:/r/old.mp4".into())
                .add_path("D:/r/new.mp4".into()),
        )]));
        assert_eq!(plan.import, vec![PathBuf::from("D:/r/new.mp4")]);
        assert!(plan.reconcile);
    }

    #[test]
    fn rename_from_only_reconciles() {
        let plan = plan_events(Ok(vec![debounced(
            Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::From)))
                .add_path("D:/r/gone.mp4".into()),
        )]));
        assert!(plan.import.is_empty());
        assert!(plan.reconcile);
    }

    #[test]
    fn content_changes_are_ignored() {
        let plan = plan_events(Ok(vec![debounced(
            Event::new(EventKind::Modify(ModifyKind::Any)).add_path("D:/r/a.mp4".into()),
        )]));
        assert_eq!(plan, EventPlan::default());
    }

    #[test]
    fn overflow_and_errors_request_rescan() {
        let plan = plan_events(Ok(vec![debounced(
            Event::new(EventKind::Other).set_flag(Flag::Rescan),
        )]));
        assert!(plan.rescan);
        let plan = plan_events(Err(vec![notify_debouncer_full::notify::Error::generic(
            "boom",
        )]));
        assert!(plan.rescan);
    }

    /// 真实系统变更通知：新建文件后数秒内收到可入库的事件（需真实 Windows，Wine 下不保证）。
    #[test]
    fn real_notification_delivers_created_file() {
        let root = std::env::temp_dir().join(format!("tl_watch_rt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let (tx, rx) = mpsc::channel();
        let mut state = RootState {
            key: RootKey::Item(1),
            path: root.clone(),
            debouncer: None,
            next_scan: Instant::now(),
        };
        attach(&mut state, 0, &tx);
        assert!(state.debouncer.is_some(), "挂载变更通知失败");
        let file = root.join("fresh.mp4");
        std::fs::write(&file, b"x").unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = false;
        while Instant::now() < deadline && !seen {
            if let Ok((index, result)) = rx.recv_timeout(Duration::from_millis(200)) {
                assert_eq!(index, 0);
                seen = plan_events(result)
                    .import
                    .iter()
                    .any(|p| p.ends_with("fresh.mp4"));
            }
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
        assert!(seen, "5 秒内未收到新建文件的变更通知");
    }
}
