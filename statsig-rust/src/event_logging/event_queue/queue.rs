use super::{batch::EventBatch, queued_event::QueuedEvent};
use crate::{
    event_logging::statsig_event_internal::StatsigEventInternal, log_d, log_e,
    macros::LOCK_TIMEOUT, read_lock_or_return, write_lock_or_return,
};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

const TAG: &str = stringify!(EventQueue);

// S2SDK-16 fix (exposure-logging path): producers append to the queue on every
// logged exposure. A single global RwLock<VecDeque> made all of them serialize
// on one write lock at high QPS. We stripe the pending buffer across N
// independently locked shards so concurrent producers usually touch different
// shards. 16 shards comfortably exceeds typical server core counts, keeping
// lock collisions rare without wasting memory.
//
// The actual shard count is clamped to `max_pending_events` (see `new`) so we
// never have more shards than the configured capacity, which keeps the
// drop-oldest cap accurate for very small queues.
const PENDING_SHARD_COUNT: usize = 16;

// Each pending event carries a globally-monotonic sequence number assigned at
// enqueue time. Sharding distributes events across stripes for low lock
// contention, but downstream consumers (and our test suites) require events to
// be flushed in the exact order they were logged. We therefore sort the drained
// events by this sequence on the (infrequent, single-threaded) drain path to
// reconstruct global FIFO order without serializing the hot enqueue path.
type SequencedEvent = (u64, RetainedQueuedEvent);

#[derive(Default)]
struct PendingShard {
    epoch: u64,
    generation: Option<Arc<Mutex<BudgetState>>>,
    events: VecDeque<(u64, QueuedEvent, usize)>,
}

// Keep normalization on the background drain path: admission only counts borrowed
// wire data and holds a reservation through pending, retry and in-flight states.
struct RetainedQueuedEvent {
    event: QueuedEvent,
    reservation: QueueReservation,
}
impl RetainedQueuedEvent {
    fn normalize(self) -> (StatsigEventInternal, QueueReservation) {
        let exact_at_admission = matches!(self.event, QueuedEvent::Passthrough(_));
        let event = self.event.into_statsig_event_internal();
        let mut reservation = self.reservation;
        if !exact_at_admission {
            // Refund the excess before moving the ticket into a retryable batch.
            let actual = super::queued_event::serialized_byte_count(&event);
            #[cfg(any(debug_assertions, test, feature = "testing"))]
            assert!(
                actual <= reservation.bytes,
                "HTTP event exceeded its byte reservation"
            );
            let excess = reservation.bytes.saturating_sub(actual);
            if excess > 0
                && Arc::ptr_eq(
                    &reservation.budget.state.load_full(),
                    &reservation.generation,
                )
            {
                let mut s = reservation.generation.lock();
                s.bytes -= excess;
                if reservation.diagnostic {
                    s.diagnostics_bytes -= excess;
                } else {
                    s.standard_bytes -= excess;
                }
                reservation.bytes = actual;
            }
        }
        (event, reservation)
    }
}

// Reservations follow the batch through retries and HTTP requests. The public
// batch and event types contain only the data handed to callers.
pub(crate) struct RetainedBatch {
    pub(crate) batch: EventBatch,
    reservations: Vec<QueueReservation>,
}

impl RetainedBatch {
    pub(crate) fn diagnostic_count(&self) -> u64 {
        self.reservations.iter().filter(|r| r.diagnostic).count() as u64
    }
}

pub enum QueueAddResult {
    Noop,
    NeedsFlush,
    NeedsFlushAndDropped(u64),
}

pub enum QueueReconcileResult {
    Success,
    DroppedEvents(u64),
    LockFailure,
}

const MAX_RETAINED_BYTES: usize = 64 * 1024 * 1024;
#[derive(Default)]
struct BudgetState {
    count: usize,
    bytes: usize,
    standard_count: usize,
    standard_bytes: usize,
    diagnostics_count: usize,
    diagnostics_bytes: usize,
    standard_admitted: u64,
    diagnostics_admitted: u64,
    standard_overflow: u64,
    diagnostics_overflow: u64,
}
struct RetainedBudget {
    max_count: usize,
    // Includes records already transferred from pending shards to retry/in-flight batches.
    // Only the slow path locks to confirm saturation; reserve enforces the actual cap.
    count_limit_hint: AtomicBool,
    state: arc_swap::ArcSwap<Mutex<BudgetState>>,
}
struct QueueReservation {
    budget: Arc<RetainedBudget>,
    generation: Arc<Mutex<BudgetState>>,
    bytes: usize,
    diagnostic: bool,
}
impl Drop for QueueReservation {
    fn drop(&mut self) {
        // A child/reset must not lock an inherited generation or subtract from
        // newly admitted work when an old popped batch is eventually dropped.
        if !Arc::ptr_eq(&self.budget.state.load_full(), &self.generation) {
            return;
        }
        let mut s = self.generation.lock();
        s.count -= 1;
        s.bytes -= self.bytes;
        if self.diagnostic {
            s.diagnostics_count -= 1;
            s.diagnostics_bytes -= self.bytes;
        } else {
            s.standard_count -= 1;
            s.standard_bytes -= self.bytes;
        }
    }
}
impl RetainedBudget {
    fn reject_before_sizing(&self, diagnostic: bool, pending_full: bool) -> bool {
        if !pending_full && !self.count_limit_hint.load(Ordering::Relaxed) {
            return false;
        }
        let generation = self.state.load_full();
        let mut state = generation.lock();
        if !pending_full && state.count < self.max_count {
            // A batch completed (or the budget generation changed) since the last
            // reservation. Avoid touching the shared cache line on every release.
            self.count_limit_hint.store(false, Ordering::Relaxed);
            return false;
        }
        if diagnostic {
            state.diagnostics_overflow += 1;
        } else {
            state.standard_overflow += 1;
        }
        true
    }

    fn reserve(self: &Arc<Self>, bytes: usize, diagnostic: bool) -> Option<QueueReservation> {
        let generation = self.state.load_full();
        if !self.charge(&generation, bytes, diagnostic) {
            return None;
        }
        Some(QueueReservation {
            budget: self.clone(),
            generation,
            bytes,
            diagnostic,
        })
    }

    fn charge(&self, generation: &Mutex<BudgetState>, bytes: usize, diagnostic: bool) -> bool {
        let mut s = generation.lock();
        if s.count >= self.max_count
            || bytes > MAX_RETAINED_BYTES
            || s.bytes.saturating_add(bytes) > MAX_RETAINED_BYTES
        {
            if diagnostic {
                s.diagnostics_overflow += 1;
            } else {
                s.standard_overflow += 1;
            }
            return false;
        }
        s.count += 1;
        if s.count == self.max_count {
            self.count_limit_hint.store(true, Ordering::Relaxed);
        }
        s.bytes += bytes;
        if diagnostic {
            s.diagnostics_count += 1;
            s.diagnostics_bytes += bytes;
            s.diagnostics_admitted += 1;
        } else {
            s.standard_count += 1;
            s.standard_bytes += bytes;
            s.standard_admitted += 1;
        }
        true
    }
}

pub struct EventQueue {
    pub batch_size: usize,
    pub max_pending_batches: usize,

    // Sharded pending-event buffers (see PENDING_SHARD_COUNT). Each add only
    // briefly locks one stripe instead of contending on a single global lock.
    // Events are tagged with a sequence number so global insertion order can be
    // reconstructed on drain.
    pending_shards: Vec<Mutex<PendingShard>>,
    diagnostics_shards: Vec<Mutex<PendingShard>>,
    retained_budget: Arc<RetainedBudget>,
    budget_epoch: AtomicU64,
    // Approximate total events across all shards. Maintained with relaxed
    // atomics so we can compute capacity / flush signals without locking every
    // shard on the hot path.
    pending_count: AtomicUsize,
    // Round-robin selector spreading writes across shards.
    next_shard: AtomicUsize,
    // Monotonic sequence assigned to each enqueued event to preserve global
    // FIFO order across shards when draining.
    next_seq: AtomicU64,
    batches: RwLock<VecDeque<RetainedBatch>>,
    max_pending_events: usize,
}

impl EventQueue {
    pub fn new(batch_size: u32, max_queue_size: u32) -> Self {
        let batch_size = batch_size as usize;
        let max_queue_size = max_queue_size as usize;
        let max_pending_events = batch_size * max_queue_size;

        // Never allocate more shards than the capacity. If shards outnumbered
        // max_pending_events, round-robin would place one event per shard and
        // the "don't evict the just-added event" guard (shard.len() > 1) would
        // let pending_count overshoot the cap by up to (shards - cap) before
        // any eviction triggered. Clamping keeps the cap exact for tiny queues
        // (e.g. batch_size=10, max_queue_size=1 => cap 10 < 16 shards). At least
        // one shard so the round-robin modulo is always valid.
        let shard_count = PENDING_SHARD_COUNT.min(max_pending_events).max(1);
        let pending_shards = (0..shard_count)
            .map(|_| Mutex::new(PendingShard::default()))
            .collect();

        Self {
            diagnostics_shards: (0..shard_count)
                .map(|_| Mutex::new(PendingShard::default()))
                .collect(),
            budget_epoch: AtomicU64::new(0),
            retained_budget: Arc::new(RetainedBudget {
                // Keep the configured pending allowance when one HTTP batch
                // has already been popped. All ownership remains hard bounded.
                max_count: max_pending_events.saturating_add(batch_size),
                count_limit_hint: AtomicBool::new(false),
                state: arc_swap::ArcSwap::from_pointee(Mutex::new(BudgetState::default())),
            }),
            pending_shards,
            pending_count: AtomicUsize::new(0),
            next_shard: AtomicUsize::new(0),
            next_seq: AtomicU64::new(0),
            batches: RwLock::new(VecDeque::new()),
            batch_size,
            max_pending_batches: max_queue_size,
            max_pending_events,
        }
    }

    pub fn approximate_pending_events_count(&self) -> usize {
        // Lock-free read of the sharded pending total plus the batched events.
        let pending_len = self.pending_count.load(Ordering::Relaxed);
        let batches_len = read_lock_or_return!(TAG, self.batches, 0).len();
        pending_len + (batches_len * self.batch_size)
    }

    pub fn stats(&self) -> Value {
        let generation = self.retained_budget.state.load_full();
        let s = generation.lock();
        json!({"standard":{"admitted":s.standard_admitted,"overflowDrops":s.standard_overflow,"retainedCount":s.standard_count,"retainedBytes":s.standard_bytes},
            "diagnostics":{"admitted":s.diagnostics_admitted,"overflowDrops":s.diagnostics_overflow,"retainedCount":s.diagnostics_count,"retainedBytes":s.diagnostics_bytes},
            "shared":{"retainedCount":s.count,"retainedBytes":s.bytes,"maxCount":self.retained_budget.max_count,"maxBytes":MAX_RETAINED_BYTES}})
    }

    pub fn add(&self, pending_event: QueuedEvent) -> QueueAddResult {
        self.add_to_lane(pending_event, false)
    }
    pub fn add_diagnostic(&self, pending_event: QueuedEvent) -> QueueAddResult {
        self.add_to_lane(pending_event, true)
    }
    fn add_to_lane(&self, pending_event: QueuedEvent, diagnostic: bool) -> QueueAddResult {
        // Saturated producers must not normalize and serialize records that
        // cannot be admitted. reserve() rechecks under the lock after sizing.
        let pending_full = self.pending_count.load(Ordering::Relaxed) >= self.max_pending_events;
        if self
            .retained_budget
            .reject_before_sizing(diagnostic, pending_full)
        {
            return QueueAddResult::NeedsFlushAndDropped(1);
        }
        let bytes = pending_event.reserved_serialized_bytes();
        let shards = if diagnostic {
            &self.diagnostics_shards
        } else {
            &self.pending_shards
        };
        // Pick a shard round-robin so concurrent producers rarely hit the same
        // lock. Only this one stripe is locked, and only for a push_back.
        let shard_idx = self.next_shard.fetch_add(1, Ordering::Relaxed) % shards.len();
        let mut shard = match shards[shard_idx].try_lock_for(LOCK_TIMEOUT) {
            Some(guard) => guard,
            None => {
                // Mirror the crate lock macros' behavior: a lock timeout under
                // test almost certainly means a deadlock/contention regression
                // in the sharded queue, so fail loudly. In production, log and
                // no-op so we never block the caller.
                if cfg!(test) {
                    panic!("Failed to acquire pending shard lock");
                }
                log_e!(TAG, "Failed to acquire pending shard lock");
                return QueueAddResult::Noop;
            }
        };

        // Only the first entry in a stripe needs an owned generation reference.
        // If reset could not drain a stripe, discard its old entries without
        // touching their generation's potentially inherited budget mutex.
        let epoch = self.budget_epoch.load(Ordering::Acquire);
        if shard.epoch != epoch {
            let current = self.retained_budget.state.load_full();
            if shard
                .generation
                .as_ref()
                .is_some_and(|old| !Arc::ptr_eq(old, &current))
            {
                self.pending_count
                    .fetch_sub(shard.events.len(), Ordering::Relaxed);
                shard.events.clear();
            }
            shard.generation = Some(current);
            shard.epoch = epoch;
        }

        // A producer in another shard can fill the queue while this event is sized.
        // Claim a pending slot before publishing it. A drain holds every shard lock,
        // so it cannot observe or release this slot until insertion is complete.
        let mut previous = self.pending_count.load(Ordering::Relaxed);
        loop {
            if previous >= self.max_pending_events {
                self.retained_budget.reject_before_sizing(diagnostic, true);
                return QueueAddResult::NeedsFlushAndDropped(1);
            }
            match self.pending_count.compare_exchange_weak(
                previous,
                previous + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(current) => previous = current,
            }
        }
        // Pending entries in a stripe share one budget generation until drain.
        // Charge now, then materialize the individual retry tickets on the consumer.
        let generation = shard
            .generation
            .get_or_insert_with(|| self.retained_budget.state.load_full());
        if !self.retained_budget.charge(generation, bytes, diagnostic) {
            self.pending_count.fetch_sub(1, Ordering::Relaxed);
            return QueueAddResult::NeedsFlushAndDropped(1);
        }
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        shard.events.push_back((seq, pending_event, bytes));
        drop(shard);
        let total = previous + 1;

        if total.is_multiple_of(self.batch_size) {
            return QueueAddResult::NeedsFlush;
        }

        QueueAddResult::Noop
    }

    pub fn requeue_batch(&self, batch: EventBatch) -> QueueReconcileResult {
        let mut reservations = Vec::with_capacity(batch.events.len());
        for event in &batch.events {
            let bytes = super::queued_event::serialized_byte_count(event);
            let Some(reservation) = self.retained_budget.reserve(bytes, false) else {
                return QueueReconcileResult::DroppedEvents(batch.events.len() as u64);
            };
            reservations.push(reservation);
        }
        self.requeue_retained_batch(RetainedBatch {
            batch,
            reservations,
        })
    }

    pub(crate) fn requeue_retained_batch(&self, retained: RetainedBatch) -> QueueReconcileResult {
        let batch = &retained.batch;
        let len = batch.events.len() as u64;
        let mut batches =
            write_lock_or_return!(TAG, self.batches, QueueReconcileResult::DroppedEvents(len));

        if batches.len() > self.max_pending_batches {
            return QueueReconcileResult::DroppedEvents(len);
        }

        log_d!(
            TAG,
            "Requeueing batch with {} events and {} attempts to flush",
            batch.events.len(),
            batch.attempts
        );

        batches.push_back(retained);
        QueueReconcileResult::Success
    }

    pub fn contains_at_least_one_full_batch(&self) -> bool {
        if self.pending_count.load(Ordering::Relaxed) >= self.batch_size {
            return true;
        }

        let batches = read_lock_or_return!(TAG, self.batches, false);
        for batch in batches.iter() {
            if batch.batch.events.len() >= self.batch_size {
                return true;
            }
        }

        false
    }

    pub fn take_all_batches(&self) -> VecDeque<EventBatch> {
        self.take_all_retained_batches()
            .into_iter()
            .map(|r| r.batch)
            .collect()
    }

    pub(crate) fn take_all_retained_batches(&self) -> VecDeque<RetainedBatch> {
        let mut batches = write_lock_or_return!(TAG, self.batches, VecDeque::new());
        std::mem::take(&mut *batches)
    }

    pub fn take_next_batch(&self) -> Option<EventBatch> {
        self.take_next_retained_batch().map(|r| r.batch)
    }

    pub(crate) fn take_next_retained_batch(&self) -> Option<RetainedBatch> {
        let mut batches = write_lock_or_return!(TAG, self.batches, None);
        batches.pop_front()
    }

    pub(crate) fn clear(&self) {
        // Called when discarding the parent's copied queue after fork. Swap to
        // a fresh generation before dropping inherited tickets; their mutex may
        // have been held by a parent thread that does not exist in this child.
        self.reset_budget();
        let _ = self.take_all_pending_events();
        drop(self.take_all_retained_batches());
    }

    fn reset_budget(&self) {
        self.retained_budget.state.store(Arc::default());
        self.budget_epoch.fetch_add(1, Ordering::Release);
    }

    pub fn reconcile_batching(&self) -> QueueReconcileResult {
        let mut pending_events: VecDeque<_> = self
            .take_all_pending_events()
            .into_iter()
            .map(RetainedQueuedEvent::normalize)
            .collect();

        if pending_events.is_empty() {
            return QueueReconcileResult::Success;
        }

        let mut batches =
            write_lock_or_return!(TAG, self.batches, QueueReconcileResult::LockFailure);
        let old_batches = std::mem::take(&mut *batches);

        let (full_batches, partial_batches): (VecDeque<_>, VecDeque<_>) = old_batches
            .into_iter()
            .partition(|batch| batch.batch.events.len() >= self.batch_size);

        for batch in partial_batches {
            pending_events.extend(batch.batch.events.into_iter().zip(batch.reservations));
        }

        batches.extend(full_batches);
        while !pending_events.is_empty() {
            let count = self.batch_size.min(pending_events.len());
            let (events, reservations) = pending_events.drain(..count).unzip();
            batches.push_back(RetainedBatch {
                batch: EventBatch::new(events),
                reservations,
            });
        }

        let dropped_events_count = self.clamp_batches(&mut batches);
        if dropped_events_count > 0 {
            return QueueReconcileResult::DroppedEvents(dropped_events_count);
        }

        QueueReconcileResult::Success
    }

    fn take_all_pending_events(&self) -> VecDeque<RetainedQueuedEvent> {
        // Atomic all-or-nothing drain. We lock every shard up-front (in fixed
        // index order, so concurrent drains can never deadlock) and only then
        // swap their buffers out. Draining shards one-at-a-time instead would
        // break global FIFO if a later shard's lock timed out: its older events
        // would flush on a subsequent pass, *after* newer events from shards we
        // already drained. Locking all shards first guarantees we either take a
        // globally-consistent snapshot or take nothing and retry next pass.
        let mut guards =
            Vec::with_capacity(self.pending_shards.len() + self.diagnostics_shards.len());
        for shard in self
            .pending_shards
            .iter()
            .chain(self.diagnostics_shards.iter())
        {
            match shard.try_lock_for(LOCK_TIMEOUT) {
                Some(guard) => guards.push(guard),
                None => {
                    // Mirror the crate lock macros: panic under test so a
                    // deadlock surfaces loudly in the concurrency tests.
                    if cfg!(test) {
                        panic!("Failed to lock pending shard for drain");
                    }
                    // In production, drain nothing this pass (dropping the
                    // guards we hold releases them) so ordering is preserved;
                    // the next flush retries.
                    log_e!(
                        TAG,
                        "Failed to lock all pending shards for drain; skipping this pass"
                    );
                    return VecDeque::new();
                }
            }
        }

        // We now hold every shard. Swap each buffer out in O(1) so the locked
        // window stays tiny, then release before the larger merge/sort.
        let mut taken: Vec<PendingShard> = Vec::with_capacity(guards.len());
        let mut drained_count = 0usize;
        for guard in &mut guards {
            let buf = std::mem::take(&mut **guard);
            drained_count += buf.events.len();
            taken.push(buf);
        }

        // Decrement the counter while we still hold every shard lock so it stays
        // consistent with the (now empty) shard contents at the moment locks are
        // released. No producer can be mid-add here - add() increments
        // pending_count while holding its shard lock and we hold them all - so
        // releasing after this point never exposes an inflated count that could
        // trip spurious evictions / flush signals.
        self.pending_count
            .fetch_sub(drained_count, Ordering::Relaxed);
        drop(guards);

        let current_generation = self.retained_budget.state.load();
        let mut all: Vec<SequencedEvent> = Vec::with_capacity(drained_count);
        for (idx, shard) in taken.into_iter().enumerate() {
            let Some(generation) = shard.generation else {
                continue;
            };
            if !Arc::ptr_eq(&generation, &current_generation) {
                continue;
            }
            let diagnostic = idx >= self.pending_shards.len();
            all.extend(shard.events.into_iter().map(|(seq, event, bytes)| {
                let reservation = QueueReservation {
                    budget: self.retained_budget.clone(),
                    generation: generation.clone(),
                    bytes,
                    diagnostic,
                };
                (seq, RetainedQueuedEvent { event, reservation })
            }));
        }

        // Restore global FIFO order. Sharding lets events land out of order
        // across stripes; sorting by the enqueue sequence here recovers the
        // exact order they were logged in, which downstream batching and
        // consumers rely on. Sequence numbers are unique and monotonic, so this
        // is a total order. This sort only runs on the infrequent drain path,
        // not on the hot enqueue path.
        all.sort_unstable_by_key(|(seq, _)| *seq);
        all.into_iter().map(|(_, event)| event).collect()
    }

    fn clamp_batches(&self, batches: &mut VecDeque<RetainedBatch>) -> u64 {
        // A popped batch keeps its ownership ticket while pending work fills
        // the configured allowance. Preserve that headroom when it returns.
        let retained_batch_limit = self.max_pending_batches.saturating_add(1);
        if batches.len() <= retained_batch_limit {
            return 0;
        }

        let mut dropped_events_count = 0;
        while batches.len() > retained_batch_limit {
            if let Some(batch) = batches.pop_front() {
                dropped_events_count += batch.batch.events.len() as u64;
            }
        }

        dropped_events_count
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::*;
    use crate::event_logging::event_queue::queued_event::EnqueueOperation;
    use crate::event_logging::event_queue::queued_gate_expo::EnqueueGateExpoOp;
    use crate::event_logging::exposure_sampling::EvtSamplingDecision::ForceSampled;
    use crate::{
        event_logging::event_logger::ExposureTrigger, statsig_types::FeatureGate,
        user::StatsigUserInternal, EvaluationDetails, StatsigUser,
    };

    #[test]
    fn test_adding_single_to_queue() {
        let (queue, user, gate) = setup(10, 10);
        let user_internal = StatsigUserInternal::new(&user, None);

        let enqueue_op = EnqueueGateExpoOp {
            exposure_time: 1,
            user: &user_internal,
            queried_gate_name: &gate.name,
            evaluation: gate.__evaluation.as_ref().map(Cow::Borrowed),
            details: EvaluationDetails::unrecognized_no_data(),
            trigger: ExposureTrigger::Auto,
        };

        let queued_event = enqueue_op.into_queued_event(ForceSampled);

        let result = queue.add(queued_event);

        assert!(matches!(result, QueueAddResult::Noop));
        assert_eq!(queue.pending_count.load(Ordering::Relaxed), 1);
        let retained = queue.take_all_pending_events().pop_front().unwrap();
        assert!(
            matches!(retained.event, QueuedEvent::GateExposure(_)),
            "admission must preserve raw exposures for background normalization"
        );
    }

    #[test]
    fn test_adding_multiple_to_queue() {
        let (queue, user, gate) = setup(1000, 20);
        let user_internal = StatsigUserInternal::new(&user, None);

        let mut triggered_count = 0;
        for _ in 0..4567 {
            let enqueue_op = EnqueueGateExpoOp {
                exposure_time: 1,
                user: &user_internal,
                queried_gate_name: &gate.name,
                evaluation: gate.__evaluation.as_ref().map(Cow::Borrowed),
                details: EvaluationDetails::unrecognized_no_data(),
                trigger: ExposureTrigger::Auto,
            };

            let result = queue.add(enqueue_op.into_queued_event(ForceSampled));

            if let QueueAddResult::NeedsFlush = result {
                triggered_count += 1;
            }
        }

        assert_eq!(queue.pending_count.load(Ordering::Relaxed), 4567);
        assert_eq!(triggered_count, (4567 / 1000) as usize);
    }

    #[test]
    fn test_take_all_batches() {
        let batch_size = 200;
        let max_pending_batches = 40;

        let (queue, user, gate) = setup(batch_size, max_pending_batches);
        let user_internal = StatsigUserInternal::new(&user, None);

        for _ in 0..4567 {
            let enqueue_op = EnqueueGateExpoOp {
                exposure_time: 1,
                user: &user_internal,
                queried_gate_name: &gate.name,
                evaluation: gate.__evaluation.as_ref().map(Cow::Borrowed),
                details: EvaluationDetails::unrecognized_no_data(),
                trigger: ExposureTrigger::Auto,
            };
            queue.add(enqueue_op.into_queued_event(ForceSampled));
        }

        queue.reconcile_batching();
        let batches = queue.take_all_batches();
        assert_eq!(batches.len(), (4567.0 / batch_size as f64).ceil() as usize,);
    }

    #[test]
    fn test_take_next_batch() {
        let batch_size = 200;
        let max_pending_batches = 20;

        let (queue, user, gate) = setup(batch_size, max_pending_batches);
        let user_internal = StatsigUserInternal::new(&user, None);

        for _ in 0..4567 {
            let enqueue_op = EnqueueGateExpoOp {
                exposure_time: 1,
                user: &user_internal,
                queried_gate_name: &gate.name,
                evaluation: gate.__evaluation.as_ref().map(Cow::Borrowed),
                details: EvaluationDetails::unrecognized_no_data(),
                trigger: ExposureTrigger::Auto,
            };
            queue.add(enqueue_op.into_queued_event(ForceSampled));
        }

        queue.reconcile_batching();
        let batch = queue.take_next_batch();
        assert_eq!(batch.unwrap().events.len(), batch_size as usize);

        assert_eq!(
            queue
                .batches
                .try_read_for(std::time::Duration::from_secs(5))
                .unwrap()
                .len(),
            (max_pending_batches - 1) as usize
        ); // max minus the one we just took
    }

    // S2SDK-16 regression test: many producer threads hammer `add` at once
    // (simulating the high-QPS exposure-logging path). Asserts the sharded
    // queue neither loses nor duplicates events under contention.
    #[test]
    fn test_concurrent_add_preserves_all_events() {
        let batch_size = 1000;
        // Large capacity so the drop-oldest safety valve never triggers here.
        let max_pending_batches = 1000;
        let (queue, user, gate) = setup(batch_size, max_pending_batches);
        let queue = std::sync::Arc::new(queue);
        let user_internal = StatsigUserInternal::new(&user, None);

        let thread_count = 16;
        let per_thread = 5000;

        std::thread::scope(|s| {
            for _ in 0..thread_count {
                let queue = queue.clone();
                let user_internal = &user_internal;
                let gate = &gate;
                s.spawn(move || {
                    for _ in 0..per_thread {
                        let enqueue_op = EnqueueGateExpoOp {
                            exposure_time: 1,
                            user: user_internal,
                            queried_gate_name: &gate.name,
                            evaluation: gate.__evaluation.as_ref().map(Cow::Borrowed),
                            details: EvaluationDetails::unrecognized_no_data(),
                            trigger: ExposureTrigger::Auto,
                        };
                        queue.add(enqueue_op.into_queued_event(ForceSampled));
                    }
                });
            }
        });

        let total = thread_count * per_thread;
        assert_eq!(queue.pending_count.load(Ordering::Relaxed), total);

        // After reconcile + drain, every enqueued event is accounted for in a
        // batch and the pending counter is back to zero.
        queue.reconcile_batching();
        let batches = queue.take_all_batches();
        let event_total: usize = batches.iter().map(|b| b.events.len()).sum();
        assert_eq!(event_total, total);
        assert_eq!(queue.pending_count.load(Ordering::Relaxed), 0);
    }

    // Verifies the drop-oldest overflow guard still bounds the queue after the
    // sharding refactor: enqueue far past capacity, then confirm the retained
    // event count never exceeds max_pending_events and the counter stays
    // consistent with what is actually held.
    #[test]
    fn test_concurrent_add_respects_capacity() {
        let batch_size = 100;
        let max_pending_batches = 4; // max_pending_events = 400
        let (queue, user, gate) = setup(batch_size, max_pending_batches);
        let queue = std::sync::Arc::new(queue);
        let user_internal = StatsigUserInternal::new(&user, None);
        let max_pending_events = (batch_size * max_pending_batches) as usize;

        let thread_count = 8;
        let per_thread = 5000;

        std::thread::scope(|s| {
            for _ in 0..thread_count {
                let queue = queue.clone();
                let user_internal = &user_internal;
                let gate = &gate;
                s.spawn(move || {
                    for _ in 0..per_thread {
                        let enqueue_op = EnqueueGateExpoOp {
                            exposure_time: 1,
                            user: user_internal,
                            queried_gate_name: &gate.name,
                            evaluation: gate.__evaluation.as_ref().map(Cow::Borrowed),
                            details: EvaluationDetails::unrecognized_no_data(),
                            trigger: ExposureTrigger::Auto,
                        };
                        queue.add(enqueue_op.into_queued_event(ForceSampled));
                    }
                });
            }
        });

        // The reported pending count must never exceed capacity...
        let reported = queue.pending_count.load(Ordering::Relaxed);
        assert!(
            reported <= max_pending_events,
            "pending_count {reported} exceeded capacity {max_pending_events}"
        );

        // ...and must match the number of events actually retained in shards.
        let drained = queue.take_all_pending_events();
        assert_eq!(drained.len(), reported);
        assert!(drained.len() <= max_pending_events);
    }

    // S2SDK-16 regression test: sharding must not reorder events. The rulesets
    // suites assert the Nth logged exposure maps to the Nth evaluation, so the
    // queue must drain in exact insertion order even though adds are striped
    // round-robin across shards. We tag each event with a monotonically
    // increasing exposure_time (which becomes the event `time`) and verify the
    // drained sequence is strictly increasing.
    #[test]
    fn test_drain_preserves_fifo_order() {
        let event_count = 5000u64; // well past PENDING_SHARD_COUNT to span all shards
        let (queue, user, gate) = setup(event_count as u32 + 1, 10);
        let user_internal = StatsigUserInternal::new(&user, None);

        for i in 0..event_count {
            let enqueue_op = EnqueueGateExpoOp {
                exposure_time: i,
                user: &user_internal,
                queried_gate_name: &gate.name,
                evaluation: gate.__evaluation.as_ref().map(Cow::Borrowed),
                details: EvaluationDetails::unrecognized_no_data(),
                trigger: ExposureTrigger::Auto,
            };
            queue.add(enqueue_op.into_queued_event(ForceSampled));
        }

        let drained: Vec<u64> = queue
            .take_all_pending_events()
            .into_iter()
            .map(|evt| evt.normalize().0.time)
            .collect();

        assert_eq!(drained.len(), event_count as usize);
        let expected: Vec<u64> = (0..event_count).collect();
        assert_eq!(drained, expected, "events drained out of insertion order");
    }

    // S2SDK-16 review fix: when the configured capacity is smaller than the
    // default shard count (batch_size=10, max_queue_size=1 => cap 10 < 16
    // shards), shards are clamped to the capacity so pending_count can never
    // overshoot max_pending_events.
    #[test]
    fn test_small_capacity_respects_cap() {
        let batch_size = 10;
        let max_queue_size = 1;
        let (queue, user, gate) = setup(batch_size, max_queue_size);
        let user_internal = StatsigUserInternal::new(&user, None);
        let max_pending_events = (batch_size * max_queue_size) as usize;

        for _ in 0..1000 {
            let enqueue_op = EnqueueGateExpoOp {
                exposure_time: 1,
                user: &user_internal,
                queried_gate_name: &gate.name,
                evaluation: gate.__evaluation.as_ref().map(Cow::Borrowed),
                details: EvaluationDetails::unrecognized_no_data(),
                trigger: ExposureTrigger::Auto,
            };
            queue.add(enqueue_op.into_queued_event(ForceSampled));
        }

        let reported = queue.pending_count.load(Ordering::Relaxed);
        assert!(
            reported <= max_pending_events,
            "pending_count {reported} overshot cap {max_pending_events}"
        );
        let drained = queue.take_all_pending_events();
        assert_eq!(drained.len(), reported);
    }

    #[test]
    fn clearing_pending_stripes_never_locks_the_retired_budget() {
        let queue = EventQueue::new(1, 1);
        let event = || {
            QueuedEvent::Passthrough(StatsigEventInternal::new_diagnostic_event(
                Default::default(),
            ))
        };
        queue.add_diagnostic(event());
        let old_generation = queue.retained_budget.state.load_full();
        let old_lock = old_generation.lock();
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                queue.clear();
                queue.add_diagnostic(event());
                let _ = sent.send(());
            });
            let reset = received.recv_timeout(std::time::Duration::from_secs(3));
            drop(old_lock);
            reset.expect("reset and admission must not acquire the inherited budget mutex");
        });
        assert_eq!(queue.stats()["diagnostics"]["retainedCount"], 1);
        drop(queue.take_all_pending_events());
        assert_eq!(queue.stats()["shared"]["retainedBytes"], 0);
    }

    #[test]
    fn a_stripe_left_over_from_reset_cannot_mix_generations() {
        let queue = EventQueue::new(3, 1);
        let event = || {
            QueuedEvent::Passthrough(StatsigEventInternal::new_diagnostic_event(
                Default::default(),
            ))
        };
        queue.add_diagnostic(event());
        queue.add_diagnostic(event());
        // Model a reset where a shard lock timed out before the old stripes
        // could be collected. Revisit the first stripe and drain both.
        queue.reset_budget();
        queue.next_shard.store(0, Ordering::Relaxed);
        queue.add_diagnostic(event());
        assert_eq!(queue.stats()["shared"]["retainedCount"], 1);
        let drained = queue.take_all_pending_events();
        assert_eq!(drained.len(), 1);
        assert_eq!(queue.pending_count.load(Ordering::Relaxed), 0);
        drop(drained);
        assert_eq!(queue.stats()["shared"]["retainedCount"], 0);
    }

    #[test]
    fn retained_batches_reject_before_sizing_and_readmit_after_release_or_reset() {
        let queue = EventQueue::new(1, 1);
        let budget = &queue.retained_budget;
        let first = budget.reserve(32, false).unwrap();
        let second = budget.reserve(32, false).unwrap();
        // All shared slots belong to retained batches, and the pending shards are empty.
        assert_eq!(queue.pending_count.load(Ordering::Relaxed), 0);
        assert!(budget.reject_before_sizing(false, false));
        assert!(budget.reject_before_sizing(true, false));
        assert_eq!(queue.stats()["standard"]["overflowDrops"], 1);
        assert_eq!(queue.stats()["diagnostics"]["overflowDrops"], 1);

        drop(first);
        assert!(!budget.reject_before_sizing(false, false));
        let replacement = budget.reserve(32, true).unwrap();
        assert!(budget.reject_before_sizing(false, false));

        queue.clear();
        assert!(!budget.reject_before_sizing(false, false));
        let fresh = budget.reserve(32, false).unwrap();
        drop((second, replacement));
        assert_eq!(queue.stats()["shared"]["retainedCount"], 1);
        drop(fresh);
    }

    #[test]
    fn drain_refunds_exposure_bytes_and_keeps_the_exact_reservation_through_retry() {
        let (queue, user, gate) = setup(1, 1);
        let user_internal = StatsigUserInternal::new(&user, None);
        let operation = EnqueueGateExpoOp {
            exposure_time: 1,
            user: &user_internal,
            queried_gate_name: &gate.name,
            evaluation: gate.__evaluation.as_ref().map(Cow::Borrowed),
            details: EvaluationDetails::unrecognized_no_data(),
            trigger: ExposureTrigger::Auto,
        };
        queue.add(operation.into_queued_event(ForceSampled));
        let reserved = queue.stats()["standard"]["retainedBytes"].as_u64().unwrap();
        queue.reconcile_batching();
        let batch = queue.take_next_retained_batch().unwrap();
        let actual = serde_json::to_vec(&batch.batch.events[0]).unwrap().len() as u64;
        assert!(reserved > actual);
        assert_eq!(queue.stats()["standard"]["retainedBytes"], actual);
        queue.requeue_retained_batch(batch);
        assert_eq!(queue.stats()["shared"]["retainedBytes"], actual);
        drop(queue.take_next_retained_batch().unwrap());
        assert_eq!(queue.stats()["shared"]["retainedBytes"], 0);
    }

    #[test]
    fn two_logical_lanes_combine_fifo_and_retain_shared_budget_through_retry_and_inflight() {
        let queue = EventQueue::new(2, 1);
        let standard = StatsigEventInternal::new_custom_event(
            crate::user::StatsigUserLoggable::null(),
            "ordinary".into(),
            None,
            None,
        );
        let diagnostic = StatsigEventInternal::new_diagnostic_event(Default::default());
        queue.add(QueuedEvent::Passthrough(standard));
        queue.add_diagnostic(QueuedEvent::Passthrough(diagnostic));
        assert_eq!(queue.stats()["shared"]["retainedCount"], 2);
        queue.reconcile_batching();
        let batch = queue.take_next_retained_batch().unwrap();
        assert_eq!(batch.batch.events.len(), 2);
        assert_eq!(batch.batch.events[0].event_data.event_name, "ordinary");
        assert!(!batch.reservations[0].diagnostic);
        assert!(batch.reservations[1].diagnostic);
        let bytes = queue.stats()["shared"]["retainedBytes"].as_u64().unwrap();
        assert_eq!(queue.stats()["shared"]["maxCount"], 4);
        for name in ["third", "fourth"] {
            let event = StatsigEventInternal::new_custom_event(
                crate::user::StatsigUserLoggable::null(),
                name.into(),
                None,
                None,
            );
            assert!(!matches!(
                queue.add(QueuedEvent::Passthrough(event)),
                QueueAddResult::NeedsFlushAndDropped(_)
            ));
        }
        assert_eq!(queue.stats()["shared"]["retainedCount"], 4);
        let fifth = StatsigEventInternal::new_custom_event(
            crate::user::StatsigUserLoggable::null(),
            "fifth".into(),
            None,
            None,
        );
        assert!(matches!(
            queue.add(QueuedEvent::Passthrough(fifth)),
            QueueAddResult::NeedsFlushAndDropped(1)
        ));
        assert!(queue.stats()["shared"]["retainedBytes"].as_u64().unwrap() > bytes);
        queue.requeue_retained_batch(batch);
        assert!(matches!(
            queue.reconcile_batching(),
            QueueReconcileResult::Success
        ));
        assert_eq!(queue.stats()["shared"]["retainedCount"], 4);
        drop(queue.take_next_retained_batch());
        assert_eq!(queue.stats()["shared"]["retainedCount"], 2);
        assert_eq!(queue.stats()["standard"]["overflowDrops"], 1);
        queue.clear();
        assert_eq!(queue.stats()["shared"]["retainedCount"], 0);
    }

    #[test]
    fn concurrent_lanes_cannot_claim_the_same_last_pending_slot() {
        let queue = EventQueue::new(1, 1);
        let standard = queue.pending_shards[0].lock();
        let diagnostic = queue.diagnostics_shards[0].lock();
        std::thread::scope(|scope| {
            for is_diagnostic in [false, true] {
                let queue = &queue;
                scope.spawn(move || {
                    let event = StatsigEventInternal::new_diagnostic_event(Default::default());
                    queue.add_to_lane(QueuedEvent::Passthrough(event), is_diagnostic);
                });
            }
            // Both producers passed the fast capacity check and selected their shard.
            let deadline = std::time::Instant::now() + LOCK_TIMEOUT;
            while queue.next_shard.load(Ordering::Relaxed) < 2 {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            drop(standard);
            drop(diagnostic);
        });
        assert_eq!(queue.stats()["shared"]["retainedCount"], 1);
        let stats = queue.stats();
        assert_eq!(
            stats["standard"]["overflowDrops"].as_u64().unwrap()
                + stats["diagnostics"]["overflowDrops"].as_u64().unwrap(),
            1
        );
        assert_eq!(queue.take_all_pending_events().len(), 1);
    }

    #[test]
    fn byte_budget_is_shared_and_reserved_until_last_owner_drops() {
        let queue = EventQueue::new(10, 10);
        let full = Arc::new(
            queue
                .retained_budget
                .reserve(MAX_RETAINED_BYTES, false)
                .unwrap(),
        );
        assert!(queue.retained_budget.reserve(1, true).is_none());
        assert_eq!(queue.stats()["shared"]["retainedBytes"], MAX_RETAINED_BYTES);
        let copied_owner = full.clone();
        drop(full);
        assert!(queue.retained_budget.reserve(1, true).is_none());
        drop(copied_owner);
        assert!(queue.retained_budget.reserve(1, true).is_some());
    }

    #[test]
    fn customer_diagnostic_name_stays_standard_and_internal_fields_never_serialize() {
        let queue = EventQueue::new(10, 10);
        queue.add(QueuedEvent::Passthrough(
            StatsigEventInternal::new_custom_event(
                crate::user::StatsigUserLoggable::null(),
                "statsig::diagnostics".into(),
                None,
                None,
            ),
        ));
        assert_eq!(queue.stats()["standard"]["admitted"], 1);
        assert_eq!(queue.stats()["diagnostics"]["admitted"], 0);
        queue.reconcile_batching();
        let batch = queue.take_next_retained_batch().unwrap();
        assert!(!batch.reservations[0].diagnostic);
        let json = serde_json::to_value(&batch.batch.events[0]).unwrap();
        assert!(json.get("sdkDiagnostic").is_none());
        assert!(json.get("queueOwnership").is_none());
    }

    #[test]
    fn fork_discard_resets_inflight_budget_and_stale_tickets_cannot_subtract_new_admission() {
        let queue = EventQueue::new(1, 1);
        queue.add(QueuedEvent::Passthrough(
            StatsigEventInternal::new_custom_event(
                crate::user::StatsigUserLoggable::null(),
                "parent".into(),
                None,
                None,
            ),
        ));
        queue.reconcile_batching();
        let inherited_inflight = queue.take_next_retained_batch().unwrap();
        assert_eq!(queue.stats()["shared"]["retainedCount"], 1);
        queue.clear();
        assert_eq!(queue.stats()["shared"]["retainedCount"], 0);
        queue.add(QueuedEvent::Passthrough(
            StatsigEventInternal::new_custom_event(
                crate::user::StatsigUserLoggable::null(),
                "child".into(),
                None,
                None,
            ),
        ));
        assert_eq!(queue.stats()["shared"]["retainedCount"], 1);
        drop(inherited_inflight);
        assert_eq!(queue.stats()["shared"]["retainedCount"], 1);
        queue.clear();
        assert_eq!(queue.stats()["shared"]["retainedCount"], 0);
    }

    fn setup(batch_size: u32, max_queue_size: u32) -> (EventQueue, StatsigUser, FeatureGate) {
        let queue = EventQueue::new(batch_size, max_queue_size);
        let user = StatsigUser::with_user_id("user-id");
        let gate = FeatureGate {
            name: "gate-name".into(),
            value: true,
            rule_id: "rule-id".into(),
            id_type: "user-id".into(),
            details: EvaluationDetails::unrecognized_no_data(),
            __evaluation: None,
        };
        (queue, user, gate)
    }
}
