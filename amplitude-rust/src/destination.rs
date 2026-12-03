use crate::batch::{Context, Queue};
use crate::{
    AmplitudeError, Config, Delivery, DeliveryResult, DestinationPlugin, Event, FlushResults,
    JsonValue, LogLevel, Logger, PluginFuture, ServerZone,
};
use chrono::Utc;
use reqwest::{Client, Url};
use serde::Serialize;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::time::{sleep_until, Instant};
use uuid::Uuid;

#[derive(Serialize)]
struct UploadRequest<'a> {
    api_key: &'a str,
    events: Vec<&'a JsonValue>,
}

/// Default destination that batches events and uploads them to Amplitude.
pub struct AmplitudeDestinationPlugin {
    queue: Arc<Queue>,
    uploader: Arc<Uploader>,
}

struct Uploader {
    api_key: String,
    config: Config,
    server_url: Url,
    http: Client,
    max_retries: u32,
    throttle_timeout: Duration,
    logger: Arc<Logger>,
}

impl AmplitudeDestinationPlugin {
    pub fn new(api_key: &str, config: Config) -> Result<Self, AmplitudeError> {
        let timeout_ms = config.timeout_ms.unwrap_or(10_000);
        if timeout_ms == 0 {
            return Err(AmplitudeError::InvalidInput("timeout_ms must be positive"));
        }
        let interval =
            Duration::try_from_secs_f64(config.flush_interval_millis.unwrap_or(0.0) / 1_000.0)
                .ok()
                .filter(|interval| std::time::Instant::now().checked_add(*interval).is_some())
                .ok_or(AmplitudeError::InvalidInput(
                    "flush_interval_millis must be a finite nonnegative duration",
                ))?;
        let capacity = config_count(config.flush_queue_size.unwrap_or(200.0), 1.0).ok_or(
            AmplitudeError::InvalidInput("flush_queue_size must be a positive whole number"),
        )?;
        let max_retries = config_count(config.flush_max_retries.unwrap_or(0.0), 0.0).ok_or(
            AmplitudeError::InvalidInput("flush_max_retries must be a nonnegative whole number"),
        )?;
        let default_url = match (
            config.server_zone.unwrap_or_default(),
            config.use_batch.unwrap_or(false),
        ) {
            (ServerZone::Us, false) => "https://api2.amplitude.com/2/httpapi",
            (ServerZone::Eu, false) => "https://api.eu.amplitude.com/2/httpapi",
            (ServerZone::Us, true) => "https://api2.amplitude.com/batch",
            (ServerZone::Eu, true) => "https://api.eu.amplitude.com/batch",
        };
        let server_url = Url::parse(config.server_url.as_deref().unwrap_or(default_url))
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
            .ok_or(AmplitudeError::InvalidInput(
                "server_url must be a valid HTTP(S) URL",
            ))?;
        let http = Client::builder()
            .timeout(Duration::from_millis(timeout_ms))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(http_error)?;

        let throttle_timeout =
            Duration::from_millis(config.throttle_timeout_millis.unwrap_or(30_000));
        if std::time::Instant::now()
            .checked_add(throttle_timeout)
            .is_none()
        {
            return Err(AmplitudeError::InvalidInput(
                "throttle_timeout_millis is too large",
            ));
        }
        Ok(Self {
            queue: Arc::new(Queue::new(interval, capacity as usize)),
            uploader: Arc::new(Uploader {
                api_key: api_key.into(),
                logger: Arc::new(Logger::new(&config)),
                config,
                server_url,
                http,
                max_retries,
                throttle_timeout,
            }),
        })
    }

    pub(crate) fn logger(&self) -> Arc<Logger> {
        Arc::clone(&self.uploader.logger)
    }
}

impl DestinationPlugin for AmplitudeDestinationPlugin {
    fn execute(&self, mut event: Event) -> Result<Delivery, AmplitudeError> {
        if event.event_type.trim().is_empty() {
            return Err(AmplitudeError::InvalidInput("event_type is required"));
        }
        validate_identity(&event)?;
        if self.uploader.api_key.trim().is_empty() {
            return Ok(Delivery::Ready(DeliveryResult {
                event,
                code: 400,
                message: "Event rejected due to missing API key".into(),
            }));
        }
        let original = event.clone();
        self.uploader.prepare(&mut event);
        let uploader = Arc::clone(&self.uploader);
        let queue = Arc::clone(&self.queue);
        let result = self.queue.enqueue(
            original,
            ingestion_event(&event)?,
            move |contexts| async move { uploader.upload(contexts, &queue).await },
        )?;
        Ok(Delivery::pending(async move {
            result.await.map_err(|_| AmplitudeError::WorkerStopped)
        }))
    }

    fn flush(&self) -> PluginFuture<'_, FlushResults> {
        Box::pin(self.queue.drain(false))
    }

    fn shutdown(&self) -> PluginFuture<'_, FlushResults> {
        Box::pin(self.queue.drain(true))
    }
}

impl Uploader {
    fn prepare(&self, event: &mut Event) {
        event
            .time
            .get_or_insert_with(|| Utc::now().timestamp_millis());
        event
            .insert_id
            .get_or_insert_with(|| Uuid::new_v4().to_string());
        event.plan = event.plan.take().or_else(|| self.config.plan.clone());
        event.ingestion_metadata = event
            .ingestion_metadata
            .take()
            .or_else(|| self.config.ingestion_metadata.clone());
        event.library.get_or_insert_with(|| {
            concat!("amplitude-rust-core/", env!("CARGO_PKG_VERSION")).into()
        });
    }

    async fn upload(&self, contexts: Vec<Context>, queue: &Queue) -> FlushResults {
        let mut outcomes = vec![None; contexts.len()];
        let mut scheduled = vec![Work {
            ready_at: Instant::now(),
            contexts: contexts.into_iter().enumerate().collect(),
        }];
        while let Some(index) = scheduled
            .iter()
            .enumerate()
            .min_by_key(|(_, work)| work.ready_at)
            .map(|(index, _)| index)
        {
            let mut work = scheduled.remove(index);
            sleep_until(work.ready_at).await;
            let capacity = queue.capacity();
            if work.contexts.len() > capacity {
                let remaining = work.contexts.split_off(capacity);
                scheduled.insert(
                    0,
                    Work {
                        contexts: remaining,
                        ready_at: work.ready_at,
                    },
                );
            }

            let (status, body) = self.send(&work.contexts).await;
            if status == 413 {
                queue.halve_capacity();
            }
            let response = UploadResponse::new(status, &body);
            let mut retries = BTreeMap::<Duration, Vec<_>>::new();
            for (request_index, (index, mut context)) in work.contexts.into_iter().enumerate() {
                let (code, message) = match response.disposition(request_index, &context.payload) {
                    Disposition::Done(code, message) => (code, message),
                    Disposition::Retry { .. } if context.attempts == self.max_retries => {
                        (500, "Event rejected due to exceeded retry count".into())
                    }
                    Disposition::Retry { throttled } => {
                        let delay = if throttled {
                            self.throttle_timeout
                        } else {
                            Duration::from_millis(100 << context.attempts.min(4))
                        };
                        context.attempts += 1;
                        retries.entry(delay).or_default().push((index, context));
                        continue;
                    }
                };
                if code >= 400 {
                    self.logger.log(
                        LogLevel::Error,
                        format_args!("Delivery rejected with status {code}"),
                    );
                }
                let outcome = DeliveryResult {
                    event: context.event,
                    code,
                    message,
                };
                let _ = context.completion.send(outcome.clone());
                outcomes[index] = Some(Ok(outcome));
            }

            let now = Instant::now();
            for (delay, contexts) in retries {
                // A partially filled batch can exceed the byte limit with
                // fewer events than the new configured batch size.
                let limit = if status == 413 {
                    (contexts.len() / 2).max(1)
                } else {
                    contexts.len()
                };
                let mut contexts = contexts.into_iter();
                while contexts.len() != 0 {
                    let chunk: Vec<_> = contexts.by_ref().take(limit).collect();
                    scheduled.push(Work {
                        ready_at: now + delay,
                        contexts: chunk,
                    });
                }
            }
        }
        outcomes.into_iter().map(Option::unwrap).collect()
    }

    async fn send(&self, contexts: &[(usize, Context)]) -> (u16, String) {
        self.logger.log(
            LogLevel::Debug,
            format_args!("Uploading {} event(s)", contexts.len()),
        );
        let request = UploadRequest {
            api_key: &self.api_key,
            events: contexts
                .iter()
                .map(|(_, context)| &context.payload)
                .collect(),
        };
        match self
            .http
            .post(self.server_url.clone())
            .json(&request)
            .send()
            .await
        {
            Ok(response) => {
                let status = response.status().as_u16();
                if (200..400).contains(&status) {
                    self.logger.log(
                        LogLevel::Verbose,
                        format_args!("Uploaded {} event(s)", contexts.len()),
                    );
                    (status, String::new())
                } else {
                    (status, response.text().await.unwrap_or_default())
                }
            }
            Err(error) => {
                self.logger
                    .log(LogLevel::Warn, format_args!("{}", http_error(error)));
                (0, String::new())
            }
        }
    }
}

struct Work {
    ready_at: Instant,
    contexts: Vec<(usize, Context)>,
}

enum Disposition {
    Done(u16, String),
    Retry { throttled: bool },
}

struct UploadResponse<'a> {
    status: u16,
    raw: &'a str,
    body: JsonValue,
}

impl<'a> UploadResponse<'a> {
    fn new(status: u16, raw: &'a str) -> Self {
        Self {
            status,
            raw,
            body: serde_json::from_str(raw).unwrap_or_default(),
        }
    }

    fn disposition(&self, index: usize, event: &JsonValue) -> Disposition {
        if (200..400).contains(&self.status) {
            return Disposition::Done(self.status, String::new());
        }
        if self.status == 400 {
            if self.body["error"].as_str().is_some_and(|error| {
                error.starts_with("Invalid API key:") || error == "Invalid API key"
            }) {
                return Disposition::Done(400, "Invalid API Key Error".into());
            }
            if let Some(missing) = self
                .body
                .get("missing_fields")
                .or_else(|| self.body.get("missing_field"))
                .filter(|missing| !missing.is_null())
            {
                let fields = missing
                    .as_str()
                    .map_or_else(|| missing.to_string(), str::to_owned);
                return Disposition::Done(400, format!("Request missing required field: {fields}"));
            }
            if [
                "events_with_invalid_fields",
                "events_with_missing_fields",
                "events_with_invalid_id_lengths",
            ]
            .iter()
            .any(|field| includes_index(&self.body[*field], index))
            {
                return Disposition::Done(400, self.raw.into());
            }
        }
        if self.status == 429
            && [
                ("user_id", "exceeded_daily_quota_users"),
                ("device_id", "exceeded_daily_quota_devices"),
            ]
            .iter()
            .any(|(identity, field)| {
                event[*identity]
                    .as_str()
                    .is_some_and(|id| includes_id(&self.body[*field], id))
            })
        {
            return Disposition::Done(429, "Exceeded daily quota".into());
        }
        Disposition::Retry {
            throttled: self.status == 429 && includes_index(&self.body["throttled_events"], index),
        }
    }
}

fn includes_index(value: &JsonValue, index: usize) -> bool {
    match value {
        JsonValue::Array(indices) => indices
            .iter()
            .any(|value| value.as_u64() == Some(index as u64)),
        JsonValue::Object(fields) => fields
            .values()
            .any(|indices| includes_index(indices, index)),
        _ => value.as_u64() == Some(index as u64),
    }
}

fn includes_id(value: &JsonValue, id: &str) -> bool {
    value.get(id).is_some()
        || value
            .as_array()
            .is_some_and(|ids| ids.iter().any(|value| value.as_str() == Some(id)))
}

fn ingestion_event(event: &Event) -> Result<JsonValue, AmplitudeError> {
    let mut payload = serde_json::to_value(event)
        .map_err(|_| AmplitudeError::InvalidInput("Event could not be encoded"))?;
    if let Some(fields) = payload.as_object_mut() {
        if let Some(product_id) = fields.remove("product_id") {
            fields.insert("productId".into(), product_id);
        }
        if let Some(revenue_type) = fields.remove("revenue_type") {
            fields.insert("revenueType".into(), revenue_type);
        }
    }
    Ok(payload)
}

fn http_error(error: reqwest::Error) -> AmplitudeError {
    AmplitudeError::Http(Arc::new(error.without_url()))
}

fn config_count(value: f64, min: f64) -> Option<u32> {
    (value.fract() == 0.0 && (min..=f64::from(u32::MAX)).contains(&value)).then_some(value as u32)
}

fn validate_identity(event: &Event) -> Result<(), AmplitudeError> {
    let has_identity = [event.user_id.as_deref(), event.device_id.as_deref()]
        .into_iter()
        .flatten()
        .any(|id| !id.trim().is_empty());
    if has_identity {
        Ok(())
    } else {
        Err(AmplitudeError::InvalidInput(
            "user_id or device_id is required",
        ))
    }
}
