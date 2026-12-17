//! Experimental Python callback for the shared standard-event delivery queue.
use crate::safe_gil::SafeGil;
use async_trait::async_trait;
use parking_lot::Mutex;
use pyo3::prelude::*;
use pyo3::types::PyBool;
use serde_json::Value;
use statsig_rust::exposure_delivery::ExposureAdapter;
#[cfg(unix)]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

struct Batch {
    records: Vec<Value>,
    reply: oneshot::Sender<bool>,
}

// A cancelled Rust future does not cancel the customer's Python function.
// Keep each slot busy until the callback itself returns.
struct Worker {
    sender: SyncSender<Batch>,
    busy: Arc<AtomicBool>,
}

impl Worker {
    fn start(
        callback: Arc<Py<PyAny>>,
        errors: Arc<Mutex<Option<Instant>>>,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = sync_channel::<Batch>(1);
        let busy = Arc::new(AtomicBool::new(false));
        let active = busy.clone();
        std::thread::Builder::new()
            .name("statsig-python-delivery".into())
            .spawn(move || {
                while let Ok(batch) = receiver.recv() {
                    let accepted = !batch.reply.is_closed() && SafeGil::is_running() && {
                        let json = Value::Array(batch.records).to_string();
                        Python::try_attach(|py| {
                            if !SafeGil::is_running() {
                                return false;
                            }
                            match callback.bind(py).call1((json,)) {
                                Ok(value) => value.is(PyBool::new(py, true)),
                                Err(error) => {
                                    let report =
                                        should_report_error(&mut errors.lock(), Instant::now());
                                    if report {
                                        error.write_unraisable(py, Some(callback.bind(py)));
                                    }
                                    false
                                }
                            }
                        })
                        .unwrap_or(false)
                    };
                    active.store(false, Ordering::Release);
                    let _ = batch.reply.send(accepted);
                }
            })?;
        Ok(Self { sender, busy })
    }
}

fn should_report_error(last: &mut Option<Instant>, now: Instant) -> bool {
    if last.is_some_and(|previous| now.duration_since(previous) < Duration::from_secs(60)) {
        return false;
    }
    *last = Some(now);
    true
}

pub(super) struct PythonExposureAdapter {
    callback: Arc<Py<PyAny>>,
    workers: Mutex<Vec<Worker>>,
    last_reported_error: Arc<Mutex<Option<Instant>>>,
    owner_pid: u32,
    #[cfg(unix)]
    warned_child: AtomicU32,
}

impl PythonExposureAdapter {
    pub(super) fn new(callback: Py<PyAny>) -> Self {
        Self {
            callback: Arc::new(callback),
            workers: Mutex::new(Vec::new()),
            last_reported_error: Arc::new(Mutex::new(None)),
            owner_pid: std::process::id(),
            #[cfg(unix)]
            warned_child: AtomicU32::new(0),
        }
    }

    fn submit(&self, batch: Batch) -> bool {
        const MAX_WORKERS: usize = 2;
        let mut workers = self.workers.lock();
        let index = match workers.iter().position(|w| !w.busy.load(Ordering::Acquire)) {
            Some(index) => index,
            None if workers.len() < MAX_WORKERS => {
                let Ok(worker) =
                    Worker::start(self.callback.clone(), self.last_reported_error.clone())
                else {
                    return false;
                };
                workers.push(worker);
                workers.len() - 1
            }
            None => return false,
        };
        let worker = &workers[index];
        worker.busy.store(true, Ordering::Release);
        if worker.sender.try_send(batch).is_err() {
            // An idle worker has an empty channel. Replace a disconnected one on the next attempt.
            workers.swap_remove(index);
            return false;
        }
        true
    }
}

#[async_trait]
impl ExposureAdapter for PythonExposureAdapter {
    async fn send(&self, records: Vec<Value>) -> bool {
        let pid = std::process::id();
        if self.owner_pid != pid {
            #[cfg(unix)]
            if self.warned_child.swap(pid, Ordering::Relaxed) != pid {
                // The inherited logger or Python worker can hold parent locks.
                // Write once to stderr without acquiring either in the child.
                let message = b"[Statsig] Exposure adapter inherited after fork. Create a new SDK in this worker to deliver events.\n";
                // SAFETY: the static byte slice is valid for the entire write.
                unsafe { libc::write(libc::STDERR_FILENO, message.as_ptr().cast(), message.len()) };
            }
            return false;
        }
        if !SafeGil::is_running() {
            return false;
        }
        let (reply, result) = oneshot::channel();
        self.submit(Batch { records, reply }) && result.await.unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_first_callback_error_in_each_minute() {
        let start = Instant::now();
        let mut last = None;
        assert!(should_report_error(&mut last, start));
        assert!(!should_report_error(
            &mut last,
            start + Duration::from_secs(59)
        ));
        assert!(should_report_error(
            &mut last,
            start + Duration::from_secs(60)
        ));
    }
}
