use super::{
    queued_config_expo::QueuedConfigExposureEvent,
    queued_experiment_expo::QueuedExperimentExposureEvent, queued_expo::QueuedExposureEvent,
    queued_gate_expo::QueuedGateExposureEvent,
    queued_layer_param_expo::QueuedLayerParamExposureEvent,
    queued_secondary_expo::QueuedSecondaryExposureAsPrimaryEvent,
};
use crate::{
    evaluation::evaluation_types::ExtraExposureInfo,
    event_logging::{
        exposure_sampling::{EvtSamplingDecision, ExposureSamplingKey},
        statsig_event_internal::StatsigEventInternal,
    },
    user::StatsigUserLoggable,
    SecondaryExposure,
};

/// Additional assignment information captured only for adapter delivery.
#[derive(Default)]
pub(crate) struct AdapterMetadata {
    pub(crate) group_name: Option<String>,
    pub(crate) id_type: Option<String>,
    pub(crate) is_experiment_group: bool,
}

impl AdapterMetadata {
    pub(crate) fn capture(operation: &impl EnqueueOperation) -> Self {
        let (group_name, id_type, is_experiment_group) = operation.adapter_metadata();
        Self {
            group_name: group_name.map(str::to_owned),
            id_type: id_type.map(str::to_owned),
            is_experiment_group,
        }
    }
}

pub trait EnqueueOperation {
    /// Group name, assignment ID type, and experiment membership for adapter delivery.
    #[doc(hidden)]
    fn adapter_metadata(&self) -> (Option<&str>, Option<&str>, bool) {
        (None, None, false)
    }
    fn is_sdk_diagnostic(&self) -> bool {
        false
    }
    fn as_exposure(&self) -> Option<&impl QueuedExposure<'_>>;
    fn into_queued_event(self, sampling_decision: EvtSamplingDecision) -> QueuedEvent;
}

pub trait QueuedExposure<'a> {
    fn create_exposure_sampling_key(&self) -> ExposureSamplingKey;
    fn get_rule_id_ref(&'a self) -> &'a str;
    fn get_extra_exposure_info_ref(&'a self) -> Option<&'a ExtraExposureInfo>;
}

pub enum QueuedEvent {
    Exposure(QueuedExposureEvent),
    Passthrough(StatsigEventInternal),

    // Deprecated - Remove when rolled into QueuedExposureEvent
    GateExposure(QueuedGateExposureEvent),
    ConfigExposure(QueuedConfigExposureEvent),
    ExperimentExposure(QueuedExperimentExposureEvent),
    LayerParamExposure(QueuedLayerParamExposureEvent),
    SecondaryExposureAsPrimary(QueuedSecondaryExposureAsPrimaryEvent),
}

// Counts JSON bytes without allocating an output buffer. Saturation rejects the
// event safely if a serialized value cannot be represented by the byte budget.
#[derive(Default)]
struct JsonByteCounter(usize);
impl std::io::Write for JsonByteCounter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
pub(crate) fn serialized_byte_count(value: &impl serde::Serialize) -> usize {
    let mut counter = JsonByteCounter::default();
    match serde_json::to_writer(&mut counter, value) {
        Ok(()) => counter.0,
        Err(_) => usize::MAX,
    }
}

// Compact JSON strings can be sized by their UTF-8 length unless serde must
// escape a control character, quote or backslash. Count uncommon escaped values exactly.
fn string_bytes(value: &str) -> usize {
    if value.bytes().any(|b| b < 0x20 || b == b'"' || b == b'\\') {
        return serialized_byte_count(&value);
    }
    value.len().saturating_add(2)
}

fn value_bytes(value: &crate::DynamicValue) -> usize {
    match value.json_value.as_str() {
        Some(s) => string_bytes(s),
        None => serialized_byte_count(&value.json_value),
    }
}

fn map_bytes<'a>(entries: impl Iterator<Item = (&'a String, &'a crate::DynamicValue)>) -> usize {
    // Start with the opening brace. Each entry includes a colon and a comma;
    // the final comma accounts for the closing brace. An empty object is "{}".
    entries
        .fold(1usize, |bytes, (key, value)| {
            bytes
                .saturating_add(string_bytes(key))
                .saturating_add(2)
                .saturating_add(value_bytes(value))
        })
        .max(2)
}

fn user_bytes(user: &StatsigUserLoggable) -> usize {
    // Match StatsigUserLoggable's wire fields, including per-user overrides
    // of global custom keys. Private attributes are never part of the event.
    let data = &user.data;
    let mut bytes = 1usize;
    let mut add = |key: &str, value: usize| {
        bytes = bytes
            .saturating_add(key.len())
            .saturating_add(4)
            .saturating_add(value);
    };
    for (key, value) in [
        ("userID", &data.user_id),
        ("email", &data.email),
        ("ip", &data.ip),
        ("userAgent", &data.user_agent),
        ("country", &data.country),
        ("locale", &data.locale),
        ("appVersion", &data.app_version),
    ] {
        if let Some(value) = value {
            add(key, value_bytes(value));
        }
    }
    if let Some(ids) = &data.custom_ids {
        add("customIDs", map_bytes(ids.iter()));
    }
    if let Some(env) = &user.environment {
        add("statsigEnvironment", map_bytes(env.iter()));
    }
    if data.custom.is_some() || user.global_custom.is_some() {
        let custom = data.custom.iter().flatten();
        let global = user.global_custom.iter().flatten().filter(|(key, _)| {
            !data
                .custom
                .as_ref()
                .is_some_and(|fields| fields.contains_key(*key))
        });
        add("custom", map_bytes(custom.chain(global)));
    }
    bytes.max(2)
}

fn secondary_bytes(list: &[SecondaryExposure]) -> usize {
    list.iter().fold(2usize, |bytes, exposure| {
        bytes
            .saturating_add(36)
            .saturating_add(string_bytes(&exposure.gate))
            .saturating_add(string_bytes(&exposure.gate_value))
            .saturating_add(string_bytes(&exposure.rule_id))
    })
}

impl QueuedEvent {
    /// Reserve the user, both possible secondary lists, and all variable exposure
    /// strings. Reserve 512 bytes for the fixed envelope, metadata keys, booleans
    /// and sampling fields, plus 128 for three u64 timestamps, two u32 versions
    /// and their JSON delimiters. Count custom events exactly.
    pub(crate) fn reserved_serialized_bytes(&self) -> usize {
        fn exposure(
            user: &StatsigUserLoggable,
            names: &[Option<&str>],
            secondary: &[SecondaryExposure],
        ) -> usize {
            names.iter().flatten().fold(
                640usize
                    .saturating_add(user_bytes(user))
                    .saturating_add(secondary_bytes(secondary)),
                |bytes, name| bytes.saturating_add(string_bytes(name)),
            )
        }
        match self {
            Self::Passthrough(event) => serialized_byte_count(event),
            Self::Exposure(e) => {
                let d = &e.data;
                exposure(
                    &e.user,
                    &[
                        Some(d.event_name),
                        Some(&d.spec_name),
                        d.rule_id.as_deref(),
                        Some(&d.evaluation_details.reason),
                        d.override_spec_name.as_deref(),
                        d.parameter_name.as_deref(),
                        d.allocated_experiment.as_deref(),
                    ],
                    d.secondary_exposures.as_deref().unwrap_or_default(),
                )
                .saturating_add(secondary_bytes(
                    d.undelegated_secondary_exposures
                        .as_deref()
                        .unwrap_or_default(),
                ))
            }
            Self::GateExposure(e) => exposure(
                &e.user,
                &[
                    Some(&e.gate_name),
                    Some(&e.rule_id),
                    Some(&e.evaluation_details.reason),
                    e.override_config_name.as_deref(),
                ],
                e.secondary_exposures.as_deref().unwrap_or_default(),
            ),
            Self::ConfigExposure(e) => exposure(
                &e.user,
                &[
                    Some(&e.config_name),
                    Some(&e.rule_id),
                    Some(&e.evaluation_details.reason),
                    e.override_config_name.as_deref(),
                ],
                e.secondary_exposures.as_deref().unwrap_or_default(),
            ),
            Self::ExperimentExposure(e) => exposure(
                &e.user,
                &[
                    Some(&e.experiment_name),
                    Some(&e.rule_id),
                    Some(&e.evaluation_details.reason),
                    e.override_config_name.as_deref(),
                ],
                e.secondary_exposures.as_deref().unwrap_or_default(),
            ),
            Self::LayerParamExposure(e) => exposure(
                &e.user,
                &[
                    Some(&e.layer_name),
                    Some(&e.rule_id),
                    Some(&e.evaluation_details.reason),
                    e.override_config_name.as_deref(),
                    Some(&e.parameter_name),
                    e.allocated_experiment.as_deref(),
                ],
                e.secondary_exposures.as_deref().unwrap_or_default(),
            ),
            Self::SecondaryExposureAsPrimary(e) => {
                exposure(&e.user, &[], std::slice::from_ref(&e.secondary_exposure))
            }
        }
    }

    pub fn into_statsig_event_internal(self) -> StatsigEventInternal {
        match self {
            QueuedEvent::Exposure(event) => event.into_statsig_event_internal(),
            QueuedEvent::Passthrough(event) => event,

            QueuedEvent::GateExposure(event) => event.into_statsig_event_internal(),
            QueuedEvent::ConfigExposure(event) => event.into_statsig_event_internal(),
            QueuedEvent::ExperimentExposure(event) => event.into_statsig_event_internal(),
            QueuedEvent::LayerParamExposure(event) => event.into_statsig_event_internal(),
            QueuedEvent::SecondaryExposureAsPrimary(event) => event.into_statsig_event_internal(),
        }
    }

    pub fn exposure_time(&self) -> Option<u64> {
        match self {
            QueuedEvent::Exposure(event) => Some(event.data.exposure_time),
            QueuedEvent::GateExposure(event) => Some(event.exposure_time),
            QueuedEvent::ConfigExposure(event) => Some(event.exposure_time),
            QueuedEvent::ExperimentExposure(event) => Some(event.exposure_time),
            QueuedEvent::LayerParamExposure(event) => Some(event.exposure_time),
            QueuedEvent::SecondaryExposureAsPrimary(event) => Some(event.exposure_time),
            QueuedEvent::Passthrough(_) => None,
        }
    }

    pub fn user_for_secondary_exposures(&self) -> Option<StatsigUserLoggable> {
        match self {
            QueuedEvent::Exposure(event) => Some(event.user.clone()),
            QueuedEvent::GateExposure(event) => Some(event.user.clone()),
            QueuedEvent::ConfigExposure(event) => Some(event.user.clone()),
            QueuedEvent::ExperimentExposure(event) => Some(event.user.clone()),
            QueuedEvent::LayerParamExposure(event) => Some(event.user.clone()),
            QueuedEvent::SecondaryExposureAsPrimary(event) => Some(event.user.clone()),
            QueuedEvent::Passthrough(_) => None,
        }
    }

    pub fn take_secondary_exposures_for_primary_logging(&mut self) -> Vec<SecondaryExposure> {
        match self {
            QueuedEvent::Exposure(event) => event.take_secondary_exposures_for_primary_logging(),
            QueuedEvent::GateExposure(event) => {
                take_non_empty_secondary_exposures(&mut event.secondary_exposures)
            }
            QueuedEvent::ConfigExposure(event) => {
                take_non_empty_secondary_exposures(&mut event.secondary_exposures)
            }
            QueuedEvent::ExperimentExposure(event) => {
                take_non_empty_secondary_exposures(&mut event.secondary_exposures)
            }
            QueuedEvent::LayerParamExposure(event) => {
                take_non_empty_secondary_exposures(&mut event.secondary_exposures)
            }
            QueuedEvent::Passthrough(_) | QueuedEvent::SecondaryExposureAsPrimary(_) => Vec::new(),
        }
    }
}

pub(crate) fn take_non_empty_secondary_exposures(
    secondary_exposures: &mut Option<Vec<SecondaryExposure>>,
) -> Vec<SecondaryExposure> {
    match secondary_exposures.take() {
        Some(exposures) if !exposures.is_empty() => {
            *secondary_exposures = Some(Vec::new());
            exposures
        }
        original => {
            *secondary_exposures = original;
            Vec::new()
        }
    }
}

#[cfg(test)]
mod byte_reservation_tests {
    use super::*;
    use crate::{
        event_logging::{
            event_logger::ExposureTrigger,
            event_queue::queued_expo::ExposureData,
            exposure_sampling::EvtSamplingMode,
            statsig_event_internal::{
                CONFIG_EXPOSURE_EVENT_NAME, GATE_EXPOSURE_EVENT_NAME, LAYER_EXPOSURE_EVENT_NAME,
            },
        },
        interned_string::InternedString,
        specs_response::explicit_params::ExplicitParameters,
        EvaluationDetails,
    };
    use serde_json::json;

    #[test]
    fn short_exposure_names_and_rules_reserve_only_their_compact_json_size() {
        for value in [
            "checkout_gate",
            "rule-123",
            "é🦀\u{7f}\u{2028}",
            "\"\\\n\u{0000}",
        ] {
            assert_eq!(
                string_bytes(value),
                serde_json::to_vec(value).unwrap().len()
            );
        }
    }

    #[test]
    fn user_size_matches_compact_json_including_overrides_and_escaping() {
        for value in [
            json!({"userID":"1234","statsigEnvironment":{"tier":"development"}}),
            json!({"userID":"用户","statsigEnvironment":{"tier":"日本"}}),
            json!({"userID":"\nuser","statsigEnvironment":{"tier":"\"tier"}}),
            json!({"userID":"1234","statsigEnvironment":{"tier":"development","region":"eu"}}),
            json!({"statsigEnvironment":{"tier":"development"}}),
            json!({"userID":17,"statsigEnvironment":{"tier":"development"}}),
            json!({"userID":"1234","email":"a@example.test","statsigEnvironment":{"tier":"development"}}),
            json!({"userID":"1234","email":"mail","ip":"1","userAgent":"agent","locale":"en",
                "country":"GB","appVersion":"1","customIDs":{"companyID":"x"},
                "custom":{"nested":{"value":[1,true,null]},"odd\\key":"\""},"privateAttributes":{"skip":"ignored"}}),
            json!({"custom":{},"customIDs":{},"statsigEnvironment":{}}),
            json!({}),
        ] {
            let mut user: StatsigUserLoggable = serde_json::from_value(value).unwrap();
            assert_eq!(user_bytes(&user), serialized_byte_count(&user));
            user.global_custom = Some(std::collections::HashMap::from([
                (
                    "nested".into(),
                    crate::dyn_value!("overridden where present"),
                ),
                ("global".into(), crate::dyn_value!(7)),
            ]));
            assert_eq!(user_bytes(&user), serialized_byte_count(&user));
        }
    }

    fn sampled() -> EvtSamplingDecision {
        EvtSamplingDecision::Sampled(Some(u64::MAX), EvtSamplingMode::Shadow, false)
    }
    fn assert_bound(event: QueuedEvent) {
        let reserved = event.reserved_serialized_bytes();
        let event = event.into_statsig_event_internal();
        let actual = serde_json::to_vec(&event).unwrap().len();
        assert_eq!(serialized_byte_count(&event), actual);
        assert!(reserved >= actual, "reserved {reserved}, actual {actual}");
    }
    #[test]
    fn all_variants_reserve_escaped_unicode_large_users_and_secondary_payloads() {
        // The same unbounded payload exercises every field, including keys,
        // control-character escapes, UTF-8, custom/global/environment merging.
        for text in [
            String::new(),
            "\"\\\n\t\u{0000}é🦀\u{7f}\u{2028}".to_string(),
            "\"\\\n\t\u{0000}é🦀".repeat(2048),
        ] {
            let user: StatsigUserLoggable = serde_json::from_value(json!({
                "userID": text, "customIDs": {text.clone():text}, "email":text,
                "ip":text,"userAgent":text,"country":text,"locale":text,
                "appVersion":text,"custom":{text.clone():{"nested":[text,true,42]}},
                "statsigEnvironment":{text.clone():text}
            }))
            .unwrap();
            let mut user = user;
            user.global_custom = Some(std::collections::HashMap::from([(
                "global".into(),
                crate::dyn_value!(text.clone()),
            )]));
            let interned = InternedString::from_str_ref(&text);
            let details = EvaluationDetails {
                reason: text.clone(),
                lcut: Some(u64::MAX),
                received_at: Some(u64::MAX),
                version: Some(u32::MAX),
            };
            let secondary = SecondaryExposure {
                gate: interned.clone(),
                gate_value: interned.clone(),
                rule_id: interned.clone(),
            };
            let secondaries = Some(vec![secondary.clone(), secondary.clone()]);
            let tier_user = serde_json::from_value(json!({
                "userID": text, "statsigEnvironment": {"tier":"development"}
            }))
            .unwrap();
            for gate_user in [user.clone(), tier_user] {
                assert_bound(QueuedEvent::GateExposure(QueuedGateExposureEvent {
                    user: gate_user,
                    gate_name: interned.clone(),
                    value: true,
                    rule_id: interned.clone(),
                    secondary_exposures: secondaries.clone(),
                    evaluation_details: details.clone(),
                    version: Some(u32::MAX),
                    exposure_trigger: ExposureTrigger::Manual,
                    sampling_decision: sampled(),
                    override_config_name: Some(interned.clone()),
                    exposure_time: u64::MAX,
                }));
            }
            assert_bound(QueuedEvent::ConfigExposure(QueuedConfigExposureEvent {
                user: user.clone(),
                config_name: text.clone(),
                rule_id: text.clone(),
                rule_passed: Some(false),
                secondary_exposures: secondaries.clone(),
                evaluation_details: details.clone(),
                version: Some(u32::MAX),
                exposure_trigger: ExposureTrigger::Manual,
                sampling_decision: sampled(),
                override_config_name: Some(interned.clone()),
                exposure_time: u64::MAX,
            }));
            assert_bound(QueuedEvent::ExperimentExposure(
                QueuedExperimentExposureEvent {
                    user: user.clone(),
                    experiment_name: text.clone(),
                    rule_id: text.clone(),
                    secondary_exposures: secondaries.clone(),
                    evaluation_details: details.clone(),
                    version: Some(u32::MAX),
                    exposure_trigger: ExposureTrigger::Manual,
                    sampling_decision: sampled(),
                    override_config_name: Some(interned.clone()),
                    exposure_time: u64::MAX,
                },
            ));
            assert_bound(QueuedEvent::LayerParamExposure(
                QueuedLayerParamExposureEvent {
                    user: user.clone(),
                    layer_name: text.clone(),
                    rule_id: text.clone(),
                    parameter_name: text.clone(),
                    secondary_exposures: secondaries.clone(),
                    evaluation_details: details.clone(),
                    version: Some(u32::MAX),
                    exposure_trigger: ExposureTrigger::Manual,
                    sampling_decision: sampled(),
                    override_config_name: Some(interned.clone()),
                    is_explicit: true,
                    allocated_experiment: Some(interned.clone()),
                    exposure_time: u64::MAX,
                },
            ));
            assert_bound(QueuedEvent::SecondaryExposureAsPrimary(
                QueuedSecondaryExposureAsPrimaryEvent {
                    user: user.clone(),
                    secondary_exposure: secondary,
                    exposure_time: u64::MAX,
                    sampling_decision: sampled(),
                },
            ));
            for event_name in [
                GATE_EXPOSURE_EVENT_NAME,
                CONFIG_EXPOSURE_EVENT_NAME,
                LAYER_EXPOSURE_EVENT_NAME,
            ] {
                for explicit in [true, false] {
                    assert_bound(QueuedEvent::Exposure(QueuedExposureEvent {
                        user: user.clone(),
                        sampling_decision: sampled(),
                        data: ExposureData {
                            event_name,
                            spec_name: interned.clone(),
                            rule_id: Some(interned.clone()),
                            exposure_time: u64::MAX,
                            trigger: ExposureTrigger::Manual,
                            evaluation_details: details.clone(),
                            secondary_exposures: secondaries.clone(),
                            undelegated_secondary_exposures: secondaries.clone(),
                            version: Some(u32::MAX),
                            override_spec_name: Some(interned.clone()),
                            exposure_info: None,
                            gate_value: Some(true),
                            rule_passed: Some(false),
                            is_user_in_experiment: Some(true),
                            parameter_name: Some(interned.clone()),
                            explicit_params: Some(ExplicitParameters::from_vec(if explicit {
                                vec![text.clone()]
                            } else {
                                vec![]
                            })),
                            allocated_experiment: Some(interned.clone()),
                        },
                    }));
                }
            }
            let mut custom = StatsigEventInternal::new_custom_event(
                user,
                text.clone(),
                Some(json!({text.clone():[text,null,true,1.5]})),
                None,
            );
            custom.event_data.metadata = Some(std::collections::HashMap::from([(
                text.clone(),
                json!({"arbitrary":[text,1.5,false]}),
            )]));
            let event = QueuedEvent::Passthrough(custom);
            let reserved = event.reserved_serialized_bytes();
            assert_eq!(
                reserved,
                serialized_byte_count(&event.into_statsig_event_internal())
            );
        }
    }
}
