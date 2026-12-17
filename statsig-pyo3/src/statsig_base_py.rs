use crate::exposure_adapter_py::PythonExposureAdapter;
use crate::pyo_utils::py_dict_to_json_value_map;
use crate::raw_evaluation_compat_py::{
    raw_dynamic_config_to_py_dict, raw_experiment_to_py_dict, raw_gate_to_py_dict,
    raw_layer_to_py_dict, LayerParamExposureDataPy,
};
use crate::safe_gil::SafeGil;
use crate::statsig_options_py::{safe_convert_to_statsig_options, StatsigOptionsPy};
use crate::statsig_persistent_storage_override_adapter_py::convert_dict_to_user_persisted_values;
use crate::statsig_types_py::{
    InitializeDetailsPy, ParameterStoreEvaluationOptionsPy, ParameterStorePy,
};
use crate::{
    statsig_types_py::{
        DynamicConfigEvaluationOptionsPy, ExperimentEvaluationOptionsPy,
        FeatureGateEvaluationOptionsPy, LayerEvaluationOptionsPy,
    },
    statsig_user_py::StatsigUserPy,
};
use parking_lot::Mutex;
use pyo3::{
    call::PyCallArgs,
    exceptions::PyValueError,
    prelude::*,
    types::{PyDict, PyModule},
};
use pyo3_stub_gen::derive::*;
use serde_json::Value;
use statsig_rust::{
    log_e,
    sdk_event_emitter::{SdkEventEmitter, SubscriptionID},
    ClientInitResponseOptions, DynamicConfigEvaluationOptions, ExperimentEvaluationOptions,
    FeatureGateEvaluationOptions, HashAlgorithm, LayerEvaluationOptions, ObservabilityClient,
    ParameterStoreEvaluationOptions, Statsig, UserPersistedValues,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const TAG: &str = stringify!(StatsigBasePy);

#[gen_stub_pyclass]
#[pyclass(module = "statsig_python_core", subclass)]
pub struct StatsigBasePy {
    inner: Arc<Statsig>,
    has_exposure_adapter: bool,
    observability_client: Mutex<Option<Arc<dyn ObservabilityClient>>>,
}

#[gen_stub_pymethods]
#[pymethods]
impl StatsigBasePy {
    #[new]
    #[pyo3(signature = (sdk_key, options=None))]
    pub fn new(sdk_key: &str, options: Option<StatsigOptionsPy>, py: Python) -> Self {
        let mut builder = Statsig::builder(sdk_key);
        let mut options = options;
        let callback = options
            .as_mut()
            .and_then(|opts| opts.exposure_adapter.take());
        let has_exposure_adapter = callback.is_some();
        if let Some(callback) = callback {
            builder = builder.exposure_adapter(Arc::new(PythonExposureAdapter::new(callback)));
        }
        let (opts, ob_client) = safe_convert_to_statsig_options(py, options);
        if let Some(opts) = opts {
            builder = builder.options(opts);
        }

        Self {
            inner: Arc::new(builder.build()),
            has_exposure_adapter,
            observability_client: Mutex::new(ob_client),
        }
    }

    pub fn initialize(&self, py: Python) -> PyResult<Py<PyAny>> {
        let (completion_event, event_clone) = get_completion_event(py)?;

        let inst = self.inner.clone();
        let spawn_result = self.inner.statsig_runtime.spawn(TAG, |_| async move {
            if let Err(e) = inst.initialize().await {
                log_e!(TAG, "Failed to initialize Statsig: {}", e);
            }

            SafeGil::run(|py| {
                let py = match py {
                    Some(py) => py,
                    None => return,
                };

                call_completion_event(&event_clone, py);
            });
        });

        if let Err(e) = spawn_result {
            log_e!(TAG, "Failed to spawn statsig initialize task: {e}");
            call_completion_event(&completion_event, py);
        }

        Ok(completion_event)
    }

    pub fn initialize_with_details(&self, py: Python) -> PyResult<Py<PyAny>> {
        let (future, future_clone) = create_python_future(py)?;

        let inst = self.inner.clone();
        let spawn_result = self.inner.statsig_runtime.spawn(TAG, |_| async move {
            let result = inst.initialize_with_details().await;

            SafeGil::run(|py| {
                let py = match py {
                    Some(py) => py,
                    None => return,
                };

                match result {
                    Ok(details) => {
                        let py_details = InitializeDetailsPy::from(details);
                        call_completion_future(&future_clone, py, (py_details,));
                    }
                    Err(e) => {
                        let error_details = InitializeDetailsPy::from_error(
                            "initialize_failed",
                            Some(e.to_string()),
                        );
                        call_completion_future(&future_clone, py, (error_details,));
                    }
                };
            });
        });

        if let Err(e) = spawn_result {
            log_e!(
                TAG,
                "Failed to spawn statsig initialize with details task: {e}"
            );
            let error_details =
                InitializeDetailsPy::from_error("initialize_failed", Some(e.to_string()));
            call_completion_future(&future, py, (error_details,));
        }

        Ok(future)
    }

    pub fn get_initialize_details(&self) -> PyResult<InitializeDetailsPy> {
        let details = self.inner.get_initialize_details();
        let py_details = InitializeDetailsPy::from(details);
        Ok(py_details)
    }

    pub fn is_initialized(&self) -> bool {
        self.inner.is_initialized()
    }

    #[pyo3(name = "_INTERNAL_restart_background_tasks_after_fork")]
    #[pyo3(signature = (timeout_ms = 3000))]
    pub fn restart_background_tasks_after_fork(&self, py: Python<'_>, timeout_ms: u64) -> bool {
        let inner = self.inner.clone();
        py.detach(move || {
            inner
                .restart_background_tasks_after_fork_with_timeout(Duration::from_millis(timeout_ms))
        })
    }

    /// Experimental delivery counters for the exposure adapter, or None for default HTTP delivery.
    pub fn get_exposure_delivery_stats(&self, py: Python) -> PyResult<Option<Py<PyDict>>> {
        let stats = self.inner.get_exposure_delivery_stats();
        if stats.is_null() {
            return Ok(None);
        }
        json_string_to_py_dict(py, &stats.to_string()).map(Some)
    }

    pub fn flush_events(&self, py: Python) -> PyResult<Py<PyAny>> {
        let (completion_event, event_clone) = get_completion_event(py)?;

        let inst = self.inner.clone();
        let spawn_result = self.inner.statsig_runtime.spawn(TAG, |_| async move {
            inst.flush_events().await;

            SafeGil::run(|py| {
                let py = match py {
                    Some(py) => py,
                    None => return,
                };

                call_completion_event(&event_clone, py);
            });
        });

        if let Err(e) = spawn_result {
            log_e!(TAG, "Failed to spawn statsig flush events task: {e}");
            call_completion_event(&completion_event, py);
        }

        Ok(completion_event)
    }

    pub fn shutdown(&self, py: Python) -> PyResult<Py<PyAny>> {
        let (completion_event, event_clone) = get_completion_event(py)?;

        if self.has_exposure_adapter {
            self.inner.seal_exposure_delivery();
        }
        let inst = self.inner.clone();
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

        let spawn_result = self.inner.statsig_runtime.spawn(TAG, |_| async move {
            if let Err(e) = inst.shutdown().await {
                log_e!(TAG, "Failed to gracefully shutdown StatsigPy: {}", e);
            }

            SafeGil::run(|py| {
                let py = match py {
                    Some(py) => py,
                    None => return,
                };

                call_completion_event(&event_clone, py);
            });

            // held until the shutdown is complete
            drop(obs_client);
        });

        if let Err(e) = spawn_result {
            log_e!(TAG, "Failed to spawn statsig shutdown task: {e}");
            call_completion_event(&completion_event, py);
        }

        Ok(completion_event)
    }

    #[pyo3(signature = (user, event_name, value=None, metadata=None))]
    pub fn log_event(
        &self,
        user: &StatsigUserPy,
        event_name: &str,
        value: Option<Bound<PyAny>>,
        metadata: Option<Bound<PyDict>>,
    ) -> PyResult<()> {
        let local_metadata = extract_event_metadata(metadata);

        if let Some(num_value) = convert_to_number(value.as_ref()) {
            self.inner.log_event_with_number_and_typed_metadata(
                &user.inner,
                event_name,
                Some(num_value),
                local_metadata,
            );
        } else {
            self.inner.log_event_with_typed_metadata(
                &user.inner,
                event_name,
                convert_to_string(value.as_ref()),
                local_metadata,
            );
        }

        Ok(())
    }

    #[pyo3(signature = (user, name, options=None))]
    pub fn check_gate(
        &self,
        user: &StatsigUserPy,
        name: &str,
        options: Option<FeatureGateEvaluationOptionsPy>,
    ) -> bool {
        self.inner.check_gate_with_options(
            &user.inner,
            name,
            options.map_or(FeatureGateEvaluationOptions::default(), |o| o.into()),
        )
    }

    #[pyo3(name="_INTERNAL_get_feature_gate", signature = (user, name, options=None))]
    pub fn _internal_get_feature_gate(
        &self,
        py: Python,
        user: &StatsigUserPy,
        name: &str,
        options: Option<FeatureGateEvaluationOptionsPy>,
    ) -> PyResult<Py<PyDict>> {
        self.inner.use_raw_feature_gate_with_options(
            &user.inner,
            name,
            options.map_or(FeatureGateEvaluationOptions::default(), |o| o.into()),
            |raw| raw_gate_to_py_dict(py, raw),
        )
    }

    #[pyo3(signature = (user, name))]
    pub fn manually_log_gate_exposure(&self, user: &StatsigUserPy, name: &str) -> PyResult<()> {
        self.inner.manually_log_gate_exposure(&user.inner, name);
        Ok(())
    }

    #[pyo3(name="_INTERNAL_get_dynamic_config", signature = (user, name, options=None))]
    pub fn _internal_get_dynamic_config(
        &self,
        py: Python,
        user: &StatsigUserPy,
        name: &str,
        options: Option<DynamicConfigEvaluationOptionsPy>,
    ) -> PyResult<Py<PyDict>> {
        self.inner.use_raw_dynamic_config_with_options(
            &user.inner,
            name,
            options.map_or(DynamicConfigEvaluationOptions::default(), |o| o.into()),
            |raw| raw_dynamic_config_to_py_dict(py, raw),
        )
    }

    #[pyo3(signature = (user, name))]
    pub fn manually_log_dynamic_config_exposure(
        &self,
        user: &StatsigUserPy,
        name: &str,
    ) -> PyResult<()> {
        self.inner
            .manually_log_dynamic_config_exposure(&user.inner, name);
        Ok(())
    }

    #[pyo3(name="_INTERNAL_get_experiment", signature = (user, name, options=None))]
    pub fn _internal_get_experiment(
        &self,
        user: &StatsigUserPy,
        name: &str,
        options: Option<ExperimentEvaluationOptionsPy>,
        py: Python,
    ) -> PyResult<Py<PyDict>> {
        let mut options_actual = options
            .as_ref()
            .map_or(ExperimentEvaluationOptions::default(), |o| o.into());

        options_actual.user_persisted_values = options
            .and_then(|o| o.user_persisted_values)
            .and_then(|v| extract_user_persisted_values(py, name, v));

        self.inner
            .use_raw_experiment_with_options(&user.inner, name, options_actual, |raw| {
                raw_experiment_to_py_dict(py, raw)
            })
    }

    #[pyo3(name="_INTERNAL_get_experiment_by_group_name", signature = (experiment_name, group_name))]
    pub fn _internal_get_experiment_by_group_name(
        &self,
        experiment_name: &str,
        group_name: &str,
        py: Python,
    ) -> PyResult<Py<PyDict>> {
        let raw = self
            .inner
            .get_raw_experiment_by_group_name(experiment_name, group_name);
        json_string_to_py_dict(py, &raw)
    }

    #[pyo3(name="_INTERNAL_get_experiment_by_group_id_advanced", signature = (experiment_name, group_id))]
    pub fn _internal_get_experiment_by_group_id_advanced(
        &self,
        experiment_name: &str,
        group_id: &str,
        py: Python,
    ) -> PyResult<Py<PyDict>> {
        let raw = self
            .inner
            .get_raw_experiment_by_group_id_advanced(experiment_name, group_id);
        json_string_to_py_dict(py, &raw)
    }

    #[pyo3(name="_INTERNAL_get_experiment_groups", signature = (experiment_name))]
    pub fn _internal_get_experiment_groups(
        &self,
        experiment_name: &str,
        py: Python,
    ) -> PyResult<Py<PyDict>> {
        let result = self.inner.get_experiment_groups(experiment_name);

        let json = serde_json::to_string(&result).map_err(|e| {
            PyValueError::new_err(format!("Failed to serialize experiment groups: {e}"))
        })?;

        json_string_to_py_dict(py, &json)
    }

    #[pyo3(signature = (user, name))]
    pub fn manually_log_experiment_exposure(
        &self,
        user: &StatsigUserPy,
        name: &str,
    ) -> PyResult<()> {
        self.inner
            .manually_log_experiment_exposure(&user.inner, name);
        Ok(())
    }

    #[pyo3(name="_INTERNAL_get_layer", signature = (user, name, options=None))]
    pub fn _internal_get_layer(
        &self,
        user: &StatsigUserPy,
        name: &str,
        options: Option<LayerEvaluationOptionsPy>,
        py: Python,
    ) -> PyResult<Py<PyDict>> {
        let mut options_actual = options
            .as_ref()
            .map_or(LayerEvaluationOptions::default(), |o| o.into());

        options_actual.user_persisted_values = options
            .and_then(|o| o.user_persisted_values)
            .and_then(|v| extract_user_persisted_values(py, name, v));

        self.inner
            .use_raw_layer_with_options(&user.inner, name, options_actual, |raw| {
                raw_layer_to_py_dict(py, raw)
            })
    }

    #[pyo3(name="_INTERNAL_log_layer_param_exposure", signature = (raw, param_name))]
    pub fn _internal_log_layer_param_exposure(
        &self,
        raw: PyRef<LayerParamExposureDataPy>,
        param_name: String,
    ) {
        self.inner
            .log_layer_param_exposure_from_partial_raw(raw.inner.clone(), param_name);
    }

    #[pyo3(signature = (user, name, param_name))]
    pub fn manually_log_layer_parameter_exposure(
        &self,
        user: &StatsigUserPy,
        name: &str,
        param_name: String,
    ) -> PyResult<()> {
        self.inner
            .manually_log_layer_parameter_exposure(&user.inner, name, param_name);
        Ok(())
    }

    #[pyo3(signature = (user, name, options=None))]
    pub fn get_parameter_store(
        &self,
        user: &StatsigUserPy,
        name: &str,
        options: Option<ParameterStoreEvaluationOptionsPy>,
    ) -> ParameterStorePy {
        let options_actual =
            options.map_or(ParameterStoreEvaluationOptions::default(), |o| o.into());
        ParameterStorePy {
            name: name.to_string(),
            inner_statsig: Arc::downgrade(&self.inner),
            user: user.inner.clone(),
            options: options_actual,
        }
    }

    #[pyo3(signature = (user, hash=None, client_sdk_key=None, include_local_overrides=None))]
    pub fn get_client_initialize_response(
        &self,
        user: &StatsigUserPy,
        hash: Option<&str>,
        client_sdk_key: Option<&str>,
        include_local_overrides: Option<bool>,
    ) -> String {
        let mut opts = ClientInitResponseOptions::default();
        if hash == Some("none") {
            opts.hash_algorithm = Some(HashAlgorithm::None);
        }
        if hash == Some("sha256") {
            opts.hash_algorithm = Some(HashAlgorithm::Sha256);
        }
        if let Some(client_sdk_key) = client_sdk_key {
            opts.client_sdk_key = Some(client_sdk_key.to_string());
        }
        opts.include_local_overrides = include_local_overrides;
        self.inner
            .get_client_init_response_with_options_as_string(&user.inner, &opts)
    }

    #[pyo3(signature = (gate_name, value, id=None))]
    pub fn override_gate(&self, gate_name: &str, value: bool, id: Option<&str>) -> PyResult<()> {
        self.inner.override_gate(gate_name, value, id);
        Ok(())
    }

    #[pyo3(signature = (config_name, value, id=None))]
    pub fn override_dynamic_config(
        &self,
        config_name: &str,
        value: Bound<PyDict>,
        id: Option<&str>,
    ) -> PyResult<()> {
        let value_inner = py_dict_to_json_value_map(&value);
        self.inner
            .override_dynamic_config(config_name, value_inner, id);
        Ok(())
    }

    #[pyo3(signature = (experiment_name, value, id=None))]
    pub fn override_experiment(
        &self,
        experiment_name: &str,
        value: Bound<PyDict>,
        id: Option<&str>,
    ) -> PyResult<()> {
        let value_inner = py_dict_to_json_value_map(&value);
        self.inner
            .override_experiment(experiment_name, value_inner, id);
        Ok(())
    }

    #[pyo3(signature = (layer_name, value, id=None))]
    pub fn override_layer(
        &self,
        layer_name: &str,
        value: Bound<PyDict>,
        id: Option<&str>,
    ) -> PyResult<()> {
        let value_inner = py_dict_to_json_value_map(&value);
        self.inner.override_layer(layer_name, value_inner, id);
        Ok(())
    }

    #[pyo3(signature = (parameter_store_name, value, id=None))]
    pub fn override_parameter_store(
        &self,
        parameter_store_name: &str,
        value: Bound<PyDict>,
        id: Option<&str>,
    ) -> PyResult<()> {
        let value_inner = py_dict_to_json_value_map(&value);
        self.inner
            .override_parameter_store(parameter_store_name, value_inner, id);
        Ok(())
    }

    #[pyo3(signature = (experiment_name, group_name, id=None))]
    pub fn override_experiment_by_group_name(
        &self,
        experiment_name: &str,
        group_name: &str,
        id: Option<&str>,
    ) -> PyResult<()> {
        self.inner
            .override_experiment_by_group_name(experiment_name, group_name, id);
        Ok(())
    }

    #[pyo3(signature = (gate_name, id=None))]
    pub fn remove_gate_override(&self, gate_name: &str, id: Option<&str>) -> PyResult<()> {
        self.inner.remove_gate_override(gate_name, id);
        Ok(())
    }

    #[pyo3(signature = (config_name, id=None))]
    pub fn remove_dynamic_config_override(
        &self,
        config_name: &str,
        id: Option<&str>,
    ) -> PyResult<()> {
        self.inner.remove_dynamic_config_override(config_name, id);
        Ok(())
    }

    #[pyo3(signature = (experiment_name, id=None))]
    pub fn remove_experiment_override(
        &self,
        experiment_name: &str,
        id: Option<&str>,
    ) -> PyResult<()> {
        self.inner.remove_experiment_override(experiment_name, id);
        Ok(())
    }

    #[pyo3(signature = (layer_name, id=None))]
    pub fn remove_layer_override(&self, layer_name: &str, id: Option<&str>) -> PyResult<()> {
        self.inner.remove_layer_override(layer_name, id);
        Ok(())
    }

    #[pyo3(signature = (parameter_store_name, id=None))]
    pub fn remove_parameter_store_override(
        &self,
        parameter_store_name: &str,
        id: Option<&str>,
    ) -> PyResult<()> {
        self.inner
            .remove_parameter_store_override(parameter_store_name, id);
        Ok(())
    }

    #[pyo3(signature = ())]
    pub fn remove_all_overrides(&self) -> PyResult<()> {
        self.inner.remove_all_overrides();
        Ok(())
    }

    #[pyo3(name = "get_feature_gate_list")]
    pub fn get_feature_gate_list(&self) -> Vec<String> {
        self.inner.get_feature_gate_list()
    }

    #[pyo3(name = "get_dynamic_config_list")]
    pub fn get_dynamic_config_list(&self) -> Vec<String> {
        self.inner.get_dynamic_config_list()
    }

    #[pyo3(name = "get_experiment_list")]
    pub fn get_experiment_list(&self) -> Vec<String> {
        self.inner.get_experiment_list()
    }

    #[pyo3(name = "get_autotune_list")]
    pub fn get_autotune_list(&self) -> Vec<String> {
        self.inner.get_autotune_list()
    }

    #[pyo3(name = "get_parameter_store_list")]
    pub fn get_parameter_store_list(&self) -> Vec<String> {
        self.inner.get_parameter_store_list()
    }

    #[pyo3(name = "get_layer_list")]
    pub fn get_layer_list(&self) -> Vec<String> {
        self.inner.get_layer_list()
    }

    #[pyo3(signature = (user))]
    pub fn identify(&self, user: &StatsigUserPy) -> PyResult<()> {
        self.inner.identify(&user.inner);
        Ok(())
    }

    /// Subscribes to an SDK event, returning a subscription id.
    ///
    /// The callback receives the event as a raw JSON string. Prefer
    /// `Statsig.subscribe`, which parses it into a dict first.
    #[pyo3(name = "_INTERNAL_subscribe")]
    pub fn _internal_subscribe(
        &self,
        py: Python,
        #[gen_stub(override_type(
            type_repr = "typing.Literal['*', 'gate_evaluated', 'dynamic_config_evaluated', 'experiment_evaluated', 'layer_evaluated', 'specs_updated']"
        ))]
        event_name: String,
        #[gen_stub(override_type(type_repr = "typing.Callable[[builtins.str], None]"))]
        callback: Py<PyAny>,
    ) -> String {
        self.detach_for_emitter(py, |emitter| {
            emitter
                .subscribe(&event_name, move |event| {
                    let raw = match event.to_raw_json_string() {
                        Some(raw) => raw,
                        None => return,
                    };

                    SafeGil::run(|py| {
                        let py = match py {
                            Some(py) => py,
                            None => return,
                        };

                        if let Err(e) = callback.call1(py, (raw,)) {
                            log_e!(TAG, "Failed to call SDK event subscriber: {:?}", e);
                        }
                    });
                })
                .encode()
        })
    }

    /// Removes every subscription for the given event.
    pub fn unsubscribe(
        &self,
        py: Python,
        #[gen_stub(override_type(
            type_repr = "typing.Literal['*', 'gate_evaluated', 'dynamic_config_evaluated', 'experiment_evaluated', 'layer_evaluated', 'specs_updated']"
        ))]
        event_name: String,
    ) {
        self.detach_for_emitter(py, |emitter| emitter.unsubscribe(&event_name));
    }

    /// Removes the single subscription created by `subscribe`.
    pub fn unsubscribe_by_id(&self, py: Python, subscription_id: String) {
        let sub_id = match SubscriptionID::decode(&subscription_id) {
            Some(sub_id) => sub_id,
            None => {
                log_e!(TAG, "Invalid subscription ID: {}", subscription_id);
                return;
            }
        };

        self.detach_for_emitter(py, |emitter| emitter.unsubscribe_by_id(&sub_id));
    }

    /// Removes every subscription across all events.
    pub fn unsubscribe_all(&self, py: Python) {
        self.detach_for_emitter(py, |emitter| emitter.unsubscribe_all());
    }
}

impl StatsigBasePy {
    /// Subscription bookkeeping takes an emitter lock that an in-flight emit may
    /// still hold while it blocks waiting on the GIL. Release the GIL so that
    /// emit can complete and drop the lock, rather than deadlocking against us.
    fn detach_for_emitter<F, R>(&self, py: Python, f: F) -> R
    where
        F: Send + FnOnce(&SdkEventEmitter) -> R,
        R: Send,
    {
        let emitter = self.inner.event_emitter.clone();
        py.detach(move || f(&emitter))
    }
}

fn get_completion_event(py: Python) -> PyResult<(Py<PyAny>, Py<PyAny>)> {
    let threading = PyModule::import(py, "threading")?;
    let event = threading.call_method0("Event")?;
    let event_clone: Py<PyAny> = event.clone().unbind();

    Ok((event.unbind(), event_clone))
}

fn create_python_future(py: Python) -> PyResult<(Py<PyAny>, Py<PyAny>)> {
    let concurrent = PyModule::import(py, "concurrent.futures")?;
    let future = concurrent.getattr("Future")?.call0()?;
    let future_clone: Py<PyAny> = future.clone().unbind();

    Ok((future.unbind(), future_clone))
}

fn convert_to_number(value: Option<&Bound<PyAny>>) -> Option<f64> {
    let value = value?;

    value.extract::<f64>().ok()
}

fn convert_to_string(value: Option<&Bound<PyAny>>) -> Option<String> {
    let value = value?;

    value.extract::<String>().ok()
}

fn extract_event_metadata(metadata: Option<Bound<PyDict>>) -> Option<HashMap<String, Value>> {
    metadata.map(|m| py_dict_to_json_value_map(&m))
}

// Parses a JSON string from the core into a PyDict via Python's json module.
// Used by the group-targeting getters (camelCase ExperimentRaw shape, whose
// keys ruleID/idType/groupName/value/details match what the Python Experiment
// type reads) and by get_experiment_groups (snake_case ExperimentGroupsResult
// shape read by the Python ExperimentGroupsResult type).
fn json_string_to_py_dict(py: Python, json_str: &str) -> PyResult<Py<PyDict>> {
    let json_module = PyModule::import(py, "json")?;
    let parsed = json_module.call_method1("loads", (json_str,))?;
    let dict = parsed.cast_into::<PyDict>()?;
    Ok(dict.unbind())
}

fn extract_user_persisted_values(
    py: Python,
    spec_name: &str,
    values: Py<PyDict>,
) -> Option<UserPersistedValues> {
    match convert_dict_to_user_persisted_values(py, values, spec_name) {
        Ok(persisted) => Some(persisted),
        Err(e) => {
            log_e!(
                TAG,
                "Failed to convert persisted values from pydict to rust: {} {:?}",
                spec_name,
                e
            );
            None
        }
    }
}

fn call_completion_event(event: &Py<PyAny>, py: Python) {
    if let Err(e) = event.as_ref().call_method0(py, "set") {
        log_e!(TAG, "Failed to set event: {}", e);
    }
}

fn call_completion_future<'py, A>(future: &Py<PyAny>, py: Python<'py>, args: A)
where
    A: PyCallArgs<'py>,
{
    if let Err(e) = future.as_ref().call_method1(py, "set_result", args) {
        log_e!(TAG, "Failed to set future result: {}", e);
    }
}
