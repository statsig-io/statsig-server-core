use crate::console_capture::console_capture_handler::ConsoleCaptureHandler;
use crate::console_capture::console_capture_instances::{
    ConsoleCaptureInstance, CONSOLE_CAPTURE_REGISTRY,
};
use crate::console_capture::console_log_line_levels::StatsigLogLineLevel;
use crate::data_store_interface::{get_data_store_key, DataStoreTrait, RequestPath};
use crate::data_store_lifecycle::{DataStorePollingTask, SharedDataStore};
use crate::evaluation::cmab_evaluator::{get_cmab_ranked_list, CMABRankedGroup};
use crate::evaluation::country_lookup::CountryLookup;
use crate::evaluation::dynamic_value::DynamicValue;
use crate::evaluation::evaluation_details::EvaluationDetails;
use crate::evaluation::evaluation_types::GateEvaluation;
use crate::evaluation::evaluator::{Evaluator, Recognition, SpecType};
use crate::evaluation::evaluator_context::{EvaluatorContext, IdListResolution};
use crate::evaluation::evaluator_result::{
    result_to_dynamic_config_eval, result_to_experiment_eval, result_to_gate_eval,
    result_to_layer_eval, EvaluatorResult,
};
use crate::evaluation::user_agent_parsing::{ParsedUserAgentValue, UserAgentParser};
use crate::event_logging::event_logger::{EventLogger, ExposureTrigger};
use crate::event_logging::event_queue::queued_config_expo::EnqueueConfigExpoOp;
use crate::event_logging::event_queue::queued_experiment_expo::EnqueueExperimentExpoOp;
use crate::event_logging::event_queue::queued_expo::EnqueueExposureOp;
use crate::event_logging::event_queue::queued_gate_expo::EnqueueGateExpoOp;
use crate::event_logging::event_queue::queued_layer_param_expo::EnqueueLayerParamExpoOp;
use crate::event_logging::event_queue::queued_passthrough::EnqueuePassthroughOp;
use crate::event_logging::statsig_event_internal::StatsigEventInternal;
use crate::event_logging_adapter::EventLoggingAdapter;
use crate::event_logging_adapter::StatsigHttpEventLoggingAdapter;
use crate::exposure_delivery::ExposureAdapter;
use crate::gcir::gcir_formatter::GCIRFormatter;
use crate::gcir::target_app_id_utils::select_app_id_for_gcir;
use crate::hashing::HashUtil;
use crate::id_lists_adapter::StatsigDataStoreIdListsAdapter;
use crate::initialize_evaluations_response::InitializeEvaluationsResponse;
use crate::initialize_response::InitializeResponse;
use crate::initialize_v2_response::InitializeV2Response;
use crate::interned_string::InternedString;
use crate::observability::console_capture_observer::ConsoleCaptureObserver;
use crate::observability::diagnostics_observer::DiagnosticsObserver;
use crate::observability::observability_client_adapter::{MetricType, ObservabilityEvent};
use crate::observability::ops_stats::{OpsStatsForInstance, OPS_STATS};
use crate::observability::sdk_errors_observer::{ErrorBoundaryEvent, SDKErrorsObserver};
use crate::output_logger::{initialize_output_logger, shutdown_output_logger};
use crate::persistent_storage::persistent_values_manager::{
    PersistentValuesManager, StickyRuleFilter,
};
use crate::sdk_diagnostics::api_call_diagnostics::{ApiCallDiagnostics, InternalCallScope};
use crate::sdk_diagnostics::diagnostics::{ContextType, Diagnostics};
use crate::sdk_diagnostics::marker::{ActionType, KeyType, Marker};
use crate::sdk_event_emitter::SdkEventEmitter;
use crate::spec_store::{SpecStore, SpecStoreData};
use crate::specs_adapter::{StatsigCustomizedSpecsAdapter, StatsigHttpSpecsAdapter};
use crate::specs_response::param_store_types::Parameter;
use crate::specs_response::spec_types::Rule;
use crate::specs_response::specs_hash_map::SpecPointer;
use crate::statsig_err::StatsigErr;
use crate::statsig_global::{current_pid, current_runtime_epoch, StatsigGlobal};
use crate::statsig_metadata::StatsigMetadata;
use crate::statsig_options::StatsigOptions;
use crate::statsig_runtime::StatsigRuntime;
use crate::statsig_type_factories::{
    make_dynamic_config, make_experiment, make_feature_gate, make_layer,
};
use crate::statsig_types::{
    DynamicConfig, Experiment, ExperimentGroup, ExperimentGroupsResult, FeatureGate, Layer,
    ParameterStore,
};
#[cfg(feature = "ffi-support")]
use crate::statsig_types_raw::{DynamicConfigRaw, ExperimentRaw, FeatureGateRaw, LayerRaw};
use crate::user::StatsigUserInternal;
use crate::utils::get_loggable_sdk_key;
use crate::{
    dyn_value, log_d, log_e, log_w, read_lock_or_else, ClientInitResponseOptions,
    GCIRResponseFormat, IdListsAdapter, InitializeDetails, ObservabilityClient,
    OpsStatsEventObserver, OverrideAdapter, SpecsAdapter, SpecsInfo, SpecsSource,
    SpecsUpdateListener, StatsigHttpIdListsAdapter, StatsigLocalOverrideAdapter, StatsigUser,
};
use crate::{
    log_error_to_statsig_and_console,
    statsig_core_api_options::{
        DynamicConfigEvaluationOptions, ExperimentEvaluationOptions, FeatureGateEvaluationOptions,
        LayerEvaluationOptions, ParameterStoreEvaluationOptions,
    },
};
use chrono::Utc;
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::json;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Weak};
use std::time::{Duration, Instant};
use tokio::time::sleep;

const TAG: &str = stringify!(Statsig);
const ERROR_SDK_KEY: &str = "__STATSIG_ERROR_SDK_KEY__";
const INIT_IP_TAG: &str = "INIT_COUNTRY_LOOKUP";
const INIT_UA_TAG: &str = "INIT_UA";
const NO_BACKGROUND_TASKS_RESTART_EPOCH: u64 = u64::MAX;
const EVENT_QUEUE_OWNERSHIP_TRANSITIONING: u32 = 0;
// Celery terminates worker-process-init handlers that block for roughly four
// seconds. Keep explicit post-fork recovery inside that startup budget.
const POST_FORK_RESTART_TIMEOUT: Duration = Duration::from_secs(3);
/// The longest shutdown waits for diagnostics to take in queued api_call
/// markers; never more than half of the caller's shutdown timeout.
const API_CALL_MARKERS_SEND_TIMEOUT: Duration = Duration::from_millis(500);

struct BackgroundTasksRestartGuard {
    restarting_epoch: Arc<AtomicU64>,
    claimed_epoch: u64,
}

struct BackgroundTaskEpochs {
    event_logger: AtomicU64,
    ops_stats: AtomicU64,
    id_lists: AtomicU64,
    specs: AtomicU64,
    scheduling: DataStorePollingTask,
}

impl BackgroundTaskEpochs {
    fn new(current_epoch: u64) -> Self {
        Self {
            event_logger: AtomicU64::new(current_epoch),
            ops_stats: AtomicU64::new(current_epoch),
            id_lists: AtomicU64::new(NO_BACKGROUND_TASKS_RESTART_EPOCH),
            specs: AtomicU64::new(NO_BACKGROUND_TASKS_RESTART_EPOCH),
            scheduling: DataStorePollingTask::new(),
        }
    }

    fn reset(&self) {
        self.event_logger
            .store(NO_BACKGROUND_TASKS_RESTART_EPOCH, Ordering::SeqCst);
        self.ops_stats
            .store(NO_BACKGROUND_TASKS_RESTART_EPOCH, Ordering::SeqCst);
        self.id_lists
            .store(NO_BACKGROUND_TASKS_RESTART_EPOCH, Ordering::SeqCst);
        self.specs
            .store(NO_BACKGROUND_TASKS_RESTART_EPOCH, Ordering::SeqCst);
    }
}

impl Drop for BackgroundTasksRestartGuard {
    fn drop(&mut self) {
        // A recovery cancelled by a runtime reset must release its claim, but
        // it must not clear a newer runtime generation's replacement claim.
        let _ = self.restarting_epoch.compare_exchange(
            self.claimed_epoch,
            NO_BACKGROUND_TASKS_RESTART_EPOCH,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }
}

#[cfg(test)]
mod background_tasks_restart_guard_tests {
    use super::{BackgroundTasksRestartGuard, NO_BACKGROUND_TASKS_RESTART_EPOCH};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    #[test]
    fn drop_releases_its_epoch_claim() {
        let restarting_epoch = Arc::new(AtomicU64::new(7));

        drop(BackgroundTasksRestartGuard {
            restarting_epoch: restarting_epoch.clone(),
            claimed_epoch: 7,
        });

        assert_eq!(
            restarting_epoch.load(Ordering::SeqCst),
            NO_BACKGROUND_TASKS_RESTART_EPOCH
        );
    }

    #[test]
    fn stale_drop_preserves_a_newer_epoch_claim() {
        let restarting_epoch = Arc::new(AtomicU64::new(8));

        drop(BackgroundTasksRestartGuard {
            restarting_epoch: restarting_epoch.clone(),
            claimed_epoch: 7,
        });

        assert_eq!(restarting_epoch.load(Ordering::SeqCst), 8);
    }
}

lazy_static::lazy_static! {
    static ref SHARED_INSTANCE: Mutex<Option<Arc<Statsig>>> = Mutex::new(None);
}

pub struct Statsig {
    pub statsig_runtime: Arc<StatsigRuntime>,
    pub options: Arc<StatsigOptions>,
    pub event_emitter: Arc<SdkEventEmitter>,

    sdk_key: String,
    event_logger: Arc<EventLogger>,
    specs_adapter: SpecsAdapterHousing,
    event_logging_adapter: Arc<dyn EventLoggingAdapter>,
    id_lists_adapter: IdListsAdapterHousing,
    shared_data_store: Option<Arc<SharedDataStore>>,
    override_adapter: Option<Arc<dyn OverrideAdapter>>,
    spec_store: Arc<SpecStore>,
    hashing: Arc<HashUtil>,
    statsig_environment: Option<HashMap<String, DynamicValue>>,
    // [S2SDK-140] Read on every rule evaluation but written at most once
    // (from set_default_environment_from_server). A Mutex here serialized all
    // concurrent evaluations; ArcSwapOption makes reads lock-free.
    fallback_environment: arc_swap::ArcSwapOption<HashMap<String, DynamicValue>>,
    ops_stats: Arc<OpsStatsForInstance>,
    diagnostics: Arc<Diagnostics>,
    api_call_diagnostics: Arc<ApiCallDiagnostics>,
    console_capture: Arc<ConsoleCaptureInstance>,
    error_observer: Arc<dyn OpsStatsEventObserver>,
    diagnostics_observer: Arc<dyn OpsStatsEventObserver>,
    console_capture_observer: Arc<dyn OpsStatsEventObserver>,
    /// PID that started the background loops, or 0 if none have started.
    /// A forked child inherits this value but not the worker threads.
    background_tasks_started_pid: Arc<AtomicU32>,
    /// Statsig-owned runtime generation used because Tokio exposes no runtime
    /// identity. It detects parent-side resets, where the PID does not change.
    background_tasks_started_epoch: Arc<AtomicU64>,
    /// Runtime epoch currently restarting background loops. Using the epoch as
    /// the claim lets a newer runtime replace a recovery future it cancelled.
    background_tasks_restarting_epoch: Arc<AtomicU64>,
    /// Per-component runtime generations prevent partial recovery retries from
    /// spawning duplicate loops that already restarted successfully.
    background_task_epochs: Arc<BackgroundTaskEpochs>,
    /// Process that owns the in-memory event queue. A child must discard the
    /// parent's copied events exactly once before any child operation proceeds.
    event_queue_owner_pid: AtomicU32,
    /// Prevents fork recovery from restarting an explicitly shut-down instance.
    has_been_shutdown: Arc<AtomicBool>,
    persistent_values_manager: Option<Arc<PersistentValuesManager>>,
    initialize_details: Mutex<InitializeDetails>,
}

pub struct StatsigContext {
    pub sdk_key: String,
    pub options: Arc<StatsigOptions>,
    pub local_override_adapter: Option<Arc<dyn OverrideAdapter>>,
    pub error_observer: Arc<dyn OpsStatsEventObserver>,
    pub diagnostics_observer: Arc<dyn OpsStatsEventObserver>,
    pub console_capture_observer: Arc<dyn OpsStatsEventObserver>,
    pub spec_store: Arc<SpecStore>,
    pub console_capture: Arc<ConsoleCaptureInstance>,
}

impl Drop for Statsig {
    fn drop(&mut self) {
        self.event_logger.force_shutdown();

        if let Some(adapter) = &self.id_lists_adapter.as_default_adapter {
            adapter.force_shutdown();
        }
        if let Some(adapter) = &self.id_lists_adapter.as_data_store_adapter {
            adapter.force_shutdown();
        }

        if let Some(adapter) = &self.specs_adapter.as_default_adapter {
            adapter.force_shutdown();
        }

        shutdown_output_logger();

        log_d!(TAG, "Statsig instance dropped");
    }
}

/// Configures a client before initialization. Options and delivery can be set in either order.
#[must_use]
pub struct StatsigBuilder {
    sdk_key: String,
    options: Option<Arc<StatsigOptions>>,
    exposure_adapter: Option<Arc<dyn ExposureAdapter>>,
}

impl StatsigBuilder {
    /// Sets the SDK options without changing the delivery adapter.
    pub fn options(mut self, options: impl Into<Arc<StatsigOptions>>) -> Self {
        self.options = Some(options.into());
        self
    }

    /// Routes exposures and custom events to the adapter. Diagnostics retain their normal route.
    pub fn exposure_adapter(mut self, adapter: Arc<dyn ExposureAdapter>) -> Self {
        self.exposure_adapter = Some(adapter);
        self
    }

    /// Creates the client. Call [`Statsig::initialize`] before evaluating.
    #[must_use]
    pub fn build(self) -> Statsig {
        Statsig::from_builder(self)
    }
}

impl Statsig {
    /// Starts building a client with default HTTP delivery.
    pub fn builder(sdk_key: impl Into<String>) -> StatsigBuilder {
        StatsigBuilder {
            sdk_key: sdk_key.into(),
            options: None,
            exposure_adapter: None,
        }
    }

    pub fn new(sdk_key: &str, options: Option<Arc<StatsigOptions>>) -> Self {
        StatsigBuilder {
            options,
            ..Self::builder(sdk_key)
        }
        .build()
    }

    fn from_builder(builder: StatsigBuilder) -> Self {
        let sdk_key = builder.sdk_key.as_str();
        let options = builder.options;
        let statsig_runtime = StatsigRuntime::get_runtime();
        let options = options.map(|o| o.validate_and_fix()).unwrap_or_default();
        let (options, shared_data_store) = if let Some(data_store) = &options.data_store {
            let shared = Arc::new(SharedDataStore::new(data_store.clone()));
            let mut options = (*options).clone();
            options.data_store = Some(shared.clone());
            (Arc::new(options), Some(shared))
        } else {
            (options, None)
        };

        initialize_output_logger(
            &options.output_log_level,
            options.output_logger_provider.clone(),
        );

        let hashing = Arc::new(HashUtil::new());

        let data_store_key =
            get_data_store_key(RequestPath::RulesetsV2, sdk_key, &hashing, &options);

        let specs_adapter = initialize_specs_adapter(sdk_key, &data_store_key, &options);
        let id_lists_adapter = initialize_id_lists_adapter(sdk_key, hashing.clone(), &options);
        let event_logging_adapter = initialize_event_logging_adapter(sdk_key, &options);
        let override_adapter = match options.override_adapter.as_ref() {
            Some(adapter) => Some(Arc::clone(adapter)),
            None => Some(Arc::new(StatsigLocalOverrideAdapter::new()) as Arc<dyn OverrideAdapter>),
        };

        let event_logger = EventLogger::new_internal(
            sdk_key,
            &options,
            &event_logging_adapter,
            &statsig_runtime,
            builder.exposure_adapter,
        );

        let diagnostics = Arc::new(Diagnostics::new(event_logger.clone(), sdk_key));
        let api_call_diagnostics = diagnostics.api_call_diagnostics();
        let diagnostics_observer: Arc<dyn OpsStatsEventObserver> =
            Arc::new(DiagnosticsObserver::new(diagnostics.clone()));
        let error_observer: Arc<dyn OpsStatsEventObserver> =
            Arc::new(SDKErrorsObserver::new(sdk_key, &options));
        let console_capture = Arc::new(ConsoleCaptureHandler::new(event_logger.clone()));
        let console_capture_observer: Arc<dyn OpsStatsEventObserver> =
            Arc::new(ConsoleCaptureObserver::new(console_capture));

        let ops_stats = setup_ops_stats(
            sdk_key,
            statsig_runtime.clone(),
            &error_observer,
            &diagnostics_observer,
            &console_capture_observer,
            &options.observability_client,
        );

        let event_emitter = Arc::new(SdkEventEmitter::default());

        let spec_store = Arc::new(SpecStore::new(
            sdk_key,
            data_store_key,
            statsig_runtime.clone(),
            event_emitter.clone(),
            Some(&options),
        ));

        let environment = options
            .environment
            .as_ref()
            .map(|env| HashMap::from([("tier".into(), dyn_value!(env.as_str()))]));

        let persistent_values_manager = options.persistent_storage.clone().map(|storage| {
            Arc::new(PersistentValuesManager {
                persistent_storage: storage,
            })
        });

        StatsigMetadata::update_service_name(options.service_name.clone());

        let console_capture =
            CONSOLE_CAPTURE_REGISTRY.get_for_instance(sdk_key, &options, &environment);

        Statsig {
            sdk_key: builder.sdk_key,
            options,
            shared_data_store,
            hashing,
            statsig_environment: environment,
            fallback_environment: arc_swap::ArcSwapOption::const_empty(),
            override_adapter,
            spec_store,
            specs_adapter,
            event_logging_adapter,
            event_logger,
            id_lists_adapter,
            statsig_runtime,
            ops_stats,
            diagnostics,
            api_call_diagnostics,
            console_capture,
            error_observer,
            diagnostics_observer,
            console_capture_observer,
            background_tasks_started_pid: Arc::new(AtomicU32::new(0)),
            background_tasks_started_epoch: Arc::new(AtomicU64::new(u64::MAX)),
            background_tasks_restarting_epoch: Arc::new(AtomicU64::new(
                NO_BACKGROUND_TASKS_RESTART_EPOCH,
            )),
            background_task_epochs: Arc::new(BackgroundTaskEpochs::new(current_runtime_epoch())),
            event_queue_owner_pid: AtomicU32::new(current_pid()),
            has_been_shutdown: Arc::new(AtomicBool::new(false)),
            persistent_values_manager,
            initialize_details: Mutex::new(InitializeDetails::default()),
            event_emitter,
        }
    }

    /// Initializes the Statsig client and returns an error if initialization fails.
    ///
    /// This method performs the client initialization and returns `Ok(())` if successful.
    /// If the initialization completes with failure details, it returns a [`StatsigErr`]
    /// describing the failure.
    ///
    /// For detailed information about the initialization process—regardless of success or failure—
    /// use [`initialize_with_details`] instead.
    ///
    /// # Errors
    ///
    /// Returns a [`StatsigErr`] if the client fails to initialize successfully.
    pub async fn initialize(&self) -> Result<(), StatsigErr> {
        let details = self.initialize_with_details().await?;

        if let Some(failure_details) = details.failure_details {
            Err(failure_details
                .error
                .unwrap_or(StatsigErr::InitializationError(failure_details.reason)))
        } else {
            Ok(())
        }
    }

    /// Initializes the Statsig client and returns detailed information about the process.
    ///
    /// This method returns a [`InitializeDetails`] struct, which includes metadata such as
    /// the success status, initialization source, and any failure details. Even if initialization
    /// fails, this method does not return an error; instead, the `init_success` field will be `false`
    /// and `failure_details` may be populated.
    ///
    /// # Returns
    ///
    /// Returns a [`InitializeDetails`] struct, which includes metadata such as
    /// the success status, initialization source, and any failure details.
    pub async fn initialize_with_details(&self) -> Result<InitializeDetails, StatsigErr> {
        self.ops_stats.add_marker(
            Marker::new(KeyType::Overall, ActionType::Start, None),
            ContextType::Initialize,
        );

        let init_details = if let Some(timeout_ms) = self.options.init_timeout_ms {
            self.apply_timeout_to_init(timeout_ms).await
        } else {
            self.initialize_impl_with_details().await
        };
        self.log_init_details(&init_details);
        if let Ok(details) = &init_details {
            match self.initialize_details.try_lock_for(Duration::from_secs(5)) {
                Some(mut curr_init_details) => {
                    *curr_init_details = details.clone();
                }
                None => {
                    log_e!(TAG, "Failed to lock initialize_details");
                }
            }
        }
        init_details
    }

    pub fn get_initialize_details(&self) -> InitializeDetails {
        match self.initialize_details.try_lock_for(Duration::from_secs(5)) {
            Some(details) => details.clone(),
            None => InitializeDetails::from_error(
                "Failed to lock initialize_details",
                Some(StatsigErr::LockFailure(
                    "Failed to lock initialize_details".to_string(),
                )),
            ),
        }
    }

    pub fn is_initialized(&self) -> bool {
        match self.initialize_details.try_lock_for(Duration::from_secs(5)) {
            Some(details) => details.init_success,
            None => false,
        }
    }

    pub async fn shutdown(&self) -> Result<(), StatsigErr> {
        self.shutdown_with_timeout(Duration::from_secs(3)).await
    }

    pub async fn shutdown_with_timeout(&self, timeout: Duration) -> Result<(), StatsigErr> {
        let _shutdown_guard = self
            .background_task_epochs
            .scheduling
            .close_for_shutdown(|| {
                self.has_been_shutdown.store(true, Ordering::SeqCst);
            });
        self.prepare_event_queue_for_current_process();
        log_d!(
            TAG,
            "Shutting down Statsig with timeout {}ms",
            timeout.as_millis()
        );

        self.seal_exposure_delivery();
        let start = Instant::now();
        let shutdown_result = tokio::select! {
            () = tokio::time::sleep(timeout) => {
                log_w!(TAG, "Statsig shutdown timed out. {}", start.elapsed().as_millis());
                Err(StatsigErr::ShutdownFailure(
                    "Shutdown timed out".to_string()
                ))
            }
            sub_result = async {
                // A sampled api_call window is otherwise only sent when the next one
                // starts. Inside the timed block, so it counts against the caller's timeout.
                self.send_api_call_markers_for_shutdown(timeout).await;
                self.background_task_epochs.scheduling.stop_and_wait().await;
                let id_list_shutdown: Pin<Box<_>> = if let Some(adapter) = &self.id_lists_adapter.inner {
                    adapter.shutdown(timeout)
                } else {
                    Box::pin(async { Ok(()) })
                };

                shutdown_output_logger();

                // A sibling error must not drop an in-flight ID-list drain before
                // shutting down the shared backend. Preserve errors after all finish.
                let (id_lists, events, specs, _) = tokio::join!(
                    id_list_shutdown,
                    self.event_logger.shutdown(&self.statsig_runtime),
                    self.specs_adapter.inner.shutdown(timeout, &self.statsig_runtime),
                    self.flush_exposures(timeout),
                );
                let adapters = id_lists.and(events).and(specs);
                let data_store = match &self.shared_data_store {
                    Some(data_store) => data_store.shutdown().await,
                    None => Ok(()),
                };
                adapters.and(data_store)
            } => {
                match sub_result {
                    Ok(_) => {
                        log_d!(TAG, "All Statsig tasks shutdown successfully");
                        Ok(())
                    }
                    Err(e) => {
                        log_w!(TAG, "Error during shutdown: {:?}", e);
                        Err(e)
                    }
                }
            }
        };

        if let Some(route) = &self.event_logger.exposure_delivery {
            route.close();
        }
        self.has_been_shutdown.store(true, Ordering::SeqCst);
        self.statsig_runtime.shutdown();
        self.background_tasks_started_pid.store(0, Ordering::SeqCst);
        self.background_tasks_started_epoch
            .store(u64::MAX, Ordering::SeqCst);
        self.background_tasks_restarting_epoch
            .store(NO_BACKGROUND_TASKS_RESTART_EPOCH, Ordering::SeqCst);
        self.background_task_epochs.reset();
        shutdown_result
    }

    pub fn get_context(&self) -> StatsigContext {
        StatsigContext {
            sdk_key: self.sdk_key.clone(),
            options: self.options.clone(),
            local_override_adapter: self.override_adapter.clone(),
            error_observer: self.error_observer.clone(),
            diagnostics_observer: self.diagnostics_observer.clone(),
            console_capture_observer: self.console_capture_observer.clone(),
            spec_store: self.spec_store.clone(),
            console_capture: self.console_capture.clone(),
        }
    }
}

// ------------------------------------------------------------------------------- [ Shared Instance ]

impl Statsig {
    pub fn shared() -> Arc<Statsig> {
        let lock = match SHARED_INSTANCE.try_lock_for(Duration::from_secs(5)) {
            Some(lock) => lock,
            None => {
                log_e!(
                    TAG,
                    "Statsig::shared() mutex error: Failed to lock SHARED_INSTANCE"
                );
                return Arc::new(Statsig::new(ERROR_SDK_KEY, None));
            }
        };

        match lock.as_ref() {
            Some(statsig) => statsig.clone(),
            None => {
                log_e!(
                    TAG,
                    "Statsig::shared() called, but no instance has been set with Statsig::new_shared(...)"
                );
                Arc::new(Statsig::new(ERROR_SDK_KEY, None))
            }
        }
    }

    pub fn new_shared(
        sdk_key: &str,
        options: Option<Arc<StatsigOptions>>,
    ) -> Result<Arc<Statsig>, StatsigErr> {
        match SHARED_INSTANCE.try_lock_for(Duration::from_secs(5)) {
            Some(mut lock) => {
                if lock.is_some() {
                    let message = "Statsig shared instance already exists. Call Statsig::remove_shared() before creating a new instance.";
                    log_e!(TAG, "{}", message);
                    return Err(StatsigErr::SharedInstanceFailure(message.to_string()));
                }

                let statsig = Arc::new(Statsig::new(sdk_key, options));
                *lock = Some(statsig.clone());
                Ok(statsig)
            }
            None => {
                let message = "Statsig::new_shared() mutex error: Failed to lock SHARED_INSTANCE";
                log_e!(TAG, "{}", message);
                Err(StatsigErr::SharedInstanceFailure(message.to_string()))
            }
        }
    }

    pub fn remove_shared() {
        match SHARED_INSTANCE.try_lock_for(Duration::from_secs(5)) {
            Some(mut lock) => {
                *lock = None;
            }
            None => {
                log_e!(
                    TAG,
                    "Statsig::remove_shared() mutex error: Failed to lock SHARED_INSTANCE"
                );
            }
        }
    }

    pub fn has_shared_instance() -> bool {
        match SHARED_INSTANCE.try_lock_for(Duration::from_secs(5)) {
            Some(lock) => lock.is_some(),
            None => false,
        }
    }
}

// ------------------------------------------------------------------------------- [ Client Init Response ]

impl Statsig {
    pub fn get_client_init_response(&self, user: &StatsigUser) -> InitializeResponse {
        self.get_client_init_response_with_options(user, &ClientInitResponseOptions::default())
    }

    pub fn get_client_init_response_with_options(
        &self,
        user: &StatsigUser,
        options: &ClientInitResponseOptions,
    ) -> InitializeResponse {
        let api_call = self.start_api_call(KeyType::GetClientInitializeResponse, "");
        let (response, generated) = self.generate_client_init_response(user, options);
        self.end_api_call_with_success(api_call, generated);
        response
    }

    pub fn get_client_init_response_as_string(&self, user: &StatsigUser) -> String {
        // Serialization is part of this call's latency, so the marker ends after it.
        let api_call = self.start_api_call(KeyType::GetClientInitializeResponse, "");
        let (response, generated) =
            self.generate_client_init_response(user, &ClientInitResponseOptions::default());
        let serialized = serde_json::to_string(&response);
        self.end_api_call_with_success(api_call, generated && serialized.is_ok());
        serialized.unwrap_or_default()
    }

    /// Returns the response and whether it was generated (false means a blank fallback).
    fn generate_client_init_response(
        &self,
        user: &StatsigUser,
        options: &ClientInitResponseOptions,
    ) -> (InitializeResponse, bool) {
        let user_internal = self.internalize_user(user);

        let data = read_lock_or_else!(self.spec_store.data, {
            log_error_to_statsig_and_console!(
                &self.ops_stats,
                TAG,
                StatsigErr::LockFailure(
                    "Failed to acquire read lock for spec store data".to_string()
                )
            );
            return (InitializeResponse::blank(user_internal), false);
        });

        let app_id = select_app_id_for_gcir(options, &data.values, &self.hashing);
        let mut context =
            self.create_gcir_eval_context(&user_internal, &data, options, app_id.as_ref());

        match GCIRFormatter::generate_v1_format(&mut context, options) {
            Ok(response) => (response, true),
            Err(e) => {
                log_error_to_statsig_and_console!(
                    &self.ops_stats,
                    TAG,
                    StatsigErr::GCIRError(e.to_string())
                );
                (InitializeResponse::blank(user_internal), false)
            }
        }
    }

    pub fn get_client_init_response_with_options_as_string(
        &self,
        user: &StatsigUser,
        options: &ClientInitResponseOptions,
    ) -> String {
        let api_call = self.start_api_call(KeyType::GetClientInitializeResponse, "");
        let user_internal = self.internalize_user(user);

        let data = read_lock_or_else!(self.spec_store.data, {
            log_error_to_statsig_and_console!(
                &self.ops_stats,
                TAG,
                StatsigErr::LockFailure(
                    "Failed to acquire read lock for spec store data".to_string()
                )
            );
            self.end_api_call_with_success(api_call, false);
            return String::new();
        });

        let app_id = select_app_id_for_gcir(options, &data.values, &self.hashing);
        let mut context =
            self.create_gcir_eval_context(&user_internal, &data, options, app_id.as_ref());

        match options.response_format {
            Some(GCIRResponseFormat::InitializeWithSecondaryExposureMapping) => self
                .stringify_gcir_response(
                    GCIRFormatter::generate_v2_format(&mut context, options),
                    || InitializeEvaluationsResponse::blank(user_internal),
                    api_call,
                ),
            Some(GCIRResponseFormat::InitializeV2) => self.stringify_gcir_response(
                GCIRFormatter::generate_init_v2_format(&mut context, options),
                || InitializeV2Response::blank(user_internal),
                api_call,
            ),
            _ => self.stringify_gcir_response(
                GCIRFormatter::generate_v1_format(&mut context, options),
                || InitializeResponse::blank(user_internal),
                api_call,
            ),
        }
    }
}

// ------------------------------------------------------------------------------- [ API Call Diagnostics ]

/// A recorded evaluation call: pairs its start and end markers.
struct ApiCallMarker {
    key: KeyType,
    config_name: String,
    marker_id: String,
    // calls made while this one is open (e.g. the store lookup inside a
    // parameter getter) are part of it, not separate API calls
    _nested: InternalCallScope,
}

impl Statsig {
    /// Sends the open api_call window, including markers from calls that are
    /// still queued for diagnostics, before the event logger shuts down.
    async fn send_api_call_markers_for_shutdown(&self, shutdown_timeout: Duration) {
        // Nearly always true: no sampled window recorded anything, so there is
        // nothing to wait for and shutdown behaves as if diagnostics were off.
        if !self.api_call_diagnostics.has_unsent_calls() {
            return;
        }
        // Leave at least half of the shutdown budget for flushing events.
        let wait = API_CALL_MARKERS_SEND_TIMEOUT.min(shutdown_timeout / 2);
        let sent = self.ops_stats.request_api_call_markers_send();
        if tokio::time::timeout(wait, sent.notified()).await.is_err() {
            // The diagnostics observer is not running (e.g. background tasks
            // never started), so send whatever has already arrived.
            self.diagnostics.send_api_call_markers();
        }
    }

    /// Calls this instance makes until the scope is dropped are part of the
    /// current call (e.g. a parameter read's gate check) and aren't recorded.
    pub(crate) fn enter_internal_api_call(&self) -> InternalCallScope {
        self.api_call_diagnostics.enter_internal_call()
    }

    /// Adds an api_call start marker if this call falls in a sampled window.
    /// Unsampled calls (nearly all of them) cost one atomic load.
    fn start_api_call(&self, key: KeyType, config_name: &str) -> Option<ApiCallMarker> {
        let marker_id = self.api_call_diagnostics.try_record_call()?;
        // After a fork or runtime reset, the diagnostics listener resubscribes
        // asynchronously during the restart. A start marker sent before then is
        // dropped and its end marker arrives alone, so leave the call unrecorded.
        if !self.background_tasks_running() {
            self.ensure_background_tasks_running();
            return None;
        }
        let call = ApiCallMarker {
            key,
            config_name: config_name.to_string(),
            marker_id,
            _nested: self.api_call_diagnostics.enter_internal_call(),
        };
        self.ops_stats
            .add_marker(call.marker(ActionType::Start), ContextType::ApiCall);
        Some(call)
    }

    fn end_api_call(&self, api_call: Option<ApiCallMarker>, details: Option<&EvaluationDetails>) {
        let Some(call) = api_call else {
            return;
        };
        let success = details.is_none_or(|d| !d.reason.starts_with("Error"));
        let mut marker = call.marker(ActionType::End).with_is_success(success);
        if let Some(details) = details {
            marker = marker.with_eval_details(details.clone());
        }
        self.ops_stats.add_marker(marker, ContextType::ApiCall);
    }

    fn end_api_call_with_success(&self, api_call: Option<ApiCallMarker>, success: bool) {
        let Some(call) = api_call else {
            return;
        };
        self.ops_stats.add_marker(
            call.marker(ActionType::End).with_is_success(success),
            ContextType::ApiCall,
        );
    }
}

impl ApiCallMarker {
    fn marker(&self, action: ActionType) -> Marker {
        let marker = Marker::new(self.key, action, None).with_marker_id(self.marker_id.clone());
        if self.config_name.is_empty() {
            marker
        } else {
            marker.with_config_name(self.config_name.clone())
        }
    }
}

// ------------------------------------------------------------------------------- [ Logging ]

impl Statsig {
    pub fn log_event(
        &self,
        user: &StatsigUser,
        event_name: &str,
        value: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) {
        self.ensure_background_tasks_running();

        let api_call = self.start_api_call(KeyType::LogEvent, event_name);
        let user_internal = self.internalize_user(user);

        self.event_logger.enqueue(EnqueuePassthroughOp {
            event: StatsigEventInternal::new_custom_event(
                user_internal.to_loggable(),
                event_name.to_string(),
                value.map(|v| json!(v)),
                metadata,
            ),
        });
        self.end_api_call(api_call, None);
    }

    pub fn log_event_with_number(
        &self,
        user: &StatsigUser,
        event_name: &str,
        value: Option<f64>,
        metadata: Option<HashMap<String, String>>,
    ) {
        let api_call = self.start_api_call(KeyType::LogEvent, event_name);
        let user_internal = self.internalize_user(user);
        self.event_logger.enqueue(EnqueuePassthroughOp {
            event: StatsigEventInternal::new_custom_event(
                user_internal.to_loggable(),
                event_name.to_string(),
                value.map(|v| json!(v)),
                metadata,
            ),
        });
        self.end_api_call(api_call, None);
    }

    pub fn log_event_with_typed_metadata(
        &self,
        user: &StatsigUser,
        event_name: &str,
        value: Option<String>,
        metadata: Option<HashMap<String, Value>>,
    ) {
        let api_call = self.start_api_call(KeyType::LogEvent, event_name);
        let user_internal = self.internalize_user(user);

        self.event_logger.enqueue(EnqueuePassthroughOp {
            event: StatsigEventInternal::new_custom_event_with_typed_metadata(
                user_internal.to_loggable(),
                event_name.to_string(),
                value.map(|v| json!(v)),
                metadata,
            ),
        });
        self.end_api_call(api_call, None);
    }

    pub fn log_event_with_number_and_typed_metadata(
        &self,
        user: &StatsigUser,
        event_name: &str,
        value: Option<f64>,
        metadata: Option<HashMap<String, Value>>,
    ) {
        let api_call = self.start_api_call(KeyType::LogEvent, event_name);
        let user_internal = self.internalize_user(user);

        self.event_logger.enqueue(EnqueuePassthroughOp {
            event: StatsigEventInternal::new_custom_event_with_typed_metadata(
                user_internal.to_loggable(),
                event_name.to_string(),
                value.map(|v| json!(v)),
                metadata,
            ),
        });
        self.end_api_call(api_call, None);
    }

    pub fn forward_log_line_event(
        &self,
        user: &StatsigUser,
        log_level: StatsigLogLineLevel,
        value: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) {
        let user_internal = self.internalize_user(user);
        self.event_logger.enqueue(EnqueuePassthroughOp {
            event: StatsigEventInternal::new_statsig_log_line_event(
                user_internal.to_loggable(),
                log_level,
                value,
                metadata,
                None,
            ),
        });
    }

    pub fn log_layer_param_exposure_with_layer_json(
        &self,
        layer_json: String,
        parameter_name: String,
    ) {
        let layer = match serde_json::from_str::<Layer>(&layer_json) {
            Ok(layer) => layer,
            Err(e) => {
                log_error_to_statsig_and_console!(
                    self.ops_stats.clone(),
                    TAG,
                    StatsigErr::ShutdownFailure(e.to_string())
                );
                return;
            }
        };

        self.log_layer_param_exposure_with_layer(layer, parameter_name);
    }

    pub fn log_layer_param_exposure_with_layer(&self, layer: Layer, parameter_name: String) {
        self.ensure_background_tasks_running();

        if layer.__disable_exposure {
            self.event_logger.increment_non_exposure_checks(&layer.name);
            return;
        }

        self.event_logger
            .enqueue(EnqueueLayerParamExpoOp::LayerOwned(
                Utc::now().timestamp_millis() as u64,
                Box::new(layer),
                parameter_name,
                ExposureTrigger::Auto,
            ));
    }

    pub async fn flush_events(&self) {
        self.ensure_background_tasks_running();
        let _ = tokio::join!(
            self.event_logger
                .flush_all_pending_events(&self.statsig_runtime),
            self.flush_exposures(Duration::from_secs(3)),
        );
    }
}

// ------------------------------------------------------------------------------- [ Parameter Store ]

impl Statsig {
    pub fn get_string_parameter_from_store(
        &self,
        user: &StatsigUser,
        parameter_store_name: &str,
        parameter_name: &str,
        fallback: Option<String>,
        options: Option<ParameterStoreEvaluationOptions>,
    ) -> Option<String> {
        self.get_parameter_from_store(
            user,
            parameter_store_name,
            parameter_name,
            fallback,
            options,
        )
    }

    pub fn get_boolean_parameter_from_store(
        &self,
        user: &StatsigUser,
        parameter_store_name: &str,
        parameter_name: &str,
        fallback: Option<bool>,
        options: Option<ParameterStoreEvaluationOptions>,
    ) -> Option<bool> {
        self.get_parameter_from_store(
            user,
            parameter_store_name,
            parameter_name,
            fallback,
            options,
        )
    }

    pub fn get_float_parameter_from_store(
        &self,
        user: &StatsigUser,
        parameter_store_name: &str,
        parameter_name: &str,
        fallback: Option<f64>,
        options: Option<ParameterStoreEvaluationOptions>,
    ) -> Option<f64> {
        self.get_parameter_from_store(
            user,
            parameter_store_name,
            parameter_name,
            fallback,
            options,
        )
    }

    pub fn get_integer_parameter_from_store(
        &self,
        user: &StatsigUser,
        parameter_store_name: &str,
        parameter_name: &str,
        fallback: Option<i64>,
        options: Option<ParameterStoreEvaluationOptions>,
    ) -> Option<i64> {
        self.get_parameter_from_store(
            user,
            parameter_store_name,
            parameter_name,
            fallback,
            options,
        )
    }

    pub fn get_array_parameter_from_store(
        &self,
        user: &StatsigUser,
        parameter_store_name: &str,
        parameter_name: &str,
        fallback: Option<Vec<Value>>,
        options: Option<ParameterStoreEvaluationOptions>,
    ) -> Option<Vec<Value>> {
        self.get_parameter_from_store(
            user,
            parameter_store_name,
            parameter_name,
            fallback,
            options,
        )
    }

    pub fn get_object_parameter_from_store(
        &self,
        user: &StatsigUser,
        parameter_store_name: &str,
        parameter_name: &str,
        fallback: Option<HashMap<String, Value>>,
        options: Option<ParameterStoreEvaluationOptions>,
    ) -> Option<HashMap<String, Value>> {
        self.get_parameter_from_store(
            user,
            parameter_store_name,
            parameter_name,
            fallback,
            options,
        )
    }

    pub fn get_parameter_from_store<T: DeserializeOwned>(
        &self,
        user: &StatsigUser,
        parameter_store_name: &str,
        parameter_name: &str,
        fallback: Option<T>,
        options: Option<ParameterStoreEvaluationOptions>,
    ) -> Option<T> {
        let api_call = self.start_api_call(KeyType::GetParameterStore, parameter_store_name);
        let store = self.get_parameter_store_with_user_and_options(
            Some(user),
            parameter_store_name,
            options.unwrap_or_default(),
        );
        let (value, backing_details) = store.get_opt_with_details(user, parameter_name);
        let value = match fallback {
            Some(fallback) => Some(value.unwrap_or(fallback)),
            None => value,
        };
        // the backing evaluation explains a fallback (e.g. a missing config)
        // that the store's own details would report as Recognized
        self.end_api_call(
            api_call,
            Some(backing_details.as_ref().unwrap_or(&store.details)),
        );
        value
    }

    #[must_use]
    pub fn get_parameter_names_from_store(
        &self,
        user: &StatsigUser,
        parameter_store_name: &str,
    ) -> Vec<String> {
        self.get_parameter_store_with_user_and_options(
            Some(user),
            parameter_store_name,
            ParameterStoreEvaluationOptions::default(),
        )
        .get_parameter_names()
    }

    pub fn get_parameter_store(&self, parameter_store_name: &str) -> ParameterStore<'_> {
        self.get_parameter_store_with_options(
            parameter_store_name,
            ParameterStoreEvaluationOptions::default(),
        )
    }

    pub fn get_parameter_store_for_user(
        &self,
        user: &StatsigUser,
        parameter_store_name: &str,
    ) -> ParameterStore<'_> {
        self.get_parameter_store_with_user_and_options(
            Some(user),
            parameter_store_name,
            ParameterStoreEvaluationOptions::default(),
        )
    }

    pub fn get_parameter_store_with_options(
        &self,
        parameter_store_name: &str,
        options: ParameterStoreEvaluationOptions,
    ) -> ParameterStore<'_> {
        self.get_parameter_store_with_user_and_options(None, parameter_store_name, options)
    }

    fn get_parameter_store_with_user_and_options(
        &self,
        user: Option<&StatsigUser>,
        parameter_store_name: &str,
        options: ParameterStoreEvaluationOptions,
    ) -> ParameterStore<'_> {
        let api_call = self.start_api_call(KeyType::GetParameterStore, parameter_store_name);
        let store = self.get_parameter_store_with_user_and_options_impl(
            user,
            parameter_store_name,
            options,
        );
        self.end_api_call(api_call, Some(&store.details));
        store
    }

    fn get_parameter_store_with_user_and_options_impl(
        &self,
        user: Option<&StatsigUser>,
        parameter_store_name: &str,
        options: ParameterStoreEvaluationOptions,
    ) -> ParameterStore<'_> {
        self.ensure_background_tasks_running();

        let store_name_intern = InternedString::from_str_ref(parameter_store_name);

        self.event_logger
            .increment_non_exposure_checks(parameter_store_name);

        let data = read_lock_or_else!(self.spec_store.data, {
            log_error_to_statsig_and_console!(
                self.ops_stats.clone(),
                TAG,
                StatsigErr::LockFailure(
                    "Failed to acquire read lock for spec store data".to_string()
                )
            );
            return ParameterStore {
                name: parameter_store_name.to_string(),
                parameters: HashMap::new(),
                details: EvaluationDetails::unrecognized_no_data(),
                options,
                _statsig_ref: self,
            };
        });

        if let Some(user) = user {
            if let Some((override_result, parameters)) =
                self.get_parameter_store_override(user, parameter_store_name)
            {
                let details = EvaluationDetails::recognized_but_overridden(
                    data.values.time,
                    data.time_received_at,
                    override_result.override_reason.unwrap_or("Override"),
                    override_result.version,
                );

                return ParameterStore {
                    name: parameter_store_name.to_string(),
                    parameters,
                    details,
                    options,
                    _statsig_ref: self,
                };
            }
        }

        let stores = &data.values.param_stores;
        let store = match stores {
            Some(stores) => stores.get(&store_name_intern),
            None => {
                return ParameterStore {
                    name: parameter_store_name.to_string(),
                    parameters: HashMap::new(),
                    details: EvaluationDetails::unrecognized(
                        &data.source,
                        data.values.time,
                        data.time_received_at,
                    ),
                    options,
                    _statsig_ref: self,
                };
            }
        };
        match store {
            Some(store) => ParameterStore {
                name: parameter_store_name.to_string(),
                parameters: store.parameters.clone(),
                details: EvaluationDetails::recognized(
                    &data.source,
                    data.values.time,
                    data.time_received_at,
                    &EvaluatorResult::default(),
                ),
                options,
                _statsig_ref: self,
            },
            None => ParameterStore {
                name: parameter_store_name.to_string(),
                parameters: HashMap::new(),
                details: EvaluationDetails::unrecognized(
                    &data.source,
                    data.values.time,
                    data.time_received_at,
                ),
                options,
                _statsig_ref: self,
            },
        }
    }

    pub(crate) fn get_parameter_store_override(
        &self,
        user: &StatsigUser,
        parameter_store_name: &str,
    ) -> Option<(EvaluatorResult, HashMap<String, Parameter>)> {
        let adapter = self.override_adapter.as_ref()?;

        let mut result = EvaluatorResult::default();
        if !adapter.get_parameter_store_override(user, parameter_store_name, &mut result) {
            return None;
        }

        let mut parameters = HashMap::new();
        if let Some(json_value) = &result.json_value {
            if let Some(map) = json_value.get_json() {
                for (param_name, param_value) in map {
                    if let Ok(parameter) = serde_json::from_value::<Parameter>(param_value) {
                        parameters.insert(param_name, parameter);
                    }
                }
            }
        }

        Some((result, parameters))
    }
}

// ------------------------------------------------------------------------------- [ User Store ]

impl Statsig {
    pub fn identify(&self, user: &StatsigUser) {
        let user_internal = self.internalize_user(user);

        self.event_logger.enqueue(EnqueuePassthroughOp {
            event: StatsigEventInternal::new_custom_event(
                user_internal.to_loggable(),
                "statsig::identify".to_string(),
                None,
                None,
            ),
        });
    }
}

// ------------------------------------------------------------------------------- [ CMAB ]

impl Statsig {
    pub fn get_cmab_ranked_groups(
        &self,
        user: &StatsigUser,
        cmab_name: &str,
    ) -> Vec<CMABRankedGroup> {
        // Internalize first so a forked child restores process-local runtime,
        // event-logger, and queue ownership before touching their state or the
        // inherited spec-store lock.
        let user_internal = self.internalize_user(user);
        let api_call = self.start_api_call(KeyType::GetCmabRankedGroups, cmab_name);
        self.event_logger.increment_non_exposure_checks(cmab_name);

        let data = read_lock_or_else!(self.spec_store.data, {
            log_error_to_statsig_and_console!(
                self.ops_stats.clone(),
                TAG,
                StatsigErr::LockFailure(
                    "Failed to acquire read lock for spec store data".to_string()
                )
            );
            self.end_api_call_with_success(api_call, false);
            return vec![];
        });
        let mut context = self.create_standard_eval_context(
            &user_internal,
            &data,
            data.values.app_id.as_ref(),
            self.override_adapter.as_ref(),
            true,
        );
        let ranked_groups = get_cmab_ranked_list(&mut context, cmab_name);
        // the ranked list comes without evaluation details
        self.end_api_call_with_success(api_call, true);
        ranked_groups
    }

    pub fn log_cmab_exposure_for_group(
        &self,
        user: &StatsigUser,
        cmab_name: &str,
        group_id: String,
    ) {
        let user_internal = self.internalize_user(user);
        let api_call = self.start_api_call(KeyType::LogCmabExposure, cmab_name);

        let mut experiment = self.get_experiment_impl(&user_internal, cmab_name, None);
        // like check_gate, the call ends after the evaluation and before the
        // exposure is enqueued, so its duration excludes queueing the exposure
        self.end_api_call(api_call, Some(&experiment.details));
        experiment.rule_id = group_id;

        self.event_logger.enqueue(EnqueueExperimentExpoOp {
            exposure_time: Utc::now().timestamp_millis() as u64,
            user: &user_internal,
            experiment: &experiment,
            trigger: ExposureTrigger::Manual,
        });
    }
}

// ------------------------------------------------------------------------------- [ Override ]

impl Statsig {
    pub fn override_gate(&self, gate_name: &str, value: bool, id: Option<&str>) {
        if let Some(adapter) = &self.override_adapter {
            adapter.override_gate(gate_name, value, id);
        }
    }

    pub fn override_dynamic_config(
        &self,
        config_name: &str,
        value: HashMap<String, serde_json::Value>,
        id: Option<&str>,
    ) {
        if let Some(adapter) = &self.override_adapter {
            adapter.override_dynamic_config(config_name, value, id);
        }
    }

    pub fn override_layer(
        &self,
        layer_name: &str,
        value: HashMap<String, serde_json::Value>,
        id: Option<&str>,
    ) {
        if let Some(adapter) = &self.override_adapter {
            adapter.override_layer(layer_name, value, id);
        }
    }

    pub fn override_parameter_store(
        &self,
        param_name: &str,
        value: HashMap<String, serde_json::Value>,
        id: Option<&str>,
    ) {
        if let Some(adapter) = &self.override_adapter {
            adapter.override_parameter_store(param_name, value, id);
        }
    }

    pub fn override_experiment(
        &self,
        experiment_name: &str,
        value: HashMap<String, serde_json::Value>,
        id: Option<&str>,
    ) {
        if let Some(adapter) = &self.override_adapter {
            adapter.override_experiment(experiment_name, value, id);
        }
    }

    pub fn override_experiment_by_group_name(
        &self,
        experiment_name: &str,
        group_name: &str,
        id: Option<&str>,
    ) {
        if let Some(adapter) = &self.override_adapter {
            adapter.override_experiment_by_group_name(experiment_name, group_name, id);
        }
    }

    pub fn remove_gate_override(&self, gate_name: &str, id: Option<&str>) {
        if let Some(adapter) = &self.override_adapter {
            adapter.remove_gate_override(gate_name, id);
        }
    }

    pub fn remove_dynamic_config_override(&self, config_name: &str, id: Option<&str>) {
        if let Some(adapter) = &self.override_adapter {
            adapter.remove_dynamic_config_override(config_name, id);
        }
    }

    pub fn remove_experiment_override(&self, experiment_name: &str, id: Option<&str>) {
        if let Some(adapter) = &self.override_adapter {
            adapter.remove_experiment_override(experiment_name, id);
        }
    }

    pub fn remove_layer_override(&self, layer_name: &str, id: Option<&str>) {
        if let Some(adapter) = &self.override_adapter {
            adapter.remove_layer_override(layer_name, id);
        }
    }

    pub fn remove_parameter_store_override(&self, parameter_store_name: &str, id: Option<&str>) {
        if let Some(adapter) = &self.override_adapter {
            adapter.remove_parameter_store_override(parameter_store_name, id);
        }
    }

    pub fn remove_all_overrides(&self) {
        if let Some(adapter) = &self.override_adapter {
            adapter.remove_all_overrides();
        }
    }
}

// ------------------------------------------------------------------------------- [ Debugging ]

impl Statsig {
    pub fn get_feature_gate_list(&self) -> Vec<String> {
        self.get_entity_list("feature_gate", "feature_gates", "feature_gate")
    }

    pub fn get_dynamic_config_list(&self) -> Vec<String> {
        self.get_entity_list("dynamic_config", "dynamic_configs", "dynamic_config")
    }

    pub fn get_experiment_list(&self) -> Vec<String> {
        self.get_entity_list("experiment", "dynamic_configs", "experiment")
    }

    pub fn get_autotune_list(&self) -> Vec<String> {
        self.get_entity_list("autotune", "dynamic_configs", "autotune")
    }

    pub fn get_parameter_store_list(&self) -> Vec<String> {
        self.get_entity_list("parameter_store", "param_stores", "*")
    }

    pub fn get_layer_list(&self) -> Vec<String> {
        self.get_entity_list("layer", "layer_configs", "*")
    }

    /// `entity_type` is the api_call configName; the rest select spec store keys.
    fn get_entity_list(&self, entity_type: &str, top_level_key: &str, entity: &str) -> Vec<String> {
        let api_call = self.start_api_call(KeyType::GetEntityList, entity_type);
        let names = self
            .spec_store
            .unperformant_keys_entity_filter(top_level_key, entity);
        self.end_api_call(api_call, None);
        names
    }

    pub fn __get_parsed_user_agent_value(
        &self,
        user: &StatsigUser,
    ) -> Option<ParsedUserAgentValue> {
        UserAgentParser::get_parsed_user_agent_value_for_user(user, &self.options)
    }
}

// ------------------------------------------------------------------------------- [ Feature Gate ]

impl Statsig {
    /// Restarts background loops after runtime replacement. PID detects a
    /// forked child; the runtime epoch detects a reset in the unchanged parent.
    /// The common path returns after atomic state checks.
    fn ensure_background_tasks_running(&self) {
        self.restart_background_tasks(false, None);
    }

    /// Whether this instance's background tasks, including its ops stats
    /// listeners, have finished starting in the current process and runtime.
    fn background_tasks_running(&self) -> bool {
        self.background_tasks_started_pid.load(Ordering::SeqCst) == current_pid()
            && self.background_tasks_started_epoch.load(Ordering::SeqCst) == current_runtime_epoch()
    }

    /// Restores this instance's background loops after a process fork and
    /// waits only until those loops have been scheduled. Any config or ID-list
    /// network work continues asynchronously on the new runtime.
    pub fn restart_background_tasks_after_fork(&self) -> bool {
        self.restart_background_tasks(true, Some(POST_FORK_RESTART_TIMEOUT))
    }

    /// Variant used by host lifecycle integrations that share one deadline
    /// across multiple live SDK instances.
    pub fn restart_background_tasks_after_fork_with_timeout(&self, timeout: Duration) -> bool {
        self.restart_background_tasks(true, Some(timeout))
    }

    fn restart_background_tasks(
        &self,
        after_fork: bool,
        scheduling_timeout: Option<Duration>,
    ) -> bool {
        if self.has_been_shutdown.load(Ordering::SeqCst) {
            return true;
        }

        let current_pid = current_pid();
        let process_changed =
            self.background_tasks_started_pid.load(Ordering::SeqCst) != current_pid;
        if process_changed {
            // Refresh StatsigGlobal before reading the epoch in a forked child.
            // StatsigGlobal::get detects the PID change and bumps the epoch.
            drop(StatsigGlobal::get());
        }
        let current_epoch = current_runtime_epoch();
        let schedule_immediate_refresh = after_fork || process_changed;
        let scheduling_deadline = scheduling_timeout.map(|timeout| Instant::now() + timeout);

        if self.background_tasks_started_pid.load(Ordering::SeqCst) == current_pid
            && self.background_tasks_started_epoch.load(Ordering::SeqCst) == current_epoch
        {
            return true;
        }

        // Let one caller restart the loops for this runtime generation. A
        // newer epoch may replace a stale claim left by a cancelled future.
        loop {
            let claimed_epoch = self
                .background_tasks_restarting_epoch
                .load(Ordering::SeqCst);
            if claimed_epoch == current_epoch {
                if self.event_queue_owner_pid.load(Ordering::SeqCst) != current_pid
                    && !self.wait_for_event_queue_ownership(
                        current_pid,
                        current_epoch,
                        scheduling_deadline
                            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
                            .unwrap_or(POST_FORK_RESTART_TIMEOUT),
                    )
                {
                    return false;
                }
                return scheduling_deadline.is_none_or(|deadline| {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    !remaining.is_zero()
                        && self.wait_for_background_task_restart(
                            current_pid,
                            current_epoch,
                            remaining,
                        )
                });
            }
            if self
                .background_tasks_restarting_epoch
                .compare_exchange(
                    claimed_epoch,
                    current_epoch,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                )
                .is_ok()
            {
                break;
            }
        }

        self.prepare_event_queue_for_current_process();
        if let Some(route) = &self.event_logger.exposure_delivery {
            if let Ok(handle) = self.statsig_runtime.get_handle() {
                route.resume_on_runtime(handle);
            }
        }

        let statsig_runtime = self.statsig_runtime.clone();
        let runtime_for_closure = statsig_runtime.clone();
        let id_lists_adapter = self.id_lists_adapter.inner.clone();
        let specs_adapter = self.specs_adapter.inner.clone();
        let event_logger = self.event_logger.clone();
        let ops_stats = self.ops_stats.clone();
        let error_observer = self.error_observer.clone();
        let diagnostics_observer = self.diagnostics_observer.clone();
        let console_capture_observer = self.console_capture_observer.clone();
        let external_observer = self.options.observability_client.clone();
        let task_epochs = self.background_task_epochs.clone();
        let started_pid = self.background_tasks_started_pid.clone();
        let started_epoch = self.background_tasks_started_epoch.clone();
        let restart_guard = BackgroundTasksRestartGuard {
            restarting_epoch: self.background_tasks_restarting_epoch.clone(),
            claimed_epoch: current_epoch,
        };
        let (scheduled_tx, scheduled_rx) = if scheduling_timeout.is_some() {
            let (tx, rx) = mpsc::sync_channel(1);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };

        let spawn_result =
            statsig_runtime.spawn("restart_background_tasks", move |_shutdown| async move {
                let _restart_guard = restart_guard;
                let success = Self::start_background_tasks(
                    runtime_for_closure,
                    id_lists_adapter,
                    specs_adapter,
                    event_logger,
                    ops_stats,
                    error_observer,
                    diagnostics_observer,
                    console_capture_observer,
                    external_observer,
                    task_epochs,
                    started_pid,
                    started_epoch,
                    schedule_immediate_refresh,
                )
                .await;
                if let Some(tx) = scheduled_tx {
                    let _ = tx.send(success);
                }
            });

        if spawn_result.is_err() {
            return false;
        }

        scheduled_rx.is_none_or(|rx| {
            rx.recv_timeout(
                scheduling_deadline
                    .map(|deadline| deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or_default(),
            )
            .unwrap_or(false)
        })
    }

    fn wait_for_background_task_restart(
        &self,
        current_pid: u32,
        current_epoch: u64,
        timeout: Duration,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.background_tasks_started_pid.load(Ordering::SeqCst) == current_pid
                && self.background_tasks_started_epoch.load(Ordering::SeqCst) == current_epoch
            {
                return true;
            }
            if self
                .background_tasks_restarting_epoch
                .load(Ordering::SeqCst)
                != current_epoch
            {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        false
    }

    fn wait_for_event_queue_ownership(
        &self,
        current_pid: u32,
        current_epoch: u64,
        timeout: Duration,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.event_queue_owner_pid.load(Ordering::SeqCst) == current_pid {
                return true;
            }
            if self
                .background_tasks_restarting_epoch
                .load(Ordering::SeqCst)
                != current_epoch
            {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        false
    }

    // The parent owns all events and non-exposure counters accumulated before a
    // fork. Do this before every lifecycle path that can flush or publish a
    // child runtime, not only while restarting background tasks.
    fn prepare_event_queue_for_current_process(&self) {
        let pid = current_pid();
        loop {
            let owner_pid = self.event_queue_owner_pid.load(Ordering::SeqCst);
            if owner_pid == pid {
                return;
            }
            if owner_pid == EVENT_QUEUE_OWNERSHIP_TRANSITIONING {
                std::thread::yield_now();
                continue;
            }
            if self
                .event_queue_owner_pid
                .compare_exchange(
                    owner_pid,
                    EVENT_QUEUE_OWNERSHIP_TRANSITIONING,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                )
                .is_ok()
            {
                self.event_logger.discard_inherited_events_after_fork();
                self.event_queue_owner_pid.store(pid, Ordering::SeqCst);
                return;
            }
        }
    }

    pub fn check_gate(&self, user: &StatsigUser, gate_name: &str) -> bool {
        self.check_gate_with_options(user, gate_name, FeatureGateEvaluationOptions::default())
    }

    pub fn check_gate_with_options(
        &self,
        user: &StatsigUser,
        gate_name: &str,
        options: FeatureGateEvaluationOptions,
    ) -> bool {
        self.ensure_background_tasks_running();

        let api_call = self.start_api_call(KeyType::CheckGate, gate_name);
        let user_internal = self.internalize_user(user);
        let disable_exposure_logging = options.disable_exposure_logging;
        let (details, evaluation) = self.get_gate_evaluation(
            &user_internal,
            gate_name,
            Some(options.disable_exposure_logging),
        );
        self.end_api_call(api_call, Some(&details));

        let value = evaluation.as_ref().map(|e| e.value).unwrap_or_default();
        let rule_id = evaluation
            .as_ref()
            .map(|e| e.base.rule_id.clone())
            .unwrap_or_default();

        if disable_exposure_logging {
            log_d!(TAG, "Exposure logging is disabled for gate {}", gate_name);
            self.event_logger.increment_non_exposure_checks(gate_name);
        } else {
            self.event_logger.enqueue(EnqueueGateExpoOp {
                exposure_time: Utc::now().timestamp_millis() as u64,
                user: &user_internal,
                queried_gate_name: gate_name,
                evaluation: evaluation.map(Cow::Owned),
                details: details.clone(),
                trigger: ExposureTrigger::Auto,
            });
        }

        self.emit_gate_evaluated(gate_name, rule_id.as_str(), value, &details.reason);

        value
    }

    pub fn get_feature_gate(&self, user: &StatsigUser, gate_name: &str) -> FeatureGate {
        self.get_feature_gate_with_options(user, gate_name, FeatureGateEvaluationOptions::default())
    }

    pub fn get_feature_gate_with_options(
        &self,
        user: &StatsigUser,
        gate_name: &str,
        options: FeatureGateEvaluationOptions,
    ) -> FeatureGate {
        let api_call = self.start_api_call(KeyType::CheckGate, gate_name);
        let user_internal = self.internalize_user(user);
        let disable_exposure_logging = options.disable_exposure_logging;
        let (details, evaluation) = self.get_gate_evaluation(
            &user_internal,
            gate_name,
            Some(options.disable_exposure_logging),
        );
        self.end_api_call(api_call, Some(&details));

        if disable_exposure_logging {
            log_d!(TAG, "Exposure logging is disabled for gate {}", gate_name);
            self.event_logger.increment_non_exposure_checks(gate_name);
        } else {
            self.event_logger.enqueue(EnqueueGateExpoOp {
                exposure_time: Utc::now().timestamp_millis() as u64,
                user: &user_internal,
                queried_gate_name: gate_name,
                evaluation: evaluation.as_ref().map(Cow::Borrowed),
                details: details.clone(),
                trigger: ExposureTrigger::Auto,
            });
        }

        let gate = make_feature_gate(gate_name, evaluation, details);
        self.emit_gate_evaluated(gate_name, &gate.rule_id, gate.value, &gate.details.reason);
        gate
    }

    pub fn manually_log_gate_exposure(&self, user: &StatsigUser, gate_name: &str) {
        let api_call = self.start_api_call(KeyType::ManuallyLogGateExposure, gate_name);
        let interned_gate_name = InternedString::from_str_ref(gate_name);
        let user_internal = self.internalize_user(user);

        let (details, evaluation) =
            self.evaluate_spec_raw(&user_internal, gate_name, &SpecType::Gate, None);
        self.end_api_call(api_call, Some(&details));

        self.event_logger.enqueue(EnqueueExposureOp::gate_exposure(
            &user_internal,
            &interned_gate_name,
            ExposureTrigger::Manual,
            details,
            evaluation,
        ));
    }

    pub fn get_fields_needed_for_gate(&self, gate_name: &str) -> Vec<String> {
        self.spec_store
            .get_fields_used_for_entity(gate_name, SpecType::Gate)
    }
}

// ------------------------------------------------------------------------------- [ Dynamic Config ]

impl Statsig {
    pub fn get_dynamic_config(
        &self,
        user: &StatsigUser,
        dynamic_config_name: &str,
    ) -> DynamicConfig {
        self.get_dynamic_config_with_options(
            user,
            dynamic_config_name,
            DynamicConfigEvaluationOptions::default(),
        )
    }

    pub fn get_dynamic_config_with_options(
        &self,
        user: &StatsigUser,
        dynamic_config_name: &str,
        options: DynamicConfigEvaluationOptions,
    ) -> DynamicConfig {
        let api_call = self.start_api_call(KeyType::GetDynamicConfig, dynamic_config_name);
        let user_internal = self.internalize_user(user);
        let disable_exposure_logging = options.disable_exposure_logging;
        let dynamic_config = self.get_dynamic_config_impl(
            &user_internal,
            dynamic_config_name,
            Some(options.disable_exposure_logging),
        );
        self.end_api_call(api_call, Some(&dynamic_config.details));

        if disable_exposure_logging {
            log_d!(
                TAG,
                "Exposure logging is disabled for Dynamic Config {}",
                dynamic_config_name
            );
            self.event_logger
                .increment_non_exposure_checks(dynamic_config_name);
        } else {
            self.event_logger.enqueue(EnqueueConfigExpoOp {
                exposure_time: Utc::now().timestamp_millis() as u64,
                user: &user_internal,
                config: &dynamic_config,
                trigger: ExposureTrigger::Auto,
            });
        }

        self.emit_dynamic_config_evaluated(&dynamic_config);

        dynamic_config
    }

    pub fn manually_log_dynamic_config_exposure(
        &self,
        user: &StatsigUser,
        dynamic_config_name: &str,
    ) {
        let api_call = self.start_api_call(
            KeyType::ManuallyLogDynamicConfigExposure,
            dynamic_config_name,
        );
        let interned_dynamic_config_name = InternedString::from_str_ref(dynamic_config_name);
        let user_internal = self.internalize_user(user);

        let (details, evaluation) = self.evaluate_spec_raw(
            &user_internal,
            dynamic_config_name,
            &SpecType::DynamicConfig,
            None,
        );
        self.end_api_call(api_call, Some(&details));

        self.event_logger
            .enqueue(EnqueueExposureOp::dynamic_config_exposure(
                &user_internal,
                &interned_dynamic_config_name,
                ExposureTrigger::Manual,
                details,
                evaluation,
            ));
    }

    pub fn get_fields_needed_for_dynamic_config(&self, config_name: &str) -> Vec<String> {
        self.spec_store
            .get_fields_used_for_entity(config_name, SpecType::DynamicConfig)
    }
}

// ------------------------------------------------------------------------------- [ Experiment ]

impl Statsig {
    pub fn get_experiment(&self, user: &StatsigUser, experiment_name: &str) -> Experiment {
        self.get_experiment_with_options(
            user,
            experiment_name,
            ExperimentEvaluationOptions::default(),
        )
    }

    pub fn get_experiment_with_options(
        &self,
        user: &StatsigUser,
        experiment_name: &str,
        options: ExperimentEvaluationOptions,
    ) -> Experiment {
        let api_call = self.start_api_call(KeyType::GetExperiment, experiment_name);
        let user_internal = self.internalize_user(user);
        let disable_exposure_logging = options.disable_exposure_logging;
        let mut experiment = self.get_experiment_impl(
            &user_internal,
            experiment_name,
            Some(options.disable_exposure_logging),
        );

        // The re-eval closure locks the spec store itself so the common path
        // (no enforce flags, or no sticky value found) never takes the lock and
        // never holds it across persistent_storage save/delete calls.
        let reeval = |name: &str, spec_type: &SpecType, filter: StickyRuleFilter| {
            self.reeval_sticky_rule_filter(&user_internal, name, spec_type, filter)
        };
        experiment = PersistentValuesManager::try_apply_sticky_value_to_experiment(
            &self.persistent_values_manager,
            &user_internal,
            &options,
            experiment,
            &reeval,
        );
        self.end_api_call(api_call, Some(&experiment.details));

        if disable_exposure_logging {
            log_d!(
                TAG,
                "Exposure logging is disabled for experiment {}",
                experiment_name
            );
            self.event_logger
                .increment_non_exposure_checks(experiment_name);
        } else {
            self.event_logger.enqueue(EnqueueExperimentExpoOp {
                exposure_time: Utc::now().timestamp_millis() as u64,
                user: &user_internal,
                experiment: &experiment,
                trigger: ExposureTrigger::Auto,
            });
        }

        self.emit_experiment_evaluated(&experiment);

        experiment
    }

    pub fn manually_log_experiment_exposure(&self, user: &StatsigUser, experiment_name: &str) {
        let api_call = self.start_api_call(KeyType::ManuallyLogExperimentExposure, experiment_name);
        let interned_experiment_name = InternedString::from_str_ref(experiment_name);
        let user_internal = self.internalize_user(user);
        let (details, evaluation) =
            self.evaluate_spec_raw(&user_internal, experiment_name, &SpecType::Experiment, None);
        self.end_api_call(api_call, Some(&details));

        self.event_logger
            .enqueue(EnqueueExposureOp::experiment_exposure(
                &user_internal,
                &interned_experiment_name,
                ExposureTrigger::Manual,
                details,
                evaluation,
            ));
    }

    pub fn get_fields_needed_for_experiment(&self, experiment_name: &str) -> Vec<String> {
        self.spec_store
            .get_fields_used_for_entity(experiment_name, SpecType::Experiment)
    }

    /// Returns the experiment's active state and the group name, rule id, id type, and
    /// return value for each of its groups, without requiring a user evaluation.
    ///
    /// `is_experiment_active` is `None` if the name does not refer to an experiment
    /// (the name is unknown or refers to a non-experiment entity like a dynamic config
    /// or autotune); otherwise it reflects the experiment's `isActive` state (`false`
    /// if unset), and `groups` contains the experiment's groups regardless of that
    /// state. Rules that are not experiment groups (e.g. holdout or sizing rules) are
    /// excluded.
    pub fn get_experiment_groups(&self, experiment_name: &str) -> ExperimentGroupsResult {
        self.use_dynamic_config_spec(experiment_name, |lookup| {
            let none_result = ExperimentGroupsResult {
                is_experiment_active: None,
                groups: Vec::new(),
            };

            let Some((_, Some(spec_pointer))) = lookup else {
                return none_result;
            };

            let spec = spec_pointer.as_spec_ref();
            if spec.entity != "experiment" {
                return none_result;
            }

            let groups = spec
                .rules
                .iter()
                .filter(|rule| rule.is_experiment_group == Some(true))
                .map(ExperimentGroup::from_rule)
                .collect();

            ExperimentGroupsResult {
                is_experiment_active: Some(spec.is_active.unwrap_or(false)),
                groups,
            }
        })
    }

    pub fn get_experiment_by_group_name(
        &self,
        experiment_name: &str,
        group_name: &str,
    ) -> Experiment {
        self.get_experiment_by_group_name_impl(
            experiment_name,
            group_name,
            |spec_pointer, rule, details| {
                Self::experiment_from_rule_match(experiment_name, spec_pointer, rule, details)
            },
        )
    }

    pub fn get_experiment_by_group_id_advanced(
        &self,
        experiment_name: &str,
        group_id: &str,
    ) -> Experiment {
        self.get_experiment_by_group_id_advanced_impl(
            experiment_name,
            group_id,
            |spec_pointer, rule, details| {
                Self::experiment_from_rule_match(experiment_name, spec_pointer, rule, details)
            },
        )
    }

    fn experiment_from_rule_match(
        experiment_name: &str,
        spec_pointer: Option<&SpecPointer>,
        rule: Option<&Rule>,
        details: EvaluationDetails,
    ) -> Experiment {
        if let (Some(spec_pointer), Some(rule)) = (spec_pointer, rule) {
            let group = ExperimentGroup::from_rule(rule);

            return Experiment {
                name: experiment_name.to_string(),
                value: group.return_value,
                rule_id: group.rule_id,
                id_type: group.id_type,
                group_name: rule.group_name.as_ref().map(|g| g.unperformant_to_string()),
                details,
                is_experiment_active: spec_pointer.as_spec_ref().is_active.unwrap_or(false),
                __evaluation: None,
            };
        }

        make_experiment(experiment_name, None, details)
    }

    fn get_experiment_by_group_name_impl<T>(
        &self,
        experiment_name: &str,
        group_name: &str,
        result_factory: impl FnOnce(Option<&SpecPointer>, Option<&Rule>, EvaluationDetails) -> T,
    ) -> T {
        self.get_experiment_by_rule_match_impl(
            experiment_name,
            |rule| rule.group_name.as_deref() == Some(group_name),
            result_factory,
        )
    }

    fn get_experiment_by_group_id_advanced_impl<T>(
        &self,
        experiment_name: &str,
        rule_id: &str,
        result_factory: impl FnOnce(Option<&SpecPointer>, Option<&Rule>, EvaluationDetails) -> T,
    ) -> T {
        self.get_experiment_by_rule_match_impl(
            experiment_name,
            |rule| rule.id.as_str() == rule_id,
            result_factory,
        )
    }

    fn get_experiment_by_rule_match_impl<T, P>(
        &self,
        experiment_name: &str,
        rule_predicate: P,
        result_factory: impl FnOnce(Option<&SpecPointer>, Option<&Rule>, EvaluationDetails) -> T,
    ) -> T
    where
        P: Fn(&Rule) -> bool,
    {
        self.use_dynamic_config_spec(experiment_name, |lookup| {
            let Some((data, config)) = lookup else {
                return result_factory(
                    None,
                    None,
                    EvaluationDetails::error("Failed to acquire read lock for spec store data"),
                );
            };

            let Some(exp) = config else {
                return result_factory(
                    None,
                    None,
                    EvaluationDetails::unrecognized(
                        &data.source,
                        data.values.time,
                        data.time_received_at,
                    ),
                );
            };

            if let Some(rule) = exp
                .as_spec_ref()
                .rules
                .iter()
                .find(|rule| rule_predicate(rule))
            {
                return result_factory(
                    Some(exp),
                    Some(rule),
                    EvaluationDetails::recognized_without_eval_result(
                        &data.source,
                        data.values.time,
                        data.time_received_at,
                    ),
                );
            }

            result_factory(
                None,
                None,
                EvaluationDetails::unrecognized(
                    &data.source,
                    data.values.time,
                    data.time_received_at,
                ),
            )
        })
    }

    /// Runs `callback` with the named config's spec pointer while holding the
    /// spec-store read lock. The callback receives `None` on lock failure
    /// (already logged), `Some((data, None))` when the name is unknown, and
    /// `Some((data, Some(spec)))` when the config exists.
    fn use_dynamic_config_spec<T>(
        &self,
        config_name: &str,
        callback: impl FnOnce(Option<(&SpecStoreData, Option<&SpecPointer>)>) -> T,
    ) -> T {
        self.ensure_background_tasks_running();
        let data = read_lock_or_else!(self.spec_store.data, {
            log_error_to_statsig_and_console!(
                self.ops_stats.clone(),
                TAG,
                StatsigErr::LockFailure(
                    "Failed to acquire read lock for spec store data".to_string()
                )
            );
            return callback(None);
        });

        let interned_name = InternedString::from_str_ref(config_name);
        let data_ref: &SpecStoreData = &data;
        callback(Some((
            data_ref,
            data_ref.values.dynamic_configs.get(&interned_name),
        )))
    }
}

// ------------------------------------------------------------------------------- [ Layer ]

impl Statsig {
    pub fn get_layer(&self, user: &StatsigUser, layer_name: &str) -> Layer {
        self.get_layer_with_options(user, layer_name, LayerEvaluationOptions::default())
    }

    pub fn get_layer_with_options(
        &self,
        user: &StatsigUser,
        layer_name: &str,
        options: LayerEvaluationOptions,
    ) -> Layer {
        let api_call = self.start_api_call(KeyType::GetLayer, layer_name);
        let user_internal = self.internalize_user(user);
        let layer = self.get_layer_impl(user_internal, layer_name, options);
        self.end_api_call(api_call, Some(&layer.details));
        layer
    }

    pub fn manually_log_layer_parameter_exposure(
        &self,
        user: &StatsigUser,
        layer_name: &str,
        parameter_name: String,
    ) {
        let api_call = self.start_api_call(KeyType::ManuallyLogLayerParameterExposure, layer_name);
        let interned_layer_name = InternedString::from_str_ref(layer_name);
        let interned_parameter_name = InternedString::from_string(parameter_name);
        let user_internal = self.internalize_user(user);
        let (details, evaluation) =
            self.evaluate_spec_raw(&user_internal, layer_name, &SpecType::Layer, None);
        self.end_api_call(api_call, Some(&details));

        self.event_logger
            .enqueue(EnqueueExposureOp::layer_param_exposure(
                &user_internal,
                &interned_layer_name,
                interned_parameter_name,
                ExposureTrigger::Manual,
                details,
                evaluation,
            ));
    }

    pub fn get_fields_needed_for_layer(&self, layer_name: &str) -> Vec<String> {
        self.spec_store
            .get_fields_used_for_entity(layer_name, SpecType::Layer)
    }
}

// ------------------------------------------------------------------------------- [ Feat: ffi-support ]

#[cfg(feature = "ffi-support")]
impl Statsig {
    pub fn use_raw_feature_gate_with_options<T>(
        &self,
        user: &StatsigUser,
        gate_name: &str,
        options: FeatureGateEvaluationOptions,
        callback: impl FnOnce(&FeatureGateRaw<'_>) -> T,
    ) -> T {
        use crate::evaluation::evaluator_result::result_to_gate_raw;

        let api_call = self.start_api_call(KeyType::CheckGate, gate_name);
        let interned_gate_name = InternedString::from_str_ref(gate_name);
        let user_internal = self.internalize_user(user);

        let (details, evaluation) =
            self.evaluate_spec_raw(&user_internal, gate_name, &SpecType::Gate, None);
        self.end_api_call(api_call, Some(&details));

        let raw = result_to_gate_raw(gate_name, &details, evaluation.as_ref());
        let result = callback(&raw);

        self.emit_gate_evaluated_parts(gate_name, details.reason.as_str(), evaluation.as_ref());

        if options.disable_exposure_logging {
            log_d!(TAG, "Exposure logging is disabled for gate {}", gate_name);
            self.event_logger.increment_non_exposure_checks(gate_name);
        } else {
            self.event_logger.enqueue(EnqueueExposureOp::gate_exposure(
                &user_internal,
                &interned_gate_name,
                ExposureTrigger::Auto,
                details,
                evaluation,
            ));
        }

        result
    }

    pub fn use_raw_dynamic_config_with_options<T>(
        &self,
        user: &StatsigUser,
        dynamic_config_name: &str,
        options: DynamicConfigEvaluationOptions,
        callback: impl FnOnce(&DynamicConfigRaw<'_>) -> T,
    ) -> T {
        use crate::evaluation::evaluator_result::result_to_dynamic_config_raw;

        let api_call = self.start_api_call(KeyType::GetDynamicConfig, dynamic_config_name);
        let interned_dynamic_config_name = InternedString::from_str_ref(dynamic_config_name);
        let user_internal = self.internalize_user(user);
        let disable_exposure_logging: bool = options.disable_exposure_logging;

        let (details, evaluation) = self.evaluate_spec_raw(
            &user_internal,
            dynamic_config_name,
            &SpecType::DynamicConfig,
            Some(disable_exposure_logging),
        );
        self.end_api_call(api_call, Some(&details));

        let raw = result_to_dynamic_config_raw(dynamic_config_name, &details, evaluation.as_ref());
        let result = callback(&raw);

        self.emit_dynamic_config_evaluated_parts(
            dynamic_config_name,
            details.reason.as_str(),
            evaluation.as_ref(),
        );

        if disable_exposure_logging {
            log_d!(
                TAG,
                "Exposure logging is disabled for Dynamic Config {}",
                dynamic_config_name
            );
            self.event_logger
                .increment_non_exposure_checks(dynamic_config_name);
        } else {
            self.event_logger
                .enqueue(EnqueueExposureOp::dynamic_config_exposure(
                    &user_internal,
                    &interned_dynamic_config_name,
                    ExposureTrigger::Auto,
                    details,
                    evaluation,
                ));
        }

        result
    }

    pub fn get_raw_experiment_by_group_name(
        &self,
        experiment_name: &str,
        group_name: &str,
    ) -> String {
        use crate::evaluation::evaluator_result::rule_to_experiment_raw;

        self.get_experiment_by_group_name_impl(
            experiment_name,
            group_name,
            |spec_pointer, rule, details| {
                rule_to_experiment_raw(experiment_name, spec_pointer, rule, &details)
                    .unperformant_to_json_string()
            },
        )
    }

    pub fn get_raw_experiment_by_group_id_advanced(
        &self,
        experiment_name: &str,
        group_id: &str,
    ) -> String {
        use crate::evaluation::evaluator_result::rule_to_experiment_raw;

        self.get_experiment_by_group_id_advanced_impl(
            experiment_name,
            group_id,
            |spec_pointer, rule, details| {
                rule_to_experiment_raw(experiment_name, spec_pointer, rule, &details)
                    .unperformant_to_json_string()
            },
        )
    }

    pub fn use_raw_experiment_with_options<T>(
        &self,
        user: &StatsigUser,
        experiment_name: &str,
        options: ExperimentEvaluationOptions,
        callback: impl FnOnce(&ExperimentRaw<'_>) -> T,
    ) -> T {
        use crate::evaluation::evaluator_result::result_to_experiment_raw;

        let api_call = self.start_api_call(KeyType::GetExperiment, experiment_name);
        let interned_experiment_name = InternedString::from_str_ref(experiment_name);
        let user_internal = self.internalize_user(user);
        let disable_exposure_logging: bool = options.disable_exposure_logging;

        let (details, evaluation) = self.evaluate_spec_raw(
            &user_internal,
            experiment_name,
            &SpecType::Experiment,
            Some(disable_exposure_logging),
        );

        // The re-eval closure locks the spec store itself so the common path
        // (no enforce flags, or no sticky value found) never takes the lock and
        // never holds it across persistent_storage save/delete calls.
        let reeval = |name: &str, spec_type: &SpecType, filter: StickyRuleFilter| {
            self.reeval_sticky_rule_filter(&user_internal, name, spec_type, filter)
        };
        let (evaluation, details) =
            PersistentValuesManager::try_apply_sticky_value_to_raw_experiment(
                &self.persistent_values_manager,
                &user_internal,
                &options,
                details,
                evaluation,
                &reeval,
            );

        self.end_api_call(api_call, Some(&details));
        let raw = result_to_experiment_raw(experiment_name, &details, evaluation.as_ref());
        let result = callback(&raw);

        self.emit_experiment_evaluated_parts(
            experiment_name,
            details.reason.as_str(),
            evaluation.as_ref(),
        );

        if disable_exposure_logging {
            log_d!(
                TAG,
                "Exposure logging is disabled for Experiment {}",
                experiment_name
            );
            self.event_logger
                .increment_non_exposure_checks(experiment_name);
        } else {
            self.event_logger
                .enqueue(EnqueueExposureOp::raw_experiment_exposure(
                    &user_internal,
                    &interned_experiment_name,
                    ExposureTrigger::Auto,
                    details,
                    evaluation,
                ));
        }

        result
    }

    pub fn use_raw_layer_with_options<T>(
        &self,
        user: &StatsigUser,
        layer_name: &str,
        options: LayerEvaluationOptions,
        callback: impl FnOnce(&LayerRaw<'_>) -> T,
    ) -> T {
        use crate::evaluation::evaluator_result::result_to_layer_raw;

        let api_call = self.start_api_call(KeyType::GetLayer, layer_name);
        let user_internal = self.internalize_user(user);
        let disable_exposure_logging: bool = options.disable_exposure_logging;

        let (details, evaluation) = self.evaluate_spec_raw(
            &user_internal,
            layer_name,
            &SpecType::Layer,
            Some(disable_exposure_logging),
        );

        let (evaluation, details) = if self.persistent_values_manager.is_some() {
            match self
                .spec_store
                .data
                .try_read_for(crate::macros::LOCK_TIMEOUT)
            {
                Some(data) => {
                    let reeval = |name: &str, spec_type: &SpecType, filter: StickyRuleFilter| {
                        self.evaluate_rule_filter_bool(
                            &user_internal,
                            &data,
                            name,
                            spec_type,
                            filter,
                        )
                    };
                    PersistentValuesManager::try_apply_sticky_value_to_raw_layer(
                        &self.persistent_values_manager,
                        &user_internal,
                        &options,
                        &data,
                        details,
                        evaluation,
                        &reeval,
                    )
                }
                None => {
                    log_error_to_statsig_and_console!(
                        &self.ops_stats,
                        TAG,
                        StatsigErr::LockFailure(
                            "Failed to acquire spec store read lock for layer sticky apply"
                                .to_string()
                        )
                    );
                    (evaluation, details)
                }
            }
        } else {
            (evaluation, details)
        };

        self.end_api_call(api_call, Some(&details));
        let raw = result_to_layer_raw(
            &user_internal,
            layer_name,
            options,
            &details,
            evaluation.as_ref(),
        );

        let result = callback(&raw);

        self.emit_layer_evaluated_parts(layer_name, details.reason.as_str(), evaluation.as_ref());

        if disable_exposure_logging {
            log_d!(TAG, "Exposure logging is disabled for Layer {}", layer_name);
            self.event_logger.increment_non_exposure_checks(layer_name);
        }

        result
    }

    pub fn log_layer_param_exposure_from_raw(&self, raw: String, param_name: String) {
        use crate::statsig_types_raw::PartialLayerRaw;

        let partial_raw = match serde_json::from_str::<PartialLayerRaw>(&raw) {
            Ok(partial_raw) => partial_raw,
            Err(e) => {
                log_e!(TAG, "Failed to parse partial layer raw: {}", e);
                return;
            }
        };

        self.log_layer_param_exposure_from_partial_raw(partial_raw, param_name);
    }

    pub fn log_layer_param_exposure_from_partial_raw(
        &self,
        partial_raw: crate::statsig_types_raw::PartialLayerRaw,
        param_name: String,
    ) {
        self.ensure_background_tasks_running();

        if partial_raw.disable_exposure {
            self.event_logger
                .increment_non_exposure_checks(&partial_raw.name);
            return;
        }

        let interned_parameter_name = InternedString::from_string(param_name);

        self.event_logger
            .enqueue(EnqueueExposureOp::layer_param_exposure_from_partial_raw(
                interned_parameter_name,
                ExposureTrigger::Auto,
                partial_raw,
            ));
    }
}

// ------------------------------------------------------------------------------- [ Internal ]

impl Statsig {
    pub(crate) fn get_from_statsig_env(&self, key: &str) -> Option<DynamicValue> {
        if let Some(env) = &self.statsig_environment {
            return env.get(key).cloned();
        }

        if let Some(env) = self.fallback_environment.load().as_ref() {
            return env.get(key).cloned();
        }

        None
    }

    pub(crate) fn get_value_from_global_custom_fields(&self, key: &str) -> Option<&DynamicValue> {
        if let Some(env) = &self.options.global_custom_fields {
            return env.get(key);
        }

        None
    }

    pub(crate) fn use_global_custom_fields<T>(
        &self,
        f: impl FnOnce(Option<&HashMap<String, DynamicValue>>) -> T,
    ) -> T {
        f(self.options.global_custom_fields.as_ref())
    }

    pub(crate) fn use_statsig_env<T>(
        &self,
        f: impl FnOnce(Option<&HashMap<String, DynamicValue>>) -> T,
    ) -> T {
        if let Some(env) = &self.statsig_environment {
            return f(Some(env));
        }

        if let Some(env) = self.fallback_environment.load().as_ref() {
            return f(Some(env));
        }

        f(None)
    }
}

// ------------------------------------------------------------------------------- [ Private ]

impl Statsig {
    #[allow(clippy::too_many_arguments)]
    async fn start_background_tasks(
        statsig_runtime: Arc<StatsigRuntime>,
        id_lists_adapter: Option<Arc<dyn IdListsAdapter>>,
        specs_adapter: Arc<dyn SpecsAdapter>,
        event_logger: Arc<EventLogger>,
        ops_stats: Arc<OpsStatsForInstance>,
        error_observer: Arc<dyn OpsStatsEventObserver>,
        diagnostics_observer: Arc<dyn OpsStatsEventObserver>,
        console_capture_observer: Arc<dyn OpsStatsEventObserver>,
        external_observer: Option<Weak<dyn ObservabilityClient>>,
        task_epochs: Arc<BackgroundTaskEpochs>,
        bg_tasks_started_pid: Arc<AtomicU32>,
        bg_tasks_started_epoch: Arc<AtomicU64>,
        after_fork: bool,
    ) -> bool {
        let current_pid = current_pid();
        let current_epoch = current_runtime_epoch();
        let Ok((mut stop, completion)) = task_epochs.scheduling.begin() else {
            return false;
        };
        let work = async {
            let _scheduling = completion.lock_scheduling().await;
            if completion.is_stopped() || current_epoch != current_runtime_epoch() {
                return false;
            }
            if bg_tasks_started_pid.load(Ordering::SeqCst) == current_pid
                && bg_tasks_started_epoch.load(Ordering::SeqCst) == current_epoch
            {
                return true;
            }

            let mut success = true;

            if task_epochs.id_lists.load(Ordering::SeqCst) != current_epoch {
                let id_lists_success = if let Some(adapter) = &id_lists_adapter {
                    let result = if after_fork {
                        adapter
                            .clone()
                            .schedule_background_sync_after_fork(&statsig_runtime)
                            .await
                    } else {
                        adapter
                            .clone()
                            .schedule_background_sync(&statsig_runtime)
                            .await
                    };
                    match result {
                        Ok(()) => true,
                        Err(e) => {
                            log_w!(TAG, "Failed to schedule idlist background job {}", e);
                            false
                        }
                    }
                } else {
                    true
                };

                if id_lists_success {
                    task_epochs.id_lists.store(current_epoch, Ordering::SeqCst);
                } else {
                    success = false;
                }
            }

            if task_epochs.specs.load(Ordering::SeqCst) != current_epoch {
                let specs_result = if after_fork {
                    specs_adapter
                        .clone()
                        .schedule_background_sync_after_fork(&statsig_runtime)
                        .await
                } else {
                    specs_adapter
                        .clone()
                        .schedule_background_sync(&statsig_runtime)
                        .await
                };

                match specs_result {
                    Ok(()) => task_epochs.specs.store(current_epoch, Ordering::SeqCst),
                    Err(e) => {
                        if matches!(e, StatsigErr::SpecsAdapterSkipPoll(_)) {
                            task_epochs.specs.store(current_epoch, Ordering::SeqCst);
                        }
                        success = false;
                        log_error_to_statsig_and_console!(
                            ops_stats,
                            TAG,
                            StatsigErr::SpecsAdapterSkipPoll(format!(
                                "Failed to schedule specs adapter background job: {e}"
                            ))
                        );
                    }
                }
            }

            // Do not start persistent event or observability loops until adapters
            // are ready. A partial adapter failure can then retry without creating
            // duplicate consumers in the same runtime generation.
            if !success {
                return false;
            }

            if task_epochs.event_logger.load(Ordering::SeqCst) != current_epoch {
                if event_logger.spawn_background_task(&statsig_runtime) {
                    task_epochs
                        .event_logger
                        .store(current_epoch, Ordering::SeqCst);
                } else {
                    success = false;
                }
            }

            if task_epochs.ops_stats.load(Ordering::SeqCst) != current_epoch {
                if subscribe_ops_stats(
                    statsig_runtime,
                    &ops_stats,
                    &error_observer,
                    &diagnostics_observer,
                    &console_capture_observer,
                    &external_observer,
                    false,
                ) {
                    task_epochs.ops_stats.store(current_epoch, Ordering::SeqCst);
                } else {
                    success = false;
                }
            }

            if success {
                bg_tasks_started_pid.store(current_pid, Ordering::SeqCst);
                bg_tasks_started_epoch.store(current_epoch, Ordering::SeqCst);
            }

            success
        };
        tokio::select! {
            biased;
            _ = stop.changed() => false,
            success = work => success,
        }
    }

    async fn apply_timeout_to_init(
        &self,
        timeout_ms: u64,
    ) -> Result<InitializeDetails, StatsigErr> {
        let timeout = Duration::from_millis(timeout_ms);

        let init_future = self.initialize_impl_with_details();
        let timeout_future = sleep(timeout);

        let statsig_runtime = self.statsig_runtime.clone();
        let id_lists_adapter = self.id_lists_adapter.inner.clone();
        let specs_adapter = self.specs_adapter.inner.clone();
        let event_logger = self.event_logger.clone();
        let ops_stats = self.ops_stats.clone();
        let error_observer = self.error_observer.clone();
        let diagnostics_observer = self.diagnostics_observer.clone();
        let console_capture_observer = self.console_capture_observer.clone();
        let external_observer = self.options.observability_client.clone();
        let background_task_epochs = self.background_task_epochs.clone();
        let background_tasks_started_pid = self.background_tasks_started_pid.clone();
        let background_tasks_started_epoch = self.background_tasks_started_epoch.clone();
        // Create another clone specifically for the closure
        let statsig_runtime_for_closure = statsig_runtime.clone();

        tokio::select! {
            result = init_future => {
                result
            },
            _ = timeout_future => {
                statsig_runtime.spawn(
                    "start_background_tasks",
                    |_shutdown_notify| async move {
                        Self::start_background_tasks(
                            statsig_runtime_for_closure,
                            id_lists_adapter,
                            specs_adapter,
                            event_logger,
                            ops_stats,
                            error_observer,
                            diagnostics_observer,
                            console_capture_observer,
                            external_observer,
                            background_task_epochs,
                            background_tasks_started_pid,
                            background_tasks_started_epoch,
                            false,
                        ).await;
                    }
                )?;
                Ok(InitializeDetails::from_timeout_failure(timeout_ms))
            },
        }
    }

    async fn initialize_impl_with_details(&self) -> Result<InitializeDetails, StatsigErr> {
        // Admission and the shutdown marker share the gate's process-local lock.
        self.background_task_epochs.scheduling.reopen(|| {
            self.has_been_shutdown.store(false, Ordering::SeqCst);
        })?;
        self.prepare_event_queue_for_current_process();

        let start_time = Instant::now();
        self.spec_store.set_source(SpecsSource::Loading);
        self.specs_adapter.inner.initialize(self.spec_store.clone());
        let use_third_party_ua_parser = self.should_user_third_party_parser();

        let mut error_message = None;
        let mut id_list_ready = None;
        let mut id_list_start_error = None;

        let init_country_lookup = if !self.options.disable_country_lookup.unwrap_or_default() {
            Some(self.statsig_runtime.spawn(INIT_IP_TAG, |_| async {
                CountryLookup::load_country_lookup();
            }))
        } else {
            None
        };

        let init_ua = if use_third_party_ua_parser {
            Some(self.statsig_runtime.spawn(INIT_UA_TAG, |_| async {
                UserAgentParser::load_parser();
            }))
        } else {
            None
        };

        let init_res = match self
            .specs_adapter
            .inner
            .clone()
            .start(&self.statsig_runtime)
            .await
        {
            Ok(()) => Ok(()),
            Err(e) => {
                self.spec_store.set_source(SpecsSource::NoValues);
                error_message = Some(format!("Failed to start specs adapter: {e}"));
                Err(e)
            }
        };

        if let Some(adapter) = &self.id_lists_adapter.inner {
            match adapter
                .clone()
                .start(&self.statsig_runtime, self.spec_store.clone())
                .await
            {
                Ok(()) => {
                    id_list_ready = Some(true);
                }
                Err(e) => {
                    if matches!(e, StatsigErr::ShutdownFailure(_)) {
                        return Err(e);
                    }
                    id_list_ready = Some(false);
                    error_message.get_or_insert_with(|| format!("Failed to sync ID lists: {e}"));
                    if self
                        .id_lists_adapter
                        .as_data_store_adapter
                        .as_ref()
                        .is_some_and(|adapter| adapter.supports_snapshot())
                    {
                        id_list_start_error = Some(e);
                    }
                }
            }
        }

        if let Err(e) = self
            .event_logging_adapter
            .clone()
            .start(&self.statsig_runtime)
            .await
        {
            log_error_to_statsig_and_console!(
                self.ops_stats.clone(),
                TAG,
                StatsigErr::UnstartedAdapter(format!("Failed to start event logging adapter: {e}"))
            );
        }

        let spec_info = self.spec_store.get_current_specs_info();
        let duration = start_time.elapsed().as_millis() as u64;

        self.set_default_environment_from_server();

        if self.options.wait_for_country_lookup_init.unwrap_or(false) {
            match init_country_lookup {
                Some(Ok(task_id)) => {
                    let _ = self
                        .statsig_runtime
                        .await_join_handle(INIT_IP_TAG, &task_id)
                        .await;
                }
                Some(Err(e)) => {
                    log_error_to_statsig_and_console!(
                        self.ops_stats.clone(),
                        TAG,
                        StatsigErr::UnstartedAdapter(format!(
                            "Failed to spawn country lookup task: {e}"
                        ))
                    );
                }
                _ => {}
            }
        }
        if self.options.wait_for_user_agent_init.unwrap_or(false) {
            match init_ua {
                Some(Ok(task_id)) => {
                    let _ = self
                        .statsig_runtime
                        .await_join_handle(INIT_UA_TAG, &task_id)
                        .await;
                }
                Some(Err(e)) => {
                    log_error_to_statsig_and_console!(
                        self.ops_stats.clone(),
                        TAG,
                        StatsigErr::UnstartedAdapter(format!(
                            "Failed to spawn user agent parser task: {e}"
                        ))
                    );
                }
                _ => {}
            }
        }

        let is_data_store_snapshot = self
            .id_lists_adapter
            .as_data_store_adapter
            .as_ref()
            .is_some_and(|adapter| adapter.supports_snapshot());
        let id_lists_failed = id_list_start_error.is_some();
        let error = if is_data_store_snapshot {
            id_list_start_error.or(init_res.clone().err())
        } else {
            init_res.clone().err()
        };

        let success = Self::start_background_tasks(
            self.statsig_runtime.clone(),
            self.id_lists_adapter.inner.clone(),
            self.specs_adapter.inner.clone(),
            self.event_logger.clone(),
            self.ops_stats.clone(),
            self.error_observer.clone(),
            self.diagnostics_observer.clone(),
            self.console_capture_observer.clone(),
            self.options.observability_client.clone(),
            self.background_task_epochs.clone(),
            self.background_tasks_started_pid.clone(),
            self.background_tasks_started_epoch.clone(),
            false,
        )
        .await;

        let init_success = success && !(is_data_store_snapshot && id_lists_failed);

        Ok(InitializeDetails::new(
            init_success,
            duration,
            spec_info,
            id_list_ready,
            error,
        ))
    }

    fn log_init_details(&self, init_details: &Result<InitializeDetails, StatsigErr>) {
        match init_details {
            Ok(details) => {
                self.log_init_finish(
                    details.init_success,
                    &None,
                    &details.duration_ms,
                    &self.spec_store.get_current_specs_info(),
                );
                if let Some(failure) = &details.failure_details {
                    log_error_to_statsig_and_console!(
                        self.ops_stats,
                        TAG,
                        StatsigErr::InitializationError(failure.reason.clone())
                    );
                }
            }
            Err(err) => {
                // we store errors on init details so we should never return error and thus do not need to log
                log_w!(TAG, "Initialization error: {:?}", err);
            }
        }
    }

    fn create_standard_eval_context<'a>(
        &'a self,
        user_internal: &'a StatsigUserInternal,
        data: &'a SpecStoreData,
        app_id: Option<&'a DynamicValue>,
        override_adapter: Option<&'a Arc<dyn OverrideAdapter>>,
        disable_exposure_logging: bool,
    ) -> EvaluatorContext<'a> {
        EvaluatorContext::new(
            user_internal,
            &data.values,
            IdListResolution::MapLookup(&data.id_lists),
            &self.hashing,
            app_id,
            override_adapter,
            self.should_user_third_party_parser(),
            Some(self),
            disable_exposure_logging,
        )
    }

    /// Re-evaluates a spec restricted to a single rule subset (targeting-only or
    /// override-only) and returns the resulting boolean value. Used by the
    /// persistent-assignment enforceTargeting / enforceOverrides gate to decide
    /// whether a sticky value should still be honored. Reuses the already-locked
    /// `SpecStoreData` so it never re-acquires the spec store lock.
    fn evaluate_rule_filter_bool(
        &self,
        user_internal: &StatsigUserInternal,
        data: &SpecStoreData,
        spec_name: &str,
        spec_type: &SpecType,
        filter: StickyRuleFilter,
    ) -> bool {
        let mut context = self.create_standard_eval_context(
            user_internal,
            data,
            data.values.app_id.as_ref(),
            self.override_adapter.as_ref(),
            true, // internal re-eval: never log exposures
        );

        match filter {
            StickyRuleFilter::Targeting => context.only_evaluate_targeting = true,
            StickyRuleFilter::Overrides => context.only_evaluate_overrides = true,
        }

        match Evaluator::evaluate(&mut context, spec_name, spec_type) {
            Ok(_) => context.result.bool_value,
            Err(e) => {
                log_w!(
                    TAG,
                    "enforce sticky re-eval failed for {}: {}",
                    spec_name,
                    e
                );
                false
            }
        }
    }

    /// Lock-acquiring wrapper around [`Self::evaluate_rule_filter_bool`] for the
    /// experiment sticky-apply paths, which do not otherwise hold the spec store
    /// lock. Invoked at most twice per get call, and only when an enforce flag is
    /// set and a sticky value was found. The layer paths instead reuse the lock
    /// they already hold — do not call this while holding the spec store lock.
    fn reeval_sticky_rule_filter(
        &self,
        user_internal: &StatsigUserInternal,
        spec_name: &str,
        spec_type: &SpecType,
        filter: StickyRuleFilter,
    ) -> bool {
        let data = read_lock_or_else!(self.spec_store.data, {
            log_error_to_statsig_and_console!(
                &self.ops_stats,
                TAG,
                StatsigErr::LockFailure(
                    "Failed to acquire spec store read lock for enforce sticky re-eval".to_string()
                )
            );
            // Fail open to the sticky value: "not overridden / not excluded by
            // targeting" matches the non-enforced behavior.
            return false;
        });

        self.evaluate_rule_filter_bool(user_internal, &data, spec_name, spec_type, filter)
    }

    fn create_gcir_eval_context<'a>(
        &'a self,
        user_internal: &'a StatsigUserInternal,
        data: &'a SpecStoreData,
        options: &'a ClientInitResponseOptions,
        app_id: Option<&'a DynamicValue>,
    ) -> EvaluatorContext<'a> {
        let override_adapter = match options.include_local_overrides {
            Some(true) => self.override_adapter.as_ref(),
            _ => None,
        };

        EvaluatorContext::new(
            user_internal,
            &data.values,
            IdListResolution::MapLookup(&data.id_lists),
            &self.hashing,
            app_id,
            override_adapter,
            self.should_user_third_party_parser(),
            None,
            true,
        )
    }

    fn evaluate_spec_raw(
        &self,
        user_internal: &StatsigUserInternal,
        spec_name: &str,
        spec_type: &SpecType,
        disable_exposure_logging: Option<bool>,
    ) -> (EvaluationDetails, Option<EvaluatorResult>) {
        self.ensure_background_tasks_running();

        let data = read_lock_or_else!(self.spec_store.data, {
            log_error_to_statsig_and_console!(
                &self.ops_stats,
                TAG,
                StatsigErr::LockFailure(
                    "Failed to acquire read lock for spec store data".to_string()
                )
            );
            return (EvaluationDetails::unrecognized_no_data(), None);
        });

        let mut context = self.create_standard_eval_context(
            user_internal,
            &data,
            data.values.app_id.as_ref(),
            self.override_adapter.as_ref(),
            disable_exposure_logging.unwrap_or(false),
        );

        match Self::evaluate_with_details(&mut context, &data, spec_name, spec_type) {
            Ok(eval_details) => (eval_details, Some(context.result)),
            Err(e) => {
                log_error_to_statsig_and_console!(
                    &self.ops_stats,
                    TAG,
                    StatsigErr::EvaluationError(e.to_string())
                );
                (EvaluationDetails::error(&e.to_string()), None)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_spec<T>(
        &self,
        user_internal: &StatsigUserInternal,
        spec_name: &str,
        make_empty_result: impl FnOnce(EvaluationDetails) -> T,
        make_result: impl FnOnce(EvaluatorResult, EvaluationDetails) -> T,
        spec_type: &SpecType,
        disable_exposure_logging: Option<bool>,
    ) -> T {
        self.ensure_background_tasks_running();

        let data = read_lock_or_else!(self.spec_store.data, {
            log_error_to_statsig_and_console!(
                &self.ops_stats,
                TAG,
                StatsigErr::LockFailure(
                    "Failed to acquire read lock for spec store data".to_string()
                )
            );
            return make_empty_result(EvaluationDetails::unrecognized_no_data());
        });

        let mut context = self.create_standard_eval_context(
            user_internal,
            &data,
            data.values.app_id.as_ref(),
            self.override_adapter.as_ref(),
            disable_exposure_logging.unwrap_or(false),
        );

        match Self::evaluate_with_details(&mut context, &data, spec_name, spec_type) {
            Ok(eval_details) => make_result(context.result, eval_details),
            Err(e) => {
                log_error_to_statsig_and_console!(
                    &self.ops_stats,
                    TAG,
                    StatsigErr::EvaluationError(e.to_string())
                );
                make_empty_result(EvaluationDetails::error(&e.to_string()))
            }
        }
    }

    fn evaluate_with_details(
        ctx: &mut EvaluatorContext,
        spec_store_data: &SpecStoreData,
        spec_name: &str,
        spec_type: &SpecType,
    ) -> Result<EvaluationDetails, StatsigErr> {
        let recognition = Evaluator::evaluate(ctx, spec_name, spec_type)?;

        if recognition == Recognition::Unrecognized {
            return Ok(EvaluationDetails::unrecognized(
                &spec_store_data.source,
                spec_store_data.values.time,
                spec_store_data.time_received_at,
            ));
        }

        if let Some(reason) = ctx.result.override_reason {
            return Ok(EvaluationDetails::recognized_but_overridden(
                spec_store_data.values.time,
                spec_store_data.time_received_at,
                reason,
                ctx.result.version,
            ));
        }

        Ok(EvaluationDetails::recognized(
            &spec_store_data.source,
            spec_store_data.values.time,
            spec_store_data.time_received_at,
            &ctx.result,
        ))
    }

    fn stringify_gcir_response<T: Serialize>(
        &self,
        input: Result<T, StatsigErr>,
        fallback: impl FnOnce() -> T,
        api_call: Option<ApiCallMarker>,
    ) -> String {
        let generated = input.is_ok();
        let value = match input {
            Ok(value) => value,
            Err(e) => {
                log_error_to_statsig_and_console!(
                    &self.ops_stats,
                    TAG,
                    StatsigErr::GCIRError(e.to_string())
                );
                fallback()
            }
        };
        // Serialization is part of this call's latency, so the marker ends after it.
        let serialized = serde_json::to_string(&value);
        self.end_api_call_with_success(api_call, generated && serialized.is_ok());
        serialized.unwrap_or_default()
    }

    fn get_gate_evaluation(
        &self,
        user_internal: &StatsigUserInternal,
        gate_name: &str,
        disable_exposure_logging: Option<bool>,
    ) -> (EvaluationDetails, Option<GateEvaluation>) {
        self.evaluate_spec(
            user_internal,
            gate_name,
            |eval_details| (eval_details, None),
            |mut result, eval_details| {
                let evaluation = result_to_gate_eval(gate_name, &mut result);
                (eval_details, Some(evaluation))
            },
            &SpecType::Gate,
            disable_exposure_logging,
        )
    }

    fn get_dynamic_config_impl(
        &self,
        user_internal: &StatsigUserInternal,
        config_name: &str,
        disable_exposure_logging: Option<bool>,
    ) -> DynamicConfig {
        self.evaluate_spec(
            user_internal,
            config_name,
            |eval_details| make_dynamic_config(config_name, None, eval_details),
            |mut result, eval_details| {
                let evaluation = result_to_dynamic_config_eval(config_name, &mut result);
                make_dynamic_config(config_name, Some(evaluation), eval_details)
            },
            &SpecType::DynamicConfig,
            disable_exposure_logging,
        )
    }

    fn get_experiment_impl(
        &self,
        user_internal: &StatsigUserInternal,
        experiment_name: &str,
        disable_exposure_logging: Option<bool>,
    ) -> Experiment {
        self.evaluate_spec(
            user_internal,
            experiment_name,
            |eval_details| make_experiment(experiment_name, None, eval_details),
            |mut result, eval_details| {
                let evaluation = result_to_experiment_eval(experiment_name, None, &mut result);
                make_experiment(experiment_name, Some(evaluation), eval_details)
            },
            &SpecType::Experiment,
            disable_exposure_logging,
        )
    }

    fn get_layer_impl(
        &self,
        user_internal: StatsigUserInternal,
        layer_name: &str,
        evaluation_options: LayerEvaluationOptions,
    ) -> Layer {
        let disable_exposure_logging = evaluation_options.disable_exposure_logging;

        if disable_exposure_logging {
            self.event_logger.increment_non_exposure_checks(layer_name);
        }

        let mut layer = self.evaluate_spec(
            &user_internal,
            layer_name,
            |eval_details| {
                make_layer(
                    user_internal.to_loggable(),
                    layer_name,
                    None,
                    eval_details,
                    None,
                    disable_exposure_logging,
                )
            },
            |mut result, eval_details| {
                let evaluation = result_to_layer_eval(layer_name, &mut result);
                let event_logger_ptr = Arc::downgrade(&self.event_logger);

                make_layer(
                    user_internal.to_loggable(),
                    layer_name,
                    Some(evaluation),
                    eval_details,
                    Some(event_logger_ptr),
                    disable_exposure_logging,
                )
            },
            &SpecType::Layer,
            Some(evaluation_options.disable_exposure_logging),
        );

        if self.persistent_values_manager.is_some() {
            match self
                .spec_store
                .data
                .try_read_for(crate::macros::LOCK_TIMEOUT)
            {
                Some(data) => {
                    let reeval = |name: &str, spec_type: &SpecType, filter: StickyRuleFilter| {
                        self.evaluate_rule_filter_bool(
                            &user_internal,
                            &data,
                            name,
                            spec_type,
                            filter,
                        )
                    };
                    layer = PersistentValuesManager::try_apply_sticky_value_to_layer(
                        &self.persistent_values_manager,
                        &user_internal,
                        &evaluation_options,
                        &data,
                        layer,
                        &reeval,
                    );
                }
                None => {
                    log_error_to_statsig_and_console!(
                        &self.ops_stats,
                        TAG,
                        StatsigErr::LockFailure(
                            "Failed to acquire spec store read lock for layer sticky apply"
                                .to_string()
                        )
                    );
                }
            }
        }

        self.emit_layer_evaluated(&layer);

        layer
    }

    fn internalize_user<'s, 'u>(&'s self, user: &'u StatsigUser) -> StatsigUserInternal<'s, 'u> {
        // This is the shared entry point for user-scoped evaluations and
        // event logging. Recover before any operation can touch inherited
        // spec or event-queue state in a forked child.
        self.ensure_background_tasks_running();
        StatsigUserInternal::new(user, Some(self))
    }

    fn set_default_environment_from_server(&self) {
        let data = read_lock_or_else!(self.spec_store.data, {
            return;
        });

        if let Some(default_env) = data.values.default_environment.as_ref() {
            let env_map = HashMap::from([("tier".to_string(), dyn_value!(default_env.as_str()))]);
            self.fallback_environment.store(Some(Arc::new(env_map)));
        }
    }

    fn log_init_finish(
        &self,
        success: bool,
        error_message: &Option<String>,
        duration_ms: &u64,
        specs_info: &SpecsInfo,
    ) {
        let is_store_populated = specs_info.source != SpecsSource::NoValues;
        let source_str = specs_info.source.to_string();
        let metadata = StatsigMetadata::get_metadata();

        let event = ObservabilityEvent::new_event(
            MetricType::Dist,
            "initialization".to_string(),
            *duration_ms as f64,
            Some(HashMap::from([
                ("init_success".to_owned(), success.to_string()),
                ("source".to_owned(), source_str.clone()),
                ("store_populated".to_owned(), is_store_populated.to_string()),
                (
                    "sdk_key".to_owned(),
                    get_loggable_sdk_key(self.sdk_key.as_str()),
                ),
                ("sdk_type".to_owned(), metadata.sdk_type),
                ("sdk_version".to_owned(), metadata.sdk_version),
                (
                    "init_source_api".to_owned(),
                    specs_info.source_api.clone().unwrap_or_default(),
                ),
            ])),
        );

        self.ops_stats.log(event);
        self.ops_stats.add_marker(
            {
                let marker = Marker::new(KeyType::Overall, ActionType::End, None)
                    .with_is_success(success)
                    .with_config_spec_ready(specs_info.source != SpecsSource::NoValues)
                    .with_source(source_str);

                if let Some(msg) = &error_message {
                    marker.with_message(msg.to_string())
                } else {
                    marker
                }
            },
            ContextType::Initialize,
        );
        self.ops_stats
            .enqueue_diagnostics_event(None, ContextType::Initialize);
    }

    fn should_user_third_party_parser(&self) -> bool {
        self.options.use_third_party_ua_parser.unwrap_or(false)
    }
}

fn initialize_event_logging_adapter(
    sdk_key: &str,
    options: &StatsigOptions,
) -> Arc<dyn EventLoggingAdapter> {
    options
        .event_logging_adapter
        .clone()
        .unwrap_or_else(|| Arc::new(StatsigHttpEventLoggingAdapter::new(sdk_key, Some(options))))
}

fn initialize_specs_adapter(
    sdk_key: &str,
    data_store_key: &str,
    options: &StatsigOptions,
) -> SpecsAdapterHousing {
    if let Some(adapter) = options.specs_adapter.clone() {
        log_d!(TAG, "Using provided SpecsAdapter: {}", sdk_key);
        return SpecsAdapterHousing {
            inner: adapter,
            as_default_adapter: None,
        };
    }

    if let Some(adapter_config) = options.spec_adapters_config.clone() {
        let adapter = Arc::new(StatsigCustomizedSpecsAdapter::new_from_config(
            sdk_key,
            data_store_key,
            adapter_config,
            options,
        ));

        return SpecsAdapterHousing {
            inner: adapter,
            as_default_adapter: None,
        };
    }

    if let Some(data_store) = options.data_store.clone() {
        let adapter = Arc::new(StatsigCustomizedSpecsAdapter::new_from_data_store(
            sdk_key,
            data_store_key,
            data_store,
            options,
        ));

        return SpecsAdapterHousing {
            inner: adapter,
            as_default_adapter: None,
        };
    }

    let adapter = Arc::new(StatsigHttpSpecsAdapter::new(sdk_key, Some(options), None));

    SpecsAdapterHousing {
        inner: adapter.clone(),
        as_default_adapter: Some(adapter),
    }
}

fn initialize_id_lists_adapter(
    sdk_key: &str,
    hashing: Arc<HashUtil>,
    options: &StatsigOptions,
) -> IdListsAdapterHousing {
    if !options.enable_id_lists.unwrap_or(false) {
        return IdListsAdapterHousing {
            inner: None,
            as_default_adapter: None,
            as_data_store_adapter: None,
        };
    }

    if let Some(id_lists_adapter) = options.id_lists_adapter.clone() {
        return IdListsAdapterHousing {
            inner: Some(id_lists_adapter),
            as_default_adapter: None,
            as_data_store_adapter: None,
        };
    }

    if let Some(data_store) = options.data_store.clone() {
        let adapter = Arc::new(StatsigDataStoreIdListsAdapter::new(
            sdk_key, hashing, options, data_store,
        ));
        return IdListsAdapterHousing {
            inner: Some(adapter.clone()),
            as_default_adapter: None,
            as_data_store_adapter: Some(adapter),
        };
    }

    let adapter = Arc::new(StatsigHttpIdListsAdapter::new(sdk_key, options));

    IdListsAdapterHousing {
        inner: Some(adapter.clone()),
        as_default_adapter: Some(adapter),
        as_data_store_adapter: None,
    }
}

struct IdListsAdapterHousing {
    inner: Option<Arc<dyn IdListsAdapter>>,
    as_default_adapter: Option<Arc<StatsigHttpIdListsAdapter>>,
    as_data_store_adapter: Option<Arc<StatsigDataStoreIdListsAdapter>>,
}

struct SpecsAdapterHousing {
    inner: Arc<dyn SpecsAdapter>,
    as_default_adapter: Option<Arc<StatsigHttpSpecsAdapter>>,
}

fn setup_ops_stats(
    sdk_key: &str,
    statsig_runtime: Arc<StatsigRuntime>,
    error_observer: &Arc<dyn OpsStatsEventObserver>,
    diagnostics_observer: &Arc<dyn OpsStatsEventObserver>,
    console_capture_observer: &Arc<dyn OpsStatsEventObserver>,
    external_observer: &Option<Weak<dyn ObservabilityClient>>,
) -> Arc<OpsStatsForInstance> {
    let ops_stat = OPS_STATS.get_for_instance(sdk_key);
    subscribe_ops_stats(
        statsig_runtime,
        &ops_stat,
        error_observer,
        diagnostics_observer,
        console_capture_observer,
        external_observer,
        true,
    );

    ops_stat
}

#[allow(clippy::too_many_arguments)]
fn subscribe_ops_stats(
    statsig_runtime: Arc<StatsigRuntime>,
    ops_stat: &Arc<OpsStatsForInstance>,
    error_observer: &Arc<dyn OpsStatsEventObserver>,
    diagnostics_observer: &Arc<dyn OpsStatsEventObserver>,
    console_capture_observer: &Arc<dyn OpsStatsEventObserver>,
    external_observer: &Option<Weak<dyn ObservabilityClient>>,
    initialize_external_client: bool,
) -> bool {
    let mut success = true;
    success &= ops_stat.subscribe(statsig_runtime.clone(), Arc::downgrade(error_observer));
    success &= ops_stat.subscribe(
        statsig_runtime.clone(),
        Arc::downgrade(diagnostics_observer),
    );
    success &= ops_stat.subscribe(
        statsig_runtime.clone(),
        Arc::downgrade(console_capture_observer),
    );
    if let Some(ob_client) = external_observer {
        if let Some(client) = ob_client.upgrade() {
            if initialize_external_client {
                client.init();
            }
            let as_observer = client.to_ops_stats_event_observer();
            success &= ops_stat.subscribe(statsig_runtime, Arc::downgrade(&as_observer));
        }
    }

    success
}

#[cfg(test)]
#[path = "statsig_id_list_source_tests.rs"]
mod id_list_source_tests;

#[cfg(test)]
#[path = "statsig_id_list_recovery_tests.rs"]
mod id_list_recovery_tests;

impl Statsig {
    pub fn seal_exposure_delivery(&self) {
        self.event_logger.prepare_standard_queue_for_flush();
        if let Some(route) = &self.event_logger.exposure_delivery {
            route.seal();
        }
    }

    pub fn get_exposure_delivery_stats(&self) -> serde_json::Value {
        self.event_logger
            .exposure_delivery
            .as_ref()
            .map_or(serde_json::Value::Null, |r| r.stats())
    }
    pub fn flush_exposures(
        &self,
        timeout: Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = serde_json::Value> + Send>> {
        self.event_logger.prepare_standard_queue_for_flush();
        match &self.event_logger.exposure_delivery {
            Some(route) => Box::pin(route.flush(timeout)),
            None => Box::pin(async {
                serde_json::json!({"watermark":0,"accepted":0,"pending":0,"terminalUnaccepted":0,"deadlineExpired":false})
            }),
        }
    }
}

impl Statsig {
    /// For the HTTP queue, `retainedBytes` is a conservative wire-size estimate for
    /// pending exposures. Once drained, batches retain their exact serialized event
    /// bytes through retries and in-flight delivery. The count excludes HTTP envelopes.
    pub fn get_delivery_queue_stats(&self) -> serde_json::Value {
        self.event_logger.delivery_queue_stats()
    }
    /// Flush HTTP events. With default delivery this includes customer events;
    /// with an exposure adapter the HTTP queue carries SDK diagnostics.
    pub async fn flush_diagnostics(&self, timeout: Duration) -> Result<(), StatsigErr> {
        self.ensure_background_tasks_running();
        match tokio::time::timeout(
            timeout,
            self.event_logger.flush_observed_http(&self.statsig_runtime),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(StatsigErr::LogEventError(
                "HTTP queue flush deadline expired".into(),
            )),
        }
    }
}

#[cfg(test)]
mod exposure_shutdown_tests {
    use super::*;

    #[tokio::test]
    async fn dropping_sdk_releases_route_and_unresolved_adapter_on_shared_runtime() {
        let other_sdk = Statsig::new("secret-other", None);
        assert_unresolved_route_released(true).await;
        assert_unresolved_route_released(false).await;
        drop(other_sdk);
    }

    async fn assert_unresolved_route_released(explicit_shutdown: bool) {
        struct Never(tokio::sync::Notify);
        #[async_trait::async_trait]
        impl ExposureAdapter for Never {
            async fn send(&self, _: Vec<serde_json::Value>) -> bool {
                self.0.notify_one();
                std::future::pending().await
            }
        }

        let adapter = Arc::new(Never(tokio::sync::Notify::new()));
        let sdk = Statsig::builder("secret-test")
            .exposure_adapter(adapter.clone())
            .build();
        let route = Arc::downgrade(sdk.event_logger.exposure_delivery.as_ref().unwrap());
        sdk.log_event(&StatsigUser::with_user_id("user"), "event", None, None);
        tokio::time::timeout(Duration::from_secs(2), adapter.0.notified())
            .await
            .unwrap();
        let weak_adapter = Arc::downgrade(&adapter);
        drop(adapter);

        if explicit_shutdown {
            let _ = sdk.shutdown_with_timeout(Duration::from_millis(10)).await;
            let stats = sdk.get_exposure_delivery_stats();
            assert_eq!(stats["terminalUnaccepted"], 1);
            assert_eq!(stats["inFlightCount"], 0);
        }
        drop(sdk);
        tokio::time::timeout(Duration::from_secs(2), async {
            while route.upgrade().is_some() || weak_adapter.upgrade().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("shutdown worker retained the route or adapter after SDK drop");
    }
}
