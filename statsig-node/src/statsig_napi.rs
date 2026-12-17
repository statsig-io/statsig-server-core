use crate::gcir_options_napi::ClientInitResponseOptions;
use crate::observability_client_napi::ObservabilityClient;
use crate::raw_evaluation_compat_napi::{
    raw_dynamic_config_to_js_object, raw_experiment_to_js_object, raw_gate_to_js_object,
    raw_layer_to_js_object, string_to_js_object, LayerParamExposureData,
};
use crate::statsig_core_api_options_napi::{
    DynamicConfigEvaluationOptionsNapi, ExperimentEvaluationOptionsNapi,
    FeatureGateEvaluationOptionsNapi, LayerEvaluationOptionsNapi,
    ParameterStoreEvaluationOptionsNapi,
};
use crate::statsig_metadata_napi;
use crate::statsig_options_napi::StatsigOptions;
use crate::statsig_result::StatsigResult;
use crate::statsig_types_napi::{ExperimentGroupsResult, ParameterStore};
use crate::statsig_user_napi::StatsigUser;
use napi::bindgen_prelude::*;
use napi::JsObject;
use napi_derive::napi;
use parking_lot::Mutex;
use serde_json::Value;
use statsig_rust::console_capture::console_log_line_levels::StatsigLogLineLevel;
use statsig_rust::{
    console_capture::console_capture_instances::CONSOLE_CAPTURE_REGISTRY, log_d, log_e,
    Statsig as StatsigActual,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const TAG: &str = "StatsigNapi";

fn extract_typed_event_metadata(metadata: Option<Value>) -> Option<HashMap<String, Value>> {
    let Some(Value::Object(map)) = metadata else {
        return None;
    };

    Some(map.into_iter().collect())
}

#[napi]
pub fn statsig_capture_log_line(
    level: String,
    payload: Vec<String>,
    sdk_key: String,
    stack_trace: Option<String>,
) {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    CONSOLE_CAPTURE_REGISTRY.enqueue_console_capture_event(
        &sdk_key,
        level,
        payload,
        timestamp,
        stack_trace,
    );
}

#[napi]
pub struct StatsigNapiInternal {
    pub(crate) inner: Arc<StatsigActual>,
    observability_client: Mutex<Option<Arc<ObservabilityClient>>>,
}

#[napi]
impl StatsigNapiInternal {
    #[napi(constructor)]
    pub fn new(env: Env, sdk_key: String, options: Option<StatsigOptions>) -> Self {
        within_runtime_if_available(|| {
            log_d!(TAG, "StatsigNapi new");

            statsig_metadata_napi::update_statsig_metadata(Some(env));

            let mut builder = StatsigActual::builder(sdk_key);
            let mut obs_client = None;
            if let Some(mut opts) = options {
                if let Some(adapter) = opts.exposure_adapter.take() {
                    builder = builder.exposure_adapter(Arc::new(adapter));
                }
                let (inner_opts, client) = opts.safe_convert_to_inner();
                if let Some(inner_opts) = inner_opts {
                    builder = builder.options(inner_opts);
                }
                obs_client = client;
            }

            Self {
                inner: Arc::new(builder.build()),
                observability_client: Mutex::new(obs_client),
            }
        })
    }

    #[napi]
    pub async fn initialize(&self) -> StatsigResult {
        if let Err(e) = self.inner.initialize().await {
            log_e!(TAG, "Failed to initialize Statsig: {}", e);
            return StatsigResult {
                is_success: false,
                error: Some(e.to_string()),
            };
        }

        StatsigResult {
            is_success: true,
            error: None,
        }
    }

    #[napi(ts_return_type = "Promise<StatsigResult>")]
    pub fn shutdown(&self, env: Env, timeout_ms: Option<u32>) -> napi::Result<JsObject> {
        // Seal on the JS invocation, before returning the Promise to the caller.
        self.inner.seal_exposure_delivery();
        let obs_client = match self
            .observability_client
            .try_lock_for(Duration::from_secs(5))
        {
            Some(mut lock) => lock.take(),
            None => {
                log_e!(TAG, "Failed to lock observability client");
                None
            }
        };
        let inner = self.inner.clone();
        let timeout = Duration::from_millis(timeout_ms.unwrap_or(3000) as u64);
        #[allow(deprecated)]
        env.execute_tokio_future(
            async move {
                let result = match inner.shutdown_with_timeout(timeout).await {
                    Ok(_) => StatsigResult::success(),
                    Err(e) => StatsigResult::error(e.to_string()),
                };
                drop(obs_client);
                Ok(result)
            },
            |_, result| Ok(result),
        )
    }

    /// Experimental snapshot of HTTP and adapter queue counters.
    #[napi(ts_return_type = "DeliveryQueueStats")]
    pub fn get_delivery_queue_stats(&self) -> Value {
        self.inner.get_delivery_queue_stats()
    }

    /// Experimental. Flushes HTTP events, including customer events when using default delivery.
    #[napi]
    pub async fn flush_diagnostics(&self, timeout_ms: Option<u32>) -> StatsigResult {
        match self
            .inner
            .flush_diagnostics(Duration::from_millis(timeout_ms.unwrap_or(3000) as u64))
            .await
        {
            Ok(()) => StatsigResult::success(),
            Err(error) => StatsigResult::error(error.to_string()),
        }
    }

    /// Experimental snapshot of adapter delivery counters.
    #[napi(ts_return_type = "ExposureDeliveryStats | null")]
    pub fn get_exposure_delivery_stats(&self) -> Value {
        self.inner.get_exposure_delivery_stats()
    }

    /// Experimental flush of pending exposure adapter records.
    #[napi(ts_return_type = "Promise<ExposureFlushResult>")]
    pub fn flush_exposures(&self, env: Env, timeout_ms: Option<u32>) -> napi::Result<JsObject> {
        let future = self
            .inner
            .flush_exposures(Duration::from_millis(timeout_ms.unwrap_or(3000) as u64));
        #[allow(deprecated)]
        env.execute_tokio_future(async move { Ok(future.await) }, |_, value| Ok(value))
    }

    #[napi]
    pub async fn flush_events(&self) -> StatsigResult {
        self.inner.flush_events().await;
        StatsigResult::success()
    }

    #[napi]
    pub fn log_event(
        &self,
        user: &StatsigUser,
        event_name: String,
        #[napi(ts_arg_type = "string | number | null")] value: Option<serde_json::Value>,
        #[napi(
            ts_arg_type = "Record<string, string | number | boolean | null | undefined> | null | undefined"
        )]
        metadata: Option<serde_json::Value>,
    ) {
        let metadata = extract_typed_event_metadata(metadata);
        match value {
            Some(Value::Number(num)) => {
                let num = match num.as_f64() {
                    Some(num) => num,
                    None => {
                        log_e!(TAG, "Failed to convert number {} to f64", num);
                        return;
                    }
                };

                self.inner.log_event_with_number_and_typed_metadata(
                    user.as_inner(),
                    &event_name,
                    Some(num),
                    metadata,
                )
            }
            Some(Value::String(s)) => self.inner.log_event_with_typed_metadata(
                user.as_inner(),
                &event_name,
                Some(s),
                metadata,
            ),
            _ => self.inner.log_event_with_typed_metadata(
                user.as_inner(),
                &event_name,
                None,
                metadata,
            ),
        }
    }

    #[napi]
    pub fn forward_log_line_event(
        &self,
        user: &StatsigUser,
        #[napi(ts_arg_type = "'trace' | 'debug' |'log' | 'info' | 'warn' | 'error'")]
        log_level: String,
        value: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) {
        let level = StatsigLogLineLevel::from_string(&log_level);
        let Some(level) = level else {
            log_e!(TAG, "Invalid log level: {}", log_level);
            return;
        };

        self.inner
            .forward_log_line_event(user.as_inner(), level, value, metadata);
    }

    #[napi]
    pub fn check_gate(
        &self,
        user: &StatsigUser,
        gate_name: String,
        options: Option<FeatureGateEvaluationOptionsNapi>,
    ) -> bool {
        self.inner.check_gate_with_options(
            user.as_inner(),
            &gate_name,
            options.map(|opts| opts.into()).unwrap_or_default(),
        )
    }

    #[napi(
        js_name = "__INTERNAL_getFeatureGate",
        ts_return_type = "Record<string, unknown>"
    )]
    pub fn __internal_get_feature_gate(
        &self,
        env: Env,
        user: &StatsigUser,
        feature_name: String,
        options: Option<FeatureGateEvaluationOptionsNapi>,
    ) -> napi::Result<JsObject> {
        self.inner.use_raw_feature_gate_with_options(
            user.as_inner(),
            &feature_name,
            options.map(|opts| opts.into()).unwrap_or_default(),
            |raw| raw_gate_to_js_object(&env, raw),
        )
    }

    #[napi]
    pub fn get_fields_needed_for_gate(&self, gate_name: String) -> Vec<String> {
        self.inner.get_fields_needed_for_gate(gate_name.as_str())
    }

    #[napi(
        js_name = "__INTERNAL_getDynamicConfig",
        ts_return_type = "Record<string, unknown>"
    )]
    pub fn __internal_get_dynamic_config(
        &self,
        env: Env,
        user: &StatsigUser,
        config_name: String,
        options: Option<DynamicConfigEvaluationOptionsNapi>,
    ) -> napi::Result<JsObject> {
        self.inner.use_raw_dynamic_config_with_options(
            user.as_inner(),
            &config_name,
            options.map(|opts| opts.into()).unwrap_or_default(),
            |raw| raw_dynamic_config_to_js_object(&env, raw),
        )
    }

    #[napi]
    pub fn get_fields_needed_for_dynamic_config(&self, config_name: String) -> Vec<String> {
        self.inner
            .get_fields_needed_for_dynamic_config(config_name.as_str())
    }

    #[napi(
        js_name = "__INTERNAL_getExperiment",
        ts_return_type = "Record<string, unknown>"
    )]
    pub fn __internal_get_experiment(
        &self,
        env: Env,
        user: &StatsigUser,
        experiment_name: String,
        options: Option<ExperimentEvaluationOptionsNapi>,
    ) -> napi::Result<JsObject> {
        self.inner.use_raw_experiment_with_options(
            user.as_inner(),
            &experiment_name,
            options.map(|opts| opts.into()).unwrap_or_default(),
            |raw| raw_experiment_to_js_object(&env, raw),
        )
    }

    #[napi(
        js_name = "__INTERNAL_getExperimentByGroupName",
        ts_return_type = "Record<string, unknown>"
    )]
    pub fn __internal_get_experiment_by_group_name(
        &self,
        env: Env,
        experiment_name: String,
        group_name: String,
    ) -> napi::Result<JsObject> {
        string_to_js_object(
            &env,
            &self
                .inner
                .get_raw_experiment_by_group_name(&experiment_name, &group_name),
        )
    }

    #[napi(
        js_name = "__INTERNAL_getExperimentByGroupIdAdvanced",
        ts_return_type = "Record<string, unknown>"
    )]
    pub fn __internal_get_experiment_by_group_id_advanced(
        &self,
        env: Env,
        experiment_name: String,
        group_id: String,
    ) -> napi::Result<JsObject> {
        string_to_js_object(
            &env,
            &self
                .inner
                .get_raw_experiment_by_group_id_advanced(&experiment_name, &group_id),
        )
    }

    #[napi]
    pub fn get_fields_needed_for_experiment(&self, experiment_name: String) -> Vec<String> {
        self.inner
            .get_fields_needed_for_experiment(experiment_name.as_str())
    }

    #[napi]
    pub fn get_experiment_groups(&self, experiment_name: String) -> ExperimentGroupsResult {
        ExperimentGroupsResult::from(self.inner.get_experiment_groups(experiment_name.as_str()))
    }

    #[napi(
        js_name = "__INTERNAL_getLayer",
        ts_return_type = "Record<string, unknown>"
    )]
    pub fn __internal_get_layer(
        &self,
        env: Env,
        user: &StatsigUser,
        layer_name: String,
        options: Option<LayerEvaluationOptionsNapi>,
    ) -> napi::Result<JsObject> {
        self.inner.use_raw_layer_with_options(
            user.as_inner(),
            &layer_name,
            options.map(|opts| opts.into()).unwrap_or_default(),
            |raw| raw_layer_to_js_object(&env, raw),
        )
    }

    #[napi(js_name = "__INTERNAL_logLayerParamExposure")]
    pub fn __internal_log_layer_param_exposure(
        &self,
        raw: &LayerParamExposureData,
        param_name: String,
    ) {
        self.inner
            .log_layer_param_exposure_from_partial_raw(raw.inner.clone(), param_name);
    }

    #[napi]
    pub fn get_fields_needed_for_layer(&self, layer_name: String) -> Vec<String> {
        self.inner.get_fields_needed_for_layer(layer_name.as_str())
    }

    #[napi]
    pub fn identify(&self, user: &StatsigUser) {
        self.inner.identify(user.as_inner());
    }

    #[napi]
    pub fn get_parameter_store<'a, 'b: 'a, 'c: 'a>(
        &'b self,
        user: &'c StatsigUser,
        parameter_store_name: String,
        options: Option<ParameterStoreEvaluationOptionsNapi>,
    ) -> ParameterStore<'a> {
        let inner = self.inner.get_parameter_store_with_options(
            &parameter_store_name,
            options.map(|opts| opts.into()).unwrap_or_default(),
        );
        ParameterStore {
            name: parameter_store_name,
            user,
            inner,
        }
    }

    #[napi]
    pub fn get_client_initialize_response(
        &self,
        user: &StatsigUser,
        options: Option<ClientInitResponseOptions>,
    ) -> String {
        match options {
            Some(options) => self
                .inner
                .get_client_init_response_with_options_as_string(user.as_inner(), &options.into()),
            None => self
                .inner
                .get_client_init_response_as_string(user.as_inner()),
        }
    }

    #[napi]
    pub fn manually_log_feature_gate_exposure(&self, user: &StatsigUser, gate_name: String) {
        self.inner
            .manually_log_gate_exposure(user.as_inner(), &gate_name);
    }

    #[napi]
    pub fn manually_log_dynamic_config_exposure(&self, user: &StatsigUser, config_name: String) {
        self.inner
            .manually_log_dynamic_config_exposure(user.as_inner(), &config_name);
    }

    #[napi]
    pub fn manually_log_experiment_exposure(&self, user: &StatsigUser, experiment_name: String) {
        self.inner
            .manually_log_experiment_exposure(user.as_inner(), &experiment_name);
    }

    #[napi]
    pub fn manually_log_layer_param_exposure(
        &self,
        user: &StatsigUser,
        layer_name: String,
        param_name: String,
    ) {
        self.inner
            .manually_log_layer_parameter_exposure(user.as_inner(), &layer_name, param_name);
    }

    #[napi]
    pub fn override_gate(&self, gate_name: String, value: bool, id: Option<String>) {
        self.inner.override_gate(&gate_name, value, id.as_deref());
    }

    #[napi]
    pub fn override_dynamic_config(
        &self,
        config_name: String,
        value: HashMap<String, Value>,
        id: Option<String>,
    ) {
        self.inner
            .override_dynamic_config(&config_name, value, id.as_deref());
    }

    #[napi]
    pub fn override_experiment(
        &self,
        experiment_name: String,
        value: HashMap<String, Value>,
        id: Option<String>,
    ) {
        self.inner
            .override_experiment(&experiment_name, value, id.as_deref());
    }

    #[napi]
    pub fn override_experiment_by_group_name(
        &self,
        experiment_name: String,
        group_name: String,
        id: Option<String>,
    ) {
        self.inner
            .override_experiment_by_group_name(&experiment_name, &group_name, id.as_deref());
    }

    #[napi]
    pub fn override_layer(
        &self,
        layer_name: String,
        value: HashMap<String, Value>,
        id: Option<String>,
    ) {
        self.inner.override_layer(&layer_name, value, id.as_deref());
    }

    #[napi]
    pub fn override_parameter_store(
        &self,
        parameter_store_name: String,
        value: HashMap<String, Value>,
        id: Option<String>,
    ) {
        self.inner
            .override_parameter_store(&parameter_store_name, value, id.as_deref());
    }

    #[napi]
    pub fn remove_gate_override(&self, gate_name: String, id: Option<String>) {
        self.inner.remove_gate_override(&gate_name, id.as_deref());
    }

    #[napi]
    pub fn remove_dynamic_config_override(&self, config_name: String, id: Option<String>) {
        self.inner
            .remove_dynamic_config_override(&config_name, id.as_deref());
    }

    #[napi]
    pub fn remove_experiment_override(&self, experiment_name: String, id: Option<String>) {
        self.inner
            .remove_experiment_override(&experiment_name, id.as_deref());
    }

    #[napi]
    pub fn remove_layer_override(&self, layer_name: String, id: Option<String>) {
        self.inner.remove_layer_override(&layer_name, id.as_deref());
    }

    #[napi]
    pub fn remove_parameter_store_override(
        &self,
        parameter_store_name: String,
        id: Option<String>,
    ) {
        self.inner
            .remove_parameter_store_override(&parameter_store_name, id.as_deref());
    }

    #[napi]
    pub fn remove_all_overrides(&self) {
        self.inner.remove_all_overrides();
    }

    #[napi]
    pub fn get_feature_gate_list(&self) -> Vec<String> {
        self.inner.get_feature_gate_list()
    }

    #[napi]
    pub fn get_dynamic_config_list(&self) -> Vec<String> {
        self.inner.get_dynamic_config_list()
    }

    #[napi]
    pub fn get_experiment_list(&self) -> Vec<String> {
        self.inner.get_experiment_list()
    }

    #[napi]
    pub fn get_autotune_list(&self) -> Vec<String> {
        self.inner.get_autotune_list()
    }

    #[napi]
    pub fn get_parameter_store_list(&self) -> Vec<String> {
        self.inner.get_parameter_store_list()
    }

    #[napi]
    pub fn get_layer_list(&self) -> Vec<String> {
        self.inner.get_layer_list()
    }

    #[napi]
    pub fn __get_parsed_user_agent_value_for_user(
        &self,
        user: &StatsigUser,
    ) -> Option<HashMap<String, Option<String>>> {
        self.inner
            .__get_parsed_user_agent_value(user.as_inner())
            .map(|v| {
                HashMap::from([
                    (
                        "os_name".to_string(),
                        v.os_name.map(|v| v.unperformant_to_string()),
                    ),
                    (
                        "os_version".to_string(),
                        v.os_version.map(|v| v.unperformant_to_string()),
                    ),
                    (
                        "browser_name".to_string(),
                        v.browser_name.map(|v| v.unperformant_to_string()),
                    ),
                    (
                        "browser_version".to_string(),
                        v.browser_version.map(|v| v.unperformant_to_string()),
                    ),
                ])
            })
    }
}
