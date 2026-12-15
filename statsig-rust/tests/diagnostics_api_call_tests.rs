mod utils;

use serde_json::{json, Value};
use serial_test::serial;
use statsig_rust::statsig_global::StatsigGlobal;
use statsig_rust::{Statsig, StatsigOptions, StatsigUser};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use utils::diagnostics_helpers::get_markers_for_context;
use utils::helpers::load_contents;
use utils::mock_event_logging_adapter::MockEventLoggingAdapter;
use utils::mock_scrapi::{Endpoint, EndpointStub, Method, MockScrapi, StubData};

const API_CALL_KEYS: &[&str] = &[
    "check_gate",
    "get_dynamic_config",
    "get_experiment",
    "get_layer",
    "get_client_initialize_response",
];

async fn setup(
    sdk_key: &str,
    api_call_rate: f64,
) -> (MockScrapi, Arc<MockEventLoggingAdapter>, Statsig) {
    setup_with_window(sdk_key, api_call_rate, "50").await
}

async fn setup_with_window(
    sdk_key: &str,
    api_call_rate: f64,
    window_ms: &str,
) -> (MockScrapi, Arc<MockEventLoggingAdapter>, Statsig) {
    setup_with_dcs(sdk_key, api_call_rate, window_ms, "eval_proj_dcs.json").await
}

async fn setup_with_dcs(
    sdk_key: &str,
    api_call_rate: f64,
    window_ms: &str,
    dcs_file: &str,
) -> (MockScrapi, Arc<MockEventLoggingAdapter>, Statsig) {
    let dcs: Value = serde_json::from_str(&load_contents(dcs_file)).unwrap();
    setup_with_dcs_value(sdk_key, api_call_rate, window_ms, dcs).await
}

async fn setup_with_dcs_value(
    sdk_key: &str,
    api_call_rate: f64,
    window_ms: &str,
    mut dcs: Value,
) -> (MockScrapi, Arc<MockEventLoggingAdapter>, Statsig) {
    std::env::set_var("STATSIG_TEST_OVERRIDE_TICK_INTERVAL_MS", "10");
    std::env::set_var("STATSIG_TEST_OVERRIDE_API_CALL_WINDOW_MS", window_ms);

    let mock_scrapi = MockScrapi::new().await;
    dcs["diagnostics"] = json!({ "initialize": 10000, "api_call": api_call_rate });
    mock_scrapi
        .stub(EndpointStub {
            method: Method::GET,
            response: StubData::String(dcs.to_string()),
            res_headers: Some(HashMap::from([(
                "Content-Type".to_string(),
                "application/json".to_string(),
            )])),
            ..EndpointStub::with_endpoint(Endpoint::DownloadConfigSpecs)
        })
        .await;

    let logger = Arc::new(MockEventLoggingAdapter::new());
    let options = StatsigOptions {
        specs_url: Some(mock_scrapi.url_for_endpoint(Endpoint::DownloadConfigSpecs)),
        event_logging_adapter: Some(logger.clone()),
        ..StatsigOptions::new()
    };
    let statsig = Statsig::new(sdk_key, Some(Arc::new(options)));
    statsig.initialize().await.unwrap();

    (mock_scrapi, logger, statsig)
}

fn call_every_method(statsig: &Statsig, user: &StatsigUser) {
    statsig.check_gate(user, "test_public");
    statsig.get_dynamic_config(user, "test_email_config");
    statsig.get_experiment(user, "experiment_with_many_params");
    statsig.get_layer(user, "layer_with_many_params");
    statsig.get_client_init_response(user);
    statsig.get_client_init_response_as_string(user);
}

// The raw and string variants are what most bindings call.
#[cfg(feature = "ffi-support")]
fn call_every_raw_method(statsig: &Statsig, user: &StatsigUser) {
    use statsig_rust::{
        ClientInitResponseOptions, DynamicConfigEvaluationOptions, ExperimentEvaluationOptions,
        FeatureGateEvaluationOptions, LayerEvaluationOptions,
    };

    statsig.use_raw_feature_gate_with_options(
        user,
        "test_public",
        FeatureGateEvaluationOptions::default(),
        |_| (),
    );
    statsig.use_raw_dynamic_config_with_options(
        user,
        "test_email_config",
        DynamicConfigEvaluationOptions::default(),
        |_| (),
    );
    statsig.use_raw_experiment_with_options(
        user,
        "experiment_with_many_params",
        ExperimentEvaluationOptions::default(),
        |_| (),
    );
    statsig.use_raw_layer_with_options(
        user,
        "layer_with_many_params",
        LayerEvaluationOptions::default(),
        |_| (),
    );
    statsig.get_client_init_response_with_options_as_string(
        user,
        &ClientInitResponseOptions::default(),
    );
}

/// Calls every method and flushes until api_call markers for all keys are logged.
async fn collect_api_call_markers(
    statsig: &Statsig,
    logger: &MockEventLoggingAdapter,
    max_wait: Duration,
) -> Vec<Value> {
    collect_api_call_markers_with(statsig, logger, max_wait, call_every_method, API_CALL_KEYS).await
}

async fn collect_api_call_markers_with(
    statsig: &Statsig,
    logger: &MockEventLoggingAdapter,
    max_wait: Duration,
    call_methods: fn(&Statsig, &StatsigUser),
    expected_keys: &[&str],
) -> Vec<Value> {
    let user = StatsigUser::with_user_id("a-user");
    let start = Instant::now();
    loop {
        call_methods(statsig, &user);
        statsig.flush_events().await;

        let markers = get_markers_for_context(logger, "api_call");
        let keys: HashSet<&str> = markers.iter().filter_map(|m| m["key"].as_str()).collect();
        if expected_keys.iter().all(|k| keys.contains(k)) || start.elapsed() > max_wait {
            return markers;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ------------------------------------------------------------------------------- [ First Call After Fork ]

/// Forks once the first sampled window is open, then makes `call` in the
/// forked child before and after its background tasks have recovered. The
/// first call races the diagnostics listener's restart, so it must be left
/// unrecorded rather than logged with only its end marker. Returns whether the
/// child logged exactly one start/end pair for `key`.
#[cfg(unix)]
fn forked_child_logs_only_complete_pairs(
    sdk_key: &str,
    dcs_file: &str,
    key: &str,
    call: fn(&Statsig, &StatsigUser),
) -> bool {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    // a window far longer than the test, so shutdown sends this one call
    let (_mock_scrapi, logger, statsig) = runtime.block_on(async {
        let setup = setup_with_dcs(sdk_key, 10000.0, "600000", dcs_file).await;
        // the first window opens on an early event logger tick, once rates are loaded
        tokio::time::sleep(Duration::from_millis(200)).await;
        setup
    });

    // what host pre-fork hooks do, so the child doesn't inherit live workers
    StatsigGlobal::reset();
    let child_pid = unsafe { libc::fork() };
    assert!(child_pid >= 0, "fork failed");
    if child_pid == 0 {
        let user = StatsigUser::with_user_id("a-user");
        call(&statsig, &user);
        std::thread::sleep(Duration::from_millis(200));
        call(&statsig, &user);
        let child_runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _ = child_runtime.block_on(statsig.shutdown());
        let markers = get_markers_for_context(&logger, "api_call");
        let paired = is_one_paired_call(&markers, key);
        if !paired {
            eprintln!("forked child's api_call markers: {markers:?}");
        }
        unsafe { libc::_exit(if paired { 0 } else { 1 }) };
    }

    let status = wait_for_child(child_pid, Duration::from_secs(10));
    runtime.block_on(statsig.shutdown()).unwrap();
    libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
}

#[cfg(unix)]
fn wait_for_child(child_pid: libc::pid_t, timeout: Duration) -> libc::c_int {
    let deadline = Instant::now() + timeout;
    loop {
        let mut status = 0;
        let result = unsafe { libc::waitpid(child_pid, &mut status, libc::WNOHANG) };
        assert!(result >= 0, "waitpid failed");
        if result == child_pid {
            return status;
        }
        if Instant::now() >= deadline {
            unsafe {
                libc::kill(child_pid, libc::SIGKILL);
                libc::waitpid(child_pid, &mut status, 0);
            }
            return status;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether the markers are exactly one start/end pair for `key`.
fn is_one_paired_call(markers: &[Value], key: &str) -> bool {
    let start = markers.iter().find(|m| m["action"] == "start");
    let end = markers.iter().find(|m| m["action"] == "end");
    match (start, end) {
        (Some(start), Some(end)) => {
            markers.len() == 2
                && start["key"] == key
                && end["key"] == key
                && start["markerID"] == end["markerID"]
        }
        _ => false,
    }
}

#[tokio::test]
#[serial]
async fn test_sampled_api_calls_are_logged_with_paired_markers() {
    let (_mock_scrapi, logger, statsig) = setup("secret-diag-api-call", 10000.0).await;

    let markers = collect_api_call_markers(&statsig, &logger, Duration::from_secs(5)).await;
    statsig.shutdown().await.unwrap();

    let keys: HashSet<&str> = markers.iter().filter_map(|m| m["key"].as_str()).collect();
    for key in API_CALL_KEYS {
        assert!(
            keys.contains(key),
            "no api_call markers for {key}: {keys:?}"
        );
    }

    let mut starts: HashMap<String, &Value> = HashMap::new();
    let mut ends: HashMap<String, &Value> = HashMap::new();
    for marker in &markers {
        assert!(marker["step"].is_null());
        let id = marker["markerID"].as_str().expect("markerID").to_string();
        match marker["action"].as_str() {
            Some("start") => starts.insert(id, marker),
            Some("end") => ends.insert(id, marker),
            other => panic!("unexpected action {other:?}"),
        };
    }

    // A window can end between a call's start and end, so only check the pairs
    // that landed in the same events.
    let mut checked = 0;
    for (id, start) in &starts {
        let Some(end) = ends.get(id) else {
            continue;
        };
        checked += 1;
        assert_eq!(start["key"], end["key"]);
        assert_eq!(end["success"], true);

        if start["key"] == "get_client_initialize_response" {
            assert!(start["configName"].is_null());
            assert!(end["evaluationDetails"].is_null());
        } else {
            assert!(start["configName"].is_string());
            assert_eq!(start["configName"], end["configName"]);
            assert_eq!(end["evaluationDetails"]["reason"], "Network:Recognized");
        }
    }
    assert!(
        checked >= API_CALL_KEYS.len(),
        "only {checked} complete pairs"
    );
}

#[tokio::test]
#[serial]
async fn test_api_calls_are_not_logged_when_sampled_out() {
    let (_mock_scrapi, logger, statsig) = setup("secret-diag-api-call-off", 0.0).await;

    // several 50ms windows pass, none of them sampled
    let markers = collect_api_call_markers(&statsig, &logger, Duration::from_millis(500)).await;
    statsig.shutdown().await.unwrap();

    assert!(
        markers.is_empty(),
        "unexpected api_call markers: {markers:?}"
    );
}

#[cfg(feature = "ffi-support")]
#[tokio::test]
#[serial]
async fn test_raw_and_string_methods_log_the_same_api_call_keys() {
    let (_mock_scrapi, logger, statsig) = setup("secret-diag-api-call-raw", 10000.0).await;

    let markers = collect_api_call_markers_with(
        &statsig,
        &logger,
        Duration::from_secs(5),
        call_every_raw_method,
        API_CALL_KEYS,
    )
    .await;
    statsig.shutdown().await.unwrap();

    let keys: HashSet<&str> = markers.iter().filter_map(|m| m["key"].as_str()).collect();
    for key in API_CALL_KEYS {
        assert!(
            keys.contains(key),
            "no api_call markers for {key}: {keys:?}"
        );
    }
    for marker in markers.iter().filter(|m| m["action"] == "end") {
        assert_eq!(marker["success"], true, "{marker}");
    }
}

#[tokio::test]
#[serial]
async fn test_shutdown_sends_the_open_api_call_window() {
    // a window far longer than the test, so only shutdown can send its markers
    let (_mock_scrapi, logger, statsig) =
        setup_with_window("secret-diag-api-call-shutdown", 10000.0, "600000").await;
    // the first window opens on an early event logger tick, once rates are loaded
    tokio::time::sleep(Duration::from_millis(200)).await;

    let user = StatsigUser::with_user_id("a-user");
    call_every_method(&statsig, &user);
    tokio::time::sleep(Duration::from_millis(100)).await; // markers reach diagnostics asynchronously
    statsig.flush_events().await;
    assert!(get_markers_for_context(&logger, "api_call").is_empty());

    statsig.shutdown().await.unwrap();

    let markers = get_markers_for_context(&logger, "api_call");
    let keys: HashSet<&str> = markers.iter().filter_map(|m| m["key"].as_str()).collect();
    for key in API_CALL_KEYS {
        assert!(
            keys.contains(key),
            "no api_call markers for {key}: {keys:?}"
        );
    }
}

// Markers reach diagnostics through an async queue. On this current-thread
// runtime, calls made right before shutdown are still queued when it starts.
#[tokio::test]
#[serial]
async fn test_shutdown_includes_calls_made_right_before_it() {
    let (_mock_scrapi, logger, statsig) =
        setup_with_window("secret-diag-api-call-shutdown-race", 10000.0, "600000").await;
    // the first window opens on an early event logger tick, once rates are loaded
    tokio::time::sleep(Duration::from_millis(200)).await;

    let user = StatsigUser::with_user_id("a-user");
    call_every_method(&statsig, &user);
    statsig.shutdown().await.unwrap();

    let markers = get_markers_for_context(&logger, "api_call");
    let keys: HashSet<&str> = markers.iter().filter_map(|m| m["key"].as_str()).collect();
    for key in API_CALL_KEYS {
        assert!(
            keys.contains(key),
            "no api_call markers for {key}: {keys:?}"
        );
    }
}

// The api_call drain at shutdown counts against the caller's timeout. A second
// shutdown has no running diagnostics observer, so the drain cannot finish.
#[tokio::test]
#[serial]
async fn test_shutdown_stays_within_its_timeout_when_diagnostics_cannot_drain() {
    let (_mock_scrapi, _logger, statsig) =
        setup_with_window("secret-diag-api-call-shutdown-timeout", 10000.0, "600000").await;
    // the first window opens on an early event logger tick, once rates are loaded
    tokio::time::sleep(Duration::from_millis(200)).await;
    statsig.shutdown().await.unwrap();

    // calls recorded after the observer stopped leave markers the drain can't take in
    call_every_method(&statsig, &StatsigUser::with_user_id("a-user"));

    let start = std::time::Instant::now();
    let _ = statsig
        .shutdown_with_timeout(Duration::from_millis(10))
        .await;
    let elapsed = start.elapsed();

    assert!(
        elapsed < Duration::from_millis(200),
        "shutdown_with_timeout(10ms) took {elapsed:?}"
    );
}

// ------------------------------------------------------------------------------- [ Parameter Store ]

const PARAM_STORE: &str = "a_param_store";

// a_param_store's parameters are backed by a gate, experiments, a layer and a
// dynamic config, so every getter evaluates one of them internally.
fn call_every_parameter_store_method(statsig: &Statsig, user: &StatsigUser) {
    use statsig_rust::ParameterStoreEvaluationOptions;

    statsig.get_string_parameter_from_store(user, PARAM_STORE, "a_string_param", None, None);
    statsig.get_boolean_parameter_from_store(user, PARAM_STORE, "a_bool_param", None, None);
    statsig.get_float_parameter_from_store(user, PARAM_STORE, "a_num_param", None, None);
    statsig.get_integer_parameter_from_store(user, PARAM_STORE, "a_num_param", None, None);
    statsig.get_array_parameter_from_store(user, PARAM_STORE, "an_array_param", None, None);
    statsig.get_object_parameter_from_store(user, PARAM_STORE, "an_object_param", None, None);
    let _ = statsig.get_parameter_names_from_store(user, PARAM_STORE);

    let store = statsig.get_parameter_store(PARAM_STORE);
    let _: Option<String> = store.get_opt(user, "another_string_param");
    let _ = statsig
        .get_parameter_store_with_options(PARAM_STORE, ParameterStoreEvaluationOptions::default());
    let _ = statsig.get_parameter_store_for_user(user, PARAM_STORE);
}

#[tokio::test]
#[serial]
async fn test_parameter_store_calls_are_logged_without_their_inner_evaluations() {
    let (_mock_scrapi, logger, statsig) = setup_with_dcs(
        "secret-diag-api-call-param-store",
        10000.0,
        "50",
        "demo_proj_dcs.json",
    )
    .await;

    let markers = collect_api_call_markers_with(
        &statsig,
        &logger,
        Duration::from_secs(5),
        call_every_parameter_store_method,
        &["get_parameter_store"],
    )
    .await;
    statsig.shutdown().await.unwrap();

    assert!(!markers.is_empty(), "no api_call markers");
    // the gate/experiment/layer/config reads behind each parameter are part of
    // the parameter store call, not separate check_gate/get_experiment calls
    let keys: HashSet<&str> = markers.iter().filter_map(|m| m["key"].as_str()).collect();
    assert_eq!(keys, HashSet::from(["get_parameter_store"]));

    for marker in &markers {
        assert_eq!(marker["configName"], PARAM_STORE, "{marker}");
        if marker["action"] == "end" {
            assert_eq!(marker["success"], true, "{marker}");
            assert_eq!(
                marker["evaluationDetails"]["reason"], "Network:Recognized",
                "{marker}"
            );
        }
    }
}

#[tokio::test]
#[serial]
async fn test_evaluations_after_a_parameter_store_call_are_still_logged() {
    let (_mock_scrapi, logger, statsig) = setup_with_dcs(
        "secret-diag-api-call-param-store-then-eval",
        10000.0,
        "50",
        "demo_proj_dcs.json",
    )
    .await;

    // the nested-call guard must not leak past the parameter store call
    let markers = collect_api_call_markers_with(
        &statsig,
        &logger,
        Duration::from_secs(5),
        |statsig, user| {
            statsig.get_string_parameter_from_store(
                user,
                PARAM_STORE,
                "a_string_param",
                None,
                None,
            );
            statsig.check_gate(user, "partial_gate");
        },
        &["get_parameter_store", "check_gate"],
    )
    .await;
    statsig.shutdown().await.unwrap();

    let keys: HashSet<&str> = markers.iter().filter_map(|m| m["key"].as_str()).collect();
    assert_eq!(keys, HashSet::from(["get_parameter_store", "check_gate"]));
}

#[cfg(unix)]
#[test]
#[serial]
fn test_parameter_reads_in_a_forked_child_log_only_complete_pairs() {
    assert!(forked_child_logs_only_complete_pairs(
        "secret-diag-api-call-param-store-after-fork",
        "demo_proj_dcs.json",
        "get_parameter_store",
        |statsig, user| {
            statsig.get_string_parameter_from_store(
                user,
                PARAM_STORE,
                "a_string_param",
                None,
                None,
            );
        },
    ));
}

#[tokio::test]
#[serial]
async fn test_parameter_fallback_reports_the_backing_configs_reason() {
    let mut dcs: Value = serde_json::from_str(&load_contents("demo_proj_dcs.json")).unwrap();
    dcs["param_stores"][PARAM_STORE]["parameters"]["missing_config_param"] = json!({
        "name": "missing_config_param",
        "ref_type": "dynamic_config",
        "param_type": "string",
        "config_name": "a_config_that_does_not_exist",
        "param_name": "red",
    });
    let (_mock_scrapi, logger, statsig) = setup_with_dcs_value(
        "secret-diag-api-call-param-store-fallback",
        10000.0,
        "600000",
        dcs,
    )
    .await;
    // the first window opens on an early event logger tick, once rates are loaded
    tokio::time::sleep(Duration::from_millis(200)).await;

    let user = StatsigUser::with_user_id("a-user");
    let value = statsig.get_string_parameter_from_store(
        &user,
        PARAM_STORE,
        "missing_config_param",
        Some("fallback".to_string()),
        None,
    );
    assert_eq!(value.as_deref(), Some("fallback"));
    statsig.shutdown().await.unwrap();

    let markers = get_markers_for_context(&logger, "api_call");
    assert!(
        is_one_paired_call(&markers, "get_parameter_store"),
        "{markers:?}"
    );
    let end = markers.iter().find(|m| m["action"] == "end").unwrap();
    assert_eq!(
        end["evaluationDetails"]["reason"], "Network:Unrecognized",
        "{end}"
    );
}

// ------------------------------------------------------------------------------- [ Log Event ]

fn call_every_log_event_method(statsig: &Statsig, user: &StatsigUser) {
    let typed = HashMap::from([("k".to_string(), json!(1))]);
    statsig.log_event(user, "event_string_value", Some("v".into()), None);
    statsig.log_event_with_number(user, "event_number_value", Some(1.5), None);
    statsig.log_event_with_typed_metadata(user, "event_typed_metadata", None, Some(typed.clone()));
    statsig.log_event_with_number_and_typed_metadata(
        user,
        "event_number_typed_metadata",
        Some(2.0),
        Some(typed),
    );
}

#[tokio::test]
#[serial]
async fn test_log_event_calls_are_logged_with_the_event_name() {
    let (_mock_scrapi, logger, statsig) = setup("secret-diag-api-call-log-event", 10000.0).await;

    let markers = collect_api_call_markers_with(
        &statsig,
        &logger,
        Duration::from_secs(5),
        call_every_log_event_method,
        &["log_event"],
    )
    .await;
    statsig.shutdown().await.unwrap();

    let keys: HashSet<&str> = markers.iter().filter_map(|m| m["key"].as_str()).collect();
    assert_eq!(keys, HashSet::from(["log_event"]));

    let names: HashSet<&str> = markers
        .iter()
        .filter_map(|m| m["configName"].as_str())
        .collect();
    assert_eq!(
        names,
        HashSet::from([
            "event_string_value",
            "event_number_value",
            "event_typed_metadata",
            "event_number_typed_metadata",
        ])
    );
    for marker in markers.iter().filter(|m| m["action"] == "end") {
        assert_eq!(marker["success"], true, "{marker}");
        assert!(marker["evaluationDetails"].is_null(), "{marker}");
    }
}

// log_event_with_number and the typed-metadata variants start their marker
// before internalize_user recovers the background tasks
#[cfg(unix)]
#[test]
#[serial]
fn test_numeric_log_events_in_a_forked_child_log_only_complete_pairs() {
    assert!(forked_child_logs_only_complete_pairs(
        "secret-diag-api-call-log-event-after-fork",
        "eval_proj_dcs.json",
        "log_event",
        |statsig, user| statsig.log_event_with_number(user, "event_number_value", Some(1.5), None),
    ));
}

// ------------------------------------------------------------------------------- [ Manual Exposures ]

const MANUAL_EXPOSURE_CALLS: &[(&str, &str)] = &[
    ("manually_log_gate_exposure", "test_public"),
    ("manually_log_dynamic_config_exposure", "test_email_config"),
    (
        "manually_log_experiment_exposure",
        "experiment_with_many_params",
    ),
    (
        "manually_log_layer_parameter_exposure",
        "layer_with_many_params",
    ),
];

fn call_every_manual_exposure_method(statsig: &Statsig, user: &StatsigUser) {
    statsig.manually_log_gate_exposure(user, "test_public");
    statsig.manually_log_dynamic_config_exposure(user, "test_email_config");
    statsig.manually_log_experiment_exposure(user, "experiment_with_many_params");
    statsig.manually_log_layer_parameter_exposure(
        user,
        "layer_with_many_params",
        "a_string".to_string(),
    );
}

#[tokio::test]
#[serial]
async fn test_manual_exposure_calls_are_logged_under_their_own_keys() {
    let (_mock_scrapi, logger, statsig) =
        setup("secret-diag-api-call-manual-exposure", 10000.0).await;

    let expected_keys: Vec<&str> = MANUAL_EXPOSURE_CALLS.iter().map(|(k, _)| *k).collect();
    let markers = collect_api_call_markers_with(
        &statsig,
        &logger,
        Duration::from_secs(5),
        call_every_manual_exposure_method,
        &expected_keys,
    )
    .await;
    statsig.shutdown().await.unwrap();

    // their evaluations aren't counted as check_gate/get_experiment etc.
    let keys: HashSet<&str> = markers.iter().filter_map(|m| m["key"].as_str()).collect();
    assert_eq!(keys, expected_keys.iter().copied().collect::<HashSet<_>>());

    for (key, config_name) in MANUAL_EXPOSURE_CALLS {
        let end = markers
            .iter()
            .find(|m| m["key"] == *key && m["action"] == "end")
            .unwrap_or_else(|| panic!("no end marker for {key}"));
        assert_eq!(end["configName"], *config_name, "{end}");
        assert_eq!(end["success"], true, "{end}");
        assert_eq!(
            end["evaluationDetails"]["reason"], "Network:Recognized",
            "{end}"
        );
    }
}

// the manual exposure methods start their marker before internalize_user
// recovers the background tasks
#[cfg(unix)]
#[test]
#[serial]
fn test_manual_exposures_in_a_forked_child_log_only_complete_pairs() {
    assert!(forked_child_logs_only_complete_pairs(
        "secret-diag-api-call-manual-exposure-after-fork",
        "eval_proj_dcs.json",
        "manually_log_gate_exposure",
        |statsig, user| statsig.manually_log_gate_exposure(user, "test_public"),
    ));
}

// ------------------------------------------------------------------------------- [ CMAB ]

const CMAB_NAME: &str = "cmab_never_explore";

fn call_every_cmab_method(statsig: &Statsig, user: &StatsigUser) {
    let ranked = statsig.get_cmab_ranked_groups(user, CMAB_NAME);
    let group_id = ranked
        .first()
        .map(|g| g.rule_id.as_str().to_string())
        .unwrap_or_default();
    statsig.log_cmab_exposure_for_group(user, CMAB_NAME, group_id);
}

#[tokio::test]
#[serial]
async fn test_cmab_calls_are_logged_under_their_own_keys() {
    let (_mock_scrapi, logger, statsig) = setup_with_dcs(
        "secret-diag-api-call-cmab",
        10000.0,
        "50",
        "dcs_cmab_exposure_rule_id.json",
    )
    .await;

    let markers = collect_api_call_markers_with(
        &statsig,
        &logger,
        Duration::from_secs(5),
        call_every_cmab_method,
        &["get_cmab_ranked_groups", "log_cmab_exposure"],
    )
    .await;
    statsig.shutdown().await.unwrap();

    // the experiment evaluation behind each call isn't counted as get_experiment
    let keys: HashSet<&str> = markers.iter().filter_map(|m| m["key"].as_str()).collect();
    assert_eq!(
        keys,
        HashSet::from(["get_cmab_ranked_groups", "log_cmab_exposure"])
    );

    for marker in &markers {
        assert_eq!(marker["configName"], CMAB_NAME, "{marker}");
        if marker["action"] != "end" {
            continue;
        }
        assert_eq!(marker["success"], true, "{marker}");
        if marker["key"] == "log_cmab_exposure" {
            assert_eq!(
                marker["evaluationDetails"]["reason"], "Network:Recognized",
                "{marker}"
            );
        } else {
            // ranking doesn't produce evaluation details
            assert!(marker["evaluationDetails"].is_null(), "{marker}");
        }
    }
}

// ------------------------------------------------------------------------------- [ Entity Lists ]

fn call_every_entity_list_method(statsig: &Statsig, _user: &StatsigUser) {
    statsig.get_feature_gate_list();
    statsig.get_dynamic_config_list();
    statsig.get_experiment_list();
    statsig.get_autotune_list();
    statsig.get_parameter_store_list();
    statsig.get_layer_list();
}

#[tokio::test]
#[serial]
async fn test_entity_list_calls_are_logged_with_the_entity_type() {
    let (_mock_scrapi, logger, statsig) = setup("secret-diag-api-call-entity-list", 10000.0).await;

    let markers = collect_api_call_markers_with(
        &statsig,
        &logger,
        Duration::from_secs(5),
        call_every_entity_list_method,
        &["get_entity_list"],
    )
    .await;
    statsig.shutdown().await.unwrap();

    let keys: HashSet<&str> = markers.iter().filter_map(|m| m["key"].as_str()).collect();
    assert_eq!(keys, HashSet::from(["get_entity_list"]));

    let entity_types: HashSet<&str> = markers
        .iter()
        .filter_map(|m| m["configName"].as_str())
        .collect();
    assert_eq!(
        entity_types,
        HashSet::from([
            "feature_gate",
            "dynamic_config",
            "experiment",
            "autotune",
            "parameter_store",
            "layer",
        ])
    );
    for marker in markers.iter().filter(|m| m["action"] == "end") {
        assert_eq!(marker["success"], true, "{marker}");
        assert!(marker["evaluationDetails"].is_null(), "{marker}");
    }
}

// get_entity_list sends both markers without recovering the background tasks
#[cfg(unix)]
#[test]
#[serial]
fn test_entity_lists_in_a_forked_child_log_only_complete_pairs() {
    assert!(forked_child_logs_only_complete_pairs(
        "secret-diag-api-call-entity-list-after-fork",
        "eval_proj_dcs.json",
        "get_entity_list",
        |statsig, _user| {
            let _ = statsig.get_feature_gate_list();
        },
    ));
}
