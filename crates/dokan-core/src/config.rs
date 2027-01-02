//! Validated user configuration stored below an explicit Dokan root.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{Error as _, IgnoredAny, MapAccess, Visitor},
};
use serde_json::{Map, Value};
use thiserror::Error;

pub const CONFIG_FILE: &str = "config.json";
const LOCK_FILE: &str = "config.lock";
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
const INTERVAL: &str = "bucket_update_interval";
const WORKERS: &str = "bucket_update_workers";
const MAX_ACTIVE_FILES: &str = "download_max_active_files";
const MAX_SEGMENTS: &str = "download_max_segments";
const HEADER_GAP: &str = "header_gap";
const USE_DOKAN_PATH: &str = "use_dokan_path";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    Interval,
    Workers,
    MaxActiveFiles,
    MaxSegments,
    HeaderGap,
    UseDokanPath,
}

impl Setting {
    /// Supported configuration settings in canonical order.
    pub const ALL: &[Self] = &[
        Self::Interval,
        Self::Workers,
        Self::MaxActiveFiles,
        Self::MaxSegments,
        Self::HeaderGap,
        Self::UseDokanPath,
    ];

    /// Resolve a public setting name to its supported key.
    pub fn parse(name: &str) -> Result<Self, ConfigError> {
        match name {
            INTERVAL => Ok(Self::Interval),
            WORKERS => Ok(Self::Workers),
            MAX_ACTIVE_FILES => Ok(Self::MaxActiveFiles),
            MAX_SEGMENTS => Ok(Self::MaxSegments),
            HEADER_GAP => Ok(Self::HeaderGap),
            USE_DOKAN_PATH => Ok(Self::UseDokanPath),
            _ => Err(ConfigError::UnknownSetting(name.to_owned())),
        }
    }

    /// Return the canonical JSON name for this setting.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Interval => INTERVAL,
            Self::Workers => WORKERS,
            Self::MaxActiveFiles => MAX_ACTIVE_FILES,
            Self::MaxSegments => MAX_SEGMENTS,
            Self::HeaderGap => HEADER_GAP,
            Self::UseDokanPath => USE_DOKAN_PATH,
        }
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("configuration file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("configuration JSON in {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("configuration must be a JSON object")]
    NotObject,
    #[error("configuration file exceeds 1 MiB")]
    TooLarge,
    #[error("unknown configuration setting: {0}")]
    UnknownSetting(String),
    #[error("invalid value for configuration setting {name}: {reason}")]
    InvalidValue { name: String, reason: &'static str },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Config {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bucket_update_interval: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bucket_update_workers: Option<NonZeroUsize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_max_active_files: Option<NonZeroUsize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_max_segments: Option<NonZeroUsize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header_gap: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_dokan_path: Option<bool>,
}

/// Deserialize only JSON objects, ignoring unknown fields and validating known values.
impl<'de> Deserialize<'de> for Config {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ConfigVisitor;

        impl<'de> Visitor<'de> for ConfigVisitor {
            type Value = Config;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a configuration JSON object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut config = Config::default();
                while let Some(name) = map.next_key::<String>()? {
                    match name.as_str() {
                        INTERVAL => {
                            let value = map.next_value::<Value>()?;
                            config.bucket_update_interval =
                                Some(parse_interval(&value).map_err(|reason| {
                                    A::Error::custom(format!("{name}: {reason}"))
                                })?);
                        }
                        WORKERS => {
                            let value = map.next_value::<Value>()?;
                            config.bucket_update_workers =
                                Some(parse_workers(&value).map_err(|reason| {
                                    A::Error::custom(format!("{name}: {reason}"))
                                })?);
                        }
                        MAX_ACTIVE_FILES => {
                            let value = map.next_value::<Value>()?;
                            config.download_max_active_files =
                                Some(parse_active_files(&value).map_err(|reason| {
                                    A::Error::custom(format!("{name}: {reason}"))
                                })?);
                        }
                        MAX_SEGMENTS => {
                            let value = map.next_value::<Value>()?;
                            config.download_max_segments =
                                Some(parse_segments(&value).map_err(|reason| {
                                    A::Error::custom(format!("{name}: {reason}"))
                                })?);
                        }
                        HEADER_GAP => {
                            let value = map.next_value::<Value>()?;
                            config.header_gap =
                                Some(parse_bool(&value).map_err(|reason| {
                                    A::Error::custom(format!("{name}: {reason}"))
                                })?);
                        }
                        USE_DOKAN_PATH => {
                            let value = map.next_value::<Value>()?;
                            config.use_dokan_path =
                                Some(parse_bool(&value).map_err(|reason| {
                                    A::Error::custom(format!("{name}: {reason}"))
                                })?);
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(config)
            }
        }

        deserializer.deserialize_map(ConfigVisitor)
    }
}

/// Validate the configured bucket refresh interval in minutes.
fn parse_interval(value: &Value) -> Result<u64, &'static str> {
    let parsed = value
        .as_u64()
        .ok_or("expected an integer from 0 through 10080")?;
    if parsed > 10080 {
        return Err("must be between 0 and 10080");
    }
    Ok(parsed)
}

/// Validate a positive, bounded bucket worker count.
fn parse_workers(value: &Value) -> Result<NonZeroUsize, &'static str> {
    parse_positive(value, 32).ok_or("expected an integer from 1 through 32")
}

/// Validate the global in-flight request limit for downloads.
fn parse_active_files(value: &Value) -> Result<NonZeroUsize, &'static str> {
    parse_positive(value, 64).ok_or("expected an integer from 1 through 64")
}

/// Validate the maximum number of byte-range parts per split download.
fn parse_segments(value: &Value) -> Result<NonZeroUsize, &'static str> {
    parse_positive(value, 16).ok_or("expected an integer from 1 through 16")
}

/// Validate a boolean configuration value.
fn parse_bool(value: &Value) -> Result<bool, &'static str> {
    value.as_bool().ok_or("expected a boolean")
}

/// Convert a JSON integer in the inclusive positive range into a non-zero value.
fn parse_positive(value: &Value, maximum: u64) -> Option<NonZeroUsize> {
    value
        .as_u64()
        .filter(|number| (1..=maximum).contains(number))
        .and_then(|number| usize::try_from(number).ok())
        .and_then(NonZeroUsize::new)
}

#[derive(Clone, Debug, Serialize)]
pub struct ResolvedConfig {
    pub bucket_update_interval: u64,
    pub bucket_update_workers: NonZeroUsize,
    pub download_max_active_files: NonZeroUsize,
    pub download_max_segments: NonZeroUsize,
    pub header_gap: bool,
    pub use_dokan_path: bool,
}

impl ResolvedConfig {
    /// Apply resolved download preferences without changing other transfer limits.
    pub fn apply_download_options(&self, options: &mut crate::DownloadOptions) {
        options.max_active_files = self.download_max_active_files.get();
        options.max_segments = self.download_max_segments.get();
    }
}

impl Config {
    /// Fill omitted values from the shared bucket and downloader defaults.
    pub fn resolve(&self) -> ResolvedConfig {
        let bucket_defaults = crate::BucketUpdateOptions::default();
        let download_defaults = crate::DownloadOptions::default();
        ResolvedConfig {
            bucket_update_interval: self.bucket_update_interval.unwrap_or(15),
            bucket_update_workers: self
                .bucket_update_workers
                .unwrap_or(bucket_defaults.max_parallel_buckets),
            download_max_active_files: self
                .download_max_active_files
                .or_else(|| NonZeroUsize::new(download_defaults.max_active_files))
                .expect("download defaults are nonzero"),
            download_max_segments: self
                .download_max_segments
                .or_else(|| NonZeroUsize::new(download_defaults.max_segments))
                .expect("download defaults are nonzero"),
            header_gap: self.header_gap.unwrap_or(true),
            use_dokan_path: self.use_dokan_path.unwrap_or(true),
        }
    }

    /// Read an explicitly configured value for a typed setting.
    ///
    /// Boolean settings map `false` to `0` and `true` to `1` for compatibility with
    /// this numeric API. Use the typed struct fields when reading booleans.
    pub fn value(&self, setting: Setting) -> Option<u64> {
        match setting {
            Setting::Interval => self.bucket_update_interval,
            Setting::Workers => self.bucket_update_workers.map(|value| value.get() as u64),
            Setting::MaxActiveFiles => self
                .download_max_active_files
                .map(|value| value.get() as u64),
            Setting::MaxSegments => self.download_max_segments.map(|value| value.get() as u64),
            Setting::HeaderGap => self.header_gap.map(u64::from),
            Setting::UseDokanPath => self.use_dokan_path.map(u64::from),
        }
    }

    /// Read an explicitly configured value and reject unknown setting names.
    ///
    /// Boolean settings map `false` to `0` and `true` to `1` for compatibility with
    /// this numeric API. Use the typed struct fields when reading booleans.
    pub fn get(&self, name: &str) -> Result<Option<u64>, ConfigError> {
        Ok(self.value(Setting::parse(name)?))
    }
}

pub struct ConfigStore {
    root: PathBuf,
}

impl ConfigStore {
    /// Create a store rooted at the caller-selected Dokan directory.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Return the configuration file path without touching the filesystem.
    pub fn path(&self) -> PathBuf {
        self.root.join(CONFIG_FILE)
    }

    /// Load validated configuration without creating the root or config file.
    pub fn load(&self) -> Result<Config, ConfigError> {
        self.check_root(false)?;
        let Some(bytes) = read_file(&self.path())? else {
            return Ok(Config::default());
        };
        serde_json::from_slice(&bytes).map_err(|source| ConfigError::Json {
            path: self.path(),
            source,
        })
    }

    /// Set one known setting while retaining unknown configuration fields.
    pub fn set(&self, name: &str, value: &str) -> Result<(), ConfigError> {
        let setting = Setting::parse(name)?;
        let parsed = parse_setting(setting, value)?;
        self.modify(move |object| {
            object.insert(setting.name().to_owned(), parsed);
        })
    }

    /// Remove one known setting while retaining unknown configuration fields.
    pub fn remove(&self, name: &str) -> Result<(), ConfigError> {
        let setting = Setting::parse(name)?;
        self.modify(move |object| {
            object.remove(setting.name());
        })
    }

    /// Merge only explicitly supplied fields, leaving omitted settings unchanged.
    pub fn merge(&self, config: &Config) -> Result<(), ConfigError> {
        if let Some(interval) = config.bucket_update_interval {
            validate_number(Setting::Interval, interval)?;
        }
        if let Some(workers) = config.bucket_update_workers {
            validate_number(Setting::Workers, workers.get() as u64)?;
        }
        if let Some(active) = config.download_max_active_files {
            validate_number(Setting::MaxActiveFiles, active.get() as u64)?;
        }
        if let Some(segments) = config.download_max_segments {
            validate_number(Setting::MaxSegments, segments.get() as u64)?;
        }
        if config.bucket_update_interval.is_none()
            && config.bucket_update_workers.is_none()
            && config.download_max_active_files.is_none()
            && config.download_max_segments.is_none()
            && config.header_gap.is_none()
            && config.use_dokan_path.is_none()
        {
            return Ok(());
        }
        self.modify(|object| {
            if let Some(value) = config.bucket_update_interval {
                object.insert(INTERVAL.to_owned(), Value::from(value));
            }
            if let Some(value) = config.bucket_update_workers {
                object.insert(WORKERS.to_owned(), Value::from(value.get()));
            }
            if let Some(value) = config.download_max_active_files {
                object.insert(MAX_ACTIVE_FILES.to_owned(), Value::from(value.get()));
            }
            if let Some(value) = config.download_max_segments {
                object.insert(MAX_SEGMENTS.to_owned(), Value::from(value.get()));
            }
            if let Some(value) = config.header_gap {
                object.insert(HEADER_GAP.to_owned(), Value::from(value));
            }
            if let Some(value) = config.use_dokan_path {
                object.insert(USE_DOKAN_PATH.to_owned(), Value::from(value));
            }
        })
    }

    /// Serialize read-modify-write transactions with a stable root-level lock.
    fn modify(&self, operation: impl FnOnce(&mut Map<String, Value>)) -> Result<(), ConfigError> {
        self.check_root(true)?;
        let lock_path = self.root.join(LOCK_FILE);
        check_file_path(&lock_path)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|source| io_error(&lock_path, source))?;
        lock.lock().map_err(|source| io_error(&lock_path, source))?;

        let path = self.path();
        let mut value = match read_file(&path)? {
            None => Value::Object(Map::new()),
            Some(bytes) => serde_json::from_slice(&bytes).map_err(|source| ConfigError::Json {
                path: path.clone(),
                source,
            })?,
        };
        let object = value.as_object_mut().ok_or(ConfigError::NotObject)?;
        operation(object);
        Config::deserialize(&value).map_err(|source| ConfigError::Json {
            path: path.clone(),
            source,
        })?;
        let bytes = serde_json::to_vec_pretty(&value).map_err(|source| ConfigError::Json {
            path: path.clone(),
            source,
        })?;
        if bytes.len() as u64 > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge);
        }
        let mut temp = tempfile::Builder::new()
            .prefix(".config-")
            .tempfile_in(&self.root)
            .map_err(|source| io_error(&self.root, source))?;
        temp.write_all(&bytes)
            .and_then(|()| temp.as_file().sync_all())
            .map_err(|source| io_error(&path, source))?;
        temp.persist(&path)
            .map_err(|error| io_error(&path, error.error))?;
        Ok(())
    }

    /// Refuse linked or non-directory roots before accessing configuration paths.
    fn check_root(&self, create: bool) -> Result<(), ConfigError> {
        if create {
            fs::create_dir_all(&self.root).map_err(|source| io_error(&self.root, source))?;
        }
        match fs::symlink_metadata(&self.root) {
            Ok(metadata) if crate::fs_checks::is_link(&metadata) || !metadata.is_dir() => {
                Err(unsafe_path(&self.root, "ordinary directory"))
            }
            Ok(_) => Ok(()),
            Err(source) if source.kind() == io::ErrorKind::NotFound && !create => Ok(()),
            Err(source) => Err(io_error(&self.root, source)),
        }
    }
}

/// Read only ordinary files and reject links/reparse points before opening them.
fn read_file(path: &Path) -> Result<Option<Vec<u8>>, ConfigError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if crate::fs_checks::is_link(&metadata) || !metadata.is_file() => {
            return Err(unsafe_path(path, "ordinary file"));
        }
        Ok(_) => (),
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(io_error(path, source)),
    }
    let mut file = File::open(path).map_err(|source| io_error(path, source))?;
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| io_error(path, source))?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(ConfigError::TooLarge);
    }
    Ok(Some(bytes))
}

/// Parse and range-check a textual value for a known setting.
fn parse_setting(setting: Setting, value: &str) -> Result<Value, ConfigError> {
    let name = setting.name();
    if matches!(setting, Setting::HeaderGap | Setting::UseDokanPath) {
        let parsed = value
            .parse::<bool>()
            .map_err(|_| ConfigError::InvalidValue {
                name: name.to_owned(),
                reason: "expected true or false",
            })?;
        return Ok(Value::from(parsed));
    }
    let number = value
        .parse::<u64>()
        .map_err(|_| ConfigError::InvalidValue {
            name: name.to_owned(),
            reason: "expected a non-negative integer",
        })?;
    validate_number(setting, number)?;
    Ok(Value::from(number))
}

/// Apply the JSON field bounds to CLI values and manually constructed models.
fn validate_number(setting: Setting, number: u64) -> Result<(), ConfigError> {
    let value = Value::from(number);
    match setting {
        Setting::Interval => parse_interval(&value).map(|_| ()),
        Setting::Workers => parse_workers(&value).map(|_| ()),
        Setting::MaxActiveFiles => parse_active_files(&value).map(|_| ()),
        Setting::MaxSegments => parse_segments(&value).map(|_| ()),
        Setting::HeaderGap | Setting::UseDokanPath => Err("expected a boolean"),
    }
    .map_err(|reason| ConfigError::InvalidValue {
        name: setting.name().to_owned(),
        reason,
    })
}

/// Reject an existing path unless it is an ordinary file.
fn check_file_path(path: &Path) -> Result<(), ConfigError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if crate::fs_checks::is_link(&metadata) || !metadata.is_file() => {
            Err(unsafe_path(path, "ordinary file"))
        }
        Ok(_) => Ok(()),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(io_error(path, source)),
    }
}

/// Attach path context to a rejected non-ordinary filesystem entry.
fn unsafe_path(path: &Path, expected: &'static str) -> ConfigError {
    ConfigError::Io {
        path: path.to_owned(),
        source: io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("expected {expected}, found link or non-ordinary entry"),
        ),
    }
}

/// Preserve the filesystem path alongside its underlying I/O failure.
fn io_error(path: &Path, source: io::Error) -> ConfigError {
    ConfigError::Io {
        path: path.to_owned(),
        source,
    }
}
