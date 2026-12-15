mod utils;

use std::collections::HashSet;
use std::sync::Arc;

use crate::utils::mock_event_logging_adapter::MockEventLoggingAdapter;
use crate::utils::mock_specs_adapter::MockSpecsAdapter;
use serde_json::{json, Value};
use statsig_rust::{
    ClientInitResponseOptions, GCIRResponseFormat, HashAlgorithm, Statsig, StatsigOptions,
    StatsigUser,
};

const FIXTURE: &str = "tests/data/dcs_ai_configs.json";

async fn setup_statsig() -> Statsig {
    let mut statsig_options = StatsigOptions::new();
    statsig_options.specs_adapter = Some(Arc::new(MockSpecsAdapter::with_data(FIXTURE)));
    statsig_options.event_logging_adapter = Some(Arc::new(MockEventLoggingAdapter::new()));

    let statsig = Statsig::new("secret-key", Some(Arc::new(statsig_options)));
    statsig.initialize().await.unwrap();
    statsig
}

#[tokio::test]
async fn test_ai_config_versions_are_left_out_of_every_gcir_format() {
    let statsig = setup_statsig().await;
    let user = StatsigUser::with_user_id("a-user");
    // A pipeline copy of a config named "prompt", and a name with other
    // characters, are not AI config versions.
    let expected: HashSet<String> = ["a_config", "agent:my_agent", "prompt::trigger"]
        .map(String::from)
        .into();

    for (label, format) in [
        ("v1", GCIRResponseFormat::Initialize),
        (
            "v2",
            GCIRResponseFormat::InitializeWithSecondaryExposureMapping,
        ),
        ("v3", GCIRResponseFormat::InitializeV2),
    ] {
        let options = ClientInitResponseOptions {
            hash_algorithm: Some(HashAlgorithm::None),
            response_format: Some(format),
            ..Default::default()
        };
        let response: Value = serde_json::from_str(
            &statsig.get_client_init_response_with_options_as_string(&user, &options),
        )
        .unwrap();

        let names: HashSet<String> = response["dynamic_configs"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(names, expected, "{label}");
    }
}

#[tokio::test]
async fn test_server_sdk_still_reads_ai_config_versions() {
    let statsig = setup_statsig().await;
    let user = StatsigUser::with_user_id("a-user");

    let prompt_version = statsig.get_dynamic_config(&user, "prompt:3xVqT9pLmN2wRbK8sYdFhJ");
    assert_eq!(prompt_version.value.get("model"), Some(&json!("gpt-5")));

    let agent_version = statsig.get_dynamic_config(&user, "agent:6gHtR4kWzQ1cNvB7mXpLsE");
    assert_eq!(
        agent_version.value.get("instructions"),
        Some(&json!("Answer support questions."))
    );
}
