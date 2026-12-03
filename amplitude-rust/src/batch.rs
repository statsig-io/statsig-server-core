use crate::{AmplitudeError, DeliveryResult, Event, FlushResults, JsonValue};
use std::{
    future::Future,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    runtime::Handle,
    sync::{oneshot, watch, Notify},
    time::{sleep_until, Instant},
};

pub(crate) struct Context {
    pub(crate) event: Event,
    pub(crate) payload: JsonValue,
    pub(crate) attempts: u32,
    pub(crate) completion: oneshot::Sender<DeliveryResult>,
}

pub(crate) struct Queue {
    interval: Duration,
    capacity: AtomicUsize,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    pending: Option<Arc<Batch>>,
    active: Vec<Arc<Batch>>,
    closed: bool,
}

impl Queue {
    pub(crate) fn new(interval: Duration, capacity: usize) -> Self {
        Self {
            interval,
            capacity: AtomicUsize::new(capacity),
            state: Mutex::default(),
        }
    }

    pub(crate) fn enqueue<F>(
        self: &Arc<Self>,
        event: Event,
        payload: JsonValue,
        send: impl FnOnce(Vec<Context>) -> F + Send + 'static,
    ) -> Result<oneshot::Receiver<DeliveryResult>, AmplitudeError>
    where
        F: Future<Output = FlushResults> + Send + 'static,
    {
        let runtime = Handle::try_current()
            .map_err(|_| AmplitudeError::InvalidInput("Event delivery requires a Tokio runtime"))?;
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return Err(AmplitudeError::Closed);
        }
        let (completion, result) = oneshot::channel();
        let context = Context {
            event,
            payload,
            attempts: 0,
            completion,
        };
        let now = Instant::now();
        let capacity = self.capacity();
        if let Some(batch) = state.pending.take() {
            if now < batch.deadline {
                let mut events = batch.events.lock().unwrap();
                events.push(context);
                if events.len() >= capacity {
                    batch.sealed.notify_one();
                } else {
                    state.pending = Some(Arc::clone(&batch));
                }
                drop(events);
                return Ok(result);
            }
            batch.sealed.notify_one();
        }

        let (outcome, receiver) = watch::channel(None);
        let batch = Arc::new(Batch {
            deadline: now + self.interval,
            events: Mutex::new(vec![context]),
            sealed: Notify::new(),
            outcome: receiver,
        });
        if capacity > 1 {
            state.pending = Some(Arc::clone(&batch));
        } else {
            batch.sealed.notify_one();
        }
        state.active.push(Arc::clone(&batch));
        let upload = ActiveBatch {
            queue: Arc::clone(self),
            batch: Arc::clone(&batch),
        };
        drop(state);
        runtime.spawn(async move {
            let events = upload.take_events().await;
            outcome.send_replace(Some(send(events).await));
        });
        Ok(result)
    }

    pub(crate) fn capacity(&self) -> usize {
        self.capacity.load(Ordering::Relaxed)
    }

    pub(crate) fn halve_capacity(&self) {
        let _ = self
            .capacity
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |size| {
                Some((size / 2).max(1))
            });
    }

    pub(crate) async fn drain(&self, close: bool) -> FlushResults {
        let active = {
            let mut state = self.state.lock().unwrap();
            state.closed |= close;
            if let Some(batch) = state.pending.take() {
                batch.sealed.notify_one();
            }
            state.active.clone()
        };
        let mut results = Vec::with_capacity(active.len());
        for batch in active {
            results.extend(batch.results().await);
        }
        results
    }
}

pub(crate) struct Batch {
    deadline: Instant,
    events: Mutex<Vec<Context>>,
    sealed: Notify,
    outcome: watch::Receiver<Option<FlushResults>>,
}

impl Batch {
    async fn results(&self) -> FlushResults {
        let mut receiver = self.outcome.clone();
        let outcome = match receiver.wait_for(Option::is_some).await {
            Ok(outcome) => outcome.as_ref().unwrap().clone(),
            Err(_) => vec![Err(AmplitudeError::WorkerStopped)],
        };
        outcome
    }
}

struct ActiveBatch {
    queue: Arc<Queue>,
    batch: Arc<Batch>,
}

impl ActiveBatch {
    async fn take_events(&self) -> Vec<Context> {
        tokio::select! {
            _ = self.batch.sealed.notified() => {}
            _ = sleep_until(self.batch.deadline) => {}
        }
        let mut state = self.queue.state.lock().unwrap();
        self.clear_pending(&mut state);
        std::mem::take(&mut *self.batch.events.lock().unwrap())
    }

    fn clear_pending(&self, state: &mut State) {
        if state
            .pending
            .as_ref()
            .is_some_and(|pending| Arc::ptr_eq(pending, &self.batch))
        {
            state.pending = None;
        }
    }
}

impl Drop for ActiveBatch {
    fn drop(&mut self) {
        let mut state = self.queue.state.lock().unwrap();
        self.clear_pending(&mut state);
        state
            .active
            .retain(|batch| !Arc::ptr_eq(batch, &self.batch));
    }
}
