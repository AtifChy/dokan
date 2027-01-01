# Extraction compatibility audit

Tested Dokan `cbb3167` on Windows. The 41 staging integration tests passed.
Additional probes used the staging API or the native lifecycle helper handler
in temporary directories. No package scripts or downloaded installers ran.
These results cover extraction only.

## Renamed installers

Across 4,900 manifests in Scoop main `57ae161525`, extras `cf787795e7` and
versions `dcb88e650d`, 504 contained at least one root or architecture URL
ending in `.exe#/…7z` with a `.7z` saved extension. This counts candidate
recipes across architectures. The suffix alone cannot predict compatibility.

Six selected downloads matched their manifest SHA-256 hashes and passed
`7z t`. With the same bytes saved as `dl.7z`, Dokan returned
`unsupported or invalid 7z SFX executable` for all six.

| Manifests | Format identified by 7-Zip |
| --- | --- |
| main/elm, main/gnupg1, extras/7tt, extras/foobar2000 | NSIS |
| main/portqry | PE with embedded CAB |
| main/unzip | Self-extracting ZIP |

By comparison, the cached Git for Windows `dl.7z` staged 9,541 files.
Its PE overlay contains an actual 7z archive. Preserve the existing
[7z overlay checks](../crates/dokan-core/src/staging/seven_zip.rs) when
adding separate readers for other formats.

## Decoder and helper coverage

| Probe | Observed result |
| --- | --- |
| ZIP generated with 7-Zip | Stored and Deflate passed. Deflate64, BZip2, LZMA and PPMd failed the [method allowlist](../crates/dokan-core/src/staging/mod.rs). |
| ZIP directory created with Python `ZipFile.writestr("bin/", b"")` under `ZIP_DEFLATED` | Python and 7-Zip validated the ZIP. Dokan rejected the two compressed bytes encoding zero output bytes. |
| 7z generated with 7-Zip | Copy, Deflate, BZip2, PPMd, LZMA and LZMA2 passed. Encrypted headers were rejected as expected. |
| TAR and compressed streams | USTAR, GNU long names, PAX paths and concatenated gzip, bzip2, XZ and Zstd streams passed. |
| Python 3.15.3 x64 | The Burn helper unpacked the bundle. Eight embedded MSIs staged successfully, including `core.msi` and `exe.msi`. |
| Ordinary ZIP passed to native helpers | ZIP detection also accepted Inno and Dark requests, bypassing their format checks. |
| Standalone `single.gz` passed to `Expand-7zipArchive` | Failed with a 7z signature error. Direct package staging supports gzip. |

The [filename classifier](../crates/dokan-core/src/staging/format.rs)
explicitly rejects `.lzma`, including `.tar.lzma`. Eight manifests reference
that compound suffix: coreutils, findutils, gcc45, gzip, iconv, patch, tar
and telnet. RAR and split `.001` archives also remain unsupported.

## Regression checks

For each newly supported method, keep a small offline fixture from an
independent encoder. Check decoded bytes, truncation, resource limits and
cleanup after failure. For helper calls, verify source retention on failure
with `-Removal`. Check the CLI's normal dependency features separately from
test-only encoders:

```powershell
cargo tree -p dokan-cli --edges normal,features --locked --offline
cargo nextest run -p dokan-core --test staging --locked --offline
```
