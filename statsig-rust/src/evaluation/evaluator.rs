use std::collections::HashMap;

use chrono::Utc;
use lazy_static::lazy_static;
use serde_json::Value;

use crate::evaluation::cmab_evaluator::evaluate_cmab;
use crate::evaluation::comparisons::{
    compare_arrays, compare_numbers, compare_str_with_regex, compare_strings_in_array,
    compare_time, compare_versions,
};
use crate::evaluation::dynamic_returnable::DynamicReturnable;
use crate::evaluation::dynamic_string::DynamicString;
use crate::evaluation::dynamic_value::DynamicValue;
use crate::evaluation::evaluation_types::SecondaryExposure;
use crate::evaluation::evaluator_context::{EvaluatorContext, IdListResolution};
use crate::evaluation::evaluator_value::{EvaluatorValue, MemoizedEvaluatorValue};
use crate::evaluation::get_unit_id::get_unit_id;
use crate::evaluation::user_agent_parsing::UserAgentParser;
use crate::hashing::HashUtil;
use crate::interned_string::InternedString;
use crate::specs_response::explicit_params::ExplicitParameters;
use crate::specs_response::spec_types::{Condition, Rule, Spec};
use crate::{dyn_value, log_w, unwrap_or_return, ExperimentEvaluationOptions, StatsigErr};

use super::country_lookup::CountryLookup;

const TAG: &str = "Evaluator";

pub struct Evaluator;

lazy_static! {
    static ref EMPTY_STR: String = String::new();
    static ref EMPTY_DYNAMIC_VALUE: DynamicValue = DynamicValue::new();
    static ref DISABLED_RULE: InternedString = InternedString::from_str_ref("disabled");
    static ref SALT: InternedString = InternedString::from_str_ref("salt");
}

#[derive(Clone, Debug)]
pub enum SpecType {
    Gate,
    DynamicConfig,
    Experiment,
    Layer,
    ParameterStore,
}

#[derive(PartialEq, Eq, Debug)]
pub enum Recognition {
    Unrecognized,
    Recognized,
}

impl Evaluator {
    pub fn evaluate(
        ctx: &mut EvaluatorContext,
        spec_name: &str,
        spec_type: &SpecType,
    ) -> Result<Recognition, StatsigErr> {
        let spec_name_intern = InternedString::from_str_ref(spec_name);

        // Persistent-assignment enforceTargeting / enforceOverrides re-run a
        // top-level evaluation restricted to the targeting-only / override-only
        // rules of the spec. In that mode we bypass overrides / config mapping /
        // CMAB and only consider the matching subset of `spec.rules`. Nested
        // evaluations (nested_count > 0) always see the full rule set.
        let filter_active =
            ctx.nested_count == 0 && (ctx.only_evaluate_targeting || ctx.only_evaluate_overrides);

        let opt_spec = match spec_type {
            SpecType::Gate => ctx.specs_data.feature_gates.get(&spec_name_intern),
            SpecType::DynamicConfig => ctx.specs_data.dynamic_configs.get(&spec_name_intern),
            SpecType::Experiment => ctx.specs_data.dynamic_configs.get(&spec_name_intern),
            SpecType::Layer => ctx.specs_data.layer_configs.get(&spec_name_intern),
            SpecType::ParameterStore => {
                return evaluate_param_store_reason(ctx, spec_name.to_string())
            }
        }
        .map(|sp| sp.as_spec_ref());

        if !filter_active {
            if try_apply_override(ctx, spec_name, spec_type, opt_spec) {
                ctx.result.skip_exposure =
                    opt_spec.is_some_and(|spec| spec.skip_exposure == Some(true));
                return Ok(Recognition::Recognized);
            }

            if try_apply_config_mapping(ctx, spec_name, spec_type, opt_spec) {
                return Ok(Recognition::Recognized);
            }

            if evaluate_cmab(ctx, spec_name, spec_type) {
                return Ok(Recognition::Recognized);
            }
        }

        let spec = unwrap_or_return!(opt_spec, Ok(Recognition::Unrecognized));

        if ctx.result.name.is_none() {
            ctx.result.name = Some(spec_name_intern);
        }

        if ctx.result.id_type.is_none() {
            ctx.result.id_type = Some(InternedString::from_str_ref(&spec.id_type));
        }

        if ctx.result.version.is_none() {
            if let Some(version) = spec.version {
                ctx.result.version = Some(version);
            }
        }

        if let Some(is_active) = spec.is_active {
            ctx.result.is_experiment_active = is_active;
        }

        if let Some(has_shared_params) = spec.has_shared_params {
            ctx.result.is_in_layer = has_shared_params;
        }

        if let Some(explicit_params) = &spec.explicit_parameters {
            ctx.result.explicit_parameters = Some(explicit_params.clone());
        }

        if spec.use_new_layer_eval == Some(true) && matches!(spec_type, SpecType::Layer) {
            return new_layer_eval(ctx, spec);
        }

        // In filtered mode, an empty subset means the user is not gated out of
        // targeting / is not overridden. Mirror the legacy Java server SDK by
        // returning a false evaluation rather than falling through to the
        // spec's default value.
        if filter_active && !spec_has_filtered_rule(ctx, spec) {
            ctx.result.bool_value = false;
            ctx.finalize_evaluation(spec, None);
            return Ok(Recognition::Recognized);
        }

        for rule in &spec.rules {
            if filter_active && !rule_matches_filter(ctx, rule) {
                continue;
            }

            evaluate_rule(ctx, rule)?;

            if ctx.result.unsupported {
                return Ok(Recognition::Recognized);
            }

            if !ctx.result.bool_value {
                continue;
            }

            if evaluate_config_delegate(ctx, rule)? {
                ctx.finalize_evaluation(spec, None);
                return Ok(Recognition::Recognized);
            }

            let did_pass = evaluate_pass_percentage(ctx, rule, &spec.salt);

            if did_pass {
                ctx.result.bool_value = rule.return_value.get_bool() != Some(false);
                ctx.result.json_value = Some(rule.return_value.clone());
            } else {
                ctx.result.bool_value = spec.default_value.get_bool() == Some(true);
                ctx.result.json_value = Some(spec.default_value.clone());
            }

            ctx.result.rule_id = Some(rule.id.clone());
            ctx.result.group_name = rule.group_name.clone();
            ctx.result.is_experiment_group = rule.is_experiment_group.unwrap_or(false);
            ctx.result.is_experiment_active = spec.is_active.unwrap_or(false);
            ctx.finalize_evaluation(spec, Some(rule));
            return Ok(Recognition::Recognized);
        }

        ctx.result.bool_value = spec.default_value.get_bool() == Some(true);
        ctx.result.json_value = Some(spec.default_value.clone());
        ctx.result.rule_id = match spec.enabled {
            true => Some(InternedString::default_rule_id()),
            false => Some(DISABLED_RULE.clone()),
        };
        ctx.finalize_evaluation(spec, None);

        Ok(Recognition::Recognized)
    }
}

fn new_layer_eval<'a>(
    ctx: &mut EvaluatorContext<'a>,
    spec: &'a Spec,
) -> Result<Recognition, StatsigErr> {
    let mut has_passed_rule = false;
    let mut passed = false;
    let mut rule_id: Option<&'a InternedString> = Some(InternedString::default_rule_id_ref());
    let mut delegate_name: Option<InternedString> = None;
    let mut rule_ids: HashMap<InternedString, InternedString> = HashMap::new();
    let mut value: HashMap<String, Value> = HashMap::new();
    let mut group_name: Option<InternedString> = None;
    let mut is_experiment_group = false;
    let mut explicit_parameters: Option<ExplicitParameters> = None;
    let mut secondary_exposures: Vec<SecondaryExposure> = Vec::new();
    let mut undelegated_secondary_exposures: Vec<SecondaryExposure> = Vec::new();

    let filter_active =
        ctx.nested_count == 0 && (ctx.only_evaluate_targeting || ctx.only_evaluate_overrides);
    if filter_active && !spec_has_filtered_rule(ctx, spec) {
        ctx.result.bool_value = false;
        ctx.finalize_evaluation(spec, None);
        return Ok(Recognition::Recognized);
    }

    for rule in &spec.rules {
        if filter_active && !rule_matches_filter(ctx, rule) {
            continue;
        }

        evaluate_rule(ctx, rule)?;
        undelegated_secondary_exposures.extend(ctx.result.secondary_exposures.iter().cloned());
        secondary_exposures.append(&mut ctx.result.secondary_exposures);

        if ctx.result.unsupported {
            ctx.result.secondary_exposures = secondary_exposures;
            ctx.result.undelegated_secondary_exposures = Some(undelegated_secondary_exposures);
            return Ok(Recognition::Recognized);
        }

        if !ctx.result.bool_value {
            continue;
        }

        let did_pass = evaluate_pass_percentage(ctx, rule, &spec.salt);
        if !did_pass {
            continue;
        }

        if evaluate_config_delegate(ctx, rule)? {
            if has_passed_rule {
                continue;
            }
            let delegate_value = match &ctx.result.json_value {
                Some(val) => val.get_json(),
                None => continue,
            };
            let mut has_reused_parameter = false;
            if let Some(json_map) = &delegate_value {
                for k in json_map.keys() {
                    if value.contains_key(k) {
                        has_reused_parameter = true;
                        break;
                    }
                }
            }

            if has_reused_parameter {
                continue;
            }

            update_parameter_values(&mut value, &mut rule_ids, delegate_value, &rule.id);

            secondary_exposures.append(&mut ctx.result.secondary_exposures);
            ctx.result.secondary_exposures.clear();
            passed = ctx.result.bool_value;
            delegate_name = ctx.result.config_delegate.clone();
            group_name = ctx.result.group_name.clone();
            rule_id = Some(&rule.id);
            is_experiment_group = ctx.result.is_experiment_group;
            explicit_parameters = ctx.result.explicit_parameters.clone();
        } else {
            passed = ctx.result.bool_value;
            update_parameter_values(
                &mut value,
                &mut rule_ids,
                rule.return_value.get_json(),
                &rule.id,
            );
        }
        has_passed_rule = true;
    }
    update_parameter_values(
        &mut value,
        &mut rule_ids,
        spec.default_value.get_json(),
        InternedString::default_rule_id_ref(),
    );
    ctx.result.bool_value = passed;
    ctx.result.config_delegate = delegate_name;
    ctx.result.group_name = group_name;
    ctx.result.rule_id = rule_id.cloned();
    ctx.result.json_value = Some(DynamicReturnable::from_map(value));
    ctx.result.is_experiment_group = is_experiment_group;
    ctx.result.is_experiment_active = spec.is_active.unwrap_or(false);
    ctx.result.explicit_parameters = explicit_parameters;
    ctx.result.secondary_exposures = secondary_exposures;
    ctx.result.undelegated_secondary_exposures = Some(undelegated_secondary_exposures);
    ctx.result.parameter_rule_ids = Some(rule_ids);
    ctx.finalize_evaluation(spec, None);
    Ok(Recognition::Recognized)
}

fn rule_matches_filter(ctx: &EvaluatorContext, rule: &Rule) -> bool {
    (ctx.only_evaluate_targeting && rule.is_targeting_rule())
        || (ctx.only_evaluate_overrides && rule.is_override_rule())
}

fn spec_has_filtered_rule(ctx: &EvaluatorContext, spec: &Spec) -> bool {
    spec.rules.iter().any(|rule| rule_matches_filter(ctx, rule))
}

fn update_parameter_values(
    value: &mut HashMap<String, Value>,
    rule_ids: &mut HashMap<InternedString, InternedString>,
    values_to_apply: Option<HashMap<String, Value>>,
    rule_id: &InternedString,
) {
    let json_map = match values_to_apply {
        Some(map) => map,
        None => return,
    };
    for (k, v) in json_map {
        let parameter_name = InternedString::from_str_ref(&k);
        if let std::collections::hash_map::Entry::Vacant(e) = value.entry(k) {
            e.insert(v);
            rule_ids.insert(parameter_name.clone(), rule_id.clone());
        }
    }
}

fn try_apply_config_mapping(
    ctx: &mut EvaluatorContext,
    spec_name: &str,
    spec_type: &SpecType,
    opt_spec: Option<&Spec>,
) -> bool {
    let overrides = match &ctx.specs_data.overrides {
        Some(overrides) => overrides,
        None => return false,
    };

    let override_rules = match &ctx.specs_data.override_rules {
        Some(override_rules) => override_rules,
        None => return false,
    };

    let mapping_list = match overrides.get(spec_name) {
        Some(mapping_list) => mapping_list,
        None => return false,
    };

    let spec_salt = match opt_spec {
        Some(spec) => &spec.salt,
        None => InternedString::empty_ref(),
    };

    for mapping in mapping_list {
        for override_rule in &mapping.rules {
            let start_time = override_rule.start_time.unwrap_or_default();

            if start_time > Utc::now().timestamp_millis() {
                continue;
            }

            let rule = match override_rules.get(&override_rule.rule_name) {
                Some(rule) => rule,
                None => continue,
            };
            match evaluate_rule(ctx, rule) {
                Ok(_) => {}
                Err(_) => {
                    ctx.reset_result();
                    continue;
                }
            }

            if !ctx.result.bool_value || ctx.result.unsupported {
                ctx.reset_result();
                continue;
            }
            // The mapping rule already answered an ID-list condition. reset_result
            // starts the destination evaluation clean, so keep that source when the
            // destination itself has no ID-list condition.
            let mapping_id_list_source = ctx.result.id_list_source;
            ctx.reset_result();
            let pass = evaluate_pass_percentage(ctx, rule, spec_salt);
            if pass {
                ctx.result.override_config_name = Some(mapping.new_config_name.clone());
                match Evaluator::evaluate(ctx, mapping.new_config_name.as_str(), spec_type) {
                    Ok(Recognition::Recognized) => {
                        if ctx.result.id_list_source.is_none() {
                            ctx.result.id_list_source = mapping_id_list_source;
                        }
                        return true;
                    }
                    _ => {
                        ctx.reset_result();
                        break;
                    }
                }
            }
        }
    }

    false
}

fn try_apply_override(
    ctx: &mut EvaluatorContext,
    spec_name: &str,
    spec_type: &SpecType,
    opt_spec: Option<&Spec>,
) -> bool {
    let adapter = match &ctx.override_adapter {
        Some(adapter) => adapter,
        None => return false,
    };

    match spec_type {
        SpecType::Gate => adapter.get_gate_override(ctx.user.user_ref, spec_name, &mut ctx.result),

        SpecType::DynamicConfig => {
            adapter.get_dynamic_config_override(ctx.user.user_ref, spec_name, &mut ctx.result)
        }

        SpecType::Experiment => {
            adapter.get_experiment_override(ctx.user.user_ref, spec_name, &mut ctx.result, opt_spec)
        }

        SpecType::Layer => {
            adapter.get_layer_override(ctx.user.user_ref, spec_name, &mut ctx.result)
        }

        SpecType::ParameterStore => {
            adapter.get_parameter_store_override(ctx.user.user_ref, spec_name, &mut ctx.result)
        }
    }
}

fn evaluate_rule<'a>(ctx: &mut EvaluatorContext<'a>, rule: &'a Rule) -> Result<(), StatsigErr> {
    let mut all_conditions_pass = true;
    // println!("--- Eval Rule {} ---", rule.id);
    for condition_hash in &rule.conditions {
        // println!("Condition Hash {}", condition_hash);
        let opt_condition = ctx.specs_data.condition_map.get(condition_hash);
        let condition = if let Some(c) = opt_condition {
            c
        } else {
            log_w!(TAG, "Unsupported - Condition not found: {}", condition_hash);
            ctx.result.unsupported = true;
            return Ok(());
        };

        evaluate_condition(ctx, condition)?;

        if !ctx.result.bool_value {
            all_conditions_pass = false;
        }
    }

    ctx.result.bool_value = all_conditions_pass;

    Ok(())
}

fn evaluate_condition<'a>(
    ctx: &mut EvaluatorContext<'a>,
    condition: &'a Condition,
) -> Result<(), StatsigErr> {
    let temp_value: Option<DynamicValue>;
    let target_value = condition
        .target_value
        .as_ref()
        .map(|v| v.as_ref())
        .unwrap_or(EvaluatorValue::empty().as_ref());
    let condition_type = condition.condition_type.as_str();

    let value: &DynamicValue = match condition_type {
        "public" => {
            ctx.result.bool_value = true;
            return Ok(());
        }
        "fail_gate" | "pass_gate" => {
            evaluate_nested_gate(ctx, target_value, condition_type)?;
            return Ok(());
        }
        "experiment_group" => {
            let group_name = evaluate_experiment_group(ctx, &condition.field)?;
            match group_name {
                Some(name) => {
                    temp_value = Some(DynamicValue::from(name));
                    temp_value.as_ref()
                }
                None => None,
            }
        }
        "ua_based" => match ctx.user.get_user_value(&condition.field) {
            Some(value) => Some(value),
            None => {
                temp_value = UserAgentParser::get_value_from_user_agent(
                    ctx.user,
                    &condition.field,
                    &mut ctx.result.override_reason,
                    ctx.should_user_third_party_parser,
                );
                temp_value.as_ref()
            }
        },
        "ip_based" => match ctx.user.get_user_value(&condition.field) {
            Some(value) => Some(value),
            None => {
                temp_value = CountryLookup::get_value_from_ip(ctx.user, &condition.field, ctx);
                temp_value.as_ref()
            }
        },
        "user_field" => ctx.user.get_user_value(&condition.field),
        "environment_field" => {
            temp_value = ctx.user.get_value_from_environment(&condition.field);
            temp_value.as_ref()
        }
        "current_time" => {
            temp_value = Some(DynamicValue::for_timestamp_evaluation(
                Utc::now().timestamp_millis(),
            ));
            temp_value.as_ref()
        }
        "user_bucket" => {
            temp_value = Some(get_hash_for_user_bucket(ctx, condition));
            temp_value.as_ref()
        }
        "target_app" => ctx.app_id,
        "unit_id" => ctx.user.get_unit_id(&condition.id_type),
        _ => {
            log_w!(
                TAG,
                "Unsupported - Unknown condition type: {}",
                condition_type
            );
            ctx.result.unsupported = true;
            return Ok(());
        }
    }
    .unwrap_or(&EMPTY_DYNAMIC_VALUE);

    // println!("Eval Condition {}, {:?}", condition_type, value);

    let operator = match &condition.operator {
        Some(operator) => operator.as_str(),
        None => {
            log_w!(TAG, "Unsupported - Operator is None",);
            ctx.result.unsupported = true;
            return Ok(());
        }
    };

    ctx.result.bool_value = match operator {
        // numerical comparisons
        "gt" | "gte" | "lt" | "lte" => compare_numbers(value, target_value, operator),

        // version comparisons
        "version_gt" | "version_gte" | "version_lt" | "version_lte" | "version_eq"
        | "version_neq" => compare_versions(value, target_value, operator),

        // string/array comparisons
        "any"
        | "none"
        | "str_starts_with_any"
        | "str_ends_with_any"
        | "str_contains_any"
        | "str_contains_none" => compare_strings_in_array(value, target_value, operator, true),
        "any_case_sensitive" | "none_case_sensitive" => {
            compare_strings_in_array(value, target_value, operator, false)
        }
        "str_matches" => compare_str_with_regex(value, target_value),

        // time comparisons
        "before" | "after" | "on" => compare_time(value, target_value, operator),

        // strict equals
        "eq" => target_value.is_equal_to_dynamic_value(value),
        "neq" => !target_value.is_equal_to_dynamic_value(value),

        // id_lists
        "in_segment_list" | "not_in_segment_list" => {
            evaluate_id_list(ctx, operator, target_value, value)
        }

        "array_contains_any"
        | "array_contains_none"
        | "array_contains_all"
        | "not_array_contains_all" => compare_arrays(value, target_value, operator),

        _ => {
            log_w!(TAG, "Unsupported - Unknown operator: {}", operator);
            ctx.result.unsupported = true;
            return Ok(());
        }
    };

    Ok(())
}

fn evaluate_id_list(
    ctx: &mut EvaluatorContext<'_>,
    op: &str,
    target_value: &MemoizedEvaluatorValue,
    value: &DynamicValue,
) -> bool {
    let is_in_list = is_in_id_list(ctx, target_value, value);

    if op == "not_in_segment_list" {
        return !is_in_list;
    }

    is_in_list
}

fn is_in_id_list(
    ctx: &mut EvaluatorContext<'_>,
    target_value: &MemoizedEvaluatorValue,
    value: &DynamicValue,
) -> bool {
    let list_name = unwrap_or_return!(&target_value.string_value, false);
    let dyn_str = unwrap_or_return!(&value.string_value, false);
    let lookup_id = id_list_lookup_id(ctx.hashing, &dyn_str.value);

    if let Some(memberships) = &ctx.user.user_ref.data.id_list_memberships {
        ctx.result.id_list_source = Some("IdListEnriched");
        return memberships
            .get(lookup_id.as_str())
            .is_some_and(|lists| lists.contains(list_name.value.as_str()));
    }

    match ctx.id_list_resolver {
        IdListResolution::MapLookup(id_lists) => {
            ctx.result.id_list_source = Some("IdListInMemory");
            let list = unwrap_or_return!(id_lists.get(list_name.value.as_str()), false);

            list.ids.contains(&lookup_id)
        }
        IdListResolution::Callback(callback) => {
            ctx.result.id_list_source = Some("IdListInMemory");
            callback(list_name.value.as_str(), lookup_id.as_str())
        }
    }
}

pub(crate) fn id_list_lookup_id(hashing: &HashUtil, unit_id: &str) -> String {
    hashing.sha256(unit_id).chars().take(8).collect()
}

fn evaluate_experiment_group<'a>(
    ctx: &mut EvaluatorContext<'a>,
    experiment_name: &Option<DynamicString>,
) -> Result<Option<String>, StatsigErr> {
    let exp_name = match experiment_name {
        Some(name) => &name.value,
        None => {
            return Ok(None);
        }
    };

    if let Some(statsig) = ctx.statsig {
        let res = statsig.get_experiment_with_options(
            ctx.user.user_ref,
            exp_name.as_str(),
            ExperimentEvaluationOptions {
                disable_exposure_logging: ctx.disable_exposure_logging,
                user_persisted_values: None,
                enforce_overrides: false,
                enforce_targeting: false,
            },
        );
        return Ok(res.group_name);
    }

    // GCIR intentionally has no live Statsig handle because it evaluates a
    // single immutable specs snapshot while the store read lock is held.
    // Isolate the nested result while retaining the same snapshot, memo, and
    // no-log context so the referenced experiment cannot replace the outer
    // experiment or gate.
    // A group reference only needs the referenced experiment's group name. A
    // recursive re-entry therefore has no resolvable group; it must not rely
    // on the depth backstop, whose error would blank the whole GCIR response.
    // Keep this set path-local so independent sequential references are not
    // mistaken for a cycle.
    let _resolution_guard = match ctx.enter_experiment_group_resolution(exp_name.clone()) {
        Some(guard) => guard,
        None => return Ok(None),
    };

    let (recognition, child_result) = ctx.evaluate_with_isolated_result(|child| {
        Evaluator::evaluate(child, exp_name.as_str(), &SpecType::Experiment)
    })?;

    // A referenced experiment that cannot be evaluated has no group, matching
    // the existing Statsig-backed path's observable condition behavior.
    if recognition == Recognition::Unrecognized || child_result.unsupported {
        return Ok(None);
    }

    Ok(child_result.group_name.map(|name| name.as_str().to_owned()))
}

fn evaluate_nested_gate<'a>(
    ctx: &mut EvaluatorContext<'a>,
    target_value: &'a MemoizedEvaluatorValue,
    condition_type: &'a str,
) -> Result<(), StatsigErr> {
    let gate_name = target_value
        .string_value
        .as_ref()
        .map(|name| &name.value)
        .unwrap_or(InternedString::empty_ref());

    let (nested_is_analytical, skip_exposure) = match ctx.nested_gate_memo.get(gate_name) {
        Some((
            previous_bool,
            previous_rule_id,
            previous_secondary_exposures,
            previous_id_list_source,
            skip_exposure,
        )) => {
            ctx.result.bool_value = *previous_bool;
            ctx.result.rule_id = previous_rule_id.clone();
            ctx.result
                .secondary_exposures
                .extend_from_slice(previous_secondary_exposures);
            ctx.result.id_list_source = previous_id_list_source.or(ctx.result.id_list_source);
            // Only nested gates without analytical or override metadata are
            // memoized, so a cache hit cannot change the parent's metadata.
            (false, *skip_exposure)
        }
        None => {
            let (_, child_result) = ctx.evaluate_with_isolated_result(|child| {
                Evaluator::evaluate(child, gate_name.as_str(), &SpecType::Gate)
            })?;

            // An isolated child starts without the parent's provenance. Keep
            // an earlier ID-list source when this child did not consult a list.
            ctx.result.id_list_source = child_result.id_list_source.or(ctx.result.id_list_source);
            if child_result.unsupported {
                ctx.result
                    .secondary_exposures
                    .extend(child_result.secondary_exposures);
                if child_result.has_seen_analytical_gates == Some(true) {
                    ctx.result.has_seen_analytical_gates = Some(true);
                }
                ctx.result.unsupported = true;
                return Ok(());
            }

            // Segment specs do not carry their own sampling rate. Their
            // analytical state comes from gates evaluated inside the segment.
            let is_analytical = child_result.has_seen_analytical_gates == Some(true)
                || (!gate_name.starts_with("segment:") && child_result.sampling_rate.is_none());

            // Re-evaluate gates whose result carries
            // analytical or release-pipeline override metadata so cache hits
            // never drop fields that must be propagated to the parent.
            if !gate_name.as_str().is_empty()
                && !is_analytical
                && child_result.override_config_name.is_none()
            {
                ctx.nested_gate_memo.insert(
                    gate_name.clone(),
                    (
                        child_result.bool_value,
                        child_result.rule_id.clone(),
                        child_result.secondary_exposures.clone(),
                        child_result.id_list_source,
                        child_result.skip_exposure,
                    ),
                );
            }

            ctx.result.bool_value = child_result.bool_value;
            ctx.result.rule_id = child_result.rule_id;
            if child_result.override_config_name.is_some() {
                ctx.result.override_config_name = child_result.override_config_name;
            }
            ctx.result
                .secondary_exposures
                .extend(child_result.secondary_exposures);
            (is_analytical, child_result.skip_exposure)
        }
    };

    let is_empty_rule_id = match &ctx.result.rule_id {
        Some(id) => id.as_str().is_empty(),
        None => true,
    };

    if nested_is_analytical {
        ctx.result.has_seen_analytical_gates = Some(true);
    }

    if !skip_exposure && !gate_name.starts_with("segment:") && !is_empty_rule_id {
        let res = &ctx.result;
        let expo = SecondaryExposure {
            gate: gate_name.clone(),
            gate_value: InternedString::from_bool(res.bool_value),
            rule_id: res.rule_id.clone().unwrap_or_default(),
        };
        ctx.result.secondary_exposures.push(expo);
    }

    if condition_type == "fail_gate" {
        ctx.result.bool_value = !ctx.result.bool_value;
    }
    Ok(())
}

fn evaluate_config_delegate<'a>(
    ctx: &mut EvaluatorContext<'a>,
    rule: &'a Rule,
) -> Result<bool, StatsigErr> {
    let delegate = unwrap_or_return!(&rule.config_delegate, Ok(false));
    let delegate_spec = unwrap_or_return!(ctx.specs_data.dynamic_configs.get(delegate), Ok(false));

    ctx.result.undelegated_secondary_exposures = Some(ctx.result.secondary_exposures.clone());

    ctx.prep_for_nested_evaluation()?;
    let recognition = Evaluator::evaluate(ctx, delegate, &SpecType::Experiment)?;
    if recognition == Recognition::Unrecognized {
        ctx.result.undelegated_secondary_exposures = None;
        return Ok(false);
    }

    ctx.result.explicit_parameters = delegate_spec.as_spec_ref().explicit_parameters.clone();
    ctx.result.config_delegate = rule.config_delegate.clone();

    Ok(true)
}

fn evaluate_pass_percentage(
    ctx: &mut EvaluatorContext,
    rule: &Rule,
    spec_salt: &InternedString,
) -> bool {
    if rule.pass_percentage == 100f64 {
        return true;
    }

    if rule.pass_percentage == 0f64 {
        return false;
    }

    let rule_salt = rule.salt.as_deref().unwrap_or(rule.id.as_str());
    let hashing = ctx.hashing;
    let unit_id = get_unit_id(ctx, &rule.id_type);
    match hashing.evaluation_hash_dot3(spec_salt.as_str(), rule_salt, unit_id) {
        Some(hash) => ((hash % 10000) as f64) < rule.pass_percentage * 100.0,
        None => false,
    }
}

fn get_hash_for_user_bucket(ctx: &mut EvaluatorContext, condition: &Condition) -> DynamicValue {
    let hashing = ctx.hashing;
    let unit_id = get_unit_id(ctx, &condition.id_type);

    let mut salt = InternedString::empty_ref();

    if let Some(add_values) = &condition.additional_values {
        if let Some(v) = add_values.get(&SALT) {
            salt = v;
        }
    }

    let hash = hashing
        .evaluation_hash_dot2(salt.as_str(), unit_id)
        .unwrap_or(1);
    dyn_value!(hash % 1000)
}

fn evaluate_param_store_reason(
    ctx: &mut EvaluatorContext,
    spec_name: String,
) -> Result<Recognition, StatsigErr> {
    let spec_name_intern = InternedString::from_str_ref(&spec_name);
    let has_param_store = ctx
        .specs_data
        .param_stores
        .as_ref()
        .and_then(|stores| stores.get(&spec_name_intern))
        .is_some();
    Ok(if has_param_store {
        Recognition::Recognized
    } else {
        Recognition::Unrecognized
    })
}
