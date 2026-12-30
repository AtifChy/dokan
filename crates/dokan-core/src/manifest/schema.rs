//! Strict validation against the pinned Scoop JSON Schema contract.
//! Tolerant loading preserves unknown extensions and null inheritance separately.

use std::{collections::BTreeSet, fmt};

use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};
use url::Url;

use crate::{ExpectedDigest, LoadedManifest};

pub const ROOT_FIELDS: &[&str] = &[
    "$schema",
    "_comment",
    "##",
    "architecture",
    "autoupdate",
    "bin",
    "persist",
    "checkver",
    "cookie",
    "depends",
    "description",
    "env_add_path",
    "env_set",
    "extract_dir",
    "extract_to",
    "hash",
    "homepage",
    "innosetup",
    "installer",
    "license",
    "notes",
    "post_install",
    "post_uninstall",
    "pre_install",
    "pre_uninstall",
    "psmodule",
    "shortcuts",
    "suggest",
    "uninstaller",
    "url",
    "version",
];

pub const ARCHITECTURE_KEYS: &[&str] = &["32bit", "64bit", "arm64"];

pub const ARCHITECTURE_FIELDS: &[&str] = &[
    "bin",
    "checkver",
    "env_add_path",
    "env_set",
    "extract_dir",
    "hash",
    "installer",
    "post_install",
    "post_uninstall",
    "pre_install",
    "pre_uninstall",
    "shortcuts",
    "uninstaller",
    "url",
];

pub const AUTOUPDATE_FIELDS: &[&str] = &[
    "architecture",
    "bin",
    "env_add_path",
    "env_set",
    "extract_dir",
    "hash",
    "installer",
    "license",
    "notes",
    "persist",
    "psmodule",
    "shortcuts",
    "url",
];

pub const AUTOUPDATE_ARCH_FIELDS: &[&str] = &[
    "bin",
    "env_add_path",
    "env_set",
    "extract_dir",
    "hash",
    "installer",
    "shortcuts",
    "url",
];

pub const AUTOUPDATE_INSTALLER_FIELDS: &[&str] = &["file"];

pub const INSTALLER_FIELDS: &[&str] = &["_comment", "args", "file", "script", "keep"];

pub const UNINSTALLER_FIELDS: &[&str] = &["args", "file", "script"];

pub const CHECKVER_FIELDS: &[&str] = &[
    "github",
    "re",
    "regex",
    "url",
    "jp",
    "jsonpath",
    "xpath",
    "reverse",
    "replace",
    "useragent",
    "script",
    "sourceforge",
];

pub const SOURCEFORGE_FIELDS: &[&str] = &["project", "path"];

pub const HASH_EXTRACTION_FIELDS: &[&str] = &[
    "find", "regex", "jp", "jsonpath", "xpath", "mode", "type", "url",
];

pub const HASH_EXTRACTION_MODES: &[&str] = &[
    "github",
    "download",
    "extract",
    "json",
    "xpath",
    "rdf",
    "metalink",
    "fosshub",
    "sourceforge",
];

pub const HASH_EXTRACTION_TYPES: &[&str] = &["md5", "sha1", "sha256", "sha512"];

pub const LICENSE_FIELDS: &[&str] = &["identifier", "url"];

pub const PSMODULE_FIELDS: &[&str] = &["name"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaRule {
    MissingRequired,
    NullValue,
    UnknownField,
    InvalidVersion,
    InvalidUri,
    TemplateNotAllowed,
    InvalidHash,
    InvalidEnum,
    InvalidPattern,
    InvalidJsonPath,
    InvalidXPath,
    EmptyArray,
    DuplicateItem,
    UninstallerOneOf,
    InvalidTupleLength,
    InvalidType,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SchemaViolation {
    pub path: String,
    pub rule: SchemaRule,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub struct SchemaValidationError {
    violations: Vec<SchemaViolation>,
}

impl SchemaValidationError {
    /// Return all strict schema violations sorted deterministically by path and rule.
    pub fn violations(&self) -> &[SchemaViolation] {
        &self.violations
    }
}

impl fmt::Display for SchemaValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.violations.len() == 1 {
            let v = &self.violations[0];
            write!(f, "manifest schema violation at {}: {}", v.path, v.message)
        } else {
            write!(
                f,
                "manifest failed strict schema validation with {} violations",
                self.violations.len()
            )
        }
    }
}

impl LoadedManifest {
    /// Validate the original JSON document against every pinned Scoop schema rule.
    /// Collects all violations instead of stopping at the first error.
    pub fn validate_schema(&self) -> Result<(), SchemaValidationError> {
        let mut violations = Vec::new();
        let Some(root) = self.document().as_object() else {
            push(
                &mut violations,
                "$",
                SchemaRule::InvalidType,
                "manifest root must be an object",
            );
            return Err(SchemaValidationError { violations });
        };

        check_allowed_keys(root, ROOT_FIELDS, "", &mut violations);

        for required in ["version", "homepage", "license"] {
            match root.get(required) {
                None => push(
                    &mut violations,
                    required,
                    SchemaRule::MissingRequired,
                    "required field is missing",
                ),
                Some(Value::Null) => push(
                    &mut violations,
                    required,
                    SchemaRule::NullValue,
                    "null is not allowed in strict schema mode",
                ),
                Some(_) => {}
            }
        }

        let arch_has_url = root
            .get("architecture")
            .and_then(Value::as_object)
            .is_some_and(|arches| {
                ARCHITECTURE_KEYS.iter().any(|key| {
                    arches
                        .get(*key)
                        .and_then(Value::as_object)
                        .and_then(|obj| obj.get("url"))
                        .is_some_and(|value| !value.is_null())
                })
            });

        if !arch_has_url && matches!(root.get("url"), None | Some(Value::Null)) {
            push(
                &mut violations,
                "url",
                SchemaRule::MissingRequired,
                "root url is required when no architecture defines url",
            );
        }

        if let Some(value) = root.get("version") {
            match value {
                Value::Null => {}
                Value::String(version) => {
                    if !is_valid_strict_version(version) {
                        push(
                            &mut violations,
                            "version",
                            SchemaRule::InvalidVersion,
                            "version must match ^[A-Za-z0-9_.\\-+]+$",
                        );
                    }
                }
                _ => push(
                    &mut violations,
                    "version",
                    SchemaRule::InvalidType,
                    "version must be a string",
                ),
            }
        }

        validate_uri_field(root.get("$schema"), "$schema", false, &mut violations);
        validate_uri_field(root.get("homepage"), "homepage", false, &mut violations);
        validate_string_list(root.get("_comment"), "_comment", &mut violations);
        validate_string_list(root.get("##"), "##", &mut violations);
        validate_string_list(root.get("depends"), "depends", &mut violations);
        validate_string_list(root.get("notes"), "notes", &mut violations);
        validate_string_list(root.get("extract_to"), "extract_to", &mut violations);

        if let Some(value) = root.get("description") {
            validate_string_or_null(value, "description", &mut violations);
        }
        if let Some(value) = root.get("innosetup") {
            validate_bool_or_null(value, "innosetup", &mut violations);
        }

        validate_license(root.get("license"), "license", &mut violations);
        validate_psmodule(root.get("psmodule"), "psmodule", &mut violations);
        validate_entries(root.get("persist"), "persist", 2, &mut violations);
        validate_string_map(root.get("cookie"), "cookie", &mut violations);
        validate_suggest(root.get("suggest"), "suggest", &mut violations);

        validate_install_fields(root, "", &mut violations);

        if let Some(value) = root.get("architecture") {
            match value {
                Value::Null => push(
                    &mut violations,
                    "architecture",
                    SchemaRule::NullValue,
                    "null is not allowed in strict schema mode",
                ),
                Value::Object(arches) => {
                    check_allowed_keys(arches, ARCHITECTURE_KEYS, "architecture.", &mut violations);
                    for (arch, body) in arches {
                        let prefix = format!("architecture.{arch}.");
                        if !ARCHITECTURE_KEYS.contains(&arch.as_str()) {
                            continue;
                        }
                        match body {
                            Value::Null => push(
                                &mut violations,
                                &format!("architecture.{arch}"),
                                SchemaRule::NullValue,
                                "null is not allowed in strict schema mode",
                            ),
                            Value::Object(map) => {
                                check_allowed_keys(
                                    map,
                                    ARCHITECTURE_FIELDS,
                                    &prefix,
                                    &mut violations,
                                );
                                validate_install_fields(map, &prefix, &mut violations);
                            }
                            _ => push(
                                &mut violations,
                                &format!("architecture.{arch}"),
                                SchemaRule::InvalidType,
                                "architecture entry must be an object",
                            ),
                        }
                    }
                }
                _ => push(
                    &mut violations,
                    "architecture",
                    SchemaRule::InvalidType,
                    "architecture must be an object",
                ),
            }
        }

        validate_autoupdate(root.get("autoupdate"), "autoupdate", &mut violations);

        if violations.is_empty() {
            Ok(())
        } else {
            violations.sort_by(|a, b| {
                a.path
                    .cmp(&b.path)
                    .then_with(|| a.rule.cmp(&b.rule))
                    .then_with(|| a.message.cmp(&b.message))
            });
            Err(SchemaValidationError { violations })
        }
    }
}

/// Validate version characters accepted in tolerant loading without assuming SemVer.
pub(super) fn has_invalid_tolerant_version_char(version: &str) -> bool {
    version.bytes().any(|b| b.is_ascii_control())
}

fn push(violations: &mut Vec<SchemaViolation>, path: &str, rule: SchemaRule, message: &str) {
    violations.push(SchemaViolation {
        path: path.to_owned(),
        rule,
        message: message.to_owned(),
    });
}

fn check_allowed_keys(
    map: &Map<String, Value>,
    allowed: &[&str],
    prefix: &str,
    violations: &mut Vec<SchemaViolation>,
) {
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            push(
                violations,
                &format!("{prefix}{key}"),
                SchemaRule::UnknownField,
                "field is not allowed in this schema context",
            );
        }
    }
}

fn validate_string_or_null(value: &Value, path: &str, violations: &mut Vec<SchemaViolation>) {
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::String(_) => {}
        _ => push(violations, path, SchemaRule::InvalidType, "expected string"),
    }
}

fn validate_bool_or_null(value: &Value, path: &str, violations: &mut Vec<SchemaViolation>) {
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::Bool(_) => {}
        _ => push(
            violations,
            path,
            SchemaRule::InvalidType,
            "expected boolean",
        ),
    }
}

/// Validate fields shared by root and architecture installation blocks.
fn validate_install_fields(
    map: &Map<String, Value>,
    prefix: &str,
    violations: &mut Vec<SchemaViolation>,
) {
    let field = |name: &str| format!("{prefix}{name}");
    validate_urls(map.get("url"), &field("url"), false, violations);
    validate_hashes(map.get("hash"), &field("hash"), violations);
    validate_entries(map.get("bin"), &field("bin"), 3, violations);
    validate_string_list(map.get("env_add_path"), &field("env_add_path"), violations);
    validate_string_map(map.get("env_set"), &field("env_set"), violations);
    validate_string_list(map.get("extract_dir"), &field("extract_dir"), violations);
    validate_string_list(map.get("pre_install"), &field("pre_install"), violations);
    validate_string_list(map.get("post_install"), &field("post_install"), violations);
    validate_string_list(
        map.get("pre_uninstall"),
        &field("pre_uninstall"),
        violations,
    );
    validate_string_list(
        map.get("post_uninstall"),
        &field("post_uninstall"),
        violations,
    );
    validate_shortcuts(map.get("shortcuts"), &field("shortcuts"), violations);
    validate_installer(map.get("installer"), &field("installer"), violations);
    validate_uninstaller(map.get("uninstaller"), &field("uninstaller"), violations);
    validate_checkver(map.get("checkver"), &field("checkver"), violations);
}

fn validate_string_list(value: Option<&Value>, path: &str, violations: &mut Vec<SchemaViolation>) {
    let Some(value) = value else { return };
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::String(_) => {}
        Value::Array(items) => {
            if items.is_empty() {
                push(
                    violations,
                    path,
                    SchemaRule::EmptyArray,
                    "array must contain at least one item",
                );
                return;
            }
            for (index, item) in items.iter().enumerate() {
                validate_string_or_null(item, &format!("{path}[{index}]"), violations);
            }
        }
        _ => push(
            violations,
            path,
            SchemaRule::InvalidType,
            "expected string or array of strings",
        ),
    }
}

fn validate_string_map(value: Option<&Value>, path: &str, violations: &mut Vec<SchemaViolation>) {
    let Some(value) = value else { return };
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::Object(map) => {
            for (key, entry) in map {
                validate_string_or_null(entry, &format!("{path}.{key}"), violations);
            }
        }
        _ => push(violations, path, SchemaRule::InvalidType, "expected object"),
    }
}

fn validate_suggest(value: Option<&Value>, path: &str, violations: &mut Vec<SchemaViolation>) {
    let Some(value) = value else { return };
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::Object(map) => {
            for (key, entry) in map {
                validate_string_list(Some(entry), &format!("{path}.{key}"), violations);
            }
        }
        _ => push(violations, path, SchemaRule::InvalidType, "expected object"),
    }
}

fn validate_license(value: Option<&Value>, path: &str, violations: &mut Vec<SchemaViolation>) {
    let Some(value) = value else { return };
    match value {
        Value::Null => {}
        Value::String(_) => {}
        Value::Object(map) => {
            check_allowed_keys(map, LICENSE_FIELDS, &format!("{path}."), violations);
            match map.get("identifier") {
                None => push(
                    violations,
                    &format!("{path}.identifier"),
                    SchemaRule::MissingRequired,
                    "license identifier is required",
                ),
                Some(Value::Null) => push(
                    violations,
                    &format!("{path}.identifier"),
                    SchemaRule::NullValue,
                    "null is not allowed in strict schema mode",
                ),
                Some(Value::String(_)) => {}
                Some(_) => push(
                    violations,
                    &format!("{path}.identifier"),
                    SchemaRule::InvalidType,
                    "expected string",
                ),
            }
            validate_uri_field(map.get("url"), &format!("{path}.url"), false, violations);
        }
        _ => push(
            violations,
            path,
            SchemaRule::InvalidType,
            "expected license string or object",
        ),
    }
}

fn validate_psmodule(value: Option<&Value>, path: &str, violations: &mut Vec<SchemaViolation>) {
    let Some(value) = value else { return };
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::Object(map) => {
            check_allowed_keys(map, PSMODULE_FIELDS, &format!("{path}."), violations);
            if let Some(name) = map.get("name") {
                validate_string_or_null(name, &format!("{path}.name"), violations);
            }
        }
        _ => push(violations, path, SchemaRule::InvalidType, "expected object"),
    }
}

fn validate_entries(
    value: Option<&Value>,
    path: &str,
    max_tuple_len: usize,
    violations: &mut Vec<SchemaViolation>,
) {
    let Some(value) = value else { return };
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::String(_) => {}
        Value::Array(items) => {
            if items.is_empty() {
                push(
                    violations,
                    path,
                    SchemaRule::EmptyArray,
                    "array must contain at least one item",
                );
                return;
            }
            for (index, item) in items.iter().enumerate() {
                let item_path = format!("{path}[{index}]");
                match item {
                    Value::Null => push(
                        violations,
                        &item_path,
                        SchemaRule::NullValue,
                        "null is not allowed in strict schema mode",
                    ),
                    Value::String(_) => {}
                    Value::Array(tuple) => {
                        if tuple.is_empty() {
                            push(
                                violations,
                                &item_path,
                                SchemaRule::EmptyArray,
                                "entry tuple must contain at least one item",
                            );
                        } else if tuple.len() > max_tuple_len {
                            push(
                                violations,
                                &item_path,
                                SchemaRule::InvalidTupleLength,
                                "entry tuple exceeds supported element count",
                            );
                        }
                        for (pos, entry) in tuple.iter().enumerate() {
                            validate_string_or_null(
                                entry,
                                &format!("{item_path}[{pos}]"),
                                violations,
                            );
                        }
                    }
                    _ => push(
                        violations,
                        &item_path,
                        SchemaRule::InvalidType,
                        "expected string or array of strings",
                    ),
                }
            }
        }
        _ => push(
            violations,
            path,
            SchemaRule::InvalidType,
            "expected string or array",
        ),
    }
}

fn validate_shortcuts(value: Option<&Value>, path: &str, violations: &mut Vec<SchemaViolation>) {
    let Some(value) = value else { return };
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::Array(items) => {
            if items.is_empty() {
                push(
                    violations,
                    path,
                    SchemaRule::EmptyArray,
                    "shortcuts array must contain at least one item",
                );
                return;
            }
            for (index, item) in items.iter().enumerate() {
                let item_path = format!("{path}[{index}]");
                match item {
                    Value::Null => push(
                        violations,
                        &item_path,
                        SchemaRule::NullValue,
                        "null is not allowed in strict schema mode",
                    ),
                    Value::Array(tuple) => {
                        if !(2..=4).contains(&tuple.len()) {
                            push(
                                violations,
                                &item_path,
                                SchemaRule::InvalidTupleLength,
                                "shortcut requires 2 to 4 elements",
                            );
                        }
                        for (pos, entry) in tuple.iter().enumerate() {
                            validate_string_or_null(
                                entry,
                                &format!("{item_path}[{pos}]"),
                                violations,
                            );
                        }
                    }
                    _ => push(
                        violations,
                        &item_path,
                        SchemaRule::InvalidType,
                        "shortcut entry must be an array of strings",
                    ),
                }
            }
        }
        _ => push(violations, path, SchemaRule::InvalidType, "expected array"),
    }
}

fn validate_installer(value: Option<&Value>, path: &str, violations: &mut Vec<SchemaViolation>) {
    let Some(value) = value else { return };
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::Object(map) => {
            check_allowed_keys(map, INSTALLER_FIELDS, &format!("{path}."), violations);
            if let Some(comment) = map.get("_comment") {
                validate_string_or_null(comment, &format!("{path}._comment"), violations);
            }
            if let Some(file) = map.get("file") {
                validate_string_or_null(file, &format!("{path}.file"), violations);
            }
            if let Some(keep) = map.get("keep") {
                validate_bool_or_null(keep, &format!("{path}.keep"), violations);
            }
            validate_string_list(map.get("args"), &format!("{path}.args"), violations);
            validate_string_list(map.get("script"), &format!("{path}.script"), violations);
        }
        _ => push(violations, path, SchemaRule::InvalidType, "expected object"),
    }
}

/// Enforce Scoop's strict oneOf rule requiring either file or script, never both or neither.
fn validate_uninstaller(value: Option<&Value>, path: &str, violations: &mut Vec<SchemaViolation>) {
    let Some(value) = value else { return };
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::Object(map) => {
            check_allowed_keys(map, UNINSTALLER_FIELDS, &format!("{path}."), violations);
            if let Some(file) = map.get("file") {
                validate_string_or_null(file, &format!("{path}.file"), violations);
            }
            validate_string_list(map.get("args"), &format!("{path}.args"), violations);
            validate_string_list(map.get("script"), &format!("{path}.script"), violations);
            let has_file = map.contains_key("file");
            let has_script = map.contains_key("script");
            if has_file == has_script {
                push(
                    violations,
                    path,
                    SchemaRule::UninstallerOneOf,
                    "uninstaller must define exactly one of file or script",
                );
            }
        }
        _ => push(violations, path, SchemaRule::InvalidType, "expected object"),
    }
}

fn validate_urls(
    value: Option<&Value>,
    path: &str,
    allow_templates: bool,
    violations: &mut Vec<SchemaViolation>,
) {
    let Some(value) = value else { return };
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::String(url) => validate_uri_str(url, path, allow_templates, violations),
        Value::Array(items) => {
            if items.is_empty() {
                push(
                    violations,
                    path,
                    SchemaRule::EmptyArray,
                    "array must contain at least one item",
                );
                return;
            }
            let mut seen = BTreeSet::new();
            for (index, item) in items.iter().enumerate() {
                let item_path = format!("{path}[{index}]");
                match item {
                    Value::Null => push(
                        violations,
                        &item_path,
                        SchemaRule::NullValue,
                        "null is not allowed in strict schema mode",
                    ),
                    Value::String(url) => {
                        if !seen.insert(url.as_str()) {
                            push(
                                violations,
                                &item_path,
                                SchemaRule::DuplicateItem,
                                "duplicate URL entry",
                            );
                        }
                        validate_uri_str(url, &item_path, allow_templates, violations);
                    }
                    _ => push(
                        violations,
                        &item_path,
                        SchemaRule::InvalidType,
                        "expected URI string",
                    ),
                }
            }
        }
        _ => push(
            violations,
            path,
            SchemaRule::InvalidType,
            "expected URI string or array",
        ),
    }
}

fn validate_uri_field(
    value: Option<&Value>,
    path: &str,
    allow_templates: bool,
    violations: &mut Vec<SchemaViolation>,
) {
    let Some(value) = value else { return };
    match value {
        Value::Null => {
            if path != "homepage" {
                push(
                    violations,
                    path,
                    SchemaRule::NullValue,
                    "null is not allowed in strict schema mode",
                );
            }
        }
        Value::String(uri) => validate_uri_str(uri, path, allow_templates, violations),
        _ => push(
            violations,
            path,
            SchemaRule::InvalidType,
            "expected URI string",
        ),
    }
}

fn validate_uri_str(
    value: &str,
    path: &str,
    allow_templates: bool,
    violations: &mut Vec<SchemaViolation>,
) {
    if !allow_templates && value.contains('$') {
        push(
            violations,
            path,
            SchemaRule::TemplateNotAllowed,
            "template placeholders are not allowed in this URI field",
        );
        return;
    }
    let candidate = if allow_templates {
        replace_templates(value)
    } else {
        value.to_owned()
    };
    if candidate.trim() != candidate || Url::parse(&candidate).is_err() {
        push(
            violations,
            path,
            SchemaRule::InvalidUri,
            "value must be a valid URI",
        );
    }
}

/// Replace Scoop template placeholders like $version or ${match1} before URI parsing.
fn replace_templates(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                if let Some(end) = input[i + 2..].find('}') {
                    let name = &input[i + 2..i + 2 + end];
                    if is_template_ident(name) {
                        output.push_str("placeholder");
                        i += 2 + end + 1;
                        continue;
                    }
                }
            } else {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }
                if end > start && is_template_ident(&input[start..end]) {
                    output.push_str("placeholder");
                    i = end;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        output.push(ch);
        i += ch.len_utf8();
    }
    output
}

fn is_template_ident(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn validate_hashes(value: Option<&Value>, path: &str, violations: &mut Vec<SchemaViolation>) {
    let Some(value) = value else { return };
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::String(digest) => validate_hash_str(digest, path, violations),
        Value::Array(items) => {
            if items.is_empty() {
                push(
                    violations,
                    path,
                    SchemaRule::EmptyArray,
                    "array must contain at least one item",
                );
                return;
            }
            let mut seen = BTreeSet::new();
            for (index, item) in items.iter().enumerate() {
                let item_path = format!("{path}[{index}]");
                match item {
                    Value::Null => push(
                        violations,
                        &item_path,
                        SchemaRule::NullValue,
                        "null is not allowed in strict schema mode",
                    ),
                    Value::String(digest) => {
                        if !seen.insert(digest.as_str()) {
                            push(
                                violations,
                                &item_path,
                                SchemaRule::DuplicateItem,
                                "duplicate hash entry",
                            );
                        }
                        validate_hash_str(digest, &item_path, violations);
                    }
                    _ => push(
                        violations,
                        &item_path,
                        SchemaRule::InvalidType,
                        "expected hash string",
                    ),
                }
            }
        }
        _ => push(
            violations,
            path,
            SchemaRule::InvalidType,
            "expected hash string or array",
        ),
    }
}

fn validate_hash_str(value: &str, path: &str, violations: &mut Vec<SchemaViolation>) {
    if value.parse::<ExpectedDigest>().is_err() {
        push(
            violations,
            path,
            SchemaRule::InvalidHash,
            "hash must be a 64-digit SHA-256 hex digest or algorithm:hex",
        );
    }
}

fn validate_checkver(value: Option<&Value>, path: &str, violations: &mut Vec<SchemaViolation>) {
    let Some(value) = value else { return };
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::String(pattern) => validate_regex(pattern, path, violations),
        Value::Object(map) => {
            let prefix = format!("{path}.");
            check_allowed_keys(map, CHECKVER_FIELDS, &prefix, violations);
            validate_uri_field(
                map.get("github"),
                &format!("{prefix}github"),
                false,
                violations,
            );
            validate_uri_field(map.get("url"), &format!("{prefix}url"), false, violations);
            for key in ["re", "regex"] {
                if let Some(val) = map.get(key) {
                    match val {
                        Value::Null => push(
                            violations,
                            &format!("{prefix}{key}"),
                            SchemaRule::NullValue,
                            "null is not allowed in strict schema mode",
                        ),
                        Value::String(pattern) => {
                            validate_regex(pattern, &format!("{prefix}{key}"), violations);
                        }
                        _ => push(
                            violations,
                            &format!("{prefix}{key}"),
                            SchemaRule::InvalidType,
                            "expected regex string",
                        ),
                    }
                }
            }
            for key in ["jp", "jsonpath"] {
                if let Some(val) = map.get(key) {
                    validate_jsonpath_value(val, &format!("{prefix}{key}"), violations);
                }
            }
            if let Some(val) = map.get("xpath") {
                validate_xpath_value(val, &format!("{prefix}xpath"), violations);
            }
            if let Some(val) = map.get("reverse") {
                validate_bool_or_null(val, &format!("{prefix}reverse"), violations);
            }
            if let Some(val) = map.get("replace") {
                validate_string_or_null(val, &format!("{prefix}replace"), violations);
            }
            if let Some(val) = map.get("useragent") {
                validate_string_or_null(val, &format!("{prefix}useragent"), violations);
            }
            validate_string_list(map.get("script"), &format!("{prefix}script"), violations);
            validate_sourceforge(
                map.get("sourceforge"),
                &format!("{prefix}sourceforge"),
                violations,
            );
        }
        _ => push(
            violations,
            path,
            SchemaRule::InvalidType,
            "expected regex string or checkver object",
        ),
    }
}

fn validate_sourceforge(value: Option<&Value>, path: &str, violations: &mut Vec<SchemaViolation>) {
    let Some(value) = value else { return };
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::String(_) => {}
        Value::Object(map) => {
            check_allowed_keys(map, SOURCEFORGE_FIELDS, &format!("{path}."), violations);
            for key in SOURCEFORGE_FIELDS {
                if let Some(entry) = map.get(*key) {
                    validate_string_or_null(entry, &format!("{path}.{key}"), violations);
                }
            }
        }
        _ => push(
            violations,
            path,
            SchemaRule::InvalidType,
            "expected string or SourceForge object",
        ),
    }
}

fn validate_autoupdate(value: Option<&Value>, path: &str, violations: &mut Vec<SchemaViolation>) {
    let Some(value) = value else { return };
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::Object(map) => {
            let prefix = format!("{path}.");
            check_allowed_keys(map, AUTOUPDATE_FIELDS, &prefix, violations);
            validate_update_common(map, &prefix, violations);
            validate_license(map.get("license"), &format!("{prefix}license"), violations);
            validate_string_list(map.get("notes"), &format!("{prefix}notes"), violations);
            validate_entries(
                map.get("persist"),
                &format!("{prefix}persist"),
                2,
                violations,
            );
            validate_psmodule(
                map.get("psmodule"),
                &format!("{prefix}psmodule"),
                violations,
            );
            if let Some(arches_val) = map.get("architecture") {
                match arches_val {
                    Value::Null => push(
                        violations,
                        &format!("{prefix}architecture"),
                        SchemaRule::NullValue,
                        "null is not allowed in strict schema mode",
                    ),
                    Value::Object(arches) => {
                        check_allowed_keys(
                            arches,
                            ARCHITECTURE_KEYS,
                            &format!("{prefix}architecture."),
                            violations,
                        );
                        for (arch, body) in arches {
                            if !ARCHITECTURE_KEYS.contains(&arch.as_str()) {
                                continue;
                            }
                            let arch_path = format!("{prefix}architecture.{arch}");
                            match body {
                                Value::Null => push(
                                    violations,
                                    &arch_path,
                                    SchemaRule::NullValue,
                                    "null is not allowed in strict schema mode",
                                ),
                                Value::Object(arch_map) => {
                                    let arch_prefix = format!("{arch_path}.");
                                    check_allowed_keys(
                                        arch_map,
                                        AUTOUPDATE_ARCH_FIELDS,
                                        &arch_prefix,
                                        violations,
                                    );
                                    validate_update_common(arch_map, &arch_prefix, violations);
                                }
                                _ => push(
                                    violations,
                                    &arch_path,
                                    SchemaRule::InvalidType,
                                    "expected object",
                                ),
                            }
                        }
                    }
                    _ => push(
                        violations,
                        &format!("{prefix}architecture"),
                        SchemaRule::InvalidType,
                        "expected object",
                    ),
                }
            }
        }
        _ => push(violations, path, SchemaRule::InvalidType, "expected object"),
    }
}

fn validate_update_common(
    map: &Map<String, Value>,
    prefix: &str,
    violations: &mut Vec<SchemaViolation>,
) {
    let field = |name: &str| format!("{prefix}{name}");
    validate_urls(map.get("url"), &field("url"), true, violations);
    validate_hash_sources(map.get("hash"), &field("hash"), violations);
    validate_entries(map.get("bin"), &field("bin"), 3, violations);
    validate_string_list(map.get("env_add_path"), &field("env_add_path"), violations);
    validate_string_map(map.get("env_set"), &field("env_set"), violations);
    validate_string_list(map.get("extract_dir"), &field("extract_dir"), violations);
    validate_shortcuts(map.get("shortcuts"), &field("shortcuts"), violations);
    if let Some(installer) = map.get("installer") {
        let inst_path = field("installer");
        match installer {
            Value::Null => push(
                violations,
                &inst_path,
                SchemaRule::NullValue,
                "null is not allowed in strict schema mode",
            ),
            Value::Object(inst_map) => {
                check_allowed_keys(
                    inst_map,
                    AUTOUPDATE_INSTALLER_FIELDS,
                    &format!("{inst_path}."),
                    violations,
                );
                if let Some(file) = inst_map.get("file") {
                    validate_string_or_null(file, &format!("{inst_path}.file"), violations);
                }
            }
            _ => push(
                violations,
                &inst_path,
                SchemaRule::InvalidType,
                "expected object",
            ),
        }
    }
}

fn validate_hash_sources(value: Option<&Value>, path: &str, violations: &mut Vec<SchemaViolation>) {
    let Some(value) = value else { return };
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::Object(map) => validate_hash_extraction(map, path, violations),
        Value::Array(items) => {
            if items.is_empty() {
                push(
                    violations,
                    path,
                    SchemaRule::EmptyArray,
                    "array must contain at least one item",
                );
                return;
            }
            for (index, item) in items.iter().enumerate() {
                let item_path = format!("{path}[{index}]");
                match item {
                    Value::Null => push(
                        violations,
                        &item_path,
                        SchemaRule::NullValue,
                        "null is not allowed in strict schema mode",
                    ),
                    Value::Object(map) => validate_hash_extraction(map, &item_path, violations),
                    _ => push(
                        violations,
                        &item_path,
                        SchemaRule::InvalidType,
                        "expected hash extraction object",
                    ),
                }
            }
        }
        _ => push(
            violations,
            path,
            SchemaRule::InvalidType,
            "expected hash extraction object or array",
        ),
    }
}

fn validate_hash_extraction(
    map: &Map<String, Value>,
    path: &str,
    violations: &mut Vec<SchemaViolation>,
) {
    let prefix = format!("{path}.");
    check_allowed_keys(map, HASH_EXTRACTION_FIELDS, &prefix, violations);
    for key in ["find", "regex"] {
        if let Some(val) = map.get(key) {
            match val {
                Value::Null => push(
                    violations,
                    &format!("{prefix}{key}"),
                    SchemaRule::NullValue,
                    "null is not allowed in strict schema mode",
                ),
                Value::String(pattern) => {
                    validate_regex(pattern, &format!("{prefix}{key}"), violations);
                }
                _ => push(
                    violations,
                    &format!("{prefix}{key}"),
                    SchemaRule::InvalidType,
                    "expected regex string",
                ),
            }
        }
    }
    for key in ["jp", "jsonpath"] {
        if let Some(val) = map.get(key) {
            validate_jsonpath_value(val, &format!("{prefix}{key}"), violations);
        }
    }
    if let Some(val) = map.get("xpath") {
        validate_xpath_value(val, &format!("{prefix}xpath"), violations);
    }
    if let Some(val) = map.get("mode") {
        validate_enum(
            val,
            HASH_EXTRACTION_MODES,
            &format!("{prefix}mode"),
            violations,
        );
    }
    if let Some(val) = map.get("type") {
        validate_enum(
            val,
            HASH_EXTRACTION_TYPES,
            &format!("{prefix}type"),
            violations,
        );
    }
    if let Some(val) = map.get("url") {
        let url_path = format!("{prefix}url");
        match val {
            Value::Null => push(
                violations,
                &url_path,
                SchemaRule::NullValue,
                "null is not allowed in strict schema mode",
            ),
            Value::String(url) => {
                if !url.contains("$url") && !url.contains("$baseurl") {
                    validate_uri_str(url, &url_path, true, violations);
                }
            }
            _ => push(
                violations,
                &url_path,
                SchemaRule::InvalidType,
                "expected URI or template string",
            ),
        }
    }
}

fn validate_enum(
    value: &Value,
    allowed: &[&str],
    path: &str,
    violations: &mut Vec<SchemaViolation>,
) {
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::String(item) => {
            if !allowed.contains(&item.as_str()) {
                push(
                    violations,
                    path,
                    SchemaRule::InvalidEnum,
                    "value is not a recognized enum member",
                );
            }
        }
        _ => push(violations, path, SchemaRule::InvalidType, "expected string"),
    }
}

fn is_valid_strict_version(version: &str) -> bool {
    !version.is_empty()
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'+'))
}

/// Accept portable Rust regexes and syntactically balanced .NET regex constructs.
fn validate_regex(pattern: &str, path: &str, violations: &mut Vec<SchemaViolation>) {
    if pattern.is_empty() {
        push(
            violations,
            path,
            SchemaRule::InvalidPattern,
            "regular expression must not be empty",
        );
        return;
    }
    if Regex::new(pattern).is_ok() {
        return;
    }
    if uses_dotnet_regex_feature(pattern) && has_balanced_regex_delimiters(pattern) {
        return;
    }
    push(
        violations,
        path,
        SchemaRule::InvalidPattern,
        "regular expression is invalid",
    );
}

fn uses_dotnet_regex_feature(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    let mut in_class = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            if i + 1 < bytes.len() {
                let next = bytes[i + 1];
                if !in_class && (matches!(next, b'1'..=b'9') || next == b'k') {
                    return true;
                }
                i += 2;
                continue;
            }
            return false;
        }
        if b == b'[' && !in_class {
            in_class = true;
        } else if b == b']' && in_class {
            in_class = false;
        } else if !in_class && b == b'(' && i + 2 < bytes.len() && bytes[i + 1] == b'?' {
            let third = bytes[i + 2];
            if matches!(third, b'=' | b'!' | b'>' | b'(' | b'\'') {
                return true;
            }
            if third == b'<'
                && i + 3 < bytes.len()
                && (matches!(bytes[i + 3], b'=' | b'!') || bytes[i + 3].is_ascii_alphabetic())
            {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn has_balanced_regex_delimiters(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    let mut paren_depth: usize = 0;
    let mut in_class = false;
    let mut class_pos: u8 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            if i + 1 >= bytes.len() {
                return false;
            }
            i += 2;
            continue;
        }
        if in_class {
            if class_pos == 1 && b == b'^' {
                class_pos = 2;
            } else if class_pos > 0 && b == b']' {
                class_pos = 0;
            } else {
                class_pos = 0;
                if b == b']' {
                    in_class = false;
                }
            }
        } else {
            match b {
                b'[' => {
                    in_class = true;
                    class_pos = 1;
                }
                b'(' => paren_depth += 1,
                b')' => {
                    if paren_depth == 0 {
                        return false;
                    }
                    paren_depth -= 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    !in_class && paren_depth == 0
}

fn validate_jsonpath_value(value: &Value, path: &str, violations: &mut Vec<SchemaViolation>) {
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::String(expr) => {
            if !is_valid_jsonpath(expr) {
                push(
                    violations,
                    path,
                    SchemaRule::InvalidJsonPath,
                    "jsonpath must start with $. or $[ and have balanced delimiters",
                );
            }
        }
        _ => push(violations, path, SchemaRule::InvalidType, "expected string"),
    }
}

fn is_valid_jsonpath(expr: &str) -> bool {
    if expr.len() <= 2 || !(expr.starts_with("$.") || expr.starts_with("$[")) {
        return false;
    }
    has_balanced_expr_delimiters(expr, false)
}

fn validate_xpath_value(value: &Value, path: &str, violations: &mut Vec<SchemaViolation>) {
    match value {
        Value::Null => push(
            violations,
            path,
            SchemaRule::NullValue,
            "null is not allowed in strict schema mode",
        ),
        Value::String(expr) => {
            if expr.trim().is_empty() || !has_balanced_expr_delimiters(expr, true) {
                push(
                    violations,
                    path,
                    SchemaRule::InvalidXPath,
                    "xpath must be non-empty with balanced delimiters",
                );
            }
        }
        _ => push(violations, path, SchemaRule::InvalidType, "expected string"),
    }
}

fn has_balanced_expr_delimiters(expr: &str, check_parens: bool) -> bool {
    let mut brackets: usize = 0;
    let mut parens: usize = 0;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in expr.chars() {
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '[' => brackets += 1,
            ']' => {
                if brackets == 0 {
                    return false;
                }
                brackets -= 1;
            }
            '(' if check_parens => parens += 1,
            ')' if check_parens => {
                if parens == 0 {
                    return false;
                }
                parens -= 1;
            }
            _ => {}
        }
    }
    quote.is_none() && brackets == 0 && (!check_parens || parens == 0)
}
