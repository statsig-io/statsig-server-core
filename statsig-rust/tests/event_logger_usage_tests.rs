mod utils;

use crate::utils::mock_specs_adapter::MockSpecsAdapter;
use more_asserts::{assert_gt, assert_lt};
use serde_json::{json, Map, Value};
use statsig_rust::{FeatureGateEvaluationOptions, Statsig, StatsigOptions, StatsigUser};
use std::collections::HashSet;
use std::sync::{atomic::Ordering, Arc};
use utils::mock_event_logging_adapter::MockEventLoggingAdapter;

const DCS_EVAL_PROJ: &str = "eval_proj_dcs";
const DCS_WITH_SAMPLING: &str = "dcs_with_sampling";
const DCS_ANALYTICAL_EXPOSURE_SAMPLING: &str = "dcs_with_analytical_exposure_sampling";
const SEC_EXPO_AS_PRIMARY_FLAG: &str = "sec_expo_as_primary:abc123";

async fn setup(dcs_file: &str) -> (Statsig, Arc<MockEventLoggingAdapter>) {
    setup_with_sdk_configs_and_flags(dcs_file, None, None).await
}

async fn setup_with_sdk_configs_and_flags(
    dcs_file: &str,
    sdk_configs: Option<Map<String, Value>>,
    experimental_flags: Option<HashSet<String>>,
) -> (Statsig, Arc<MockEventLoggingAdapter>) {
    let logging_adapter = Arc::new(MockEventLoggingAdapter::new());
    let dcs_path = format!("tests/data/{dcs_file}.json");
    let specs_adapter = match sdk_configs {
        Some(sdk_configs) => Arc::new(MockSpecsAdapter::with_data_and_sdk_configs(
            &dcs_path,
            sdk_configs,
        )),
        None => Arc::new(MockSpecsAdapter::with_data(&dcs_path)),
    };

    let mut options = StatsigOptions::new();
    options.specs_adapter = Some(specs_adapter);
    options.event_logging_adapter = Some(logging_adapter.clone());
    options.experimental_flags = experimental_flags;

    let uuid = uuid::Uuid::new_v4();
    let statsig = Statsig::new(&format!("secret-{uuid}"), Some(Arc::new(options)));
    statsig.initialize().await.unwrap();

    (statsig, logging_adapter)
}

#[tokio::test]
async fn test_gate_exposures() {
    let (statsig, logging_adapter) = setup(DCS_EVAL_PROJ).await;

    let user = StatsigUser::with_user_id("a_user".to_string());
    let _ = statsig.check_gate(&user, "test_public");
    statsig.shutdown().await.unwrap();

    assert_eq!(
        logging_adapter
            .no_diagnostics_logged_event_count
            .load(Ordering::SeqCst),
        1
    );

    let event = logging_adapter.force_get_first_event();
    assert_eq!(event["eventName"], "statsig::gate_exposure");
}

#[tokio::test]
async fn test_dynamic_config_exposures() {
    let (statsig, logging_adapter) = setup(DCS_EVAL_PROJ).await;

    let user = StatsigUser::with_user_id("a_user".to_string());
    let _ = statsig.get_dynamic_config(&user, "test_email_config");
    statsig.shutdown().await.unwrap();

    assert_eq!(
        logging_adapter
            .no_diagnostics_logged_event_count
            .load(Ordering::SeqCst),
        1
    );

    let event = logging_adapter.force_get_first_event();
    assert_eq!(event["eventName"], "statsig::config_exposure");

    let metadata: &serde_json::Map<String, serde_json::Value> =
        event["metadata"].as_object().unwrap();
    assert_eq!(metadata["config"], "test_email_config");
    assert_eq!(metadata["configVersion"], "1");
    assert_eq!(metadata["rulePassed"], "false");
}

#[tokio::test]
async fn test_experiment_exposure() {
    let (statsig, logging_adapter) = setup(DCS_EVAL_PROJ).await;

    let user = StatsigUser::with_user_id("a_user".to_string());
    let _ = statsig.get_experiment(&user, "experiment_with_many_params");
    statsig.shutdown().await.unwrap();

    assert_eq!(
        logging_adapter
            .no_diagnostics_logged_event_count
            .load(Ordering::SeqCst),
        1
    );

    let event = logging_adapter.force_get_first_event();
    assert_eq!(event["eventName"], "statsig::config_exposure");
}

#[tokio::test]
async fn test_layer_exposure() {
    let (statsig, logging_adapter) = setup(DCS_EVAL_PROJ).await;

    let user = StatsigUser::with_user_id("a_user".to_string());
    let layer = statsig.get_layer(&user, "test_layer_with_holdout");
    let _ = layer.get_f64("shared_number_param", 0.0);
    statsig.shutdown().await.unwrap();

    assert_eq!(
        logging_adapter
            .no_diagnostics_logged_event_count
            .load(Ordering::SeqCst),
        1
    );

    let event = logging_adapter.force_get_first_event();
    assert_eq!(event["eventName"], "statsig::layer_exposure");

    let metadata: &serde_json::Map<String, serde_json::Value> =
        event["metadata"].as_object().unwrap();
    assert_eq!(metadata["config"], "test_layer_with_holdout");
    assert_eq!(metadata["configVersion"], "4");

    let sec_expo = event["secondaryExposures"].as_array().unwrap();
    assert_eq!(sec_expo.len(), 1);
    assert_eq!(sec_expo[0]["gate"], "layer_holdout");
}

#[tokio::test]
async fn test_custom_event() {
    let (statsig, logging_adapter) = setup(DCS_EVAL_PROJ).await;

    let user = StatsigUser::with_user_id("a_user".to_string());
    statsig.log_event(&user, "test_event", None, None);
    statsig.log_event(&user, "test_event", None, None); // verify we don't dedupe
    statsig.shutdown().await.unwrap();

    assert_eq!(
        logging_adapter
            .no_diagnostics_logged_event_count
            .load(Ordering::SeqCst),
        2
    );

    let event = logging_adapter.force_get_event_at(0);
    assert_eq!(event["eventName"], "test_event");

    let event = logging_adapter.force_get_event_at(1);
    assert_eq!(event["eventName"], "test_event");
}

#[tokio::test]
async fn test_non_exposed_checks() {
    let (statsig, logging_adapter) = setup(DCS_EVAL_PROJ).await;

    let user = StatsigUser::with_user_id("a_user".to_string());
    let _ = statsig.check_gate_with_options(
        &user,
        "test_public",
        FeatureGateEvaluationOptions {
            disable_exposure_logging: true,
        },
    );

    statsig.shutdown().await.unwrap();

    assert_eq!(
        logging_adapter
            .no_diagnostics_logged_event_count
            .load(Ordering::SeqCst),
        1
    );

    let event = logging_adapter.force_get_first_event();
    assert_eq!(event["eventName"], "statsig::non_exposed_checks");
}

// Sums the per-gate counts reported across every `statsig::non_exposed_checks`
// event the adapter received (there may be more than one if the queue flushed
// multiple times). Used to validate that no increments are lost.
fn sum_non_exposed_checks(adapter: &MockEventLoggingAdapter, gate_name: &str) -> u64 {
    let payloads = adapter.logged_payloads.lock().unwrap();
    let mut total = 0u64;

    for payload in payloads.iter() {
        let Some(events) = payload.events.as_array() else {
            continue;
        };
        for event in events {
            if event.get("eventName") != Some(&json!("statsig::non_exposed_checks")) {
                continue;
            }
            let checks_str = event
                .get("metadata")
                .and_then(|m| m.get("checks"))
                .and_then(|c| c.as_str());
            if let Some(checks_str) = checks_str {
                if let Ok(map) =
                    serde_json::from_str::<std::collections::HashMap<String, u64>>(checks_str)
                {
                    total += map.get(gate_name).copied().unwrap_or(0);
                }
            }
        }
    }

    total
}

// S2SDK-16 regression test (non-exposure counter, high QPS): 16 threads each
// run 5,000 logging-disabled gate checks concurrently against one shared
// Statsig instance. The aggregated non_exposed_checks count must equal the
// total number of checks - i.e. the lock-free sharded counter loses no
// increments under heavy concurrency.
#[tokio::test]
async fn test_non_exposed_checks_high_qps_concurrent() {
    let (statsig, logging_adapter) = setup(DCS_EVAL_PROJ).await;

    let thread_count = 16usize;
    let per_thread = 5000usize;

    std::thread::scope(|s| {
        for t in 0..thread_count {
            let statsig = &statsig;
            s.spawn(move || {
                let user = StatsigUser::with_user_id(format!("user_{t}"));
                for _ in 0..per_thread {
                    let _ = statsig.check_gate_with_options(
                        &user,
                        "test_public",
                        FeatureGateEvaluationOptions {
                            disable_exposure_logging: true,
                        },
                    );
                }
            });
        }
    });

    statsig.shutdown().await.unwrap();

    let expected = (thread_count * per_thread) as u64;
    let actual = sum_non_exposed_checks(&logging_adapter, "test_public");
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn test_exposure_dedupe() {
    let (statsig, logging_adapter) = setup(DCS_EVAL_PROJ).await;

    let user = StatsigUser::with_user_id("a_user".to_string());
    for _ in 0..10 {
        let _ = statsig.check_gate(&user, "test_public");
    }

    statsig.shutdown().await.unwrap();

    let event_count = logging_adapter
        .no_diagnostics_logged_event_count
        .load(Ordering::SeqCst);
    assert_eq!(event_count, 1);
}

#[tokio::test]
async fn test_rule_sampling() {
    let (statsig, logging_adapter) = setup(DCS_WITH_SAMPLING).await;

    fn get_for_user(statsig: &Statsig, user_id: &str) {
        let user = StatsigUser::with_user_id(user_id);
        let _ = statsig.check_gate(&user, "test_rule_sampling");
    }

    for i in 0..2010 {
        get_for_user(&statsig, &format!("user_{i}"));
    }

    statsig.shutdown().await.unwrap();

    // first expo exists and contains no sampling metadata
    let first_event = logging_adapter.force_get_event_at(0);
    let first_event_metadata = &first_event["statsigMetadata"];
    let first_event_user = &first_event["user"];
    assert_eq!(first_event["eventName"], "statsig::gate_exposure");
    assert_eq!(first_event_metadata.get("samplingMode"), None);
    assert_eq!(first_event_user.get("userID"), Some(&json!("user_0")));

    // second expo contains the expected metadata
    let second_event = logging_adapter.force_get_event_at(1);
    let second_event_metadata = &second_event["statsigMetadata"];
    assert_eq!(second_event["eventName"], "statsig::gate_exposure");
    assert_eq!(
        second_event_metadata.get("samplingMode"),
        Some(&json!("on"))
    );
    assert_eq!(second_event_metadata.get("samplingRate"), Some(&json!(201)));
    assert_eq!(
        second_event_metadata.get("shadowLogged"),
        Some(&json!("logged"))
    );

    let event_count = logging_adapter
        .no_diagnostics_logged_event_count
        .load(Ordering::SeqCst);

    // 2010 exposures. Sampled at 1 in 201. So we expect ~10 events.
    assert_gt!(event_count, 2);
    assert_lt!(event_count, 20);
}

#[tokio::test]
async fn test_analytical_secondary_gate_forces_sampled_parent_exposures() {
    let (statsig, logging_adapter) = setup(DCS_ANALYTICAL_EXPOSURE_SAMPLING).await;

    let user_count = 40;

    for i in 0..user_count {
        let user = StatsigUser::with_user_id(format!("user_{i}"));
        let _ = statsig.check_gate(&user, "parent_gate");
        let _ = statsig.get_dynamic_config(&user, "parent_config");
        let _ = statsig.get_experiment(&user, "parent_experiment");
        let layer = statsig.get_layer(&user, "parent_layer");
        let _ = layer.get_string("param", String::new());
    }

    statsig.shutdown().await.unwrap();

    let event_count = logging_adapter
        .no_diagnostics_logged_event_count
        .load(Ordering::SeqCst);

    assert_eq!(event_count, user_count * 4);
}

#[tokio::test]
async fn test_sec_expo_as_primary_ignores_analytical_gate_force_sampling() {
    let sdk_configs =
        Map::<String, Value>::from_iter([("sec_expo_number".to_string(), json!(1000))]);
    let (statsig, logging_adapter) = setup_with_sdk_configs_and_flags(
        DCS_ANALYTICAL_EXPOSURE_SAMPLING,
        Some(sdk_configs),
        Some(HashSet::from([SEC_EXPO_AS_PRIMARY_FLAG.to_string()])),
    )
    .await;

    let user_count = 40;

    for i in 0..user_count {
        let user = StatsigUser::with_user_id(format!("user_{i}"));
        let _ = statsig.check_gate(&user, "parent_gate");
        let _ = statsig.get_dynamic_config(&user, "parent_config");
        let _ = statsig.get_experiment(&user, "parent_experiment");
        let layer = statsig.get_layer(&user, "parent_layer");
        let _ = layer.get_string("param", String::new());
    }

    statsig.shutdown().await.unwrap();

    let event_count = logging_adapter
        .no_diagnostics_logged_event_count
        .load(Ordering::SeqCst);

    assert_gt!(event_count, 0);
    assert_lt!(event_count, user_count * 4);

    let payload = logging_adapter.force_get_received_payloads();
    let events = payload.events.as_array().unwrap();
    let analytics_gate_event_count = events
        .iter()
        .filter(|event| {
            event["eventName"] == json!("statsig::gate_exposure")
                && event["metadata"]["gate"] == json!("analytics_gate")
        })
        .count();
    assert_eq!(analytics_gate_event_count, user_count as usize);
}

#[tokio::test]
async fn test_layer_json_exposure_uses_serialized_sampling_info() {
    let (statsig, logging_adapter) = setup(DCS_ANALYTICAL_EXPOSURE_SAMPLING).await;

    let analytic_layer = statsig.get_layer(&StatsigUser::with_user_id("single"), "parent_layer");
    let analytic_layer_json: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&analytic_layer).unwrap()).unwrap();
    assert_eq!(
        analytic_layer_json["__exposure_info"]["has_seen_analytical_gates"],
        json!(true)
    );

    for i in 0..80 {
        let user = StatsigUser::with_user_id(format!("user_{i}"));
        let layer = statsig.get_layer(&user, "json_sampled_layer");
        let layer_json = serde_json::to_string(&layer).unwrap();

        let layer_value: serde_json::Value = serde_json::from_str(&layer_json).unwrap();
        assert_eq!(layer_value["__exposure_info"]["sampling_rate"], json!(201));

        statsig.log_layer_param_exposure_with_layer_json(layer_json, "param".to_string());
    }

    statsig.shutdown().await.unwrap();

    let event_count = logging_adapter
        .no_diagnostics_logged_event_count
        .load(Ordering::SeqCst);

    assert_lt!(event_count, 20);
}

#[test]
fn downstream_can_construct_event_and_batch_literals() {
    use statsig_rust::event_logging::{
        event_queue::batch::EventBatch, statsig_event_internal::StatsigEventInternal,
    };

    let diagnostic = StatsigEventInternal::new_diagnostic_event(Default::default());
    let event = StatsigEventInternal {
        event_data: diagnostic.event_data,
        user: diagnostic.user,
        time: 42,
        secondary_exposures: None,
    };
    let batch = EventBatch {
        attempts: 0,
        events: vec![event],
    };
    assert_eq!(batch.events[0].time, 42);
}

#[test]
fn downstream_can_construct_queued_exposure_literals() {
    use statsig_rust::event_logging::{
        event_logger::ExposureTrigger,
        event_queue::{
            queued_experiment_expo::QueuedExperimentExposureEvent, queued_expo::ExposureData,
            queued_layer_param_expo::QueuedLayerParamExposureEvent,
        },
        exposure_sampling::EvtSamplingDecision,
    };
    use statsig_rust::{user::StatsigUserLoggable, EvaluationDetails};

    let experiment = QueuedExperimentExposureEvent {
        user: StatsigUserLoggable::null(),
        experiment_name: "experiment".into(),
        rule_id: "rule".into(),
        secondary_exposures: None,
        evaluation_details: EvaluationDetails::unrecognized_no_data(),
        version: None,
        exposure_trigger: ExposureTrigger::Auto,
        sampling_decision: EvtSamplingDecision::ForceSampled,
        override_config_name: None,
        exposure_time: 12,
    };
    let layer = QueuedLayerParamExposureEvent {
        user: StatsigUserLoggable::null(),
        layer_name: "layer".into(),
        rule_id: "rule".into(),
        parameter_name: "param".into(),
        secondary_exposures: None,
        evaluation_details: EvaluationDetails::unrecognized_no_data(),
        version: None,
        exposure_trigger: ExposureTrigger::Auto,
        sampling_decision: EvtSamplingDecision::ForceSampled,
        override_config_name: None,
        is_explicit: false,
        allocated_experiment: None,
        exposure_time: 34,
    };
    let data = ExposureData {
        event_name: "statsig::gate_exposure",
        spec_name: statsig_rust::interned_string::InternedString::from_str_ref("gate"),
        rule_id: None,
        exposure_time: 56,
        trigger: ExposureTrigger::Auto,
        evaluation_details: EvaluationDetails::unrecognized_no_data(),
        secondary_exposures: None,
        undelegated_secondary_exposures: None,
        version: None,
        override_spec_name: None,
        exposure_info: None,
        gate_value: Some(true),
        rule_passed: None,
        is_user_in_experiment: None,
        parameter_name: None,
        explicit_params: None,
        allocated_experiment: None,
    };
    assert_eq!(experiment.into_statsig_event_internal().time, 12);
    assert_eq!(layer.into_statsig_event_internal().time, 34);
    assert_eq!(data.exposure_time, 56);
}
