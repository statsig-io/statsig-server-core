use crate::output_logger_provider_base_py::OutputLoggerProviderBasePy;
use crate::statsig_persistent_storage_override_adapter_py::{
    PersistentStorageBasePy, StatsigPersistentStorageOverrideAdapter,
};
use crate::valid_primitives_py::ValidPrimitivesPy;
use crate::{
    data_store_base_py::DataStoreBasePy, observability_client_base_py::ObservabilityClientBasePy,
};
use pyo3::prelude::*;
use pyo3::types::PyList;
use pyo3_stub_gen::derive::*;
use statsig_rust::data_store_interface::DataStoreTrait;
use statsig_rust::networking::proxy_config::ProxyConfig;
use statsig_rust::output_logger::OutputLogProvider;
use statsig_rust::statsig_options::DEFAULT_INIT_TIMEOUT_MS;
use statsig_rust::{log_w, ConfigCompressionMode, PersistentStorage, SpecAdapterConfig};
use statsig_rust::{output_logger::LogLevel, ObservabilityClient, StatsigOptions};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

const TAG: &str = stringify!(StatsigOptionsPy);

/// Configures how the SDK fetches config specs.
///
/// `authentication_mode`, `ca_cert_path`, `client_cert_path`, `client_key_path`,
/// and `domain_name` apply only to the `network_grpc_websocket` adapter (TLS to a
/// Statsig Forward Proxy) and are ignored by the HTTP adapter. Set
/// `authentication_mode="tls"` with `ca_cert_path`, or `"mtls"` to additionally
/// present `client_cert_path` + `client_key_path`. Leave `authentication_mode`
/// as `None` (or `"none"`) for a plaintext, unauthenticated connection.
#[gen_stub_pyclass]
#[pyclass(
    name = "SpecAdapterConfig",
    module = "statsig_python_core",
    from_py_object
)]
#[derive(Clone)]
pub struct SpecAdapterConfigPy {
    #[pyo3(get, set)]
    pub adapter_type: String,

    #[pyo3(get, set)]
    pub specs_url: Option<String>,

    #[pyo3(get, set)]
    pub init_timeout_ms: Option<u64>,

    #[pyo3(get, set)]
    pub authentication_mode: Option<String>,

    #[pyo3(get, set)]
    pub ca_cert_path: Option<String>,

    #[pyo3(get, set)]
    pub client_cert_path: Option<String>,

    #[pyo3(get, set)]
    pub client_key_path: Option<String>,

    #[pyo3(get, set)]
    pub domain_name: Option<String>,
}

#[gen_stub_pymethods]
#[pymethods]
impl SpecAdapterConfigPy {
    #[new]
    #[pyo3(signature = (
        adapter_type,
        specs_url=None,
        init_timeout_ms=None,
        authentication_mode=None,
        ca_cert_path=None,
        client_cert_path=None,
        client_key_path=None,
        domain_name=None,
    ))]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        adapter_type: String,
        specs_url: Option<String>,
        init_timeout_ms: Option<u64>,
        #[gen_stub(override_type(
            type_repr = "typing.Optional[typing.Literal['none', 'tls', 'mtls']]"
        ))]
        authentication_mode: Option<String>,
        ca_cert_path: Option<String>,
        client_cert_path: Option<String>,
        client_key_path: Option<String>,
        domain_name: Option<String>,
    ) -> Self {
        Self {
            adapter_type,
            specs_url,
            init_timeout_ms,
            authentication_mode,
            ca_cert_path,
            client_cert_path,
            client_key_path,
            domain_name,
        }
    }
}

impl From<SpecAdapterConfigPy> for SpecAdapterConfig {
    fn from(value: SpecAdapterConfigPy) -> Self {
        Self {
            adapter_type: value.adapter_type.into(),
            init_timeout_ms: value.init_timeout_ms.unwrap_or(DEFAULT_INIT_TIMEOUT_MS),
            specs_url: value.specs_url,
            authentication_mode: value.authentication_mode,
            ca_cert_path: value.ca_cert_path,
            client_cert_path: value.client_cert_path,
            client_key_path: value.client_key_path,
            domain_name: value.domain_name,
        }
    }
}

#[gen_stub_pyclass]
#[pyclass(name = "ProxyConfig", module = "statsig_python_core", from_py_object)]
#[derive(Clone)]
pub struct ProxyConfigPy {
    #[pyo3(get, set)]
    pub proxy_host: Option<String>,
    #[pyo3(get, set)]
    pub proxy_port: Option<u16>,
    #[pyo3(get, set)]
    pub proxy_auth: Option<String>,
    #[pyo3(get, set)]
    pub proxy_protocol: Option<String>,
    #[pyo3(get, set)]
    pub ca_cert_path: Option<String>,
}

#[gen_stub_pymethods]
#[pymethods]
impl ProxyConfigPy {
    #[new]
    #[pyo3(signature = (proxy_host=None, proxy_port=None, proxy_auth=None, proxy_protocol=None, ca_cert_path=None))]
    fn new(
        proxy_host: Option<String>,
        proxy_port: Option<u16>,
        proxy_auth: Option<String>,
        proxy_protocol: Option<String>,
        ca_cert_path: Option<String>,
    ) -> Self {
        ProxyConfigPy {
            proxy_host,
            proxy_port,
            proxy_auth,
            proxy_protocol,
            ca_cert_path,
        }
    }
}

#[gen_stub_pyclass]
#[pyclass(name = "StatsigOptions", module = "statsig_python_core")]
#[derive(FromPyObject, Default)]
pub struct StatsigOptionsPy {
    #[pyo3(get, set)]
    pub specs_url: Option<String>,
    #[pyo3(get, set)]
    pub specs_sync_interval_ms: Option<u32>,
    #[pyo3(get, set)]
    pub init_timeout_ms: Option<u64>,
    #[pyo3(get, set)]
    pub log_event_url: Option<String>,
    #[pyo3(get, set)]
    pub disable_all_logging: Option<bool>,
    #[pyo3(get, set)]
    pub disable_network: Option<bool>,
    #[pyo3(get, set)]
    pub log_event_connection_reuse: Option<bool>,
    #[pyo3(get, set)]
    pub event_logging_flush_interval_ms: Option<u32>,
    #[pyo3(get, set)]
    pub event_logging_max_queue_size: Option<u32>,
    #[pyo3(get, set)]
    pub event_logging_max_pending_batch_queue_size: Option<u32>,
    #[pyo3(get, set)]
    pub exposure_dedupe_max_keys: Option<u32>,
    #[pyo3(get, set)]
    pub enable_id_lists: Option<bool>,
    #[pyo3(get, set)]
    pub enable_dcs_deltas: Option<bool>,
    #[pyo3(get, set)]
    pub wait_for_user_agent_init: Option<bool>,
    #[pyo3(get, set)]
    pub wait_for_country_lookup_init: Option<bool>,
    #[pyo3(get, set)]
    pub disable_country_lookup: Option<bool>,
    #[pyo3(get, set)]
    pub id_lists_url: Option<String>,
    #[pyo3(get, set)]
    pub download_id_list_file_api: Option<String>,
    #[pyo3(get, set)]
    pub id_lists_sync_interval_ms: Option<u32>,
    #[pyo3(get, set)]
    pub fallback_to_statsig_api: Option<bool>,
    #[pyo3(get, set)]
    pub environment: Option<String>,
    #[pyo3(get, set)]
    pub service_name: Option<String>,
    #[pyo3(get, set)]
    pub output_log_level: Option<String>,
    #[pyo3(get, set)]
    pub global_custom_fields: Option<HashMap<String, ValidPrimitivesPy>>,
    #[pyo3(get, set)]
    pub observability_client: Option<Py<ObservabilityClientBasePy>>,
    #[pyo3(get, set)]
    pub output_logger_provider: Option<Py<OutputLoggerProviderBasePy>>,
    #[pyo3(get, set)]
    pub data_store: Option<Py<DataStoreBasePy>>,
    #[pyo3(get, set)]
    pub data_store_key_schema_version: Option<String>,
    #[pyo3(get, set)]
    pub persistent_storage: Option<Py<PersistentStorageBasePy>>,
    #[pyo3(get, set)]
    pub config_compression_mode: Option<String>,
    #[pyo3(get, set)]
    pub proxy_config: Option<Py<ProxyConfigPy>>,
    #[pyo3(get, set)]
    pub spec_adapter_configs: Option<Py<PyList>>,
    #[pyo3(get, set)]
    pub use_third_party_ua_parser: Option<bool>,
    #[pyo3(get, set)]
    pub disable_disk_access: Option<bool>,
    #[pyo3(get, set)]
    pub experimental_flags: Option<HashSet<String>>,
    // Kept last to preserve positional-argument compatibility for StatsigOptions(...).
    #[pyo3(get, set)]
    pub id_lists_request_timeout_ms: Option<u64>,
    /// Experimental synchronous callback receiving a JSON array of standard events.
    /// Return the literal Python True only after accepting the entire batch. Other truthy values
    /// (including 1) count as rejection. Every callback must finish. Set a timeout on destination I/O.
    /// If Core replaces a stalled call, up to two callbacks can overlap. Two blocked calls
    /// prevent further delivery until one returns. Create a new SDK in each forked worker.
    #[pyo3(get, set)]
    pub exposure_adapter: Option<Py<PyAny>>,
}

#[gen_stub_pymethods]
#[pymethods]
impl StatsigOptionsPy {
    #[new]
    #[pyo3(signature = (
        specs_url=None,
        specs_sync_interval_ms=None,
        init_timeout_ms=None,
        log_event_url=None,
        disable_all_logging=None,
        disable_network=None,
        log_event_connection_reuse=None,
        event_logging_flush_interval_ms=None,
        event_logging_max_queue_size=None,
        event_logging_max_pending_batch_queue_size=None,
        enable_id_lists=None,
        enable_dcs_deltas=None,
        wait_for_user_agent_init=None,
        wait_for_country_lookup_init=None,
        disable_country_lookup=None,
        id_lists_url=None,
        download_id_list_file_api=None,
        id_lists_sync_interval_ms=None,
        fallback_to_statsig_api=None,
        environment=None,
        service_name=None,
        output_log_level=None,
        global_custom_fields=None,
        observability_client=None,
        data_store=None,
        data_store_key_schema_version=None,
        persistent_storage=None,
        config_compression_mode=None,
        proxy_config=None,
        output_logger_provider=None,
        spec_adapter_configs=None,
        use_third_party_ua_parser=None,
        disable_disk_access=None,
        experimental_flags=None,
        id_lists_request_timeout_ms=None,
        exposure_dedupe_max_keys=None,
        exposure_adapter=None,
    ))]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        specs_url: Option<String>,
        specs_sync_interval_ms: Option<u32>,
        init_timeout_ms: Option<u64>,
        log_event_url: Option<String>,
        disable_all_logging: Option<bool>,
        disable_network: Option<bool>,
        log_event_connection_reuse: Option<bool>,
        event_logging_flush_interval_ms: Option<u32>,
        event_logging_max_queue_size: Option<u32>,
        event_logging_max_pending_batch_queue_size: Option<u32>,
        enable_id_lists: Option<bool>,
        enable_dcs_deltas: Option<bool>,
        wait_for_user_agent_init: Option<bool>,
        wait_for_country_lookup_init: Option<bool>,
        disable_country_lookup: Option<bool>,
        id_lists_url: Option<String>,
        download_id_list_file_api: Option<String>,
        id_lists_sync_interval_ms: Option<u32>,
        fallback_to_statsig_api: Option<bool>,
        environment: Option<String>,
        service_name: Option<String>,
        output_log_level: Option<String>,
        global_custom_fields: Option<HashMap<String, ValidPrimitivesPy>>,
        observability_client: Option<Py<ObservabilityClientBasePy>>,
        data_store: Option<Py<DataStoreBasePy>>,
        data_store_key_schema_version: Option<String>,
        persistent_storage: Option<Py<PersistentStorageBasePy>>,
        config_compression_mode: Option<String>,
        proxy_config: Option<Py<ProxyConfigPy>>,
        output_logger_provider: Option<Py<OutputLoggerProviderBasePy>>,
        spec_adapter_configs: Option<Py<PyList>>,
        use_third_party_ua_parser: Option<bool>,
        disable_disk_access: Option<bool>,
        experimental_flags: Option<HashSet<String>>,
        id_lists_request_timeout_ms: Option<u64>,
        exposure_dedupe_max_keys: Option<u32>,
        #[gen_stub(override_type(
            type_repr = "typing.Optional[typing.Callable[[builtins.str], builtins.bool]]"
        ))]
        exposure_adapter: Option<Py<PyAny>>,
    ) -> Self {
        Self {
            specs_url,
            specs_sync_interval_ms,
            init_timeout_ms,
            log_event_url,
            disable_all_logging,
            log_event_connection_reuse,
            event_logging_flush_interval_ms,
            event_logging_max_queue_size,
            event_logging_max_pending_batch_queue_size,
            exposure_dedupe_max_keys,
            enable_id_lists,
            enable_dcs_deltas,
            wait_for_user_agent_init,
            wait_for_country_lookup_init,
            disable_country_lookup,
            id_lists_url,
            download_id_list_file_api,
            id_lists_sync_interval_ms,
            fallback_to_statsig_api,
            environment,
            service_name,
            output_log_level,
            global_custom_fields,
            observability_client,
            data_store,
            data_store_key_schema_version,
            disable_network,
            persistent_storage,
            config_compression_mode,
            proxy_config,
            output_logger_provider,
            spec_adapter_configs,
            use_third_party_ua_parser,
            disable_disk_access,
            experimental_flags,
            id_lists_request_timeout_ms,
            exposure_adapter,
        }
    }
}

pub(crate) fn safe_convert_to_statsig_options(
    py: Python,
    opts: Option<StatsigOptionsPy>,
) -> (Option<StatsigOptions>, Option<Arc<dyn ObservabilityClient>>) {
    let opts = match opts {
        Some(opts) => opts,
        None => return (None, None),
    };

    let (ob_client_weak, ob_client_strong) =
        extract_observability_client(py, &opts.observability_client);

    let opts = create_inner_statsig_options(py, opts, ob_client_weak);

    (Some(opts), ob_client_strong)
}

#[allow(deprecated)]
fn create_inner_statsig_options(
    py: Python,
    opts: StatsigOptionsPy,
    ob_client_weak: Option<Weak<dyn ObservabilityClient>>,
) -> StatsigOptions {
    let mut global_custom_fields = None;
    if let Some(fields) = opts.global_custom_fields {
        let converted = fields
            .into_iter()
            .map(|(k, v)| (k, v.into_dynamic_value()))
            .collect();

        global_custom_fields = Some(converted);
    }

    StatsigOptions {
        exposure_adapter: opts.exposure_adapter.map(|callback| {
            Arc::new(crate::exposure_adapter_py::PythonExposureAdapter::new(
                callback,
            )) as Arc<dyn statsig_rust::exposure_delivery::ExposureAdapter>
        }),
        specs_url: opts.specs_url.clone(),
        specs_adapter: None,
        specs_sync_interval_ms: opts.specs_sync_interval_ms,
        init_timeout_ms: opts.init_timeout_ms,
        data_store: opts
            .data_store
            .and_then(|store| match store.extract::<DataStoreBasePy>(py) {
                Ok(store_unwrapped) => {
                    let store_actual = Arc::new(store_unwrapped) as Arc<dyn DataStoreTrait>;
                    Some(store_actual)
                }
                Err(_) => {
                    log_w!(TAG, "Failed to convert data store");
                    None
                }
            }),
        data_store_key_schema_version: opts
            .data_store_key_schema_version
            .map(|v| v.as_str().into()),
        log_event_url: opts.log_event_url.clone(),
        disable_all_logging: opts.disable_all_logging,
        event_logging_adapter: None,
        event_logging_flush_interval_ms: None,
        event_logging_max_queue_size: opts.event_logging_max_queue_size,
        event_logging_max_pending_batch_queue_size: opts.event_logging_max_pending_batch_queue_size,
        exposure_dedupe_max_keys: opts.exposure_dedupe_max_keys,
        enable_id_lists: opts.enable_id_lists,
        enable_dcs_deltas: opts.enable_dcs_deltas,
        id_lists_url: opts.id_lists_url.clone(),
        download_id_list_file_api: opts.download_id_list_file_api.clone(),
        id_lists_sync_interval_ms: opts.id_lists_sync_interval_ms,
        id_lists_request_timeout_ms: opts.id_lists_request_timeout_ms,
        fallback_to_statsig_api: opts.fallback_to_statsig_api,
        environment: opts.environment.clone(),
        service_name: opts.service_name.clone(),
        id_lists_adapter: None,
        override_adapter: None,
        output_log_level: opts
            .output_log_level
            .as_ref()
            .map(|level| LogLevel::from(level.as_str())),
        observability_client: ob_client_weak,
        wait_for_user_agent_init: opts.wait_for_user_agent_init,
        wait_for_country_lookup_init: opts.wait_for_user_agent_init,
        global_custom_fields,
        disable_network: opts.disable_network,
        log_event_connection_reuse: opts.log_event_connection_reuse,
        disable_country_lookup: opts.disable_country_lookup,
        persistent_storage: opts.persistent_storage.as_ref().map(|s| {
            Arc::new(StatsigPersistentStorageOverrideAdapter::new(
                s.extract(py).unwrap_or_default(),
            )) as Arc<dyn PersistentStorage>
        }),
        config_compression_mode: opts
            .config_compression_mode
            .as_ref()
            .map(|mode| ConfigCompressionMode::from(mode.as_str())),
        proxy_config: opts.proxy_config.and_then(|py_val| {
            match py_val.extract::<ProxyConfigPy>(py) {
                Ok(cfg) => Some(ProxyConfig {
                    proxy_host: cfg.proxy_host,
                    proxy_port: cfg.proxy_port,
                    proxy_auth: cfg.proxy_auth,
                    proxy_protocol: cfg.proxy_protocol,
                    ca_cert_path: cfg.ca_cert_path,
                }),
                Err(_) => {
                    log_w!(TAG, "Failed to convert proxy config");
                    None
                }
            }
        }),
        spec_adapters_config: opts.spec_adapter_configs.and_then(|configs| {
            match configs.extract::<Vec<SpecAdapterConfigPy>>(py) {
                Ok(configs) => Some(configs.into_iter().map(|config| config.into()).collect()),
                Err(_) => None,
            }
        }),
        output_logger_provider: opts.output_logger_provider.as_ref().map(|provider| {
            Arc::new(
                provider
                    .extract::<OutputLoggerProviderBasePy>(py)
                    .unwrap_or_default(),
            ) as Arc<dyn OutputLogProvider>
        }),
        console_capture_options: None,
        use_third_party_ua_parser: opts.use_third_party_ua_parser,
        disable_disk_access: opts.disable_disk_access,
        experimental_flags: opts.experimental_flags,
        // Not exposed via the Python binding yet; defaults to the core value.
        dcs_delta_no_progress_threshold: None,
    }
}

type ExtractObsClientResult = (
    Option<Weak<dyn ObservabilityClient>>,
    Option<Arc<dyn ObservabilityClient>>,
);

fn extract_observability_client(
    py: Python,
    ob_client: &Option<Py<ObservabilityClientBasePy>>,
) -> ExtractObsClientResult {
    let extracted = match ob_client {
        Some(ob_client) => ob_client.extract::<ObservabilityClientBasePy>(py),
        None => return (None, None),
    };

    let ob_client_strong: Option<Arc<dyn ObservabilityClient>>;
    let ob_client_weak: Option<Weak<dyn ObservabilityClient>>;

    match extracted {
        Ok(ob_client) => {
            let ob_client_arc: Arc<dyn ObservabilityClient> = Arc::new(ob_client);
            ob_client_weak = Some(Arc::downgrade(&ob_client_arc));
            ob_client_strong = Some(ob_client_arc);
        }
        Err(_) => return (None, None),
    }

    (ob_client_weak, ob_client_strong)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_adapter_conversion_forwards_all_tls_fields() {
        let core: SpecAdapterConfig = SpecAdapterConfigPy {
            adapter_type: "network_grpc_websocket".to_string(),
            specs_url: Some("grpc://proxy.example.com".to_string()),
            init_timeout_ms: Some(5000),
            authentication_mode: Some("mtls".to_string()),
            ca_cert_path: Some("/certs/ca.pem".to_string()),
            client_cert_path: Some("/certs/client.pem".to_string()),
            client_key_path: Some("/certs/client.key".to_string()),
            domain_name: Some("proxy.example.com".to_string()),
        }
        .into();

        assert_eq!(core.specs_url.as_deref(), Some("grpc://proxy.example.com"));
        assert_eq!(core.init_timeout_ms, 5000);
        assert_eq!(core.authentication_mode.as_deref(), Some("mtls"));
        assert_eq!(core.ca_cert_path.as_deref(), Some("/certs/ca.pem"));
        assert_eq!(core.client_cert_path.as_deref(), Some("/certs/client.pem"));
        assert_eq!(core.client_key_path.as_deref(), Some("/certs/client.key"));
        assert_eq!(core.domain_name.as_deref(), Some("proxy.example.com"));
    }

    #[test]
    fn spec_adapter_conversion_omits_unset_tls_fields_and_defaults_timeout() {
        let core: SpecAdapterConfig = SpecAdapterConfigPy {
            adapter_type: "network_http".to_string(),
            specs_url: None,
            init_timeout_ms: None,
            authentication_mode: None,
            ca_cert_path: None,
            client_cert_path: None,
            client_key_path: None,
            domain_name: None,
        }
        .into();

        assert_eq!(core.init_timeout_ms, DEFAULT_INIT_TIMEOUT_MS);
        assert!(core.authentication_mode.is_none());
        assert!(core.ca_cert_path.is_none());
        assert!(core.client_cert_path.is_none());
        assert!(core.client_key_path.is_none());
        assert!(core.domain_name.is_none());
    }
}
