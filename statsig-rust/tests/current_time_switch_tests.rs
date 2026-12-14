mod utils;

use crate::utils::mock_event_logging_adapter::MockEventLoggingAdapter;
use crate::utils::mock_specs_adapter::MockSpecsAdapter;
use chrono::Utc;
use serde_json::{json, Value};
use statsig_rust::{Statsig, StatsigOptions, StatsigUser};
use std::sync::Arc;

// A V2 Switch compiles each scheduled phase to a rule with current_time
// gte/lt conditions, ahead of the base allocation rule (STADXP-1144).

const HOUR_MS: i64 = 60 * 60 * 1000;

fn time_condition(operator: &str, target_ms: i64) -> Value {
    json!({
        "type": "current_time",
        "targetValue": target_ms,
        "operator": operator,
        "field": null,
        "additionalValues": {},
        "isDeviceBased": false,
        "idType": "userID"
    })
}

fn phase_rule(id: &str, conditions: &[&str], month: &str) -> Value {
    json!({
        "name": id,
        "groupName": month,
        "passPercentage": 100,
        "conditions": conditions,
        "returnValue": { "month": month },
        "id": id,
        "salt": id,
        "isDeviceBased": false,
        "idType": "userID"
    })
}

// phase 1 (November) runs [phase_1_start, switch_at); phase 2 (December) is
// open-ended from switch_at; the base allocation serves November.
fn switch_specs(phase_1_start: i64, switch_at: i64) -> String {
    json!({
        "has_updates": true,
        "time": Utc::now().timestamp_millis(),
        "feature_gates": {},
        "layer_configs": {},
        "id_lists": {},
        "experiment_to_layer": {},
        "dynamic_configs": {
            "a_switch_config": {
                "type": "dynamic_config",
                "salt": "switch-salt",
                "enabled": true,
                "defaultValue": { "month": "default" },
                "rules": [
                    phase_rule("phase_1", &["p1_start", "p1_end"], "November"),
                    phase_rule("phase_2", &["p2_start"], "December"),
                    phase_rule("base", &["public"], "November"),
                ],
                "isDeviceBased": false,
                "idType": "userID",
                "entity": "dynamic_config",
                "version": 1
            }
        },
        "condition_map": {
            "p1_start": time_condition("gte", phase_1_start),
            "p1_end": time_condition("lt", switch_at),
            "p2_start": time_condition("gte", switch_at),
            "public": {
                "type": "public",
                "targetValue": null,
                "operator": null,
                "field": null,
                "additionalValues": {},
                "isDeviceBased": false,
                "idType": "userID"
            }
        }
    })
    .to_string()
}

async fn evaluate(specs: String) -> (String, Option<String>) {
    let options = StatsigOptions {
        specs_adapter: Some(Arc::new(MockSpecsAdapter::with_json_data(specs))),
        event_logging_adapter: Some(Arc::new(MockEventLoggingAdapter::new())),
        ..StatsigOptions::default()
    };

    let statsig = Statsig::new("secret-key", Some(Arc::new(options)));
    statsig.initialize().await.unwrap();

    let user = StatsigUser::with_user_id("a_user".to_string());
    let config = statsig.get_dynamic_config(&user, "a_switch_config");
    statsig.shutdown().await.unwrap();

    let month = config.get_opt::<String>("month");
    (config.rule_id, month)
}

#[tokio::test]
async fn test_serves_open_ended_phase_after_switch() {
    let now = Utc::now().timestamp_millis();
    let (rule_id, month) = evaluate(switch_specs(now - 2 * HOUR_MS, now - HOUR_MS)).await;

    assert_eq!(rule_id, "phase_2");
    assert_eq!(month.as_deref(), Some("December"));
}

#[tokio::test]
async fn test_serves_first_phase_before_switch() {
    let now = Utc::now().timestamp_millis();
    let (rule_id, month) = evaluate(switch_specs(now - HOUR_MS, now + HOUR_MS)).await;

    assert_eq!(rule_id, "phase_1");
    assert_eq!(month.as_deref(), Some("November"));
}

#[tokio::test]
async fn test_falls_back_to_base_allocation_before_any_phase() {
    let now = Utc::now().timestamp_millis();
    let (rule_id, month) = evaluate(switch_specs(now + HOUR_MS, now + 2 * HOUR_MS)).await;

    assert_eq!(rule_id, "base");
    assert_eq!(month.as_deref(), Some("November"));
}
