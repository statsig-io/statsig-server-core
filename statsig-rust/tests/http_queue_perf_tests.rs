mod utils;

use crate::utils::mock_event_logging_adapter::MockEventLoggingAdapter;
use crate::utils::mock_specs_adapter::MockSpecsAdapter;
use statsig_rust::{Statsig, StatsigOptions, StatsigUser, StatsigUserBuilder};
use std::collections::HashMap;
use std::sync::{atomic::Ordering, Arc};
use std::time::{Duration, Instant};

// Run in release mode. Flushing between blocks keeps each producer below the
// queue cap and lets us verify that the receiver saw every measured exposure.
async fn measure_gate_checks(user_for_id: impl Fn(String) -> StatsigUser) {
    const BLOCK_SIZE: usize = 1_000;
    const BLOCKS: usize = 100;
    let receiver = Arc::new(MockEventLoggingAdapter::new());
    let mut options = StatsigOptions::new();
    options.specs_adapter = Some(Arc::new(MockSpecsAdapter::with_data(
        "tests/data/eval_proj_dcs.json",
    )));
    options.event_logging_adapter = Some(receiver.clone());
    options.environment = Some("development".into());

    let sdk = Statsig::new("secret-key", Some(Arc::new(options)));
    sdk.initialize().await.unwrap();
    let mut elapsed = Duration::ZERO;
    for block in 0..BLOCKS {
        let start = Instant::now();
        for offset in 0..BLOCK_SIZE {
            let user = user_for_id((block * BLOCK_SIZE + offset).to_string());
            std::hint::black_box(sdk.check_gate(&user, "test_public"));
        }
        elapsed += start.elapsed();
        sdk.flush_events().await;
        receiver.logged_payloads.lock().unwrap().clear();
    }
    sdk.shutdown().await.unwrap();
    assert_eq!(
        receiver
            .no_diagnostics_logged_event_count
            .load(Ordering::Relaxed),
        (BLOCKS * BLOCK_SIZE) as u64
    );
    println!(
        "100,000 gate checks took {:.3} ms",
        elapsed.as_secs_f64() * 1_000.0
    );
}

#[tokio::test]
#[ignore = "manual release performance comparison"]
async fn id_only() {
    measure_gate_checks(StatsigUser::with_user_id).await;
}

#[tokio::test]
#[ignore = "manual release performance comparison"]
async fn rich_user() {
    measure_gate_checks(|id| {
        StatsigUserBuilder::new_with_user_id(id)
            .country(Some("GB".into()))
            .custom_ids(Some(HashMap::from([(
                "companyID".to_owned(),
                "sample".to_owned(),
            )])))
            .build()
    })
    .await;
}
