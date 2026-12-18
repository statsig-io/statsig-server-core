mod utils;

use serde_json::Value;
use statsig_rust::exposure_delivery::ExposureAdapter;
use statsig_rust::statsig_options::StatsigOptionsBuilder;
use statsig_rust::{Statsig, StatsigBuilder, StatsigErr, StatsigOptions, StatsigUser};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use utils::helpers::load_contents;
use utils::mock_scrapi::{Endpoint, EndpointStub, Method, MockScrapi, StubData};

#[test]
#[allow(deprecated)]
fn stable_options_and_constructors() {
    // Keep this exhaustive. Adding even an optional field breaks 0.25.0 callers.
    let options = StatsigOptions {
        data_store: None,
        data_store_key_schema_version: None,
        disable_all_logging: None,
        disable_country_lookup: None,
        disable_network: None,
        log_event_connection_reuse: None,
        enable_id_lists: None,
        enable_dcs_deltas: None,
        dcs_delta_no_progress_threshold: None,
        environment: None,
        config_compression_mode: None,
        event_logging_adapter: None,
        event_logging_flush_interval_ms: None,
        event_logging_max_pending_batch_queue_size: None,
        event_logging_max_queue_size: None,
        exposure_dedupe_max_keys: None,
        fallback_to_statsig_api: None,
        global_custom_fields: None,
        id_lists_adapter: None,
        id_lists_sync_interval_ms: None,
        id_lists_request_timeout_ms: None,
        id_lists_url: None,
        download_id_list_file_api: None,
        init_timeout_ms: None,
        log_event_url: None,
        observability_client: None,
        output_log_level: None,
        output_logger_provider: None,
        override_adapter: None,
        persistent_storage: None,
        service_name: None,
        spec_adapters_config: None,
        specs_adapter: None,
        specs_sync_interval_ms: None,
        specs_url: None,
        wait_for_country_lookup_init: None,
        wait_for_user_agent_init: None,
        proxy_config: None,
        console_capture_options: None,
        use_third_party_ua_parser: None,
        disable_disk_access: None,
        experimental_flags: None,
    };
    let new: fn(&str, Option<Arc<StatsigOptions>>) -> Statsig = Statsig::new;
    type SharedConstructor =
        fn(&str, Option<Arc<StatsigOptions>>) -> Result<Arc<Statsig>, StatsigErr>;
    let new_shared: SharedConstructor = Statsig::new_shared;
    let client = new("secret-stable", Some(Arc::new(options)));
    assert!(client.get_exposure_delivery_stats().is_null());
    let builder: StatsigOptionsBuilder = StatsigOptions::builder();
    let shared = new_shared("secret-shared", Some(Arc::new(builder.build()))).unwrap();
    assert!(Arc::ptr_eq(&shared, &Statsig::shared()));
    Statsig::remove_shared();
}

#[derive(Default)]
struct Receiver(Mutex<Vec<Value>>);

#[async_trait::async_trait]
impl ExposureAdapter for Receiver {
    async fn send(&self, records: Vec<Value>) -> bool {
        self.0.lock().unwrap().extend(records);
        true
    }
}

async fn local_options() -> (MockScrapi, StatsigOptions) {
    let server = MockScrapi::new().await;
    server
        .stub(EndpointStub {
            response: StubData::String(load_contents("eval_proj_dcs.json")),
            ..EndpointStub::with_endpoint(Endpoint::DownloadConfigSpecs)
        })
        .await;
    server
        .stub(EndpointStub {
            method: Method::POST,
            response: StubData::String(r#"{"success":true}"#.into()),
            ..EndpointStub::with_endpoint(Endpoint::LogEvent)
        })
        .await;
    let options = StatsigOptionsBuilder::new()
        .specs_url(Some(server.url_for_endpoint(Endpoint::DownloadConfigSpecs)))
        .log_event_url(Some(server.url_for_endpoint(Endpoint::LogEvent)))
        .build();
    (server, options)
}

async fn evaluate(client: &Statsig) {
    client.initialize().await.unwrap();
    let user = StatsigUser::with_user_id("user-d");
    client.get_experiment(&user, "test_experiment_no_targeting");
    client.get_experiment(&user, "test_experiment_no_targeting");
    client.log_event(&user, "purchase", None, None);
    client.flush_events().await;
}

#[tokio::test]
async fn builder_defaults_to_http() {
    let (server, options) = local_options().await;
    let client = Statsig::builder("secret-http").options(options).build();
    evaluate(&client).await;
    assert!(client.get_exposure_delivery_stats().is_null());
    assert_eventually!(|| server.get_non_diagnostics_logged_event_count() == 2);
    client.shutdown().await.unwrap();
}

#[tokio::test]
async fn adapter_and_options_compose_in_either_order() {
    for adapter_first in [true, false] {
        let (server, options) = local_options().await;
        let receiver = Arc::new(Receiver::default());
        let builder: StatsigBuilder = Statsig::builder(format!("secret-byo-{adapter_first}"));
        let client = if adapter_first {
            builder.exposure_adapter(receiver.clone()).options(options)
        } else {
            builder
                .options(Arc::new(options))
                .exposure_adapter(receiver.clone())
        }
        .build();
        evaluate(&client).await;
        assert_eventually!(
            || client.get_delivery_queue_stats()["diagnostics"]["admitted"]
                .as_u64()
                .unwrap()
                > 0
        );
        client
            .flush_diagnostics(Duration::from_secs(3))
            .await
            .unwrap();
        assert_eventually!(|| server.get_logged_event_count() > 0);
        assert_eq!(server.get_non_diagnostics_logged_event_count(), 0);
        client.shutdown().await.unwrap();

        let records = receiver.0.lock().unwrap();
        assert_eq!(records.len(), 2);
        assert!(records
            .iter()
            .any(|r| r["kind"] == "experiment" && r["identity"]["userID"] == "user-d"));
        assert!(records
            .iter()
            .any(|r| r["kind"] == "event" && r["eventName"] == "purchase"));
    }
}
