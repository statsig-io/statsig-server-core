mod utils;

use crate::utils::mock_event_logging_adapter::MockEventLoggingAdapter;
use crate::utils::mock_specs_adapter::MockSpecsAdapter;
use statsig_rust::{Statsig, StatsigOptions, StatsigUser, StatsigUserBuilder};
use std::sync::Arc;

// "test_country" in eval_proj_dcs.json passes when the ip_based country is US or CA
const COUNTRY_GATE: &str = "test_country";

async fn setup() -> Statsig {
    let options = StatsigOptions {
        specs_adapter: Some(Arc::new(MockSpecsAdapter::with_data(
            "tests/data/eval_proj_dcs.json",
        ))),
        event_logging_adapter: Some(Arc::new(MockEventLoggingAdapter::new())),
        disable_network: Some(true),
        wait_for_country_lookup_init: Some(true),
        ..StatsigOptions::default()
    };

    let statsig = Statsig::new("secret-key", Some(Arc::new(options)));
    statsig.initialize().await.unwrap();
    statsig
}

fn user_with_ip(ip: &str) -> StatsigUser {
    StatsigUserBuilder::new_with_user_id("a_user".to_string())
        .ip(Some(ip.into()))
        .build()
}

#[tokio::test]
async fn test_country_gate_well_formed_ip_resolves_country() {
    let statsig = setup().await;

    let gate = statsig.get_feature_gate(&user_with_ip("8.8.8.8"), COUNTRY_GATE);
    assert!(gate.value);
    assert_eq!(gate.rule_id, "1yhP7ww1Ot82rjqi1kh4eR");

    statsig.shutdown().await.unwrap();
}

#[tokio::test]
async fn test_country_gate_ip_with_out_of_range_part_resolves_no_country() {
    let statsig = setup().await;

    for ip in [
        "1.2.3.999",
        "300.1.1.1",
        "1.2.3.256",
        "255.255.255.999",
        "1.2.3.-1",
        "99999999999.1.1.1",
        // These sum to 8.8.8.8 (US) if octets are not limited to 0..=255
        "8.8.7.264",
        "8.8.6.520",
        "0.0.0.134744072",
    ] {
        let user = user_with_ip(ip);
        assert!(!statsig.check_gate(&user, COUNTRY_GATE), "ip: {ip}");

        let gate = statsig.get_feature_gate(&user, COUNTRY_GATE);
        assert!(!gate.value, "ip: {ip}");
        assert_eq!(gate.rule_id, "default", "ip: {ip}");
        assert!(
            !gate.details.reason.contains("CountryLookupNotLoaded"),
            "ip: {ip}, reason: {}",
            gate.details.reason
        );
    }

    statsig.shutdown().await.unwrap();
}
