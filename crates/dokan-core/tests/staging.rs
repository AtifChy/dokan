#[path = "support/cabinet.rs"]
mod support_cabinet;

use std::{
    fs::{self, File},
    io::{self, Cursor, Seek, SeekFrom, Write},
    path::Path,
};

use dokan_core::{
    Architecture, ArtifactCache, CacheLookup, CacheMode, CacheOptions, CancellationToken,
    DownloadOptions, DownloadRequest, Downloader, LoadedManifest, ProxyPolicy, RequiredCapability,
    StagedPackage, StagingError, StagingLimits, UnverifiedReason, stage_package,
};
use serde_json::{Value, json};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

fn archive(entries: &[(&str, &[u8])], method: CompressionMethod) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(method);
    for &(name, bytes) in entries {
        if name.ends_with('/') {
            writer.add_directory(name, options).unwrap();
        } else {
            writer.start_file(name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
    }
    writer.finish().unwrap().into_inner()
}

fn document(names: &[&str]) -> Value {
    json!({ "version": "1", "url": names.iter().map(|name| format!("https://example.test/{name}")).collect::<Vec<_>>() })
}

fn run(
    doc: Value,
    bodies: &[Vec<u8>],
    parent: &Path,
    limits: StagingLimits,
    cancel: &CancellationToken,
) -> Result<StagedPackage, StagingError> {
    let loaded = LoadedManifest::from_slice("test", &serde_json::to_vec(&doc).unwrap()).unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    let sources = tempfile::tempdir().unwrap();
    let files = bodies
        .iter()
        .enumerate()
        .map(|(index, bytes)| {
            let path = sources.path().join(index.to_string());
            fs::write(&path, bytes).unwrap();
            let mut file = File::open(path).unwrap();
            file.seek(SeekFrom::End(0)).unwrap();
            file
        })
        .collect();
    stage_package(&plan, files, parent, limits, cancel)
}

fn clean(parent: &Path) {
    assert_eq!(fs::read_dir(parent).unwrap().count(), 0);
}

/// Decode non-executable format fixtures whose provenance and generator are stored beside them.
fn inno_fixture(kind: &str) -> Vec<u8> {
    let text = match kind {
        "stored" => include_str!("fixtures/inno/stored.hex"),
        "bzip2" => include_str!("fixtures/inno/bzip2.hex"),
        "duplicate" => include_str!("fixtures/inno/duplicate.hex"),
        "solid" => include_str!("fixtures/inno/solid.hex"),
        "unsafe" => include_str!("fixtures/inno/unsafe.hex"),
        _ => unreachable!("known fixture"),
    };
    hex::decode(text.split_whitespace().collect::<String>()).unwrap()
}

#[test]
fn native_inno_numbers_duplicate_destinations_and_counts_repeated_members() {
    let fixture = inno_fixture("duplicate");
    let mut doc = document(&["setup.exe"]);
    doc["innosetup"] = json!(true);
    doc["extract_dir"] = json!([]);
    doc["extract_to"] = json!("dest");
    let parent = tempfile::tempdir().unwrap();
    let stage = run(
        doc.clone(),
        std::slice::from_ref(&fixture),
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    let destination = stage.path().join("dest");
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 7);
    for (name, contents) in [
        ("dupe,1.txt", b"TEXT_A\n".as_slice()),
        ("dupe,2.txt", b"TEXT_B\n".as_slice()),
        ("dupe,1", b"EXT_A\n".as_slice()),
        ("dupe,2", b"EXT_B\n".as_slice()),
        ("dupe.tar,1.gz", b"MULTI_A\n".as_slice()),
        ("dupe.tar,2.gz", b"MULTI_B\n".as_slice()),
        ("repeat.dat", b"REPEAT\n".as_slice()),
    ] {
        assert_eq!(
            fs::read(destination.join(name)).unwrap(),
            contents,
            "{name}"
        );
    }
    assert_eq!(stage.report().files, 7);
    assert_eq!(stage.report().archives, 1);

    let budget_parent = tempfile::tempdir().unwrap();
    let limits = StagingLimits {
        max_total_bytes: 55,
        ..StagingLimits::default()
    };
    assert!(matches!(
        run(
            doc,
            &[fixture],
            budget_parent.path(),
            limits,
            &CancellationToken::new()
        ),
        Err(StagingError::Limit {
            resource: "decoded installer bytes"
        })
    ));
    clean(budget_parent.path());
}

#[test]
fn native_inno_preserves_shared_payloads_and_maps_app_and_explicit_constants() {
    for kind in ["stored", "solid", "bzip2"] {
        for (wrapper, outputs) in [
            (None, vec!["bin/tool.txt", "shared/copy.txt"]),
            (Some("bin"), vec!["tool.txt"]),
            (Some("{tmp}"), vec!["outside.txt"]),
        ] {
            let parent = tempfile::tempdir().unwrap();
            let mut doc = document(&["plain.txt", "setup.exe"]);
            doc["innosetup"] = json!(true);
            doc["extract_dir"] = wrapper.map_or(json!([]), |name| json!(name));
            doc["extract_to"] = json!("dest");
            let stage = run(
                doc,
                &[b"plain".to_vec(), inno_fixture(kind)],
                parent.path(),
                StagingLimits::default(),
                &CancellationToken::new(),
            )
            .unwrap();
            for output in &outputs {
                assert_eq!(
                    fs::read(stage.path().join("dest").join(output)).unwrap(),
                    b"dokan-inno-payload\n",
                    "{kind} {wrapper:?}"
                );
            }
            assert_eq!(stage.report().files, outputs.len() + 1);
            assert_eq!(stage.report().archives, 1);
        }
    }
}

#[test]
fn inno_unsafe_paths_checksums_slices_and_decoded_budgets_fail_without_output() {
    let parent = tempfile::tempdir().unwrap();
    let mut doc = document(&["setup.exe"]);
    doc["innosetup"] = json!(true);
    assert!(matches!(
        run(
            doc.clone(),
            &[inno_fixture("unsafe")],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsafePath { .. })
    ));
    for kind in ["stored", "bzip2"] {
        let mut corrupt = inno_fixture(kind);
        if kind == "bzip2" {
            assert_eq!(&corrupt[132..135], b"BZh");
        }
        corrupt[132] ^= 255;
        assert!(
            run(
                doc.clone(),
                &[corrupt],
                parent.path(),
                StagingLimits::default(),
                &CancellationToken::new()
            )
            .is_err()
        );
    }
    let mut split = inno_fixture("stored");
    split[100..104].fill(0);
    let crc = crc32fast::hash(&split[64..104]);
    split[104..108].copy_from_slice(&crc.to_le_bytes());
    assert!(matches!(
        run(
            doc.clone(),
            &[split],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::InnoExternalSlices)
    ));
    let limits = StagingLimits {
        max_total_bytes: 40,
        ..StagingLimits::default()
    };
    assert!(matches!(
        run(
            doc,
            &[inno_fixture("solid")],
            parent.path(),
            limits,
            &CancellationToken::new()
        ),
        Err(StagingError::Limit { .. })
    ));
    clean(parent.path());
}

/// Build a cabinet in memory using only deterministic synthetic member bytes.
fn cabinet_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    support_cabinet::mszip_cabinet(entries)
}

/// Construct the minimal declarative tables needed to recover a portable MSI source tree.
fn msi_bytes(cabinet: Option<&str>, embedded: Option<&[u8]>, default_dir: &str) -> Vec<u8> {
    use msi::{Column, Insert, Package, PackageType, Value};
    let mut package = Package::create(PackageType::Installer, Cursor::new(Vec::new())).unwrap();
    for (name, columns) in [
        (
            "Directory",
            vec![
                Column::build("Directory").primary_key().string(72),
                Column::build("Directory_Parent").nullable().string(72),
                Column::build("DefaultDir").string(255),
            ],
        ),
        (
            "Component",
            vec![
                Column::build("Component").primary_key().string(72),
                Column::build("Directory_").string(72),
            ],
        ),
        (
            "File",
            vec![
                Column::build("File").primary_key().string(72),
                Column::build("Component_").string(72),
                Column::build("FileName").string(255),
                Column::build("FileSize").int32(),
                Column::build("Sequence").int32(),
            ],
        ),
        (
            "Media",
            vec![
                Column::build("DiskId").primary_key().int16(),
                Column::build("LastSequence").int32(),
                Column::build("Cabinet").nullable().string(255),
            ],
        ),
    ] {
        package.create_table(name, columns).unwrap();
    }
    package
        .insert_rows(
            Insert::into("Directory")
                .row(vec![
                    Value::from("TARGETDIR"),
                    Value::Null,
                    Value::from("SourceDir"),
                ])
                .row(vec![
                    Value::from("APP"),
                    Value::from("TARGETDIR"),
                    Value::from(default_dir),
                ]),
        )
        .unwrap();
    package
        .insert_rows(Insert::into("Component").row(vec![Value::from("C"), Value::from("APP")]))
        .unwrap();
    package
        .insert_rows(Insert::into("File").row(vec![
            Value::from("payload1"),
            Value::from("C"),
            Value::from("TOOL.EXE|tool.exe"),
            Value::from(7),
            Value::from(1),
        ]))
        .unwrap();
    package
        .insert_rows(Insert::into("Media").row(vec![
            Value::from(1),
            Value::from(1),
            cabinet.map_or(Value::Null, Value::from),
        ]))
        .unwrap();
    if let Some(bytes) = embedded {
        package
            .write_stream("payload.cab")
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }
    package.into_inner().unwrap().into_inner()
}

#[test]
fn native_cabinet_and_msi_reconstruct_payloads_without_running_installers() {
    let parent = tempfile::tempdir().unwrap();
    let cab = cabinet_bytes(&[("payload1", b"payload")]);
    let stage = run(
        document(&["app.cab"]),
        std::slice::from_ref(&cab),
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(fs::read(stage.path().join("payload1")).unwrap(), b"payload");
    drop(stage);
    let msi = msi_bytes(Some("#payload.cab"), Some(&cab), "Target:Source");
    let stage = run(
        document(&["app.msi"]),
        &[msi],
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        fs::read(stage.path().join("Source/tool.exe")).unwrap(),
        b"payload"
    );
    assert!(!stage.path().join("SourceDir").exists());
}

#[test]
fn msi_external_media_must_be_declared_and_missing_members_are_errors() {
    let parent = tempfile::tempdir().unwrap();
    let cab = cabinet_bytes(&[("payload1", b"payload")]);
    let msi = msi_bytes(Some("media.cab"), None, "App");
    assert!(
        run(
            document(&["app.msi"]),
            std::slice::from_ref(&msi),
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        )
        .is_err()
    );
    clean(parent.path());
    let stage = run(
        document(&["app.msi", "media.cab"]),
        &[msi, cab],
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        fs::read(stage.path().join("App/tool.exe")).unwrap(),
        b"payload"
    );
    drop(stage);
    let mut empty = cabinet_bytes(&[("unused", b"payload")]);
    empty[28..30].fill(0);
    let msi = msi_bytes(Some("#payload.cab"), Some(&empty), "App");
    assert!(
        run(
            document(&["app.msi"]),
            &[msi],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        )
        .is_err()
    );
    clean(parent.path());
}

#[test]
fn msi_loose_files_and_path_validation_use_only_declared_artifacts() {
    let parent = tempfile::tempdir().unwrap();
    let msi = msi_bytes(None, None, "App");
    let stage = run(
        document(&["app.msi", "tool.exe"]),
        &[msi, b"payload".to_vec()],
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        fs::read(stage.path().join("App/tool.exe")).unwrap(),
        b"payload"
    );
    drop(stage);
    let cab = cabinet_bytes(&[("payload1", b"payload")]);
    let msi = msi_bytes(Some("#payload.cab"), Some(&cab), "../outside");
    assert!(matches!(
        run(
            document(&["app.msi"]),
            &[msi],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsafePath { .. })
    ));
    clean(parent.path());
}

/// Build a nested MSI fixture mirroring 7-Zip's Directory layout or an empty package.
fn nested_msi_bytes(empty: bool) -> Vec<u8> {
    use msi::{Column, Insert, Package, PackageType, Value};
    let mut package = Package::create(PackageType::Installer, Cursor::new(Vec::new())).unwrap();
    for (name, columns) in [
        (
            "Directory",
            vec![
                Column::build("Directory").primary_key().string(72),
                Column::build("Directory_Parent").nullable().string(72),
                Column::build("DefaultDir").string(255),
            ],
        ),
        (
            "Component",
            vec![
                Column::build("Component").primary_key().string(72),
                Column::build("Directory_").string(72),
            ],
        ),
        (
            "File",
            vec![
                Column::build("File").primary_key().string(72),
                Column::build("Component_").string(72),
                Column::build("FileName").string(255),
                Column::build("FileSize").int32(),
                Column::build("Sequence").int32(),
            ],
        ),
        (
            "Media",
            vec![
                Column::build("DiskId").primary_key().int16(),
                Column::build("LastSequence").int32(),
                Column::build("Cabinet").nullable().string(255),
            ],
        ),
    ] {
        package.create_table(name, columns).unwrap();
    }
    package
        .insert_rows(
            Insert::into("Directory")
                .row(vec![
                    Value::from("TARGETDIR"),
                    Value::Null,
                    Value::from("SourceDir"),
                ])
                .row(vec![
                    Value::from("ProgramFiles64Folder"),
                    Value::from("TARGETDIR"),
                    Value::from("PFiles|Program Files:Files"),
                ])
                .row(vec![
                    Value::from("INSTALLDIR"),
                    Value::from("ProgramFiles64Folder"),
                    Value::from("7-Zip"),
                ]),
        )
        .unwrap();
    if !empty {
        let cab = cabinet_bytes(&[("payload1", b"7z")]);
        package
            .insert_rows(
                Insert::into("Component").row(vec![Value::from("C"), Value::from("INSTALLDIR")]),
            )
            .unwrap();
        package
            .insert_rows(Insert::into("File").row(vec![
                Value::from("payload1"),
                Value::from("C"),
                Value::from("7z.exe"),
                Value::from(2),
                Value::from(1),
            ]))
            .unwrap();
        package
            .insert_rows(Insert::into("Media").row(vec![
                Value::from(1),
                Value::from(1),
                Value::from("#payload.cab"),
            ]))
            .unwrap();
        package
            .write_stream("payload.cab")
            .unwrap()
            .write_all(&cab)
            .unwrap();
    }
    package.into_inner().unwrap().into_inner()
}

#[test]
fn msi_extract_dir_and_extract_to_strip_sourcedir_and_reject_missing_directory() {
    let parent = tempfile::tempdir().unwrap();
    let msi = nested_msi_bytes(false);

    let stage = run(
        document(&["7z.msi"]),
        std::slice::from_ref(&msi),
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        fs::read(stage.path().join("Files/7-Zip/7z.exe")).unwrap(),
        b"7z"
    );
    assert!(!stage.path().join("SourceDir").exists());
    drop(stage);

    let mut doc = document(&["7z.msi"]);
    doc["extract_dir"] = json!("Files\\7-Zip");
    let stage = run(
        doc,
        std::slice::from_ref(&msi),
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(fs::read(stage.path().join("7z.exe")).unwrap(), b"7z");
    assert!(!stage.path().join("SourceDir").exists());
    assert!(!stage.path().join("Files").exists());
    drop(stage);

    let mut doc = document(&["7z.msi"]);
    doc["extract_dir"] = json!("Files\\7-Zip");
    doc["extract_to"] = json!("dest");
    let stage = run(
        doc,
        std::slice::from_ref(&msi),
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(fs::read(stage.path().join("dest/7z.exe")).unwrap(), b"7z");
    drop(stage);

    let mut doc = document(&["7z.msi"]);
    doc["extract_dir"] = json!("Files\\Missing");
    assert!(matches!(
        run(
            doc,
            std::slice::from_ref(&msi),
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        ),
        Err(StagingError::MissingExtractDir { artifact: 0, .. })
    ));
    clean(parent.path());

    let empty = nested_msi_bytes(true);
    let stage = run(
        document(&["empty.msi"]),
        std::slice::from_ref(&empty),
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(stage.report().files, 0);
    drop(stage);

    let mut doc = document(&["empty.msi"]);
    doc["extract_dir"] = json!("Files\\7-Zip");
    assert!(matches!(
        run(
            doc,
            &[empty],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        ),
        Err(StagingError::MissingExtractDir { artifact: 0, .. })
    ));
    clean(parent.path());
}

/// Create native 7z fixtures with an encoded header and optional solid payload blocks.
fn seven_zip(entries: &[(&str, &[u8])], solid: bool) -> Vec<u8> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, SourceReader};
    let mut writer = ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    if solid {
        writer
            .push_archive_entries(
                entries
                    .iter()
                    .map(|(name, _)| ArchiveEntry::new_file(name))
                    .collect(),
                entries
                    .iter()
                    .map(|(_, bytes)| SourceReader::new(Cursor::new(*bytes)))
                    .collect(),
            )
            .unwrap();
    } else {
        for (name, bytes) in entries {
            writer
                .push_archive_entry(ArchiveEntry::new_file(name), Some(Cursor::new(*bytes)))
                .unwrap();
        }
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn seven_zip_solid_and_independent_blocks_preserve_unicode_and_extraction_slots() {
    for solid in [false, true] {
        let parent = tempfile::tempdir().unwrap();
        let bytes = seven_zip(
            &[
                ("wrapper/工具.exe", b"payload"),
                ("outside.txt", b"ignored"),
            ],
            solid,
        );
        let mut doc = document(&["plain.txt", "archive.7z"]);
        doc["extract_dir"] = json!("wrapper");
        doc["extract_to"] = json!("bin");
        let stage = run(
            doc,
            &[b"plain".to_vec(), bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(
            fs::read(stage.path().join("bin/工具.exe")).unwrap(),
            b"payload"
        );
        assert!(!stage.path().join("outside.txt").exists());
        assert_eq!(stage.report().archives, 1);
    }
}

#[test]
fn seven_zip_checks_skipped_paths_corruption_and_solid_decoded_work() {
    let parent = tempfile::tempdir().unwrap();
    let mut doc = document(&["archive.7z"]);
    doc["extract_dir"] = json!("wrapper");
    let bytes = seven_zip(&[("wrapper/good", b"safe"), ("../escape", b"bad")], true);
    assert!(matches!(
        run(
            doc.clone(),
            &[bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsafePath { .. })
    ));
    let bytes = seven_zip(
        &[("wrapper/good", b"safe"), ("outside", &[b'x'; 4096])],
        true,
    );
    let limits = StagingLimits {
        max_total_bytes: 16,
        ..StagingLimits::default()
    };
    assert!(matches!(
        run(
            doc.clone(),
            std::slice::from_ref(&bytes),
            parent.path(),
            limits,
            &CancellationToken::new()
        ),
        Err(StagingError::Limit { .. })
    ));
    let mut corrupt = bytes;
    corrupt[32] ^= 255;
    assert!(
        run(
            doc,
            &[corrupt],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        )
        .is_err()
    );
    clean(parent.path());
}

struct SfxFixture {
    bytes: Vec<u8>,
    archive_offset: usize,
    archive_end: usize,
    cert_offset: Option<usize>,
}

/// Build a deterministic PE32 or PE32+ stub with an optional COFF table, overlay, and certificate.
fn pe_seven_zip_sfx(
    pe64: bool,
    coff_symbols: bool,
    overlay_prefix: &[u8],
    archive: &[u8],
    trailing_cert: bool,
) -> SfxFixture {
    let optional_size: usize = if pe64 { 0xf0 } else { 0xe0 };
    let security_dir = if pe64 { 144 } else { 128 };
    let nt_offset = 64usize;
    let opt_offset = nt_offset + 24;
    let table_offset = opt_offset + optional_size;
    let section_raw_offset = table_offset + 40;
    let section_raw_size = 64usize;
    let mut bytes = vec![0u8; section_raw_offset + section_raw_size];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[60..64].copy_from_slice(&(nt_offset as u32).to_le_bytes());
    bytes[nt_offset..nt_offset + 4].copy_from_slice(b"PE\0\0");
    let machine: u16 = if pe64 { 0x8664 } else { 0x014c };
    bytes[nt_offset + 4..nt_offset + 6].copy_from_slice(&machine.to_le_bytes());
    bytes[nt_offset + 6..nt_offset + 8].copy_from_slice(&1u16.to_le_bytes());
    bytes[nt_offset + 20..nt_offset + 22].copy_from_slice(&(optional_size as u16).to_le_bytes());
    let magic: u16 = if pe64 { 0x20b } else { 0x10b };
    bytes[opt_offset..opt_offset + 2].copy_from_slice(&magic.to_le_bytes());
    bytes[table_offset..table_offset + 5].copy_from_slice(b".text");
    bytes[table_offset + 16..table_offset + 20]
        .copy_from_slice(&(section_raw_size as u32).to_le_bytes());
    bytes[table_offset + 20..table_offset + 24]
        .copy_from_slice(&(section_raw_offset as u32).to_le_bytes());
    if coff_symbols {
        let sym_offset = bytes.len();
        bytes[nt_offset + 12..nt_offset + 16].copy_from_slice(&(sym_offset as u32).to_le_bytes());
        bytes[nt_offset + 16..nt_offset + 20].copy_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 18]);
        bytes.extend_from_slice(&10u32.to_le_bytes());
        bytes.extend_from_slice(b"sym\0\0\0");
    }
    bytes.extend_from_slice(overlay_prefix);
    let archive_offset = bytes.len();
    bytes.extend_from_slice(archive);
    let archive_end = bytes.len();
    let cert_offset = if trailing_cert {
        let pad = (8 - (bytes.len() % 8)) % 8;
        bytes.resize(bytes.len() + pad, 0);
        let offset = bytes.len();
        bytes.extend_from_slice(&9u32.to_le_bytes());
        bytes.extend_from_slice(&0x0200u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&[0xaa, 0, 0, 0, 0, 0, 0, 0]);
        bytes[opt_offset + security_dir..opt_offset + security_dir + 4]
            .copy_from_slice(&(offset as u32).to_le_bytes());
        bytes[opt_offset + security_dir + 4..opt_offset + security_dir + 8]
            .copy_from_slice(&16u32.to_le_bytes());
        Some(offset)
    } else {
        None
    };
    SfxFixture {
        bytes,
        archive_offset,
        archive_end,
        cert_offset,
    }
}

/// Wrap a cabinet in a PE32 resource tree with a named `CABINET` RCDATA resource.
fn pe_rcdata_cabinet(cabinet: &[u8]) -> Vec<u8> {
    let nt_offset = 64usize;
    let optional_size = 0xe0usize;
    let optional_offset = nt_offset + 24;
    let section_table = optional_offset + optional_size;
    let raw_offset = section_table + 40;
    let resource_rva = 0x1000u32;
    let data_offset = 104usize;
    let mut resource = vec![0u8; data_offset + cabinet.len()];

    // Root -> numeric type 10 -> named CABINET -> language 0 -> data entry.
    resource[14..16].copy_from_slice(&1u16.to_le_bytes());
    resource[16..20].copy_from_slice(&10u32.to_le_bytes());
    resource[20..24].copy_from_slice(&(0x8000_0018u32).to_le_bytes());
    resource[36..38].copy_from_slice(&1u16.to_le_bytes());
    resource[40..44].copy_from_slice(&(0x8000_0030u32).to_le_bytes());
    resource[44..48].copy_from_slice(&(0x8000_0040u32).to_le_bytes());
    resource[78..80].copy_from_slice(&1u16.to_le_bytes());
    resource[80..84].copy_from_slice(&0u32.to_le_bytes());
    resource[84..88].copy_from_slice(&88u32.to_le_bytes());
    resource[48..50].copy_from_slice(&7u16.to_le_bytes());
    for (index, unit) in "CABINET".encode_utf16().enumerate() {
        resource[50 + index * 2..52 + index * 2].copy_from_slice(&unit.to_le_bytes());
    }
    resource[88..92].copy_from_slice(&(resource_rva + data_offset as u32).to_le_bytes());
    resource[92..96].copy_from_slice(&(cabinet.len() as u32).to_le_bytes());
    resource[data_offset..].copy_from_slice(cabinet);

    let mut bytes = vec![0u8; raw_offset + resource.len()];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[60..64].copy_from_slice(&(nt_offset as u32).to_le_bytes());
    bytes[nt_offset..nt_offset + 4].copy_from_slice(b"PE\0\0");
    bytes[nt_offset + 4..nt_offset + 6].copy_from_slice(&0x014cu16.to_le_bytes());
    bytes[nt_offset + 6..nt_offset + 8].copy_from_slice(&1u16.to_le_bytes());
    bytes[nt_offset + 20..nt_offset + 22].copy_from_slice(&(optional_size as u16).to_le_bytes());
    bytes[optional_offset..optional_offset + 2].copy_from_slice(&0x10bu16.to_le_bytes());
    bytes[optional_offset + 92..optional_offset + 96].copy_from_slice(&16u32.to_le_bytes());
    bytes[optional_offset + 96 + 16..optional_offset + 96 + 20]
        .copy_from_slice(&resource_rva.to_le_bytes());
    bytes[optional_offset + 96 + 20..optional_offset + 96 + 24]
        .copy_from_slice(&(resource.len() as u32).to_le_bytes());
    bytes[section_table..section_table + 5].copy_from_slice(b".rsrc");
    bytes[section_table + 8..section_table + 12]
        .copy_from_slice(&(resource.len() as u32).to_le_bytes());
    bytes[section_table + 12..section_table + 16].copy_from_slice(&resource_rva.to_le_bytes());
    bytes[section_table + 16..section_table + 20]
        .copy_from_slice(&(resource.len() as u32).to_le_bytes());
    bytes[section_table + 20..section_table + 24]
        .copy_from_slice(&(raw_offset as u32).to_le_bytes());
    bytes[raw_offset..].copy_from_slice(&resource);
    bytes
}

/// Convert a synthetic ZIP into the offset convention used by PE-prefixed ZIP SFX files.
fn pe_zip_sfx(archive: &[u8]) -> SfxFixture {
    let mut sfx = pe_seven_zip_sfx(false, false, &[], archive, false);
    let prefix = sfx.archive_offset;
    let mut cursor = prefix + central(archive);
    while sfx.bytes.get(cursor..cursor + 4) == Some(b"PK\x01\x02") {
        let local_offset =
            u32::from_le_bytes(sfx.bytes[cursor + 42..cursor + 46].try_into().unwrap());
        sfx.bytes[cursor + 42..cursor + 46]
            .copy_from_slice(&(local_offset + prefix as u32).to_le_bytes());
        let name =
            u16::from_le_bytes(sfx.bytes[cursor + 28..cursor + 30].try_into().unwrap()) as usize;
        let extra =
            u16::from_le_bytes(sfx.bytes[cursor + 30..cursor + 32].try_into().unwrap()) as usize;
        let comment =
            u16::from_le_bytes(sfx.bytes[cursor + 32..cursor + 34].try_into().unwrap()) as usize;
        cursor += 46 + name + extra + comment;
    }
    let eocd = sfx
        .bytes
        .windows(4)
        .rposition(|value| value == b"PK\x05\x06")
        .unwrap();
    let central_offset = u32::from_le_bytes(sfx.bytes[eocd + 16..eocd + 20].try_into().unwrap());
    sfx.bytes[eocd + 16..eocd + 20]
        .copy_from_slice(&(central_offset + prefix as u32).to_le_bytes());
    sfx
}

#[test]
fn pe_prefixed_zip_sfx_is_recognized_only_for_dl_7z() {
    let parent = tempfile::tempdir().unwrap();
    let bytes = archive(
        &[("wrapper/tool.exe", b"payload")],
        CompressionMethod::Stored,
    );
    let sfx = pe_zip_sfx(&bytes);
    let mut doc = document(&["dl.7z"]);
    doc["extract_dir"] = json!("wrapper");
    let staged = run(
        doc,
        std::slice::from_ref(&sfx.bytes),
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        fs::read(staged.path().join("tool.exe")).unwrap(),
        b"payload"
    );
    assert_eq!(staged.report().archives, 1);
    drop(staged);

    let mut into_stub = pe_zip_sfx(&bytes);
    let central = central(&into_stub.bytes);
    into_stub.bytes[central + 42..central + 46].fill(0);
    assert!(matches!(
        run(
            document(&["dl.7z"]),
            &[into_stub.bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsupportedZip { .. })
    ));
    clean(parent.path());

    let unsafe_zip = archive(&[("../escape", b"bad")], CompressionMethod::Stored);
    let unsafe_sfx = pe_zip_sfx(&unsafe_zip);
    assert!(matches!(
        run(
            document(&["dl.7z"]),
            &[unsafe_sfx.bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsafePath { .. })
    ));
    clean(parent.path());

    let plain_zip_sfx = pe_zip_sfx(&bytes);
    assert!(matches!(
        run(
            document(&["app.zip"]),
            &[plain_zip_sfx.bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsupportedZip { .. })
    ));
    clean(parent.path());

    // WinZip places its archive in the final section with zero alignment padding.
    let mut winzip = sfx.bytes;
    let section = 64 + 24 + 0xe0;
    winzip[section..section + 8].copy_from_slice(b"_winzip_");
    winzip.extend_from_slice(&[0; 32]);
    let size = (winzip.len() - section - 40) as u32;
    winzip[section + 16..section + 20].copy_from_slice(&size.to_le_bytes());
    let staged = run(
        document(&["dl.7z"]),
        &[winzip],
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        fs::read(staged.path().join("wrapper/tool.exe")).unwrap(),
        b"payload"
    );
}

#[test]
fn seven_zip_sfx_extracts_pe32_pe64_config_coff_and_signed_overlays() {
    let parent = tempfile::tempdir().unwrap();
    let archive = seven_zip(&[("wrapper/tool.exe", b"payload")], false);
    let sfx = pe_seven_zip_sfx(false, false, &[], &archive, false);
    let stage = run(
        document(&["dl.7z"]),
        &[sfx.bytes],
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        fs::read(stage.path().join("wrapper/tool.exe")).unwrap(),
        b"payload"
    );
    assert_eq!(stage.report().archives, 1);
    drop(stage);

    let archive = seven_zip(
        &[("wrapper/git.exe", b"git-bin"), ("outside.txt", b"ignored")],
        true,
    );
    let mut config =
        b"\xef\xbb\xbf;!@Install@!UTF-8!\r\nTitle=\"PortableGit\"\r\n;!@InstallEnd@!\r\n".to_vec();
    if (config.len() + archive.len()).is_multiple_of(8) {
        config.push(b'\n');
    }
    let sfx = pe_seven_zip_sfx(true, true, &config, &archive, true);
    assert!(sfx.cert_offset.unwrap() > sfx.archive_end);
    let mut doc = document(&["dl.7z"]);
    doc["extract_dir"] = json!("wrapper");
    doc["extract_to"] = json!("cmd");
    let stage = run(
        doc,
        &[sfx.bytes],
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        fs::read(stage.path().join("cmd/git.exe")).unwrap(),
        b"git-bin"
    );
    assert!(!stage.path().join("outside.txt").exists());
    assert_eq!(stage.report().archives, 1);
}

#[test]
fn pe32_named_rcdata_cabinet_resource_is_staged_as_dl_7z() {
    let parent = tempfile::tempdir().unwrap();
    let cab = cabinet_bytes(&[("payload1", b"resource payload")]);
    let mut sfx = pe_rcdata_cabinet(&cab);
    let staged = run(
        document(&["dl.7z"]),
        std::slice::from_ref(&sfx),
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        fs::read(staged.path().join("payload1")).unwrap(),
        b"resource payload"
    );
    assert_eq!(staged.report().archives, 1);
    drop(staged);

    // The resource data RVA must map wholly into the section's raw bytes.
    let section_table = 64 + 24 + 0xe0;
    let raw_offset = u32::from_le_bytes(
        sfx[section_table + 20..section_table + 24]
            .try_into()
            .unwrap(),
    ) as usize;
    sfx[raw_offset + 88..raw_offset + 92].copy_from_slice(&0x7fff_0000u32.to_le_bytes());
    assert!(
        run(
            document(&["dl.7z"]),
            &[sfx],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        )
        .is_err()
    );
    clean(parent.path());
}

#[test]
fn seven_zip_sfx_rejects_invalid_envelopes_limits_and_unsafe_paths() {
    let parent = tempfile::tempdir().unwrap();
    let archive = seven_zip(&[("tool.exe", b"payload")], false);

    let plain_pe = pe_seven_zip_sfx(true, false, &[], &[], false);
    assert!(matches!(
        run(
            document(&["dl.7z"]),
            &[plain_pe.bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsupportedArchive { .. })
    ));
    clean(parent.path());

    let mut bad_start_crc = pe_seven_zip_sfx(true, false, &[], &archive, false);
    bad_start_crc.bytes[bad_start_crc.archive_offset + 8] ^= 0xff;
    assert!(matches!(
        run(
            document(&["dl.7z"]),
            &[bad_start_crc.bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsupportedArchive { .. })
    ));
    clean(parent.path());

    let mut bad_next_crc = pe_seven_zip_sfx(true, false, &[], &archive, false);
    bad_next_crc.bytes[bad_next_crc.archive_offset + 28] ^= 0xff;
    assert!(matches!(
        run(
            document(&["dl.7z"]),
            &[bad_next_crc.bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsupportedArchive { .. })
    ));
    clean(parent.path());

    let mut trailing_garbage = pe_seven_zip_sfx(true, false, &[], &archive, false);
    trailing_garbage.bytes.extend_from_slice(b"junk");
    assert!(matches!(
        run(
            document(&["dl.7z"]),
            &[trailing_garbage.bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsupportedArchive { .. })
    ));
    clean(parent.path());

    let prefix = if archive.len().is_multiple_of(8) {
        b"\0".as_slice()
    } else {
        b"".as_slice()
    };
    let mut bad_pad = pe_seven_zip_sfx(true, false, prefix, &archive, true);
    let cert_offset = bad_pad.cert_offset.unwrap();
    assert!(cert_offset > bad_pad.archive_end);
    bad_pad.bytes[bad_pad.archive_end] = 1;
    assert!(matches!(
        run(
            document(&["dl.7z"]),
            &[bad_pad.bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsupportedArchive { .. })
    ));
    clean(parent.path());

    let mut bad_cert_rev = pe_seven_zip_sfx(true, false, &[], &archive, true);
    bad_cert_rev.bytes[bad_cert_rev.cert_offset.unwrap() + 4] = 0x99;
    assert!(matches!(
        run(
            document(&["dl.7z"]),
            &[bad_cert_rev.bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsupportedArchive { .. })
    ));
    clean(parent.path());

    let mut cert_before_eof = pe_seven_zip_sfx(true, false, &[], &archive, true);
    cert_before_eof.bytes.extend_from_slice(&[0u8; 8]);
    assert!(matches!(
        run(
            document(&["dl.7z"]),
            &[cert_before_eof.bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsupportedArchive { .. })
    ));
    clean(parent.path());

    let oversized_prefix = vec![0u8; 256 * 1024 + 1];
    let far_sfx = pe_seven_zip_sfx(true, false, &oversized_prefix, &archive, false);
    assert!(matches!(
        run(
            document(&["dl.7z"]),
            &[far_sfx.bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsupportedArchive { .. })
    ));
    clean(parent.path());

    let valid_sfx = pe_seven_zip_sfx(true, false, &[], &archive, false);
    let tight = StagingLimits {
        max_metadata_bytes: 8,
        ..StagingLimits::default()
    };
    assert!(matches!(
        run(
            document(&["dl.7z"]),
            &[valid_sfx.bytes],
            parent.path(),
            tight,
            &CancellationToken::new()
        ),
        Err(StagingError::Limit { .. })
    ));
    clean(parent.path());

    let bad_archive = seven_zip(&[("../escape", b"bad")], false);
    let unsafe_sfx = pe_seven_zip_sfx(true, false, &[], &bad_archive, false);
    assert!(matches!(
        run(
            document(&["dl.7z"]),
            &[unsafe_sfx.bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsafePath { .. })
    ));
    clean(parent.path());
}

/// Compress a raw NSIS LZMA stream with an end marker.
fn nsis_lzma(bytes: &[u8]) -> Vec<u8> {
    let options = lzma_rust2::LzmaOptions::with_preset(0);
    let mut writer = lzma_rust2::LzmaWriter::new_no_header(Vec::new(), &options, true).unwrap();
    let properties = writer.props();
    writer.write_all(bytes).unwrap();
    let mut compressed = vec![properties];
    compressed.extend_from_slice(&options.dict_size.to_le_bytes());
    compressed.extend_from_slice(&writer.finish().unwrap());
    compressed
}

/// Build the minimal NSIS header, file table, and payload used by staging tests.
fn nsis_sfx(pe64: bool, solid: bool, name: &str, payload: &[u8]) -> Vec<u8> {
    let mut table = [0u8; 56];
    table[..4].copy_from_slice(&11u32.to_le_bytes());
    table[4..8].copy_from_slice(&1u32.to_le_bytes());
    table[8..12].copy_from_slice(&1u32.to_le_bytes());
    table[28..32].copy_from_slice(&20u32.to_le_bytes());
    let (strings, name_offset) = if pe64 {
        let text = format!("\0\u{3}\u{8095}\\bin\0{name}\0");
        (
            text.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
            8u32,
        )
    } else {
        let mut text = b"\0\xfd\x95\x80\\bin\0".to_vec();
        text.extend_from_slice(name.as_bytes());
        text.push(0);
        (text, 9u32)
    };
    table[36..40].copy_from_slice(&name_offset.to_le_bytes());
    let mut header = vec![0u8; 4 + 5 * if pe64 { 12 } else { 8 }];
    let descriptor = |header: &mut [u8], idx: usize, offset: usize, count: u32| {
        let stride = if pe64 { 12 } else { 8 };
        let at = 4 + idx * stride;
        header[at..at + 4].copy_from_slice(&(offset as u32).to_le_bytes());
        header[at + stride - 4..at + stride].copy_from_slice(&count.to_le_bytes());
    };
    let entries_offset = header.len();
    header.extend_from_slice(&table);
    let strings_offset = header.len();
    header.extend_from_slice(&strings);
    let lang_offset = header.len();
    header.extend_from_slice(&[0, 0, 0, 0]);
    descriptor(&mut header, 2, entries_offset, 2);
    descriptor(&mut header, 3, strings_offset, 0);
    descriptor(&mut header, 4, lang_offset, 0);

    let mut decoded = Vec::new();
    if solid {
        decoded.extend_from_slice(&(header.len() as u32).to_le_bytes());
        decoded.extend_from_slice(&header);
        decoded.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        decoded.extend_from_slice(payload);
        decoded = nsis_lzma(&decoded);
    } else {
        let compressed_header = nsis_lzma(&header);
        decoded.extend_from_slice(&(compressed_header.len() as u32 | 0x8000_0000).to_le_bytes());
        decoded.extend_from_slice(&compressed_header);
        if pe64 {
            let compressed = nsis_lzma(payload);
            decoded.extend_from_slice(&(compressed.len() as u32 | 0x8000_0000).to_le_bytes());
            decoded.extend_from_slice(&compressed);
        } else {
            decoded.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            decoded.extend_from_slice(payload);
        }
    }
    let mut bytes = pe_seven_zip_sfx(pe64, false, &[], &[], false).bytes;
    let section_table = 64 + 24 + if pe64 { 0xf0 } else { 0xe0 };
    let raw_offset = section_table + 40;
    bytes[section_table + 16..section_table + 20]
        .copy_from_slice(&((512 - raw_offset) as u32).to_le_bytes());
    bytes.resize(512, 0);
    let mut nsis = Vec::new();
    nsis.extend_from_slice(&0u32.to_le_bytes());
    nsis.extend_from_slice(&0xdead_beefu32.to_le_bytes());
    nsis.extend_from_slice(b"NullsoftInst");
    nsis.extend_from_slice(&(header.len() as u32).to_le_bytes());
    let total_size = 28 + decoded.len() + 4;
    nsis.extend_from_slice(&(total_size as u32).to_le_bytes());
    nsis.extend_from_slice(&decoded);
    let crc = crc32fast::hash(&nsis);
    nsis.extend_from_slice(&crc.to_le_bytes());
    bytes.extend_from_slice(&nsis);
    bytes
}

#[test]
fn nsis_lzma_sfx_stages_32_and_64_bit_solid_and_non_solid_payloads() {
    for pe64 in [false, true] {
        for solid in [false, true] {
            let parent = tempfile::tempdir().unwrap();
            let bytes = nsis_sfx(pe64, solid, "tool.exe", b"synthetic nsis payload");
            let stage = run(
                document(&["setup.exe#/dl.7z"]),
                &[bytes],
                parent.path(),
                StagingLimits::default(),
                &CancellationToken::new(),
            )
            .unwrap();
            assert_eq!(
                fs::read(stage.path().join("bin/tool.exe")).unwrap(),
                b"synthetic nsis payload"
            );
        }
    }
}

#[test]
fn nsis_lzma_sfx_rejects_crc_traversal_limits_and_truncation() {
    let parent = tempfile::tempdir().unwrap();
    let valid = nsis_sfx(false, false, "tool.exe", b"payload");
    for limits in [
        StagingLimits {
            max_metadata_bytes: 1,
            ..Default::default()
        },
        StagingLimits {
            max_decoder_memory_kib: 1,
            ..Default::default()
        },
        StagingLimits {
            max_entries: 0,
            ..Default::default()
        },
    ] {
        assert!(matches!(
            run(
                document(&["dl.7z"]),
                std::slice::from_ref(&valid),
                parent.path(),
                limits,
                &CancellationToken::new()
            ),
            Err(StagingError::Limit { .. })
        ));
    }
    let mut bad_crc = valid.clone();
    let last = bad_crc.len() - 1;
    bad_crc[last] ^= 1;
    assert!(
        run(
            document(&["dl.7z"]),
            &[bad_crc],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        )
        .is_err()
    );
    let traversal = nsis_sfx(false, false, "../escape", b"payload");
    assert!(matches!(
        run(
            document(&["dl.7z"]),
            &[traversal],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsafePath { .. })
    ));
    let limited = StagingLimits {
        max_total_bytes: 4,
        ..StagingLimits::default()
    };
    assert!(matches!(
        run(
            document(&["dl.7z"]),
            std::slice::from_ref(&valid),
            parent.path(),
            limited,
            &CancellationToken::new()
        ),
        Err(StagingError::Limit { .. })
    ));
    let truncated = valid[..valid.len() - 8].to_vec();
    assert!(
        run(
            document(&["dl.7z"]),
            &[truncated],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        )
        .is_err()
    );
    clean(parent.path());
}

/// Build deterministic TAR data without invoking an archiver or using local files.
fn tar_archive() -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, bytes) in [
        ("./wrapper/a.txt", b"payload".as_slice()),
        ("outside.txt", b"ignored".as_slice()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, bytes).unwrap();
    }
    builder.into_inner().unwrap()
}

/// Encode the same bytes with every supported standalone compressor for decoder regressions.
fn compressed(body: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(body).unwrap();
    let mut bzip = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
    bzip.write_all(body).unwrap();
    let mut xz =
        lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(0)).unwrap();
    xz.write_all(body).unwrap();
    let mut lzma = lzma_rust2::LzmaWriter::new_use_header(
        Vec::new(),
        &lzma_rust2::LzmaOptions::with_preset(0),
        None,
    )
    .unwrap();
    lzma.write_all(body).unwrap();
    vec![
        ("gz", gzip.finish().unwrap()),
        ("bz2", bzip.finish().unwrap()),
        ("xz", xz.finish().unwrap()),
        ("lzma", lzma.finish().unwrap()),
        ("zst", zstd::stream::encode_all(body, 1).unwrap()),
    ]
}

#[test]
fn tar_and_compressed_tar_use_archive_slots_and_validate_excluded_entries() {
    let tar = tar_archive();
    let mut cases = vec![("app.tar".to_owned(), tar.clone())];
    cases.extend(
        compressed(&tar)
            .into_iter()
            .map(|(suffix, data)| (format!("app.tar.{suffix}"), data)),
    );
    for (name, body) in cases {
        let parent = tempfile::tempdir().unwrap();
        let mut doc = document(&["plain.txt", &name]);
        doc["extract_dir"] = json!("wrapper");
        doc["extract_to"] = json!("dest");
        let stage = run(
            doc,
            &[b"plain".to_vec(), body],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(
            fs::read(stage.path().join("dest/a.txt")).unwrap(),
            b"payload",
            "{name}"
        );
        assert_eq!(stage.report().archives, 1);
        assert!(!stage.path().join("outside.txt").exists());
    }
}

#[test]
fn compressed_streams_finish_checksums_and_enforce_decoded_budgets() {
    for (suffix, body) in compressed(b"payload") {
        let parent = tempfile::tempdir().unwrap();
        let name = format!("payload.txt.{suffix}");
        let stage = run(
            document(&[&name]),
            std::slice::from_ref(&body),
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(
            fs::read(stage.path().join("payload.txt")).unwrap(),
            b"payload"
        );
        drop(stage);
        let mut broken = body;
        broken.truncate(broken.len() - 1);
        assert!(
            run(
                document(&[&name]),
                &[broken],
                parent.path(),
                StagingLimits::default(),
                &CancellationToken::new()
            )
            .is_err(),
            "{suffix}"
        );
        clean(parent.path());
    }
    let parent = tempfile::tempdir().unwrap();
    let (_, bytes) = compressed(&[b'x'; 4096]).remove(0);
    let limits = StagingLimits {
        max_total_bytes: 16,
        max_metadata_bytes: 16,
        ..StagingLimits::default()
    };
    assert!(matches!(
        run(
            document(&["bomb.gz"]),
            &[bytes],
            parent.path(),
            limits,
            &CancellationToken::new()
        ),
        Err(StagingError::Limit { .. })
    ));
    clean(parent.path());

    let (_, bytes) = compressed(b"payload")
        .into_iter()
        .find(|(suffix, _)| *suffix == "lzma")
        .unwrap();
    let limits = StagingLimits {
        max_decoder_memory_kib: 1,
        ..StagingLimits::default()
    };
    assert!(
        run(
            document(&["stream.lzma"]),
            &[bytes],
            parent.path(),
            limits,
            &CancellationToken::new()
        )
        .is_err()
    );
    clean(parent.path());
}

#[test]
fn tar_links_and_oversized_extension_records_are_rejected_without_output() {
    for kind in [
        tar::EntryType::Symlink,
        tar::EntryType::Link,
        tar::EntryType::Fifo,
    ] {
        let parent = tempfile::tempdir().unwrap();
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(0);
        header.set_mode(0o644);
        header.set_link_name("outside").unwrap();
        header.set_cksum();
        builder
            .append_data(&mut header, "bad", io::empty())
            .unwrap();
        assert!(matches!(
            run(
                document(&["bad.tar"]),
                &[builder.into_inner().unwrap()],
                parent.path(),
                StagingLimits::default(),
                &CancellationToken::new()
            ),
            Err(StagingError::UnsupportedArchive { .. })
        ));
        clean(parent.path());
    }
    let parent = tempfile::tempdir().unwrap();
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::GNULongName);
    header.set_size(1024);
    header.set_mode(0o644);
    header.set_cksum();
    builder
        .append_data(&mut header, "././@LongLink", &[b'x'; 1024][..])
        .unwrap();
    let limits = StagingLimits {
        max_metadata_bytes: 512,
        ..StagingLimits::default()
    };
    assert!(matches!(
        run(
            document(&["metadata.tar"]),
            &[builder.into_inner().unwrap()],
            parent.path(),
            limits,
            &CancellationToken::new()
        ),
        Err(StagingError::Limit { .. })
    ));
    clean(parent.path());
}

#[test]
fn stored_and_deflated_zips_stage_into_owned_directories_and_drop_cleans_up() {
    for method in [CompressionMethod::Stored, CompressionMethod::Deflated] {
        let parent = tempfile::tempdir().unwrap();
        let bytes = archive(
            &[
                ("wrapper/", b""),
                ("wrapper/bin/tool.exe", b"executable"),
                ("wrapper/empty/", b""),
            ],
            method,
        );
        let mut doc = document(&["app.ZIP"]);
        doc["extract_dir"] = json!("wrapper");
        doc["extract_to"] = json!("tools");
        doc["bin"] = json!("tools/bin/tool.exe");
        let staged = run(
            doc,
            &[bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(
            fs::read(staged.path().join("tools/bin/tool.exe")).unwrap(),
            b"executable"
        );
        assert!(staged.path().join("tools/empty").is_dir());
        assert!(!staged.path().join("wrapper").exists());
        assert_eq!(staged.report().files, 1);
        assert_eq!(staged.report().bytes, 10);
        assert_eq!(staged.report().archives, 1);
        assert_eq!(staged.report().directories, 3);
        assert_eq!(
            staged.report().unverified_artifacts,
            [(0, UnverifiedReason::MissingHash)]
        );
        assert!(
            staged
                .report()
                .required_capabilities
                .contains(&RequiredCapability::Shims)
        );
        let path = staged.path().to_owned();
        drop(staged);
        assert!(!path.exists());
        clean(parent.path());
    }
}

#[test]
fn deflated_empty_zip_directories_are_validated() {
    let fixture = hex::decode(
        "504b03041400000008001880215e0000000002000000000000000400000062696e2f
         0300504b03041400000008001880215e86a6103607000000050000000d00000062696e2f68656c6c6f2e747874cb48cdc9c90700
         504b010214001400000008001880215e000000000200000000000000040000000000000000001000fd410000000062696e2f
         504b010214001400000008001880215e86a6103607000000050000000d000000000000000000000080012400000062696e2f68656c6c6f2e747874
         504b050600000000020002006d000000560000000000"
            .split_whitespace()
            .collect::<String>(),
    )
    .unwrap();
    let parent = tempfile::tempdir().unwrap();
    let staged = run(
        document(&["app.zip"]),
        std::slice::from_ref(&fixture),
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        fs::read(staged.path().join("bin/hello.txt")).unwrap(),
        b"hello"
    );
    drop(staged);

    let mut corrupt = fixture.clone();
    corrupt[34..36].copy_from_slice(&[0xff, 0xff]);
    assert!(
        run(
            document(&["app.zip"]),
            &[corrupt],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .is_err()
    );
    clean(parent.path());

    let mut nonempty_directory = fixture;
    nonempty_directory[22..26].copy_from_slice(&1u32.to_le_bytes());
    let center = central(&nonempty_directory);
    nonempty_directory[center + 24..center + 28].copy_from_slice(&1u32.to_le_bytes());
    assert!(
        run(
            document(&["app.zip"]),
            &[nonempty_directory],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .is_err()
    );
    clean(parent.path());
}

/// Independent fixtures from 7-Zip: `7z a -tzip -mm=METHOD -mtc=off -mta=off -mtm=off`.
fn zip_method_fixture(method: &str) -> Vec<u8> {
    let text = match method {
        "Deflate64" => include_str!("fixtures/zip/Deflate64.hex"),
        "BZip2" => include_str!("fixtures/zip/BZip2.hex"),
        "LZMA" => include_str!("fixtures/zip/LZMA.hex"),
        "PPMd" => include_str!("fixtures/zip/PPMd.hex"),
        _ => unreachable!("known ZIP compression method"),
    };
    hex::decode(text.split_whitespace().collect::<String>()).unwrap()
}

#[test]
fn additional_zip_compression_methods_decode_check_crc_and_bound_memory() {
    let expected = b"Dokan fixture ".repeat(300);
    let parent = tempfile::tempdir().unwrap();

    for method in ["Deflate64", "BZip2", "LZMA", "PPMd"] {
        let bytes = zip_method_fixture(method);
        let staged = run(
            document(&["fixture.zip"]),
            std::slice::from_ref(&bytes),
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .unwrap_or_else(|error| panic!("{method} fixture failed: {error}"));
        assert_eq!(
            fs::read(staged.path().join("payload.txt")).unwrap(),
            expected,
            "{method}"
        );
        drop(staged);

        let mut corrupt_crc = bytes.clone();
        let central = central(&corrupt_crc);
        corrupt_crc[14] ^= 0xff;
        corrupt_crc[central + 16] ^= 0xff;
        assert!(
            run(
                document(&["fixture.zip"]),
                &[corrupt_crc],
                parent.path(),
                StagingLimits::default(),
                &CancellationToken::new(),
            )
            .is_err(),
            "{method} accepted a corrupted CRC"
        );
        clean(parent.path());
    }

    let limits = StagingLimits {
        max_decoder_memory_kib: 1,
        ..StagingLimits::default()
    };
    for method in ["LZMA", "PPMd"] {
        assert!(
            matches!(
                run(
                    document(&["fixture.zip"]),
                    &[zip_method_fixture(method)],
                    parent.path(),
                    limits,
                    &CancellationToken::new(),
                ),
                Err(StagingError::Limit {
                    resource: "ZIP decoder memory"
                })
            ),
            "{method} exceeded the decoder memory limit"
        );
        clean(parent.path());
    }
}

#[test]
fn plain_files_do_not_consume_extraction_slots_and_blank_placeholders_remain_positional() {
    let parent = tempfile::tempdir().unwrap();
    let bodies = vec![
        b"plain".to_vec(),
        archive(&[("first/a", b"one")], CompressionMethod::Stored),
        b"other".to_vec(),
        archive(&[("second/b", b"two")], CompressionMethod::Deflated),
    ];
    let mut doc = document(&["raw.exe", "first.zip", "data.txt", "second.zip"]);
    doc["extract_dir"] = json!(["", "second"]);
    doc["extract_to"] = json!(["left", "right"]);
    let staged = run(
        doc,
        &bodies,
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    for (name, expected) in [
        ("raw.exe", b"plain".as_slice()),
        ("left/first/a", b"one"),
        ("data.txt", b"other"),
        ("right/b", b"two"),
    ] {
        assert_eq!(fs::read(staged.path().join(name)).unwrap(), expected);
    }
    assert_eq!(staged.report().archives, 2);
    assert_eq!(staged.report().files, 4);
}

#[test]
fn unsafe_names_are_rejected_before_output_including_excluded_entries() {
    for name in [
        "../escape",
        "a/../../escape",
        "/absolute",
        "C:/drive",
        "C:drive",
        "//host/share",
        "\\\\host\\share",
        "a\\..\\escape",
        "a//b",
        "./a",
        "a./x",
        "space /x",
        "NUL.txt",
        "NUL .txt",
        "COM1.exe",
        "conin$",
        "a:b",
        "stream.txt:ads",
        "bad?.txt",
        "bad\0name",
        "COM¹.txt",
    ] {
        let parent = tempfile::tempdir().unwrap();
        let bytes = archive(
            &[("wrapper/good", b"safe"), (name, b"bad")],
            CompressionMethod::Stored,
        );
        let mut doc = document(&["app.zip"]);
        doc["extract_dir"] = json!("wrapper");
        let result = run(
            doc,
            &[bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        );
        assert!(
            matches!(result, Err(StagingError::UnsafePath { .. })),
            "{name:?}: {result:?}"
        );
        clean(parent.path());
    }
}

#[test]
fn separators_are_normalized_and_percent_sequences_stay_literal() {
    let parent = tempfile::tempdir().unwrap();
    let bytes = archive(
        &[("Dir\\tool.exe", b"ok"), ("%2e%2e/literal", b"literal")],
        CompressionMethod::Stored,
    );
    let staged = run(
        document(&["app.zip"]),
        &[bytes],
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(fs::read(staged.path().join("Dir/tool.exe")).unwrap(), b"ok");
    assert_eq!(
        fs::read(staged.path().join("%2e%2e/literal")).unwrap(),
        b"literal"
    );
}

/// ZIP64 end records can describe small fixture payloads without allocating multi-gigabyte files.
fn zip64(bytes: Vec<u8>) -> Vec<u8> {
    let end = bytes.len() - 22;
    let old = &bytes[end..];
    let mut result = bytes[..end].to_vec();
    result.extend_from_slice(b"PK\x06\x06");
    result.extend_from_slice(&44u64.to_le_bytes());
    result.extend_from_slice(&45u16.to_le_bytes());
    result.extend_from_slice(&45u16.to_le_bytes());
    result.extend_from_slice(&[0; 8]);
    let count = u64::from(u16::from_le_bytes(old[10..12].try_into().unwrap()));
    result.extend_from_slice(&count.to_le_bytes());
    result.extend_from_slice(&count.to_le_bytes());
    result.extend_from_slice(
        &u64::from(u32::from_le_bytes(old[12..16].try_into().unwrap())).to_le_bytes(),
    );
    result.extend_from_slice(
        &u64::from(u32::from_le_bytes(old[16..20].try_into().unwrap())).to_le_bytes(),
    );
    result.extend_from_slice(b"PK\x06\x07");
    result.extend_from_slice(&0u32.to_le_bytes());
    result.extend_from_slice(&(end as u64).to_le_bytes());
    result.extend_from_slice(&1u32.to_le_bytes());
    let start = result.len();
    result.extend_from_slice(old);
    result[start + 8..start + 20].fill(255);
    result
}

#[test]
fn zip64_end_records_and_unicode_names_preserve_payloads_and_enforce_limits() {
    let parent = tempfile::tempdir().unwrap();
    let bytes = zip64(archive(
        &[("Données/工具.exe", b"unicode")],
        CompressionMethod::Deflated,
    ));
    let mut doc = document(&["unicode.zip"]);
    doc["extract_dir"] = json!("données");
    let staged = run(
        doc.clone(),
        std::slice::from_ref(&bytes),
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        fs::read(staged.path().join("工具.exe")).unwrap(),
        b"unicode"
    );
    drop(staged);
    let mut malicious = bytes;
    let record = malicious
        .windows(4)
        .position(|value| value == b"PK\x06\x06")
        .unwrap();
    malicious[record + 24..record + 40].fill(255);
    assert!(matches!(
        run(
            doc,
            &[malicious],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::Limit { .. })
    ));
    clean(parent.path());
}

#[test]
fn unicode_case_aliases_are_rejected_before_output() {
    let parent = tempfile::tempdir().unwrap();
    let bytes = archive(
        &[("Étage/a", b"first"), ("étage/b", b"second")],
        CompressionMethod::Stored,
    );
    assert!(matches!(
        run(
            document(&["unicode.zip"]),
            &[bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::Collision { .. })
    ));
    clean(parent.path());
}

#[test]
fn case_aliases_duplicate_destinations_and_file_directory_conflicts_are_errors() {
    for names in [
        vec!["A.txt", "a.txt"],
        vec!["Dir/a", "dir/b"],
        vec!["node", "node/child"],
        vec!["node/child", "node"],
        vec!["Dir/", "dir/"],
    ] {
        let parent = tempfile::tempdir().unwrap();
        let entries: Vec<_> = names
            .iter()
            .map(|&name| {
                (
                    name,
                    if name.ends_with('/') {
                        b"".as_slice()
                    } else {
                        b"x"
                    },
                )
            })
            .collect();
        let bytes = archive(&entries, CompressionMethod::Stored);
        assert!(matches!(
            run(
                document(&["app.zip"]),
                &[bytes],
                parent.path(),
                StagingLimits::default(),
                &CancellationToken::new()
            ),
            Err(StagingError::Collision { .. })
        ));
        clean(parent.path());
    }
}

#[test]
fn cross_archive_and_plain_file_collisions_do_not_overwrite() {
    let parent = tempfile::tempdir().unwrap();
    let zip = archive(&[("tool.exe", b"zip")], CompressionMethod::Stored);
    assert!(matches!(
        run(
            document(&["app.zip", "tool.exe"]),
            &[zip, b"plain".to_vec()],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::Collision { .. })
    ));
    clean(parent.path());
    let first = archive(&[("a", b"first")], CompressionMethod::Stored);
    let second = archive(&[("a", b"second")], CompressionMethod::Stored);
    assert!(matches!(
        run(
            document(&["first.zip", "second.zip"]),
            &[first, second],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::Collision { .. })
    ));
    clean(parent.path());
}

#[test]
fn identical_cross_archive_files_are_reused_but_different_contents_collide() {
    let parent = tempfile::tempdir().unwrap();
    let first = archive(&[("lua55.dll", b"same bytes")], CompressionMethod::Stored);
    let second = archive(&[("lua55.dll", b"same bytes")], CompressionMethod::Deflated);
    let staged = run(
        document(&["first.zip", "second.zip"]),
        &[first, second],
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        fs::read(staged.path().join("lua55.dll")).unwrap(),
        b"same bytes"
    );
    assert_eq!(staged.report().files, 1);
    drop(staged);
    clean(parent.path());

    let first = archive(&[("lua55.dll", b"first")], CompressionMethod::Stored);
    let second = archive(&[("lua55.dll", b"other")], CompressionMethod::Stored);
    assert!(matches!(
        run(
            document(&["first.zip", "second.zip"]),
            &[first, second],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        ),
        Err(StagingError::Collision { .. })
    ));
    clean(parent.path());
}

#[test]
fn wrapper_selection_requires_a_directory_and_matches_windows_case() {
    let parent = tempfile::tempdir().unwrap();
    let bytes = archive(
        &[("Wrapper/dir/tool.exe", b"ok"), ("outside", b"ignored")],
        CompressionMethod::Stored,
    );
    let mut doc = document(&["app.zip"]);
    doc["extract_dir"] = json!("wrapper/dir");
    let staged = run(
        doc.clone(),
        std::slice::from_ref(&bytes),
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(fs::read(staged.path().join("tool.exe")).unwrap(), b"ok");
    assert!(!staged.path().join("outside").exists());
    drop(staged);
    for wrapper in ["missing", "outside"] {
        doc["extract_dir"] = json!(wrapper);
        assert!(matches!(
            run(
                doc.clone(),
                std::slice::from_ref(&bytes),
                parent.path(),
                StagingLimits::default(),
                &CancellationToken::new()
            ),
            Err(StagingError::MissingExtractDir { .. })
        ));
        clean(parent.path());
    }
}

#[test]
fn extraction_settings_cannot_escape_or_exceed_composed_path_limits() {
    let parent = tempfile::tempdir().unwrap();
    let bytes = archive(&[("wrapper/a/b", b"x")], CompressionMethod::Stored);
    for field in ["extract_dir", "extract_to"] {
        for name in ["..", "C:/temp", "NUL", "a//b"] {
            let mut doc = document(&["app.zip"]);
            doc[field] = json!(name);
            assert!(matches!(
                run(
                    doc,
                    std::slice::from_ref(&bytes),
                    parent.path(),
                    StagingLimits::default(),
                    &CancellationToken::new()
                ),
                Err(StagingError::UnsafePath { .. })
            ));
            clean(parent.path());
        }
    }
    let mut doc = document(&["app.zip"]);
    doc["extract_to"] = json!("one/two");
    assert!(matches!(
        run(
            doc,
            &[bytes],
            parent.path(),
            StagingLimits {
                max_path_depth: 4,
                ..Default::default()
            },
            &CancellationToken::new()
        ),
        Err(StagingError::UnsafePath { .. })
    ));
    clean(parent.path());
}

#[test]
fn entry_metadata_path_and_expansion_budgets_are_enforced_before_writing() {
    let bytes = archive(
        &[("dir/a", b"aaa"), ("b", b"bbbb")],
        CompressionMethod::Deflated,
    );
    let cases = [
        StagingLimits {
            max_artifacts: 0,
            ..Default::default()
        },
        StagingLimits {
            max_input_bytes: 0,
            ..Default::default()
        },
        StagingLimits {
            max_total_input_bytes: 0,
            ..Default::default()
        },
        StagingLimits {
            max_metadata_bytes: 0,
            ..Default::default()
        },
        StagingLimits {
            max_entries: 1,
            ..Default::default()
        },
        StagingLimits {
            max_output_nodes: 1,
            ..Default::default()
        },
        StagingLimits {
            max_file_bytes: 2,
            ..Default::default()
        },
        StagingLimits {
            max_total_bytes: 6,
            ..Default::default()
        },
        StagingLimits {
            max_path_bytes: 4,
            ..Default::default()
        },
        StagingLimits {
            max_total_path_bytes: 5,
            ..Default::default()
        },
        StagingLimits {
            max_path_depth: 1,
            ..Default::default()
        },
    ];
    for limits in cases {
        let parent = tempfile::tempdir().unwrap();
        assert!(
            run(
                document(&["app.zip"]),
                std::slice::from_ref(&bytes),
                parent.path(),
                limits,
                &CancellationToken::new()
            )
            .is_err(),
            "{limits:?}"
        );
        clean(parent.path());
    }
}

#[test]
fn total_budgets_span_multiple_archives_and_plain_files() {
    let first = archive(
        &[("first/a", b"aaa"), ("first/b", b"b")],
        CompressionMethod::Stored,
    );
    let second = archive(
        &[("second/a", b"aaa"), ("second/b", b"b")],
        CompressionMethod::Stored,
    );
    let metadata = (46 + "first/a".len() + 46 + "first/b".len()) as u64;
    for limits in [
        StagingLimits {
            max_entries: 3,
            ..Default::default()
        },
        StagingLimits {
            max_metadata_bytes: metadata + 5,
            ..Default::default()
        },
        StagingLimits {
            max_total_bytes: 7,
            ..Default::default()
        },
        StagingLimits {
            max_total_input_bytes: first.len() as u64 + second.len() as u64 - 1,
            ..Default::default()
        },
    ] {
        let parent = tempfile::tempdir().unwrap();
        assert!(matches!(
            run(
                document(&["first.zip", "second.zip"]),
                &[first.clone(), second.clone()],
                parent.path(),
                limits,
                &CancellationToken::new()
            ),
            Err(StagingError::Limit { .. })
        ));
        clean(parent.path());
    }
    let parent = tempfile::tempdir().unwrap();
    assert!(matches!(
        run(
            document(&["a.txt", "b.txt"]),
            &[b"aaa".to_vec(), b"bbb".to_vec()],
            parent.path(),
            StagingLimits {
                max_total_bytes: 5,
                ..Default::default()
            },
            &CancellationToken::new()
        ),
        Err(StagingError::Limit { .. })
    ));
}

fn central(bytes: &[u8]) -> usize {
    bytes.windows(4).position(|s| s == b"PK\x01\x02").unwrap()
}

#[test]
fn corrupted_payload_after_a_successful_entry_cleans_the_whole_stage() {
    let mut bytes = archive(
        &[("first.txt", b"first"), ("second.txt", b"unique-payload")],
        CompressionMethod::Stored,
    );
    let payload = bytes
        .windows(14)
        .position(|s| s == b"unique-payload")
        .unwrap();
    bytes[payload] ^= 1;
    let parent = tempfile::tempdir().unwrap();
    let error = run(
        document(&["app.zip"]),
        &[bytes],
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap_err();
    assert!(matches!(error, StagingError::Output { .. }), "{error:?}");
    clean(parent.path());
}

#[test]
fn forged_expanded_size_is_not_trusted_during_copy() {
    let mut bytes = archive(&[("a", b"abcdef")], CompressionMethod::Stored);
    let center = central(&bytes);
    bytes[22..26].copy_from_slice(&2u32.to_le_bytes());
    bytes[center + 24..center + 28].copy_from_slice(&2u32.to_le_bytes());
    let parent = tempfile::tempdir().unwrap();
    assert!(
        run(
            document(&["app.zip"]),
            &[bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        )
        .is_err()
    );
    clean(parent.path());
}

#[test]
fn symlinks_reparse_attributes_and_special_files_are_rejected() {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .add_symlink("link", "../outside", SimpleFileOptions::default())
        .unwrap();
    let symlink = writer.finish().unwrap().into_inner();
    for kind in [None, Some(0x400u32), Some(0o010644u32 << 16)] {
        let bytes = if let Some(attributes) = kind {
            let mut bytes = archive(&[("special", b"x")], CompressionMethod::Stored);
            let center = central(&bytes);
            bytes[center + 38..center + 42].copy_from_slice(&attributes.to_le_bytes());
            bytes[center + 5] = 3; // Unix system: interpret high attribute bits as a mode.
            bytes
        } else {
            symlink.clone()
        };
        let parent = tempfile::tempdir().unwrap();
        let result = run(
            document(&["app.zip"]),
            &[bytes],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        );
        assert!(
            matches!(result, Err(StagingError::UnsupportedZip { .. })),
            "{kind:?}: {result:?}"
        );
        clean(parent.path());
    }
}

#[test]
fn encryption_unsupported_codecs_bad_indexes_zip64_and_split_archives_fail_explicitly() {
    let normal = archive(&[("a", b"abc")], CompressionMethod::Stored);
    let mut cases = vec![b"not a zip".to_vec(), normal[..normal.len() - 1].to_vec()];
    let center = central(&normal);
    let end = normal.len() - 22;
    for (local, central_offset, value) in [(6, 8, 1u16), (8, 10, 99u16)] {
        let mut bytes = normal.clone();
        bytes[local..local + 2].copy_from_slice(&value.to_le_bytes());
        bytes[center + central_offset..center + central_offset + 2]
            .copy_from_slice(&value.to_le_bytes());
        cases.push(bytes);
    }
    let mut split = normal.clone();
    split[end + 4..end + 6].copy_from_slice(&1u16.to_le_bytes());
    cases.push(split);
    let mut zip64 = normal.clone();
    zip64[end + 8..end + 12].fill(255);
    cases.push(zip64);
    let mut oversized_variable_fields = normal.clone();
    oversized_variable_fields[center + 28..center + 30].copy_from_slice(&u16::MAX.to_le_bytes());
    cases.push(oversized_variable_fields);
    let mut ambiguous = normal.clone();
    ambiguous.extend_from_slice(b"PK\x05\x06");
    ambiguous[end + 20..end + 22].copy_from_slice(&4u16.to_le_bytes());
    cases.push(ambiguous);
    let mut sfx = b"MZ".to_vec();
    sfx.extend_from_slice(&normal);
    cases.push(sfx);
    for bytes in cases {
        let parent = tempfile::tempdir().unwrap();
        assert!(
            run(
                document(&["app.zip"]),
                &[bytes],
                parent.path(),
                StagingLimits::default(),
                &CancellationToken::new()
            )
            .is_err()
        );
        clean(parent.path());
    }
}

#[test]
fn input_counts_extraction_counts_innosetup_and_other_archive_formats_are_explicit_errors() {
    let parent = tempfile::tempdir().unwrap();
    assert!(matches!(
        run(
            document(&["app.zip"]),
            &[],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::InputCount { .. })
    ));
    for name in ["app.rar", "app.part1.rar"] {
        assert!(matches!(
            run(
                document(&[name]),
                &[b"x".to_vec()],
                parent.path(),
                StagingLimits::default(),
                &CancellationToken::new()
            ),
            Err(StagingError::UnsupportedArchive { .. })
        ));
    }
    let mut doc = document(&["app.exe"]);
    doc["innosetup"] = json!(true);
    assert!(matches!(
        run(
            doc,
            &[b"x".to_vec()],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::Inno(_))
    ));
    let mut doc = document(&["app.exe"]);
    doc["extract_dir"] = json!("wrapper");
    assert!(matches!(
        run(
            doc,
            &[b"x".to_vec()],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::ExtractionCount { .. })
    ));
    clean(parent.path());
}

#[test]
fn inputs_are_rechecked_against_the_current_plan_and_seek_starts_at_zero() {
    use sha2::Digest;
    let parent = tempfile::tempdir().unwrap();
    let bytes = archive(&[("a", b"abc")], CompressionMethod::Stored);
    let mut doc = document(&["app.zip"]);
    doc["hash"] = json!(hex::encode(sha2::Sha256::digest(&bytes)));
    let stage = run(
        doc.clone(),
        std::slice::from_ref(&bytes),
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert!(stage.report().unverified_artifacts.is_empty());
    drop(stage);
    let bad = archive(&[("a", b"bad")], CompressionMethod::Stored);
    assert!(matches!(
        run(
            doc,
            &[bad],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::Verification { .. })
    ));
    clean(parent.path());
}

#[test]
fn empty_archives_and_files_work_and_temp_ownership_can_be_transferred() {
    let parent = tempfile::tempdir().unwrap();
    let stage = run(
        document(&["empty.zip", "empty.txt"]),
        &[archive(&[], CompressionMethod::Stored), Vec::new()],
        parent.path(),
        StagingLimits {
            max_file_bytes: 0,
            max_total_bytes: 0,
            ..Default::default()
        },
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(stage.report().files, 1);
    assert_eq!(stage.report().bytes, 0);
    let directory = stage.into_temp_dir();
    assert!(directory.path().join("empty.txt").exists());
    drop(directory);
    clean(parent.path());
}

#[test]
fn precancellation_and_invalid_parents_do_not_create_staging_data() {
    let parent = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        run(
            document(&["app.exe"]),
            &[b"x".to_vec()],
            parent.path(),
            StagingLimits::default(),
            &cancel
        ),
        Err(StagingError::Cancelled)
    ));
    clean(parent.path());
    assert!(
        run(
            document(&["app.exe"]),
            &[b"x".to_vec()],
            &parent.path().join("absent"),
            StagingLimits::default(),
            &CancellationToken::new()
        )
        .is_err()
    );
    fs::write(parent.path().join("file"), b"keep").unwrap();
    assert!(
        run(
            document(&["app.exe"]),
            &[b"x".to_vec()],
            &parent.path().join("file"),
            StagingLimits::default(),
            &CancellationToken::new()
        )
        .is_err()
    );
    assert_eq!(fs::read(parent.path().join("file")).unwrap(), b"keep");
}

#[tokio::test]
async fn download_cache_reopen_and_zip_staging_work_without_the_server_or_original_download() {
    use sha2::Digest;
    let bytes = archive(
        &[("release/tool.exe", b"portable executable")],
        CompressionMethod::Deflated,
    );
    let digest = hex::encode(sha2::Sha256::digest(&bytes));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/app.zip", listener.local_addr().unwrap());
    let app = axum::Router::new().fallback(move || {
        let bytes = bytes.clone();
        async move { bytes }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let loaded = LoadedManifest::from_slice(
        "portable",
        &serde_json::to_vec(
            &json!({ "version": "1", "url": url, "hash": digest, "extract_dir": "release" }),
        )
        .unwrap(),
    )
    .unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let cache_root = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::open(cache_root.path(), CacheOptions::default()).unwrap();
    let result = Downloader::new(DownloadOptions {
        proxy: ProxyPolicy::Disabled,
        ..Default::default()
    })
    .unwrap()
    .download_batch(
        &[DownloadRequest::new(&plan.downloads[0])],
        downloads.path(),
        &CancellationToken::new(),
    )
    .await
    .unwrap()
    .pop()
    .unwrap()
    .result
    .unwrap();
    cache
        .publish(&plan.downloads[0], &result, CacheMode::Use)
        .unwrap();
    drop(result);
    drop(cache);
    drop(downloads);
    server.abort();
    let _ = server.await;
    let cache = ArtifactCache::open(cache_root.path(), CacheOptions::default()).unwrap();
    let CacheLookup::Hit(hit) = cache.lookup(&plan.downloads[0], CacheMode::Use).unwrap() else {
        panic!("expected offline cache hit")
    };
    let stage_parent = tempfile::tempdir().unwrap();
    let stage = stage_package(
        &plan,
        vec![hit.into_file()],
        stage_parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        fs::read(stage.path().join("tool.exe")).unwrap(),
        b"portable executable"
    );
    assert!(stage.report().unverified_artifacts.is_empty());
    drop(stage);
    clean(stage_parent.path());
}

#[cfg(windows)]
#[test]
fn junction_parent_is_rejected_without_writing_into_its_target() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("keep"), b"safe").unwrap();
    let parent = root.path().join("parent");
    junction::create(outside.path(), &parent).unwrap();
    assert!(matches!(
        run(
            document(&["app.exe"]),
            &[b"x".to_vec()],
            &parent,
            StagingLimits::default(),
            &CancellationToken::new()
        ),
        Err(StagingError::UnsafePath { .. })
    ));
    junction::delete(&parent).unwrap();
    fs::remove_dir(parent).unwrap();
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 1);
    assert_eq!(fs::read(outside.path().join("keep")).unwrap(), b"safe");
}

#[test]
fn msi_extracts_multi_file_mszip_and_lzx_embedded_cabinets() {
    use msi::{Column, Insert, Package, PackageType, Value};

    let build_msi = |cab: &[u8], files: &[(&str, &str, u32)]| -> Vec<u8> {
        let mut package = Package::create(PackageType::Installer, Cursor::new(Vec::new())).unwrap();
        for (name, columns) in [
            (
                "Directory",
                vec![
                    Column::build("Directory").primary_key().string(72),
                    Column::build("Directory_Parent").nullable().string(72),
                    Column::build("DefaultDir").string(255),
                ],
            ),
            (
                "Component",
                vec![
                    Column::build("Component").primary_key().string(72),
                    Column::build("Directory_").string(72),
                ],
            ),
            (
                "File",
                vec![
                    Column::build("File").primary_key().string(72),
                    Column::build("Component_").string(72),
                    Column::build("FileName").string(255),
                    Column::build("FileSize").int32(),
                    Column::build("Sequence").int32(),
                ],
            ),
            (
                "Media",
                vec![
                    Column::build("DiskId").primary_key().int16(),
                    Column::build("LastSequence").int32(),
                    Column::build("Cabinet").nullable().string(255),
                ],
            ),
        ] {
            package.create_table(name, columns).unwrap();
        }
        package
            .insert_rows(
                Insert::into("Directory")
                    .row(vec![
                        Value::from("TARGETDIR"),
                        Value::Null,
                        Value::from("SourceDir"),
                    ])
                    .row(vec![
                        Value::from("APP"),
                        Value::from("TARGETDIR"),
                        Value::from("App"),
                    ]),
            )
            .unwrap();
        package
            .insert_rows(Insert::into("Component").row(vec![Value::from("C"), Value::from("APP")]))
            .unwrap();
        for (index, &(id, name, size)) in files.iter().enumerate() {
            package
                .insert_rows(Insert::into("File").row(vec![
                    Value::from(id),
                    Value::from("C"),
                    Value::from(name),
                    Value::from(size as i32),
                    Value::from((index + 1) as i32),
                ]))
                .unwrap();
        }
        package
            .insert_rows(Insert::into("Media").row(vec![
                Value::from(1),
                Value::from(files.len() as i32),
                Value::from("#payload.cab"),
            ]))
            .unwrap();
        package
            .write_stream("payload.cab")
            .unwrap()
            .write_all(cab)
            .unwrap();
        package.into_inner().unwrap().into_inner()
    };

    let parent = tempfile::tempdir().unwrap();

    // Multi-file MSZIP embedded cabinet spanning multiple 32 KiB blocks.
    let mut mszip_owned = Vec::new();
    for index in 0..48 {
        let id = format!("f{index:02}");
        let name = format!("item-{index:02}.bin");
        let body = vec![(index % 251) as u8; 2048 + index * 37];
        mszip_owned.push((id, name, body));
    }
    let mszip_cab_entries: Vec<_> = mszip_owned
        .iter()
        .map(|(id, _, body)| (id.as_str(), body.as_slice()))
        .collect();
    let mszip_cab = cabinet_bytes(&mszip_cab_entries);
    let mszip_files: Vec<_> = mszip_owned
        .iter()
        .map(|(id, name, body)| (id.as_str(), name.as_str(), body.len() as u32))
        .collect();
    let mszip_msi = build_msi(&mszip_cab, &mszip_files);
    let stage = run(
        document(&["mszip.msi"]),
        &[mszip_msi],
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    for (_, name, body) in &mszip_owned {
        assert_eq!(
            &fs::read(stage.path().join("App").join(name)).unwrap(),
            body
        );
    }
    drop(stage);

    // LZX embedded cabinet fixture.
    let lzx_cab: &[u8] = b"\x4d\x53\x43\x46\x00\x00\x00\x00\x97\x00\x00\x00\x00\x00\x00\
        \x00\x2c\x00\x00\x00\x00\x00\x00\x00\x03\x01\x01\x00\x02\x00\
        \x00\x00\x2d\x05\x00\x00\x5b\x00\x00\x00\x01\x00\x03\x13\x0f\
        \x00\x00\x00\x00\x00\x00\x00\x00\x00\x21\x53\x0d\xb2\x20\x00\
        \x68\x69\x2e\x74\x78\x74\x00\x10\x00\x00\x00\x0f\x00\x00\x00\
        \x00\x00\x21\x53\x0b\xb2\x20\x00\x62\x79\x65\x2e\x74\x78\x74\
        \x00\x5c\xef\x2a\xc7\x34\x00\x1f\x00\x5b\x80\x80\x8d\x00\x30\
        \xf0\x01\x10\x00\x00\x00\x01\x00\x00\x00\x01\x00\x00\x00\x48\
        \x65\x6c\x6c\x6f\x2c\x20\x77\x6f\x72\x6c\x64\x21\x0d\x0a\x53\
        \x65\x65\x20\x79\x6f\x75\x20\x6c\x61\x74\x65\x72\x21\x0d\x0a\
        \x00";
    let lzx_msi = build_msi(
        lzx_cab,
        &[("hi.txt", "hi.txt", 15), ("bye.txt", "bye.txt", 16)],
    );
    let stage = run(
        document(&["lzx.msi"]),
        &[lzx_msi],
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        fs::read(stage.path().join("App/hi.txt")).unwrap(),
        b"Hello, world!\r\n"
    );
    assert_eq!(
        fs::read(stage.path().join("App/bye.txt")).unwrap(),
        b"See you later!\r\n"
    );
}

/// Multi-medium MSI staging sorts file sequences once and rejects zero or uncovered rows.
#[test]
fn msi_multi_medium_handles_unordered_tied_empty_and_uncovered_sequences() {
    use msi::{Column, Insert, Package, PackageType, Value};

    let build = |files: &[(&str, i32, i32)], media: &[(i16, i32, Option<&str>)]| {
        let mut package = Package::create(PackageType::Installer, Cursor::new(Vec::new())).unwrap();
        for (name, columns) in [
            (
                "Directory",
                vec![
                    Column::build("Directory").primary_key().string(72),
                    Column::build("Directory_Parent").nullable().string(72),
                    Column::build("DefaultDir").string(255),
                ],
            ),
            (
                "Component",
                vec![
                    Column::build("Component").primary_key().string(72),
                    Column::build("Directory_").string(72),
                ],
            ),
            (
                "File",
                vec![
                    Column::build("File").primary_key().string(72),
                    Column::build("Component_").string(72),
                    Column::build("FileName").string(255),
                    Column::build("FileSize").int32(),
                    Column::build("Sequence").int32(),
                ],
            ),
            (
                "Media",
                vec![
                    Column::build("DiskId").primary_key().int16(),
                    Column::build("LastSequence").int32(),
                    Column::build("Cabinet").nullable().string(255),
                ],
            ),
        ] {
            package.create_table(name, columns).unwrap();
        }
        package
            .insert_rows(Insert::into("Directory").row(vec![
                Value::from("TARGETDIR"),
                Value::Null,
                Value::from("SourceDir"),
            ]))
            .unwrap();
        package
            .insert_rows(
                Insert::into("Component").row(vec![Value::from("c1"), Value::from("TARGETDIR")]),
            )
            .unwrap();
        let mut file_insert = Insert::into("File");
        for &(name, size, seq) in files {
            file_insert = file_insert.row(vec![
                Value::from(name),
                Value::from("c1"),
                Value::from(name),
                Value::from(size),
                Value::from(seq),
            ]);
        }
        package.insert_rows(file_insert).unwrap();
        let mut media_insert = Insert::into("Media");
        for &(disk, last, cab) in media {
            media_insert = media_insert.row(vec![
                Value::from(disk),
                Value::from(last),
                cab.map_or(Value::Null, Value::from),
            ]);
        }
        package.insert_rows(media_insert).unwrap();
        let cab1 = cabinet_bytes(&[("a.txt", b"aaa"), ("b.txt", b"bbb")]);
        let cab2 = cabinet_bytes(&[("c.txt", b"ccc")]);
        for (stream, data) in [("cab1.cab", cab1), ("cab2.cab", cab2)] {
            if media
                .iter()
                .any(|(_, _, c)| *c == Some(&format!("#{stream}")))
            {
                let mut writer = package.write_stream(stream).unwrap();
                writer.write_all(&data).unwrap();
            }
        }
        package.into_inner().unwrap().into_inner()
    };

    let parent = tempfile::tempdir().unwrap();
    let ok = build(
        &[("c.txt", 3, 5), ("b.txt", 3, 2), ("a.txt", 3, 2)],
        &[
            (1, 0, None),
            (2, 2, Some("#cab1.cab")),
            (3, 3, None),
            (4, 5, Some("#cab2.cab")),
        ],
    );
    let stage = run(
        document(&["multi.msi"]),
        &[ok],
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    for (name, body) in [("a.txt", b"aaa"), ("b.txt", b"bbb"), ("c.txt", b"ccc")] {
        assert_eq!(&fs::read(stage.path().join(name)).unwrap(), body);
    }

    for bad_files in [
        vec![("a.txt", 3, 0), ("b.txt", 3, 2)],
        vec![("a.txt", 3, 2), ("b.txt", 3, 6)],
    ] {
        let bad = build(&bad_files, &[(1, 2, Some("#cab1.cab"))]);
        assert!(
            run(
                document(&["bad.msi"]),
                &[bad],
                parent.path(),
                StagingLimits::default(),
                &CancellationToken::new(),
            )
            .is_err()
        );
    }
}

#[test]
fn zip_family_extensions_extract_and_unsupported_archive_extensions_fail_explicitly() {
    let parent = tempfile::tempdir().unwrap();
    let archive = archive(&[("bin/tool.txt", b"hello")], CompressionMethod::Stored);
    for name in ["pkg.msix", "ext.vsix", "bundle.appx"] {
        let stage = run(
            document(&[name]),
            std::slice::from_ref(&archive),
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(
            fs::read(stage.path().join("bin/tool.txt")).unwrap(),
            b"hello"
        );
    }
    for name in [
        "disc.iso",
        "pkg.deb",
        "pkg.rpm",
        "old.lzh",
        "part.001",
        "split.z01",
    ] {
        let err = run(
            document(&[name]),
            &[b"not plain data".to_vec()],
            parent.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .unwrap_err();
        assert!(
            matches!(err, StagingError::UnsupportedArchive { .. }),
            "{name}: {err:?}"
        );
    }
}

#[test]
fn encrypted_zip_entry_reports_explicit_unsupported_error() {
    // Minimal single-file ZIP with general purpose bit 0 (encrypted) set.
    let mut data = Vec::new();
    let name = b"secret.txt";
    // Local file header
    data.extend_from_slice(b"PK\x03\x04");
    data.extend_from_slice(&20u16.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&12u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&(name.len() as u16).to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(name);
    data.extend_from_slice(&[0u8; 12]);
    let cd_start = data.len() as u32;
    // Central directory header
    data.extend_from_slice(b"PK\x01\x02");
    data.extend_from_slice(&20u16.to_le_bytes());
    data.extend_from_slice(&20u16.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&12u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&(name.len() as u16).to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(name);
    let cd_size = data.len() as u32 - cd_start;
    // EOCD
    data.extend_from_slice(b"PK\x05\x06");
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&cd_size.to_le_bytes());
    data.extend_from_slice(&cd_start.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());

    let parent = tempfile::tempdir().unwrap();
    let err = run(
        document(&["enc.zip"]),
        &[data],
        parent.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap_err();
    assert!(
        matches!(err, StagingError::UnsupportedZip { reason } if reason.contains("encrypted")),
        "{err:?}"
    );
}
