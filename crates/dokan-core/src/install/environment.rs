//! Explicit user registry environment with journaled ownership and conditional undo.
use super::{
    StateError,
    fs::{error, invalid},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

const VALUE_LIMIT: usize = 64 * 1024;

/// An explicit HKCU environment key. Tests use a private key, never HKCU/Environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserEnvironment {
    key: String,
}
impl UserEnvironment {
    /// Recheck the original baseline of still-needed variables after conditional deactivation.
    pub(super) fn check_baseline(
        &self,
        changes: &[EnvironmentChange],
        values: &BTreeMap<String, String>,
    ) -> Result<(), StateError> {
        for change in changes {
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
            key: "Environment".to_owned(),
        }
    }
    /// Select a dedicated HKCU key for an isolated caller or test.
    pub fn at_key(key: String) -> Result<Self, StateError> {
        if key.is_empty() || key.contains('\0') || key.len() > 1024 {
            return Err(invalid(
                Path::new("env_set"),
                "invalid environment registry key",
            ));
        }
        Ok(Self { key })
    }
    /// Match Windows registry key identity independently of spelling case.
    pub(super) fn same_key(&self, other: &Self) -> bool {
        self.key.eq_ignore_ascii_case(&other.key)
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
                Ok(EnvironmentChange {
                    previous: self.read(&name)?,
                    name,
                    value,
                })
            })
            .collect()
    }
    /// Apply only the captured old value or accept a previously applied value on recovery.
    pub(super) fn apply(&self, changes: &[EnvironmentChange]) -> Result<(), StateError> {
        tracing::debug!(variables = changes.len(), "Applying user environment");
        for change in changes {
            let current = self.read(&change.name)?;
            if current != RawValue::desired(&change.value) && current != change.previous {
                return Err(invalid(
                    Path::new("env_set"),
                    "environment value changed during installation",
                ));
            }
        }
        for change in changes {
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
            if self.read(&change.name)? == RawValue::desired(&change.value) {
                self.write(&change.name, change.previous.as_ref())?;
            }
        }
        self.notify();
        Ok(())
    }
    /// Read bounded registry values without expanding or converting their original type.
    #[cfg(windows)]
    fn read(&self, name: &str) -> Result<Option<RawValue>, StateError> {
        use winreg::{
            RegKey,
            enums::{HKEY_CURRENT_USER, KEY_READ, REG_EXPAND_SZ, REG_SZ},
        };
        let key =
            match RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(&self.key, KEY_READ) {
                Ok(key) => key,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(error("read user environment", Path::new(&self.key), e)),
            };
        match key.get_raw_value(name) {
            Ok(value)
                if value.bytes.len() <= VALUE_LIMIT
                    && matches!(value.vtype, REG_SZ | REG_EXPAND_SZ) =>
            {
                Ok(Some(RawValue {
                    kind: value.vtype as u32,
                    bytes: value.bytes,
                }))
            }
            Ok(_) => Err(invalid(
                Path::new("env_set"),
                "existing environment value has unsupported type or size",
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(error("read user environment", Path::new(&self.key), e)),
        }
    }
    /// Persist a string or its original raw predecessor to the explicitly selected key.
    #[cfg(windows)]
    fn write(&self, name: &str, value: Option<&RawValue>) -> Result<(), StateError> {
        use winreg::{
            RegKey, RegValue,
            enums::{HKEY_CURRENT_USER, REG_EXPAND_SZ, REG_SZ},
        };
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(&self.key)
            .map_err(|e| error("open user environment", Path::new(&self.key), e))?;
        let result = match value {
            Some(value) => key.set_raw_value(
                name,
                &RegValue {
                    bytes: value.bytes.clone(),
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
            Err(e) => Err(error("write user environment", Path::new(&self.key), e)),
        }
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
    /// Notify Windows listeners after changing the actual user environment.
    fn notify(&self) {
        #[cfg(windows)]
        if self.key == "Environment" {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::{
                Win32::UI::WindowsAndMessaging::{
                    HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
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
        Self {
            kind: 1,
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
                && v.previous
                    .as_ref()
                    .is_none_or(|p| matches!(p.kind, 1 | 2) && p.bytes.len() <= VALUE_LIMIT)
        })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use winreg::{
        RegKey, RegValue,
        enums::{HKEY_CURRENT_USER, REG_EXPAND_SZ},
    };

    /// Apply idempotently, restore the exact original registry type and preserve external edits.
    #[test]
    fn environment_restores_raw_values_and_preserves_later_changes() {
        let fixture = tempfile::tempdir().unwrap();
        let path = format!(
            r"Software\Dokan\Tests\{}",
            fixture.path().file_name().unwrap().to_string_lossy()
        );
        let target = UserEnvironment::at_key(path.clone()).unwrap();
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
}
