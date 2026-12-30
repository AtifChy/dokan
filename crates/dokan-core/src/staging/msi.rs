//! MSI source-tree reconstruction from declarative tables without executing installer actions.
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use super::*;

/// Preserve structured parser I/O errors while adding context for invalid MSI relationships.
fn invalid(reason: &'static str) -> StagingError {
    StagingError::Input(io::Error::other(reason))
}

/// Request named columns before positional access and bound the number of captured records.
fn rows<R: Read + Seek>(
    package: &mut ::msi::Package<R>,
    table: &str,
    columns: &[&str],
    limits: &StagingLimits,
) -> Result<Vec<::msi::Row>, StagingError> {
    let selected = package
        .select_rows(::msi::Select::table(table).columns(columns))
        .map_err(StagingError::Input)?;
    let mut rows = Vec::new();
    for row in selected {
        if rows.len() >= limits.max_entries {
            return Err(StagingError::Limit {
                resource: "MSI table rows",
            });
        }
        if row.len() != columns.len() {
            return Err(invalid("invalid MSI row shape"));
        }
        rows.push(row);
    }
    Ok(rows)
}

/// Read a text column only after the query's complete row shape has been validated.
fn text(row: &::msi::Row, index: usize) -> Result<&str, StagingError> {
    row[index]
        .as_str()
        .ok_or_else(|| invalid("MSI field must be text"))
}
/// Reject missing, negative or nonnumeric size and sequence columns.
fn number(row: &::msi::Row, index: usize) -> Result<u64, StagingError> {
    row[index]
        .as_int()
        .and_then(|value| u64::try_from(value).ok())
        .ok_or_else(|| invalid("MSI field must be a nonnegative integer"))
}

/// Prefer source-side and long filenames while retaining ordinary Windows path validation.
fn source_name(value: &str) -> &str {
    let source = value.rsplit_once(':').map_or(value, |(_, source)| source);
    source.rsplit_once('|').map_or(source, |(_, long)| long)
}

/// Follow explicit parent identities with cycle/depth checks rather than interpreting MSI properties.
fn directory_name(
    id: &str,
    directories: &BTreeMap<String, (Option<String>, String)>,
    limits: &StagingLimits,
) -> Result<String, StagingError> {
    let mut current = Some(id);
    let mut seen = BTreeSet::new();
    let mut parts = Vec::new();
    while let Some(id) = current {
        if !seen.insert(id) || seen.len() > limits.max_path_depth {
            return Err(invalid("MSI directory cycle or depth limit"));
        }
        let (parent, value) = directories
            .get(id)
            .ok_or_else(|| invalid("MSI directory is missing"))?;
        let name = source_name(value);
        if name != "." && !(parent.is_none() && name.eq_ignore_ascii_case("SourceDir")) {
            components(name, false, limits)?;
            parts.push(name);
        }
        current = parent.as_deref();
    }
    parts.push("SourceDir");
    parts.reverse();
    Ok(parts.join("/"))
}

/// Resolve external media only from already verified artifact handles supplied by this operation.
fn external(name: &str, inputs: &[File], filenames: &[&str]) -> Result<File, StagingError> {
    let mut matches = filenames
        .iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.eq_ignore_ascii_case(name));
    let (index, _) = matches
        .next()
        .ok_or_else(|| invalid("MSI media is not a declared artifact"))?;
    if matches.next().is_some() {
        return Err(invalid("MSI media name is ambiguous"));
    }
    let mut file = inputs[index].try_clone().map_err(StagingError::Input)?;
    file.seek(SeekFrom::Start(0)).map_err(StagingError::Input)?;
    Ok(file)
}

/// Reconstruct declared MSI payloads into SourceDir using embedded or explicitly supplied media.
pub(super) fn prepare(
    file: File,
    inputs: &[File],
    filenames: &[&str],
    parent: &Path,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<native::Decoded, StagingError> {
    let available = limits.max_metadata_bytes.saturating_sub(budget.metadata);
    let remaining = Rc::new(Cell::new(available));
    let mut package = ::msi::Package::open(cabinet::MetadataReader {
        source: file,
        remaining: remaining.clone(),
    })
    .map_err(StagingError::Input)?;
    let mut directories = BTreeMap::new();
    for row in rows(
        &mut package,
        "Directory",
        &["Directory", "Directory_Parent", "DefaultDir"],
        limits,
    )? {
        let parent = if row[1].is_null() {
            None
        } else {
            Some(text(&row, 1)?.to_owned())
        };
        if directories
            .insert(
                text(&row, 0)?.to_owned(),
                (parent, text(&row, 2)?.to_owned()),
            )
            .is_some()
        {
            return Err(invalid("duplicate MSI directory"));
        }
    }
    let mut components_by_id = BTreeMap::new();
    for row in rows(
        &mut package,
        "Component",
        &["Component", "Directory_"],
        limits,
    )? {
        if components_by_id
            .insert(text(&row, 0)?.to_owned(), text(&row, 1)?.to_owned())
            .is_some()
        {
            return Err(invalid("duplicate MSI component"));
        }
    }
    let mut files = Vec::new();
    let mut identifiers = BTreeSet::new();
    for row in rows(
        &mut package,
        "File",
        &["File", "Component_", "FileName", "FileSize", "Sequence"],
        limits,
    )? {
        let id = text(&row, 0)?.to_owned();
        if !identifiers.insert(id.clone()) {
            return Err(invalid("duplicate MSI file identifier"));
        }
        let directory = components_by_id
            .get(text(&row, 1)?)
            .ok_or_else(|| invalid("MSI component is missing"))?;
        let file_name = text(&row, 2)?;
        let name = file_name
            .rsplit_once('|')
            .map_or(file_name, |(_, long)| long)
            .to_owned();
        let output = format!(
            "{}/{}",
            directory_name(directory, &directories, limits)?,
            name
        );
        components(&output, false, limits)?;
        files.push((number(&row, 4)?, id, output, name, number(&row, 3)?));
    }
    let mut media = Vec::new();
    for row in rows(
        &mut package,
        "Media",
        &["DiskId", "LastSequence", "Cabinet"],
        limits,
    )? {
        media.push((
            number(&row, 0)?,
            number(&row, 1)?,
            if row[2].is_null() {
                None
            } else {
                Some(text(&row, 2)?.to_owned())
            },
        ));
    }
    media.sort_by_key(|(disk, _, _)| *disk);
    add(
        &mut budget.metadata,
        available - remaining.get(),
        limits.max_metadata_bytes,
        "MSI metadata bytes",
    )?;
    remaining.set(u64::MAX);
    let mut sink = cabinet::Sink::new(parent, budget, limits, cancel)?;
    files.sort_by_key(|(sequence, ..)| *sequence);
    let mut previous = 0;
    let mut cursor = 0;
    for (_, last, cabinet) in media {
        if last < previous {
            return Err(invalid("MSI media sequences are not ordered"));
        }
        // Any file before the first medium's lower bound remains unconsumed and fails below.
        if cursor < files.len() && files[cursor].0 <= previous {
            return Err(invalid("MSI file has no media record"));
        }
        let start = cursor;
        while cursor < files.len() && files[cursor].0 <= last {
            cursor += 1;
        }
        let slice = &files[start..cursor];
        if let Some(cabinet) = cabinet {
            let names: BTreeMap<_, _> = slice
                .iter()
                .map(|(_, id, output, _, size)| (id.clone(), (output.clone(), *size)))
                .collect();
            if let Some(stream) = cabinet.strip_prefix('#') {
                cabinet::extract(
                    package.read_stream(stream).map_err(StagingError::Input)?,
                    &mut sink,
                    cabinet::NameMap::Msi(&names),
                )?;
            } else {
                components(&cabinet, false, limits)?;
                cabinet::extract(
                    external(&cabinet, inputs, filenames)?,
                    &mut sink,
                    cabinet::NameMap::Msi(&names),
                )?;
            }
        } else {
            for (_, _, output, name, size) in slice {
                sink.push(
                    output.clone(),
                    *size,
                    &mut external(name, inputs, filenames)?,
                )?;
            }
        }
        previous = last;
    }
    if cursor != files.len() {
        return Err(invalid("MSI file has no media record"));
    }
    Ok(sink.finish())
}
