use amplitude_rust::{Amplitude, Config, DeliveryResult, Event};
use serde_json::{json, Value};
use std::time::Duration;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn event(name: &str) -> Event {
    let mut event = Event::new(name);
    event.user_id = Some(name.into());
    event.device_id = Some(format!("device-{name}"));
    event
}

async fn deliver(
    status: u16,
    body: Value,
    events: &[&str],
    retries: u64,
) -> (Vec<DeliveryResult>, Vec<Value>) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .with_priority(1)
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(retries)
        .mount(&server)
        .await;
    let client = Amplitude::new(
        "test-api-key",
        Some(Config {
            server_url: Some(server.uri()),
            flush_interval_millis: Some(60_000.0),
            flush_queue_size: Some(4.0),
            flush_max_retries: Some(1.0),
            throttle_timeout_millis: Some(250),
            ..Config::default()
        }),
    )
    .unwrap();
    for name in events {
        assert_eq!(client.track(event(name)).await.unwrap(), 0);
    }
    let mut destinations = client.shutdown().await;
    let results = destinations
        .remove(0)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let requests = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| serde_json::from_slice::<Value>(&request.body).unwrap()["events"].clone())
        .collect();
    (results, requests)
}

#[tokio::test]
async fn rejects_a_missing_key_without_sending_and_accepts_non_200_success() {
    let server = MockServer::start().await;
    let config = Config {
        server_url: Some(server.uri()),
        ..Config::default()
    };
    let client = Amplitude::new("", Some(config.clone())).unwrap();
    let error = client.track(event("missing")).await.unwrap_err();
    assert_eq!(error.status_code(), 400);
    assert_eq!(error.to_string(), "Event rejected due to missing API key");
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(302))
        .expect(1)
        .mount(&server)
        .await;
    let client = Amplitude::new("test-api-key", Some(config)).unwrap();
    assert_eq!(client.track(event("accepted")).await.unwrap(), 302);
}

#[tokio::test]
async fn rejects_request_errors_and_retries_only_valid_events_in_a_partial_400() {
    for (body, message) in [
        (
            json!({"error": "Invalid API key: example"}),
            "Invalid API Key Error",
        ),
        (
            json!({"missing_fields": "events"}),
            "Request missing required field: events",
        ),
    ] {
        let (results, _) = deliver(400, body, &["first", "second"], 0).await;
        assert!(results
            .iter()
            .all(|result| result.code == 400 && result.message == message));
    }

    let body =
        json!({"events_with_invalid_fields": {"name": [0]}, "events_with_missing_fields": [2]});
    let (results, requests) = deliver(400, body.clone(), &["invalid", "valid", "missing"], 1).await;
    assert_eq!(
        results.iter().map(|result| result.code).collect::<Vec<_>>(),
        [400, 200, 400]
    );
    assert_eq!(
        serde_json::from_str::<Value>(&results[0].message).unwrap(),
        body
    );
    assert_eq!(requests[1], json!([requests[0][1]]));
}

#[tokio::test]
async fn resolves_each_event_while_another_retries_in_the_same_batch() {
    let server = MockServer::start().await;
    let body = json!({"events_with_invalid_fields": {"name": [0]}});
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400).set_body_json(&body))
        .with_priority(1)
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503).set_delay(Duration::from_millis(200)))
        .expect(1)
        .mount(&server)
        .await;
    let client = Amplitude::new(
        "test-api-key",
        Some(Config {
            server_url: Some(server.uri()),
            flush_interval_millis: Some(60_000.0),
            flush_queue_size: Some(2.0),
            flush_max_retries: Some(1.0),
            ..Config::default()
        }),
    )
    .unwrap();

    tokio::time::timeout(Duration::from_secs(5), async {
        let rejected = client.track_with_result(event("invalid"));
        let retrying = client.track_with_result(event("retrying"));
        tokio::pin!(rejected, retrying);
        tokio::select! {
            biased;
            result = &mut rejected => {
                let result = result.unwrap();
                assert_eq!(result.event.event_type, "invalid");
                assert_eq!(result.code, 400);
                assert_eq!(serde_json::from_str::<Value>(&result.message).unwrap(), body);
            }
            result = &mut retrying => panic!("retry resolved before rejection: {result:?}"),
        }
        tokio::select! {
            biased;
            result = &mut retrying => panic!("retry was already resolved: {result:?}"),
            () = std::future::ready(()) => {}
        }
        let result = retrying.await.unwrap();
        assert_eq!(result.event.event_type, "retrying");
        assert_eq!(result.code, 500);
        assert_eq!(result.message, "Event rejected due to exceeded retry count");
    })
    .await
    .unwrap();

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    let first: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(first["events"][0]["event_type"], "invalid");
    assert_eq!(second["events"], json!([first["events"][1]]));
}

#[tokio::test]
async fn splits_an_oversized_batch_and_preserves_event_payloads() {
    let (results, requests) = deliver(413, json!({}), &["one", "two", "three", "four"], 2).await;
    assert!(results.iter().all(|result| result.code == 200));
    let original = requests[0].as_array().unwrap();
    assert_eq!(requests[1].as_array().unwrap(), &original[..2]);
    assert_eq!(requests[2].as_array().unwrap(), &original[2..]);
}

#[tokio::test]
async fn rejects_quota_events_and_delays_only_throttled_retries() {
    let body = json!({
        "exceeded_daily_quota_users": {"quota-user": 100},
        "exceeded_daily_quota_devices": {"device-quota-device": 100},
        "throttled_events": [1]
    });
    let started = std::time::Instant::now();
    let (results, requests) = deliver(
        429,
        body,
        &["quota-user", "throttled", "retry", "quota-device"],
        2,
    )
    .await;
    assert!(started.elapsed() >= std::time::Duration::from_millis(250));
    assert_eq!(
        results.iter().map(|result| result.code).collect::<Vec<_>>(),
        [429, 200, 200, 429]
    );
    assert_eq!(results[0].message, "Exceeded daily quota");
    assert_eq!(results[3].message, "Exceeded daily quota");
    assert_eq!(requests[1], json!([requests[0][2]]));
    assert_eq!(requests[2], json!([requests[0][1]]));
}
