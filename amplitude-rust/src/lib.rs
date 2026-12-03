#![doc = include_str!("../README.md")]

mod batch;
mod destination;
mod identify;
mod timeline;
mod types;

pub use destination::AmplitudeDestinationPlugin;
pub use identify::{Identify, IdentifyOperation};
pub use timeline::{
    Delivery, DeliveryResult, DestinationPlugin, EventPlugin, FlushResults, Plugin, PluginFuture,
    PluginId, Timeline,
};
pub use types::*;

use std::{fmt, io::Write, sync::Arc};

/// Logger shared by the client, its timeline, and its default destination.
pub struct Logger {
    level: LogLevel,
    name: String,
}

impl Logger {
    fn new(config: &Config) -> Self {
        Self {
            level: config.log_level.unwrap_or_default(),
            name: config
                .instance_name
                .clone()
                .unwrap_or_else(|| "Amplitude".into()),
        }
    }

    pub fn log(&self, level: LogLevel, message: impl fmt::Display) {
        if level != LogLevel::None && self.level >= level {
            let _ = writeln!(
                std::io::stderr().lock(),
                "[{}] {level:?}: {message}",
                self.name
            );
        }
    }
}

#[derive(Clone, Debug)]
pub enum AmplitudeError {
    InvalidInput(&'static str),
    Http(Arc<reqwest::Error>),
    Api { status: u16 },
    Plugin { code: u16, message: String },
    Closed,
    WorkerStopped,
}

impl AmplitudeError {
    /// Returns the HTTP or plugin status when available, or zero.
    pub fn status_code(&self) -> u16 {
        match self {
            Self::Api { status } => *status,
            Self::Plugin { code, .. } => *code,
            _ => 0,
        }
    }
}

impl fmt::Display for AmplitudeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => f.write_str(message),
            Self::Http(error) => write!(f, "Amplitude HTTP client error: {error}"),
            Self::Api { status } => write!(f, "Amplitude returned HTTP {status}"),
            Self::Plugin { message, .. } => f.write_str(message),
            Self::Closed => f.write_str("Amplitude client has been shut down"),
            Self::WorkerStopped => {
                f.write_str("Amplitude delivery worker stopped before completing the batch")
            }
        }
    }
}

impl std::error::Error for AmplitudeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Http(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

/// Server-side Amplitude client. Clones share plugins and pending events.
#[derive(Clone)]
pub struct Amplitude {
    timeline: Arc<Timeline>,
    config: Arc<Config>,
}

impl Amplitude {
    pub fn new(api_key: &str, configuration: Option<Config>) -> Result<Self, AmplitudeError> {
        let config = configuration.unwrap_or_default();
        let destination = AmplitudeDestinationPlugin::new(api_key, config.clone())?;
        let client = Self {
            timeline: Arc::new(Timeline::with_logger(
                config.opt_out.unwrap_or(false),
                destination.logger(),
            )),
            config: Arc::new(config),
        };
        client.add(Plugin::Destination(Arc::new(destination)))?;
        Ok(client)
    }

    pub fn configuration(&self) -> &Config {
        &self.config
    }

    pub fn logger(&self) -> &Logger {
        self.timeline.logger()
    }

    /// Initializes and registers a plugin. Use the returned ID to remove it.
    pub fn add(&self, plugin: Plugin) -> Result<PluginId, AmplitudeError> {
        plugin.setup(self)?;
        self.timeline.add(plugin)
    }

    pub fn remove(&self, plugin: PluginId) -> bool {
        self.timeline.remove(plugin)
    }

    /// Flushes queued work and returns each destination's results.
    pub async fn flush(&self) -> Vec<FlushResults> {
        self.timeline.flush().await
    }

    /// Stops accepting events and drains pending deliveries.
    pub async fn shutdown(&self) -> Vec<FlushResults> {
        self.timeline.shutdown().await
    }

    /// Returns zero for a queued or filtered event. With the default flush
    /// interval of zero, waits for delivery and returns the HTTP status.
    pub async fn track(&self, event: Event) -> Result<u16, AmplitudeError> {
        let delivery = self.timeline.apply(event)?;
        if self.config.flush_interval_millis.unwrap_or_default() > 0.0 && delivery.is_pending() {
            return Ok(0);
        }
        delivery.wait().await?.status()
    }

    /// Waits for the first destination's delivery outcome at any flush interval.
    pub async fn track_with_result(&self, event: Event) -> Result<DeliveryResult, AmplitudeError> {
        let original = event.clone();
        let mut delivery = self.timeline.apply(event)?.wait().await?;
        delivery.event = original;
        Ok(delivery)
    }

    /// Submits a `$identify` event. `option_overrides` supplies the other event
    /// fields, such as `user_id`; its `event_type` and `user_properties` are
    /// replaced.
    pub async fn identify(
        &self,
        operations: Identify,
        option_overrides: Event,
    ) -> Result<u16, AmplitudeError> {
        self.track(self.identify_event(operations, option_overrides)?)
            .await
    }

    /// Applies identify operations and waits for the delivery outcome.
    pub async fn identify_with_result(
        &self,
        operations: Identify,
        option_overrides: Event,
    ) -> Result<DeliveryResult, AmplitudeError> {
        self.track_with_result(self.identify_event(operations, option_overrides)?)
            .await
    }

    fn identify_event(
        &self,
        operations: Identify,
        option_overrides: Event,
    ) -> Result<Event, AmplitudeError> {
        if self.config.opt_out == Some(true) {
            return Ok(Event {
                event_type: "$identify".into(),
                user_properties: None,
                ..option_overrides
            });
        }
        Event::from_identify(operations, option_overrides)
    }
}
