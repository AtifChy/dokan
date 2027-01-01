//! Explicit filename classification prevents unsupported archives becoming plain payloads.
use super::StagingError;

#[derive(Clone, Copy, Debug)]
pub(super) enum Compression {
    None,
    Gzip,
    Bzip2,
    Lzma,
    Xz,
    Zstd,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Format {
    File,
    Zip,
    SevenZip,
    Cabinet,
    Msi,
    Inno,
    Tar(Compression),
    Stream(Compression),
}

/// Match compound suffixes before single-stream compression and plain files.
pub(super) fn classify(filename: &str) -> Result<Format, StagingError> {
    let name = filename.to_ascii_lowercase();
    for (suffixes, compression) in [
        (&[".tar.gz", ".tgz"][..], Compression::Gzip),
        (&[".tar.bz2", ".tbz2", ".tbz"][..], Compression::Bzip2),
        (&[".tar.lzma"][..], Compression::Lzma),
        (&[".tar.xz", ".txz"][..], Compression::Xz),
        (&[".tar.zst", ".tzst"][..], Compression::Zstd),
        (&[".tar"][..], Compression::None),
    ] {
        if suffixes.iter().any(|suffix| name.ends_with(suffix)) {
            return Ok(Format::Tar(compression));
        }
    }
    if [
        ".zip",
        ".nupkg",
        ".msix",
        ".msixbundle",
        ".appx",
        ".appxbundle",
        ".vsix",
    ]
    .iter()
    .any(|suffix| name.ends_with(suffix))
    {
        return Ok(Format::Zip);
    }
    if name.ends_with(".7z") {
        return Ok(Format::SevenZip);
    }
    if name.ends_with(".cab") {
        return Ok(Format::Cabinet);
    }
    if name.ends_with(".msi") {
        return Ok(Format::Msi);
    }
    for (suffix, compression) in [
        (".gz", Compression::Gzip),
        (".bz2", Compression::Bzip2),
        (".lzma", Compression::Lzma),
        (".xz", Compression::Xz),
        (".zst", Compression::Zstd),
    ] {
        if name.ends_with(suffix) {
            return Ok(Format::Stream(compression));
        }
    }
    if [
        ".rar", ".lzh", ".lha", ".arj", ".iso", ".wim", ".esd", ".deb", ".rpm", ".dmg", ".pkg",
        ".z", ".lz", ".lz4", ".001", ".z01",
    ]
    .iter()
    .any(|suffix| name.ends_with(suffix))
    {
        return Err(StagingError::UnsupportedArchive {
            filename: filename.to_owned(),
        });
    }
    Ok(Format::File)
}
