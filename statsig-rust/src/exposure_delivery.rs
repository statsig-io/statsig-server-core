//! Experimental, memory-only standard-event handoff. No transport fallback.
use crate::{
    event_logging::event_queue::queued_event::{AdapterMetadata, QueuedEvent},
    StatsigRuntime,
};
use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::{
    collections::{HashSet, VecDeque},
    sync::{Arc, Weak},
    time::{Duration, Instant},
};
use tokio::sync::{watch, Notify};

/// Each SDK retries a rejected batch up to three total attempts, with 100 ms
/// and 200 ms delays. The batch limit is 100 records. These limits are fixed.
/// After every record in a stalled callback reaches the 60-second retention
/// limit, one replacement callback may run while the SDK observes the late result.
/// Every call must settle. Set a timeout on destination I/O. If both callbacks
/// hang, further delivery waits until one of them returns.
#[async_trait]
pub trait ExposureAdapter: Send + Sync {
    async fn send(&self, records: Vec<Value>) -> bool;
}

struct Retained {
    sequence: u64,
    record: Value,
    bytes: usize,
    admitted: Instant,
    attempts: u32,
    terminalized: bool,
}
struct FlushProgress {
    target: HashSet<u64>,
    accepted: u64,
    terminal: u64,
}
#[derive(Default)]
struct State {
    queue: VecDeque<Retained>,
    in_flight: Vec<Retained>,
    expired_call: Option<Arc<ExpiredBatch>>,
    retained_bytes: usize,
    sealed_drops: u64,
    reported_losses: u64,
    last_loss_warning: Option<Instant>,
    last_timeout_warning: Option<Instant>,
    running: bool,
    closed: bool,
    sealed: bool,
    admitted: u64,
    accepted: u64,
    attempts: u64,
    retry_attempts: u64,
    overflow_drops: u64,
    terminal: u64,
    timeouts: u64,
    late_completions: u64,
    late_accepted: u64,
    waiters: Vec<Weak<Mutex<FlushProgress>>>,
}

const MAX_RECORDS: usize = 1000;
const MAX_BYTES: usize = 1_048_576;
const RETENTION: Duration = Duration::from_secs(60);

fn warning_due(last: &mut Option<Instant>) -> bool {
    if last.is_some_and(|time| time.elapsed() < Duration::from_secs(60)) {
        return false;
    }
    *last = Some(Instant::now());
    true
}

impl State {
    fn reject(&mut self, bytes: usize) -> bool {
        if self.sealed || self.closed {
            self.sealed_drops += 1;
            return true;
        }
        let observing = self.expired_call.as_ref().map_or(0, |batch| batch.count);
        if self.queue.len() + self.in_flight.len() + observing >= MAX_RECORDS
            || self.retained_bytes.saturating_add(bytes) > MAX_BYTES
        {
            self.overflow_drops += 1;
            return true;
        }
        false
    }
}

struct ExpiredBatch {
    count: usize,
    bytes: usize,
}

// The observer owns no route or queued records. Its reservation also bounds
// the payload held by the foreign callback until it settles or is cancelled.
struct ExpiredCall {
    route: Weak<ExposureDelivery>,
    batch: Arc<ExpiredBatch>,
}

impl Drop for ExpiredCall {
    fn drop(&mut self) {
        if let Some(route) = self.route.upgrade() {
            let mut state = route.state.lock();
            if state
                .expired_call
                .as_ref()
                .is_some_and(|batch| Arc::ptr_eq(batch, &self.batch))
            {
                state.expired_call = None;
                state.retained_bytes -= self.batch.bytes;
            }
        }
    }
}

enum CallbackOutcome {
    Completed { accepted: bool, late: bool },
    Observe(ExpiredCall),
    Closed,
}

pub struct ExposureDelivery {
    adapter: Arc<dyn ExposureAdapter>,
    state: Mutex<State>,
    changed: Notify,
    closed: watch::Sender<bool>,
    handle: parking_lot::RwLock<tokio::runtime::Handle>,
}

// A pre-fork runtime reset can cancel a worker before its first poll or while
// awaiting acceptance. Retain ambiguous records in the parent with the same IDs.
struct WorkerCancellation(Option<Weak<ExposureDelivery>>);

impl Drop for WorkerCancellation {
    fn drop(&mut self) {
        let Some(route) = self.0.take().and_then(|route| route.upgrade()) else {
            return;
        };
        let mut state = route.state.lock();
        state.running = false;
        for record in std::mem::take(&mut state.in_flight).into_iter().rev() {
            if record.terminalized {
                state.retained_bytes -= record.bytes;
                continue;
            }
            if state.closed || record.attempts >= 3 {
                state.retained_bytes -= record.bytes;
                ExposureDelivery::complete(&mut state, record.sequence, false);
            } else {
                state.queue.push_front(record);
            }
        }
        route.changed.notify_waiters();
        route.warn_loss(state);
    }
}

impl ExposureDelivery {
    pub fn new(adapter: Arc<dyn ExposureAdapter>, runtime: &StatsigRuntime) -> Arc<Self> {
        Arc::new(Self {
            adapter,
            state: Mutex::new(State::default()),
            changed: Notify::new(),
            closed: watch::channel(false).0,
            handle: parking_lot::RwLock::new(runtime.get_handle().expect("Statsig runtime")),
        })
    }

    pub fn enqueue(self: &Arc<Self>, event: QueuedEvent) {
        self.enqueue_with_metadata(event, AdapterMetadata::default());
    }

    pub(crate) fn enqueue_with_metadata(
        self: &Arc<Self>,
        event: QueuedEvent,
        metadata: AdapterMetadata,
    ) {
        // A full route rejects without projecting the event or allocating its JSON.
        // Recheck the exact budget after sizing because other producers may win a slot.
        {
            let mut s = self.state.lock();
            Self::expire_queued(&mut s);
            if s.reject(1) {
                self.warn_loss(s);
                return;
            }
        }
        let mut record = project(event, metadata);
        let bytes = crate::event_logging::event_queue::queued_event::serialized_byte_count(&record)
            .saturating_add(64);
        let start = {
            let mut s = self.state.lock();
            Self::expire_queued(&mut s);
            if s.reject(bytes) {
                self.warn_loss(s);
                return;
            }
            s.retained_bytes += bytes;
            // Assign identity only after admission; retry snapshots retain this exact value.
            record["deliveryId"] = json!(uuid::Uuid::new_v4().to_string());
            s.admitted += 1;
            let sequence = s.admitted;
            s.queue.push_back(Retained {
                sequence,
                record,
                bytes,
                admitted: Instant::now(),
                attempts: 0,
                terminalized: false,
            });
            Self::claim_worker(&mut s)
        };
        if start {
            self.spawn_worker();
        }
    }

    fn claim_worker(state: &mut State) -> bool {
        if state.running || state.closed || state.queue.is_empty() {
            return false;
        }
        state.running = true;
        true
    }

    fn spawn_worker(self: &Arc<Self>) {
        let me = self.clone();
        let mut cancellation = WorkerCancellation(Some(Arc::downgrade(self)));
        self.handle.read().spawn(async move {
            me.run().await;
            cancellation.0.take();
        });
    }

    pub(crate) fn resume_on_runtime(self: &Arc<Self>, handle: tokio::runtime::Handle) {
        *self.handle.write() = handle;
        let start = Self::claim_worker(&mut self.state.lock());
        if start {
            self.spawn_worker();
        }
    }

    pub(crate) fn discard_inherited_records(&self) {
        *self.state.lock() = State::default();
        self.closed.send_replace(false);
    }

    fn expire_queued(s: &mut State) {
        // Admissions append in timestamp order; cancelled and retried batches
        // return to the front in their original order.
        while s
            .queue
            .front()
            .is_some_and(|r| r.admitted.elapsed() >= RETENTION)
        {
            let record = s.queue.pop_front().unwrap();
            s.retained_bytes -= record.bytes;
            Self::complete(s, record.sequence, false);
        }
    }

    fn warn_loss(&self, mut s: parking_lot::MutexGuard<'_, State>) {
        let losses = s.terminal + s.overflow_drops;
        if losses == s.reported_losses || !warning_due(&mut s.last_loss_warning) {
            return;
        }
        s.reported_losses = losses;
        let (terminal, overflow) = (s.terminal, s.overflow_drops);
        drop(s);
        crate::log_w!("ExposureDelivery", "Exposure adapter delivery lost records ({} terminal without acceptance, {} rejected at capacity). Check adapter acknowledgements and destination availability.", terminal, overflow);
    }

    fn expire_active_batch(self: &Arc<Self>) -> Option<ExpiredCall> {
        let mut s = self.state.lock();
        Self::expire_queued(&mut s);
        let expired: Vec<u64> = s
            .in_flight
            .iter_mut()
            .filter_map(|r| {
                if !r.terminalized && r.admitted.elapsed() >= RETENTION {
                    r.terminalized = true;
                    Some(r.sequence)
                } else {
                    None
                }
            })
            .collect();
        for sequence in expired {
            Self::complete(&mut s, sequence, false);
        }
        let observer = if !s.closed
            && s.expired_call.is_none()
            && s.in_flight.iter().all(|r| r.terminalized)
        {
            let batch = Arc::new(ExpiredBatch {
                count: s.in_flight.len(),
                bytes: s.in_flight.iter().map(|r| r.bytes).sum(),
            });
            s.in_flight.clear();
            s.expired_call = Some(batch.clone());
            Some(ExpiredCall {
                route: Arc::downgrade(self),
                batch,
            })
        } else {
            None
        };
        self.warn_loss(s);
        self.changed.notify_waiters();
        observer
    }

    async fn run(self: Arc<Self>) {
        let mut closed = self.closed.subscribe();
        loop {
            let records: Vec<_> = {
                let mut s = self.state.lock();
                Self::expire_queued(&mut s);
                if s.closed || s.queue.is_empty() {
                    s.running = false;
                    self.changed.notify_waiters();
                    self.warn_loss(s);
                    return;
                }
                let mut bytes = 0;
                while s.in_flight.len() < 100 {
                    let Some(next) = s.queue.front() else {
                        break;
                    };
                    if !s.in_flight.is_empty() && bytes + next.bytes > 65_536 {
                        break;
                    }
                    let mut next = s.queue.pop_front().unwrap();
                    bytes += next.bytes;
                    next.attempts += 1;
                    if next.attempts > 1 {
                        s.retry_attempts += 1;
                    }
                    s.in_flight.push(next);
                }
                s.attempts += 1;
                s.in_flight.iter().map(|r| r.record.clone()).collect()
            };
            // No lock held while scheduling/invoking customer JS or awaiting its promise.
            let count = records.len() as u64;
            let adapter = self.adapter.clone();
            let mut completion = Box::pin(async move { adapter.send(records).await });
            let outcome = tokio::select! {
                biased;
                _ = closed.wait_for(|closed| *closed) => CallbackOutcome::Closed,
                outcome = async {
                    if let Ok(accepted) = tokio::time::timeout(Duration::from_secs(1), &mut completion).await {
                        return CallbackOutcome::Completed { accepted, late: false };
                    }
                    let warn = {
                        let mut s = self.state.lock();
                        s.timeouts += 1;
                        warning_due(&mut s.last_timeout_warning)
                    };
                    if warn {
                        crate::log_w!("ExposureDelivery", "Exposure adapter callback exceeded one second. The batch is still awaiting acknowledgement.");
                    }
                    self.changed.notify_waiters();
                    loop {
                        tokio::select! {
                            accepted = &mut completion => return CallbackOutcome::Completed { accepted, late: true },
                            _ = tokio::time::sleep(Duration::from_millis(100)) => {
                                let observer = self.expire_active_batch();
                                if let Some(observer) = observer { return CallbackOutcome::Observe(observer); }
                            }
                        }
                    }
                } => outcome,
            };
            let (accepted, late) = match outcome {
                CallbackOutcome::Completed { accepted, late } => (accepted, late),
                CallbackOutcome::Observe(observer) => {
                    let mut lifetime = closed.clone();
                    self.handle.read().spawn(async move {
                        tokio::select! {
                            accepted = completion => {
                                if let Some(route) = observer.route.upgrade() {
                                    let mut s = route.state.lock();
                                    s.late_completions += 1;
                                    if accepted { s.late_accepted += count; }
                                }
                            }
                            // Wait for route destruction, even if shutdown has sealed it.
                            _ = lifetime.wait_for(|_| false) => {}
                        }
                        drop(observer);
                    });
                    continue;
                }
                CallbackOutcome::Closed => {
                    // Close already settled the records. Observe a late acknowledgement only
                    // while the SDK is alive, without holding its route or queue open.
                    let observer = Arc::downgrade(&self);
                    drop(self);
                    tokio::select! {
                        accepted = &mut completion => {
                            if let Some(route) = observer.upgrade() {
                                let mut s = route.state.lock();
                                s.late_completions += 1;
                                if accepted { s.late_accepted += count; }
                            }
                        }
                        _ = closed.changed() => {}
                    }
                    return;
                }
            };
            let delay = {
                let mut s = self.state.lock();
                if s.closed {
                    // Close can settle this batch between the select and taking the lock.
                    s.late_completions += 1;
                    if accepted {
                        s.late_accepted += count;
                    }
                    return;
                }
                if late {
                    s.late_completions += 1;
                }
                let retained = std::mem::take(&mut s.in_flight);
                let mut retry_delay = 0;
                // Retried records go back on the front in their original order.
                for r in retained.into_iter().rev() {
                    if r.terminalized {
                        s.retained_bytes -= r.bytes;
                        if accepted {
                            s.late_accepted += 1;
                        }
                        continue;
                    }
                    if accepted {
                        s.retained_bytes -= r.bytes;
                        Self::complete(&mut s, r.sequence, true);
                    } else if r.attempts >= 3 || r.admitted.elapsed() >= RETENTION {
                        s.retained_bytes -= r.bytes;
                        Self::complete(&mut s, r.sequence, false);
                    } else {
                        retry_delay = retry_delay.max(100 * r.attempts);
                        s.queue.push_front(r);
                    }
                }
                self.warn_loss(s);
                retry_delay
            };
            self.changed.notify_waiters();
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay as u64)).await;
            }
        }
    }

    fn complete(s: &mut State, sequence: u64, accepted: bool) {
        if accepted {
            s.accepted += 1;
        } else {
            s.terminal += 1;
        }
        s.waiters.retain(|weak| {
            if let Some(waiter) = weak.upgrade() {
                let mut p = waiter.lock();
                if p.target.remove(&sequence) {
                    if accepted {
                        p.accepted += 1;
                    } else {
                        p.terminal += 1;
                    }
                }
                true
            } else {
                false
            }
        });
    }

    pub fn stats(&self) -> Value {
        let mut s = self.state.lock();
        Self::expire_queued(&mut s);
        json!({"admitted":s.admitted,"accepted":s.accepted,"attempts":s.attempts,
            "sealedDrops":s.sealed_drops,"retryAttempts":s.retry_attempts,"overflowDrops":s.overflow_drops,
            "terminalUnaccepted":s.terminal,"timeouts":s.timeouts,"lateCompletions":s.late_completions,"lateAccepted":s.late_accepted,
            "pendingCount":s.queue.len()+s.in_flight.iter().filter(|r|!r.terminalized).count(),"pendingBytes":s.queue.iter().chain(s.in_flight.iter().filter(|r|!r.terminalized)).map(|r|r.bytes).sum::<usize>(),
            "inFlightCount":s.in_flight.len() + s.expired_call.as_ref().map_or(0, |batch| batch.count),"inFlightBytes":s.in_flight.iter().map(|r|r.bytes).sum::<usize>() + s.expired_call.as_ref().map_or(0, |batch| batch.bytes)})
    }

    pub fn flush(
        self: &Arc<Self>,
        timeout: Duration,
    ) -> impl std::future::Future<Output = Value> + Send + 'static {
        let (watermark, progress) = {
            let mut s = self.state.lock();
            Self::expire_queued(&mut s);
            let progress = Arc::new(Mutex::new(FlushProgress {
                target: s
                    .queue
                    .iter()
                    .chain(s.in_flight.iter())
                    .filter(|r| !r.terminalized)
                    .map(|r| r.sequence)
                    .collect(),
                accepted: 0,
                terminal: 0,
            }));
            s.waiters.retain(|w| w.strong_count() > 0);
            s.waiters.push(Arc::downgrade(&progress));
            (s.admitted, progress)
        };
        let deadline = Instant::now() + timeout;
        let me = self.clone();
        async move {
            loop {
                // Register before inspecting so completions cannot race the waiter.
                let changed = me.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                let outcome = {
                    let mut s = me.state.lock();
                    Self::expire_queued(&mut s);
                    let p = progress.lock();
                    let pending = p.target.len();
                    if pending == 0 || Instant::now() >= deadline {
                        Some(
                            json!({"watermark":watermark,"accepted":p.accepted,"pending":pending,
                        "terminalUnaccepted":p.terminal,"deadlineExpired":pending > 0}),
                        )
                    } else {
                        None
                    }
                };
                if let Some(outcome) = outcome {
                    return outcome;
                }
                tokio::select! { _ = changed => {}, _ = tokio::time::sleep_until(deadline.into()) => {} }
            }
        }
    }

    pub async fn shutdown(self: &Arc<Self>, timeout: Duration) -> Value {
        self.seal();
        let outcome = self.flush(timeout).await;
        self.close();
        outcome
    }

    pub fn seal(&self) {
        self.state.lock().sealed = true;
    }
    pub fn close(&self) {
        let mut s = self.state.lock();
        if s.closed {
            return;
        }
        s.closed = true;
        while let Some(r) = s.queue.pop_front() {
            Self::complete(&mut s, r.sequence, false);
        }
        for record in std::mem::take(&mut s.in_flight) {
            if !record.terminalized {
                Self::complete(&mut s, record.sequence, false);
            }
        }
        s.expired_call = None;
        s.retained_bytes = 0;
        self.closed.send_replace(true);
        self.changed.notify_waiters();
        self.warn_loss(s);
    }
}

fn project(event: QueuedEvent, adapter_metadata: AdapterMetadata) -> Value {
    let kind = match &event {
        QueuedEvent::Exposure(e) if e.data.gate_value.is_some() => "gate",
        QueuedEvent::Exposure(e) if e.data.parameter_name.is_some() => "layer_parameter",
        QueuedEvent::Exposure(e) if e.data.is_user_in_experiment.is_some() => "experiment",
        QueuedEvent::GateExposure(_) => "gate",
        QueuedEvent::ExperimentExposure(_) => "experiment",
        QueuedEvent::LayerParamExposure(_) => "layer_parameter",
        QueuedEvent::SecondaryExposureAsPrimary(_) => "secondary",
        QueuedEvent::Passthrough(_) => "event",
        _ => "config",
    };
    let assigned = match &event {
        QueuedEvent::Exposure(e) => {
            kind == "experiment" && e.data.is_user_in_experiment == Some(true)
        }
        QueuedEvent::ExperimentExposure(_) => adapter_metadata.is_experiment_group,
        _ => false,
    };
    let AdapterMetadata {
        group_name,
        id_type,
        ..
    } = adapter_metadata;
    let event = event.into_statsig_event_internal();
    let event_name = event.event_data.event_name;
    let value = event.event_data.value;
    let metadata = event.event_data.metadata.unwrap_or_default();
    let mut identity = json!({});
    if let Some(id) = &event.user.data.user_id {
        identity["userID"] = serde_json::to_value(id).unwrap_or(Value::Null);
    }
    if let Some(ids) = &event.user.data.custom_ids {
        identity["customIDs"] = serde_json::to_value(ids).unwrap_or(Value::Null);
    }
    let mut record = json!({"version":1,"deliveryId":"","time":event.time,"kind":kind,
        "name":metadata.get("gate").or_else(||metadata.get("config")).cloned().unwrap_or(json!("")),
        "identity":identity,"secondaryExposures":event.secondary_exposures.unwrap_or_default()});
    if kind == "event" {
        record["name"] = json!(event_name);
        record["eventName"] = record["name"].clone();
        if let Some(value) = value {
            record["value"] = value;
        }
        if !metadata.is_empty() {
            record["metadata"] = json!(metadata);
        }
        return record;
    }
    for key in ["ruleID", "parameterName", "allocatedExperiment"] {
        if let Some(value) = metadata.get(key) {
            record[key] = value.clone();
        }
    }
    if let Some(value) = metadata.get("isExplicitParameter") {
        record["isExplicitParameter"] = json!(value.as_str() == Some("true"));
    }
    if let Some(value) = metadata.get("gateValue") {
        record["value"] = json!(value.as_str() == Some("true"));
    }
    if assigned {
        if let Some(id) = metadata.get("ruleID") {
            record["groupID"] = id.clone();
        }
    }
    if let Some(value) = group_name {
        record["groupName"] = json!(value);
    }
    if let Some(value) = id_type {
        record["idType"] = json!(value);
    }
    record
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Never;
    #[async_trait]
    impl ExposureAdapter for Never {
        async fn send(&self, _: Vec<Value>) -> bool {
            std::future::pending().await
        }
    }
    #[tokio::test]
    async fn expired_callback_allows_one_replacement_and_keeps_its_reservation() {
        use crate::event_logging::statsig_event_internal::StatsigEventInternal;
        use tokio::sync::{mpsc, oneshot};
        type Call = (String, oneshot::Sender<bool>);
        struct Controlled(mpsc::UnboundedSender<Call>);
        #[async_trait]
        impl ExposureAdapter for Controlled {
            async fn send(&self, records: Vec<Value>) -> bool {
                let (reply, result) = oneshot::channel();
                let name = records[0]["name"].as_str().unwrap().to_owned();
                self.0.send((name, reply)).unwrap();
                result.await.unwrap()
            }
        }
        let (send, mut calls) = mpsc::unbounded_channel();
        let route =
            ExposureDelivery::new(Arc::new(Controlled(send)), &StatsigRuntime::get_runtime());
        let enqueue = |name: &str| {
            route.enqueue(QueuedEvent::Passthrough(
                StatsigEventInternal::new_custom_event(
                    Default::default(),
                    name.to_owned(),
                    None,
                    None,
                ),
            ))
        };
        // Age only the active records; keep the production callback timeout and worker.
        let expire_active =
            || route.state.lock().in_flight[0].admitted = Instant::now() - RETENTION;
        enqueue("first");
        let (name, first) = tokio::time::timeout(Duration::from_secs(5), calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(name, "first");
        expire_active();
        enqueue("second");
        let (name, second) = tokio::time::timeout(Duration::from_secs(5), calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(name, "second");
        assert_eq!(route.stats()["inFlightCount"], 2);
        expire_active();
        enqueue("third");
        tokio::time::timeout(Duration::from_secs(5), async {
            while route.stats()["terminalUnaccepted"] != 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(250), calls.recv())
                .await
                .is_err()
        );
        assert_eq!(route.stats()["pendingCount"], 1);
        let flush = route.flush(Duration::from_secs(5));
        first.send(true).unwrap();
        let (name, third) = tokio::time::timeout(Duration::from_secs(5), calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(name, "third");
        third.send(true).unwrap();
        assert_eq!(flush.await["accepted"], 1);
        assert_eq!(route.stats()["lateAccepted"], 1);
        second.send(false).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while route.stats()["inFlightCount"] != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(route.state.lock().retained_bytes, 0);
        assert_eq!(route.stats()["terminalUnaccepted"], 2);
        assert_eq!(route.stats()["accepted"], 1);
        assert_eq!(route.stats()["lateCompletions"], 2);
    }

    #[tokio::test]
    async fn retry_preserves_the_original_batch_order() {
        #[derive(Default)]
        struct RejectFirst(Mutex<Vec<Vec<Value>>>);
        #[async_trait]
        impl ExposureAdapter for RejectFirst {
            async fn send(&self, records: Vec<Value>) -> bool {
                let mut batches = self.0.lock();
                batches.push(records);
                batches.len() > 1
            }
        }
        let adapter = Arc::new(RejectFirst::default());
        let route = ExposureDelivery::new(adapter.clone(), &StatsigRuntime::get_runtime());
        {
            let mut state = route.state.lock();
            for sequence in 1..=3 {
                state.queue.push_back(Retained {
                    sequence,
                    record: json!({"deliveryId": sequence}),
                    bytes: 32,
                    admitted: Instant::now(),
                    attempts: 0,
                    terminalized: false,
                });
            }
            state.retained_bytes = 3 * 32;
            state.admitted = 3;
        }
        route.clone().run().await;
        let batches = adapter.0.lock();
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0], batches[1]);
        assert_eq!(route.stats()["accepted"], 3);
    }

    #[tokio::test]
    async fn retention_terminalizes_aged_records_and_releases_snapshot_waiters() {
        let route = ExposureDelivery::new(Arc::new(Never), &StatsigRuntime::get_runtime());
        {
            let mut s = route.state.lock();
            s.retained_bytes = 2;
            s.admitted = 1;
            s.queue.push_back(Retained {
                sequence: 1,
                record: json!({}),
                bytes: 2,
                admitted: Instant::now() - Duration::from_secs(61),
                attempts: 0,
                terminalized: false,
            });
        }
        let outcome = route.flush(Duration::from_millis(10)).await;
        assert_eq!(outcome["pending"], 0);
        assert_eq!(route.stats()["terminalUnaccepted"], 1);
        for _ in 0..100 {
            route.flush(Duration::ZERO).await;
        }
        assert_eq!(route.state.lock().waiters.len(), 1);
    }
}
