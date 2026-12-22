use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::engine::model::{
    ALL_HARNESSES, Catalog, NativePlugin, OverlayMeta, ProfileSpec, Skill, SpecialistSpec, assert_no_control_chars,
    assert_single_line_safe, expand, is_default_harnesses, is_valid_formula, normalize_harnesses,
    validate_id, validate_plugin, validate_skill,
};
use crate::engine::persona::{PersonaSettings, merge_setting_fields};
use crate::shell::error::ShellError;
use crate::shell::fs_tx::{private_json, read_json_or, replace, with_lock};

pub const CATALOG_OVERLAY_PATH: &str = ".agent-env/catalog.json";
const CATALOG_STATE_DIR: &str = ".agent-env/.state";

const OVERLAY_TOP_KEYS: [&str; 6] = [
    "schema",
    "skills",
    "plugins",
    "specialists",
    "profiles",
    "global",
];
const PROFILE_LIST_FIELDS: [&str; 4] = ["extends", "skills", "agents", "plugins"];
const SPECIALIST_LIST_FIELDS: [&str; 1] = ["skills"];
const PROFILE_OVERLAY_FIELDS: [&str; 7] = [
    "description",
    "extends",
    "skills",
    "agents",
    "plugins",
    "replace",
    "replaceFields",
];
const SPECIALIST_OVERLAY_FIELDS: [&str; 8] = [
    "description",
    "skills",
    "body",
    "model",
    "tools",
    "disallowedTools",
    "replace",
    "replaceFields",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfilePatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extends: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replace: Option<bool>,
    #[serde(rename = "replaceFields", skip_serializing_if = "Option::is_none")]
    pub replace_fields: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SpecialistPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replace: Option<bool>,
    #[serde(rename = "replaceFields", skip_serializing_if = "Option::is_none")]
    pub replace_fields: Option<Vec<String>>,
}

fn validate_global_tool_tuple(entry: &Value, context: &str) -> Result<[String; 2], ShellError> {
    let arr = entry.as_array().ok_or_else(|| {
        ShellError::runtime(format!(
            "Invalid {context}: expected [binary, formula] string tuple"
        ))
    })?;
    if arr.len() != 2 {
        return Err(ShellError::runtime(format!(
            "Invalid {context}: expected [binary, formula] string tuple"
        )));
    }
    let raw_bin = arr[0].as_str().ok_or_else(|| {
        ShellError::runtime(format!(
            "Invalid {context}: expected [binary, formula] string tuple"
        ))
    })?;
    let formula = arr[1].as_str().ok_or_else(|| {
        ShellError::runtime(format!(
            "Invalid {context}: expected [binary, formula] string tuple"
        ))
    })?;
    let bin = validate_id(raw_bin)?;
    if !is_valid_formula(formula) {
        return Err(ShellError::runtime(format!("Invalid formula: {formula}")));
    }
    Ok([bin, formula.to_string()])
}

pub fn parse_replace_field_set(
    raw: &Map<String, Value>,
    allowed: &[&str],
    label: &str,
) -> Result<BTreeSet<String>, ShellError> {
    let replace_flag = match raw.get("replace") {
        None => None,
        Some(v) => Some(v.as_bool().ok_or_else(|| {
            ShellError::runtime(format!("Invalid replace flag on {label}; expected boolean"))
        })?),
    };
    let has_replace_fields = raw.contains_key("replaceFields");
    if replace_flag == Some(true) && has_replace_fields {
        return Err(ShellError::runtime(format!(
            "Cannot combine 'replace: true' with 'replaceFields' on {label}"
        )));
    }
    if let Some(rf) = raw.get("replaceFields") {
        let arr = rf.as_array().filter(|a| !a.is_empty()).ok_or_else(|| {
            ShellError::runtime(format!(
                "Invalid replaceFields on {label}; expected a non-empty array"
            ))
        })?;
        let mut out = BTreeSet::new();
        for f in arr {
            let name = f.as_str().filter(|s| allowed.contains(s)).ok_or_else(|| {
                ShellError::runtime(format!(
                    "Invalid replaceFields entry '{}' on {label}",
                    f
                ))
            })?;
            if !raw.contains_key(name) {
                return Err(ShellError::runtime(format!(
                    "replaceFields entry '{name}' on {label} requires '{name}' to be provided"
                )));
            }
            out.insert(name.to_string());
        }
        return Ok(out);
    }
    if replace_flag == Some(true) {
        let present: BTreeSet<String> = allowed
            .iter()
            .filter(|f| raw.contains_key(**f))
            .map(|f| (*f).to_string())
            .collect();
        if present.is_empty() {
            return Err(ShellError::runtime(format!(
                "'replace: true' on {label} requires at least one list field ({})",
                allowed.join(", ")
            )));
        }
        return Ok(present);
    }
    Ok(BTreeSet::new())
}

fn dedup_preserve(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        if seen.insert(item.clone()) {
            out.push(item);
        }
    }
    out
}

pub fn merge_catalog(base: &Catalog, overlay: Option<&Value>) -> Result<Catalog, ShellError> {
    let Some(ov_val) = overlay else {
        return Ok(base.clone());
    };
    if ov_val.is_null() {
        return Ok(base.clone());
    }
    let ov = ov_val.as_object().ok_or_else(|| {
        ShellError::runtime("Invalid catalog: expected object with schema: 1")
    })?;
    if ov.get("schema").and_then(|v| v.as_u64()) != Some(1) {
        return Err(ShellError::runtime(
            "Invalid catalog: expected object with schema: 1",
        ));
    }
    if !ov.keys().all(|k| OVERLAY_TOP_KEYS.contains(&k.as_str())) {
        return Err(ShellError::runtime(
            "Invalid catalog fields (allowed: schema, skills, plugins, specialists, profiles, global)",
        ));
    }

    let mut merged = base.clone();
    let mut meta = OverlayMeta::default();

    if let Some(skills_val) = ov.get("skills") {
        let skills_obj = skills_val
            .as_object()
            .ok_or_else(|| ShellError::runtime("User catalog skills must be an object"))?;
        for (name, raw) in skills_obj {
            validate_id(name)?;
            let mut raw_obj = raw
                .as_object()
                .ok_or_else(|| ShellError::runtime(format!("Invalid user catalog skill: {name}")))?
                .clone();
            if !raw_obj.contains_key("name") {
                raw_obj.insert("name".to_string(), Value::String(name.clone()));
            }
            let declared = raw_obj.get("name").and_then(|v| v.as_str());
            if declared != Some(name.as_str()) {
                return Err(ShellError::runtime(format!(
                    "User catalog skill name mismatch: the entry is `{name}`, but its \"name\" is {}",
                    declared.map_or("not text".to_string(), |d| format!("`{d}`"))
                )));
            }
            let spec: Skill = serde_json::from_value(Value::Object(raw_obj))
                .map_err(|_| ShellError::runtime(format!("Invalid user catalog skill: {name}")))?;
            validate_skill(&spec)?;
            let existed = merged.skills.contains_key(name);
            merged.skills.insert(name.clone(), spec);
            if existed {
                meta.overridden_skills.insert(name.clone());
            } else {
                meta.custom_skills.insert(name.clone());
            }
        }
    }

    if let Some(plugins_val) = ov.get("plugins") {
        let plugins_obj = plugins_val
            .as_object()
            .ok_or_else(|| ShellError::runtime("User catalog plugins must be an object"))?;
        for (name, raw) in plugins_obj {
            validate_id(name)?;
            if !raw.is_object() {
                return Err(ShellError::runtime(format!(
                    "Invalid user catalog plugin: {name}"
                )));
            }
            let spec: NativePlugin = serde_json::from_value(raw.clone())
                .map_err(|_| ShellError::runtime(format!("Invalid user catalog plugin: {name}")))?;
            validate_plugin(&spec)?;
            let existed = merged.plugins.contains_key(name);
            merged.plugins.insert(name.clone(), spec);
            if existed {
                meta.overridden_plugins.insert(name.clone());
            } else {
                meta.custom_plugins.insert(name.clone());
            }
        }
    }

    if let Some(specs_val) = ov.get("specialists") {
        let specs_obj = specs_val
            .as_object()
            .ok_or_else(|| ShellError::runtime("User catalog specialists must be an object"))?;
        for (name, raw) in specs_obj {
            validate_id(name)?;
            let raw_obj = raw.as_object().ok_or_else(|| {
                ShellError::runtime(format!("Invalid user catalog specialist: {name}"))
            })?;
            if !raw_obj
                .keys()
                .all(|k| SPECIALIST_OVERLAY_FIELDS.contains(&k.as_str()))
            {
                return Err(ShellError::runtime(format!(
                    "Invalid user catalog specialist fields: {name}"
                )));
            }
            let prev = merged.specialists.get(name).cloned();
            let replaced = parse_replace_field_set(
                raw_obj,
                &SPECIALIST_LIST_FIELDS,
                &format!("specialist {name}"),
            )?;
            let description = match raw_obj.get("description") {
                Some(v) => v.as_str().map(|s| s.to_string()).ok_or_else(|| {
                    ShellError::runtime(format!(
                        "User catalog specialist requires description: {name}"
                    ))
                })?,
                None => prev.as_ref().map(|p| p.description.clone()).ok_or_else(|| {
                    ShellError::runtime(format!(
                        "User catalog specialist requires description: {name}"
                    ))
                })?,
            };
            if description.is_empty() {
                return Err(ShellError::runtime(format!(
                    "User catalog specialist requires description: {name}"
                )));
            }
            let body = match raw_obj.get("body") {
                Some(v) => v.as_str().map(|s| s.to_string()).ok_or_else(|| {
                    ShellError::runtime(format!(
                        "User catalog specialist body must be a string: {name}"
                    ))
                })?,
                None => prev.as_ref().map(|p| p.body.clone()).unwrap_or_default(),
            };
            assert_single_line_safe(&description, &format!("specialist {name} description"))?;
            assert_no_control_chars(&body, &format!("specialist {name} body"))?;

            let skills = if let Some(skills_val) = raw_obj.get("skills") {
                let arr = skills_val.as_array().ok_or_else(|| {
                    ShellError::runtime(format!(
                        "User catalog specialist skills must be an array: {name}"
                    ))
                })?;
                let mut incoming = Vec::with_capacity(arr.len());
                for item in arr {
                    let s = item
                        .as_str()
                        .ok_or_else(|| ShellError::runtime(format!("Invalid identifier: {item}")))?;
                    incoming.push(validate_id(s)?);
                }
                if let Some(ref p) = prev {
                    if !replaced.contains("skills") {
                        dedup_preserve(p.skills.iter().cloned().chain(incoming))
                    } else {
                        dedup_preserve(incoming)
                    }
                } else {
                    dedup_preserve(incoming)
                }
            } else {
                prev.as_ref()
                    .map(|p| p.skills.clone())
                    .ok_or_else(|| {
                        ShellError::runtime(format!(
                            "User catalog specialist requires skills array: {name}"
                        ))
                    })?
            };
            let settings = prev
                .as_ref()
                .map(|p| p.settings.clone())
                .unwrap_or_default()
                .with_overlay(raw_obj, &format!("Specialist {name}"))?;
            merged.specialists.insert(
                name.clone(),
                SpecialistSpec {
                    description,
                    skills,
                    body,
                    settings,
                },
            );
            if prev.is_some() {
                meta.extended_specialists.insert(name.clone());
            } else {
                meta.custom_specialists.insert(name.clone());
            }
        }
    }

    if let Some(profs_val) = ov.get("profiles") {
        let profs_obj = profs_val
            .as_object()
            .ok_or_else(|| ShellError::runtime("User catalog profiles must be an object"))?;
        for (name, raw) in profs_obj {
            validate_id(name)?;
            let raw_obj = raw.as_object().ok_or_else(|| {
                ShellError::runtime(format!("Invalid user catalog profile: {name}"))
            })?;
            if !raw_obj
                .keys()
                .all(|k| PROFILE_OVERLAY_FIELDS.contains(&k.as_str()))
            {
                return Err(ShellError::runtime(format!(
                    "Invalid user catalog profile fields: {name}"
                )));
            }
            let prev = merged.profiles.get(name).cloned();
            let replaced = parse_replace_field_set(
                raw_obj,
                &PROFILE_LIST_FIELDS,
                &format!("profile {name}"),
            )?;
            let description = match raw_obj.get("description") {
                Some(v) => v.as_str().map(|s| s.to_string()).ok_or_else(|| {
                    ShellError::runtime(format!(
                        "User catalog profile requires description: {name}"
                    ))
                })?,
                None => prev.as_ref().map(|p| p.description.clone()).ok_or_else(|| {
                    ShellError::runtime(format!(
                        "User catalog profile requires description: {name}"
                    ))
                })?,
            };
            if description.is_empty() {
                return Err(ShellError::runtime(format!(
                    "User catalog profile requires description: {name}"
                )));
            }
            assert_single_line_safe(&description, &format!("profile {name} description"))?;

            let read_list = |field: &str, prev_list: &[String]| -> Result<Vec<String>, ShellError> {
                if let Some(incoming_val) = raw_obj.get(field) {
                    let arr = incoming_val.as_array().ok_or_else(|| {
                        ShellError::runtime(format!(
                            "User catalog profile {field} must be an array: {name}"
                        ))
                    })?;
                    let mut validated = Vec::with_capacity(arr.len());
                    for item in arr {
                        let s = item.as_str().ok_or_else(|| {
                            ShellError::runtime(format!("Invalid identifier: {item}"))
                        })?;
                        validated.push(validate_id(s)?);
                    }
                    if replaced.contains(field) {
                        Ok(dedup_preserve(validated))
                    } else {
                        Ok(dedup_preserve(prev_list.iter().cloned().chain(validated)))
                    }
                } else {
                    Ok(prev_list.to_vec())
                }
            };

            let empty_vec: Vec<String> = Vec::new();
            let extends = read_list("extends", prev.as_ref().map(|p| p.extends.as_slice()).unwrap_or(&empty_vec))?;
            let skills = read_list("skills", prev.as_ref().map(|p| p.skills.as_slice()).unwrap_or(&empty_vec))?;
            let agents = read_list("agents", prev.as_ref().map(|p| p.agents.as_slice()).unwrap_or(&empty_vec))?;
            let plugins = read_list("plugins", prev.as_ref().map(|p| p.plugins.as_slice()).unwrap_or(&empty_vec))?;

            merged.profiles.insert(
                name.clone(),
                ProfileSpec {
                    description,
                    extends,
                    skills,
                    agents,
                    plugins,
                },
            );
            if prev.is_some() {
                meta.extended_profiles.insert(name.clone());
            } else {
                meta.custom_profiles.insert(name.clone());
            }
        }
    }

    if let Some(g_val) = ov.get("global") {
        let g_obj = g_val
            .as_object()
            .ok_or_else(|| ShellError::runtime("User catalog global section must be an object"))?;
        let allowed_global = ["harnesses", "skills", "plugins", "tools"];
        if !g_obj.keys().all(|k| allowed_global.contains(&k.as_str())) {
            return Err(ShellError::runtime(
                "Invalid user catalog global fields (allowed: harnesses, skills, plugins, tools)",
            ));
        }
        if let Some(h_val) = g_obj.get("harnesses") {
            let arr = h_val.as_array().ok_or_else(|| {
                ShellError::runtime(
                    format!("Harnesses must be a non-empty array of: {}", ALL_HARNESSES.join(", ")),
                )
            })?;
            let raw_list: Result<Vec<String>, ShellError> = arr
                .iter()
                .map(|v| {
                    v.as_str().map(|s| s.to_string()).ok_or_else(|| {
                        ShellError::runtime(format!(
                            "Invalid harness '{v}'; expected one of: {}",
                                ALL_HARNESSES.join(", ")
                        ))
                    })
                })
                .collect();
            let normalized = normalize_harnesses(&raw_list?)?;
            if is_default_harnesses(Some(&normalized)) {
                merged.global.harnesses = None;
            } else {
                merged.global.harnesses = Some(normalized);
            }
        }
        if let Some(sk_val) = g_obj.get("skills") {
            let arr = sk_val
                .as_array()
                .ok_or_else(|| ShellError::runtime("User catalog global.skills must be an array"))?;
            let mut extra = Vec::new();
            for s in arr {
                let name = validate_id(
                    s.as_str()
                        .ok_or_else(|| ShellError::runtime(format!("Invalid identifier: {s}")))?,
                )?;
                let spec = merged.skills.get(&name).ok_or_else(|| {
                    ShellError::runtime(format!("Unknown global skill in user catalog: {name}"))
                })?;
                if spec.policy == "private" {
                    return Err(ShellError::runtime(format!(
                        "Private skill '{name}' cannot be installed in global.skills (private skills stay out of automatic discovery)"
                    )));
                }
                meta.global_skills.insert(name.clone());
                extra.push(name);
            }
            merged.global.skills = dedup_preserve(merged.global.skills.iter().cloned().chain(extra));
        }
        if let Some(pl_val) = g_obj.get("plugins") {
            let arr = pl_val
                .as_array()
                .ok_or_else(|| ShellError::runtime("User catalog global.plugins must be an array"))?;
            let mut extra = Vec::new();
            for p in arr {
                let name = validate_id(
                    p.as_str()
                        .ok_or_else(|| ShellError::runtime(format!("Invalid identifier: {p}")))?,
                )?;
                if !merged.plugins.contains_key(&name) {
                    return Err(ShellError::runtime(format!(
                        "Unknown global plugin in user catalog: {name}"
                    )));
                }
                extra.push(name);
            }
            merged.global.plugins =
                dedup_preserve(merged.global.plugins.iter().cloned().chain(extra));
        }
        if let Some(tools_val) = g_obj.get("tools") {
            let arr = tools_val
                .as_array()
                .ok_or_else(|| ShellError::runtime("User catalog global.tools must be an array"))?;
            let mut by_bin: Vec<[String; 2]> = merged.global.tools.clone();
            for t in arr {
                let pair = validate_global_tool_tuple(t, "user catalog global tool")?;
                if let Some(existing) = by_bin.iter_mut().find(|[b, _]| b == &pair[0]) {
                    *existing = pair;
                } else {
                    by_bin.push(pair);
                }
            }
            merged.global.tools = by_bin;
        }
    }

    for plugin_key in &merged.global.plugins {
        if !merged.plugins.contains_key(plugin_key) {
            return Err(ShellError::runtime(format!(
                "Unknown global plugin in catalog: {plugin_key}"
            )));
        }
    }
    for skill_name in &merged.global.skills {
        let spec = merged.skills.get(skill_name).ok_or_else(|| {
            ShellError::runtime(format!("Unknown global skill in catalog: {skill_name}"))
        })?;
        if spec.policy == "private" {
            return Err(ShellError::runtime(format!(
                "Private skill '{skill_name}' cannot be installed in global.skills (private skills stay out of automatic discovery)"
            )));
        }
    }
    for (name, spec) in &merged.specialists {
        for s in &spec.skills {
            if !merged.skills.contains_key(s) {
                return Err(ShellError::runtime(format!(
                    "Specialist {name} references unknown skill: {s}"
                )));
            }
        }
    }
    let profile_names: Vec<String> = merged.profiles.keys().cloned().collect();
    for name in profile_names {
        let expanded = expand(&merged, std::slice::from_ref(&name))?;
        for agent_name in &expanded.agents {
            for dep in &merged.specialists[agent_name].skills {
                if !expanded.skills.contains(dep) {
                    return Err(ShellError::runtime(format!(
                        "Profile {name} missing skill {dep} required by specialist {agent_name}"
                    )));
                }
            }
        }
    }

    merged.overlay = meta;
    Ok(merged)
}

pub fn read_catalog_overlay(root: &Path) -> Result<Option<Value>, ShellError> {
    read_json_or(root, CATALOG_OVERLAY_PATH, None)
}

pub fn load_catalog(root: &Path, base: &Catalog) -> Result<Catalog, ShellError> {
    let overlay = read_catalog_overlay(root)?;
    merge_catalog(base, overlay.as_ref())
}

fn empty_overlay_map() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("schema".to_string(), Value::from(1));
    m
}

fn prune_non_empty_bucket(bucket: Option<&Value>) -> Option<Value> {
    let obj = bucket?.as_object()?;
    let mut kept = Map::new();
    for (k, v) in obj {
        if let Some(inner) = v.as_object()
            && !inner.is_empty() {
                kept.insert(k.clone(), v.clone());
            }
    }
    if kept.is_empty() {
        None
    } else {
        Some(Value::Object(kept))
    }
}

fn prune_overlay(overlay: &Map<String, Value>) -> Option<Value> {
    let mut clean = empty_overlay_map();
    for bucket in ["skills", "plugins", "specialists", "profiles"] {
        if let Some(kept) = prune_non_empty_bucket(overlay.get(bucket)) {
            clean.insert(bucket.to_string(), kept);
        }
    }
    if let Some(g_obj) = overlay.get("global").and_then(|v| v.as_object()) {
        let mut g = Map::new();
        if let Some(h) = g_obj.get("harnesses").and_then(|v| v.as_array()) {
            let list: Vec<String> = h
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect();
            if !list.is_empty() && !is_default_harnesses(Some(&list)) {
                g.insert(
                    "harnesses".to_string(),
                    Value::Array(list.into_iter().map(Value::String).collect()),
                );
            }
        }
        for key in ["skills", "plugins", "tools"] {
            if let Some(arr) = g_obj.get(key).and_then(|v| v.as_array())
                && !arr.is_empty() {
                    g.insert(key.to_string(), Value::Array(arr.clone()));
                }
        }
        if !g.is_empty() {
            clean.insert("global".to_string(), Value::Object(g));
        }
    }
    if clean.len() > 1 {
        Some(Value::Object(clean))
    } else {
        None
    }
}

fn merge_list_val(
    existing: Option<&Value>,
    incoming: Option<&Value>,
    replace_list: bool,
    label: &str,
) -> Result<Option<Vec<String>>, ShellError> {
    let Some(inc_val) = incoming else {
        return Ok(existing.and_then(|v| v.as_array()).map(|a| {
            a.iter()
                .filter_map(|i| i.as_str().map(|s| s.to_string()))
                .collect()
        }));
    };
    let arr = inc_val
        .as_array()
        .ok_or_else(|| ShellError::runtime(format!("{label} must be an array of identifiers")))?;
    let mut validated = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| ShellError::runtime(format!("Invalid identifier: {item}")))?;
        validated.push(validate_id(s)?);
    }
    if replace_list {
        return Ok(Some(dedup_preserve(validated)));
    }
    let prev: Vec<String> = existing
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|i| i.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    Ok(Some(dedup_preserve(prev.into_iter().chain(validated))))
}

fn read_existing_replace_fields(prev: &Map<String, Value>, allowed: &[&str]) -> BTreeSet<String> {
    if let Some(arr) = prev.get("replaceFields").and_then(|v| v.as_array()) {
        return arr
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|s| allowed.contains(s))
            .map(|s| s.to_string())
            .collect();
    }
    if prev.get("replace").and_then(|v| v.as_bool()) == Some(true) {
        return allowed
            .iter()
            .filter(|f| prev.contains_key(**f))
            .map(|f| (*f).to_string())
            .collect();
    }
    BTreeSet::new()
}

fn merge_profile_record(
    name: &str,
    prev: &Map<String, Value>,
    patch: &Map<String, Value>,
) -> Result<Map<String, Value>, ShellError> {
    if patch.is_empty() {
        return Err(ShellError::runtime(format!(
            "Profile patch for '{name}' has no fields to update"
        )));
    }
    if !patch
        .keys()
        .all(|k| PROFILE_OVERLAY_FIELDS.contains(&k.as_str()))
    {
        return Err(ShellError::runtime(format!(
            "Invalid profile fields: {name}"
        )));
    }
    let existing_replaced = read_existing_replace_fields(prev, &PROFILE_LIST_FIELDS);
    let incoming_replaced =
        parse_replace_field_set(patch, &PROFILE_LIST_FIELDS, &format!("profile {name}"))?;
    if !patch.keys().any(|k| k != "replace" && k != "replaceFields") {
        return Err(ShellError::runtime(format!(
            "Profile patch for '{name}' has no fields to update"
        )));
    }

    let mut next = Map::new();
    if let Some(d) = patch.get("description") {
        if !d.is_string() {
            return Err(ShellError::runtime(format!(
                "Profile {name} description must be a string"
            )));
        }
        next.insert("description".to_string(), d.clone());
    } else if let Some(d) = prev.get("description") {
        next.insert("description".to_string(), d.clone());
    }

    let mut next_replace_fields = existing_replaced;
    for field in PROFILE_LIST_FIELDS {
        let is_replacing = incoming_replaced.contains(field);
        if is_replacing {
            next_replace_fields.insert(field.to_string());
        }
        if let Some(merged) = merge_list_val(
            prev.get(field),
            patch.get(field),
            is_replacing,
            &format!("Profile {name} {field}"),
        )? {
            next.insert(
                field.to_string(),
                Value::Array(merged.into_iter().map(Value::String).collect()),
            );
        }
    }
    if !next_replace_fields.is_empty() {
        next.insert(
            "replaceFields".to_string(),
            Value::Array(next_replace_fields.into_iter().map(Value::String).collect()),
        );
    }
    Ok(next)
}

fn merge_specialist_record(
    name: &str,
    built_in: Option<&PersonaSettings>,
    prev: &Map<String, Value>,
    patch: &Map<String, Value>,
) -> Result<Map<String, Value>, ShellError> {
    if patch.is_empty() {
        return Err(ShellError::runtime(format!(
            "Specialist patch for '{name}' has no fields to update"
        )));
    }
    if !patch
        .keys()
        .all(|k| SPECIALIST_OVERLAY_FIELDS.contains(&k.as_str()))
    {
        return Err(ShellError::runtime(format!(
            "Invalid specialist fields: {name}"
        )));
    }
    // Clearing settings of an unknown specialist would otherwise store nothing and look saved.
    if built_in.is_none() && prev.is_empty() && !patch.contains_key("description") {
        return Err(ShellError::runtime(format!(
            "Specialist {name} requires description"
        )));
    }
    let existing_replaced = read_existing_replace_fields(prev, &SPECIALIST_LIST_FIELDS);
    let incoming_replaced = parse_replace_field_set(
        patch,
        &SPECIALIST_LIST_FIELDS,
        &format!("specialist {name}"),
    )?;
    if !patch.keys().any(|k| k != "replace" && k != "replaceFields") {
        return Err(ShellError::runtime(format!(
            "Specialist patch for '{name}' has no fields to update"
        )));
    }

    let mut next = Map::new();
    if let Some(d) = patch.get("description") {
        if !d.is_string() {
            return Err(ShellError::runtime(format!(
                "Specialist {name} description must be a string"
            )));
        }
        next.insert("description".to_string(), d.clone());
    } else if let Some(d) = prev.get("description") {
        next.insert("description".to_string(), d.clone());
    }
    if let Some(b) = patch.get("body") {
        if !b.is_string() {
            return Err(ShellError::runtime(format!(
                "Specialist {name} body must be a string"
            )));
        }
        next.insert("body".to_string(), b.clone());
    } else if let Some(b) = prev.get("body") {
        next.insert("body".to_string(), b.clone());
    }

    next.extend(merge_setting_fields(
        prev,
        patch,
        built_in,
        &format!("Specialist {name}"),
    )?);

    let mut next_replace_fields = existing_replaced;
    let is_replacing = incoming_replaced.contains("skills");
    if is_replacing {
        next_replace_fields.insert("skills".to_string());
    }
    if let Some(skills) = merge_list_val(
        prev.get("skills"),
        patch.get("skills"),
        is_replacing,
        &format!("Specialist {name} skills"),
    )? {
        next.insert(
            "skills".to_string(),
            Value::Array(skills.into_iter().map(Value::String).collect()),
        );
    }
    if !next_replace_fields.is_empty() {
        next.insert(
            "replaceFields".to_string(),
            Value::Array(next_replace_fields.into_iter().map(Value::String).collect()),
        );
    }
    Ok(next)
}

fn validate_overlay_envelope(existing: &Value) -> Result<(), ShellError> {
    let obj = existing.as_object().ok_or_else(|| {
        ShellError::runtime(
            "Existing ~/.agent-env/catalog.json is malformed; expected a JSON object with schema: 1",
        )
    })?;
    if obj.get("schema").and_then(|v| v.as_u64()) != Some(1) {
        return Err(ShellError::runtime(
            "Existing ~/.agent-env/catalog.json is malformed; expected a JSON object with schema: 1",
        ));
    }
    for bucket in ["skills", "plugins", "specialists", "profiles", "global"] {
        if let Some(v) = obj.get(bucket)
            && !v.is_object() {
                return Err(ShellError::runtime(format!(
                    "Existing ~/.agent-env/catalog.json has invalid '{bucket}' section; expected an object"
                )));
            }
    }
    for bucket in ["skills", "plugins", "specialists", "profiles"] {
        if let Some(map) = obj.get(bucket).and_then(|v| v.as_object()) {
            for (k, v) in map {
                if !v.is_object() {
                    return Err(ShellError::runtime(format!(
                        "Existing ~/.agent-env/catalog.json has malformed {bucket}.{k}; expected an object"
                    )));
                }
            }
        }
    }
    if let Some(g) = obj.get("global").and_then(|v| v.as_object()) {
        for field in ["harnesses", "skills", "plugins"] {
            if let Some(v) = g.get(field)
                && !v.is_array() {
                    return Err(ShellError::runtime(format!(
                        "Existing ~/.agent-env/catalog.json global.{field} must be an array"
                    )));
                }
        }
        if let Some(tools) = g.get("tools") {
            let arr = tools.as_array().ok_or_else(|| {
                ShellError::runtime(
                    "Existing ~/.agent-env/catalog.json global.tools must be an array",
                )
            })?;
            for t in arr {
                let valid = t
                    .as_array()
                    .is_some_and(|pair| pair.len() == 2 && pair[0].is_string() && pair[1].is_string());
                if !valid {
                    return Err(ShellError::runtime(
                        "Existing ~/.agent-env/catalog.json has malformed global.tools entry; expected [binary, formula]",
                    ));
                }
            }
        }
    }
    Ok(())
}

pub struct MutateOverlayResult {
    pub overlay: Option<Value>,
    pub catalog: Catalog,
}

fn mutate_overlay<F>(
    root: &Path,
    base: &Catalog,
    updater: F,
    skip_cross_validation: bool,
) -> Result<MutateOverlayResult, ShellError>
where
    F: FnOnce(&mut Map<String, Value>) -> Result<(), ShellError>,
{
    with_lock(root, CATALOG_STATE_DIR, || {
        let existing = read_catalog_overlay(root)?;
        if let Some(ref ex) = existing {
            validate_overlay_envelope(ex)?;
        }
        let mut current = existing
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_else(empty_overlay_map);
        updater(&mut current)?;
        let next = prune_overlay(&current);
        let merged = if skip_cross_validation {
            base.clone()
        } else {
            merge_catalog(base, next.as_ref())?
        };
        if let Some(ref n) = next {
            private_json(root, CATALOG_OVERLAY_PATH, n)?;
        } else {
            replace(root, CATALOG_OVERLAY_PATH, &None, None)?;
        }
        Ok(MutateOverlayResult {
            overlay: next,
            catalog: merged,
        })
    })
}

pub fn upsert_profile(
    root: &Path,
    base: &Catalog,
    raw_name: &str,
    patch: &Value,
) -> Result<MutateOverlayResult, ShellError> {
    let name = validate_id(raw_name)?;
    let patch_obj = patch
        .as_object()
        .ok_or_else(|| ShellError::runtime("Invalid profile definition"))?;
    mutate_overlay(
        root,
        base,
        |overlay| {
            let profiles = overlay
                .entry("profiles".to_string())
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .unwrap();
            let prev = profiles
                .get(&name)
                .and_then(|v| v.as_object())
                .cloned()
                .unwrap_or_default();
            let merged = merge_profile_record(&name, &prev, patch_obj)?;
            profiles.insert(name.clone(), Value::Object(merged));
            Ok(())
        },
        false,
    )
}

pub fn upsert_specialist(
    root: &Path,
    base: &Catalog,
    raw_name: &str,
    patch: &Value,
) -> Result<MutateOverlayResult, ShellError> {
    let name = validate_id(raw_name)?;
    let patch_obj = patch
        .as_object()
        .ok_or_else(|| ShellError::runtime("Invalid specialist definition"))?;
    mutate_overlay(
        root,
        base,
        |overlay| {
            let specs = overlay
                .entry("specialists".to_string())
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .unwrap();
            let prev = specs
                .get(&name)
                .and_then(|v| v.as_object())
                .cloned()
                .unwrap_or_default();
            let built_in = base.specialists.get(&name).map(|s| &s.settings);
            let merged = merge_specialist_record(&name, built_in, &prev, patch_obj)?;
            specs.insert(name.clone(), Value::Object(merged));
            Ok(())
        },
        false,
    )
}

pub fn apply_catalog_patch(
    root: &Path,
    base: &Catalog,
    patch: &Value,
) -> Result<MutateOverlayResult, ShellError> {
    let patch_obj = patch
        .as_object()
        .filter(|o| o.get("schema").and_then(|v| v.as_u64()) == Some(1))
        .ok_or_else(|| {
            ShellError::runtime("Catalog patch must be a JSON object with schema: 1")
        })?;
    if !patch_obj
        .keys()
        .all(|k| OVERLAY_TOP_KEYS.contains(&k.as_str()))
    {
        return Err(ShellError::runtime(
            "Invalid catalog patch fields (allowed: schema, skills, plugins, specialists, profiles, global)",
        ));
    }
    if !patch_obj.keys().any(|k| k != "schema") {
        return Err(ShellError::runtime(
            "Catalog patch must include at least one section (skills, plugins, specialists, profiles, or global)",
        ));
    }

    mutate_overlay(
        root,
        base,
        |overlay| {
            if let Some(skills_val) = patch_obj.get("skills") {
                let entries = skills_val
                    .as_object()
                    .ok_or_else(|| ShellError::runtime("Catalog patch skills must be an object"))?;
                if entries.is_empty() {
                    return Err(ShellError::runtime(
                        "Catalog patch skills section has no entries to update",
                    ));
                }
                let bucket = overlay
                    .entry("skills".to_string())
                    .or_insert_with(|| Value::Object(Map::new()))
                    .as_object_mut()
                    .unwrap();
                for (name, spec) in entries {
                    validate_id(name)?;
                    let Some(spec_obj) = spec.as_object() else {
                        return Err(ShellError::runtime(format!(
                            "Skill patch for '{name}' has no fields to update"
                        )));
                    };
                    if spec_obj.is_empty() {
                        return Err(ShellError::runtime(format!(
                            "Skill patch for '{name}' has no fields to update"
                        )));
                    }
                    bucket.insert(name.clone(), spec.clone());
                }
            }

            if let Some(plugins_val) = patch_obj.get("plugins") {
                let entries = plugins_val
                    .as_object()
                    .ok_or_else(|| ShellError::runtime("Catalog patch plugins must be an object"))?;
                if entries.is_empty() {
                    return Err(ShellError::runtime(
                        "Catalog patch plugins section has no entries to update",
                    ));
                }
                let bucket = overlay
                    .entry("plugins".to_string())
                    .or_insert_with(|| Value::Object(Map::new()))
                    .as_object_mut()
                    .unwrap();
                for (name, spec) in entries {
                    validate_id(name)?;
                    let Some(spec_obj) = spec.as_object() else {
                        return Err(ShellError::runtime(format!(
                            "Plugin patch for '{name}' has no fields to update"
                        )));
                    };
                    if spec_obj.is_empty() {
                        return Err(ShellError::runtime(format!(
                            "Plugin patch for '{name}' has no fields to update"
                        )));
                    }
                    bucket.insert(name.clone(), spec.clone());
                }
            }

            if let Some(specs_val) = patch_obj.get("specialists") {
                let entries = specs_val.as_object().ok_or_else(|| {
                    ShellError::runtime("Catalog patch specialists must be an object")
                })?;
                if entries.is_empty() {
                    return Err(ShellError::runtime(
                        "Catalog patch specialists section has no entries to update",
                    ));
                }
                let bucket = overlay
                    .entry("specialists".to_string())
                    .or_insert_with(|| Value::Object(Map::new()))
                    .as_object_mut()
                    .unwrap();
                for (name, raw) in entries {
                    validate_id(name)?;
                    let raw_obj = raw
                        .as_object()
                        .ok_or_else(|| ShellError::runtime(format!("Invalid specialist patch: {name}")))?;
                    let prev = bucket
                        .get(name)
                        .and_then(|v| v.as_object())
                        .cloned()
                        .unwrap_or_default();
                    let built_in = base.specialists.get(name).map(|s| &s.settings);
                    let merged = merge_specialist_record(name, built_in, &prev, raw_obj)?;
                    bucket.insert(name.clone(), Value::Object(merged));
                }
            }

            if let Some(profs_val) = patch_obj.get("profiles") {
                let entries = profs_val.as_object().ok_or_else(|| {
                    ShellError::runtime("Catalog patch profiles must be an object")
                })?;
                if entries.is_empty() {
                    return Err(ShellError::runtime(
                        "Catalog patch profiles section has no entries to update",
                    ));
                }
                let bucket = overlay
                    .entry("profiles".to_string())
                    .or_insert_with(|| Value::Object(Map::new()))
                    .as_object_mut()
                    .unwrap();
                for (name, raw) in entries {
                    validate_id(name)?;
                    let raw_obj = raw
                        .as_object()
                        .ok_or_else(|| ShellError::runtime(format!("Invalid profile patch: {name}")))?;
                    let prev = bucket
                        .get(name)
                        .and_then(|v| v.as_object())
                        .cloned()
                        .unwrap_or_default();
                    let merged = merge_profile_record(name, &prev, raw_obj)?;
                    bucket.insert(name.clone(), Value::Object(merged));
                }
            }

            if let Some(g_val) = patch_obj.get("global") {
                let g_patch = g_val.as_object().ok_or_else(|| {
                    ShellError::runtime("Catalog patch global section must be an object")
                })?;
                if g_patch.is_empty() {
                    return Err(ShellError::runtime(
                        "Catalog patch global section has no fields to update",
                    ));
                }
                let allowed_g = ["harnesses", "skills", "plugins", "tools"];
                if !g_patch.keys().all(|k| allowed_g.contains(&k.as_str())) {
                    return Err(ShellError::runtime(
                        "Invalid catalog patch global fields (allowed: harnesses, skills, plugins, tools)",
                    ));
                }
                let g_bucket = overlay
                    .entry("global".to_string())
                    .or_insert_with(|| Value::Object(Map::new()))
                    .as_object_mut()
                    .unwrap();
                if let Some(h_val) = g_patch.get("harnesses") {
                    let arr = h_val.as_array().ok_or_else(|| {
                        ShellError::runtime(
                            format!("Harnesses must be a non-empty array of: {}", ALL_HARNESSES.join(", ")),
                        )
                    })?;
                    let raw_list: Result<Vec<String>, ShellError> = arr
                        .iter()
                        .map(|v| {
                            v.as_str().map(|s| s.to_string()).ok_or_else(|| {
                                ShellError::runtime(format!(
                                    "Invalid harness '{v}'; expected one of: {}",
                                ALL_HARNESSES.join(", ")
                                ))
                            })
                        })
                        .collect();
                    let normalized = normalize_harnesses(&raw_list?)?;
                    if is_default_harnesses(Some(&normalized)) {
                        g_bucket.remove("harnesses");
                    } else {
                        g_bucket.insert(
                            "harnesses".to_string(),
                            Value::Array(normalized.into_iter().map(Value::String).collect()),
                        );
                    }
                }
                if let Some(sk_val) = g_patch.get("skills") {
                    if !sk_val.as_array().is_some_and(|a| !a.is_empty()) {
                        return Err(ShellError::runtime(
                            "Catalog patch global.skills must be a non-empty array",
                        ));
                    }
                    if let Some(merged) = merge_list_val(
                        g_bucket.get("skills"),
                        Some(sk_val),
                        false,
                        "Catalog patch global.skills",
                    )? {
                        g_bucket.insert(
                            "skills".to_string(),
                            Value::Array(merged.into_iter().map(Value::String).collect()),
                        );
                    }
                }
                if let Some(pl_val) = g_patch.get("plugins") {
                    if !pl_val.as_array().is_some_and(|a| !a.is_empty()) {
                        return Err(ShellError::runtime(
                            "Catalog patch global.plugins must be a non-empty array",
                        ));
                    }
                    if let Some(merged) = merge_list_val(
                        g_bucket.get("plugins"),
                        Some(pl_val),
                        false,
                        "Catalog patch global.plugins",
                    )? {
                        g_bucket.insert(
                            "plugins".to_string(),
                            Value::Array(merged.into_iter().map(Value::String).collect()),
                        );
                    }
                }
                if let Some(tools_val) = g_patch.get("tools") {
                    let arr = tools_val.as_array().filter(|a| !a.is_empty()).ok_or_else(|| {
                        ShellError::runtime("Catalog patch global.tools must be a non-empty array")
                    })?;
                    let mut by_bin: Vec<[String; 2]> = g_bucket
                        .get("tools")
                        .and_then(|v| v.as_array())
                        .map(|existing| {
                            existing
                                .iter()
                                .filter_map(|t| {
                                    let p = t.as_array()?;
                                    Some([p.first()?.as_str()?.to_string(), p.get(1)?.as_str()?.to_string()])
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    for t in arr {
                        let pair = validate_global_tool_tuple(t, "global tool entry")?;
                        if let Some(ex) = by_bin.iter_mut().find(|[b, _]| b == &pair[0]) {
                            *ex = pair;
                        } else {
                            by_bin.push(pair);
                        }
                    }
                    g_bucket.insert(
                        "tools".to_string(),
                        Value::Array(
                            by_bin
                                .into_iter()
                                .map(|[b, f]| Value::Array(vec![Value::String(b), Value::String(f)]))
                                .collect(),
                        ),
                    );
                }
            }
            Ok(())
        },
        false,
    )
}

pub fn set_global_harnesses(
    root: &Path,
    base: &Catalog,
    harnesses: &[String],
) -> Result<MutateOverlayResult, ShellError> {
    let normalized = normalize_harnesses(harnesses)?;
    mutate_overlay(
        root,
        base,
        |overlay| {
            let g = overlay
                .entry("global".to_string())
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .unwrap();
            if is_default_harnesses(Some(&normalized)) {
                g.remove("harnesses");
            } else {
                g.insert(
                    "harnesses".to_string(),
                    Value::Array(normalized.into_iter().map(Value::String).collect()),
                );
            }
            Ok(())
        },
        false,
    )
}

fn declare_global_skill(overlay: &mut Map<String, Value>, name: &str) -> Result<(), ShellError> {
    let g = overlay
        .entry("global".to_string())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .unwrap();
    let incoming = Value::Array(vec![Value::String(name.to_string())]);
    if let Some(merged) = merge_list_val(g.get("skills"), Some(&incoming), false, "global.skills")? {
        g.insert(
            "skills".to_string(),
            Value::Array(merged.into_iter().map(Value::String).collect()),
        );
    }
    Ok(())
}

fn put_skills(overlay: &mut Map<String, Value>, specs: &[Skill]) -> Result<(), ShellError> {
    let bucket = overlay
        .entry("skills".to_string())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .unwrap();
    for spec in specs {
        let val = serde_json::to_value(spec)
            .map_err(|e| ShellError::runtime(format!("Failed to serialize skill: {e}")))?;
        bucket.insert(spec.name.clone(), val);
    }
    Ok(())
}

pub fn upsert_global_skill(
    root: &Path,
    base: &Catalog,
    spec: &Skill,
) -> Result<MutateOverlayResult, ShellError> {
    validate_skill(spec)?;
    if spec.policy == "private" {
        return Err(ShellError::runtime(format!(
            "Private skill '{}' cannot be installed in global.skills (private skills stay out of automatic discovery)",
            spec.name
        )));
    }
    mutate_overlay(
        root,
        base,
        |overlay| {
            put_skills(overlay, std::slice::from_ref(spec))?;
            declare_global_skill(overlay, &spec.name)
        },
        false,
    )
}

/// Install a skill that is already in the active catalog for every repository on this machine.
pub fn add_global_catalog_skill(
    root: &Path,
    base: &Catalog,
    raw_name: &str,
) -> Result<MutateOverlayResult, ShellError> {
    let name = validate_id(raw_name)?;
    mutate_overlay(root, base, |overlay| declare_global_skill(overlay, &name), false)
}

/// The catalog that `replace_overlay_skills` would produce, without saving it.
pub fn preview_overlay_skills(
    root: &Path,
    base: &Catalog,
    specs: &[Skill],
) -> Result<Catalog, ShellError> {
    let mut overlay = read_catalog_overlay(root)?
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_else(empty_overlay_map);
    put_skills(&mut overlay, specs)?;
    merge_catalog(base, prune_overlay(&overlay).as_ref())
}

/// Replace skill definitions that the overlay already holds.
pub fn replace_overlay_skills(
    root: &Path,
    base: &Catalog,
    specs: &[Skill],
) -> Result<MutateOverlayResult, ShellError> {
    for spec in specs {
        validate_skill(spec)?;
    }
    mutate_overlay(root, base, |overlay| put_skills(overlay, specs), false)
}

pub fn upsert_global_plugin(
    root: &Path,
    base: &Catalog,
    raw_name: &str,
    spec: &NativePlugin,
) -> Result<MutateOverlayResult, ShellError> {
    let name = validate_id(raw_name)?;
    validate_plugin(spec)?;
    let spec_val = serde_json::to_value(spec)
        .map_err(|e| ShellError::runtime(format!("Failed to serialize plugin: {e}")))?;
    mutate_overlay(
        root,
        base,
        |overlay| {
            overlay
                .entry("plugins".to_string())
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .unwrap()
                .insert(name.clone(), spec_val);
            let g = overlay
                .entry("global".to_string())
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .unwrap();
            let incoming = Value::Array(vec![Value::String(name.clone())]);
            if let Some(merged) =
                merge_list_val(g.get("plugins"), Some(&incoming), false, "global.plugins")?
            {
                g.insert(
                    "plugins".to_string(),
                    Value::Array(merged.into_iter().map(Value::String).collect()),
                );
            }
            Ok(())
        },
        false,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogRemoveKind {
    Profile,
    Specialist,
    Skill,
    Plugin,
    GlobalSkill,
    GlobalPlugin,
    GlobalTool,
}

impl CatalogRemoveKind {
    fn label(&self) -> &'static str {
        match self {
            Self::Profile => "profile",
            Self::Specialist => "specialist",
            Self::Skill => "skill",
            Self::Plugin => "plugin",
            Self::GlobalSkill => "global-skill",
            Self::GlobalPlugin => "global-plugin",
            Self::GlobalTool => "global-tool",
        }
    }
}

pub fn remove_catalog_entry(
    root: &Path,
    base: &Catalog,
    kind: CatalogRemoveKind,
    raw_name: &str,
    force: bool,
) -> Result<MutateOverlayResult, ShellError> {
    let name = validate_id(raw_name)?;
    mutate_overlay(
        root,
        base,
        |overlay| match kind {
            CatalogRemoveKind::GlobalSkill => {
                let list = overlay
                    .get("global")
                    .and_then(|g| g.get("skills"))
                    .and_then(|s| s.as_array())
                    .cloned()
                    .unwrap_or_default();
                if !list.iter().any(|v| v.as_str() == Some(name.as_str())) {
                    return Err(ShellError::runtime(format!(
                        "No custom global skill '{name}' found in ~/.agent-env/catalog.json (built-in global skills are not removed)"
                    )));
                }
                let next: Vec<Value> = list
                    .into_iter()
                    .filter(|v| v.as_str() != Some(name.as_str()))
                    .collect();
                overlay
                    .get_mut("global")
                    .and_then(|g| g.as_object_mut())
                    .unwrap()
                    .insert("skills".to_string(), Value::Array(next));
                Ok(())
            }
            CatalogRemoveKind::GlobalPlugin => {
                let list = overlay
                    .get("global")
                    .and_then(|g| g.get("plugins"))
                    .and_then(|s| s.as_array())
                    .cloned()
                    .unwrap_or_default();
                if !list.iter().any(|v| v.as_str() == Some(name.as_str())) {
                    return Err(ShellError::runtime(format!(
                        "No custom global plugin '{name}' found in ~/.agent-env/catalog.json (built-in global plugins are not removed)"
                    )));
                }
                let next: Vec<Value> = list
                    .into_iter()
                    .filter(|v| v.as_str() != Some(name.as_str()))
                    .collect();
                overlay
                    .get_mut("global")
                    .and_then(|g| g.as_object_mut())
                    .unwrap()
                    .insert("plugins".to_string(), Value::Array(next));
                Ok(())
            }
            CatalogRemoveKind::GlobalTool => {
                let list = overlay
                    .get("global")
                    .and_then(|g| g.get("tools"))
                    .and_then(|s| s.as_array())
                    .cloned()
                    .unwrap_or_default();
                if !list.iter().any(|t| {
                    t.as_array()
                        .and_then(|a| a.first())
                        .and_then(|v| v.as_str())
                        == Some(name.as_str())
                }) {
                    return Err(ShellError::runtime(format!(
                        "No custom global tool '{name}' found in ~/.agent-env/catalog.json (built-in global tools are not removed)"
                    )));
                }
                let next: Vec<Value> = list
                    .into_iter()
                    .filter(|t| {
                        t.as_array()
                            .and_then(|a| a.first())
                            .and_then(|v| v.as_str())
                            != Some(name.as_str())
                    })
                    .collect();
                overlay
                    .get_mut("global")
                    .and_then(|g| g.as_object_mut())
                    .unwrap()
                    .insert("tools".to_string(), Value::Array(next));
                Ok(())
            }
            _ => {
                let bucket = match kind {
                    CatalogRemoveKind::Profile => "profiles",
                    CatalogRemoveKind::Specialist => "specialists",
                    CatalogRemoveKind::Plugin => "plugins",
                    CatalogRemoveKind::Skill => "skills",
                    _ => unreachable!(),
                };
                let map = overlay.get_mut(bucket).and_then(|v| v.as_object_mut());
                let Some(m) = map else {
                    return Err(ShellError::runtime(format!(
                        "No custom {} '{name}' found in ~/.agent-env/catalog.json (built-in entries are not removed)",
                        kind.label()
                    )));
                };
                if m.remove(&name).is_none() {
                    return Err(ShellError::runtime(format!(
                        "No custom {} '{name}' found in ~/.agent-env/catalog.json (built-in entries are not removed)",
                        kind.label()
                    )));
                }
                Ok(())
            }
        },
        force,
    )
}

pub fn build_creation_prompt(
    kind: &str,
    merged: &Catalog,
    name_hint: Option<&str>,
) -> Result<String, ShellError> {
    let safe_hint = match name_hint {
        Some(h) => Some(validate_id(h)?),
        None => None,
    };
    let profiles = merged.profiles.keys().cloned().collect::<Vec<_>>().join(", ");
    let specialists = merged.specialists.keys().cloned().collect::<Vec<_>>().join(", ");
    let skills = merged.skills.keys().cloned().collect::<Vec<_>>().join(", ");
    let plugins = merged.plugins.keys().cloned().collect::<Vec<_>>().join(", ");

    let mut header = vec![
        format!("# AgentEnv Guided Creation Prompt ({kind})"),
        String::new(),
        "You are helping the user add or enrich their local AgentEnv catalog (~/.agent-env/catalog.json) without rebuilding AgentEnv.".to_string(),
        "Do NOT hand-edit ~/.agent-env/catalog.json directly. Interview the user briefly, draft the JSON, get their confirmation, and pipe it into the AgentEnv CLI command below.".to_string(),
        String::new(),
        "## Live catalog inventory".to_string(),
        format!("- Profiles: {profiles}"),
        format!("- Specialists (personas): {specialists}"),
        format!("- Skills: {skills}"),
    ];
    if !plugins.is_empty() {
        header.push(format!("- Plugins: {plugins}"));
    }
    header.push(String::new());

    if kind == "profile" {
        let target = safe_hint.as_deref().unwrap_or("<profile-name>");
        header.extend([
            "## Questions to ask the user".to_string(),
            "1. Profile name (lowercase kebab-case, e.g. `my-saas`), or an existing profile name to enrich (e.g. `rust-backend`).".to_string(),
            "2. One-line description (optional when enriching an existing profile).".to_string(),
            "3. Existing profiles to inherit via `extends` (e.g. `rust-backend`, `svelte`, `supabase`).".to_string(),
            "4. Additional skills from the live list above (every skill required by an included specialist must be present directly or via `extends`).".to_string(),
            "5. Specialists (personas) from the live list above.".to_string(),
            "6. Optional catalog plugins from the live list above.".to_string(),
            String::new(),
            "## Apply via CLI (flags or stdin JSON)".to_string(),
            "```sh".to_string(),
            format!("agent-env profile create {target} --stdin <<'EOF'"),
            "{".to_string(),
            "  \"description\": \"One-line summary (omit to keep existing when enriching)\",".to_string(),
            "  \"extends\": [\"rust-backend\"],".to_string(),
            "  \"skills\": [],".to_string(),
            "  \"agents\": [],".to_string(),
            "  \"plugins\": []".to_string(),
            "}".to_string(),
            "EOF".to_string(),
            "```".to_string(),
            format!("Or directly with flags: `agent-env profile create {target} --description \"...\" --extends rust-backend --skills a,b --agents c --plugins p`"),
            "Add `--replace` (or `\"replaceFields\": [\"skills\"]` in JSON) to replace specific lists instead of merging additively.".to_string(),
            "Note: If the profile needs a brand-new skill or specialist too, run `agent-env catalog create` instead to create them together in one atomic step.".to_string(),
        ]);
        return Ok(header.join("\n"));
    }

    if kind == "specialist" {
        let target = safe_hint.as_deref().unwrap_or("<specialist-name>");
        header.extend([
            "## Questions to ask the user".to_string(),
            "1. Specialist / persona name (lowercase kebab-case, e.g. `billing-reviewer`), or an existing specialist name to enrich.".to_string(),
            "2. One-line role description (when should the coordinator delegate to this persona?).".to_string(),
            "3. Required skills from the live list above (or note if a new skill is needed first).".to_string(),
            "4. Operating instructions (`body`): domain invariants, review checklist, boundaries, and verification expectations.".to_string(),
            "5. Optional, only if they ask for it: `model`, `tools` and `disallowedTools`, each keyed by agent (`claude`, `codex`, `antigravity`, `cursor`, `copilot`) with that agent's own names. Codex and Cursor accept `model` only; `disallowedTools` is Claude Code only. Leave them out to inherit the session's model and tools.".to_string(),
            String::new(),
            "## Apply via CLI (flags or stdin JSON)".to_string(),
            "```sh".to_string(),
            format!("agent-env persona create {target} --stdin <<'EOF'"),
            "{".to_string(),
            "  \"description\": \"Owns domain reviews and verification for ...\",".to_string(),
            "  \"skills\": [\"backend-engineering\"],".to_string(),
            "  \"body\": \"Focused operating instructions for this persona.\"".to_string(),
            "}".to_string(),
            "EOF".to_string(),
            "```".to_string(),
            format!("Or directly with flags: `agent-env persona create {target} --description \"...\" --skills a,b --body \"...\"` (alias: `agent-env specialist create`). Settings flags: `--model claude=sonnet`, `--tools claude=Read,Grep`, `--disallowed-tools claude=Edit,Write`; `--model claude=` clears one."),
            "Add `--replace` to replace the skills list instead of merging additively (omit `--body` for an empty body).".to_string(),
            "Note: To create a brand-new skill + specialist + profile in one atomic command, run `agent-env catalog create`.".to_string(),
        ]);
        return Ok(header.join("\n"));
    }

    header.extend([
        "## Questions to ask the user".to_string(),
        "1. What capability, persona (specialist), or stack profile do they want to add or enrich?".to_string(),
        "2. If adding a custom skill: name, invocation policy (`auto`, `manual`, or `private`), and either inline `SKILL.md` instructions (with YAML frontmatter `name:`) or a pinned GitHub source (`repo`, 40-char `revision`, `path`).".to_string(),
        "3. If adding or enriching a specialist (persona): name, role description, required `skills`, focused `body` instructions, and optionally per-agent `model`, `tools` or `disallowedTools`.".to_string(),
        "4. If adding or enriching a profile: name, description, `extends` (from live profiles), `skills`, and `agents`.".to_string(),
        String::new(),
        "## Apply via CLI (single atomic validated write)".to_string(),
        "```sh".to_string(),
        "agent-env catalog create --stdin <<'EOF'".to_string(),
        "{".to_string(),
        "  \"schema\": 1,".to_string(),
        "  \"skills\": {".to_string(),
        "    \"my-skill\": {".to_string(),
        "      \"policy\": \"auto\",".to_string(),
        "      \"files\": {".to_string(),
        "        \"SKILL.md\": \"---\\nname: my-skill\\ndescription: Short summary\\n---\\nInstructions here.\\n\"".to_string(),
        "      }".to_string(),
        "    }".to_string(),
        "  },".to_string(),
        "  \"specialists\": {".to_string(),
        "    \"my-persona\": {".to_string(),
        "      \"description\": \"Owns ...\",".to_string(),
        "      \"skills\": [\"my-skill\"],".to_string(),
        "      \"body\": \"Focused instructions.\"".to_string(),
        "    }".to_string(),
        "  },".to_string(),
        "  \"profiles\": {".to_string(),
        "    \"my-profile\": {".to_string(),
        "      \"description\": \"Custom stack profile\",".to_string(),
        "      \"extends\": [\"rust-backend\"],".to_string(),
        "      \"skills\": [\"my-skill\"],".to_string(),
        "      \"agents\": [\"my-persona\"]".to_string(),
        "    }".to_string(),
        "  }".to_string(),
        "}".to_string(),
        "EOF".to_string(),
        "```".to_string(),
        "Omit any top-level section (`skills`, `specialists`, `profiles`, `global`) you do not need. For existing profiles or specialists, lists are merged additively unless `\"replaceFields\"` or `\"replace\": true` is specified.".to_string(),
    ]);
    Ok(header.join("\n"))
}

// Keep BTreeMap import used cleanly if needed in tests
#[allow(dead_code)]
fn _keep(_: BTreeMap<String, String>) {}
