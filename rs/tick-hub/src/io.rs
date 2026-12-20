//! Strict JSON/YAML loading and canonical serialization for [`TickConfig`].

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;

use indexmap::IndexMap;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use crate::cadence::INTERNAL_STATE_PREFIX;
use crate::model::{AfterEdge, Emit, EmitKind, Gate, GateWhen, HealthCheck, Reminder, TickConfig};
use crate::text::{is_whitespace, string_repr, trim};

/// Configuration parse or serialization failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TickConfigError(pub String);

impl fmt::Display for TickConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Error for TickConfigError {}

/// Format-neutral value tree that retains duplicate-key information while Serde is visiting a
/// document. `YAML` enables YAML-only key rules such as rejecting merge keys.
enum StrictValue<const YAML: bool> {
    Null,
    Bool(bool),
    I64(i64),
    U64(u64),
    F64(f64),
    String(String),
    Sequence(Vec<Self>),
    Mapping(IndexMap<String, Self>),
}

impl<'de, const YAML: bool> Deserialize<'de> for StrictValue<YAML> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        StrictValueSeed::<YAML>(0).deserialize(deserializer)
    }
}

struct StrictValueSeed<const YAML: bool>(usize);

impl<'de, const YAML: bool> DeserializeSeed<'de> for StrictValueSeed<YAML> {
    type Value = StrictValue<YAML>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        if YAML {
            return deserializer.deserialize_any(StrictValueVisitor::<YAML>(self.0));
        }
        // A generic serde visitor sees arbitrary-precision numbers as private
        // maps. Read the JSON lexeme instead, without treating real user keys
        // as serde metadata or losing duplicate-key detection.
        let raw = <&serde_json::value::RawValue>::deserialize(deserializer)?;
        let text = raw.get();
        let first = text.as_bytes()[0];
        if matches!(first, b'[' | b'{') && self.0 >= 127 {
            return Err(de::Error::custom("recursion limit exceeded"));
        }
        if first == b'-' || first.is_ascii_digit() {
            if !text.contains(['.', 'e', 'E']) && text != "-0" {
                if let Ok(value) = text.parse::<i64>() {
                    return Ok(StrictValue::I64(value));
                }
                if let Ok(value) = text.parse::<u64>() {
                    return Ok(StrictValue::U64(value));
                }
            }
            let value = text.parse::<f64>().map_err(de::Error::custom)?;
            if !value.is_finite() {
                return Err(de::Error::custom("non-finite numbers are not allowed"));
            }
            return Ok(StrictValue::F64(value));
        }
        let mut parser = serde_json::Deserializer::from_str(text);
        parser
            .deserialize_any(StrictValueVisitor::<YAML>(self.0))
            .map_err(de::Error::custom)
    }
}

struct StrictValueVisitor<const YAML: bool>(usize);

impl<'de, const YAML: bool> Visitor<'de> for StrictValueVisitor<YAML> {
    type Value = StrictValue<YAML>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON or YAML value")
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(StrictValue::Null)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(StrictValue::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(StrictValue::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(StrictValue::I64(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(StrictValue::U64(value))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if value.is_finite() {
            Ok(StrictValue::F64(value))
        } else {
            Err(E::custom("non-finite numbers are not allowed"))
        }
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(StrictValue::String(value.to_string()))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(StrictValue::String(value))
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(value) = sequence.next_element_seed(StrictValueSeed::<YAML>(self.0 + 1))? {
            values.push(value);
        }
        Ok(StrictValue::Sequence(values))
    }

    fn visit_map<A>(self, mut mapping: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut values = IndexMap::new();
        loop {
            let key = if YAML {
                match mapping.next_key::<StrictValue<YAML>>()? {
                    Some(StrictValue::String(key)) => key,
                    None => break,
                    _ => {
                        return Err(<A::Error as de::Error>::custom(
                            "mapping keys must be strings",
                        ))
                    }
                }
            } else {
                let Some(key) = mapping.next_key::<String>()? else {
                    break;
                };
                key
            };
            if key == "<<" {
                return Err(<A::Error as de::Error>::custom(
                    "reserved mapping key '<<' is not allowed",
                ));
            }
            if values.contains_key(&key) {
                let kind = if YAML { "mapping" } else { "object" };
                return Err(<A::Error as de::Error>::custom(format!(
                    "duplicate {kind} key {}",
                    string_repr(&key)
                )));
            }
            let value = mapping.next_value_seed(StrictValueSeed::<YAML>(self.0 + 1))?;
            values.insert(key, value);
        }
        Ok(StrictValue::Mapping(values))
    }
}

fn strict_value_to_json<const YAML: bool>(value: StrictValue<YAML>) -> Result<Value, String> {
    match value {
        StrictValue::Null => Ok(Value::Null),
        StrictValue::Bool(value) => Ok(Value::Bool(value)),
        StrictValue::I64(value) => Ok(Value::Number(value.into())),
        StrictValue::U64(value) => Ok(Value::Number(value.into())),
        StrictValue::F64(value) => serde_json::Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| "non-finite numbers are not allowed".to_string()),
        StrictValue::String(value) => Ok(Value::String(value)),
        StrictValue::Sequence(values) => values
            .into_iter()
            .map(strict_value_to_json)
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        StrictValue::Mapping(values) => {
            let mut object = Map::new();
            for (key, value) in values {
                object.insert(key, strict_value_to_json(value)?);
            }
            Ok(Value::Object(object))
        }
    }
}

fn as_obj<'a>(value: &'a Value, where_: &str) -> Result<&'a Map<String, Value>, TickConfigError> {
    value.as_object().ok_or_else(|| {
        TickConfigError(format!(
            "{where_}: expected an object, got {}",
            value_type(value)
        ))
    })
}

fn reject_unknown(
    object: &Map<String, Value>,
    allowed: &[&str],
    where_: &str,
) -> Result<(), TickConfigError> {
    let unknown = object
        .keys()
        .filter(|key| !allowed.contains(&key.as_str()))
        .cloned()
        .collect::<BTreeSet<_>>();
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(TickConfigError(format!(
            "{where_}: unknown field(s): {}",
            unknown.into_iter().collect::<Vec<_>>().join(", ")
        )))
    }
}

fn req_str(
    object: &Map<String, Value>,
    key: &str,
    where_: &str,
) -> Result<String, TickConfigError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| TickConfigError(format!("{where_}: field '{key}' must be a string")))
}

fn opt_str(
    object: &Map<String, Value>,
    key: &str,
    default: &str,
    where_: &str,
) -> Result<String, TickConfigError> {
    match object.get(key) {
        None => Ok(default.to_string()),
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(TickConfigError(format!(
            "{where_}: field '{key}' must be a string"
        ))),
    }
}

fn opt_int(
    object: &Map<String, Value>,
    key: &str,
    default: i64,
    where_: &str,
) -> Result<i64, TickConfigError> {
    match object.get(key) {
        None => Ok(default),
        Some(value) => value
            .as_i64()
            .ok_or_else(|| TickConfigError(format!("{where_}: field '{key}' must be an integer"))),
    }
}

fn opt_nonnegative_int(
    object: &Map<String, Value>,
    key: &str,
    default: i64,
    where_: &str,
) -> Result<i64, TickConfigError> {
    let value = opt_int(object, key, default, where_)?;
    if value < 0 {
        return Err(TickConfigError(format!(
            "{where_}: field '{key}' must be non-negative"
        )));
    }
    Ok(value)
}

fn opt_bool(
    object: &Map<String, Value>,
    key: &str,
    default: bool,
    where_: &str,
) -> Result<bool, TickConfigError> {
    match object.get(key) {
        None => Ok(default),
        Some(value) => value
            .as_bool()
            .ok_or_else(|| TickConfigError(format!("{where_}: field '{key}' must be a boolean"))),
    }
}

fn opt_str_list(
    object: &Map<String, Value>,
    key: &str,
    where_: &str,
) -> Result<Vec<String>, TickConfigError> {
    let Some(value) = object.get(key) else {
        return Ok(Vec::new());
    };
    let array = value.as_array().ok_or_else(|| {
        TickConfigError(format!("{where_}: field '{key}' must be a list of strings"))
    })?;
    let mut out = Vec::with_capacity(array.len());
    for item in array {
        let Some(item) = item.as_str() else {
            return Err(TickConfigError(format!(
                "{where_}: field '{key}' must contain only strings"
            )));
        };
        out.push(item.to_string());
    }
    Ok(out)
}

fn opt_fields(
    object: &Map<String, Value>,
    key: &str,
    where_: &str,
) -> Result<IndexMap<String, String>, TickConfigError> {
    let Some(value) = object.get(key) else {
        return Ok(IndexMap::new());
    };
    let fields = as_obj(value, &format!("{where_}.{key}"))?;
    let mut out = IndexMap::new();
    for (name, value) in fields {
        let Some(value) = value.as_str() else {
            return Err(TickConfigError(format!(
                "{where_}.{key}.{name}: must be a string"
            )));
        };
        out.insert(name.clone(), value.to_string());
    }
    Ok(out)
}

fn gate_from(value: Option<&Value>, where_: &str) -> Result<Option<Gate>, TickConfigError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let object = as_obj(value, where_)?;
    reject_unknown(
        object,
        &[
            "cmd",
            "when",
            "capture",
            "timeout_secs",
            "parallel",
            "relay",
        ],
        where_,
    )?;
    let when_name = opt_str(object, "when", "success", where_)?;
    let when = GateWhen::from_value(&when_name).ok_or_else(|| {
        TickConfigError(format!(
            "{where_}.when: unknown value {} (allowed: ['success', 'failure', 'nonempty', 'always'])",
            string_repr(&when_name)
        ))
    })?;
    // A non-positive bound would terminate the command before it could produce anything,
    // which reads as a gate that always times out. Refuse it rather than accept a value that
    // can only ever yield NO-SIGNAL.
    let timeout_secs = match object.get("timeout_secs") {
        Some(value) if !value.is_null() => {
            let secs = opt_nonnegative_int(object, "timeout_secs", 0, where_)?;
            if secs <= 0 {
                return Err(TickConfigError(format!(
                    "{where_}: 'timeout_secs' ({secs}) must be greater than 0"
                )));
            }
            Some(secs)
        }
        _ => None,
    };
    let capture = opt_bool(object, "capture", false, where_)?;
    let relay = opt_bool(object, "relay", false, where_)?;
    if relay && capture {
        return Err(TickConfigError(format!(
            "{where_}: 'relay' and 'capture' cannot both be true"
        )));
    }
    Ok(Some(Gate {
        cmd: req_str(object, "cmd", where_)?,
        when,
        capture,
        parallel: opt_bool(object, "parallel", false, where_)?,
        timeout_secs,
        relay,
    }))
}

fn emit_from(value: &Value, where_: &str) -> Result<Emit, TickConfigError> {
    let object = as_obj(value, where_)?;
    reject_unknown(object, &["kind", "title", "skill", "fields"], where_)?;
    let kind_name = opt_str(object, "kind", "action", where_)?;
    let kind = EmitKind::from_value(&kind_name).ok_or_else(|| {
        TickConfigError(format!(
            "{where_}.kind: unknown value {} (allowed: ['action', 'note'])",
            string_repr(&kind_name)
        ))
    })?;
    let emit = Emit {
        kind,
        title: opt_str(object, "title", "", where_)?,
        skill: opt_str(object, "skill", "", where_)?,
        fields: opt_fields(object, "fields", where_)?,
    };
    if emit.kind == EmitKind::Action && trim(&emit.skill).is_empty() {
        return Err(TickConfigError(format!(
            "{where_}: an ACTION emit requires a non-empty 'skill'"
        )));
    }
    Ok(emit)
}

fn opt_positive_or_none(
    object: &Map<String, Value>,
    key: &str,
    where_: &str,
) -> Result<Option<i64>, TickConfigError> {
    match object.get(key) {
        Some(value) if !value.is_null() => {
            let parsed = opt_int(object, key, 0, where_)?;
            if parsed <= 0 {
                return Err(TickConfigError(format!(
                    "{where_}: field '{key}' must be positive"
                )));
            }
            Ok(Some(parsed))
        }
        _ => Ok(None),
    }
}

fn after_from(value: Option<&Value>, where_: &str) -> Result<Vec<AfterEdge>, TickConfigError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let Some(items) = value.as_array() else {
        return Err(TickConfigError(format!(
            "{where_}: field 'after' must be a list of edge objects"
        )));
    };
    let mut out = Vec::with_capacity(items.len());
    for (index, entry) in items.iter().enumerate() {
        let edge_where = format!("{where_}.after[{index}]");
        let object = as_obj(entry, &edge_where)?;
        reject_unknown(object, &["name", "require_success"], &edge_where)?;
        let name = req_str(object, "name", &edge_where)?;
        if trim(&name).is_empty()
            || name.contains('=')
            || name.chars().any(is_whitespace)
            || name.starts_with(INTERNAL_STATE_PREFIX)
        {
            return Err(TickConfigError(format!(
                "{edge_where}: field 'name' must not contain whitespace or '=' (it is a fired-state key)"
            )));
        }
        out.push(AfterEdge {
            name,
            require_success: opt_bool(object, "require_success", false, &edge_where)?,
        });
    }
    Ok(out)
}

fn reminder_from(value: &Value, where_: &str) -> Result<Reminder, TickConfigError> {
    let object = as_obj(value, where_)?;
    reject_unknown(
        object,
        &[
            "name",
            "emit",
            "cadence_secs",
            "cadence_offset_secs",
            "cadence_window_secs",
            "requires_flags",
            "depends_on",
            "gate",
            "max_duration_secs",
            "after",
        ],
        where_,
    )?;
    let gate = gate_from(object.get("gate"), &format!("{where_}.gate"))?;
    let emit = match object.get("emit").filter(|value| !value.is_null()) {
        Some(value) => emit_from(value, &format!("{where_}.emit"))?,
        None if gate.as_ref().is_some_and(|gate| gate.relay) => Emit::note(""),
        None => {
            return Err(TickConfigError(format!(
                "{where_}: field 'emit' is required"
            )));
        }
    };
    let name = req_str(object, "name", where_)?;
    if trim(&name).is_empty() {
        return Err(TickConfigError(format!(
            "{where_}: field 'name' must be non-empty"
        )));
    }
    if name.contains('=') || name.chars().any(is_whitespace) {
        return Err(TickConfigError(format!(
            "{where_}: field 'name' must not contain whitespace or '=' (it is a fired-state key)"
        )));
    }
    if name.starts_with(INTERNAL_STATE_PREFIX) {
        return Err(TickConfigError(format!(
            "{where_}: field 'name' must not start with reserved internal-state prefix {INTERNAL_STATE_PREFIX:?}"
        )));
    }
    let cadence_secs = opt_nonnegative_int(object, "cadence_secs", 0, where_)?;
    // Refuse a phase that cannot mean what it says rather than silently normalising it, and
    // keep every message identical to the Python edition's so the two stay one contract.
    let cadence_offset_secs = match object.get("cadence_offset_secs") {
        Some(value) if !value.is_null() => {
            let offset = opt_nonnegative_int(object, "cadence_offset_secs", 0, where_)?;
            if cadence_secs <= 0 {
                return Err(TickConfigError(format!(
                    "{where_}: 'cadence_offset_secs' requires a positive 'cadence_secs'; \
                     an every-tick reminder is always due and cannot be phased"
                )));
            }
            if offset >= cadence_secs {
                return Err(TickConfigError(format!(
                    "{where_}: 'cadence_offset_secs' ({offset}) must be less than \
                     'cadence_secs' ({cadence_secs}); a larger offset names the same instants \
                     as offset % cadence and hides which tick the author meant"
                )));
            }
            Some(offset)
        }
        _ => None,
    };
    let cadence_window_secs = match object.get("cadence_window_secs") {
        Some(value) if !value.is_null() => {
            let window = opt_nonnegative_int(object, "cadence_window_secs", 0, where_)?;
            if cadence_offset_secs.is_none() {
                return Err(TickConfigError(format!(
                    "{where_}: 'cadence_window_secs' requires 'cadence_offset_secs'; \
                     a window only means anything relative to a phase"
                )));
            }
            if window <= 0 || window > cadence_secs {
                return Err(TickConfigError(format!(
                    "{where_}: 'cadence_window_secs' ({window}) must be greater than 0 and at \
                     most 'cadence_secs' ({cadence_secs})"
                )));
            }
            Some(window)
        }
        _ => None,
    };
    Ok(Reminder {
        name,
        emit,
        cadence_secs,
        requires_flags: opt_str_list(object, "requires_flags", where_)?,
        gate,
        depends_on: opt_str_list(object, "depends_on", where_)?,
        cadence_offset_secs,
        cadence_window_secs,
        max_duration_secs: opt_positive_or_none(object, "max_duration_secs", where_)?,
        after: after_from(object.get("after"), where_)?,
    })
}

fn validate_dependencies(reminders: &[Reminder]) -> Result<(), TickConfigError> {
    let by_name: BTreeMap<&str, &Reminder> = reminders
        .iter()
        .map(|reminder| (reminder.name.as_str(), reminder))
        .collect();
    for reminder in reminders {
        let mut unique = BTreeSet::new();
        for dependency in &reminder.depends_on {
            if trim(dependency).is_empty()
                || dependency.contains('=')
                || dependency.chars().any(is_whitespace)
            {
                return Err(TickConfigError(format!(
                    "<root>: reminder {:?} has invalid depends_on name {:?}",
                    reminder.name, dependency
                )));
            }
            if !unique.insert(dependency.as_str()) {
                return Err(TickConfigError(format!(
                    "<root>: reminder {:?} has duplicate depends_on entries",
                    reminder.name
                )));
            }
            if dependency == &reminder.name {
                return Err(TickConfigError(format!(
                    "<root>: reminder {:?} cannot depend on itself",
                    reminder.name
                )));
            }
            if !by_name.contains_key(dependency.as_str()) {
                return Err(TickConfigError(format!(
                    "<root>: reminder {:?} depends on unknown reminder {:?}",
                    reminder.name, dependency
                )));
            }
        }
    }

    fn visit<'a>(
        name: &'a str,
        by_name: &BTreeMap<&'a str, &'a Reminder>,
        visiting: &mut BTreeSet<&'a str>,
        visited: &mut BTreeSet<&'a str>,
        path: &mut Vec<&'a str>,
    ) -> Result<(), TickConfigError> {
        if visited.contains(name) {
            return Ok(());
        }
        if !visiting.insert(name) {
            path.push(name);
            return Err(TickConfigError(format!(
                "<root>: reminder dependency cycle: {}",
                path.join(" -> ")
            )));
        }
        path.push(name);
        for dependency in &by_name[name].depends_on {
            visit(dependency, by_name, visiting, visited, path)?;
        }
        path.pop();
        visiting.remove(name);
        visited.insert(name);
        Ok(())
    }

    let mut visiting = BTreeSet::new();
    let mut visited = BTreeSet::new();
    for reminder in reminders {
        visit(
            &reminder.name,
            &by_name,
            &mut visiting,
            &mut visited,
            &mut Vec::new(),
        )?;
    }

    for reminder in reminders {
        let mut unique = BTreeSet::new();
        for edge in &reminder.after {
            if !unique.insert(edge.name.as_str()) {
                return Err(TickConfigError(format!(
                    "<root>: reminder {:?} has duplicate after entries",
                    reminder.name
                )));
            }
            if edge.name == reminder.name {
                return Err(TickConfigError(format!(
                    "<root>: reminder {:?} cannot run after itself",
                    reminder.name
                )));
            }
            if !by_name.contains_key(edge.name.as_str()) {
                return Err(TickConfigError(format!(
                    "<root>: reminder {:?} runs after unknown reminder {:?}",
                    reminder.name, edge.name
                )));
            }
        }
    }

    fn visit_after<'a>(
        name: &'a str,
        by_name: &BTreeMap<&'a str, &'a Reminder>,
        visiting: &mut BTreeSet<&'a str>,
        visited: &mut BTreeSet<&'a str>,
        path: &mut Vec<&'a str>,
    ) -> Result<(), TickConfigError> {
        if visited.contains(name) {
            return Ok(());
        }
        if !visiting.insert(name) {
            path.push(name);
            return Err(TickConfigError(format!(
                "<root>: reminder after cycle: {}",
                path.join(" -> ")
            )));
        }
        path.push(name);
        for edge in &by_name[name].after {
            visit_after(&edge.name, by_name, visiting, visited, path)?;
        }
        path.pop();
        visiting.remove(name);
        visited.insert(name);
        Ok(())
    }

    let mut visiting = BTreeSet::new();
    let mut visited = BTreeSet::new();
    for reminder in reminders {
        visit_after(
            &reminder.name,
            &by_name,
            &mut visiting,
            &mut visited,
            &mut Vec::new(),
        )?;
    }
    Ok(())
}

fn health_from(value: &Value, where_: &str) -> Result<HealthCheck, TickConfigError> {
    let object = as_obj(value, where_)?;
    reject_unknown(
        object,
        &["name", "glob", "threshold_secs", "detail"],
        where_,
    )?;
    let name = req_str(object, "name", where_)?;
    if trim(&name).is_empty() {
        return Err(TickConfigError(format!(
            "{where_}: field 'name' must be non-empty"
        )));
    }
    let glob = req_str(object, "glob", where_)?;
    if trim(&glob).is_empty() {
        return Err(TickConfigError(format!(
            "{where_}: field 'glob' must be non-empty"
        )));
    }
    Ok(HealthCheck {
        name,
        glob,
        threshold_secs: opt_nonnegative_int(object, "threshold_secs", 0, where_)?,
        detail: opt_str(object, "detail", "", where_)?,
    })
}

// The common health-check catalog (#3332), mirrored with the Python
// edition. Expansion happens in the loader, so cadence, deadlines,
// ordering, no-result handling, and fired-state stay in tick-hub.
// Every wrapper exits 0 to fire, 1 when healthy, and 75 when it
// couldn't check; the engine renders 75 as NO_RESULT before `when`.

const CATALOG_EXTERNAL: &str = r#"
import subprocess, sys
mode, argv = sys.argv[1], sys.argv[2:]
try:
    run = subprocess.run(argv, capture_output=True, text=True, errors="replace")
except OSError as error:
    print(f"summary=could-not-check: {error}")
    raise SystemExit(75)
lines = [line.strip() for line in (run.stdout + run.stderr).splitlines() if line.strip()]
detail = " ".join((lines[0] if lines else "no output").split())[:240]
print(f"exit={run.returncode}\ndetail={detail}")
if run.returncode == 0:
    raise SystemExit(1)
# Only documented verdict exits fire. A broken dependency, usage error,
# or missing tool is could-not-check, never a host violation.
fire = {"bridge": {1, 3}, "nonzero": {1}, "ready": {7, 22, 28}}[mode]
if run.returncode not in fire:
    print(f"summary=could-not-check: {argv[0]} exited {run.returncode}: {detail}")
    raise SystemExit(75)
raise SystemExit(0)
"#;
const CATALOG_BTRFS: &str = r#"
import re, subprocess, sys
mount, warn = sys.argv[1], int(sys.argv[2])
try:
    out = subprocess.run(["btrfs", "filesystem", "usage", "-b", mount],
                         capture_output=True, text=True, errors="replace")
except OSError as error:
    print(f"summary=could-not-check: {error}")
    raise SystemExit(75)
found = re.search(r"^Metadata,[^:]+: Size:(\d+), Used:(\d+)", out.stdout, re.M)
free = re.search(r"Free \(estimated\):\s+(\d+)", out.stdout)
if out.returncode or not found or not int(found.group(1)):
    print("summary=could-not-check: btrfs usage gave no metadata row")
    raise SystemExit(75)
size, used = int(found.group(1)), int(found.group(2))
pct = used * 100.0 / size
print(f"metadata_pct={pct:.1f}")
print(f"metadata_used_gib={used / 2**30:.1f}")
print(f"free_gib={int(free.group(1)) / 2**30:.1f}" if free else "free_gib=unknown")
raise SystemExit(0 if pct >= warn else 1)
"#;
const CATALOG_EDEN: &str = r#"
import sys
maximum = int(sys.argv[1])
try:
    mounts = open("/proc/mounts", encoding="utf-8", errors="replace").read()
except OSError as error:
    print(f"summary=could-not-check: {error}")
    raise SystemExit(75)
points = [p[1] for line in mounts.splitlines()
          if len(p := line.split()) > 2 and p[2] == "fuse.edenfs"]
print(f"checkouts={len(points)}")
print("mounts=" + (",".join(points[:8]) or "none"))
raise SystemExit(0 if len(points) > maximum else 1)
"#;
const CATALOG_DISK: &str = r#"
import json, subprocess, sys
requested = [sys.argv[i + 1].split("=", 1)[0] for i, a in enumerate(sys.argv) if a == "--team"]
try:
    run = subprocess.run([sys.executable, *sys.argv[1:]], capture_output=True, text=True, errors="replace")
    if run.returncode:
        raise ValueError(f"checker exited {run.returncode}")
    report = json.loads(run.stdout)
    if not isinstance(report, dict) or not isinstance(report.get("teams"), list):
        raise ValueError("report has no teams list")
    teams = report["teams"]
    seen = []
    gaps = []
    for team in teams:
        if not isinstance(team, dict) or not isinstance(team.get("team"), str) \
                or not isinstance(team.get("gaps"), list) \
                or not all(isinstance(g, str) for g in team["gaps"]):
            raise ValueError("a team row has no name or gaps list")
        seen.append(team["team"])
        gaps += [(team["team"], gap) for gap in team["gaps"]]
    if sorted(seen) != sorted(requested):
        raise ValueError(f"report covers {seen}, not the requested {requested}")
    host = report["gaps"]
    if not isinstance(host, list) or not all(isinstance(g, str) for g in host):
        raise ValueError("host gaps aren't a list of strings")
    gaps += [("host", gap) for gap in host]
except Exception as error:
    print(f"summary=could-not-check: {error}")
    raise SystemExit(75)
print(f"teams={len(teams)}")
print(f"gaps={len(gaps)}")
print("detail=" + " ".join(("; ".join(f"{t}: {g}" for t, g in gaps[:4]) or "compliant").split())[:300])
raise SystemExit(0 if gaps else 1)
"#;

const CATALOG_DISK_FREE: &str = r#"
import shutil, sys
name, path, action_gb, pressure_gb, error_gb, min_free_pct, skill = (
    sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4]),
    int(sys.argv[5]), int(sys.argv[6]), sys.argv[7],
)
try:
    usage = shutil.disk_usage(path)
except OSError as error:
    print(f"summary=could-not-check: {error}")
    raise SystemExit(75)
if usage.total <= 0:
    print("summary=could-not-check: filesystem reports zero total bytes")
    raise SystemExit(75)
gib = 1024 ** 3
free_gb = usage.free / gib
total_gb = usage.total / gib
free_pct = usage.free * 100.0 / usage.total
used_pct = usage.used * 100.0 / usage.total
below_error = free_gb < error_gb
below_pressure = pressure_gb > 0 and free_gb < pressure_gb
below_action = free_gb < action_gb
below_pct = min_free_pct > 0 and free_pct < min_free_pct
breached = below_error or below_pressure or below_action or below_pct
status = "stale" if breached else "ok"
floors = [f"action_gb={action_gb}"]
if pressure_gb > 0:
    floors.append(f"pressure_gb={pressure_gb}")
floors.append(f"error_gb={error_gb}")
if min_free_pct > 0:
    floors.append(f"min_free_pct={min_free_pct}%")
safe_path = path.replace("\\", "\\\\").replace('"', '\\"')
detail = (
    f"free={free_gb:.1f}G free_bytes={usage.free} free_pct={free_pct:.1f}% "
    f"used_pct={used_pct:.1f}% total={total_gb:.1f}G path={safe_path} "
    + " ".join(floors)
)
print(f'HEALTH: {name} {status} age_secs=0 threshold_secs=0 detail="{detail}"')
if below_error:
    print(
        f"ERROR: {name}: only {free_gb:.1f}G ({free_pct:.1f}%) free on {path} "
        f"(below {error_gb}G error floor)"
    )
    print(
        f"ACTION: disk-pressure level=error free_gb={free_gb:.0f} free_bytes={usage.free} "
        f"free_pct={free_pct:.1f} used_pct={used_pct:.0f} total_gb={total_gb:.0f} "
        f'threshold_gb={error_gb} skill={skill} title="{free_gb:.1f}G free on {safe_path} '
        f'(below {error_gb}G error floor)"'
    )
elif below_pressure:
    print(
        f"ACTION: disk-pressure level=pressure free_gb={free_gb:.0f} free_bytes={usage.free} "
        f"free_pct={free_pct:.1f} used_pct={used_pct:.0f} total_gb={total_gb:.0f} "
        f'threshold_gb={pressure_gb} skill={skill} title="{free_gb:.1f}G free on {safe_path} '
        f'(below {pressure_gb}G pressure floor)"'
    )
elif below_action or below_pct:
    reason = (
        f"below {action_gb}G action floor"
        if below_action
        else f"below {min_free_pct}% free floor"
    )
    print(
        f"ACTION: disk-pressure level=action free_gb={free_gb:.0f} free_bytes={usage.free} "
        f"free_pct={free_pct:.1f} used_pct={used_pct:.0f} total_gb={total_gb:.0f} "
        f'threshold_gb={action_gb} skill={skill} title="{free_gb:.1f}G free ({free_pct:.1f}%) '
        f'on {safe_path} ({reason})"'
    )
raise SystemExit(0)
"#;

const CATALOG_GIT_HOOKS_DRIFT: &str = r#"
import hashlib, os, subprocess, sys
name, repo, git_ref, source_dir, hooks_dir = sys.argv[1:6]
hooks = sys.argv[6:]
if not hooks_dir:
    try:
        res = subprocess.run(
            ["git", "-C", repo, "rev-parse", "--git-path", "hooks"],
            capture_output=True, text=True, errors="replace",
        )
    except OSError as error:
        print(f"summary=could-not-check: {error}")
        raise SystemExit(75)
    if res.returncode != 0 or not res.stdout.strip():
        detail = (res.stderr or res.stdout or "rev-parse failed").strip().splitlines()[0][:200]
        print(f"summary=could-not-check: could not resolve hooks dir for {repo}: {detail}")
        raise SystemExit(75)
    raw = res.stdout.strip()
    hooks_dir = raw if os.path.isabs(raw) else os.path.join(repo, raw)
drifted = []
unknown = []
checked = 0
for hook in hooks:
    spec = f"{git_ref}:{source_dir.rstrip('/')}/{hook}"
    try:
        show = subprocess.run(
            ["git", "-C", repo, "show", spec],
            capture_output=True,
        )
    except OSError as error:
        print(f"summary=could-not-check: {error}")
        raise SystemExit(75)
    if show.returncode != 0:
        unknown.append(f"{hook} (could not read {spec})")
        continue
    landed = show.stdout
    installed_path = os.path.join(hooks_dir, hook)
    try:
        with open(installed_path, "rb") as fh:
            installed = fh.read()
    except OSError as error:
        drifted.append(f"{hook} (NOT INSTALLED at {installed_path}: {error.strerror or error})")
        continue
    checked += 1
    if hashlib.sha256(installed).hexdigest() != hashlib.sha256(landed).hexdigest():
        drifted.append(f"{hook} ({len(installed)}B installed vs {len(landed)}B landed)")
if drifted:
    joined = ", ".join(drifted)
    safe = joined.replace("\\", "\\\\").replace('"', '\\"')
    safe_ref = git_ref.replace("\\", "\\\\").replace('"', '\\"')
    print(f'HEALTH: {name} stale age_secs=0 threshold_secs=0 detail="DRIFT in {safe} against {safe_ref}"')
    print(
        f'ACTION: git-hooks-drift ref={git_ref} drifted={len(drifted)} '
        f'title="installed git hook(s) drifted from {safe_ref}: {safe}"'
    )
    raise SystemExit(0)
if unknown:
    joined = "; ".join(unknown)
    print(f"summary=could-not-check: could not compare hook baseline(s) against {git_ref}: {joined}")
    raise SystemExit(75)
safe_dir = hooks_dir.replace("\\", "\\\\").replace('"', '\\"')
safe_ref = git_ref.replace("\\", "\\\\").replace('"', '\\"')
print(f'HEALTH: {name} ok age_secs=0 threshold_secs=0 detail="installed == {safe_ref} for {checked} hook(s) in {safe_dir}"')
raise SystemExit(0)
"#;

const CATALOG_GIT_REF_SYNC: &str = r#"
import subprocess, sys, time
name, repo, local_ref, remote_ref, do_fetch, remote, max_behind, max_ahead, max_lag_hours, skill = (
    sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4],
    sys.argv[5] == "1", sys.argv[6], int(sys.argv[7]), int(sys.argv[8]),
    int(sys.argv[9]), sys.argv[10],
)
def run_git(*args):
    try:
        return subprocess.run(
            ["git", "-C", repo, *args],
            capture_output=True, text=True, errors="replace",
        )
    except OSError as error:
        print(f"summary=could-not-check: {error}")
        raise SystemExit(75)
if do_fetch:
    fetched = run_git("fetch", remote, "--quiet")
    if fetched.returncode != 0:
        detail = ((fetched.stderr or fetched.stdout).strip().splitlines() or ["fetch failed"])[0][:200]
        print(f"summary=could-not-check: git fetch {remote} failed: {detail}")
        raise SystemExit(75)
counts = run_git("rev-list", "--left-right", "--count", f"{local_ref}...{remote_ref}")
if counts.returncode != 0:
    detail = ((counts.stderr or counts.stdout).strip().splitlines() or ["rev-list failed"])[0][:200]
    print(f"summary=could-not-check: rev-list {local_ref}...{remote_ref} failed: {detail}")
    raise SystemExit(75)
parts = counts.stdout.strip().split()
if len(parts) != 2 or not parts[0].isdigit() or not parts[1].isdigit():
    print(f"summary=could-not-check: unparseable rev-list output {counts.stdout.strip()!r}")
    raise SystemExit(75)
ahead, behind = int(parts[0]), int(parts[1])
lag_secs = 0
if behind > 0:
    oldest = run_git("log", "--reverse", "--format=%ct", "-n", "1", f"{local_ref}..{remote_ref}")
    if oldest.returncode == 0 and oldest.stdout.strip().isdigit():
        lag_secs = max(0, int(time.time()) - int(oldest.stdout.strip()))
lag_hours = lag_secs / 3600.0
diverged = ahead > 0 and behind > 0
behind_exceeded = behind > max_behind and (max_lag_hours <= 0 or lag_hours >= max_lag_hours)
ahead_exceeded = max_ahead >= 0 and ahead > max_ahead
triggered = behind_exceeded or ahead_exceeded
status = "stale" if triggered else "ok"
threshold_secs = max_lag_hours * 3600 if max_lag_hours > 0 else 0
div_str = "true" if diverged else "false"
safe_local = local_ref.replace("\\", "\\\\").replace('"', '\\"')
safe_remote = remote_ref.replace("\\", "\\\\").replace('"', '\\"')
detail = (
    f"local={safe_local} remote={safe_remote} ahead={ahead} behind={behind} "
    f"lag_hours={lag_hours:.1f} diverged={div_str}"
)
print(f'HEALTH: {name} {status} age_secs={lag_secs} threshold_secs={threshold_secs} detail="{detail}"')
if triggered:
    reasons = []
    if behind_exceeded:
        if max_lag_hours > 0:
            reasons.append(f"{behind} behind {safe_remote} for {lag_hours:.1f}h (>= {max_lag_hours}h)")
        else:
            reasons.append(f"{behind} commit(s) behind {safe_remote}")
    if ahead_exceeded:
        reasons.append(f"{ahead} commit(s) ahead of {safe_remote}")
    if diverged:
        reasons.append("diverged")
    summary = "; ".join(reasons)
    print(
        f"ACTION: {skill} local_ref={local_ref} remote_ref={remote_ref} "
        f"ahead={ahead} behind={behind} lag_hours={lag_hours:.1f} diverged={div_str} "
        f'title="{safe_local} vs {safe_remote}: {summary}"'
    )
raise SystemExit(0)
"#;

const CATALOG_HOME_LITTER: &str = r##"
import json, os, sys
name, home_arg, allowlist_path, allowed_json, dot_prefixes_json, skill = sys.argv[1:7]
home_dir = os.path.expanduser(home_arg)
allowed = set(json.loads(allowed_json))
dot_prefixes = list(json.loads(dot_prefixes_json))
if allowlist_path:
    try:
        with open(allowlist_path, encoding="utf-8") as fh:
            for line in fh:
                entry = line.split('#', 1)[0].strip()
                if entry:
                    allowed.add(entry)
    except OSError as error:
        print(f"summary=could-not-check: could not read allowlist {allowlist_path}: {error}")
        raise SystemExit(75)
try:
    entries = sorted(os.listdir(home_dir))
except OSError as error:
    print(f"summary=could-not-check: could not list {home_dir}: {error}")
    raise SystemExit(75)
unexpected = []
for entry in entries:
    if entry.startswith("."):
        if any(entry.startswith(prefix) for prefix in dot_prefixes) and entry not in allowed:
            unexpected.append(entry)
        continue
    if entry not in allowed:
        unexpected.append(entry)
safe_home = home_dir.replace("\\", "\\\\").replace('"', '\\"')
if unexpected:
    preview = ", ".join(unexpected[:12])
    if len(unexpected) > 12:
        preview += f", ... (+{len(unexpected) - 12} more)"
    safe_preview = preview.replace("\\", "\\\\").replace('"', '\\"')
    detail = f"{len(unexpected)} unexpected top-level entries in {safe_home}: {safe_preview}"
    print(f'HEALTH: {name} stale age_secs=0 threshold_secs=0 detail="{detail}"')
    print(
        f'ACTION: {skill} count={len(unexpected)} entries="{safe_preview}" '
        f'title="{len(unexpected)} unexpected top-level entries in {safe_home}"'
    )
else:
    print(
        f'HEALTH: {name} ok age_secs=0 threshold_secs=0 '
        f'detail="0 unexpected top-level entries in {safe_home}"'
    )
raise SystemExit(0)
"##;

const CATALOG_RUST_TOOLCHAIN_AGE: &str = r##"
from datetime import date
import re, sys, urllib.request
try:
    import tomllib
except ModuleNotFoundError:
    tomllib = None
name, toolchain_file, max_lag_days, dist_url, skill = (
    sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4].rstrip('/'), sys.argv[5],
)
def parse_toml(text):
    if tomllib is not None:
        return tomllib.loads(text)
    raise RuntimeError("tomllib requires Python 3.11+")
def fetch_manifest(channel):
    url = f"{dist_url}/channel-rust-{channel}.toml"
    with urllib.request.urlopen(url, timeout=10) as resp:
        return parse_toml(resp.read().decode("utf-8"))
try:
    with open(toolchain_file, "r", encoding="utf-8") as fh:
        cfg = parse_toml(fh.read())
    pin = cfg["toolchain"]["channel"]
    if not isinstance(pin, str):
        raise ValueError("toolchain.channel must be a string")
    nightly = re.fullmatch(r"nightly-(\d{4}-\d{2}-\d{2})", pin)
    if nightly:
        pinned_date = date.fromisoformat(nightly.group(1))
    elif not re.fullmatch(r"\d+\.\d+\.\d+", pin):
        raise ValueError(f"expected an exact stable version or dated nightly, found {pin!r}")
    stable = fetch_manifest("stable")
    stable_ver = stable["pkg"]["rust"]["version"].split()[0]
    stable_date = date.fromisoformat(stable["date"])
    if not nightly:
        pinned_date = (
            stable_date
            if pin == stable_ver
            else date.fromisoformat(fetch_manifest(pin)["date"])
        )
    lag_days = max(0, (stable_date - pinned_date).days)
except Exception as error:
    print(f"summary=could-not-check: {error}")
    raise SystemExit(75)
stale = lag_days > max_lag_days
status = "stale" if stale else "ok"
age_secs = lag_days * 86400
threshold_secs = max_lag_days * 86400
detail = f"pin {pin}, stable {stable_ver}, release-date lag {lag_days} days"
print(f'HEALTH: {name} {status} age_secs={age_secs} threshold_secs={threshold_secs} detail="{detail}"')
if stale:
    print(
        f"ACTION: {skill} pin={pin} stable={stable_ver} lag_days={lag_days} "
        f'max_lag_days={max_lag_days} title="toolchain pin {pin} is {lag_days} days behind '
        f'stable {stable_ver} (threshold {max_lag_days}d)"'
    )
raise SystemExit(0)
"##;

const CATALOG_SYSTEMD_TIMER_HEALTH: &str = r##"
import glob, os, subprocess, sys, time
name, unit_dir, unit_glob, max_age_secs, require_present, check_exec, systemctl_bin, skill = (
    sys.argv[1], os.path.expanduser(sys.argv[2]), sys.argv[3],
    int(sys.argv[4]), sys.argv[5] == "1", sys.argv[6] == "1", sys.argv[7], sys.argv[8],
)
timers = sorted(glob.glob(os.path.join(unit_dir, unit_glob)))
if not timers:
    safe_dir = unit_dir.replace("\\", "\\\\").replace('"', '\\"')
    safe_glob = unit_glob.replace("\\", "\\\\").replace('"', '\\"')
    detail = f"no timer matching {safe_glob} in {safe_dir}"
    print(f'HEALTH: {name} missing age_secs=NA threshold_secs={max_age_secs} detail="{detail}"')
    if require_present:
        print(f"ERROR: {name}: {detail}")
        print(f'ACTION: {skill} status=missing timers=0 title="{detail}"')
    raise SystemExit(0)
problems = []
ages = []
now = int(time.time())
for timer_path in timers:
    timer_name = os.path.basename(timer_path)
    service_name = timer_name[:-len(".timer")] + ".service" if timer_name.endswith(".timer") else timer_name + ".service"
    try:
        active = subprocess.run(
            [systemctl_bin, "--user", "is-active", timer_name],
            capture_output=True, text=True, errors="replace",
        )
        show = subprocess.run(
            [systemctl_bin, "--user", "show", service_name, "--timestamp=unix",
             "-p", "Result", "-p", "ExecMainExitTimestamp"],
            capture_output=True, text=True, errors="replace",
        )
    except OSError as error:
        print(f"summary=could-not-check: {error}")
        raise SystemExit(75)
    if show.returncode != 0:
        err = ((show.stderr or show.stdout).strip().splitlines() or ["systemctl show failed"])[0][:200]
        print(f"summary=could-not-check: {err}")
        raise SystemExit(75)
    state = active.stdout.strip()
    if state != "active":
        problems.append(f"{timer_name} is {state or 'unknown'}")
    props = dict(line.split("=", 1) for line in show.stdout.splitlines() if "=" in line)
    stamp = props.get("ExecMainExitTimestamp", "").lstrip("@").strip()
    if stamp.isdigit() and int(stamp) > 0:
        ages.append(max(0, now - int(stamp)))
    else:
        problems.append(f"{service_name} has not finished a pass")
    result = props.get("Result", "success").strip()
    if result and result != "success":
        problems.append(f"{service_name} last result {result}")
    if check_exec:
        service_path = os.path.join(unit_dir, service_name)
        if os.path.isfile(service_path):
            try:
                with open(service_path, encoding="utf-8", errors="replace") as fh:
                    unit_text = fh.read()
            except OSError as error:
                problems.append(f"{service_name} unreadable ({error})")
                unit_text = ""
            exec_line = next((ln for ln in unit_text.splitlines() if ln.startswith("ExecStart=")), "")
            binary = exec_line[len("ExecStart="):].strip().lstrip("-+@!:").split(" ", 1)[0]
            if not binary or not os.path.exists(binary):
                problems.append(f"{service_name} runs missing binary {binary or '(none)'}")
age = max(ages) if ages else None
if age is not None and age > max_age_secs:
    problems.append(f"last pass {age}s ago (> {max_age_secs}s)")
status = "stale" if problems else "ok"
age_str = str(age) if age is not None else "NA"
detail = "; ".join(problems) if problems else f"{len(timers)} timer(s) active, last pass {age_str}s ago"
safe_detail = detail.replace("\\", "\\\\").replace('"', '\\"')
print(f'HEALTH: {name} {status} age_secs={age_str} threshold_secs={max_age_secs} detail="{safe_detail}"')
if problems:
    print(f"ERROR: {name}: {detail}")
    print(f'ACTION: {skill} status=stale timers={len(timers)} problems={len(problems)} title="{safe_detail}"')
raise SystemExit(0)
"##;

const CATALOG_STATUS_FILE_STALL: &str = r##"
import glob, json, os, re, subprocess, sys, time
name, manifest_path, glob_pat, threshold_secs, terminal_pat, exempt_cmd, skill = (
    sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4]),
    sys.argv[5], sys.argv[6], sys.argv[7],
)
try:
    terminal_re = re.compile(terminal_pat)
except re.error as error:
    print(f"summary=could-not-check: invalid terminal_regex: {error}")
    raise SystemExit(75)
entries = []
if manifest_path:
    try:
        with open(os.path.expanduser(manifest_path), encoding="utf-8") as fh:
            raw = json.load(fh)
        if not isinstance(raw, list):
            raise ValueError("manifest must be a JSON list")
        for idx, item in enumerate(raw):
            if not isinstance(item, dict) or not isinstance(item.get("path"), str):
                raise ValueError(f"manifest[{idx}] must be an object with string 'path'")
            path = os.path.expanduser(item["path"])
            label = item.get("label") or item.get("pr") or os.path.basename(path)
            slot = item.get("slot") or ""
            entries.append((str(label), path, str(slot)))
    except Exception as error:
        print(f"summary=could-not-check: cannot read manifest {manifest_path}: {error}")
        raise SystemExit(75)
if glob_pat:
    seen = {e[1] for e in entries}
    for path in sorted(glob.glob(os.path.expanduser(glob_pat))):
        if path not in seen:
            entries.append((os.path.basename(path), path, ""))
            seen.add(path)
now = int(time.time())
threshold_min = max(1, threshold_secs // 60)
stalled = fresh = terminal = missing = exempt = 0
for label, path, slot in entries:
    try:
        st = os.stat(path)
    except OSError:
        missing += 1
        print(f"NOTE: {name}: status file for {label} is missing: {path}")
        continue
    try:
        with open(path, "rb") as fh:
            fh.seek(0, os.SEEK_END)
            size = fh.tell()
            fh.seek(max(0, size - 4096))
            tail = fh.read().decode("utf-8", errors="replace").splitlines()
    except OSError:
        tail = []
    last = next((ln.strip() for ln in reversed(tail) if ln.strip()), "")
    if terminal_re.search(last):
        terminal += 1
        continue
    age = max(0, now - int(st.st_mtime))
    if age <= threshold_secs:
        fresh += 1
        continue
    if exempt_cmd:
        env = dict(os.environ)
        env["TICK_HUB_STALL_LABEL"] = label
        env["TICK_HUB_STALL_PATH"] = path
        env["TICK_HUB_STALL_SLOT"] = slot
        try:
            chk = subprocess.run(
                ["bash", "-c", exempt_cmd],
                capture_output=True, text=True, errors="replace",
                env=env, timeout=15,
            )
            if chk.returncode == 0:
                exempt += 1
                note = " ".join((chk.stdout or "").split())[:160] or "busy elsewhere"
                print(f"NOTE: {name}: {label} quiet {age // 60}min but exempt: {note}")
                continue
        except Exception:
            pass
    stalled += 1
    safe_label = label.replace("\\", "\\\\").replace('"', "'")
    safe_snippet = " ".join(last.replace("\\", "\\\\").replace('"', "'").split())[:160]
    safe_path = path.replace("\\", "\\\\").replace('"', '\\"')
    print(
        f'ACTION: {skill} label="{safe_label}" path="{safe_path}" age_min={age // 60} '
        f'threshold_min={threshold_min} title="Status file for {safe_label} quiet {age // 60}min '
        f'without terminal line: {safe_snippet}"'
    )
status = "stale" if stalled else "ok"
detail = (
    f"watched={len(entries)} stalled={stalled} fresh={fresh} "
    f"terminal={terminal} missing={missing} exempt={exempt}"
)
print(f'HEALTH: {name} {status} age_secs=0 threshold_secs={threshold_secs} detail="{detail}"')
raise SystemExit(0)
"##;

const CATALOG_GIT_SUBMODULE_PIN: &str = r##"
import os, subprocess, sys
name, repo, submodule, git_ref, skill = sys.argv[1:6]
try:
    ls = subprocess.run(
        ["git", "-C", repo, "ls-tree", git_ref, "--", submodule],
        capture_output=True, text=True, errors="replace",
    )
except OSError as error:
    print(f"summary=could-not-check: {error}")
    raise SystemExit(75)
if ls.returncode != 0:
    err = ((ls.stderr or ls.stdout).strip().splitlines() or ["ls-tree failed"])[0][:200]
    print(f"summary=could-not-check: git ls-tree failed: {err}")
    raise SystemExit(75)
parts = ls.stdout.strip().split()
if len(parts) < 3 or parts[0] != "160000":
    print(f"summary=could-not-check: {submodule} is not a gitlink at {git_ref} in {repo}")
    raise SystemExit(75)
pinned = parts[2]
sub_dir = os.path.join(repo, submodule)
have = ""
if os.path.isdir(sub_dir):
    try:
        rev = subprocess.run(
            ["git", "-C", sub_dir, "rev-parse", "HEAD"],
            capture_output=True, text=True, errors="replace",
        )
        if rev.returncode == 0:
            have = rev.stdout.strip()
    except OSError:
        have = ""
safe_sub = submodule.replace("\\", "\\\\").replace('"', '\\"')
safe_ref = git_ref.replace("\\", "\\\\").replace('"', '\\"')
if not have:
    detail = f"submodule {safe_sub} is not checked out (pinned {pinned[:12]} at {safe_ref})"
    print(f'HEALTH: {name} missing age_secs=0 threshold_secs=0 detail="{detail}"')
    print(
        f"ACTION: {skill} submodule={submodule} pinned={pinned} checkout=missing "
        f'title="{detail}"'
    )
elif have != pinned:
    detail = f"submodule {safe_sub} checkout {have[:12]} differs from {safe_ref} pin {pinned[:12]}"
    print(f'HEALTH: {name} stale age_secs=0 threshold_secs=0 detail="{detail}"')
    print(
        f"ACTION: {skill} submodule={submodule} pinned={pinned} checkout={have} "
        f'title="{detail}"'
    )
else:
    detail = f"submodule {safe_sub} checkout {have[:12]} matches {safe_ref} pin"
    print(f'HEALTH: {name} ok age_secs=0 threshold_secs=0 detail="{detail}"')
raise SystemExit(0)
"##;

const CATALOG_GIT_PACK_COUNT: &str = r##"
import glob, json, os, sys
name, glob_pat, repos_json, warn_packs, error_packs, skill = (
    sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4]), int(sys.argv[5]), sys.argv[6],
)
explicit_repos = [os.path.expanduser(p) for p in json.loads(repos_json)]
def pack_dir_for(path):
    for candidate in (os.path.join(path, ".git", "objects", "pack"), os.path.join(path, "objects", "pack")):
        if os.path.isdir(candidate):
            return candidate
    return None
targets = []
seen = set()
for repo in explicit_repos:
    pdir = pack_dir_for(repo)
    if pdir is None:
        print(f"summary=could-not-check: no git pack dir under {repo}")
        raise SystemExit(75)
    real = os.path.realpath(pdir)
    if real not in seen:
        seen.add(real)
        targets.append((os.path.basename(repo.rstrip("/")) or repo, pdir))
if glob_pat:
    for match in sorted(glob.glob(os.path.expanduser(glob_pat))):
        pdir = pack_dir_for(match)
        if pdir is None:
            continue
        real = os.path.realpath(pdir)
        if real not in seen:
            seen.add(real)
            targets.append((os.path.basename(match.rstrip("/")) or match, pdir))
results = []
for label, pdir in targets:
    try:
        count = sum(1 for entry in os.listdir(pdir) if entry.endswith(".pack"))
    except OSError as error:
        print(f"summary=could-not-check: cannot read {pdir}: {error}")
        raise SystemExit(75)
    results.append((count, label))
results.sort(key=lambda item: (-item[0], item[1]))
worst, worst_label = results[0] if results else (0, "none")
counts = " ".join(f"{label}={count}" for count, label in results) or "none"
status = "stale" if worst > error_packs else "ok"
detail = f"{counts} warn_packs={warn_packs} error_packs={error_packs}"
safe_detail = detail.replace("\\", "\\\\").replace('"', '\\"')
print(f'HEALTH: {name} {status} age_secs=0 threshold_secs=0 detail="{safe_detail}"')
if worst > error_packs:
    safe_label = worst_label.replace("\\", "\\\\").replace('"', '\\"')
    print(f"ERROR: {name}: {worst_label} has {worst} git packs (> {error_packs} error threshold)")
    print(
        f'ACTION: {skill} repo="{safe_label}" packs={worst} warn_packs={warn_packs} '
        f'error_packs={error_packs} title="{safe_label} has {worst} git packs (> {error_packs})"'
    )
elif worst > warn_packs:
    print(f"NOTE: {name}: {worst_label} has {worst} git packs (> {warn_packs} warn threshold)")
raise SystemExit(0)
"##;

const CATALOG_SYMLINK_DIR_SYNC: &str = r##"
import json, os, sys
name, src_dir, dst_dir, ignore_json, severity, skill = sys.argv[1:7]
src_dir = os.path.expanduser(src_dir)
dst_dir = os.path.expanduser(dst_dir)
ignored = set(json.loads(ignore_json))
if not os.path.isdir(src_dir):
    print(f"summary=could-not-check: source_dir is not a directory: {src_dir}")
    raise SystemExit(75)
if os.path.islink(dst_dir) or not os.path.isdir(dst_dir):
    print(f"summary=could-not-check: target_dir is not a real directory: {dst_dir}")
    raise SystemExit(75)
try:
    src_entries = sorted(os.listdir(src_dir))
    dst_entries = sorted(os.listdir(dst_dir))
except OSError as error:
    print(f"summary=could-not-check: {error}")
    raise SystemExit(75)
missing = []
for entry in src_entries:
    if entry in ignored:
        continue
    dest = os.path.join(dst_dir, entry)
    if not os.path.exists(dest) and not os.path.islink(dest):
        missing.append(entry)
dangling = []
for entry in dst_entries:
    if entry in ignored:
        continue
    dest = os.path.join(dst_dir, entry)
    if os.path.islink(dest) and not os.path.exists(dest):
        dangling.append(entry)
safe_dst = dst_dir.replace("\\", "\\\\").replace('"', '\\"')
if missing or dangling:
    parts = []
    if missing:
        parts.append("missing=[" + ", ".join(missing) + "]")
    if dangling:
        parts.append("dangling=[" + ", ".join(dangling) + "]")
    summary = " ".join(parts)
    safe_summary = summary.replace("\\", "\\\\").replace('"', '\\"')
    print(f'HEALTH: {name} stale age_secs=0 threshold_secs=0 detail="{safe_summary} in {safe_dst}"')
    if severity == "note":
        print(f"NOTE: {name}: {summary} in {dst_dir}")
    else:
        print(
            f"ACTION: {skill} missing={len(missing)} dangling={len(dangling)} "
            f'title="{safe_summary} in {safe_dst}"'
        )
else:
    print(f'HEALTH: {name} ok age_secs=0 threshold_secs=0 detail="0 missing, 0 dangling in {safe_dst}"')
raise SystemExit(0)
"##;

fn catalog_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn catalog_cmd(script: &str, args: &[String]) -> String {
    let script = format!(
        "try:\n{}\nexcept SystemExit:\n    raise\nexcept Exception as error:\n    print(f'summary=could-not-check: {{error}}')\n    raise SystemExit(75)\n",
        script.lines().map(|line| format!("    {line}")).collect::<Vec<_>>().join("\n"));
    let script = &script;
    let mut parts = vec!["python3".to_string(), "-c".into(), catalog_quote(script)];
    parts.extend(args.iter().map(|a| catalog_quote(a)));
    // Python is a declared dependency of the catalog, and a missing
    // one is could-not-check rather than a quiet 127.
    format!(
        "{}; rc=$?; case $rc in 0|1|75) exit $rc;; *) echo \"summary=could-not-check: catalog wrapper exited $rc\"; exit 75;; esac",
        parts.join(" ")
    )
}

fn catalog_str(
    object: &Map<String, Value>,
    key: &str,
    where_: &str,
    default: &str,
) -> Result<String, TickConfigError> {
    let value = opt_str(object, key, default, where_)?;
    if trim(&value).is_empty() {
        return Err(TickConfigError(format!(
            "{where_}: field '{key}' must be non-empty"
        )));
    }
    Ok(match value.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", std::env::var("HOME").unwrap_or_default()),
        None => value,
    })
}

fn check_from(value: &Value, where_: &str) -> Result<Reminder, TickConfigError> {
    let object = as_obj(value, where_)?;
    let use_ = catalog_str(object, "use", where_, "")?;
    let specs: &[(&str, &[&str], i64, i64)] = &[
        ("btrfs-metadata", &["mount", "warn_pct"], 3600, 30),
        (
            "disk-free",
            &[
                "path",
                "action_gb",
                "pressure_gb",
                "error_gb",
                "min_free_pct",
                "skill",
            ],
            1800,
            30,
        ),
        ("eden-checkouts", &["max"], 3600, 30),
        (
            "git-hooks-drift",
            &["repo", "ref", "source_dir", "hooks", "hooks_dir"],
            1800,
            30,
        ),
        (
            "git-ref-sync",
            &[
                "repo",
                "local_ref",
                "remote_ref",
                "fetch",
                "remote",
                "max_behind",
                "max_ahead",
                "max_lag_hours",
                "skill",
            ],
            3600,
            60,
        ),
        (
            "home-litter",
            &["home", "allowlist", "allowed", "dot_prefixes", "skill"],
            604800,
            30,
        ),
        (
            "rust-toolchain-age",
            &["toolchain_file", "max_lag_days", "dist_url", "skill"],
            604800,
            30,
        ),
        (
            "systemd-timer-health",
            &[
                "unit_glob",
                "unit_dir",
                "max_age_secs",
                "require_present",
                "check_exec_exists",
                "systemctl",
                "skill",
            ],
            1800,
            30,
        ),
        (
            "status-file-stall",
            &[
                "manifest",
                "glob",
                "threshold_secs",
                "terminal_regex",
                "exempt_cmd",
                "skill",
            ],
            900,
            60,
        ),
        (
            "git-submodule-pin",
            &["repo", "submodule", "ref", "skill"],
            1800,
            30,
        ),
        (
            "git-pack-count",
            &["glob", "repos", "warn_packs", "error_packs", "skill"],
            3600,
            30,
        ),
        (
            "symlink-dir-sync",
            &["source_dir", "target_dir", "ignore", "severity", "skill"],
            3600,
            30,
        ),
        (
            "bridge-health",
            &["registry", "bridge_state", "agentctl"],
            300,
            60,
        ),
        ("agent-watch", &["registry", "agentctl"], 900, 300),
        ("slot-orphans", &["project_root", "wrkslots"], 21600, 600),
        ("vibe-talk-ready", &["url"], 300, 30),
        (
            "disk-nested-images",
            &["checker", "teams", "top_coordinator"],
            21600,
            300,
        ),
    ];
    let Some((_, params, default_cadence, timeout)) = specs.iter().find(|(n, _, _, _)| *n == use_)
    else {
        let names = specs.iter().map(|(n, _, _, _)| *n).collect::<BTreeSet<_>>();
        return Err(TickConfigError(format!(
            "{where_}: unknown check {use_:?}; the catalog holds {}",
            names.into_iter().collect::<Vec<_>>().join(", ")
        )));
    };
    let mut allowed = vec!["use", "name", "cadence_secs"];
    allowed.extend_from_slice(params);
    reject_unknown(object, &allowed, where_)?;
    let name = opt_str(object, "name", &use_, where_)?;
    if trim(&name).is_empty()
        || name.contains('=')
        || name.chars().any(is_whitespace)
        || name.starts_with(INTERNAL_STATE_PREFIX)
    {
        return Err(TickConfigError(format!(
            "{where_}: field 'name' must not contain whitespace or '=' (it is a fired-state key)"
        )));
    }
    let cadence = opt_nonnegative_int(object, "cadence_secs", *default_cadence, where_)?;
    let mut relay = false;
    let mut emit_skill = "tick-hub".to_string();
    let (cmd, title) = match use_.as_str() {
        "disk-free" => {
            let path = catalog_str(object, "path", where_, "")?;
            let action_gb = opt_int(object, "action_gb", 250, where_)?;
            if action_gb <= 0 {
                return Err(TickConfigError(format!(
                    "{where_}: field 'action_gb' must be positive"
                )));
            }
            let error_gb = opt_int(object, "error_gb", 100, where_)?;
            if error_gb <= 0 || error_gb >= action_gb {
                return Err(TickConfigError(format!(
                    "{where_}: field 'error_gb' ({error_gb}) must be positive and less than 'action_gb' ({action_gb})"
                )));
            }
            let pressure_gb = match object.get("pressure_gb") {
                Some(value) if !value.is_null() => {
                    let value = opt_int(object, "pressure_gb", 0, where_)?;
                    if value <= error_gb || value >= action_gb {
                        return Err(TickConfigError(format!(
                            "{where_}: field 'pressure_gb' ({value}) must be between 'error_gb' ({error_gb}) and 'action_gb' ({action_gb})"
                        )));
                    }
                    value
                }
                _ => 0,
            };
            let min_free_pct = match object.get("min_free_pct") {
                Some(value) if !value.is_null() => {
                    let value = opt_int(object, "min_free_pct", 0, where_)?;
                    if !(1..=99).contains(&value) {
                        return Err(TickConfigError(format!(
                            "{where_}: field 'min_free_pct' must be between 1 and 99"
                        )));
                    }
                    value
                }
                _ => 0,
            };
            let skill = catalog_str(object, "skill", where_, "low-disk-space")?;
            if skill.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'skill' must not contain whitespace"
                )));
            }
            relay = true;
            emit_skill = skill.clone();
            (
                catalog_cmd(
                    CATALOG_DISK_FREE,
                    &[
                        name.clone(),
                        path,
                        action_gb.to_string(),
                        pressure_gb.to_string(),
                        error_gb.to_string(),
                        min_free_pct.to_string(),
                        skill,
                    ],
                ),
                String::new(),
            )
        }
        "git-hooks-drift" => {
            let repo = catalog_str(object, "repo", where_, "")?;
            let git_ref = catalog_str(object, "ref", where_, "origin/main")?;
            if git_ref.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'ref' must not contain whitespace"
                )));
            }
            let source_dir = catalog_str(object, "source_dir", where_, "scripts/git-hooks")?;
            let hooks = opt_str_list(object, "hooks", where_)?;
            if hooks.is_empty() {
                return Err(TickConfigError(format!(
                    "{where_}: field 'hooks' must name at least one hook file"
                )));
            }
            for hook in &hooks {
                if trim(hook).is_empty()
                    || hook.contains('/')
                    || hook.contains('\\')
                    || hook.chars().any(is_whitespace)
                {
                    return Err(TickConfigError(format!(
                        "{where_}: invalid hook name {hook:?}"
                    )));
                }
            }
            let hooks_dir = if object.get("hooks_dir").is_some_and(|v| !v.is_null()) {
                catalog_str(object, "hooks_dir", where_, "")?
            } else {
                String::new()
            };
            relay = true;
            let mut args = vec![name.clone(), repo, git_ref, source_dir, hooks_dir];
            args.extend(hooks);
            (catalog_cmd(CATALOG_GIT_HOOKS_DRIFT, &args), String::new())
        }
        "git-ref-sync" => {
            let repo = catalog_str(object, "repo", where_, "")?;
            let local_ref = catalog_str(object, "local_ref", where_, "")?;
            let remote_ref = catalog_str(object, "remote_ref", where_, "")?;
            if local_ref.chars().any(is_whitespace) || remote_ref.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: 'local_ref' and 'remote_ref' must not contain whitespace"
                )));
            }
            let fetch = opt_bool(object, "fetch", false, where_)?;
            let remote = catalog_str(object, "remote", where_, "origin")?;
            if remote.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'remote' must not contain whitespace"
                )));
            }
            let max_behind = opt_nonnegative_int(object, "max_behind", 0, where_)?;
            let max_ahead = match object.get("max_ahead") {
                Some(value) if !value.is_null() => {
                    opt_nonnegative_int(object, "max_ahead", 0, where_)?
                }
                _ => -1,
            };
            let max_lag_hours = match object.get("max_lag_hours") {
                Some(value) if !value.is_null() => {
                    let hours = opt_int(object, "max_lag_hours", 0, where_)?;
                    if hours <= 0 {
                        return Err(TickConfigError(format!(
                            "{where_}: field 'max_lag_hours' must be positive"
                        )));
                    }
                    hours
                }
                _ => 0,
            };
            let skill = catalog_str(object, "skill", where_, "git-ref-sync")?;
            if skill.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'skill' must not contain whitespace"
                )));
            }
            relay = true;
            emit_skill = skill.clone();
            (
                catalog_cmd(
                    CATALOG_GIT_REF_SYNC,
                    &[
                        name.clone(),
                        repo,
                        local_ref,
                        remote_ref,
                        if fetch { "1" } else { "0" }.into(),
                        remote,
                        max_behind.to_string(),
                        max_ahead.to_string(),
                        max_lag_hours.to_string(),
                        skill,
                    ],
                ),
                String::new(),
            )
        }
        "home-litter" => {
            let home = catalog_str(object, "home", where_, "~")?;
            let allowlist = if object.get("allowlist").is_some_and(|v| !v.is_null()) {
                catalog_str(object, "allowlist", where_, "")?
            } else {
                String::new()
            };
            let allowed = opt_str_list(object, "allowed", where_)?;
            if allowlist.is_empty() && allowed.is_empty() {
                return Err(TickConfigError(format!(
                    "{where_}: home-litter requires 'allowlist' and/or a non-empty 'allowed' list"
                )));
            }
            let dot_prefixes = opt_str_list(object, "dot_prefixes", where_)?;
            for prefix in &dot_prefixes {
                if !prefix.starts_with('.') || prefix.len() < 2 {
                    return Err(TickConfigError(format!(
                        "{where_}: dot_prefixes entry {prefix:?} must start with '.' and have at least 2 characters"
                    )));
                }
            }
            let skill = catalog_str(object, "skill", where_, "home-litter")?;
            if skill.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'skill' must not contain whitespace"
                )));
            }
            let allowed_json = serde_json::to_string(&allowed).unwrap();
            let dot_prefixes_json = serde_json::to_string(&dot_prefixes).unwrap();
            relay = true;
            emit_skill = skill.clone();
            (
                catalog_cmd(
                    CATALOG_HOME_LITTER,
                    &[
                        name.clone(),
                        home,
                        allowlist,
                        allowed_json,
                        dot_prefixes_json,
                        skill,
                    ],
                ),
                String::new(),
            )
        }
        "rust-toolchain-age" => {
            let toolchain_file = catalog_str(object, "toolchain_file", where_, "")?;
            let max_lag_days = opt_int(object, "max_lag_days", 90, where_)?;
            if max_lag_days <= 0 {
                return Err(TickConfigError(format!(
                    "{where_}: field 'max_lag_days' must be positive"
                )));
            }
            let dist_url = catalog_str(
                object,
                "dist_url",
                where_,
                "https://static.rust-lang.org/dist",
            )?;
            if dist_url.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'dist_url' must not contain whitespace"
                )));
            }
            let skill = catalog_str(object, "skill", where_, "rust-toolchain-age")?;
            if skill.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'skill' must not contain whitespace"
                )));
            }
            relay = true;
            emit_skill = skill.clone();
            (
                catalog_cmd(
                    CATALOG_RUST_TOOLCHAIN_AGE,
                    &[
                        name.clone(),
                        toolchain_file,
                        max_lag_days.to_string(),
                        dist_url,
                        skill,
                    ],
                ),
                String::new(),
            )
        }
        "systemd-timer-health" => {
            let unit_glob = catalog_str(object, "unit_glob", where_, "")?;
            if unit_glob.contains('/')
                || unit_glob.contains('\\')
                || unit_glob.chars().any(is_whitespace)
            {
                return Err(TickConfigError(format!(
                    "{where_}: field 'unit_glob' must be a filename glob without path separators or whitespace"
                )));
            }
            let unit_dir = catalog_str(object, "unit_dir", where_, "~/.config/systemd/user")?;
            let max_age_secs = opt_int(object, "max_age_secs", 3600, where_)?;
            if max_age_secs <= 0 {
                return Err(TickConfigError(format!(
                    "{where_}: field 'max_age_secs' must be positive"
                )));
            }
            let require_present = opt_bool(object, "require_present", true, where_)?;
            let check_exec = opt_bool(object, "check_exec_exists", true, where_)?;
            let systemctl = catalog_str(object, "systemctl", where_, "systemctl")?;
            if systemctl.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'systemctl' must not contain whitespace"
                )));
            }
            let skill = catalog_str(object, "skill", where_, "systemd-timer-health")?;
            if skill.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'skill' must not contain whitespace"
                )));
            }
            relay = true;
            emit_skill = skill.clone();
            (
                catalog_cmd(
                    CATALOG_SYSTEMD_TIMER_HEALTH,
                    &[
                        name.clone(),
                        unit_dir,
                        unit_glob,
                        max_age_secs.to_string(),
                        if require_present { "1" } else { "0" }.into(),
                        if check_exec { "1" } else { "0" }.into(),
                        systemctl,
                        skill,
                    ],
                ),
                String::new(),
            )
        }
        "status-file-stall" => {
            let manifest = if object.get("manifest").is_some_and(|v| !v.is_null()) {
                catalog_str(object, "manifest", where_, "")?
            } else {
                String::new()
            };
            let glob_pat = if object.get("glob").is_some_and(|v| !v.is_null()) {
                catalog_str(object, "glob", where_, "")?
            } else {
                String::new()
            };
            if manifest.is_empty() && glob_pat.is_empty() {
                return Err(TickConfigError(format!(
                    "{where_}: status-file-stall requires 'manifest' and/or 'glob'"
                )));
            }
            let threshold_secs = opt_int(object, "threshold_secs", 7200, where_)?;
            if threshold_secs <= 0 {
                return Err(TickConfigError(format!(
                    "{where_}: field 'threshold_secs' must be positive"
                )));
            }
            let terminal_regex = catalog_str(
                object,
                "terminal_regex",
                where_,
                "VALIDATE_EXIT=0|^(?:DONE[0-9]*|LANDED)\\b",
            )?;
            let exempt_cmd = if object.get("exempt_cmd").is_some_and(|v| !v.is_null()) {
                catalog_str(object, "exempt_cmd", where_, "")?
            } else {
                String::new()
            };
            let skill = catalog_str(object, "skill", where_, "lane-stalled")?;
            if skill.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'skill' must not contain whitespace"
                )));
            }
            relay = true;
            emit_skill = skill.clone();
            (
                catalog_cmd(
                    CATALOG_STATUS_FILE_STALL,
                    &[
                        name.clone(),
                        manifest,
                        glob_pat,
                        threshold_secs.to_string(),
                        terminal_regex,
                        exempt_cmd,
                        skill,
                    ],
                ),
                String::new(),
            )
        }
        "git-submodule-pin" => {
            let repo = catalog_str(object, "repo", where_, "")?;
            let submodule = catalog_str(object, "submodule", where_, "")?;
            if submodule.starts_with('/')
                || submodule.split('/').any(|seg| seg == "..")
                || submodule.chars().any(is_whitespace)
            {
                return Err(TickConfigError(format!(
                    "{where_}: field 'submodule' must be a relative path without '..' or whitespace"
                )));
            }
            let git_ref = catalog_str(object, "ref", where_, "HEAD")?;
            if git_ref.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'ref' must not contain whitespace"
                )));
            }
            let skill = catalog_str(object, "skill", where_, "git-submodule-pin")?;
            if skill.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'skill' must not contain whitespace"
                )));
            }
            relay = true;
            emit_skill = skill.clone();
            (
                catalog_cmd(
                    CATALOG_GIT_SUBMODULE_PIN,
                    &[name.clone(), repo, submodule, git_ref, skill],
                ),
                String::new(),
            )
        }
        "git-pack-count" => {
            let glob_pat = if object.get("glob").is_some_and(|v| !v.is_null()) {
                catalog_str(object, "glob", where_, "")?
            } else {
                String::new()
            };
            let repos = opt_str_list(object, "repos", where_)?;
            if glob_pat.is_empty() && repos.is_empty() {
                return Err(TickConfigError(format!(
                    "{where_}: git-pack-count requires 'glob' and/or a non-empty 'repos' list"
                )));
            }
            let warn_packs = opt_int(object, "warn_packs", 50, where_)?;
            if warn_packs <= 0 {
                return Err(TickConfigError(format!(
                    "{where_}: field 'warn_packs' must be positive"
                )));
            }
            let error_packs = opt_int(object, "error_packs", 150, where_)?;
            if error_packs <= warn_packs {
                return Err(TickConfigError(format!(
                    "{where_}: field 'error_packs' ({error_packs}) must be greater than 'warn_packs' ({warn_packs})"
                )));
            }
            let skill = catalog_str(object, "skill", where_, "git-pack-count")?;
            if skill.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'skill' must not contain whitespace"
                )));
            }
            let repos_json = serde_json::to_string(&repos).unwrap();
            relay = true;
            emit_skill = skill.clone();
            (
                catalog_cmd(
                    CATALOG_GIT_PACK_COUNT,
                    &[
                        name.clone(),
                        glob_pat,
                        repos_json,
                        warn_packs.to_string(),
                        error_packs.to_string(),
                        skill,
                    ],
                ),
                String::new(),
            )
        }
        "symlink-dir-sync" => {
            let source_dir = catalog_str(object, "source_dir", where_, "")?;
            let target_dir = catalog_str(object, "target_dir", where_, "")?;
            let ignore = opt_str_list(object, "ignore", where_)?;
            let severity = catalog_str(object, "severity", where_, "action")?;
            if severity != "action" && severity != "note" {
                return Err(TickConfigError(format!(
                    "{where_}: field 'severity' must be 'action' or 'note', got {severity:?}"
                )));
            }
            let skill = catalog_str(object, "skill", where_, "symlink-dir-sync")?;
            if skill.chars().any(is_whitespace) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'skill' must not contain whitespace"
                )));
            }
            let ignore_json = serde_json::to_string(&ignore).unwrap();
            relay = true;
            emit_skill = skill.clone();
            (
                catalog_cmd(
                    CATALOG_SYMLINK_DIR_SYNC,
                    &[
                        name.clone(),
                        source_dir,
                        target_dir,
                        ignore_json,
                        severity,
                        skill,
                    ],
                ),
                String::new(),
            )
        }
        "btrfs-metadata" => {
            let mount = catalog_str(object, "mount", where_, "")?;
            let warn = opt_int(object, "warn_pct", 75, where_)?;
            if !(1..=99).contains(&warn) {
                return Err(TickConfigError(format!(
                    "{where_}: field 'warn_pct' must be between 1 and 99"
                )));
            }
            (catalog_cmd(CATALOG_BTRFS, &[mount.clone(), warn.to_string()]),
             format!("btrfs metadata on {mount} is {{metadata_pct}}% ({{metadata_used_gib}} GiB, {{free_gib}} GiB free)"))
        }
        "eden-checkouts" => {
            let maximum = opt_nonnegative_int(object, "max", 5, where_)?;
            (catalog_cmd(CATALOG_EDEN, &[maximum.to_string()]),
             format!("{{checkouts}} live Eden checkouts, over the {maximum} this host allows: {{mounts}}"))
        }
        "bridge-health" => (
            catalog_cmd(
                CATALOG_EXTERNAL,
                &[
                    "bridge".into(),
                    catalog_str(object, "agentctl", where_, "agentctl")?,
                    "--registry".into(),
                    catalog_str(object, "registry", where_, "")?,
                    "chat".into(),
                    "health".into(),
                    "--bridge-state".into(),
                    catalog_str(object, "bridge_state", where_, "")?,
                ],
            ),
            "chat bridge isn't healthy (exit {exit}): {detail}".into(),
        ),
        "agent-watch" => (
            catalog_cmd(
                CATALOG_EXTERNAL,
                &[
                    "nonzero".into(),
                    catalog_str(object, "agentctl", where_, "agentctl")?,
                    "--registry".into(),
                    catalog_str(object, "registry", where_, "")?,
                    "watch".into(),
                    "--once".into(),
                    "--check-only".into(),
                ],
            ),
            "agent watch didn't pass, could-not-check included (exit {exit}): {detail}".into(),
        ),
        "slot-orphans" => (
            catalog_cmd(
                CATALOG_EXTERNAL,
                &[
                    "nonzero".into(),
                    catalog_str(object, "wrkslots", where_, "wrkslots")?,
                    "--project-root".into(),
                    catalog_str(object, "project_root", where_, "")?,
                    "audit".into(),
                    "--gate".into(),
                ],
            ),
            "slots need attention (exit {exit}): {detail}".into(),
        ),
        "vibe-talk-ready" => (
            catalog_cmd(
                CATALOG_EXTERNAL,
                &[
                    "ready".into(),
                    "curl".into(),
                    "-fsS".into(),
                    "-m".into(),
                    "10".into(),
                    catalog_str(object, "url", where_, "")?,
                ],
            ),
            "vibe-talk isn't ready (curl exit {exit}): {detail}".into(),
        ),
        _ => {
            // A reporter, not an alarm (#3330): deleted scopes vanish
            // and direct writes include loop writeback.
            let teams = opt_fields(object, "teams", where_)?;
            if teams.is_empty() {
                return Err(TickConfigError(format!(
                    "{where_}: field 'teams' must name at least one team"
                )));
            }
            let mut args = vec![catalog_str(object, "checker", where_, "")?];
            let mut sorted: Vec<_> = teams.iter().collect();
            sorted.sort();
            for (team, root) in sorted {
                args.push("--team".into());
                let root = match root.strip_prefix("~/") {
                    Some(rest) => format!("{}/{rest}", std::env::var("HOME").unwrap_or_default()),
                    None => root.clone(),
                };
                args.push(format!("{team}={root}"));
            }
            if object.contains_key("top_coordinator") {
                args.push("--top-coordinator".into());
                args.push(catalog_str(object, "top_coordinator", where_, "")?);
            }
            (catalog_cmd(CATALOG_DISK, &args),
             "strict disk report: {gaps} gaps over {teams} teams — {detail} (report only, not enforcement)".into())
        }
    };
    let mut emit = Emit::action(emit_skill, title);
    emit.fields.insert("check".into(), use_);
    Ok(Reminder {
        name,
        emit,
        cadence_secs: cadence,
        requires_flags: Vec::new(),
        gate: Some(Gate {
            cmd,
            when: GateWhen::Success,
            capture: !relay,
            parallel: false,
            timeout_secs: Some(*timeout),
            relay,
        }),
        depends_on: Vec::new(),
        cadence_offset_secs: None,
        cadence_window_secs: None,
        max_duration_secs: Some(*timeout),
        after: Vec::new(),
    })
}

fn config_from_value(raw: &Value) -> Result<TickConfig, TickConfigError> {
    let object = as_obj(raw, "<root>")?;
    reject_unknown(
        object,
        &[
            "reminders",
            "health_checks",
            "checks",
            "description",
            "deadline_secs",
        ],
        "<root>",
    )?;
    let mut reminders = match object.get("reminders") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(index, value)| reminder_from(value, &format!("reminders[{index}]")))
            .collect::<Result<_, _>>()?,
        Some(_) => {
            return Err(TickConfigError(
                "<root>: 'reminders' must be a list".to_string(),
            ))
        }
    };
    // An empty checks: section is the setup template before anyone
    // uncomments an entry, so null means no checks rather than an error.
    if let Some(checks) = object.get("checks").filter(|value| !value.is_null()) {
        let items = checks
            .as_array()
            .ok_or_else(|| TickConfigError("<root>: 'checks' must be a list".to_string()))?;
        for (index, value) in items.iter().enumerate() {
            reminders.push(check_from(value, &format!("checks[{index}]"))?);
        }
    }
    let mut reminder_names = BTreeSet::new();
    for reminder in &reminders {
        if !reminder_names.insert(reminder.name.as_str()) {
            return Err(TickConfigError(
                "<root>: reminder names must be unique".to_string(),
            ));
        }
    }
    validate_dependencies(&reminders)?;
    let health_checks = match object.get("health_checks") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(index, value)| health_from(value, &format!("health_checks[{index}]")))
            .collect::<Result<_, _>>()?,
        Some(_) => {
            return Err(TickConfigError(
                "<root>: 'health_checks' must be a list".to_string(),
            ))
        }
    };
    let mut health_names = BTreeSet::new();
    for check in &health_checks {
        if !health_names.insert(check.name.as_str()) {
            return Err(TickConfigError(
                "<root>: health check names must be unique".to_string(),
            ));
        }
    }
    Ok(TickConfig {
        reminders,
        health_checks,
        description: opt_str(object, "description", "", "<root>")?,
        deadline_secs: opt_positive_or_none(object, "deadline_secs", "<root>")?,
    })
}

/// Parse strict JSON into a tick configuration.
pub fn config_from_json(text: &str) -> Result<TickConfig, TickConfigError> {
    let strict: StrictValue<false> = serde_json::from_str(text)
        .map_err(|error| TickConfigError(format!("invalid JSON: {error}")))?;
    let raw = strict_value_to_json(strict).map_err(TickConfigError)?;
    config_from_value(&raw)
}

/// Parse YAML-1.2-core configuration into the same strict model as JSON.
pub fn config_from_yaml(text: &str) -> Result<TickConfig, TickConfigError> {
    let raw = parse_yaml_value(text).map_err(TickConfigError)?;
    config_from_value(&raw)
}

/// Parse through YAML's native value tree so non-string mapping keys can be rejected before the
/// data enters JSON's string-key-only representation.
pub(crate) fn parse_yaml_value(text: &str) -> Result<Value, String> {
    let strict: StrictValue<true> =
        serde_norway::from_str(text).map_err(|error| format!("invalid YAML: {error}"))?;
    strict_value_to_json(strict).map_err(|error| format!("invalid YAML: {error}"))
}

fn gate_to_value(gate: Option<&Gate>) -> Value {
    let Some(gate) = gate else {
        return Value::Null;
    };
    let mut object = Map::new();
    object.insert("cmd".into(), Value::String(gate.cmd.clone()));
    object.insert("when".into(), Value::String(gate.when.as_str().into()));
    object.insert("capture".into(), Value::Bool(gate.capture));
    // Key order matches the Python edition exactly: cmd, when, capture, timeout_secs,
    // parallel. The two editions are one contract and their `json` output is compared
    // byte-for-byte, so a reordered key is a real divergence even though the content agrees.
    if let Some(secs) = gate.timeout_secs {
        object.insert("timeout_secs".into(), Value::Number(secs.into()));
    }
    if gate.parallel {
        object.insert("parallel".into(), Value::Bool(true));
    }
    if gate.relay {
        object.insert("relay".into(), Value::Bool(true));
    }
    Value::Object(object)
}

fn emit_to_value(emit: &Emit) -> Value {
    let mut object = Map::new();
    object.insert("kind".into(), Value::String(emit.kind.as_str().into()));
    object.insert("title".into(), Value::String(emit.title.clone()));
    object.insert("skill".into(), Value::String(emit.skill.clone()));
    let mut field_names: Vec<_> = emit.fields.keys().collect();
    field_names.sort();
    let mut fields = Map::new();
    for name in field_names {
        fields.insert(name.clone(), Value::String(emit.fields[name].clone()));
    }
    object.insert("fields".into(), Value::Object(fields));
    Value::Object(object)
}

fn config_to_value(config: &TickConfig) -> Value {
    let mut root = Map::new();
    root.insert(
        "description".into(),
        Value::String(config.description.clone()),
    );
    let health = config
        .health_checks
        .iter()
        .map(|check| {
            let mut object = Map::new();
            object.insert("name".into(), Value::String(check.name.clone()));
            object.insert("glob".into(), Value::String(check.glob.clone()));
            object.insert(
                "threshold_secs".into(),
                Value::Number(check.threshold_secs.into()),
            );
            object.insert("detail".into(), Value::String(check.detail.clone()));
            Value::Object(object)
        })
        .collect();
    root.insert("health_checks".into(), Value::Array(health));
    let reminders = config
        .reminders
        .iter()
        .map(|reminder| {
            let mut object = Map::new();
            object.insert("name".into(), Value::String(reminder.name.clone()));
            object.insert(
                "cadence_secs".into(),
                Value::Number(reminder.cadence_secs.into()),
            );
            if let Some(offset) = reminder.cadence_offset_secs {
                object.insert("cadence_offset_secs".into(), Value::Number(offset.into()));
            }
            if let Some(window) = reminder.cadence_window_secs {
                object.insert("cadence_window_secs".into(), Value::Number(window.into()));
            }
            object.insert(
                "requires_flags".into(),
                Value::Array(
                    reminder
                        .requires_flags
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect(),
                ),
            );
            if !reminder.depends_on.is_empty() {
                object.insert(
                    "depends_on".into(),
                    Value::Array(
                        reminder
                            .depends_on
                            .iter()
                            .cloned()
                            .map(Value::String)
                            .collect(),
                    ),
                );
            }
            object.insert("gate".into(), gate_to_value(reminder.gate.as_ref()));
            object.insert("emit".into(), emit_to_value(&reminder.emit));
            if let Some(bound) = reminder.max_duration_secs {
                object.insert("max_duration_secs".into(), Value::Number(bound.into()));
            }
            if !reminder.after.is_empty() {
                let edges = reminder
                    .after
                    .iter()
                    .map(|edge| {
                        let mut edge_object = Map::new();
                        edge_object.insert("name".into(), Value::String(edge.name.clone()));
                        edge_object
                            .insert("require_success".into(), Value::Bool(edge.require_success));
                        Value::Object(edge_object)
                    })
                    .collect();
                object.insert("after".into(), Value::Array(edges));
            }
            Value::Object(object)
        })
        .collect();
    root.insert("reminders".into(), Value::Array(reminders));
    if let Some(deadline) = config.deadline_secs {
        root.insert("deadline_secs".into(), Value::Number(deadline.into()));
    }
    Value::Object(root)
}

fn validate_serializable(config: &TickConfig) -> Result<(), TickConfigError> {
    if config.deadline_secs.is_some_and(|deadline| deadline <= 0) {
        return Err(TickConfigError(
            "tick deadline_secs must be positive".to_string(),
        ));
    }
    let mut reminder_names = BTreeSet::new();
    for reminder in &config.reminders {
        if trim(&reminder.name).is_empty()
            || reminder.name.contains('=')
            || reminder.name.chars().any(is_whitespace)
            || reminder.name.starts_with(INTERNAL_STATE_PREFIX)
        {
            return Err(TickConfigError(
                "reminder names must be valid fired-state keys (nonempty, without whitespace or '=', and outside the reserved internal-state namespace)"
                    .to_string(),
            ));
        }
        if !reminder_names.insert(reminder.name.as_str()) {
            return Err(TickConfigError(
                "<root>: reminder names must be unique".to_string(),
            ));
        }
        if reminder.cadence_secs < 0 {
            return Err(TickConfigError(
                "reminder cadence_secs must be non-negative".to_string(),
            ));
        }
        if reminder.max_duration_secs.is_some_and(|bound| bound <= 0) {
            return Err(TickConfigError(
                "reminder max_duration_secs must be positive".to_string(),
            ));
        }
        if reminder.emit.kind == EmitKind::Action && trim(&reminder.emit.skill).is_empty() {
            return Err(TickConfigError(
                "an ACTION emit requires a non-empty skill".to_string(),
            ));
        }
        if reminder
            .gate
            .as_ref()
            .is_some_and(|gate| gate.relay && gate.capture)
        {
            return Err(TickConfigError(
                "gate 'relay' and 'capture' cannot both be true".to_string(),
            ));
        }
        if reminder.emit.fields.contains_key("<<") {
            return Err(TickConfigError(
                "reserved mapping key '<<' is not allowed".to_string(),
            ));
        }
    }
    validate_dependencies(&config.reminders)?;
    let mut health_names = BTreeSet::new();
    for check in &config.health_checks {
        if trim(&check.name).is_empty() {
            return Err(TickConfigError(
                "health-check names must be non-empty".to_string(),
            ));
        }
        if !health_names.insert(check.name.as_str()) {
            return Err(TickConfigError(
                "<root>: health check names must be unique".to_string(),
            ));
        }
        if trim(&check.glob).is_empty() {
            return Err(TickConfigError(
                "health-check globs must be non-empty".to_string(),
            ));
        }
        if check.threshold_secs < 0 {
            return Err(TickConfigError(
                "health-check threshold_secs must be non-negative".to_string(),
            ));
        }
    }
    Ok(())
}

/// Emit canonical two-space JSON with stable field ordering.
///
/// Returns an error when a directly constructed model violates an interchange invariant.
pub fn config_to_json(config: &TickConfig) -> Result<String, TickConfigError> {
    validate_serializable(config)?;
    Ok(serde_json::to_string_pretty(&config_to_value(config))
        .expect("TickConfig contains only JSON-representable values"))
}

/// Emit YAML that round-trips through [`config_from_yaml`].
///
/// Returns an error when serialization fails or a directly constructed model violates an
/// interchange invariant.
pub fn config_to_yaml(config: &TickConfig) -> Result<String, TickConfigError> {
    validate_serializable(config)?;
    yaml_from_json(&config_to_value(config))
        .map_err(|error| TickConfigError(format!("cannot serialize YAML: {error}")))
}

fn value_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_i64() || number.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

// Serialize numbers as primitive scalars rather than serde_json's private
// arbitrary-precision map representation, which other serializers cannot decode.
pub(crate) fn yaml_from_json(value: &Value) -> Result<String, serde_norway::Error> {
    fn convert(value: &Value) -> Result<serde_norway::Value, serde_norway::Error> {
        match value {
            Value::Null => Ok(serde_norway::Value::Null),
            Value::Bool(value) => serde_norway::to_value(value),
            Value::String(value) => serde_norway::to_value(value),
            Value::Number(value) => {
                if let Some(value) = value.as_i64() {
                    serde_norway::to_value(value)
                } else if let Some(value) = value.as_u64() {
                    serde_norway::to_value(value)
                } else {
                    let value = value
                        .as_f64()
                        .filter(|value| value.is_finite())
                        .ok_or_else(|| {
                            <serde_norway::Error as serde::ser::Error>::custom(
                                "non-finite YAML number",
                            )
                        })?;
                    serde_norway::to_value(value)
                }
            }
            Value::Array(values) => values
                .iter()
                .map(convert)
                .collect::<Result<Vec<_>, _>>()
                .map(serde_norway::Value::Sequence),
            Value::Object(values) => {
                let mut mapping = serde_norway::Mapping::new();
                for (key, value) in values {
                    mapping.insert(serde_norway::Value::String(key.clone()), convert(value)?);
                }
                Ok(serde_norway::Value::Mapping(mapping))
            }
        }
    }
    serde_norway::to_string(&convert(value)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_numbers_and_private_serde_keys_keep_their_document_meaning() {
        let source = r#"[1.5,-0,1e2,{"$serde_json::private::Number":"1.5"}]"#;
        let parsed: StrictValue<false> = serde_json::from_str(source).unwrap();
        let value = strict_value_to_json(parsed).unwrap();
        assert_eq!(value[0].as_f64(), Some(1.5));
        assert_eq!(value[1].as_f64().unwrap().to_bits(), (-0.0_f64).to_bits());
        assert_eq!(value[2].as_f64(), Some(100.0));
        assert_eq!(value[3]["$serde_json::private::Number"], "1.5");
        assert!(serde_json::from_str::<StrictValue<false>>("1e400").is_err());
        assert!(serde_json::from_str::<StrictValue<false>>(r#"{"x":"\ud800","x":1}"#).is_err());
    }

    #[test]
    fn raw_json_values_keep_the_container_depth_limit() {
        let nested = |depth: usize| format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
        assert!(serde_json::from_str::<StrictValue<false>>(&nested(127)).is_ok());
        assert!(serde_json::from_str::<StrictValue<false>>(&nested(128)).is_err());
    }

    #[test]
    fn canonical_json_matches_stable_contract() {
        let config =
            config_from_json(r#"{"reminders":[{"name":"r","emit":{"skill":"s"}}]}"#).unwrap();
        assert_eq!(
            config_to_json(&config).unwrap(),
            "{\n  \"description\": \"\",\n  \"health_checks\": [],\n  \"reminders\": [\n    {\n      \"name\": \"r\",\n      \"cadence_secs\": 0,\n      \"requires_flags\": [],\n      \"gate\": null,\n      \"emit\": {\n        \"kind\": \"action\",\n        \"title\": \"\",\n        \"skill\": \"s\",\n        \"fields\": {}\n      }\n    }\n  ]\n}"
        );
    }

    #[test]
    fn phased_refusals_are_rejected() {
        // G4 (parser half): five refusal shapes from the retired differential.
        let docs = [
            r#"{"reminders":[{"name":"r","cadence_secs":3600,"cadence_offset_secs":3600,"emit":{"kind":"note","title":"t"}}]}"#,
            r#"{"reminders":[{"name":"r","cadence_secs":0,"cadence_offset_secs":5,"emit":{"kind":"note","title":"t"}}]}"#,
            r#"{"reminders":[{"name":"r","cadence_secs":3600,"cadence_window_secs":60,"emit":{"kind":"note","title":"t"}}]}"#,
            r#"{"reminders":[{"name":"r","cadence_secs":3600,"cadence_offset_secs":0,"cadence_window_secs":3601,"emit":{"kind":"note","title":"t"}}]}"#,
            r#"{"reminders":[{"name":"r","cadence_secs":3600,"gate":{"cmd":"true","timeout_secs":0},"emit":{"kind":"note","title":"t"}}]}"#,
        ];
        for doc in docs {
            assert!(config_from_json(doc).is_err(), "must refuse: {doc}");
        }
    }

    #[test]
    fn minimal_defaults_and_note_without_skill() {
        let config =
            config_from_json(r#"{"reminders":[{"name":"n","emit":{"kind":"note","title":"hi"}}]}"#)
                .unwrap();
        let reminder = &config.reminders[0];
        assert_eq!(reminder.emit.kind, EmitKind::Note);
        assert_eq!(reminder.cadence_secs, 0);
        assert!(reminder.gate.is_none());
    }

    #[test]
    fn dependency_edges_round_trip_and_reject_invalid_graphs() {
        let text = r#"{
          "reminders": [
            {"name":"foundation","gate":{"cmd":"f","parallel":true},"emit":{"skill":"s"}},
            {"name":"dependent","depends_on":["foundation"],"gate":{"cmd":"d"},"emit":{"skill":"s"}}
          ]
        }"#;
        let config = config_from_json(text).unwrap();
        assert!(config.reminders[0].gate.as_ref().unwrap().parallel);
        assert_eq!(config.reminders[1].depends_on, vec!["foundation"]);
        assert_eq!(
            config_from_json(&config_to_json(&config).unwrap()).unwrap(),
            config
        );

        for invalid in [
            r#"{"reminders":[{"name":"a","depends_on":["missing"],"emit":{"skill":"s"}}]}"#,
            r#"{"reminders":[{"name":"a","depends_on":["a"],"emit":{"skill":"s"}}]}"#,
            r#"{"reminders":[{"name":"a","depends_on":["a","a"],"emit":{"skill":"s"}}]}"#,
            r#"{"reminders":[{"name":"a","depends_on":["b"],"emit":{"skill":"s"}},{"name":"b","depends_on":["a"],"emit":{"skill":"s"}}]}"#,
        ] {
            assert!(config_from_json(invalid).is_err(), "accepted {invalid}");
        }
    }

    #[test]
    fn strict_errors_cover_all_nested_shapes() {
        let bad = [
            "not json",
            "[]",
            r#"{"reminders":"x"}"#,
            r#"{"reminders":null}"#,
            r#"{"health_checks":null}"#,
            r#"{"reminders":[{"emit":{"skill":"s"}}]}"#,
            r#"{"reminders":[{"name":"r"}]}"#,
            r#"{"reminders":[{"name":"r","emit":{"kind":"action"}}]}"#,
            r#"{"reminders":[{"name":"r","requires_flags":[1],"emit":{"skill":"s"}}]}"#,
            r#"{"reminders":[{"name":"r","requires_flags":null,"emit":{"skill":"s"}}]}"#,
            r#"{"reminders":[{"name":"r","emit":{"skill":"s","fields":null}}]}"#,
            r#"{"health_checks":[{"name":"h"}]}"#,
        ];
        for document in bad {
            assert!(config_from_json(document).is_err(), "accepted {document:?}");
        }
    }

    #[test]
    fn hardened_schema_rejects_unknown_fields_at_every_level() {
        let documents = [
            r#"{"surprise":1}"#,
            r#"{"reminders":[{"name":"r","surprise":1,"emit":{"skill":"s"}}]}"#,
            r#"{"reminders":[{"name":"r","emit":{"skill":"s","surprise":1}}]}"#,
            r#"{"reminders":[{"name":"r","gate":{"cmd":"true","surprise":1},"emit":{"skill":"s"}}]}"#,
            r#"{"health_checks":[{"name":"h","glob":"*","surprise":1}]}"#,
        ];
        for document in documents {
            let error = config_from_json(document).unwrap_err();
            assert!(error.0.contains("unknown field"), "{error}");
        }
    }

    #[test]
    fn hardened_schema_rejects_empty_duplicate_and_negative_values() {
        let documents = [
            r#"{"reminders":[{"name":" ","emit":{"skill":"s"}}]}"#,
            r#"{"reminders":[{"name":"has space","emit":{"skill":"s"}}]}"#,
            r#"{"reminders":[{"name":"has=equals","emit":{"skill":"s"}}]}"#,
            r#"{"reminders":[{"name":"__tick_hub_internal__.collision","emit":{"skill":"s"}}]}"#,
            r#"{"reminders":[{"name":"r","emit":{"skill":"  "}}]}"#,
            r#"{"reminders":[{"name":"r","cadence_secs":-1,"emit":{"skill":"s"}}]}"#,
            r#"{"reminders":[{"name":"r","emit":{"skill":"s"}},{"name":"r","emit":{"kind":"note"}}]}"#,
            r#"{"health_checks":[{"name":" ","glob":"*"}]}"#,
            r#"{"health_checks":[{"name":"h","glob":" "}]}"#,
            r#"{"health_checks":[{"name":"h","glob":"*","threshold_secs":-1}]}"#,
            r#"{"health_checks":[{"name":"h","glob":"*"},{"name":"h","glob":"/tmp/*"}]}"#,
        ];
        for document in documents {
            assert!(config_from_json(document).is_err(), "accepted {document}");
        }
    }

    #[test]
    fn yaml_rejects_non_string_keys_and_treats_signed_prefixed_ints_as_numbers() {
        let documents = [
            "1: value\n",
            "description: first\ndescription: second\n",
            "description: &base first\nother: &map {description: second}\n<<: *map\n",
            "reminders:\n- name: r\n  emit:\n    kind: note\n    fields: {1: value}\n",
            "description: -0xF0\n",
            "reminders:\n- name: r\n  emit: {kind: note, title: +0o7}\n",
        ];
        for document in documents {
            assert!(config_from_yaml(document).is_err(), "accepted {document:?}");
        }
    }

    #[test]
    fn json_rejects_duplicate_keys_at_any_depth() {
        let documents = [
            r#"{"description":"first","description":"second"}"#,
            r#"{"reminders":[{"name":"r","name":"other","emit":{"kind":"note"}}]}"#,
            r#"{"reminders":[{"name":"r","emit":{"kind":"note","fields":{"x":"1","x":"2"}}}]}"#,
        ];
        for document in documents {
            let error = config_from_json(document).unwrap_err();
            assert!(error.0.contains("duplicate object key"), "{error}");
        }
    }

    #[test]
    fn yaml_emitter_quotes_strings_that_resemble_signed_prefixed_ints() {
        let config = TickConfig {
            description: "-0xF0".into(),
            reminders: vec![Reminder::new("r", Emit::note("+0o7"))],
            health_checks: Vec::new(),
            deadline_secs: None,
        };
        let yaml = config_to_yaml(&config).unwrap();
        let round_trip = config_from_yaml(&yaml).unwrap();
        assert_eq!(round_trip.description, "-0xF0");
        assert_eq!(round_trip.reminders[0].emit.title, "+0o7");
        assert!(yaml.contains("'-0xF0'") || yaml.contains("\"-0xF0\""));
        assert!(yaml.contains("'+0o7'") || yaml.contains("\"+0o7\""));
    }

    #[test]
    fn yaml_norway_tokens_stay_strings_and_round_trip() {
        let config =
            config_from_yaml("reminders:\n  - name: r\n    emit: {kind: note, title: no}\n")
                .unwrap();
        assert_eq!(config.reminders[0].emit.title, "no");
        let yaml = config_to_yaml(&config).unwrap();
        let round_trip = config_from_yaml(&yaml).unwrap();
        assert_eq!(
            config_to_json(&round_trip).unwrap(),
            config_to_json(&config).unwrap()
        );
    }

    #[test]
    fn yaml_core_scalar_matrix_matches_strict_string_fields() {
        for token in [
            "no",
            "yes",
            "on",
            "off",
            "0123",
            "1_000",
            "1:20",
            "2026-08-05",
        ] {
            let document =
                format!("reminders:\n- name: r\n  emit: {{kind: note, title: {token}}}\n");
            let config = config_from_yaml(&document).unwrap_or_else(|error| {
                panic!("plain token {token:?} should remain a string: {error}")
            });
            assert_eq!(config.reminders[0].emit.title, token);
        }
        for token in [
            "0o7", "+0xF0", "-0b10", "123", "1.5", "1e2", "true", "null", ".inf", ".nan",
        ] {
            let document =
                format!("reminders:\n- name: r\n  emit: {{kind: note, title: {token}}}\n");
            assert!(
                config_from_yaml(&document).is_err(),
                "numeric/non-string token {token:?} was accepted as a string"
            );
        }
    }

    #[test]
    fn reserved_merge_key_is_rejected_by_readers_and_writers() {
        assert!(config_from_json(
            r#"{"reminders":[{"name":"r","emit":{"kind":"note","fields":{"<<":"x"}}}]}"#,
        )
        .is_err());
        assert!(config_from_yaml(
            "reminders:\n- name: r\n  emit:\n    kind: note\n    fields: {'<<': x}\n",
        )
        .is_err());
        let mut emit = Emit::note("n");
        emit.fields.insert("<<".into(), "x".into());
        let config = TickConfig {
            reminders: vec![Reminder::new("r", emit)],
            ..TickConfig::default()
        };
        assert!(config_to_json(&config).is_err());
        assert!(config_to_yaml(&config).is_err());

        let invalid_name = TickConfig {
            reminders: vec![Reminder::new("not persistable", Emit::note("n"))],
            ..TickConfig::default()
        };
        assert!(config_to_json(&invalid_name).is_err());
        assert!(config_to_yaml(&invalid_name).is_err());

        let reserved_name = TickConfig {
            reminders: vec![Reminder::new(
                "__tick_hub_internal__.collision",
                Emit::note("n"),
            )],
            ..TickConfig::default()
        };
        assert!(config_to_json(&reserved_name).is_err());
        assert!(config_to_yaml(&reserved_name).is_err());

        let mut invalid_action = Reminder::new("r", Emit::action(" ", "invalid"));
        invalid_action.cadence_secs = -1;
        let invalid_model = TickConfig {
            reminders: vec![invalid_action],
            health_checks: vec![HealthCheck::new("h", " ", -1)],
            ..TickConfig::default()
        };
        assert!(config_to_json(&invalid_model).is_err());
    }

    #[test]
    fn deadline_and_after_keys_load_and_round_trip() {
        let text = r#"{"deadline_secs": 30, "reminders": [
          {"name": "foundation", "max_duration_secs": 10, "emit": {"skill": "s"}},
          {"name": "dependent", "after": [{"name": "foundation", "require_success": true}], "emit": {"skill": "s"}}
        ]}"#;
        let config = config_from_json(text).unwrap();
        assert_eq!(config.deadline_secs, Some(30));
        assert_eq!(config.reminders[0].max_duration_secs, Some(10));
        assert_eq!(
            config.reminders[1].after,
            vec![AfterEdge {
                name: "foundation".into(),
                require_success: true
            }]
        );
        assert_eq!(
            config_from_json(&config_to_json(&config).unwrap()).unwrap(),
            config
        );
    }

    #[test]
    fn after_cycle_and_invalid_new_keys_are_refused_at_load() {
        for doc in [
            r#"{"reminders": [{"name": "a", "after": [{"name": "b"}], "emit": {"skill": "s"}}, {"name": "b", "after": [{"name": "a"}], "emit": {"skill": "s"}}]}"#,
            r#"{"reminders": [{"name": "a", "after": [{"name": "missing"}], "emit": {"skill": "s"}}]}"#,
            r#"{"reminders": [{"name": "a", "after": [{"name": "a"}], "emit": {"skill": "s"}}]}"#,
            r#"{"reminders": [{"name": "a", "max_duration_secs": 0, "emit": {"skill": "s"}}]}"#,
            r#"{"deadline_secs": 0, "reminders": []}"#,
            r#"{"reminders": [{"name": "a", "after": ["b"], "emit": {"skill": "s"}}]}"#,
        ] {
            assert!(
                config_from_json(doc).is_err(),
                "expected refusal for: {doc}"
            );
        }
    }
    #[test]
    fn catalog_checks_expand_and_unknown_names_refuse() {
        let config = config_from_yaml(
            "checks:\n  - {use: btrfs-metadata, mount: /data}\n  - {use: eden-checkouts, max: 5}\n  - use: disk-nested-images\n    checker: /skills/check.py\n    teams: {agent-utils: /r}\n",
        )
        .unwrap();
        let names: Vec<_> = config.reminders.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            ["btrfs-metadata", "eden-checkouts", "disk-nested-images"]
        );
        // Disk delivers as an action whose title says reporter (#3330).
        assert_eq!(config.reminders[2].emit.kind, EmitKind::Action);
        assert!(config.reminders[2]
            .emit
            .title
            .contains("report only, not enforcement"));
        assert!(config
            .reminders
            .iter()
            .all(|r| r.gate.as_ref().is_some_and(|g| g.capture)));
        assert!(config_from_yaml("checks:\n  # - {use: eden-checkouts}\n")
            .unwrap()
            .reminders
            .is_empty());
        for doc in [
            r#"{"checks":[{"use":"nope"}]}"#,
            r#"{"checks":[{"use":"eden-checkouts","surprise":1}]}"#,
            r#"{"checks":[{"use":"btrfs-metadata","warn_pct":100}]}"#,
            r#"{"checks":[{"use":"bridge-health"}]}"#,
        ] {
            assert!(
                config_from_json(doc).is_err(),
                "expected refusal for: {doc}"
            );
        }
    }

    #[test]
    fn relay_gate_loads_without_emit_round_trips_and_rejects_capture() {
        let config = config_from_yaml(
            "reminders:\n  - name: pr_scan\n    cadence_secs: 600\n    gate:\n      cmd: ./check.sh\n      relay: true\n",
        )
        .unwrap();
        assert_eq!(config.reminders.len(), 1);
        let gate = config.reminders[0].gate.as_ref().unwrap();
        assert!(gate.relay);
        assert!(!gate.capture);
        assert_eq!(gate.when, GateWhen::Success);
        let json = config_to_json(&config).unwrap();
        assert!(json.contains("\"relay\": true"));
        assert_eq!(config_from_json(&json).unwrap(), config);

        let invalid = r#"{"reminders":[{"name":"both","gate":{"cmd":"true","capture":true,"relay":true},"emit":{"kind":"note","title":"x"}}]}"#;
        let err = config_from_json(invalid).unwrap_err();
        assert!(
            err.0.contains("relay") && err.0.contains("capture"),
            "{}",
            err.0
        );
    }

    #[test]
    fn disk_free_catalog_check_validates_floors_and_evaluates_live_volume() {
        use crate::engine::run_tick;
        use crate::probes::{GlobFileAgeProbe, SubprocessGateRunner};
        use crate::state::OpsState;

        let dir = std::env::temp_dir();
        let path = dir.to_string_lossy();
        let run_case = |yaml: &str| {
            let config = config_from_yaml(yaml).unwrap();
            run_tick(
                &config,
                &OpsState::default(),
                1_000,
                &BTreeMap::new(),
                &SubprocessGateRunner::new(15),
                &GlobFileAgeProbe,
                None,
            )
        };

        // Impossible-to-miss error floor -> ERROR + ACTION level=error
        let err_res = run_case(&format!(
            "checks:\n  - {{use: disk-free, path: \"{path}\", action_gb: 9999999, pressure_gb: 9999998, error_gb: 9999997}}\n"
        ));
        assert!(err_res
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: disk-free stale ")));
        assert!(err_res
            .lines
            .iter()
            .any(|l| l.starts_with("ERROR: disk-free: only ")));
        assert!(err_res
            .lines
            .iter()
            .any(|l| l.starts_with("ACTION: disk-pressure level=error ")));

        // Pressure floor only
        let pres_res = run_case(&format!(
            "checks:\n  - {{use: disk-free, path: \"{path}\", action_gb: 9999999, pressure_gb: 9999998, error_gb: 1}}\n"
        ));
        assert!(pres_res
            .lines
            .iter()
            .any(|l| l.starts_with("ACTION: disk-pressure level=pressure ")));

        // Action floor only
        let act_res = run_case(&format!(
            "checks:\n  - {{use: disk-free, path: \"{path}\", action_gb: 9999999, error_gb: 1}}\n"
        ));
        assert!(act_res
            .lines
            .iter()
            .any(|l| l.starts_with("ACTION: disk-pressure level=action ")));

        // Missing path -> NO_RESULT (exit 75), never healthy
        let missing_res =
            run_case("checks:\n  - {use: disk-free, path: \"/nonexistent-tick-hub-volume-xyz\"}\n");
        assert!(missing_res
            .lines
            .iter()
            .any(|l| l.starts_with("NO_RESULT: disk-free ")));

        // Invalid thresholds refuse by name
        for bad in [
            r#"{"checks":[{"use":"disk-free"}]}"#,
            r#"{"checks":[{"use":"disk-free","path":"/tmp","action_gb":100,"error_gb":100}]}"#,
            r#"{"checks":[{"use":"disk-free","path":"/tmp","action_gb":200,"pressure_gb":200,"error_gb":100}]}"#,
            r#"{"checks":[{"use":"disk-free","path":"/tmp","min_free_pct":100}]}"#,
        ] {
            assert!(config_from_json(bad).is_err(), "expected refusal: {bad}");
        }
    }

    #[test]
    fn git_hooks_drift_detects_missing_matching_drifted_and_unreadable_baselines() {
        use crate::engine::run_tick;
        use crate::probes::{GlobFileAgeProbe, SubprocessGateRunner};
        use crate::state::OpsState;
        use std::process::Command;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let repo = std::env::temp_dir().join(format!(
            "tick-hub-hooks-drift-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(repo.join("scripts/git-hooks")).unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(
            repo.join("scripts/git-hooks/pre-push"),
            "#!/bin/sh\nexit 0\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("scripts/git-hooks/pre-commit"),
            "#!/bin/sh\necho ok\n",
        )
        .unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "hooks"]);

        let repo_str = repo.to_string_lossy();
        let run_case = |yaml: &str| {
            let config = config_from_yaml(yaml).unwrap();
            run_tick(
                &config,
                &OpsState::default(),
                1_000,
                &BTreeMap::new(),
                &SubprocessGateRunner::new(15),
                &GlobFileAgeProbe,
                None,
            )
        };
        let cfg = format!(
            "checks:\n  - use: git-hooks-drift\n    repo: \"{repo_str}\"\n    ref: main\n    hooks: [pre-push, pre-commit]\n"
        );

        // 1. Not installed -> DRIFT (stale + ACTION)
        let missing = run_case(&cfg);
        assert!(missing
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: git-hooks-drift stale ")));
        assert!(missing
            .lines
            .iter()
            .any(|l| l.starts_with("ACTION: git-hooks-drift ref=main drifted=2 ")));

        // 2. Installed identically -> ok, 0 actions
        std::fs::write(repo.join(".git/hooks/pre-push"), "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(repo.join(".git/hooks/pre-commit"), "#!/bin/sh\necho ok\n").unwrap();
        let ok = run_case(&cfg);
        assert_eq!(ok.actions_emitted, 0);
        assert!(ok
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: git-hooks-drift ok ")));

        // 3. Installed hook modified -> DRIFT
        std::fs::write(repo.join(".git/hooks/pre-push"), "#!/bin/sh\n# old\n").unwrap();
        let drifted = run_case(&cfg);
        assert_eq!(drifted.actions_emitted, 1);
        assert!(drifted
            .lines
            .iter()
            .any(|l| l.contains("pre-push") && l.starts_with("ACTION: git-hooks-drift ")));

        // 4. Unreadable ref baseline -> NO_RESULT (exit 75, never healthy)
        let bad_ref = run_case(&format!(
            "checks:\n  - use: git-hooks-drift\n    repo: \"{repo_str}\"\n    ref: nonexistent-ref\n    hooks: [pre-push]\n"
        ));
        assert!(bad_ref
            .lines
            .iter()
            .any(|l| l.starts_with("NO_RESULT: git-hooks-drift ")));

        // 5. Invalid config refused
        for bad in [
            r#"{"checks":[{"use":"git-hooks-drift","repo":"/tmp"}]}"#,
            r#"{"checks":[{"use":"git-hooks-drift","repo":"/tmp","hooks":["../evil"]}]}"#,
            r#"{"checks":[{"use":"git-hooks-drift","hooks":["pre-push"]}]}"#,
        ] {
            assert!(config_from_json(bad).is_err(), "expected refusal: {bad}");
        }

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn git_ref_sync_checks_behind_ahead_and_promotion_lag() {
        use crate::engine::run_tick;
        use crate::probes::{GlobFileAgeProbe, SubprocessGateRunner};
        use crate::state::OpsState;
        use std::process::Command;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let repo =
            std::env::temp_dir().join(format!("tick-hub-ref-sync-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str], extra_env: &[(&str, &str)]| {
            let mut cmd = Command::new("git");
            cmd.args(args)
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid");
            for (k, v) in extra_env {
                cmd.env(k, v);
            }
            let status = cmd.status().unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q", "-b", "main"], &[]);
        std::fs::write(repo.join("a.txt"), "1\n").unwrap();
        git(&["add", "."], &[]);
        git(&["commit", "-q", "-m", "base"], &[]);
        git(&["checkout", "-q", "-b", "integration"], &[]);

        let repo_str = repo.to_string_lossy();
        let run_case = |yaml: &str| {
            let config = config_from_yaml(yaml).unwrap();
            run_tick(
                &config,
                &OpsState::default(),
                1_000,
                &BTreeMap::new(),
                &SubprocessGateRunner::new(15),
                &GlobFileAgeProbe,
                None,
            )
        };

        // 1. Equal refs -> ok, 0 actions
        let equal = run_case(&format!(
            "checks:\n  - {{use: git-ref-sync, repo: \"{repo_str}\", local_ref: main, remote_ref: integration}}\n"
        ));
        assert_eq!(equal.actions_emitted, 0);
        assert!(equal
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: git-ref-sync ok ")));

        // 2. integration advances with a fresh commit -> behind=1 fires when max_lag_hours unset
        std::fs::write(repo.join("b.txt"), "2\n").unwrap();
        git(&["add", "."], &[]);
        git(&["commit", "-q", "-m", "fresh"], &[]);
        let behind = run_case(&format!(
            "checks:\n  - {{use: git-ref-sync, repo: \"{repo_str}\", local_ref: main, remote_ref: integration}}\n"
        ));
        assert_eq!(behind.actions_emitted, 1);
        assert!(behind
            .lines
            .iter()
            .any(|l| l.starts_with("ACTION: git-ref-sync ") && l.contains("behind=1")));

        // 3. With max_lag_hours=24, a fresh commit does NOT yet fire
        let fresh_lag = run_case(&format!(
            "checks:\n  - {{use: git-ref-sync, repo: \"{repo_str}\", local_ref: main, remote_ref: integration, max_lag_hours: 24}}\n"
        ));
        assert_eq!(fresh_lag.actions_emitted, 0);
        assert!(fresh_lag
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: git-ref-sync ok ")));

        // 4. Backdated unpromoted commit -> lag exceeds max_lag_hours=24 -> fires!
        git(&["checkout", "-q", "-b", "old_branch", "main"], &[]);
        std::fs::write(repo.join("old.txt"), "old\n").unwrap();
        git(&["add", "."], &[]);
        git(
            &["commit", "-q", "-m", "old"],
            &[("GIT_COMMITTER_DATE", "2020-01-01T00:00:00Z")],
        );
        let stale_lag = run_case(&format!(
            "checks:\n  - {{use: git-ref-sync, repo: \"{repo_str}\", local_ref: main, remote_ref: old_branch, max_lag_hours: 24}}\n"
        ));
        assert_eq!(stale_lag.actions_emitted, 1);
        assert!(stale_lag
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: git-ref-sync stale ")));

        // 5. Ahead check: old_branch vs main with max_ahead=0 fires with ahead=1
        let ahead = run_case(&format!(
            "checks:\n  - {{use: git-ref-sync, repo: \"{repo_str}\", local_ref: old_branch, remote_ref: main, max_ahead: 0}}\n"
        ));
        assert_eq!(ahead.actions_emitted, 1);
        assert!(ahead
            .lines
            .iter()
            .any(|l| l.starts_with("ACTION: git-ref-sync ") && l.contains("ahead=1")));

        // 6. Missing ref -> NO_RESULT (exit 75)
        let missing = run_case(&format!(
            "checks:\n  - {{use: git-ref-sync, repo: \"{repo_str}\", local_ref: main, remote_ref: no_such_ref}}\n"
        ));
        assert!(missing
            .lines
            .iter()
            .any(|l| l.starts_with("NO_RESULT: git-ref-sync ")));

        for bad in [
            r#"{"checks":[{"use":"git-ref-sync","repo":"/tmp","local_ref":"main"}]}"#,
            r#"{"checks":[{"use":"git-ref-sync","repo":"/tmp","local_ref":"main","remote_ref":"origin/main","max_lag_hours":0}]}"#,
        ] {
            assert!(config_from_json(bad).is_err(), "expected refusal: {bad}");
        }

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn home_litter_scans_visible_and_flagged_dotfiles_against_allowlist() {
        use crate::engine::run_tick;
        use crate::probes::{GlobFileAgeProbe, SubprocessGateRunner};
        use crate::state::OpsState;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tick-hub-home-litter-{}-{nonce}",
            std::process::id()
        ));
        let fake_home = root.join("home");
        std::fs::create_dir_all(&fake_home).unwrap();
        let allowlist = root.join("allowlist.txt");
        std::fs::write(&allowlist, "# comment\nwork\nDesktop # inline\n").unwrap();
        std::fs::create_dir_all(fake_home.join("work")).unwrap();
        std::fs::write(fake_home.join(".bashrc"), "# ok dotfile\n").unwrap();

        let home_str = fake_home.to_string_lossy();
        let allow_str = allowlist.to_string_lossy();
        let run_case = |yaml: &str| {
            let config = config_from_yaml(yaml).unwrap();
            run_tick(
                &config,
                &OpsState::default(),
                1_000,
                &BTreeMap::new(),
                &SubprocessGateRunner::new(15),
                &GlobFileAgeProbe,
                None,
            )
        };
        let cfg = format!(
            "checks:\n  - use: home-litter\n    home: \"{home_str}\"\n    allowlist: \"{allow_str}\"\n    allowed: [bin]\n    dot_prefixes: [\".ops-\"]\n"
        );

        // 1. Clean -> ok, 0 actions
        let ok = run_case(&cfg);
        assert_eq!(ok.actions_emitted, 0);
        assert!(ok
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: home-litter ok ")));

        // 2. Add unexpected visible file and matching dotfile -> stale + ACTION count=2
        std::fs::write(fake_home.join("stray.tmp"), "x").unwrap();
        std::fs::write(fake_home.join(".ops-leak"), "y").unwrap();
        let dirty = run_case(&cfg);
        assert_eq!(dirty.actions_emitted, 1);
        assert!(dirty
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: home-litter stale ")));
        assert!(dirty.lines.iter().any(|l| {
            l.starts_with("ACTION: home-litter count=2 ")
                && l.contains("stray.tmp")
                && l.contains(".ops-leak")
        }));

        // 3. Missing allowlist file -> NO_RESULT (exit 75)
        let missing = run_case(&format!(
            "checks:\n  - {{use: home-litter, home: \"{home_str}\", allowlist: \"/no-such-allowlist-xyz\"}}\n"
        ));
        assert!(missing
            .lines
            .iter()
            .any(|l| l.starts_with("NO_RESULT: home-litter ")));

        // 4. Invalid config refused
        for bad in [
            r#"{"checks":[{"use":"home-litter"}]}"#,
            r#"{"checks":[{"use":"home-litter","allowed":["work"],"dot_prefixes":["nodot"]}]}"#,
        ] {
            assert!(config_from_json(bad).is_err(), "expected refusal: {bad}");
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rust_toolchain_age_compares_pin_against_dist_manifests() {
        use crate::engine::run_tick;
        use crate::probes::{GlobFileAgeProbe, SubprocessGateRunner};
        use crate::state::OpsState;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("tick-hub-rust-age-{}-{nonce}", std::process::id()));
        let dist = root.join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(
            dist.join("channel-rust-stable.toml"),
            "date = \"2026-12-01\"\n[pkg.rust]\nversion = \"1.92.0 (deadbeef 2026-12-01)\"\n",
        )
        .unwrap();
        std::fs::write(
            dist.join("channel-rust-1.91.0.toml"),
            "date = \"2026-11-01\"\n[pkg.rust]\nversion = \"1.91.0 (aaaa 2026-11-01)\"\n",
        )
        .unwrap();
        std::fs::write(
            dist.join("channel-rust-1.80.0.toml"),
            "date = \"2025-07-01\"\n[pkg.rust]\nversion = \"1.80.0 (bbbb 2025-07-01)\"\n",
        )
        .unwrap();

        let tc = root.join("rust-toolchain.toml");
        let tc_str = tc.to_string_lossy();
        let dist_url = format!("file://{}", dist.to_string_lossy());
        let run_case = |yaml: &str| {
            let config = config_from_yaml(yaml).unwrap();
            run_tick(
                &config,
                &OpsState::default(),
                1_000,
                &BTreeMap::new(),
                &SubprocessGateRunner::new(15),
                &GlobFileAgeProbe,
                None,
            )
        };
        let cfg = format!(
            "checks:\n  - {{use: rust-toolchain-age, toolchain_file: \"{tc_str}\", max_lag_days: 90, dist_url: \"{dist_url}\"}}\n"
        );

        // 1. Fresh pin (30 days lag <= 90) -> ok, 0 actions
        std::fs::write(&tc, "[toolchain]\nchannel = \"1.91.0\"\n").unwrap();
        let ok = run_case(&cfg);
        assert_eq!(ok.actions_emitted, 0);
        assert!(ok
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: rust-toolchain-age ok ") && l.contains("lag 30 days")));

        // 2. Old pin (> 90 days lag) -> stale + ACTION
        std::fs::write(&tc, "[toolchain]\nchannel = \"1.80.0\"\n").unwrap();
        let stale = run_case(&cfg);
        assert_eq!(stale.actions_emitted, 1);
        assert!(stale
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: rust-toolchain-age stale ")));
        assert!(stale
            .lines
            .iter()
            .any(|l| l.starts_with("ACTION: rust-toolchain-age pin=1.80.0 stable=1.92.0 ")));

        // 3. Dated nightly -> lag calculated from nightly date
        std::fs::write(&tc, "[toolchain]\nchannel = \"nightly-2026-11-20\"\n").unwrap();
        let nightly = run_case(&cfg);
        assert_eq!(nightly.actions_emitted, 0);
        assert!(nightly
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: rust-toolchain-age ok ") && l.contains("lag 11 days")));

        // 4. Floating channel ("stable") -> NO_RESULT (exit 75)
        std::fs::write(&tc, "[toolchain]\nchannel = \"stable\"\n").unwrap();
        let floating = run_case(&cfg);
        assert!(floating
            .lines
            .iter()
            .any(|l| l.starts_with("NO_RESULT: rust-toolchain-age ")));

        // 5. Invalid config refused
        for bad in [
            r#"{"checks":[{"use":"rust-toolchain-age"}]}"#,
            r#"{"checks":[{"use":"rust-toolchain-age","toolchain_file":"/tmp/x","max_lag_days":0}]}"#,
        ] {
            assert!(config_from_json(bad).is_err(), "expected refusal: {bad}");
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn systemd_timer_health_detects_missing_active_stale_and_broken_exec() {
        use crate::engine::run_tick;
        use crate::probes::{GlobFileAgeProbe, SubprocessGateRunner};
        use crate::state::OpsState;
        use std::os::unix::fs::PermissionsExt;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tick-hub-timer-health-{}-{nonce}",
            std::process::id()
        ));
        let units = root.join("units");
        std::fs::create_dir_all(&units).unwrap();
        let fake_ctl = root.join("fake-systemctl");
        let existing_bin = root.join("worker-bin");
        std::fs::write(&existing_bin, "#!/bin/sh\nexit 0\n").unwrap();

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let write_ctl = |active: &str, result: &str, stamp: u64, rc: i32| {
            let script = format!(
                "#!/bin/sh\n\
                 if [ \"$2\" = \"is-active\" ]; then echo \"{active}\"; exit 0; fi\n\
                 if [ \"$2\" = \"show\" ]; then\n\
                   if [ {rc} -ne 0 ]; then echo 'dbus down' >&2; exit {rc}; fi\n\
                   echo \"Result={result}\"\n\
                   echo \"ExecMainExitTimestamp=@{stamp}\"\n\
                   exit 0\n\
                 fi\n"
            );
            std::fs::write(&fake_ctl, script).unwrap();
            let mut perms = std::fs::metadata(&fake_ctl).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&fake_ctl, perms).unwrap();
        };

        let units_str = units.to_string_lossy();
        let ctl_str = fake_ctl.to_string_lossy();
        let run_case = |yaml: &str| {
            let config = config_from_yaml(yaml).unwrap();
            run_tick(
                &config,
                &OpsState::default(),
                1_000,
                &BTreeMap::new(),
                &SubprocessGateRunner::new(15),
                &GlobFileAgeProbe,
                None,
            )
        };
        let cfg = format!(
            "checks:\n  - {{use: systemd-timer-health, unit_dir: \"{units_str}\", unit_glob: \"demo-*.timer\", max_age_secs: 600, systemctl: \"{ctl_str}\"}}\n"
        );

        // 1. Missing timer -> HEALTH missing + ERROR + ACTION
        write_ctl("active", "success", now_secs, 0);
        let missing = run_case(&cfg);
        assert_eq!(missing.actions_emitted, 1);
        assert!(missing
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: systemd-timer-health missing ")));
        assert!(missing
            .lines
            .iter()
            .any(|l| l.starts_with("ERROR: systemd-timer-health: ")));

        // 2. Active + fresh + valid ExecStart -> ok, 0 actions
        std::fs::write(units.join("demo-hygiene.timer"), "[Timer]\n").unwrap();
        std::fs::write(
            units.join("demo-hygiene.service"),
            format!("[Service]\nExecStart={} --apply\n", existing_bin.display()),
        )
        .unwrap();
        let ok = run_case(&cfg);
        assert_eq!(ok.actions_emitted, 0);
        assert!(ok
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: systemd-timer-health ok ")));

        // 3. Stale timestamp + inactive -> stale + ERROR + ACTION
        write_ctl("inactive", "exit-code", now_secs.saturating_sub(3600), 0);
        let stale = run_case(&cfg);
        assert_eq!(stale.actions_emitted, 1);
        assert!(stale
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: systemd-timer-health stale ")
                && l.contains("is inactive")
                && l.contains("last result exit-code")));

        // 4. Missing ExecStart binary -> stale
        write_ctl("active", "success", now_secs, 0);
        std::fs::write(
            units.join("demo-hygiene.service"),
            "[Service]\nExecStart=/no/such/binary --apply\n",
        )
        .unwrap();
        let bad_bin = run_case(&cfg);
        assert_eq!(bad_bin.actions_emitted, 1);
        assert!(bad_bin
            .lines
            .iter()
            .any(|l| l.contains("missing binary /no/such/binary")));

        // 5. systemctl error -> NO_RESULT (exit 75)
        write_ctl("active", "success", now_secs, 1);
        let err = run_case(&cfg);
        assert!(err
            .lines
            .iter()
            .any(|l| l.starts_with("NO_RESULT: systemd-timer-health ")));

        // 6. Bad config refused
        for bad in [
            r#"{"checks":[{"use":"systemd-timer-health"}]}"#,
            r#"{"checks":[{"use":"systemd-timer-health","unit_glob":"../bad.timer"}]}"#,
            r#"{"checks":[{"use":"systemd-timer-health","unit_glob":"a.timer","max_age_secs":0}]}"#,
        ] {
            assert!(config_from_json(bad).is_err(), "expected refusal: {bad}");
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn status_file_stall_tracks_fresh_terminal_stalled_and_exempt_lanes() {
        use crate::engine::run_tick;
        use crate::probes::{GlobFileAgeProbe, SubprocessGateRunner};
        use crate::state::OpsState;
        use std::process::Command;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tick-hub-status-stall-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();

        let fresh = root.join("fresh.status");
        let done = root.join("done.status");
        let stalled = root.join("stalled.status");
        let queued = root.join("queued.status");
        std::fs::write(&fresh, "working on step 1\n").unwrap();
        std::fs::write(&done, "DONE\n").unwrap();
        std::fs::write(&stalled, "stuck waiting\n").unwrap();
        std::fs::write(&queued, "waiting for validate queue\n").unwrap();

        // Backdate done, stalled, queued mtimes to 2020
        for p in [&done, &stalled, &queued] {
            let st = Command::new("touch")
                .args(["-d", "2020-01-01T00:00:00Z"])
                .arg(p)
                .status()
                .unwrap();
            assert!(st.success());
        }

        let manifest = root.join("lanes.json");
        let manifest_body = serde_json::json!([
            {"label": "fresh-lane", "path": fresh.to_string_lossy(), "slot": "s1"},
            {"label": "done-lane", "path": done.to_string_lossy(), "slot": "s2"},
            {"label": "stalled-lane", "path": stalled.to_string_lossy(), "slot": "s3"},
            {"label": "queued-lane", "path": queued.to_string_lossy(), "slot": "s4"},
            {"label": "missing-lane", "path": root.join("missing.status").to_string_lossy(), "slot": "s5"}
        ]);
        std::fs::write(&manifest, manifest_body.to_string()).unwrap();

        let cfg = format!(
            "checks:\n  - use: status-file-stall\n    manifest: \"{}\"\n    threshold_secs: 3600\n    exempt_cmd: '[ \"$TICK_HUB_STALL_SLOT\" = \"s4\" ] && echo queued-position-1'\n",
            manifest.to_string_lossy()
        );
        let config = config_from_yaml(&cfg).unwrap();
        let result = run_tick(
            &config,
            &OpsState::default(),
            1_000,
            &BTreeMap::new(),
            &SubprocessGateRunner::new(15),
            &GlobFileAgeProbe,
            None,
        );
        assert_eq!(result.actions_emitted, 1, "{:?}", result.lines);
        assert!(result
            .lines
            .iter()
            .any(|l| l.starts_with("ACTION: lane-stalled label=\"stalled-lane\"")));
        assert!(result
            .lines
            .iter()
            .any(|l| l.contains("queued-lane") && l.contains("exempt: queued-position-1")));
        assert!(result.lines.iter().any(|l| {
            l.starts_with("HEALTH: status-file-stall stale ")
                && l.contains("watched=5 stalled=1 fresh=1 terminal=1 missing=1 exempt=1")
        }));

        // Missing manifest -> NO_RESULT
        let bad_cfg = config_from_yaml(
            "checks:\n  - {use: status-file-stall, manifest: \"/no-such-manifest-xyz.json\"}\n",
        )
        .unwrap();
        let bad_res = run_tick(
            &bad_cfg,
            &OpsState::default(),
            1_000,
            &BTreeMap::new(),
            &SubprocessGateRunner::new(15),
            &GlobFileAgeProbe,
            None,
        );
        assert!(bad_res
            .lines
            .iter()
            .any(|l| l.starts_with("NO_RESULT: status-file-stall ")));

        for bad in [
            r#"{"checks":[{"use":"status-file-stall"}]}"#,
            r#"{"checks":[{"use":"status-file-stall","glob":"/tmp/*.s","threshold_secs":0}]}"#,
        ] {
            assert!(config_from_json(bad).is_err(), "expected refusal: {bad}");
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn git_submodule_pin_detects_matching_drifted_and_non_gitlink_paths() {
        use crate::engine::run_tick;
        use crate::probes::{GlobFileAgeProbe, SubprocessGateRunner};
        use crate::state::OpsState;
        use std::process::Command;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tick-hub-submod-pin-{}-{nonce}",
            std::process::id()
        ));
        let sub_origin = root.join("sub-origin");
        let super_repo = root.join("super");
        std::fs::create_dir_all(&sub_origin).unwrap();
        std::fs::create_dir_all(&super_repo).unwrap();

        let git_in = |dir: &std::path::Path, args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} in {} failed", dir.display());
        };

        git_in(&sub_origin, &["init", "-q", "-b", "main"]);
        std::fs::write(sub_origin.join("a.txt"), "v1\n").unwrap();
        git_in(&sub_origin, &["add", "."]);
        git_in(&sub_origin, &["commit", "-q", "-m", "v1"]);

        git_in(&super_repo, &["init", "-q", "-b", "main"]);
        git_in(
            &super_repo,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                &sub_origin.to_string_lossy(),
                "libs/sub",
            ],
        );
        git_in(&super_repo, &["commit", "-q", "-m", "pin sub"]);

        let repo_str = super_repo.to_string_lossy();
        let run_case = |yaml: &str| {
            let config = config_from_yaml(yaml).unwrap();
            run_tick(
                &config,
                &OpsState::default(),
                1_000,
                &BTreeMap::new(),
                &SubprocessGateRunner::new(15),
                &GlobFileAgeProbe,
                None,
            )
        };
        let cfg = format!(
            "checks:\n  - {{use: git-submodule-pin, repo: \"{repo_str}\", submodule: \"libs/sub\"}}\n"
        );

        // 1. Matches pin -> ok, 0 actions
        let ok = run_case(&cfg);
        assert_eq!(ok.actions_emitted, 0, "{:?}", ok.lines);
        assert!(ok
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: git-submodule-pin ok ")));

        // 2. Advance submodule checkout without updating superproject pin -> stale + ACTION
        let sub_dir = super_repo.join("libs/sub");
        std::fs::write(sub_dir.join("b.txt"), "v2\n").unwrap();
        git_in(&sub_dir, &["add", "."]);
        git_in(&sub_dir, &["commit", "-q", "-m", "v2"]);
        let drifted = run_case(&cfg);
        assert_eq!(drifted.actions_emitted, 1, "{:?}", drifted.lines);
        assert!(drifted
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: git-submodule-pin stale ")));
        assert!(drifted
            .lines
            .iter()
            .any(|l| l.starts_with("ACTION: git-submodule-pin submodule=libs/sub ")));

        // 3. Non-gitlink path -> NO_RESULT (exit 75)
        let bad_sub = run_case(&format!(
            "checks:\n  - {{use: git-submodule-pin, repo: \"{repo_str}\", submodule: \".gitmodules\"}}\n"
        ));
        assert!(bad_sub
            .lines
            .iter()
            .any(|l| l.starts_with("NO_RESULT: git-submodule-pin ")));

        for bad in [
            r#"{"checks":[{"use":"git-submodule-pin","repo":"/tmp"}]}"#,
            r#"{"checks":[{"use":"git-submodule-pin","repo":"/tmp","submodule":"../escape"}]}"#,
        ] {
            assert!(config_from_json(bad).is_err(), "expected refusal: {bad}");
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn git_pack_count_reports_ok_warn_error_and_missing_repo() {
        use crate::engine::run_tick;
        use crate::probes::{GlobFileAgeProbe, SubprocessGateRunner};
        use crate::state::OpsState;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tick-hub-pack-count-{}-{nonce}",
            std::process::id()
        ));
        let repo_a = root.join("runner-a");
        let pack_dir = repo_a.join(".git/objects/pack");
        std::fs::create_dir_all(&pack_dir).unwrap();
        std::fs::write(pack_dir.join("pack-1.pack"), b"").unwrap();

        let run_case = |yaml: &str| {
            let config = config_from_yaml(yaml).unwrap();
            run_tick(
                &config,
                &OpsState::default(),
                1_000,
                &BTreeMap::new(),
                &SubprocessGateRunner::new(15),
                &GlobFileAgeProbe,
                None,
            )
        };
        let cfg = format!(
            "checks:\n  - {{use: git-pack-count, repos: [\"{}\"], warn_packs: 2, error_packs: 4}}\n",
            repo_a.to_string_lossy()
        );

        // 1. 1 pack <= warn(2) -> ok, 0 actions
        let ok = run_case(&cfg);
        assert_eq!(ok.actions_emitted, 0);
        assert!(ok
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: git-pack-count ok ") && l.contains("runner-a=1")));

        // 2. 3 packs -> ok HEALTH + NOTE (> warn)
        for i in 2..=3 {
            std::fs::write(pack_dir.join(format!("pack-{i}.pack")), b"").unwrap();
        }
        let warn = run_case(&cfg);
        assert_eq!(warn.actions_emitted, 0);
        assert!(warn
            .lines
            .iter()
            .any(|l| l.starts_with("NOTE: git-pack-count: runner-a has 3 git packs")));

        // 3. 5 packs -> stale HEALTH + ERROR + ACTION
        for i in 4..=5 {
            std::fs::write(pack_dir.join(format!("pack-{i}.pack")), b"").unwrap();
        }
        let err = run_case(&cfg);
        assert_eq!(err.actions_emitted, 1);
        assert!(err
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: git-pack-count stale ")));
        assert!(err
            .lines
            .iter()
            .any(|l| l.starts_with("ERROR: git-pack-count: runner-a has 5 git packs")));
        assert!(err
            .lines
            .iter()
            .any(|l| l.starts_with("ACTION: git-pack-count repo=\"runner-a\" packs=5")));

        // 4. Missing explicit repo -> NO_RESULT (exit 75)
        let missing =
            run_case("checks:\n  - {use: git-pack-count, repos: [\"/no-such-git-repo-xyz\"]}\n");
        assert!(missing
            .lines
            .iter()
            .any(|l| l.starts_with("NO_RESULT: git-pack-count ")));

        for bad in [
            r#"{"checks":[{"use":"git-pack-count"}]}"#,
            r#"{"checks":[{"use":"git-pack-count","glob":"/tmp/*","warn_packs":50,"error_packs":50}]}"#,
        ] {
            assert!(config_from_json(bad).is_err(), "expected refusal: {bad}");
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn symlink_dir_sync_detects_ok_missing_dangling_and_note_severity() {
        use crate::engine::run_tick;
        use crate::probes::{GlobFileAgeProbe, SubprocessGateRunner};
        use crate::state::OpsState;
        use std::os::unix::fs::symlink;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tick-hub-symlink-sync-{}-{nonce}",
            std::process::id()
        ));
        let src = root.join("src");
        let dst = root.join("dst");
        std::fs::create_dir_all(src.join("skill-a")).unwrap();
        std::fs::create_dir_all(src.join("skill-b")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        symlink(src.join("skill-a"), dst.join("skill-a")).unwrap();
        symlink(src.join("skill-b"), dst.join("skill-b")).unwrap();

        let run_case = |yaml: &str| {
            let config = config_from_yaml(yaml).unwrap();
            run_tick(
                &config,
                &OpsState::default(),
                1_000,
                &BTreeMap::new(),
                &SubprocessGateRunner::new(15),
                &GlobFileAgeProbe,
                None,
            )
        };
        let src_str = src.to_string_lossy();
        let dst_str = dst.to_string_lossy();

        // 1. All synced -> ok, 0 actions
        let ok = run_case(&format!(
            "checks:\n  - {{use: symlink-dir-sync, source_dir: \"{src_str}\", target_dir: \"{dst_str}\"}}\n"
        ));
        assert_eq!(ok.actions_emitted, 0);
        assert!(ok
            .lines
            .iter()
            .any(|l| l.starts_with("HEALTH: symlink-dir-sync ok ")));

        // 2. Add missing entry in src and dangling symlink in dst -> action severity
        std::fs::create_dir_all(src.join("skill-c")).unwrap();
        symlink(root.join("gone"), dst.join("stale-link")).unwrap();
        let drift = run_case(&format!(
            "checks:\n  - {{use: symlink-dir-sync, source_dir: \"{src_str}\", target_dir: \"{dst_str}\"}}\n"
        ));
        assert_eq!(drift.actions_emitted, 1);
        assert!(drift
            .lines
            .iter()
            .any(|l| l.starts_with("ACTION: symlink-dir-sync missing=1 dangling=1 ")));

        // 3. Note severity emits NOTE instead of ACTION
        let note_only = run_case(&format!(
            "checks:\n  - {{use: symlink-dir-sync, source_dir: \"{src_str}\", target_dir: \"{dst_str}\", severity: note}}\n"
        ));
        assert_eq!(note_only.actions_emitted, 0);
        assert!(note_only
            .lines
            .iter()
            .any(|l| l
                .starts_with("NOTE: symlink-dir-sync: missing=[skill-c] dangling=[stale-link]")));

        // 4. Missing source_dir -> NO_RESULT
        let missing_dir = run_case(&format!(
            "checks:\n  - {{use: symlink-dir-sync, source_dir: \"/no-such-dir-xyz\", target_dir: \"{dst_str}\"}}\n"
        ));
        assert!(missing_dir
            .lines
            .iter()
            .any(|l| l.starts_with("NO_RESULT: symlink-dir-sync ")));

        for bad in [
            r#"{"checks":[{"use":"symlink-dir-sync","source_dir":"/tmp"}]}"#,
            r#"{"checks":[{"use":"symlink-dir-sync","source_dir":"/tmp","target_dir":"/tmp","severity":"fatal"}]}"#,
        ] {
            assert!(config_from_json(bad).is_err(), "expected refusal: {bad}");
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
