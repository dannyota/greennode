use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Read;

use clap::{ArgMatches, parser::ValueSource};
use serde_json::{Value, value::RawValue};

use super::op::Field;
use super::render::decode_string;

pub(crate) mod file;
pub(crate) use file::document_text;
#[cfg(any(test, feature = "test-support"))]
pub(crate) mod origin;

pub type FlagSetter<T> = fn(&mut T, &ArgMatches) -> Result<(), ()>;
pub type ProjectSetter<T> = fn(&mut T, &str);
pub type InputGuard<T> = fn(&T, &ArgMatches) -> Result<(), InputError>;
#[derive(Clone, Copy)]
pub(crate) struct JsonNormalization {
    pub(crate) normalize: fn(&[u8]) -> Result<Vec<u8>, InputError>,
    pub(crate) field_shape: fn(&str) -> JsonShape,
}
#[derive(Clone, Copy)]
pub(crate) struct JsonChecks {
    pub(crate) custom_keys: bool,
    pub(crate) validate: fn(&[u8]) -> Result<(), InputError>,
    pub(crate) read_error: fn(InputError) -> InputError,
    pub(crate) normalize: Option<JsonNormalization>,
}
pub type ArgvGuard = fn(&ArgMatches, Option<&str>) -> Result<(), InputError>;

#[derive(Clone, Copy)]
pub enum Requirement<T> {
    Optional,
    Presence,
    Nonzero(fn(&T) -> bool),
}

pub struct InputField<T> {
    pub json_name: &'static str,
    pub flag: Option<Field>,
    pub secret: bool,
    pub nullable: bool,
    pub set_json: JsonSetter<T>,
    pub set_flag: Option<FlagSetter<T>>,
    pub requirement: Requirement<T>,
}

impl<T> InputField<T> {
    fn meets_requirement(&self, input: &ParsedOperationInput<T>) -> bool {
        match self.requirement {
            Requirement::Optional => true,
            Requirement::Presence => input.present.contains(self.json_name),
            Requirement::Nonzero(check) => check(&input.value),
        }
    }
}

pub enum JsonSetter<T> {
    Value(fn(&mut T, Value) -> Result<(), ()>),
    Raw(fn(&mut T, &RawValue) -> Result<(), ()>),
    Structured(JsonShape, fn(&mut T, &RawValue) -> Result<(), ()>),
}

impl<T> JsonSetter<T> {
    fn set(&self, target: &mut T, raw: &RawValue) -> Result<(), InputError> {
        const INVALID: InputError = InputError("--cli-input-json: invalid field");
        match self {
            Self::Value(set) => set(target, raw_value(raw).map_err(|_| INVALID)?),
            Self::Raw(set) | Self::Structured(_, set) => set(target, raw),
        }
        .map_err(|_| INVALID)
    }
}

pub struct InputDescriptor<T: 'static> {
    pub defaults: fn() -> T,
    pub fields: &'static [InputField<T>],
    pub allow_json: bool,
    pub allow_query: bool,
    pub project_binding: Option<(&'static str, ProjectSetter<T>)>,
    pub pre_guard: Option<ArgvGuard>,
    pub guard: Option<InputGuard<T>>,
}

pub(crate) trait DescriptorValidation: Sync {
    fn validate(&self) -> Result<(), InputError>;
}

impl<T> DescriptorValidation for InputDescriptor<T> {
    fn validate(&self) -> Result<(), InputError> {
        validate_descriptor(self)
    }
}

impl std::fmt::Debug for dyn DescriptorValidation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("InputDescriptor")
            .finish_non_exhaustive()
    }
}

pub struct ParsedOperationInput<T> {
    pub value: T,
    pub present: HashSet<&'static str>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct InputError(pub &'static str);

pub fn parse<T: 'static>(
    descriptor: &InputDescriptor<T>,
    matches: &ArgMatches,
    json: Option<&str>,
    project: Option<&str>,
) -> Result<ParsedOperationInput<T>, InputError> {
    before_input(descriptor, matches, json)?;
    let input = merge(descriptor, matches, json, project)?;
    check_guards(descriptor, &input, matches)?;
    Ok(input)
}

pub(crate) fn before_input<T>(
    descriptor: &InputDescriptor<T>,
    matches: &ArgMatches,
    json: Option<&str>,
) -> Result<(), InputError> {
    if json.is_some_and(|raw| {
        !raw.starts_with("file://") && greennode_sdk::json_intake::has_reserved_key(raw.as_bytes())
    }) {
        return Err(InputError("--cli-input-json: invalid JSON object"));
    }
    if let Some(guard) = descriptor.pre_guard {
        guard(matches, json)?;
    }
    Ok(())
}

pub(crate) fn merge<T>(
    descriptor: &InputDescriptor<T>,
    matches: &ArgMatches,
    json: Option<&str>,
    project: Option<&str>,
) -> Result<ParsedOperationInput<T>, InputError> {
    merge_checked(descriptor, matches, json, project, None)
}

pub(crate) fn merge_checked<T>(
    descriptor: &InputDescriptor<T>,
    matches: &ArgMatches,
    json: Option<&str>,
    project: Option<&str>,
    checks: Option<JsonChecks>,
) -> Result<ParsedOperationInput<T>, InputError> {
    let mut value = (descriptor.defaults)();
    let mut present = HashSet::new();
    if let Some(raw) = json.filter(|raw| !raw.is_empty()) {
        if !descriptor.allow_json {
            return Err(InputError("--cli-input-json is disabled"));
        }
        let bytes = read_input(raw).map_err(|error| match checks {
            Some(checks) => (checks.read_error)(error),
            None => error,
        })?;
        let text = document_text(&bytes);
        if greennode_sdk::json_intake::has_reserved_key(text.as_bytes()) {
            return Err(InputError("--cli-input-json: invalid JSON object"));
        }
        if !checks.is_some_and(|checks| checks.custom_keys)
            && let Ok(raw) = serde_json::from_str::<&RawValue>(&text)
        {
            validate_unique_keys(raw, |key| {
                let field = matching_field(descriptor.fields, key, |field| field.json_name)?;
                let shape = match field.set_json {
                    JsonSetter::Structured(shape, _) => shape,
                    _ => checks
                        .and_then(|checks| checks.normalize)
                        .map_or(JsonShape::Any, |codec| (codec.field_shape)(field.json_name)),
                };
                Some((field.json_name, shape))
            })
            .map_err(|error| match error {
                DuplicateKey::Key => InputError("--cli-input-json: duplicate or invalid JSON key"),
                DuplicateKey::Field => InputError("--cli-input-json: duplicate JSON field"),
            })?;
        }
        let bytes = if let Some(checks) = checks {
            let typed = match typed_document_text(&text) {
                Ok(typed) => typed,
                Err(()) => {
                    (checks.validate)(text.as_bytes())?;
                    return Err(InputError("--cli-input-json: invalid JSON object"));
                }
            };
            (checks.validate)(typed.as_bytes())?;
            if let Some(normalize) = checks.normalize {
                (normalize.normalize)(text.as_bytes())?
            } else {
                text.into_bytes()
            }
        } else {
            text.into_bytes()
        };
        let input = document_fields(&bytes)
            .map_err(|_| InputError("--cli-input-json: invalid JSON object"))?;
        if let Some(input) = input {
            for (name, raw) in input {
                let field = descriptor
                    .fields
                    .iter()
                    .find(|field| !name.is_empty() && field.json_name == name)
                    .ok_or(InputError("--cli-input-json: unknown field"))?;
                if field.secret {
                    return Err(InputError("--cli-input-json: secret field is forbidden"));
                }
                let is_null = raw.get() == "null";
                if field.nullable || !is_null {
                    field.set_json.set(&mut value, raw)?;
                }
                if !is_null {
                    #[cfg(any(test, feature = "test-support"))]
                    origin::json(field, raw);
                    present.insert(field.json_name);
                }
            }
        }
    }
    for field in descriptor.fields {
        if let Some(flag) = field.flag
            && matches.value_source(flag.name) == Some(ValueSource::CommandLine)
        {
            let setter = field.set_flag.ok_or(InputError("invalid flag binding"))?;
            setter(&mut value, matches).map_err(|_| InputError("invalid flag value"))?;
            #[cfg(any(test, feature = "test-support"))]
            origin::flag(field, matches, flag.name);
            if !field.json_name.is_empty() {
                present.insert(field.json_name);
            }
        }
    }
    let mut input = ParsedOperationInput { value, present };
    if let Some((name, setter)) = descriptor.project_binding {
        if let Some(project) = project.filter(|project| !project.is_empty()) {
            setter(&mut input.value, project);
            input.present.insert(name);
        }
        let field = descriptor
            .fields
            .iter()
            .find(|field| field.json_name == name)
            .ok_or(InputError("invalid project binding"))?;
        if !field.meets_requirement(&input) {
            return Err(InputError("--project-id is required"));
        }
    }
    Ok(input)
}

pub(crate) fn check_guards<T>(
    descriptor: &InputDescriptor<T>,
    input: &ParsedOperationInput<T>,
    matches: &ArgMatches,
) -> Result<(), InputError> {
    if !descriptor.allow_query
        && matches.try_contains_id("query").unwrap_or(false)
        && matches.value_source("query") == Some(ValueSource::CommandLine)
    {
        return Err(InputError("--query is disabled"));
    }
    if let Some(guard) = descriptor.guard {
        guard(&input.value, matches)?;
    }
    Ok(())
}

pub fn validate_descriptor<T: 'static>(descriptor: &InputDescriptor<T>) -> Result<(), InputError> {
    let mut names = HashSet::new();
    let mut flags = HashSet::new();
    for field in descriptor.fields {
        let valid_name = if field.json_name.is_empty() {
            field.flag.is_some() && matches!(field.requirement, Requirement::Optional)
        } else {
            names.insert(field.json_name)
        };
        if !valid_name {
            return Err(InputError("duplicate or empty input field"));
        }
        if field.secret && (field.flag.is_some() || field.set_flag.is_some()) {
            return Err(InputError("secret has ordinary flag"));
        }
        if field.flag.is_some() != field.set_flag.is_some() {
            return Err(InputError("invalid flag binding"));
        }
        if let Some(flag) = field.flag
            && (!flags.insert(flag.name)
                || flag.name == "cli-input-json"
                || crate::services::GLOBAL_FLAGS.contains(&flag.name))
        {
            return Err(InputError("duplicate or reserved flag"));
        }
    }
    if let Some((field, _)) = descriptor.project_binding
        && !descriptor.fields.iter().any(|item| {
            !field.is_empty()
                && item.json_name == field
                && !item.secret
                && !matches!(item.requirement, Requirement::Presence)
        })
    {
        return Err(InputError("invalid project binding"));
    }
    Ok(())
}

pub fn check_required<T: 'static>(
    descriptor: &InputDescriptor<T>,
    input: &ParsedOperationInput<T>,
) -> Result<(), InputError> {
    for field in descriptor.fields {
        if !field.meets_requirement(input) {
            return Err(InputError(
                field.flag.map_or(field.json_name, |flag| flag.name),
            ));
        }
    }
    Ok(())
}

struct RawMembers<'a>(Vec<(String, &'a serde_json::value::RawValue)>);

impl<'de> serde::Deserialize<'de> for RawMembers<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Members;
        impl<'de> serde::de::Visitor<'de> for Members {
            type Value = RawMembers<'de>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Self::Value, M::Error> {
                let mut members = Vec::new();
                while let Some((key, value)) = map.next_entry::<&RawValue, &RawValue>()? {
                    let key = input_string(key.get()).map_err(serde::de::Error::custom)?;
                    members.push((key, value));
                }
                Ok(RawMembers(members))
            }
        }
        deserializer.deserialize_map(Members)
    }
}

pub(crate) fn raw_members(raw: &RawValue) -> Result<Vec<(String, &RawValue)>, ()> {
    let RawMembers(members) = serde_json::from_str(raw.get()).map_err(|_| ())?;
    Ok(members)
}

pub(crate) fn document_fields(
    bytes: &[u8],
) -> serde_json::Result<Option<HashMap<String, &RawValue>>> {
    let document: Option<RawMembers<'_>> = serde_json::from_slice(bytes)?;
    Ok(document.map(|RawMembers(members)| members.into_iter().collect()))
}

pub(crate) enum DuplicateKey {
    Key,
    Field,
}

#[derive(Clone, Copy)]
pub enum JsonShape {
    Any,
    Object(&'static dyn JsonObject),
    ObjectArray(&'static dyn JsonObject),
}

pub trait JsonObject: Sync {
    fn member(&self, key: &str) -> Option<(&'static str, JsonShape)>;
}

struct ObjectKeys {
    schema: Option<&'static dyn JsonObject>,
    exact: HashSet<String>,
    assigned: HashSet<&'static str>,
    child: JsonShape,
}

impl ObjectKeys {
    fn check(
        &mut self,
        key: String,
        field: Option<(&'static str, JsonShape)>,
    ) -> Result<(), DuplicateKey> {
        if !self.exact.insert(key) {
            return Err(DuplicateKey::Key);
        }
        self.child = JsonShape::Any;
        if let Some((name, shape)) = field {
            if !self.assigned.insert(name) {
                return Err(DuplicateKey::Field);
            }
            self.child = shape;
        }
        Ok(())
    }
}

enum KeyScope {
    Object(ObjectKeys),
    Array(JsonShape),
}

impl KeyScope {
    fn child(&self) -> JsonShape {
        match self {
            Self::Object(keys) => keys.child,
            Self::Array(shape) => *shape,
        }
    }
}

pub(crate) fn validate_unique_keys(
    raw: &RawValue,
    root_field: impl Fn(&str) -> Option<(&'static str, JsonShape)>,
) -> Result<(), DuplicateKey> {
    let text = raw.get();
    let mut containers: Vec<KeyScope> = Vec::new();
    let mut quoted = None;
    let mut escaped = false;
    for (index, character) in text.char_indices() {
        if let Some(start) = quoted {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                quoted = None;
                let root = containers.len() == 1;
                if let Some(KeyScope::Object(keys)) = containers.last_mut()
                    && text.as_bytes()[index + 1..]
                        .trim_ascii_start()
                        .starts_with(b":")
                {
                    let key = input_string(&text[start..=index]).map_err(|_| DuplicateKey::Key)?;
                    let field = if root {
                        root_field(&key)
                    } else {
                        keys.schema.and_then(|schema| schema.member(&key))
                    };
                    keys.check(key, field)?;
                }
            }
            continue;
        }
        match character {
            '"' => quoted = Some(index),
            '{' => {
                let schema = match containers.last().map(KeyScope::child) {
                    Some(JsonShape::Object(schema)) => Some(schema),
                    _ => None,
                };
                containers.push(KeyScope::Object(ObjectKeys {
                    schema,
                    exact: HashSet::new(),
                    assigned: HashSet::new(),
                    child: JsonShape::Any,
                }));
            }
            '[' => {
                let element = match containers.last().map(KeyScope::child) {
                    Some(JsonShape::ObjectArray(schema)) => JsonShape::Object(schema),
                    _ => JsonShape::Any,
                };
                containers.push(KeyScope::Array(element));
            }
            '}' | ']' => {
                containers.pop();
            }
            _ => {}
        }
    }
    Ok(())
}

fn matching_field<'a, T>(
    fields: &'a [T],
    key: &str,
    name: impl Fn(&T) -> &'static str,
) -> Option<&'a T> {
    let mut fields = fields.iter().filter(|field| !name(field).is_empty());
    fields
        .clone()
        .find(|field| name(field) == key)
        .or_else(|| fields.find(|field| greennode_sdk::go_case::go_equal_fold(key, name(field))))
}

type NestedSetter<T> = fn(&mut T, &RawValue) -> Result<(), ()>;

pub(crate) struct NestedField<T> {
    name: &'static str,
    set: NestedSetter<T>,
    skip_null: bool,
    shape: JsonShape,
}

impl<T> NestedField<T> {
    pub(crate) const fn scalar(name: &'static str, set: NestedSetter<T>) -> Self {
        Self {
            name,
            set,
            skip_null: true,
            shape: JsonShape::Any,
        }
    }

    pub(crate) const fn nullable(name: &'static str, set: NestedSetter<T>) -> Self {
        Self {
            name,
            set,
            skip_null: false,
            shape: JsonShape::Any,
        }
    }

    pub(crate) const fn with_shape(mut self, shape: JsonShape) -> Self {
        self.shape = shape;
        self
    }
}

impl<T, const N: usize> JsonObject for [NestedField<T>; N] {
    fn member(&self, key: &str) -> Option<(&'static str, JsonShape)> {
        matching_field(self, key, |field| field.name).map(|field| (field.name, field.shape))
    }
}

pub(crate) fn decode_struct<T>(
    raw: &RawValue,
    mut target: T,
    fields: &[NestedField<T>],
) -> Result<T, ()> {
    if raw.get() == "null" {
        return Ok(target);
    }
    let mut first_error = Ok(());
    for (key, raw) in raw_members(raw)? {
        let result = matching_field(fields, &key, |field| field.name)
            .ok_or(())
            .and_then(|field| {
                if field.skip_null && raw.get() == "null" {
                    return Ok(());
                }
                (field.set)(&mut target, raw)
            });
        first_error = first_error.and(result);
    }
    first_error.map(|()| target)
}

pub(crate) fn decode_list<T>(
    raw: &RawValue,
    decode: impl Fn(&RawValue) -> Result<T, ()>,
) -> Result<Vec<T>, ()> {
    let items: Option<Vec<&RawValue>> = serde_json::from_str(raw.get()).map_err(|_| ())?;
    items.unwrap_or_default().into_iter().map(decode).collect()
}

pub(crate) fn decode_strings(raw: &RawValue) -> Result<Vec<String>, ()> {
    decode_list(raw, |item| {
        Ok(decode_member::<Option<String>>(item)?.unwrap_or_default())
    })
}

pub(crate) fn decode_member<T: serde::de::DeserializeOwned>(raw: &RawValue) -> Result<T, ()> {
    if let Ok(value) = serde_json::from_str(raw.get()) {
        return Ok(value);
    }
    if let Cow::Owned(typed) = typed_document_text(raw.get())? {
        return serde_json::from_str(&typed).map_err(|_| ());
    }
    Err(())
}

pub(crate) fn decode_integer(raw: &RawValue) -> Result<i64, ()> {
    if raw.get() == "-0" {
        return Ok(0);
    }
    decode_member(raw)
}

fn raw_value(raw: &serde_json::value::RawValue) -> Result<Value, serde_json::Error> {
    raw_value_at(raw, 128)
}

fn raw_value_at(
    raw: &serde_json::value::RawValue,
    depth: usize,
) -> Result<Value, serde_json::Error> {
    if depth == 0 {
        return Err(serde::de::Error::custom("JSON nesting limit exceeded"));
    }
    match raw.get().as_bytes().first() {
        Some(b'{') => {
            let RawMembers(members) = serde_json::from_str(raw.get())?;
            let mut object = serde_json::Map::with_capacity(members.len());
            for (name, raw) in members {
                object.insert(name, raw_value_at(raw, depth - 1)?);
            }
            Ok(Value::Object(object))
        }
        Some(b'[') => serde_json::from_str::<Vec<&serde_json::value::RawValue>>(raw.get())?
            .into_iter()
            .map(|value| raw_value_at(value, depth - 1))
            .collect::<Result<_, _>>()
            .map(Value::Array),
        Some(b'"') => input_string(raw.get()).map(Value::String),
        _ => serde_json::from_str(raw.get()),
    }
}

fn input_string(raw: &str) -> serde_json::Result<String> {
    serde_json::from_str(raw).or_else(|error| decode_string(raw).map_err(|_| error))
}

fn typed_document_text(text: &str) -> Result<Cow<'_, str>, ()> {
    let mut normalized = String::new();
    let mut copied = 0;
    let mut quoted = None;
    let mut escaped = false;
    for (index, byte) in text.bytes().enumerate() {
        if escaped {
            escaped = false;
        } else if quoted.is_some() && byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            if let Some(start) = quoted.take() {
                let raw = text.get(start..=index).ok_or(())?;
                if raw.contains("\\u") && serde_json::from_str::<String>(raw).is_err() {
                    let value = decode_string(raw).map_err(|_| ())?;
                    normalized.push_str(text.get(copied..start).ok_or(())?);
                    normalized.push_str(&serde_json::to_string(&value).map_err(|_| ())?);
                    copied = index + 1;
                }
            } else {
                quoted = Some(index);
            }
        }
    }
    if copied == 0 {
        return Ok(Cow::Borrowed(text));
    }
    normalized.push_str(text.get(copied..).ok_or(())?);
    Ok(Cow::Owned(normalized))
}

fn read_input(raw: &str) -> Result<Vec<u8>, InputError> {
    let Some(path) = raw.strip_prefix("file://") else {
        return Ok(raw.as_bytes().to_vec());
    };
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(target_os = "linux")]
        const NONBLOCK: i32 = 0x800;
        #[cfg(not(target_os = "linux"))]
        const NONBLOCK: i32 = 0x4;
        options.custom_flags(NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|_| InputError("--cli-input-json: cannot open file"))?;
    if !file
        .metadata()
        .map_err(|_| InputError("--cli-input-json: cannot inspect file"))?
        .is_file()
    {
        return Err(InputError("--cli-input-json: file must be regular"));
    }
    let mut bytes = Vec::new();
    file.take((1 << 20) + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| InputError("--cli-input-json: cannot read file"))?;
    if bytes.len() > 1 << 20 {
        return Err(InputError("--cli-input-json: file too large"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{Arg, Command};

    #[derive(Default)]
    struct Staged {
        name: String,
    }
    fn json_name(input: &mut Staged, value: Value) -> Result<(), ()> {
        input.name = value.as_str().ok_or(())?.to_owned();
        Ok(())
    }
    fn flag_name(input: &mut Staged, matches: &ArgMatches) -> Result<(), ()> {
        input.name = matches.get_one::<String>("name").ok_or(())?.clone();
        Ok(())
    }
    const FIELDS: &[InputField<Staged>] = &[
        InputField {
            json_name: "Name",
            flag: Some(Field {
                name: "name",
                go_type: "string",
                required: false,
            }),
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(json_name),
            set_flag: Some(flag_name),
            requirement: Requirement::Optional,
        },
        InputField {
            json_name: "Secret",
            flag: None,
            secret: true,
            nullable: false,
            set_json: JsonSetter::Value(json_name),
            set_flag: None,
            requirement: Requirement::Optional,
        },
    ];
    fn descriptor() -> InputDescriptor<Staged> {
        InputDescriptor {
            defaults: Staged::default,
            fields: FIELDS,
            allow_json: true,
            allow_query: true,
            project_binding: None,
            pre_guard: None,
            guard: None,
        }
    }
    fn matches(args: &[&str]) -> ArgMatches {
        Command::new("toy")
            .arg(Arg::new("name").long("name"))
            .try_get_matches_from(args)
            .unwrap()
    }
    #[test]
    fn file_json_rejects_a_repeated_key_before_applying_flags() {
        let dir = TempDir::new();
        let path = dir.0.join("input.json");
        std::fs::write(&path, r#"{"Name":"first","Name":"second"}"#).unwrap();
        let raw = format!("file://{}", path.display());
        assert!(matches!(
            parse(
                &descriptor(),
                &matches(&["toy", "--name", "flag"]),
                Some(&raw),
                None
            ),
            Err(InputError(
                "--cli-input-json: duplicate or invalid JSON key"
            ))
        ));
    }

    #[test]
    fn nested_exact_match_takes_precedence_over_first_folded_field() {
        let raw =
            serde_json::from_str(r#"{"Teſt":"first folded field","TEST":"exact field"}"#).unwrap();
        let fields: &[NestedField<(String, String)>] = &[
            NestedField::scalar("test", |pair, raw| {
                pair.0 = decode_member(raw)?;
                Ok(())
            }),
            NestedField::scalar("TEST", |pair, raw| {
                pair.1 = decode_member(raw)?;
                Ok(())
            }),
        ];
        let (first, second) = decode_struct(raw, (String::new(), String::new()), fields).unwrap();
        assert!(first == "first folded field" && second == "exact field");
    }

    #[test]
    fn raw_json_conversion_rejects_excessive_nesting() {
        let nested = format!("{}0{}", "[".repeat(256), "]".repeat(256));
        let raw: &serde_json::value::RawValue = serde_json::from_str(&nested).unwrap();
        assert!(raw_value(raw).is_err());
        let shallow: &serde_json::value::RawValue = serde_json::from_str("[[0]]").unwrap();
        assert!(raw_value(shallow).is_ok());
    }

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> Self {
            let suffix = getrandom::u64().unwrap();
            let path = std::env::temp_dir().join(format!("greennode-input-{suffix:016x}"));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn unpaired_surrogates_and_invalid_utf8_become_replacement_characters() {
        let args = matches(&["toy"]);
        let parsed = parse(
            &descriptor(),
            &args,
            Some(r#"{"Name":"a\ud800b\udc00c"}"#),
            None,
        )
        .unwrap();
        assert_eq!(parsed.value.name, "a\u{fffd}b\u{fffd}c");
        let dir = TempDir::new();
        let path = dir.0.join("input.json");
        std::fs::write(&path, b"{\"Name\":\"a\xffb\\ud800\"}").unwrap();
        let raw = format!("file://{}", path.display());
        let parsed = parse(&descriptor(), &args, Some(&raw), None).unwrap();
        assert_eq!(parsed.value.name, "a\u{fffd}b\u{fffd}");
    }

    #[test]
    fn malformed_escape_reports_the_operation_message() {
        fn validate(bytes: &[u8]) -> Result<(), InputError> {
            serde_json::from_slice::<Value>(bytes)
                .map(|_| ())
                .map_err(|_| InputError("invalid toy input"))
        }
        let checks = JsonChecks {
            custom_keys: false,
            validate,
            read_error: |error| error,
            normalize: None,
        };
        let error = merge_checked(
            &descriptor(),
            &matches(&["toy"]),
            Some(r#"{"Name":"a\u12"}"#),
            None,
            Some(checks),
        )
        .err()
        .unwrap();
        assert_eq!(error, InputError("invalid toy input"));
    }

    #[test]
    fn input_number_rejects_private_number_object() {
        #[derive(Default)]
        struct NumberInput {
            page: i64,
        }
        const FIELDS: &[InputField<NumberInput>] = &[InputField {
            json_name: "Page",
            flag: None,
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(|input, value| {
                input.page = value.as_i64().ok_or(())?;
                Ok(())
            }),
            set_flag: None,
            requirement: Requirement::Optional,
        }];
        let desc = InputDescriptor {
            defaults: NumberInput::default,
            fields: FIELDS,
            allow_json: true,
            allow_query: true,
            project_binding: None,
            pre_guard: None,
            guard: None,
        };
        let args = matches(&["toy"]);
        assert!(
            parse(
                &desc,
                &args,
                Some(r#"{"Page":{"$serde_json::private::Number":"1"}}"#),
                None
            )
            .is_err()
        );
        assert_eq!(
            parse(&desc, &args, Some(r#"{"Page":1}"#), None)
                .unwrap()
                .value
                .page,
            1
        );
    }

    #[test]
    fn reserved_keys_are_rejected_before_field_overrides() {
        let args = matches(&["toy", "--name", "flag"]);
        let hostile = r#"{"Name":"json","Secret":{"a":1,"$serde_json::private::RawValue":2}}"#;
        let dir = TempDir::new();
        let path = dir.0.join("input.json");
        std::fs::write(&path, hostile).unwrap();
        let file = format!("file://{}", path.display());
        for raw in [hostile, file.as_str()] {
            assert!(matches!(
                parse(&descriptor(), &args, Some(raw), None),
                Err(InputError("--cli-input-json: invalid JSON object"))
            ));
        }
        assert!(
            parse(
                &descriptor(),
                &args,
                Some(r#"{"Name":"$serde_json::private::RawValue"}"#),
                None
            )
            .is_ok()
        );
    }

    #[test]
    fn flags_override_json_and_track_presence() {
        let parsed = parse(
            &descriptor(),
            &matches(&["toy", "--name", "flag"]),
            Some(r#"{"Name":"json"}"#),
            None,
        )
        .unwrap();
        assert_eq!(parsed.value.name, "flag");
        assert!(parsed.present.contains("Name"));
        let parsed = parse(
            &descriptor(),
            &matches(&["toy"]),
            Some(r#"{"Name":null}"#),
            None,
        )
        .unwrap();
        assert!(parsed.present.is_empty());
    }
    #[test]
    fn secrets_and_invalid_json_are_refused() {
        let args = matches(&["toy"]);
        for raw in [
            r#"{"Secret":null}"#,
            r#"{"name":"x"}"#,
            r#"{"Name":"x"} {}"#,
        ] {
            assert!(parse(&descriptor(), &args, Some(raw), None).is_err());
        }
        assert!(parse(&descriptor(), &args, Some(r#"{"Name":"ok"}"#), None).is_ok());
    }
    #[test]
    fn argv_guard_precedes_opening_json_file() {
        fn guard(args: &ArgMatches, json: Option<&str>) -> Result<(), InputError> {
            if args
                .get_one::<String>("password-file")
                .is_some_and(|v| v == "-")
                && json.is_some_and(|v| v.starts_with("file://"))
            {
                return Err(InputError("conflicting input sources"));
            }
            Ok(())
        }
        let args = Command::new("toy")
            .arg(Arg::new("name").long("name"))
            .arg(Arg::new("password-file").long("password-file"))
            .try_get_matches_from(["toy", "--password-file", "-"])
            .unwrap();
        let mut desc = descriptor();
        desc.pre_guard = Some(guard);
        assert!(matches!(
            parse(&desc, &args, Some("file:///missing-input"), None),
            Err(InputError("conflicting input sources"))
        ));
        assert!(parse(&desc, &args, Some(r#"{"Name":"ok"}"#), None).is_ok());
    }

    #[test]
    fn project_binding_cannot_target_secret() {
        fn project(input: &mut Staged, value: &str) {
            input.name = value.to_owned();
        }
        let mut desc = descriptor();
        desc.project_binding = Some(("Secret", project));
        assert_eq!(
            validate_descriptor(&desc),
            Err(InputError("invalid project binding"))
        );
        desc.project_binding = Some(("Name", project));
        assert!(validate_descriptor(&desc).is_ok());
    }

    const fn project_field(requirement: Requirement<Staged>) -> InputField<Staged> {
        InputField {
            json_name: "ProjectID",
            flag: None,
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(json_name),
            set_flag: None,
            requirement,
        }
    }

    const NONZERO_PROJECT: &[InputField<Staged>] =
        &[project_field(Requirement::Nonzero(|input| {
            !input.name.is_empty()
        }))];

    fn project_descriptor(fields: &'static [InputField<Staged>]) -> InputDescriptor<Staged> {
        InputDescriptor {
            fields,
            project_binding: Some(("ProjectID", |input, value| input.name = value.to_owned())),
            ..descriptor()
        }
    }

    #[test]
    fn project_binding_rejects_presence_requirement() {
        const PRESENCE: &[InputField<Staged>] = &[project_field(Requirement::Presence)];
        assert_eq!(
            validate_descriptor(&project_descriptor(PRESENCE)),
            Err(InputError("invalid project binding"))
        );
    }

    #[test]
    fn nonzero_project_binding_checks_the_merged_value() {
        let desc = project_descriptor(NONZERO_PROJECT);
        assert!(validate_descriptor(&desc).is_ok());
        let args = matches(&["toy"]);
        for json in [
            None,
            Some(r#"{"ProjectID":""}"#),
            Some(r#"{"ProjectID":null}"#),
        ] {
            assert!(matches!(
                merge_checked(&desc, &args, json, None, None),
                Err(InputError("--project-id is required"))
            ));
            let input = parse(&desc, &args, json, Some("flag-project")).unwrap();
            assert_eq!(input.value.name, "flag-project");
        }
        let json = Some(r#"{"ProjectID":"json-project"}"#);
        let from_json = parse(&desc, &args, json, Some("")).unwrap();
        let from_flag = parse(&desc, &args, json, Some("flag-project")).unwrap();
        assert_eq!(from_json.value.name, "json-project");
        assert_eq!(from_flag.value.name, "flag-project");
    }

    #[test]
    fn optional_project_binding_allows_empty_values() {
        const OPTIONAL: &[InputField<Staged>] = &[project_field(Requirement::Optional)];
        let desc = project_descriptor(OPTIONAL);
        assert!(validate_descriptor(&desc).is_ok());
        let args = matches(&["toy"]);
        for json in [
            None,
            Some(r#"{"ProjectID":""}"#),
            Some(r#"{"ProjectID":null}"#),
        ] {
            assert!(
                parse(&desc, &args, json, None)
                    .unwrap()
                    .value
                    .name
                    .is_empty()
            );
        }
        let input = parse(&desc, &args, None, Some("flag-project")).unwrap();
        assert_eq!(input.value.name, "flag-project");
    }

    #[test]
    fn json_input_errors_precede_the_required_project_binding() {
        let dir = TempDir::new();
        let missing = format!("file://{}", dir.0.join("missing.json").display());
        let desc = project_descriptor(NONZERO_PROJECT);
        let args = matches(&["toy"]);
        for (json, expected) in [
            ("{", "--cli-input-json: invalid JSON object"),
            (r#"{"Unknown":true}"#, "--cli-input-json: unknown field"),
            (missing.as_str(), "--cli-input-json: cannot open file"),
        ] {
            assert_eq!(
                merge_checked(&desc, &args, Some(json), None, None).err(),
                Some(InputError(expected))
            );
        }
    }

    #[test]
    fn check_required_revalidates_project_binding_after_input_changes() {
        let desc = project_descriptor(NONZERO_PROJECT);
        let mut input = parse(&desc, &matches(&["toy"]), None, Some("project-1")).unwrap();
        assert_eq!(check_required(&desc, &input), Ok(()));
        input.value.name.clear();
        assert_eq!(check_required(&desc, &input), Err(InputError("ProjectID")));
    }

    #[test]
    fn flag_only_fields_accept_flags_and_reject_empty_json_keys() {
        const FLAG_ONLY: &[InputField<Staged>] = &[InputField {
            json_name: "",
            flag: Some(Field {
                name: "name",
                go_type: "string",
                required: false,
            }),
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(|_, _| Err(())),
            set_flag: Some(flag_name),
            requirement: Requirement::Optional,
        }];
        let desc = InputDescriptor {
            fields: FLAG_ONLY,
            ..descriptor()
        };
        let args = matches(&["toy", "--name", "from-flag"]);
        assert_eq!(validate_descriptor(&desc), Ok(()));
        let input = parse(&desc, &args, None, None).unwrap();
        assert_eq!(input.value.name, "from-flag");
        assert!(matches!(
            parse(&desc, &args, Some(r#"{"":null}"#), None),
            Err(InputError("--cli-input-json: unknown field"))
        ));
    }

    #[test]
    fn required_presence_and_descriptor_validation() {
        const REQUIRED: &[InputField<Staged>] = &[InputField {
            json_name: "Name",
            flag: Some(Field {
                name: "name",
                go_type: "string",
                required: true,
            }),
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(json_name),
            set_flag: Some(flag_name),
            requirement: Requirement::Presence,
        }];
        let mut desc = descriptor();
        desc.fields = REQUIRED;
        assert!(validate_descriptor(&desc).is_ok());
        let args = matches(&["toy"]);
        let missing = parse(&desc, &args, Some(r#"{"Name":null}"#), None).unwrap();
        assert!(check_required(&desc, &missing).is_err());
        let present = parse(&desc, &args, Some(r#"{"Name":""}"#), None).unwrap();
        assert!(check_required(&desc, &present).is_ok());
    }

    #[test]
    fn input_file_is_bounded_and_regular() {
        let path = std::env::temp_dir().join(format!("greennode-input-{}", std::process::id()));
        std::fs::write(&path, br#"{"Name":"ok"}"#).unwrap();
        let raw = format!("file://{}", path.display());
        assert!(parse(&descriptor(), &matches(&["toy"]), Some(&raw), None).is_ok());
        std::fs::write(&path, vec![b' '; (1 << 20) + 1]).unwrap();
        assert!(parse(&descriptor(), &matches(&["toy"]), Some(&raw), None).is_err());
        std::fs::remove_file(&path).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn fifo_input_is_refused_without_waiting_for_a_writer() {
        let path = std::env::temp_dir().join(format!("greennode-fifo-{}", std::process::id()));
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let raw = format!("file://{}", path.display());
        let result = parse(&descriptor(), &matches(&["toy"]), Some(&raw), None);
        std::fs::remove_file(path).unwrap();
        assert!(result.is_err());
    }
}
