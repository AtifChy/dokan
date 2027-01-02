//! Explicit registry environment targets with journaled ownership and conditional undo.
use std::{collections::BTreeMap, path::Path};

use serde::{Deserialize, Serialize};

use super::{
    StateError,
    fs::{error, invalid},
};

pub const DOKAN_PATH_ENV: &str = "DOKAN_PATH";
pub const DOKAN_GLOBAL_PATH_ENV: &str = "DOKAN_GLOBAL_PATH";
const DOKAN_PATH_REFERENCE: &str = "%DOKAN_PATH%";
const DOKAN_GLOBAL_PATH_REFERENCE: &str = "%DOKAN_GLOBAL_PATH%";
const VALUE_LIMIT: usize = 64 * 1024;
const USER_ENVIRONMENT_KEY: &str = "Environment";
const MACHINE_ENVIRONMENT_KEY: &str =
    r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

/// Registry hive holding an environment block. Machine writes require an elevated caller.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnvironmentScope {
    #[default]
    User,
    Machine,
}

impl EnvironmentScope {
    /// Return the Dokan-managed path-list variable name for this scope.
    pub const fn dokan_path_var(self) -> &'static str {
        match self {
            Self::User => DOKAN_PATH_ENV,
            Self::Machine => DOKAN_GLOBAL_PATH_ENV,
        }
    }

    /// Return the unexpanded `%VAR%` reference placed in `PATH` for this scope.
    pub const fn dokan_path_reference(self) -> &'static str {
        match self {
            Self::User => DOKAN_PATH_REFERENCE,
            Self::Machine => DOKAN_GLOBAL_PATH_REFERENCE,
        }
    }
}

/// Return the `%VAR%` reference corresponding to a Dokan-managed path-list variable.
pub(crate) fn dokan_path_reference_for(name: &str) -> Option<&'static str> {
    if name.eq_ignore_ascii_case(DOKAN_PATH_ENV) {
        Some(DOKAN_PATH_REFERENCE)
    } else if name.eq_ignore_ascii_case(DOKAN_GLOBAL_PATH_ENV) {
        Some(DOKAN_GLOBAL_PATH_REFERENCE)
    } else {
        None
    }
}

/// Choose the default registry string kind for a newly created path-list variable.
fn default_path_list_kind(name: &str, entries: &[String]) -> u32 {
    if dokan_path_reference_for(name).is_some() && !entries.iter().any(|entry| entry.contains('%'))
    {
        1
    } else {
        2
    }
}

/// An explicit environment registry target. Tests use a private HKCU key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentTarget {
    #[serde(default)]
    scope: EnvironmentScope,
    key: String,
}

impl EnvironmentTarget {
    /// Read a raw string environment value without expanding `%NAME%` references.
    pub(crate) fn read_raw_text(&self, name: &str) -> Result<Option<String>, StateError> {
        let value = self.read(name)?;
        value
            .as_ref()
            .map(|value| raw_text(Some(value)))
            .transpose()
    }
    /// Read a raw string environment value and whether it is stored as `REG_EXPAND_SZ`.
    pub(crate) fn read_path_value(&self, name: &str) -> Result<Option<(String, bool)>, StateError> {
        let value = self.read(name)?;
        value
            .as_ref()
            .map(|value| Ok((raw_text(Some(value))?, value.kind == 2)))
            .transpose()
    }
    /// Recheck the original baseline of still-needed variables after conditional deactivation.
    pub(super) fn check_baseline(
        &self,
        changes: &[EnvironmentChange],
        values: &BTreeMap<String, String>,
    ) -> Result<(), StateError> {
        for change in changes {
            if !change.added.is_empty() {
                continue;
            }
            if values
                .keys()
                .any(|key| key.eq_ignore_ascii_case(&change.name))
                && self.read(&change.name)? != change.previous
            {
                return Err(invalid(
                    Path::new("env_set"),
                    "environment ownership changed during update",
                ));
            }
        }
        Ok(())
    }
    /// Capture only values still owned by the old generation, preserving foreign edits during replacement.
    pub(super) fn owned_changes(
        &self,
        changes: &[EnvironmentChange],
    ) -> Result<(Vec<EnvironmentChange>, Vec<String>), StateError> {
        let mut owned = Vec::new();
        let mut foreign = Vec::new();
        for change in changes {
            if !change.added.is_empty() {
                let mut change = change.clone();
                let current = self.read(&change.name)?;
                let text = raw_text(current.as_ref())?;
                change
                    .added
                    .retain(|entry| text.split(';').any(|part| same_path(part, entry)));
                if !change.added.is_empty() {
                    owned.push(change);
                }
                continue;
            }
            if self.read(&change.name)? == RawValue::desired(&change.value) {
                owned.push(change.clone());
            } else {
                foreign.push(change.name.clone());
            }
        }
        Ok((owned, foreign))
    }

    /// Restore old native ownership only while its captured baseline or desired value still matches.
    pub(super) fn restore_owned(&self, changes: &[EnvironmentChange]) -> Result<(), StateError> {
        for change in changes {
            if !change.added.is_empty() {
                self.apply(std::slice::from_ref(change))?;
                continue;
            }
            let current = self.read(&change.name)?;
            if current == change.previous || current == RawValue::desired(&change.value) {
                self.write(&change.name, RawValue::desired(&change.value).as_ref())?;
            } else {
                tracing::warn!(variable = %change.name, "Preserving an environment edit during recovery");
            }
        }
        self.notify();
        Ok(())
    }
    /// Select the Windows user environment used by future processes.
    pub fn current_user() -> Self {
        Self {
            scope: EnvironmentScope::User,
            key: USER_ENVIRONMENT_KEY.to_owned(),
        }
    }
    /// Select the Windows machine environment used by future processes.
    pub fn machine() -> Self {
        Self {
            scope: EnvironmentScope::Machine,
            key: MACHINE_ENVIRONMENT_KEY.to_owned(),
        }
    }
    /// Return the registry hive scope targeted by this environment block.
    pub fn scope(&self) -> EnvironmentScope {
        self.scope
    }
    /// Return the Dokan-managed path-list variable name for this target scope.
    pub const fn dokan_path_var(&self) -> &'static str {
        self.scope.dokan_path_var()
    }
    /// Return the unexpanded `%VAR%` reference placed in `PATH` for this target scope.
    pub const fn dokan_path_reference(&self) -> &'static str {
        self.scope.dokan_path_reference()
    }
    /// Select a dedicated HKCU key for an isolated caller or test.
    pub fn at_key(key: String) -> Result<Self, StateError> {
        if key.is_empty() || key.contains('\0') || key.len() > 1024 {
            return Err(invalid(
                Path::new("env_set"),
                "invalid environment registry key",
            ));
        }
        Ok(Self {
            scope: EnvironmentScope::User,
            key,
        })
    }
    /// Add entries to the scope's Dokan path variable and ensure its reference is in `PATH`.
    pub fn add_dokan_paths(&self, paths: Vec<String>) -> Result<(), StateError> {
        let var = self.dokan_path_var();
        let reference = self.dokan_path_reference();
        let mut notified = false;
        if let Some(change) = self.prepare_paths(var, paths.clone())? {
            self.apply(&[change])?;
            notified = true;
        }
        let mut removed_direct = false;
        for path in &paths {
            removed_direct |= self.remove_path_entry("PATH", path)?;
        }
        let current = self.read(var)?;
        let ensured =
            !raw_text(current.as_ref())?.is_empty() && self.ensure_path_reference(reference)?;
        if (removed_direct || ensured) && !notified {
            self.notify();
        }
        Ok(())
    }
    /// Add entries to an explicit environment path list and notify Windows listeners.
    pub fn add_paths(&self, name: &str, paths: Vec<String>) -> Result<(), StateError> {
        if ![
            "PATH",
            "PSModulePath",
            DOKAN_PATH_ENV,
            DOKAN_GLOBAL_PATH_ENV,
        ]
        .iter()
        .any(|allowed| name.eq_ignore_ascii_case(allowed))
        {
            return Err(invalid(Path::new(name), "unsupported path-list variable"));
        }
        let Some(change) = self.prepare_paths(name, paths)? else {
            if let Some(reference) = dokan_path_reference_for(name) {
                let current = self.read(name)?;
                if !raw_text(current.as_ref())?.is_empty()
                    && self.ensure_path_reference(reference)?
                {
                    self.notify();
                }
            }
            return Ok(());
        };
        self.apply(&[change])
    }
    /// Verify without mutating that prepending `%VAR%` to `PATH` stays within Windows limits.
    pub(super) fn preflight_path_reference(&self, reference: &str) -> Result<(), StateError> {
        let current = self.read("PATH")?;
        let text = raw_text(current.as_ref())?;
        if text.split(';').any(|part| same_path(part, reference)) {
            return Ok(());
        }
        let value = if text.is_empty() {
            reference.to_owned()
        } else {
            format!("{reference};{text}")
        };
        if value.encode_utf16().count() > 32767 {
            return Err(invalid(Path::new("PATH"), "path-list is too long"));
        }
        Ok(())
    }
    /// Ensure an unexpanded `%VAR%` reference is present in `PATH` with `REG_EXPAND_SZ`.
    fn ensure_path_reference(&self, reference: &str) -> Result<bool, StateError> {
        let current = self.read("PATH")?;
        let text = raw_text(current.as_ref())?;
        if text.split(';').any(|part| same_path(part, reference)) {
            if current.as_ref().is_some_and(|value| value.kind != 2) {
                self.write("PATH", Some(&RawValue::with_kind(&text, 2)))?;
                return Ok(true);
            }
            return Ok(false);
        }
        let value = if text.is_empty() {
            reference.to_owned()
        } else {
            format!("{reference};{text}")
        };
        if value.encode_utf16().count() > 32767 {
            return Err(invalid(Path::new("PATH"), "path-list is too long"));
        }
        self.write("PATH", Some(&RawValue::with_kind(&value, 2)))?;
        Ok(true)
    }
    /// Remove a single matching entry from a path-list variable, deleting it if empty.
    fn remove_path_entry(&self, name: &str, target: &str) -> Result<bool, StateError> {
        self.remove_path_entry_with_kind(name, target, None)
    }
    /// Remove a matching entry and optionally restore `REG_SZ` when no `%` references remain.
    fn remove_path_entry_with_kind(
        &self,
        name: &str,
        target: &str,
        restore_kind: Option<u32>,
    ) -> Result<bool, StateError> {
        let Some(current) = self.read(name)? else {
            return Ok(false);
        };
        let text = raw_text(Some(&current))?;
        let entries: Vec<_> = text
            .split(';')
            .filter(|part| !same_path(part, target))
            .collect();
        let value = entries.join(";");
        if value == text {
            return Ok(false);
        }
        let kind = if restore_kind == Some(1) && !value.contains('%') {
            1
        } else {
            current.kind
        };
        let raw = (!value.is_empty()).then(|| RawValue::with_kind(&value, kind));
        self.write(name, raw.as_ref())?;
        Ok(true)
    }
    /// Match Windows registry key identity independently of spelling case.
    pub(super) fn same_key(&self, other: &Self) -> bool {
        self.scope == other.scope && self.key.eq_ignore_ascii_case(&other.key)
    }
    /// Validate deserialized key metadata before allowing registry effects.
    pub(super) fn valid(&self) -> bool {
        !self.key.is_empty() && !self.key.contains('\0') && self.key.len() <= 1024
    }
    /// Capture prior raw values before any native mutation so recovery can compare them.
    pub(super) fn prepare(
        &self,
        values: BTreeMap<String, String>,
    ) -> Result<Vec<EnvironmentChange>, StateError> {
        if values.len() > 64 {
            return Err(invalid(
                Path::new("env_set"),
                "too many environment variables",
            ));
        }
        let mut names = std::collections::HashSet::new();
        if values
            .keys()
            .any(|name| !names.insert(name.to_ascii_lowercase()))
        {
            return Err(invalid(
                Path::new("env_set"),
                "duplicate environment variable names",
            ));
        }
        values
            .into_iter()
            .map(|(name, value)| {
                if name.is_empty()
                    || name.contains(['=', '\0'])
                    || name.len() > 255
                    || value.contains('\0')
                    || value.encode_utf16().count() > 32767
                {
                    return Err(invalid(
                        Path::new("env_set"),
                        "invalid environment name or value",
                    ));
                }
                if dokan_path_reference_for(&name).is_some() {
                    return Err(invalid(
                        Path::new(&name),
                        "env_set cannot overwrite Dokan-managed PATH variables",
                    ));
                }
                Ok(EnvironmentChange {
                    previous: self.read(&name)?,
                    name,
                    value,
                    added: Vec::new(),
                    path_previous_kind: None,
                })
            })
            .collect()
    }
    /// Apply only the captured old value or accept a previously applied value on recovery.
    pub(super) fn apply(&self, changes: &[EnvironmentChange]) -> Result<(), StateError> {
        tracing::debug!(variables = changes.len(), "Applying user environment");
        for change in changes {
            if !change.added.is_empty() {
                continue;
            }
            let current = self.read(&change.name)?;
            if current != RawValue::desired(&change.value) && current != change.previous {
                return Err(invalid(
                    Path::new("env_set"),
                    "environment value changed during installation",
                ));
            }
        }
        for change in changes {
            if !change.added.is_empty() {
                let current = self.read(&change.name)?;
                let text = raw_text(current.as_ref())?;
                let mut entries: Vec<_> = change
                    .added
                    .iter()
                    .filter(|entry| !text.split(';').any(|part| same_path(part, entry)))
                    .cloned()
                    .collect();
                if !entries.is_empty() {
                    if !text.is_empty() {
                        entries.push(text);
                    }
                    let value = entries.join(";");
                    if value.encode_utf16().count() > 32767 {
                        return Err(invalid(Path::new(&change.name), "path-list is too long"));
                    }
                    let kind = match current.as_ref() {
                        Some(existing)
                            if existing.kind == 2
                                || entries.iter().any(|entry| entry.contains('%')) =>
                        {
                            2
                        }
                        Some(existing) => existing.kind,
                        None => default_path_list_kind(&change.name, &entries),
                    };
                    self.write(&change.name, Some(&RawValue::with_kind(&value, kind)))?;
                }
                if let Some(reference) = dokan_path_reference_for(&change.name) {
                    self.ensure_path_reference(reference)?;
                }
                continue;
            }
            let desired = RawValue::desired(&change.value);
            if self.read(&change.name)? != desired {
                self.write(&change.name, desired.as_ref())?;
            }
        }
        self.notify();
        Ok(())
    }
    /// Preserve edits made after install and restore only values still owned by this package.
    pub(super) fn remove(&self, changes: &[EnvironmentChange]) -> Result<(), StateError> {
        for change in changes {
            if !change.added.is_empty() {
                let current = self.read(&change.name)?;
                let text = raw_text(current.as_ref())?;
                let default_kind = default_path_list_kind(&change.name, &change.added);
                if text == change.value
                    && current.as_ref().map(|v| v.kind)
                        == Some(change.previous.as_ref().map_or(default_kind, |v| v.kind))
                {
                    self.write(&change.name, change.previous.as_ref())?;
                } else {
                    let entries: Vec<_> = text
                        .split(';')
                        .filter(|part| !change.added.iter().any(|entry| same_path(part, entry)))
                        .collect();
                    let value = entries.join(";");
                    if value != text {
                        let raw = (!value.is_empty()).then(|| {
                            RawValue::with_kind(
                                &value,
                                current.as_ref().map_or(default_kind, |v| v.kind),
                            )
                        });
                        self.write(&change.name, raw.as_ref())?;
                    }
                }
                if let Some(reference) = dokan_path_reference_for(&change.name) {
                    let remaining = self.read(&change.name)?;
                    if remaining.is_none() || raw_text(remaining.as_ref())?.is_empty() {
                        self.remove_path_entry_with_kind(
                            "PATH",
                            reference,
                            change.path_previous_kind,
                        )?;
                    }
                }
                continue;
            }
            if self.read(&change.name)? == RawValue::desired(&change.value) {
                self.write(&change.name, change.previous.as_ref())?;
            }
        }
        self.notify();
        Ok(())
    }
    /// Select the Windows registry hive corresponding to this target scope.
    #[cfg(windows)]
    fn hive(&self) -> winreg::HKEY {
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        match self.scope {
            EnvironmentScope::User => HKEY_CURRENT_USER,
            EnvironmentScope::Machine => HKEY_LOCAL_MACHINE,
        }
    }
    /// Read bounded registry values without expanding or converting their original type.
    #[cfg(windows)]
    fn read(&self, name: &str) -> Result<Option<RawValue>, StateError> {
        use winreg::{
            RegKey,
            enums::{KEY_READ, REG_EXPAND_SZ, REG_SZ},
        };
        let key = match RegKey::predef(self.hive()).open_subkey_with_flags(&self.key, KEY_READ) {
            Ok(key) => key,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(error("read environment", Path::new(&self.key), e)),
        };
        match key.get_raw_value(name) {
            Ok(value)
                if value.bytes.len() <= VALUE_LIMIT
                    && matches!(value.vtype, REG_SZ | REG_EXPAND_SZ) =>
            {
                Ok(Some(RawValue {
                    kind: value.vtype as u32,
                    bytes: value.bytes.into_owned(),
                }))
            }
            Ok(_) => Err(invalid(
                Path::new("env_set"),
                "existing environment value has unsupported type or size",
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(error("read environment", Path::new(&self.key), e)),
        }
    }
    /// Persist a string or its original raw predecessor to the explicitly selected key.
    #[cfg(windows)]
    fn write(&self, name: &str, value: Option<&RawValue>) -> Result<(), StateError> {
        use winreg::{
            RegKey, RegValue,
            enums::{REG_EXPAND_SZ, REG_SZ},
        };
        let key = RegKey::predef(self.hive())
            .create_subkey(&self.key)
            .map_err(|e| self.write_error("open environment", e))?
            .0;
        let result = match value {
            Some(value) => key.set_raw_value(
                name,
                &RegValue {
                    bytes: value.bytes.clone().into(),
                    vtype: if value.kind == REG_EXPAND_SZ as u32 {
                        REG_EXPAND_SZ
                    } else {
                        REG_SZ
                    },
                },
            ),
            None => key.delete_value(name),
        };
        match result {
            Ok(()) => Ok(()),
            Err(e) if value.is_none() && e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(self.write_error("write environment", e)),
        }
    }
    /// Explain machine environment permission denials in plain terms.
    #[cfg(windows)]
    fn write_error(&self, action: &'static str, source: std::io::Error) -> StateError {
        if self.scope == EnvironmentScope::Machine
            && source.kind() == std::io::ErrorKind::PermissionDenied
        {
            return invalid(
                Path::new(&self.key),
                "machine environment requires an elevated terminal",
            );
        }
        error(action, Path::new(&self.key), source)
    }
    /// Reflect the explicit registry target after native removal for post-uninstall process context.
    #[cfg(windows)]
    pub(super) fn process_patch(
        &self,
        changes: &[EnvironmentChange],
    ) -> Result<BTreeMap<String, Option<String>>, StateError> {
        changes
            .iter()
            .map(|change| {
                let value = self
                    .read(&change.name)?
                    .map(|raw| {
                        let (pairs, remainder) = raw.bytes.as_chunks::<2>();
                        if !remainder.is_empty() {
                            return Err(invalid(
                                Path::new("env_set"),
                                "invalid environment UTF-16",
                            ));
                        }
                        let units: Vec<_> = pairs
                            .iter()
                            .map(|b| u16::from_le_bytes([b[0], b[1]]))
                            .take_while(|u| *u != 0)
                            .collect();
                        String::from_utf16(&units).map_err(|_| {
                            invalid(Path::new("env_set"), "invalid environment UTF-16")
                        })
                    })
                    .transpose()?;
                Ok((change.name.clone(), value))
            })
            .collect()
    }
    /// Notify Windows listeners after changing the real user or machine environment.
    fn notify(&self) {
        #[cfg(windows)]
        let real = matches!(
            self.scope,
            EnvironmentScope::User if self.key.eq_ignore_ascii_case(USER_ENVIRONMENT_KEY)
        ) || matches!(
            self.scope,
            EnvironmentScope::Machine if self.key.eq_ignore_ascii_case(MACHINE_ENVIRONMENT_KEY)
        );
        #[cfg(windows)]
        if real {
            use windows::{
                Win32::{
                    Foundation::{LPARAM, WPARAM},
                    UI::WindowsAndMessaging::{
                        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
                    },
                },
                core::w,
            };
            // SAFETY: The constant UTF-16 string remains valid throughout this bounded synchronous call.
            unsafe {
                let _ = SendMessageTimeoutW(
                    HWND_BROADCAST,
                    WM_SETTINGCHANGE,
                    WPARAM(0),
                    LPARAM(w!("Environment").as_ptr() as isize),
                    SMTO_ABORTIFHUNG,
                    1000,
                    None,
                );
            }
        }
    }
    /// Track only newly inserted path-list entries so other packages and later edits survive removal.
    pub(super) fn prepare_paths(
        &self,
        name: &str,
        paths: Vec<String>,
    ) -> Result<Option<EnvironmentChange>, StateError> {
        let previous = self.read(name)?;
        let text = raw_text(previous.as_ref())?;
        let mut added = Vec::new();
        for path in paths {
            if path.is_empty() || path.contains([';', '\0']) || path.encode_utf16().count() > 32767
            {
                return Err(invalid(Path::new(name), "invalid path-list entry"));
            }
            if !text.split(';').any(|part| same_path(part, &path))
                && !added.iter().any(|part: &String| same_path(part, &path))
            {
                added.push(path);
            }
        }
        if added.is_empty() {
            return Ok(None);
        }
        let mut entries = added.clone();
        if !text.is_empty() {
            entries.push(text);
        }
        let value = entries.join(";");
        if value.encode_utf16().count() > 32767 {
            return Err(invalid(Path::new(name), "path-list is too long"));
        }
        let path_previous_kind = if dokan_path_reference_for(name).is_some() {
            self.read("PATH")?
                .and_then(|value| (value.kind == 1).then_some(1))
        } else {
            None
        };
        Ok(Some(EnvironmentChange {
            name: name.to_owned(),
            value,
            previous,
            added,
            path_previous_kind,
        }))
    }
    #[cfg(not(windows))]
    fn read(&self, _: &str) -> Result<Option<RawValue>, StateError> {
        Err(invalid(
            Path::new("env_set"),
            "user environment requires Windows",
        ))
    }
    #[cfg(not(windows))]
    fn write(&self, _: &str, _: Option<&RawValue>) -> Result<(), StateError> {
        Err(invalid(
            Path::new("env_set"),
            "user environment requires Windows",
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RawValue {
    kind: u32,
    bytes: Vec<u8>,
}

impl RawValue {
    /// Windows treats an empty environment value as removal.
    fn desired(value: &str) -> Option<Self> {
        (!value.is_empty()).then(|| Self::text(value))
    }
    /// Encode REG_SZ without expanding percent variables or losing UTF-16 content.
    fn text(value: &str) -> Self {
        Self::with_kind(value, 1)
    }
    /// Preserve a path-list's existing registry type when changing individual entries.
    fn with_kind(value: &str, kind: u32) -> Self {
        Self {
            kind,
            bytes: value
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect(),
        }
    }
}

/// Persisted comparison and undo data. Values are never emitted in diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentChange {
    pub name: String,
    pub value: String,
    previous: Option<RawValue>,
    #[serde(default)]
    pub(crate) added: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path_previous_kind: Option<u32>,
}

impl EnvironmentChange {
    /// Permit recovery to retain a subset of path entries that still existed at update admission.
    pub(super) fn retained_from(&self, original: &Self) -> bool {
        self.name == original.name
            && self.value == original.value
            && self.previous == original.previous
            && self.path_previous_kind == original.path_previous_kind
            && self
                .added
                .iter()
                .all(|entry| original.added.contains(entry))
            && (self.added.is_empty() == original.added.is_empty())
    }
}

/// Compare Windows path-list entries without changing their stored spelling.
pub(crate) fn same_path(left: &str, right: &str) -> bool {
    left.trim_matches('"')
        .replace('/', "\\")
        .trim_end_matches('\\')
        .eq_ignore_ascii_case(
            right
                .trim_matches('"')
                .replace('/', "\\")
                .trim_end_matches('\\'),
        )
}

/// Decode a bounded string registry value while preserving its raw form for conditional undo.
fn raw_text(raw: Option<&RawValue>) -> Result<String, StateError> {
    let Some(raw) = raw else {
        return Ok(String::new());
    };
    let (pairs, remainder) = raw.bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(invalid(
            Path::new("environment"),
            "invalid environment UTF-16",
        ));
    }
    String::from_utf16(
        &pairs
            .iter()
            .map(|b| u16::from_le_bytes(*b))
            .take_while(|u| *u != 0)
            .collect::<Vec<_>>(),
    )
    .map_err(|_| invalid(Path::new("environment"), "invalid environment UTF-16"))
}

/// Bound deserialized ownership data before touching registry values.
pub(super) fn valid(changes: &[EnvironmentChange]) -> bool {
    changes.len() <= 64
        && changes.iter().all(|v| {
            !v.name.is_empty()
                && v.name.len() <= 255
                && !v.name.contains(['=', '\0'])
                && !v.value.contains('\0')
                && v.value.encode_utf16().count() <= 32767
                && v.added.len() <= 64
                && (v.added.is_empty()
                    || [
                        "PATH",
                        "PSModulePath",
                        DOKAN_PATH_ENV,
                        DOKAN_GLOBAL_PATH_ENV,
                    ]
                    .iter()
                    .any(|name| v.name.eq_ignore_ascii_case(name)))
                && v.added.iter().all(|entry| {
                    !entry.is_empty() && !entry.contains([';', '\0']) && entry.len() <= 4096
                })
                && v.previous
                    .as_ref()
                    .is_none_or(|p| matches!(p.kind, 1 | 2) && p.bytes.len() <= VALUE_LIMIT)
                && v.path_previous_kind
                    .is_none_or(|kind| matches!(kind, 1 | 2))
        })
}

#[cfg(all(test, windows))]
mod tests {
    use winreg::{
        RegKey, RegValue,
        enums::{HKEY_CURRENT_USER, REG_EXPAND_SZ},
    };

    use super::*;

    /// Do not adopt preexisting paths, and restore only entries still present when an update starts.
    #[test]
    fn path_ownership_retains_registry_type_preexisting_entries_and_user_removals() {
        let fixture = tempfile::tempdir().unwrap();
        let path = format!(
            r"Software\dokan\Tests\{}",
            fixture.path().file_name().unwrap().to_string_lossy()
        );
        let target = EnvironmentTarget::at_key(path.clone()).unwrap();
        let key = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(&path)
            .unwrap()
            .0;
        let baseline = RawValue::with_kind(r"%USERPROFILE%\bin;C:\Existing", 2);
        target.write("PATH", Some(&baseline)).unwrap();
        assert!(
            target
                .prepare_paths("PATH", vec![r"c:/existing/".to_owned()])
                .unwrap()
                .is_none()
        );
        let changes = vec![
            target
                .prepare_paths(
                    "PATH",
                    vec![
                        r"C:\One".to_owned(),
                        r"C:\Two".to_owned(),
                        r"C:\Existing".to_owned(),
                    ],
                )
                .unwrap()
                .unwrap(),
        ];
        target.apply(&changes).unwrap();
        target.apply(&changes).unwrap();
        assert_eq!(
            key.get_value::<String, _>("PATH").unwrap(),
            r"C:\One;C:\Two;%USERPROFILE%\bin;C:\Existing"
        );
        assert_eq!(key.get_raw_value("PATH").unwrap().vtype, REG_EXPAND_SZ);
        target.remove(&changes).unwrap();
        assert_eq!(target.read("PATH").unwrap(), Some(baseline));
        target.apply(&changes).unwrap();
        target
            .write(
                "PATH",
                Some(&RawValue::with_kind(
                    r"C:\Two;%USERPROFILE%\bin;C:\Existing;C:\Foreign",
                    2,
                )),
            )
            .unwrap();
        let (owned, _) = target.owned_changes(&changes).unwrap();
        target.remove(&owned).unwrap();
        target.restore_owned(&owned).unwrap();
        assert_eq!(
            key.get_value::<String, _>("PATH").unwrap(),
            r"C:\Two;%USERPROFILE%\bin;C:\Existing;C:\Foreign"
        );
        target.remove(&changes).unwrap();
        assert_eq!(
            key.get_value::<String, _>("PATH").unwrap(),
            r"%USERPROFILE%\bin;C:\Existing;C:\Foreign"
        );
        target
            .add_paths("PATH", vec![r"C:\Dokan\shims".to_owned()])
            .unwrap();
        target
            .add_paths("PATH", vec![r"c:/dokan/shims/".to_owned()])
            .unwrap();
        assert_eq!(
            key.get_value::<String, _>("PATH").unwrap(),
            r"C:\Dokan\shims;%USERPROFILE%\bin;C:\Existing;C:\Foreign"
        );
        RegKey::predef(HKEY_CURRENT_USER)
            .delete_subkey_all(&path)
            .unwrap();
    }

    /// Apply idempotently, restore the exact original registry type and preserve external edits.
    #[test]
    fn environment_restores_raw_values_and_preserves_later_changes() {
        let fixture = tempfile::tempdir().unwrap();
        let path = format!(
            r"Software\dokan\Tests\{}",
            fixture.path().file_name().unwrap().to_string_lossy()
        );
        let target = EnvironmentTarget::at_key(path.clone()).unwrap();
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(&path)
            .unwrap();
        let bytes = "%APPDATA%\\config"
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let old = RegValue {
            vtype: REG_EXPAND_SZ,
            bytes,
        };
        key.set_raw_value("CONFIG", &old).unwrap();
        let changes = target
            .prepare(BTreeMap::from([
                ("CONFIG".to_owned(), "expanded".to_owned()),
                ("CREATED".to_owned(), "new".to_owned()),
            ]))
            .unwrap();
        target.apply(&changes).unwrap();
        target.apply(&changes).unwrap();
        key.set_value("CREATED", &"user changed").unwrap();
        target.remove(&changes).unwrap();
        assert_eq!(key.get_raw_value("CONFIG").unwrap(), old);
        assert_eq!(
            key.get_value::<String, _>("CREATED").unwrap(),
            "user changed"
        );
        let changes = target
            .prepare(BTreeMap::from([("CONFIG".to_owned(), String::new())]))
            .unwrap();
        target.apply(&changes).unwrap();
        assert!(key.get_raw_value("CONFIG").is_err());
        target.remove(&changes).unwrap();
        assert_eq!(key.get_raw_value("CONFIG").unwrap(), old);
        assert!(
            target
                .prepare(BTreeMap::from([
                    ("CONFIG".to_owned(), "a".to_owned()),
                    ("config".to_owned(), "b".to_owned())
                ]))
                .is_err()
        );
        RegKey::predef(HKEY_CURRENT_USER)
            .delete_subkey_all(&path)
            .unwrap();
    }

    /// Serialize machine targets with their scope and default legacy records to user scope.
    #[test]
    fn environment_target_scope_serializes_and_defaults_to_user() {
        let machine = EnvironmentTarget::machine();
        assert_eq!(machine.scope(), EnvironmentScope::Machine);
        let json = serde_json::to_value(&machine).unwrap();
        assert_eq!(json["scope"], "machine");
        assert_eq!(
            json["key"],
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"
        );
        let legacy: EnvironmentTarget =
            serde_json::from_value(serde_json::json!({ "key": "Environment" })).unwrap();
        assert_eq!(legacy.scope(), EnvironmentScope::User);
        assert_eq!(legacy, EnvironmentTarget::current_user());
        let same_key_other_scope = EnvironmentTarget {
            scope: EnvironmentScope::Machine,
            key: "Environment".to_owned(),
        };
        assert!(!legacy.same_key(&same_key_other_scope));
        assert_eq!(legacy.dokan_path_var(), DOKAN_PATH_ENV);
        assert_eq!(legacy.dokan_path_reference(), "%DOKAN_PATH%");
        assert_eq!(machine.dokan_path_var(), DOKAN_GLOBAL_PATH_ENV);
        assert_eq!(machine.dokan_path_reference(), "%DOKAN_GLOBAL_PATH%");
    }

    /// Store Dokan entries in `DOKAN_PATH` as `REG_SZ` and keep `%DOKAN_PATH%` in expandable `PATH`.
    #[test]
    fn dokan_path_upgrades_path_kind_and_cleans_up_reference_when_empty() {
        use winreg::enums::REG_SZ;

        let fixture = tempfile::tempdir().unwrap();
        let path = format!(
            r"Software\dokan\Tests\{}",
            fixture.path().file_name().unwrap().to_string_lossy()
        );
        let target = EnvironmentTarget::at_key(path.clone()).unwrap();
        let key = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(&path)
            .unwrap()
            .0;
        key.set_raw_value(
            "PATH",
            &RegValue {
                vtype: REG_SZ,
                bytes: r"C:\Existing"
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect(),
            },
        )
        .unwrap();

        let first = target
            .prepare_paths(DOKAN_PATH_ENV, vec![r"C:\First".to_owned()])
            .unwrap()
            .unwrap();
        target.apply(std::slice::from_ref(&first)).unwrap();
        assert_eq!(key.get_raw_value(DOKAN_PATH_ENV).unwrap().vtype, REG_SZ);
        assert_eq!(
            key.get_value::<String, _>(DOKAN_PATH_ENV).unwrap(),
            r"C:\First"
        );
        assert_eq!(key.get_raw_value("PATH").unwrap().vtype, REG_EXPAND_SZ);
        assert_eq!(
            key.get_value::<String, _>("PATH").unwrap(),
            r"%DOKAN_PATH%;C:\Existing"
        );

        let second = target
            .prepare_paths(DOKAN_PATH_ENV, vec![r"C:\Second".to_owned()])
            .unwrap()
            .unwrap();
        target.apply(std::slice::from_ref(&second)).unwrap();
        assert_eq!(
            key.get_value::<String, _>(DOKAN_PATH_ENV).unwrap(),
            r"C:\Second;C:\First"
        );

        // Self-heal when `%DOKAN_PATH%` is missing, downgraded, or a direct duplicate exists.
        key.set_raw_value(
            "PATH",
            &RegValue {
                vtype: REG_SZ,
                bytes: r"%DOKAN_PATH%;C:\Existing"
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect(),
            },
        )
        .unwrap();
        target
            .add_dokan_paths(vec![r"c:/first/".to_owned()])
            .unwrap();
        assert_eq!(key.get_raw_value("PATH").unwrap().vtype, REG_EXPAND_SZ);

        key.set_value("PATH", &r"C:\First;C:\Existing").unwrap();
        target
            .add_dokan_paths(vec![r"c:/first/".to_owned(), r"c:/second/".to_owned()])
            .unwrap();
        assert_eq!(
            key.get_value::<String, _>("PATH").unwrap(),
            r"%DOKAN_PATH%;C:\Existing"
        );
        assert_eq!(key.get_raw_value("PATH").unwrap().vtype, REG_EXPAND_SZ);

        // Removing one owner retains `DOKAN_PATH` and `%DOKAN_PATH%`.
        target.remove(&[second]).unwrap();
        assert_eq!(
            key.get_value::<String, _>(DOKAN_PATH_ENV).unwrap(),
            r"C:\First"
        );
        assert_eq!(
            key.get_value::<String, _>("PATH").unwrap(),
            r"%DOKAN_PATH%;C:\Existing"
        );
        assert_eq!(key.get_raw_value("PATH").unwrap().vtype, REG_EXPAND_SZ);

        // Removing the upgrading owner last deletes `DOKAN_PATH`, removes `%DOKAN_PATH%`, and restores `REG_SZ`.
        target.remove(&[first]).unwrap();
        assert!(key.get_raw_value(DOKAN_PATH_ENV).is_err());
        assert_eq!(key.get_value::<String, _>("PATH").unwrap(), r"C:\Existing");
        assert_eq!(key.get_raw_value("PATH").unwrap().vtype, REG_SZ);

        // Keep `REG_EXPAND_SZ` when another `%VAR%` entry remains in `PATH`.
        key.set_raw_value(
            "PATH",
            &RegValue {
                vtype: REG_SZ,
                bytes: r"C:\Existing;%OTHER_VAR%"
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect(),
            },
        )
        .unwrap();
        let third = target
            .prepare_paths(DOKAN_PATH_ENV, vec![r"C:\Third".to_owned()])
            .unwrap()
            .unwrap();
        target.apply(std::slice::from_ref(&third)).unwrap();
        assert_eq!(key.get_raw_value("PATH").unwrap().vtype, REG_EXPAND_SZ);
        target.remove(&[third]).unwrap();
        assert!(key.get_raw_value(DOKAN_PATH_ENV).is_err());
        assert_eq!(
            key.get_value::<String, _>("PATH").unwrap(),
            r"C:\Existing;%OTHER_VAR%"
        );
        assert_eq!(key.get_raw_value("PATH").unwrap().vtype, REG_EXPAND_SZ);

        RegKey::predef(HKEY_CURRENT_USER)
            .delete_subkey_all(&path)
            .unwrap();
    }

    /// Reserve Dokan-managed PATH variable names unconditionally in `EnvironmentTarget::prepare`.
    #[test]
    fn prepare_rejects_dokan_managed_path_variables() {
        let fixture = tempfile::tempdir().unwrap();
        let path = format!(
            r"Software\dokan\Tests\{}",
            fixture.path().file_name().unwrap().to_string_lossy()
        );
        let target = EnvironmentTarget::at_key(path).unwrap();
        for name in [DOKAN_PATH_ENV, DOKAN_GLOBAL_PATH_ENV, "dokan_path"] {
            assert!(
                target
                    .prepare(BTreeMap::from([(name.to_owned(), r"C:\Bad".to_owned())]))
                    .is_err(),
                "{name} should be reserved"
            );
        }
    }
}
