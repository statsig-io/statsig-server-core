use super::{
    event_queue::{
        queue::{EventQueue, QueueReconcileResult, RetainedBatch},
        queued_event::{AdapterMetadata, EnqueueOperation, QueuedEvent},
        queued_secondary_expo::EnqueueSecondaryExposureAsPrimaryOp,
    },
    exposure_sampling::ExposureSampling,
    flush_interval::FlushInterval,
    flush_type::FlushType,
    sec_expo_as_primary_experiment::SecExpoAsPrimaryExperiment,
    statsig_event_internal::StatsigEventInternal,
};
use crate::sdk_diagnostics::diagnostics::ContextType;
use crate::{
    event_logging::{
        event_logger_constants::EventLoggerConstants, event_queue::queue::QueueAddResult,
    },
    log_d, log_e, log_w,
    networking::NetworkError,
    observability::ops_stats::{OpsStatsForInstance, OPS_STATS},
    statsig_metadata::StatsigMetadata,
    EventLoggingAdapter, StatsigErr, StatsigOptions, StatsigRuntime,
};
use dashmap::DashMap;
use parking_lot::Mutex;
use std::{collections::HashMap, sync::Arc};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio::sync::{Notify, Semaphore};

pub const MIN_BATCH_SIZE: u32 = 10;
pub const MAX_BATCH_SIZE: u32 = 2000;

pub const MIN_PENDING_BATCH_COUNT: u32 = 1;
pub const DEFAULT_PENDING_BATCH_COUNT_MAX: u32 = 100;

const BG_LOOP_TAG: &str = "EVT_LOG_BG_LOOP";
const LIMIT_FLUSH_TAG: &str = "EVT_LOG_LIMIT_FLUSH";
const OBSERVED_HTTP_FLUSH_TAG: &str = "EVT_LOG_OBSERVED_HTTP_FLUSH";
const DEFAULT_BATCH_SIZE: u32 = MAX_BATCH_SIZE;
const MAX_LIMIT_FLUSH_TASKS: usize = 5;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ExposureTrigger {
    Auto,
    Manual,
}

const TAG: &str = stringify!(EvtLogger);

#[derive(Default)]
struct HttpRouteStats {
    attempts: AtomicU64,
    accepted_standard: AtomicU64,
    accepted_diagnostics: AtomicU64,
    combined_batches: AtomicU64,
    diagnostic_batches: AtomicU64,
    standard_batches: AtomicU64,
    failures: AtomicU64,
}
#[derive(Default)]
struct ObservedHttpFlush {
    result: Mutex<Option<bool>>,
    settled: Notify,
}
impl ObservedHttpFlush {
    fn complete(&self, success: bool) {
        let mut result = self.result.lock();
        if result.is_none() {
            *result = Some(success);
        }
        self.settled.notify_waiters();
    }
    async fn wait(&self) -> Result<(), StatsigErr> {
        loop {
            let notified = self.settled.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(success) = *self.result.lock() {
                return if success {
                    Ok(())
                } else {
                    Err(StatsigErr::LogEventError(
                        "HTTP queue flush failed or was interrupted".into(),
                    ))
                };
            }
            notified.await;
        }
    }
}
#[derive(Default)]
struct HttpFlushGeneration {
    job: Mutex<Option<Arc<ObservedHttpFlush>>>,
    // Periodic/limit senders may run concurrently. A manual drain also waits
    // for batches those senders have already removed from the queue.
    drain: tokio::sync::RwLock<()>,
}
struct ObservedHttpFlushGuard {
    owner: Arc<EventLogger>,
    generation: Arc<HttpFlushGeneration>,
    job: Arc<ObservedHttpFlush>,
}
impl Drop for ObservedHttpFlushGuard {
    fn drop(&mut self) {
        if Arc::ptr_eq(
            &self.owner.observed_http_flush.load_full(),
            &self.generation,
        ) {
            self.job.complete(false);
        }
    }
}

pub struct EventLogger {
    queue: EventQueue,
    http_stats: HttpRouteStats,
    observed_http_flush: arc_swap::ArcSwap<HttpFlushGeneration>,
    pub exposure_delivery: Option<Arc<crate::exposure_delivery::ExposureDelivery>>,
    options: Arc<StatsigOptions>,
    logging_adapter: Arc<dyn EventLoggingAdapter>,
    event_sampler: ExposureSampling,
    // S2SDK-16 fix: incremented on (nearly) every evaluation that has exposure
    // logging disabled - 99.9% of calls for high-QPS customers. A single
    // global RwLock<HashMap> here serialized the whole multi-core eval
    // workload behind one write lock. DashMap shards the map and AtomicU64
    // lets concurrent callers bump an existing gate's counter with only a
    // shared shard read-lock plus a relaxed atomic add.
    non_exposed_checks: DashMap<String, AtomicU64>,
    limit_flush_notify: Notify,
    limit_flush_semaphore: Arc<Semaphore>,
    flush_interval: FlushInterval,
    shutdown_notify: Notify,
    shutdown_generation: AtomicU64,
    ops_stats: Arc<OpsStatsForInstance>,
    sec_expo_experiment: SecExpoAsPrimaryExperiment,
    enqueue_dropped_events_count: AtomicU64,
}

impl EventLogger {
    pub fn new(
        sdk_key: &str,
        options: &Arc<StatsigOptions>,
        event_logging_adapter: &Arc<dyn EventLoggingAdapter>,
        statsig_rt: &Arc<StatsigRuntime>,
    ) -> Arc<Self> {
        Self::new_internal(sdk_key, options, event_logging_adapter, statsig_rt, None)
    }

    pub(crate) fn new_internal(
        sdk_key: &str,
        options: &Arc<StatsigOptions>,
        event_logging_adapter: &Arc<dyn EventLoggingAdapter>,
        statsig_rt: &Arc<StatsigRuntime>,
        exposure_adapter: Option<Arc<dyn crate::exposure_delivery::ExposureAdapter>>,
    ) -> Arc<Self> {
        let me = Arc::new(Self {
            http_stats: HttpRouteStats::default(),
            observed_http_flush: arc_swap::ArcSwap::from_pointee(HttpFlushGeneration::default()),
            exposure_delivery: exposure_adapter.map(|adapter| {
                crate::exposure_delivery::ExposureDelivery::new(adapter, statsig_rt)
            }),
            queue: EventQueue::new(
                options
                    .event_logging_max_queue_size
                    .unwrap_or(DEFAULT_BATCH_SIZE),
                options
                    .event_logging_max_pending_batch_queue_size
                    .unwrap_or(DEFAULT_PENDING_BATCH_COUNT_MAX),
            ),
            event_sampler: ExposureSampling::with_max_keys(
                sdk_key,
                options.exposure_dedupe_max_keys,
            ),
            flush_interval: FlushInterval::new(),
            options: options.clone(),
            logging_adapter: event_logging_adapter.clone(),
            non_exposed_checks: DashMap::new(),
            shutdown_notify: Notify::new(),
            shutdown_generation: AtomicU64::new(0),
            limit_flush_notify: Notify::new(),
            limit_flush_semaphore: Arc::new(Semaphore::new(MAX_LIMIT_FLUSH_TASKS)),
            ops_stats: OPS_STATS.get_for_instance(sdk_key),
            sec_expo_experiment: SecExpoAsPrimaryExperiment::new(sdk_key, options),
            enqueue_dropped_events_count: AtomicU64::new(0),
        });

        me.spawn_background_task(statsig_rt);
        me
    }

    pub fn enqueue(self: &Arc<Self>, operation: impl EnqueueOperation) {
        if self.options.disable_all_logging == Some(true) {
            return;
        }

        if operation.is_sdk_diagnostic() {
            self.add_http_pending_event(
                operation
                    .into_queued_event(super::exposure_sampling::EvtSamplingDecision::ForceSampled),
                true,
            );
            return;
        }

        let sec_expo_as_primary_active = self.sec_expo_experiment.should_log_as_primary();
        let decision = if self.exposure_delivery.is_some() {
            self.event_sampler.get_byo_decision(&operation)
        } else {
            self.event_sampler
                .get_sampling_decision(&operation, sec_expo_as_primary_active)
        };

        let should_log_parent = decision.should_log();
        if !should_log_parent && !sec_expo_as_primary_active {
            return;
        }
        let metadata = if self.exposure_delivery.is_some() && should_log_parent {
            AdapterMetadata::capture(&operation)
        } else {
            AdapterMetadata::default()
        };
        let pending_event = operation.into_queued_event(decision);
        if sec_expo_as_primary_active {
            self.enqueue_event_with_secondary_exposures_as_primary(
                pending_event,
                should_log_parent,
                metadata,
            );
        } else {
            self.add_pending_event(pending_event, metadata);
        }
    }

    fn enqueue_event_with_secondary_exposures_as_primary(
        &self,
        mut pending_event: QueuedEvent,
        should_log_parent: bool,
        metadata: AdapterMetadata,
    ) {
        let Some(exposure_time) = pending_event.exposure_time() else {
            if should_log_parent {
                self.add_pending_event(pending_event, metadata);
            }
            return;
        };
        let saved_legacy_context = if self.exposure_delivery.is_some() {
            match &pending_event {
                QueuedEvent::GateExposure(e) => e.secondary_exposures.clone(),
                QueuedEvent::ConfigExposure(e) => e.secondary_exposures.clone(),
                QueuedEvent::ExperimentExposure(e) => e.secondary_exposures.clone(),
                QueuedEvent::LayerParamExposure(e) => e.secondary_exposures.clone(),
                _ => None,
            }
        } else {
            None
        };
        let saved_context = if self.exposure_delivery.is_some() {
            match &pending_event {
                QueuedEvent::Exposure(e) => Some((
                    e.data.secondary_exposures.clone(),
                    e.data.undelegated_secondary_exposures.clone(),
                )),
                _ => None,
            }
        } else {
            None
        };
        let secondary_exposures = pending_event.take_secondary_exposures_for_primary_logging();
        if let (Some((secondary, undelegated)), QueuedEvent::Exposure(e)) =
            (saved_context, &mut pending_event)
        {
            e.data.secondary_exposures = secondary;
            e.data.undelegated_secondary_exposures = undelegated;
        }
        if let Some(secondary) = saved_legacy_context {
            match &mut pending_event {
                QueuedEvent::GateExposure(e) => e.secondary_exposures = Some(secondary),
                QueuedEvent::ConfigExposure(e) => e.secondary_exposures = Some(secondary),
                QueuedEvent::ExperimentExposure(e) => e.secondary_exposures = Some(secondary),
                QueuedEvent::LayerParamExposure(e) => e.secondary_exposures = Some(secondary),
                _ => {}
            }
        }
        if secondary_exposures.is_empty() {
            if should_log_parent {
                self.add_pending_event(pending_event, metadata);
            }
            return;
        }

        let Some(user) = pending_event.user_for_secondary_exposures() else {
            if should_log_parent {
                self.add_pending_event(pending_event, metadata);
            }
            return;
        };

        if should_log_parent {
            self.add_pending_event(pending_event, metadata);
        }

        for secondary_exposure in secondary_exposures {
            let operation = EnqueueSecondaryExposureAsPrimaryOp {
                user: user.clone(),
                secondary_exposure,
                exposure_time,
            };

            let decision = if self.exposure_delivery.is_some() {
                self.event_sampler.get_byo_decision(&operation)
            } else {
                self.event_sampler.get_sampling_decision(&operation, false)
            };
            if decision.should_log() {
                self.add_pending_event(
                    operation.into_queued_event(decision),
                    AdapterMetadata::default(),
                );
            }
        }
    }

    fn add_pending_event(&self, pending_event: QueuedEvent, metadata: AdapterMetadata) {
        if let Some(route) = &self.exposure_delivery {
            route.enqueue_with_metadata(pending_event, metadata);
            return;
        }
        self.add_http_pending_event(pending_event, false);
    }

    fn add_http_pending_event(&self, pending_event: QueuedEvent, diagnostic: bool) {
        let result = if diagnostic {
            self.queue.add_diagnostic(pending_event)
        } else {
            self.queue.add(pending_event)
        };
        match result {
            QueueAddResult::Noop => (),
            QueueAddResult::NeedsFlush => self.limit_flush_notify.notify_one(),
            QueueAddResult::NeedsFlushAndDropped(dropped_events_count) => {
                self.enqueue_dropped_events_count
                    .fetch_add(dropped_events_count, Ordering::Relaxed);
                self.limit_flush_notify.notify_one();
            }
        }
    }

    pub fn increment_non_exposure_checks(&self, name: &str) {
        // Fast path: the counter for this gate already exists. Concurrent
        // callers share a shard read-lock and only do a relaxed atomic add,
        // so they no longer serialize on a single global write lock (the core
        // S2SDK-16 high-QPS hot-path bottleneck).
        if let Some(counter) = self.non_exposed_checks.get(name) {
            counter.fetch_add(1, Ordering::Relaxed);
            return;
        }

        // Slow path: first time seeing this gate name. `entry` briefly
        // write-locks only the relevant shard to insert the counter; this
        // happens at most once per distinct gate name, then every subsequent
        // hit takes the lock-free fast path above.
        self.non_exposed_checks
            .entry(name.to_string())
            .or_insert_with(|| AtomicU64::new(0))
            .fetch_add(1, Ordering::Relaxed);
    }

    /// This helper owns only an observation. The single runtime-owned task
    /// continues to hold popped batches when a caller's deadline expires.
    pub async fn flush_observed_http(
        self: &Arc<Self>,
        statsig_rt: &Arc<StatsigRuntime>,
    ) -> Result<(), StatsigErr> {
        let generation = self.observed_http_flush.load_full();
        // A worker already in flight may have taken its snapshot before this
        // caller enqueued its last event. Follow it with a fresh shared drain.
        let prior = generation
            .job
            .lock()
            .clone()
            .filter(|job| job.result.lock().is_none());
        // Preserve an earlier failure for this observer, but still drain records
        // that arrived after the earlier worker took its snapshot.
        let prior_result = match prior {
            Some(prior) => prior.wait().await,
            None => Ok(()),
        };
        let (job, start) = {
            let mut slot = generation.job.lock();
            match slot.as_ref().filter(|job| job.result.lock().is_none()) {
                Some(job) => (job.clone(), false),
                None => {
                    let job = Arc::new(ObservedHttpFlush::default());
                    *slot = Some(job.clone());
                    (job, true)
                }
            }
        };
        if start {
            let guard = ObservedHttpFlushGuard {
                owner: self.clone(),
                generation,
                job: job.clone(),
            };
            let runtime = statsig_rt.clone();
            // The generic runtime spawns before registering its JoinHandle. A
            // fast empty flush must not finish/remove itself before insertion.
            let (registered, registration) = tokio::sync::oneshot::channel();
            let spawn = statsig_rt.spawn(OBSERVED_HTTP_FLUSH_TAG, move |_| async move {
                if registration.await.is_err() {
                    return;
                }
                let success = guard.owner.flush_all_pending_events(&runtime).await.is_ok();
                guard.job.complete(success);
                drop(guard);
            });
            if spawn.is_err() {
                job.complete(false);
            } else {
                let _ = registered.send(());
            }
        }
        let current_result = job.wait().await;
        prior_result.and(current_result)
    }

    pub async fn flush_all_pending_events(
        &self,
        statsig_rt: &Arc<StatsigRuntime>,
    ) -> Result<(), StatsigErr> {
        // Wait for any background limit-flush tasks that are already in flight.
        // They dequeue their batch before the network call, so those events are
        // no longer in the queue and would otherwise not be awaited by a manual
        // flush. Without this, flush_events() can return while exposures are
        // still being delivered (or, on shutdown, get aborted and dropped).
        // The drain lock in try_flush_all_pending_events also covers a send
        // already running inline in the scheduled background loop.
        statsig_rt.await_tasks_with_tag(LIMIT_FLUSH_TAG).await;

        self.try_flush_all_pending_events(FlushType::Manual).await
    }

    pub async fn shutdown(&self, statsig_rt: &Arc<StatsigRuntime>) -> Result<(), StatsigErr> {
        // Stop the background loop so it won't spawn new limit-flush tasks while
        // we are draining.
        self.shutdown_generation.fetch_add(1, Ordering::SeqCst);
        self.shutdown_notify.notify_waiters();
        self.shutdown_notify.notify_one();

        // Wait for the background loop (which may be mid scheduled-flush) and any
        // in-flight limit-flush tasks to finish before we let the runtime abort
        // tasks. Each of these can hold a batch it already dequeued; aborting
        // them mid network-request silently drops those exposures.
        statsig_rt.await_tasks_with_tag(BG_LOOP_TAG).await;
        statsig_rt.await_tasks_with_tag(LIMIT_FLUSH_TAG).await;

        // Observe the independently owned helper task without removing its
        // runtime handle: shutdown deadline cancellation must still abort it.
        let generation = self.observed_http_flush.load_full();
        let observed = generation.job.lock().clone();
        if let Some(job) = observed {
            let _ = job.wait().await;
        }

        // Finally flush whatever remains in the queue.
        self.try_flush_all_pending_events(FlushType::Shutdown).await
    }

    pub fn force_shutdown(&self) {
        if let Some(route) = &self.exposure_delivery {
            route.close();
        }
        self.shutdown_generation.fetch_add(1, Ordering::SeqCst);
        self.shutdown_notify.notify_waiters();
        self.shutdown_notify.notify_one();
    }

    pub(crate) fn discard_inherited_events_after_fork(&self) {
        if let Some(route) = &self.exposure_delivery {
            route.discard_inherited_records();
        }
        self.observed_http_flush.store(Arc::default());
        self.queue.clear();
        for counter in [
            &self.http_stats.attempts,
            &self.http_stats.accepted_standard,
            &self.http_stats.accepted_diagnostics,
            &self.http_stats.combined_batches,
            &self.http_stats.diagnostic_batches,
            &self.http_stats.standard_batches,
            &self.http_stats.failures,
        ] {
            counter.store(0, Ordering::Relaxed);
        }
        self.non_exposed_checks.clear();
    }

    pub(crate) fn spawn_background_task(self: &Arc<Self>, rt: &Arc<StatsigRuntime>) -> bool {
        let me = self.clone();
        let rt_clone = rt.clone();
        let shutdown_generation = self.shutdown_generation.load(Ordering::SeqCst);

        let spawn_result = rt.spawn(BG_LOOP_TAG, move |rt_shutdown_notify| async move {
            let tick_interval_ms = EventLoggerConstants::tick_interval_ms();
            let tick_interval = Duration::from_millis(tick_interval_ms);

            loop {
                let can_limit_flush = me.flush_interval.has_completely_recovered_from_backoff();

                tokio::select! {
                    () = tokio::time::sleep(tick_interval) => {
                        me.try_scheduled_flush().await;
                    }
                    () = rt_shutdown_notify.notified() => {
                        return; // Runtime Shutdown
                    }
                    _ = me.shutdown_notify.notified() => {
                        if me.shutdown_generation.load(Ordering::SeqCst) != shutdown_generation {
                            return; // EvtLogger Shutdown
                        }
                        // A retained permit from an earlier generation must not
                        // stop a loop created by explicit reinitialization.
                    }
                    _ = me.limit_flush_notify.notified(), if can_limit_flush => {
                        Self::spawn_new_limit_flush_task(&me, &rt_clone);
                    }
                }

                me.event_sampler.try_reset_all_sampling();
                // Lets diagnostics end the current api_call window once it is due.
                me.ops_stats
                    .enqueue_diagnostics_event(None, ContextType::ApiCall);
            }
        });

        if let Err(e) = spawn_result {
            log_e!(TAG, "Failed to spawn background task: {e}");
            return false;
        }

        true
    }

    fn spawn_new_limit_flush_task(inst: &Arc<Self>, rt: &Arc<StatsigRuntime>) {
        let permit = match inst.limit_flush_semaphore.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => return,
        };

        let me = inst.clone();
        let spawn_result = rt.spawn(LIMIT_FLUSH_TAG, |_| async move {
            log_d!(TAG, "Attempting limit flush");
            if !me.flush_next_batch(FlushType::Limit).await {
                return;
            }

            loop {
                if !me.flush_interval.has_completely_recovered_from_backoff() {
                    break;
                }

                if !me.queue.contains_at_least_one_full_batch() {
                    break;
                }

                if !me.flush_next_batch(FlushType::Limit).await {
                    break;
                }
            }

            drop(permit);
        });

        if let Err(e) = spawn_result {
            log_e!(TAG, "Failed to spawn limit flush task: {e}");
        }
    }

    async fn try_flush_all_pending_events(&self, flush_type: FlushType) -> Result<(), StatsigErr> {
        let generation = self.observed_http_flush.load_full();
        let _draining = generation.drain.write().await;
        self.prepare_event_queue_for_flush(flush_type);

        let batches = self.queue.take_all_retained_batches();

        let results = futures::future::join_all(batches.into_iter().map(|mut batch| async {
            match self.log_batch(&mut batch, flush_type).await {
                Ok(_) => Ok(()),
                Err(e) => {
                    if flush_type == FlushType::Manual {
                        self.flush_interval.adjust_for_failure();
                        self.try_requeue_failed_batch(&e, batch, flush_type);
                        return Err(e);
                    }

                    self.drop_events_for_failure(&e, batch, flush_type);
                    Err(e)
                }
            }
        }))
        .await;

        results.into_iter().find(|r| r.is_err()).unwrap_or(Ok(()))
    }

    async fn try_scheduled_flush(&self) {
        if !self.flush_interval.has_cooled_from_most_recent_failure() {
            return;
        }

        let should_flush_by_time = self.flush_interval.has_waited_max_allowed_interval();
        let should_flush_by_size = self.queue.contains_at_least_one_full_batch();

        if !should_flush_by_time && !should_flush_by_size {
            return;
        }

        self.flush_interval.mark_scheduled_flush_attempt();

        self.flush_next_batch(if should_flush_by_size {
            FlushType::ScheduledFullBatch
        } else {
            FlushType::ScheduledMaxTime
        })
        .await;
    }

    async fn flush_next_batch(&self, flush_type: FlushType) -> bool {
        let generation = self.observed_http_flush.load_full();
        let _draining = generation.drain.read().await;
        self.prepare_event_queue_for_flush(flush_type);

        let mut batch = match self.queue.take_next_retained_batch() {
            Some(batch) => batch,
            None => return false,
        };

        let error = match self.log_batch(&mut batch, flush_type).await {
            Err(e) => e,
            Ok(()) => {
                self.flush_interval.adjust_for_success();
                return true;
            }
        };

        self.flush_interval.adjust_for_failure();
        self.try_requeue_failed_batch(&error, batch, flush_type);

        false
    }

    async fn log_batch(
        &self,
        retained: &mut RetainedBatch,
        flush_type: FlushType,
    ) -> Result<(), StatsigErr> {
        let statsig_metadata = StatsigMetadata::get_with_log_event_extras(
            self.flush_interval.get_current_flush_interval_ms(),
            self.queue.batch_size,
            self.queue.max_pending_batches,
            flush_type.to_string(),
        );

        let diagnostic_count = retained.diagnostic_count();
        let batch = &mut retained.batch;
        let standard_count = batch.events.len() as u64 - diagnostic_count;
        self.http_stats.attempts.fetch_add(1, Ordering::Relaxed);
        if diagnostic_count > 0 {
            self.http_stats
                .diagnostic_batches
                .fetch_add(1, Ordering::Relaxed);
        }
        if standard_count > 0 {
            self.http_stats
                .standard_batches
                .fetch_add(1, Ordering::Relaxed);
        }
        if diagnostic_count > 0 && standard_count > 0 {
            self.http_stats
                .combined_batches
                .fetch_add(1, Ordering::Relaxed);
        }
        let result = self
            .logging_adapter
            .log_events(batch.get_log_event_request(statsig_metadata))
            .await;

        batch.attempts += 1;

        match result {
            Ok(true) => {
                self.http_stats
                    .accepted_standard
                    .fetch_add(standard_count, Ordering::Relaxed);
                self.http_stats
                    .accepted_diagnostics
                    .fetch_add(diagnostic_count, Ordering::Relaxed);
                self.ops_stats.log_event_request_success(batch.events.len());
                Ok(())
            }
            Ok(false) => {
                self.http_stats.failures.fetch_add(1, Ordering::Relaxed);
                Err(StatsigErr::LogEventError("Unknown Failure".into()))
            }
            Err(StatsigErr::NetworkError(NetworkError::DisableNetworkOn(_))) => Ok(()),
            Err(e) => {
                self.http_stats.failures.fetch_add(1, Ordering::Relaxed);
                Err(e)
            }
        }
    }

    pub fn prepare_standard_queue_for_flush(&self) {
        self.try_add_non_exposed_checks_event();
    }

    pub fn delivery_queue_stats(&self) -> serde_json::Value {
        let mut stats = self.queue.stats();
        let accepted_standard = self.http_stats.accepted_standard.load(Ordering::Relaxed);
        let accepted_diagnostics = self.http_stats.accepted_diagnostics.load(Ordering::Relaxed);
        for (key, accepted) in [
            ("standard", accepted_standard),
            ("diagnostics", accepted_diagnostics),
        ] {
            let lane = &mut stats[key];
            lane["accepted"] = serde_json::json!(accepted);
            lane["terminalUnaccepted"] = serde_json::json!(lane["admitted"]
                .as_u64()
                .unwrap_or(0)
                .saturating_sub(accepted)
                .saturating_sub(lane["retainedCount"].as_u64().unwrap_or(0)));
        }
        if let Some(route) = &self.exposure_delivery {
            stats["standard"] = route.stats();
        }
        stats["http"] = serde_json::json!({
            "attempts":self.http_stats.attempts.load(Ordering::Relaxed),
            "combinedBatches":self.http_stats.combined_batches.load(Ordering::Relaxed),
            "diagnosticBatches":self.http_stats.diagnostic_batches.load(Ordering::Relaxed),
            "standardBatches":self.http_stats.standard_batches.load(Ordering::Relaxed),
            "failures":self.http_stats.failures.load(Ordering::Relaxed),
            "acceptedStandard":accepted_standard,"acceptedDiagnostics":accepted_diagnostics,
        });
        stats["mode"] = serde_json::json!(if self.exposure_delivery.is_some() {
            "byo"
        } else {
            "default"
        });
        stats
    }

    fn prepare_event_queue_for_flush(&self, flush_type: FlushType) {
        self.try_add_non_exposed_checks_event();
        self.try_log_enqueue_dropped_events();

        let dropped_events_count = match self.queue.reconcile_batching() {
            QueueReconcileResult::Success => return,
            QueueReconcileResult::LockFailure => {
                log_e!(TAG, "prepare_event_queue_for_flush lock failure");
                return;
            }
            QueueReconcileResult::DroppedEvents(dropped_events_count) => dropped_events_count,
        };

        if dropped_events_count > 0 {
            self.log_dropped_event_warning(dropped_events_count);

            self.ops_stats.log_batching_dropped_events(
                StatsigErr::LogEventError("Dropped events due to event queue limit".to_string()),
                dropped_events_count,
                &self.flush_interval,
                &self.queue,
                flush_type,
            );
        }
    }

    fn try_requeue_failed_batch(
        &self,
        error: &StatsigErr,
        retained: RetainedBatch,
        flush_type: FlushType,
    ) {
        let batch = &retained.batch;
        let is_non_retryable = matches!(
            error,
            StatsigErr::NetworkError(NetworkError::RequestNotRetryable(_, _, _))
        );

        let is_max_retries = batch.attempts > EventLoggerConstants::max_log_event_retries();

        if is_non_retryable || is_max_retries {
            self.drop_events_for_failure(error, retained, flush_type);
            return;
        }

        let dropped_events_count = match self.queue.requeue_retained_batch(retained) {
            QueueReconcileResult::Success => return,
            QueueReconcileResult::DroppedEvents(dropped_events_count) => dropped_events_count,
            QueueReconcileResult::LockFailure => {
                log_e!(TAG, "try_requeue_failed_batch lock failure");
                return;
            }
        };

        if dropped_events_count == 0 {
            return;
        }

        self.log_dropped_event_warning(dropped_events_count);

        self.ops_stats.log_batching_dropped_events(
            StatsigErr::LogEventError(
                "Dropped events due to max pending event batches limit".to_string(),
            ),
            dropped_events_count,
            &self.flush_interval,
            &self.queue,
            flush_type,
        );
    }

    fn drop_events_for_failure(
        &self,
        error: &StatsigErr,
        retained: RetainedBatch,
        flush_type: FlushType,
    ) {
        let batch = &retained.batch;
        let dropped_events_count = batch.events.len() as u64;

        let kind = match flush_type {
            FlushType::ScheduledMaxTime => "Scheduled (Max Time)",
            FlushType::ScheduledFullBatch => "Scheduled (Full Batch)",
            FlushType::Limit => "Limit",
            FlushType::Manual => "Manual",
            FlushType::Shutdown => "Shutdown",
        };

        log_w!(
            TAG,
            "{} flush failed after {} attempt(s). {} Event(s) will be dropped. {}",
            kind,
            batch.attempts,
            dropped_events_count,
            error
        );

        self.ops_stats
            .log_event_request_failure(dropped_events_count, flush_type);
    }

    fn try_add_non_exposed_checks_event(&self) {
        // Drain by atomically swapping each counter to 0 and collecting the
        // non-zero counts. Unlike clearing the whole map, swap(0) is atomic
        // per counter: an increment racing this drain either lands before the
        // swap (counted now) or after it (left on the counter, rolled into the
        // next flush) - the increment/drain race itself never loses a count.
        // (End-to-end delivery is still best-effort: once swapped out, the
        // counts live only in the event below, so a failed/dropped queue add
        // can lose that drained batch - same as any other event.) Keys are
        // retained (cheap, bounded by gate count) so hot gates keep hitting the
        // lock-free fast path in increment.
        let mut checks: HashMap<String, u64> = HashMap::new();
        for entry in self.non_exposed_checks.iter() {
            let count = entry.value().swap(0, Ordering::Relaxed);
            if count > 0 {
                checks.insert(entry.key().clone(), count);
            }
        }

        if checks.is_empty() {
            return;
        }

        self.add_pending_event(
            QueuedEvent::Passthrough(StatsigEventInternal::new_non_exposed_checks_event(checks)),
            AdapterMetadata::default(),
        );
    }

    fn try_log_enqueue_dropped_events(&self) {
        let dropped_events_count = self.enqueue_dropped_events_count.swap(0, Ordering::Relaxed);
        if dropped_events_count == 0 {
            return;
        }

        self.log_dropped_event_warning(dropped_events_count);

        self.ops_stats.log_batching_dropped_events(
            StatsigErr::LogEventError(
                "Dropped events due to max pending event batches limit".to_string(),
            ),
            dropped_events_count,
            &self.flush_interval,
            &self.queue,
            FlushType::Limit,
        );
    }

    fn log_dropped_event_warning(&self, dropped_events_count: u64) {
        let approximate_pending_events_count = self.queue.approximate_pending_events_count();
        log_w!(
            TAG,
            "Too many events. Dropped {}. Approx pending events {}. Max pending batches {}. Max queue size {}",
            dropped_events_count,
            approximate_pending_events_count,
            self.queue.max_pending_batches,
            self.queue.batch_size
        );
    }
}

#[cfg(test)]
mod two_queue_tests {
    use super::*;
    use crate::event_logging::event_queue::queued_passthrough::{
        EnqueueDiagnosticOp, EnqueuePassthroughOp,
    };
    struct AcceptHttp;
    #[async_trait::async_trait]
    impl EventLoggingAdapter for AcceptHttp {
        async fn start(&self, _: &Arc<StatsigRuntime>) -> Result<(), StatsigErr> {
            Ok(())
        }
        async fn log_events(
            &self,
            _: crate::log_event_payload::LogEventRequest,
        ) -> Result<bool, StatsigErr> {
            Ok(true)
        }
        async fn shutdown(&self) -> Result<(), StatsigErr> {
            Ok(())
        }
        fn should_schedule_background_flush(&self) -> bool {
            false
        }
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn repeated_empty_observed_flushes_do_not_retain_finished_runtime_handles() {
        let runtime = StatsigRuntime::get_runtime();
        let options = Arc::new(StatsigOptions::default());
        let transport: Arc<dyn EventLoggingAdapter> = Arc::new(AcceptHttp);
        let logger = EventLogger::new(
            "secret-empty-http-helper-test",
            &options,
            &transport,
            &runtime,
        );
        let baseline = runtime.get_num_active_tasks();
        for _ in 0..500 {
            logger.flush_observed_http(&runtime).await.unwrap();
        }
        let deadline = std::time::Instant::now() + Duration::from_millis(200);
        while runtime.get_num_active_tasks() > baseline && std::time::Instant::now() < deadline {
            tokio::task::yield_now().await;
        }
        assert_eq!(runtime.get_num_active_tasks(), baseline);
        assert_eq!(logger.delivery_queue_stats()["http"]["attempts"], 0);
        logger.force_shutdown();
        runtime.shutdown();
    }

    #[tokio::test]
    async fn later_flush_drains_its_events_after_a_prior_flush_fails() {
        let runtime = StatsigRuntime::get_runtime();
        let transport: Arc<dyn EventLoggingAdapter> = Arc::new(AcceptHttp);
        let logger = EventLogger::new(
            "secret-overlapping-failed-flush",
            &Arc::new(StatsigOptions::default()),
            &transport,
            &runtime,
        );
        let prior = Arc::new(ObservedHttpFlush::default());
        *logger.observed_http_flush.load().job.lock() = Some(prior.clone());
        logger.enqueue(EnqueueDiagnosticOp {
            event: StatsigEventInternal::new_diagnostic_event(Default::default()),
        });
        let later = logger.flush_observed_http(&runtime);
        tokio::pin!(later);
        assert!(futures::poll!(&mut later).is_pending());
        prior.complete(false);
        assert!(later.await.is_err());
        assert_eq!(logger.delivery_queue_stats()["diagnostics"]["accepted"], 1);
        logger.force_shutdown();
        runtime.shutdown();
    }

    #[tokio::test]
    async fn fork_discard_resets_http_acceptance_with_queue_budget_generation() {
        let runtime = StatsigRuntime::get_runtime();
        let options = Arc::new(StatsigOptions::default());
        let transport: Arc<dyn EventLoggingAdapter> = Arc::new(AcceptHttp);
        let logger = EventLogger::new("secret-fork-counter-test", &options, &transport, &runtime);
        let standard = || EnqueuePassthroughOp {
            event: StatsigEventInternal::new_custom_event(
                crate::user::StatsigUserLoggable::null(),
                "normal".into(),
                None,
                None,
            ),
        };
        logger.enqueue(standard());
        logger.enqueue(EnqueueDiagnosticOp {
            event: StatsigEventInternal::new_diagnostic_event(Default::default()),
        });
        logger.flush_all_pending_events(&runtime).await.unwrap();
        assert_eq!(logger.delivery_queue_stats()["standard"]["accepted"], 1);
        assert_eq!(logger.delivery_queue_stats()["diagnostics"]["accepted"], 1);
        logger.enqueue(standard());
        logger.discard_inherited_events_after_fork();
        let reset = logger.delivery_queue_stats();
        for lane in ["standard", "diagnostics"] {
            assert_eq!(reset[lane]["accepted"], 0);
            assert_eq!(reset[lane]["admitted"], 0);
            assert_eq!(reset[lane]["retainedCount"], 0);
        }
        logger.enqueue(standard());
        let child = logger.delivery_queue_stats();
        assert_eq!(child["standard"]["admitted"], 1);
        assert_eq!(child["standard"]["accepted"], 0);
        logger.force_shutdown();
        runtime.shutdown();
    }
}
