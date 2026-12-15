//! 工作线程共享一个 GDI+ 生命周期。队列事件和 Windows 消息一起等待，
//! 让空闲 STA 也能处理 Shell 的跨线程 COM 调用。

use super::{execute_sta_job, JobKind, STA_POOL_THREADS};
use std::collections::{HashMap, VecDeque};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use windows_sys::Win32::Foundation::WAIT_FAILED;
use windows_sys::Win32::Graphics::GdiPlus::{GdiplusShutdown, GdiplusStartup, GdiplusStartupInput};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent, INFINITE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage,
    MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, WM_QUIT,
};

pub(super) struct GdiPlus(usize);

impl GdiPlus {
    pub(super) fn start() -> Result<Self, String> {
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: 0,
            SuppressExternalCodecs: 0,
        };
        let mut token = 0;
        let status = unsafe { GdiplusStartup(&mut token, &input, std::ptr::null_mut()) };
        if status == 0 {
            Ok(Self(token))
        } else {
            Err(format!("GdiplusStartup 失败: {status}"))
        }
    }
}

impl Drop for GdiPlus {
    fn drop(&mut self) {
        // 最后一个工作线程结束后才释放，正在编码的图片始终持有有效环境。
        unsafe { GdiplusShutdown(self.0) };
    }
}

struct StaJob {
    input_path: String,
    output_path: PathBuf,
    kind: JobKind,
}

#[derive(Default)]
struct Slot {
    result: Mutex<Option<Result<(), String>>>,
    ready: Condvar,
}

impl Slot {
    fn finish(&self, result: Result<(), String>) {
        *self.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        self.ready.notify_all();
    }

    fn wait(&self) -> Result<(), String> {
        let guard = self.result.lock().unwrap_or_else(|e| e.into_inner());
        let result = self
            .ready
            .wait_while(guard, |r| r.is_none())
            .unwrap_or_else(|e| e.into_inner());
        result.as_ref().unwrap().clone()
    }
}

#[derive(Default)]
struct State {
    pending: VecDeque<StaJob>,
    in_flight: HashMap<PathBuf, Arc<Slot>>,
    stopped: bool,
}

struct Queue {
    state: Mutex<State>,
    wake: OwnedHandle,
}

impl Queue {
    fn new() -> Result<Self, String> {
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(format!(
                "创建缩略图队列事件失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self {
            state: Mutex::default(),
            // CreateEventW 返回的新句柄仅交给队列持有，所有等待线程都持有队列引用。
            wake: unsafe { OwnedHandle::from_raw_handle(event) },
        })
    }

    fn submit(&self, input: &str, output: &Path, kind: JobKind) -> Result<Arc<Slot>, String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.stopped || crate::lifecycle::is_shutting_down() {
            return Err("缩略图队列已关闭".into());
        }
        if let Some(slot) = state.in_flight.get(output) {
            return Ok(Arc::clone(slot));
        }
        let slot = Arc::new(Slot::default());
        state.in_flight.insert(output.to_owned(), Arc::clone(&slot));
        state.pending.push_back(StaJob {
            input_path: input.to_owned(),
            output_path: output.to_owned(),
            kind,
        });
        unsafe { SetEvent(self.wake.as_raw_handle()) };
        Ok(slot)
    }

    fn stop(&self) {
        let slots = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.stopped = true;
            state.pending.clear();
            unsafe { SetEvent(self.wake.as_raw_handle()) };
            std::mem::take(&mut state.in_flight)
        };
        for slot in slots.into_values() {
            slot.finish(Err("缩略图队列已关闭".into()));
        }
    }

    fn next(&self) -> Option<StaJob> {
        let event = self.wake.as_raw_handle();
        loop {
            if crate::lifecycle::is_shutting_down() {
                self.stop();
                return None;
            }
            // 派发消息可能重入 Shell，期间不持队列锁。
            unsafe {
                let mut msg = std::mem::zeroed();
                if PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if msg.message == WM_QUIT {
                        self.stop();
                        return None;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.stopped {
                    return None;
                }
                if let Some(job) = state.pending.pop_front() {
                    return Some(job);
                }
                // 入队、停机和复位使用同一把锁，避免丢失唤醒。
                unsafe { ResetEvent(event) };
            }
            if unsafe {
                MsgWaitForMultipleObjectsEx(1, &event, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
            } == WAIT_FAILED
            {
                self.stop();
                return None;
            }
        }
    }

    fn run(&self, _gdiplus: Arc<GdiPlus>) {
        let coinit = unsafe {
            CoInitializeEx(
                std::ptr::null_mut(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        };
        while let Some(job) = self.next() {
            let result = if coinit < 0 {
                Err(format!("CoInitializeEx 失败: 0x{coinit:08x}"))
            } else {
                std::panic::catch_unwind(|| unsafe {
                    execute_sta_job(&job.input_path, &job.output_path, job.kind)
                })
                .unwrap_or_else(|_| Err("系统缩略图提取内部异常".into()))
            };
            let slot = self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .in_flight
                .remove(&job.output_path);
            if let Some(slot) = slot {
                slot.finish(result);
            }
        }
        if coinit >= 0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct StaPool {
    queue: Arc<Queue>,
    workers: Vec<JoinHandle<()>>,
}

static POOL: Mutex<Option<StaPool>> = Mutex::new(None);

impl StaPool {
    fn start() -> Result<Self, String> {
        let queue = Arc::new(Queue::new()?);
        let gdiplus = Arc::new(GdiPlus::start()?);
        let mut workers = Vec::new();
        for idx in 0..STA_POOL_THREADS {
            let queue = Arc::clone(&queue);
            let gdiplus = Arc::clone(&gdiplus);
            let worker = std::thread::Builder::new()
                .name(format!("tl-shell-sta-{idx}"))
                .spawn(move || queue.run(gdiplus));
            if let Ok(handle) = worker {
                workers.push(handle);
            }
        }
        if workers.is_empty() {
            return Err("系统缩略图线程池不可用".into());
        }
        Ok(Self { queue, workers })
    }

    fn stop(self) -> Vec<JoinHandle<()>> {
        self.queue.stop();
        self.workers
    }
}

pub(super) fn run_deduped_job(input: &str, output: &Path, kind: JobKind) -> Result<(), String> {
    let slot = {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        if crate::lifecycle::is_shutting_down() {
            return Err("应用正在退出".into());
        }
        if pool.is_none() {
            *pool = Some(StaPool::start()?);
        }
        pool.as_ref().unwrap().queue.submit(input, output, kind)?
    };
    slot.wait()
}

/// 先通知空闲线程和合并等待者。若正初始化 GDI+，把等锁和回收线程都推迟到关库后。
pub(crate) fn stop_workers() -> impl FnOnce() {
    let workers = POOL
        .try_lock()
        .ok()
        .map(|mut slot| slot.take().map(StaPool::stop).unwrap_or_default());
    move || {
        let workers = workers.unwrap_or_else(|| {
            let pool = POOL.lock().unwrap_or_else(|e| e.into_inner()).take();
            pool.map(StaPool::stop).unwrap_or_default()
        });
        for worker in workers {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_cancels_shared_jobs_and_releases_idle_workers() {
        let _guard = crate::lifecycle::test_serial()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let queue = Queue::new().unwrap();
        let output = Path::new("icon.png");
        let a = queue.submit("a", output, JobKind::ShellIcon).unwrap();
        let b = queue.submit("a", output, JobKind::ShellIcon).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        queue.stop();
        assert!(a.wait().is_err());
        assert!(b.wait().is_err());
        assert!(queue.next().is_none());
        assert!(queue.submit("a", output, JobKind::ShellIcon).is_err());

        for worker in StaPool::start().unwrap().stop() {
            worker.join().unwrap();
        }
    }
}
