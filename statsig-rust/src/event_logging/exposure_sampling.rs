use super::event_queue::queued_event::{EnqueueOperation, QueuedExposure};
use crate::{
    evaluation::evaluation_types::{BaseEvaluation, ExtraExposureInfo},
    global_configs::GlobalConfigs,
    log_d, log_e,
    user::user_data::UserData,
    write_lock_or_noop, write_lock_or_return, DynamicValue,
};
use ahash::AHashSet;
use chrono::Utc;
use lru::LruCache;
use parking_lot::RwLock;
use std::num::NonZeroUsize;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

const TAG: &str = "ExposureSampling";
const DEFAULT_EXPOSURE_SAMPLING_TTL_MS: u64 = 60_000;
pub const SAMPLING_MAX_KEYS: usize = 100_000;

#[derive(Debug)]
pub enum EvtSamplingMode {
    On,
    Shadow,
}

#[derive(Debug)]
pub enum EvtSamplingDecision {
    Deduped,
    NotSampled,
    ForceSampled,
    Sampled(Option<u64>, EvtSamplingMode, bool),
}

impl EvtSamplingDecision {
    pub fn should_log(&self) -> bool {
        match self {
            EvtSamplingDecision::Deduped | EvtSamplingDecision::NotSampled => false,
            EvtSamplingDecision::ForceSampled | EvtSamplingDecision::Sampled(_, _, _) => true,
        }
    }
}

type SpecAndRuleHashTuple = (u64, u64);
pub struct ExposureSampling {
    spec_sampling_set: RwLock<AHashSet<SpecAndRuleHashTuple>>,
    last_spec_sampling_reset: AtomicU64,

    exposure_dedupe_set: RwLock<LruCache<ExposureSamplingKey, ()>>,
    exposure_dedupe_max_keys: NonZeroUsize,
    last_exposure_dedupe_reset: AtomicU64,

    global_configs: Arc<GlobalConfigs>,
}

impl ExposureSampling {
    pub fn new(sdk_key: &str) -> Self {
        Self::with_max_keys(sdk_key, None)
    }

    pub fn with_max_keys(sdk_key: &str, max_keys: Option<u32>) -> Self {
        let now = Utc::now().timestamp_millis() as u64;

        let cap = max_keys
            .map(|v| v as usize)
            .and_then(NonZeroUsize::new)
            .unwrap_or_else(|| {
                NonZeroUsize::new(SAMPLING_MAX_KEYS).expect("SAMPLING_MAX_KEYS must be non-zero")
            });

        Self {
            spec_sampling_set: RwLock::from(AHashSet::default()),
            last_spec_sampling_reset: AtomicU64::from(now),

            exposure_dedupe_set: RwLock::from(LruCache::new(cap)),
            exposure_dedupe_max_keys: cap,
            last_exposure_dedupe_reset: AtomicU64::from(now),

            global_configs: GlobalConfigs::get_instance(sdk_key),
        }
    }

    pub fn get_byo_decision(&self, payload: &impl EnqueueOperation) -> EvtSamplingDecision {
        if payload.as_exposure().is_some_and(|exposure| {
            self.should_dedupe_exposure(&exposure.create_exposure_sampling_key())
        }) {
            EvtSamplingDecision::Deduped
        } else {
            EvtSamplingDecision::ForceSampled
        }
    }

    pub fn get_sampling_decision(
        &self,
        payload: &impl EnqueueOperation,
        ignore_analytical_gate_force_sampling: bool,
    ) -> EvtSamplingDecision {
        let exposure = match payload.as_exposure() {
            Some(exposure) => exposure,
            None => return EvtSamplingDecision::ForceSampled,
        };

        let expo_sampling_key = exposure.create_exposure_sampling_key();
        if self.should_dedupe_exposure(&expo_sampling_key) {
            return EvtSamplingDecision::Deduped;
        }

        let sampling_mode = match self.global_configs.get_sampling_mode() {
            Some(sampling_mode) => sampling_mode,
            None => return EvtSamplingDecision::ForceSampled,
        };

        let extra_info = exposure.get_extra_exposure_info_ref();
        if self.should_sample_based_on_evaluation(extra_info, ignore_analytical_gate_force_sampling)
        {
            return EvtSamplingDecision::ForceSampled;
        }

        if self.should_sample_first_time_exposure(&expo_sampling_key) {
            return EvtSamplingDecision::ForceSampled;
        }

        let sampling_rate = self
            .get_special_case_sampling_rate(exposure)
            .or_else(|| extra_info.and_then(|info| info.sampling_rate));

        let is_sampled = expo_sampling_key.is_sampled(sampling_rate);

        match sampling_mode {
            EvtSamplingMode::On if is_sampled => {
                EvtSamplingDecision::Sampled(sampling_rate, EvtSamplingMode::On, true)
            }
            EvtSamplingMode::Shadow => {
                EvtSamplingDecision::Sampled(sampling_rate, EvtSamplingMode::Shadow, is_sampled)
            }
            _ => EvtSamplingDecision::NotSampled,
        }
    }

    pub fn try_reset_all_sampling(&self) {
        self.try_reset_exposure_dedupe_set();
        self.try_reset_spec_sampling_set();
    }

    fn should_dedupe_exposure(&self, sampling_key: &ExposureSamplingKey) -> bool {
        let mut dedupe_set = write_lock_or_return!(TAG, self.exposure_dedupe_set, false);
        dedupe_set.put(sampling_key.clone(), ()).is_some()
    }

    fn should_sample_based_on_evaluation(
        &self,
        extra_info: Option<&ExtraExposureInfo>,
        ignore_analytical_gate_force_sampling: bool,
    ) -> bool {
        let exposure_info = match extra_info {
            Some(exposure_info) => exposure_info,
            None => return false,
        };

        if exposure_info.forward_all_exposures == Some(true) {
            return true;
        }

        if !ignore_analytical_gate_force_sampling
            && exposure_info.has_seen_analytical_gates == Some(true)
        {
            return true;
        }

        false
    }

    fn should_sample_first_time_exposure(&self, exposure: &ExposureSamplingKey) -> bool {
        let sampling_key: SpecAndRuleHashTuple = (exposure.spec_name_hash, exposure.rule_id_hash);
        if self.sample_key_exists(&sampling_key) {
            return false;
        }

        match self
            .spec_sampling_set
            .try_write_for(std::time::Duration::from_secs(5))
        {
            Some(mut sampling_map) => {
                sampling_map.insert(sampling_key);
            }
            None => {
                log_e!(TAG, "Failed to acquire write lock for spec sampling set");
            }
        }

        true
    }

    fn try_reset_spec_sampling_set(&self) {
        let ttl_ms = self.global_configs.get_exposure_spec_sampling_ttl_ms();
        let now = Utc::now().timestamp_millis() as u64;
        let last_sampling_reset = self.last_spec_sampling_reset.load(Ordering::Relaxed);
        let mut sampling_map = write_lock_or_noop!(TAG, self.spec_sampling_set);

        let has_expired = now - last_sampling_reset > ttl_ms;
        let is_full = sampling_map.len() > SAMPLING_MAX_KEYS;

        if has_expired || is_full {
            log_d!(
                TAG,
                "Resetting spec sampling set. has_expired: {:?}, is_full: {:?}",
                has_expired,
                is_full
            );
            sampling_map.clear();
            self.last_spec_sampling_reset.store(now, Ordering::Relaxed);
        }
    }

    fn try_reset_exposure_dedupe_set(&self) {
        let ttl_ms = self.global_configs.get_exposure_dedupe_ttl_ms();
        let now = Utc::now().timestamp_millis() as u64;
        let last_dedupe_reset = self.last_exposure_dedupe_reset.load(Ordering::Relaxed);
        let mut dedupe_map = match self
            .exposure_dedupe_set
            .try_write_for(std::time::Duration::from_secs(5))
        {
            Some(map) => map,
            None => {
                log_e!(TAG, "Failed to acquire write lock for exposure dedupe set");
                return;
            }
        };

        let has_expired = now - last_dedupe_reset > ttl_ms;

        if has_expired {
            log_d!(TAG, "Resetting exposure dedupe set (ttl expired)");
            *dedupe_map = LruCache::new(self.exposure_dedupe_max_keys);
            self.last_exposure_dedupe_reset
                .store(now, Ordering::Relaxed);
        }
    }

    fn sample_key_exists(&self, key: &SpecAndRuleHashTuple) -> bool {
        match self
            .spec_sampling_set
            .try_read_for(std::time::Duration::from_secs(5))
        {
            Some(map) => map.contains(key),
            None => false,
        }
    }

    fn get_special_case_sampling_rate<'a>(
        &self,
        exposure: &'a impl QueuedExposure<'a>,
    ) -> Option<u64> {
        let rule_id = exposure.get_rule_id_ref();
        match rule_id {
            "default" | "disabled" | "" => self.global_configs.get_special_case_sampling_rate(),
            _ => None,
        }
    }
}

impl GlobalConfigs {
    fn get_sampling_mode(&self) -> Option<EvtSamplingMode> {
        fn parse_sampling_mode(sampling_mode: Option<&DynamicValue>) -> Option<EvtSamplingMode> {
            let v = sampling_mode?.string_value.as_ref()?.value.as_str();

            match v {
                "on" => Some(EvtSamplingMode::On),
                "shadow" => Some(EvtSamplingMode::Shadow),
                _ => None,
            }
        }

        self.use_sdk_config_value("sampling_mode", parse_sampling_mode)
    }

    fn get_special_case_sampling_rate(&self) -> Option<u64> {
        fn parse_special_case_sampling_rate(value: Option<&DynamicValue>) -> Option<u64> {
            match value {
                Some(value) => value.float_value.map(|rate| rate as u64),
                None => None,
            }
        }

        self.use_sdk_config_value(
            "special_case_sampling_rate",
            parse_special_case_sampling_rate,
        )
    }

    fn get_exposure_spec_sampling_ttl_ms(&self) -> u64 {
        fn parse_exposure_spec_sampling_ttl_ms(value: Option<&DynamicValue>) -> u64 {
            match value {
                Some(value) => value
                    .float_value
                    .map(|ttl_ms| ttl_ms as u64)
                    .unwrap_or(DEFAULT_EXPOSURE_SAMPLING_TTL_MS),
                None => DEFAULT_EXPOSURE_SAMPLING_TTL_MS,
            }
        }

        self.use_sdk_config_value(
            "exposure_spec_sampling_ttl_ms",
            parse_exposure_spec_sampling_ttl_ms,
        )
    }

    fn get_exposure_dedupe_ttl_ms(&self) -> u64 {
        fn parse_exposure_dedupe_ttl_ms(value: Option<&DynamicValue>) -> u64 {
            match value {
                Some(value) => value
                    .float_value
                    .map(|ttl_ms| ttl_ms as u64)
                    .unwrap_or(DEFAULT_EXPOSURE_SAMPLING_TTL_MS),
                None => DEFAULT_EXPOSURE_SAMPLING_TTL_MS,
            }
        }

        self.use_sdk_config_value("exposure_dedupe_ttl_ms", parse_exposure_dedupe_ttl_ms)
    }
}

#[derive(Debug, PartialEq, Eq, Hash, Clone)]
pub struct ExposureSamplingKey {
    pub spec_name_hash: u64,
    pub rule_id_hash: u64,
    pub user_values_hash: u64,
    pub additional_hash: u64,
}

impl ExposureSamplingKey {
    pub fn new(
        evaluation: Option<&BaseEvaluation>,
        user: &UserData,
        additional_hash: u64,
        unit_id_type: Option<&str>,
    ) -> Self {
        let spec_name_hash = evaluation.as_ref().map_or(0, |e| e.name.hash);
        let rule_id_hash = evaluation.as_ref().map_or(0, |e| e.rule_id.hash);
        let user_values_hash = user.create_exposure_dedupe_user_hash(unit_id_type);

        Self {
            spec_name_hash,
            rule_id_hash,
            user_values_hash,
            additional_hash,
        }
    }

    pub fn is_sampled(&self, sampling_rate: Option<u64>) -> bool {
        let sampling_rate = match sampling_rate {
            Some(rate) => rate,
            None => return true, // without a sampling rate, we should sample
        };

        let final_hash =
            self.spec_name_hash ^ self.rule_id_hash ^ self.user_values_hash ^ self.additional_hash;

        final_hash.is_multiple_of(sampling_rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_key(unique: u64) -> ExposureSamplingKey {
        ExposureSamplingKey {
            spec_name_hash: 1,
            rule_id_hash: 2,
            user_values_hash: unique,
            additional_hash: 0,
        }
    }

    /// Deterministic, cross-platform guard for the bounded dedupe cache.
    ///
    /// Inserting far more unique keys than the configured cap must leave the
    /// cache at exactly the cap. On the pre-fix commit the cache was an
    /// unbounded `HashSet`, so its length would equal the number of unique keys
    /// inserted (10_000) and this assertion would fail.
    #[test]
    fn test_dedupe_set_is_bounded_by_max_keys() {
        let cap: u32 = 1_000;
        let sampling = ExposureSampling::with_max_keys("secret-test-bounded", Some(cap));

        for i in 0..10_000u64 {
            sampling.should_dedupe_exposure(&make_key(i));
        }

        let len = sampling.exposure_dedupe_set.read().len();
        assert_eq!(
            len, cap as usize,
            "exposure dedupe cache must be bounded at the configured cap"
        );
    }

    /// A repeated key is reported as a duplicate on subsequent sightings.
    #[test]
    fn test_dedupe_set_dedupes_repeated_key() {
        let sampling = ExposureSampling::with_max_keys("secret-test-dedupe", Some(10));
        let key = make_key(42);

        assert!(
            !sampling.should_dedupe_exposure(&key),
            "first sighting should not be a duplicate"
        );
        assert!(
            sampling.should_dedupe_exposure(&key),
            "second sighting should be a duplicate"
        );
    }

    /// The cache evicts least-recently-used entries, and `get` (a duplicate
    /// hit) refreshes recency so frequently-seen keys survive eviction.
    #[test]
    fn test_dedupe_set_evicts_least_recently_used() {
        let cap: u32 = 3;
        let sampling = ExposureSampling::with_max_keys("secret-test-lru", Some(cap));

        for i in 0..3u64 {
            assert!(!sampling.should_dedupe_exposure(&make_key(i)));
        }

        // Refresh key 0 so it becomes most-recently-used; key 1 is now the LRU.
        assert!(sampling.should_dedupe_exposure(&make_key(0)));

        // Inserting a new key evicts the LRU entry (key 1).
        assert!(!sampling.should_dedupe_exposure(&make_key(3)));

        assert_eq!(sampling.exposure_dedupe_set.read().len(), cap as usize);
        assert!(
            sampling.should_dedupe_exposure(&make_key(0)),
            "refreshed key should still be present"
        );
        assert!(
            !sampling.should_dedupe_exposure(&make_key(1)),
            "evicted key should be treated as new again"
        );
    }
}
