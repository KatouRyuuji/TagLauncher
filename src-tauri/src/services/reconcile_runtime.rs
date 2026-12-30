// ============================================================================
// services/reconcile_runtime.rs — 对账调度（读取与对账解耦后的唯一触发口）
// ----------------------------------------------------------------------------
// get_items / get_cabinet_items 已纯读化（不再内联对账）。对账统一由本模块
// 调度：启动后 ~2s 首跑、60s 周期节流、手动刷新/命令强制触发。
// 执行沿用服务层三段式（锁内快照 → 锁外重 IO 计划 → 锁内批量回写），
// in_flight 防慢盘重入；有实际写入才 emit `items-reconciled`（摘要负载），
// 前端监听后走纯读的 loadAll。
// ============================================================================

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

use crate::services::cabinet_service;
use crate::services::item_service;

const THROTTLE: Duration = Duration::from_secs(60);

pub struct ReconcileScheduler {
    last_run: Mutex<Option<Instant>>,
    in_flight: AtomicBool,
    /// 对账在跑期间到达的强制请求：登记后在跑完立即补一轮（手动刷新不再被静默丢弃）
    pending_force: AtomicBool,
    /// acquire/release 与 pending 登记的互斥门，防「登记 pending 与释放 in_flight」竞态
    gate: Mutex<()>,
    /// 对账执行全局串行化：后台对账与 reconcile_items wait=true 同步对账不得并发
    /// （并发会拿同一快照重复计划/回写，并污染 wait=true 的测时）
    sweep_lock: Mutex<()>,
}

impl ReconcileScheduler {
    pub fn new() -> Self {
        Self {
            last_run: Mutex::new(None),
            in_flight: AtomicBool::new(false),
            pending_force: AtomicBool::new(false),
            gate: Mutex::new(()),
            sweep_lock: Mutex::new(()),
        }
    }
}

#[derive(serde::Serialize, Clone)]
pub struct ReconcileSummary {
    /// wait=true：本遍是否有实际写入；wait=false：是否真启动了对账
    pub changed: bool,
    pub marked_missing: usize,
    pub relocated: usize,
    pub cleared: usize,
    pub healed: usize,
    pub elapsed_ms: u128,
}

fn summarize(counts: item_service::ApplyReconcileCounts, elapsed: Duration) -> ReconcileSummary {
    ReconcileSummary {
        changed: counts.applied > 0,
        marked_missing: counts.marked_missing,
        relocated: counts.relocated,
        cleared: counts.cleared,
        healed: counts.healed,
        elapsed_ms: elapsed.as_millis(),
    }
}

/// 每块回写行数：整块提交会让 50k 级失效清扫长时间独占全局 DB 锁，
/// 读取（get_items）被挤到秒级；分块提交、块间释放锁让读取插队。
const APPLY_CHUNK_SIZE: usize = 500;

/// 同步跑一遍对账（调用方须在工作线程；慢盘/网络盘可能耗时秒级以上）。
/// 服务层行为沿用三段式（锁内快照 → 锁外 IO 计划 → 锁内分块回写）与过期守卫。
pub fn run_sweep(app: &AppHandle) -> Result<ReconcileSummary, String> {
    if crate::lifecycle::is_shutting_down() || crate::db::writes_frozen() {
        return Ok(ReconcileSummary {
            changed: false,
            marked_missing: 0,
            relocated: 0,
            cleared: 0,
            healed: 0,
            elapsed_ms: 0,
        });
    }
    let started = Instant::now();
    let Some(scheduler) = app.try_state::<ReconcileScheduler>() else {
        return Err("对账调度器尚未初始化".to_string());
    };
    let _sweep = scheduler
        .sweep_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let db = app.state::<crate::db::Database>();
    let (mut snapshot, bound, watched_paths) = {
        let conn = db.get_conn();
        let watched: Vec<String> = conn
            .prepare(
                "SELECT i.path FROM watch_roots w JOIN items i ON i.id = w.item_id \
                 WHERE w.enabled = 1 AND i.type = 'folder'",
            )
            .ok()
            .and_then(|mut s| {
                s.query_map([], |r| r.get::<_, String>(0))
                    .ok()
                    .map(|rows| rows.flatten().collect())
            })
            .unwrap_or_default();
        (
            item_service::read_reconcile_snapshot(&conn)?,
            cabinet_service::bound_folders(&conn)?,
            watched,
        )
    };
    // 关联柜或监视根所在盘离线：暂停核对根自身及其下对象，避免移动盘拔出时整柜/监视目录被标失效；盘恢复后自动核对。
    let mut offline = cabinet_service::offline_folder_prefixes(&bound);
    for folder in &watched_paths {
        if cabinet_service::folder_state(folder) == "offline" {
            offline.push(cabinet_service::folder_prefix(folder));
        }
    }
    if !offline.is_empty() {
        snapshot.retain(|row| {
            let row_prefix = cabinet_service::folder_prefix(row.path());
            !offline.iter().any(|prefix| {
                row_prefix.eq_ignore_ascii_case(prefix)
                    || row_prefix.to_lowercase() == prefix.to_lowercase()
                    || cabinet_service::path_under(row.path(), prefix)
            })
        });
    }
    let writes = item_service::plan_reconcile(snapshot);
    let mut total_counts = item_service::ApplyReconcileCounts::default();
    let mut processed = 0usize;
    for chunk in writes.chunks(APPLY_CHUNK_SIZE) {
        if crate::lifecycle::is_shutting_down() || crate::db::writes_frozen() {
            if total_counts.watch_affected {
                if let Some(hub) = app.try_state::<crate::services::watch_runtime::FolderWatchHub>() {
                    hub.reload(app);
                }
            }
            return Ok(summarize(total_counts, started.elapsed()));
        }
        let result = {
            let conn = db.get_conn();
            item_service::apply_reconcile(&conn, chunk)
        };
        match result {
            Ok(chunk_counts) => {
                total_counts.merge(chunk_counts);
            }
            Err(error) => {
                // 分块提交是为读取让锁，代价是中途失败不再全有或全无：
                // 已落库的部分先 emit 让前端如实反映，剩余写入由下一遍对账
                // （对账幂等：按最新快照重新计划）补齐，不留下无声的半成状态。
                let partial = summarize(total_counts, started.elapsed());
                if partial.changed {
                    let _ = app.emit("items-reconciled", partial);
                }
                if total_counts.watch_affected {
                    if let Some(hub) = app.try_state::<crate::services::watch_runtime::FolderWatchHub>() {
                        hub.reload(app);
                    }
                }
                return Err(format!(
                    "对账回写中断（已处理 {processed}/{} 项，下一遍对账补齐）: {error}",
                    writes.len()
                ));
            }
        }
        processed += chunk.len();
        // 块间真实让出全局写锁 2ms（Windows 下 yield_now 在无同核就绪线程时立即返回会饿死并发请求）
        if processed < writes.len() {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    if total_counts.watch_affected {
        if let Some(hub) = app.try_state::<crate::services::watch_runtime::FolderWatchHub>() {
            hub.reload(app);
        }
    }
    Ok(summarize(total_counts, started.elapsed()))
}

/// 调度一次后台对账。force 绕过 60s 节流；节流窗口内返回 false。
/// 对账在跑时：普通请求丢弃，强制请求登记 pending_force、在跑完立即补一轮。
pub fn request_reconcile(app: &AppHandle, force: bool) -> bool {
    if crate::lifecycle::is_shutting_down() || crate::db::writes_frozen() {
        return false;
    }
    let Some(scheduler) = app.try_state::<ReconcileScheduler>() else {
        return false;
    };
    {
        let _gate = scheduler
            .gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if scheduler.in_flight.load(Ordering::SeqCst) {
            if force {
                scheduler.pending_force.store(true, Ordering::SeqCst);
            }
            return false;
        }
        let mut last = scheduler
            .last_run
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !force {
            if let Some(prev) = *last {
                if prev.elapsed() < THROTTLE {
                    return false;
                }
            }
        }
        *last = Some(Instant::now());
        scheduler.in_flight.store(true, Ordering::SeqCst);
    }
    let handle = app.clone();
    std::thread::spawn(move || {
        let scheduler = handle.state::<ReconcileScheduler>();
        let _reset = ResetOnPanic(&scheduler.in_flight);
        loop {
            match run_sweep(&handle) {
                Ok(summary) => {
                    if summary.changed {
                        let _ = handle.emit("items-reconciled", summary);
                    }
                }
                Err(error) => log::error!("[reconcile] 后台对账失败: {error}"),
            }
            let _gate = scheduler
                .gate
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // 在跑期间登记的强制请求：未进入退出/冻结时立即补一轮
            if scheduler.pending_force.swap(false, Ordering::SeqCst)
                && !crate::lifecycle::is_shutting_down()
                && !crate::db::writes_frozen()
            {
                continue;
            }
            scheduler.in_flight.store(false, Ordering::SeqCst);
            break;
        }
    });
    true
}

/// 对账线程 panic 时释放 in_flight，避免后续对账请求被永久拒绝。
/// 正常退出由循环在 gate 内释放，这里不重复写入。
struct ResetOnPanic<'a>(&'a AtomicBool);

impl Drop for ResetOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.store(false, Ordering::SeqCst);
        }
    }
}

/// 主窗当前是否可见且未最小化：全隐藏驻留托盘时跳过周期全库磁盘对账，避免空转耗电与唤醒磁盘。
fn main_window_visible(app: &AppHandle) -> bool {
    app.get_webview_window("main")
        .is_some_and(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false))
}

/// 主窗从隐藏/最小化恢复时调用：仅当之前至少完成过一次对账且距离上次已满节流窗口（60s）才补跑，
/// 不抢在冷启动 2s 延迟对账之前触发。
pub fn catch_up_if_due(app: &AppHandle) -> bool {
    let Some(scheduler) = app.try_state::<ReconcileScheduler>() else {
        return false;
    };
    let due = scheduler
        .last_run
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_some_and(|prev| prev.elapsed() >= THROTTLE);
    if due {
        request_reconcile(app, false)
    } else {
        false
    }
}

/// 60s 周期源：应用生命周期内常驻，节流窗口内或主窗隐藏驻留时自动跳过；收到退出信号立即唤醒结束。
pub fn spawn_periodic(app: &AppHandle) {
    let handle = app.clone();
    std::thread::spawn(move || {
        while crate::lifecycle::sleep_or_shutdown(THROTTLE) {
            if !crate::db::writes_frozen() && main_window_visible(&handle) {
                request_reconcile(&handle, false);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_on_panic_releases_flag_only_when_panicking() {
        let flag = AtomicBool::new(true);
        {
            let _reset = ResetOnPanic(&flag);
        }
        assert!(flag.load(Ordering::SeqCst));

        let result = std::panic::catch_unwind(|| {
            let _reset = ResetOnPanic(&flag);
            panic!("sweep failed");
        });
        assert!(result.is_err());
        assert!(!flag.load(Ordering::SeqCst));
    }
}
