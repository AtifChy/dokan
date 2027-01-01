# Non-executable Inno extraction fixtures

These hexadecimal files contain modified Inno Setup format data from synthetic
installers authored for dokan. They are not executable installers.
The executable PE code, setup engine and trailing executable data were removed.
A small inert legacy locator points to the retained header and payload data.
`provenance.json` records decoded fixture hashes and the compiler download hash.
Upstream Inno Setup copyright and terms are retained in `INNO-LICENSE`.

`fixture.iss` and `payload.txt` are the authored inputs. `stored.hex` uses Stored
data, `solid.hex` uses LZMA2 solid compression, `bzip2.hex` uses BZip2 compression,
and `unsafe.hex` deliberately uses an `{app}\..\escape` destination. All three
logical user files share one payload location. Tests verify that extraction
returns every copy and checks unselected file data without running setup logic.
The fixture text contains no PE executable.
`code.hex` was compiled with Inno Setup 7.1.1 and adds `{app}` and
`{code:GetInstallDir}` members to exercise both Zed 1.32.0 extraction calls
against the same inert archive.

`duplicate.hex` contains distinct payload pairs with duplicate `.txt`,
extensionless, and multi-dot destinations, plus two entries that use the same
source and destination. The authored inputs are `duplicate.iss` and `payloads/`.
The hex fixture contains only inert Inno format data, not a runnable installer.

To reproduce `duplicate.hex`, compile the authored script with Inno Setup 7.1.1:

```text
ISCC.exe /Q crates/dokan-core/tests/fixtures/inno/duplicate.iss
```

Copy the resulting `crates/dokan-core/tests/fixtures/inno/output/duplicate.exe`
to `work/inno-fixture/output/duplicate.exe`, then run the existing generator
from the repository root:

```text
cargo run --manifest-path work/inno-fixture/Cargo.toml -- duplicate
```

The generator strips executable sections and writes the inert
`crates/dokan-core/tests/fixtures/inno/duplicate.hex`. With innounp 2.72.0,
Scoop's default `Expand-InnoArchive` argument shape is
`-x -d<destination> <archive> -y -c{app}`. Using that shape, innounp emitted `dupe,1.txt` /
`dupe,2.txt`, `dupe,1` / `dupe,2`, and `dupe.tar,1.gz` / `dupe.tar,2.gz` for
the duplicate destinations. It emitted one `repeat.dat` for the repeated
same-source entry pair. In `inno::Inno::file_entries()`, the duplicate pairs
retain their identical authored raw destinations. The two repeated entries
also retain the same raw destination and share one embedded location. The
payloads are respectively `TEXT_A\n`, `TEXT_B\n`, `EXT_A\n`, `EXT_B\n`,
`MULTI_A\n`, `MULTI_B\n`, and `REPEAT\n` twice.

To regenerate `bzip2.hex`, make a temporary copy of `fixture.iss` and
`payload.txt`. In the copied script set `OutputBaseFilename=bzip2`,
`Compression=bzip`, and `SolidCompression=yes`. Compile it with Inno Setup
7.1.1 to `work/inno-fixture/output/bzip2.exe`, then run the existing inert
fixture generator from the repository root with the `bzip2` mode:

```text
ISCC.exe /Q work/inno-fixture/fixture.iss
cargo run --manifest-path work/inno-fixture/Cargo.toml -- bzip2
```

The generator strips executable sections and reads each of the three entries
through the native reader before writing the hex fixture. Do not run the
compiled setup program. The decoded `bzip2.hex` SHA-256 is recorded in
`provenance.json`.

`generate.rs` is a standalone regeneration program. Create an ignored Cargo
package at `work/inno-fixture` with edition 2024, its own `[workspace]`, and
dependencies `inno = { git = "https://github.com/russellbanks/inno", rev = "f2333f9db7b96ddbedf41b3aa2a1f1baa2a22540", default-features = false, features = ["extract"] }`,
`crc32fast = "1.5"` and `hex = "0.4"`. Copy the generator to `src/main.rs`.
Run all commands from the repository root. Download the recorded compiler as
`work/inno-fixture/compiler-setup.exe` and verify its recorded SHA-256.

Run `cargo run --manifest-path work/inno-fixture/Cargo.toml -- compiler` to unpack
the compiler without installing or running its setup program. Copy the authored
inputs into that package and compile them with
`work/inno-fixture/compiler/ISCC.exe /Q work/inno-fixture/fixture.iss`.
Compile `code.iss` to `work/inno-fixture/output/code.exe` with a compiler version
supported by the pinned `inno` crate, then run the generator with `code`.
For `solid.iss`, change OutputBaseFilename to solid, Compression to lzma2 and
SolidCompression to yes. For `unsafe.iss`, change OutputBaseFilename to unsafe
and the first DestDir to `{app}\..\escape`. Compile each variant, then run the
generator with stored, solid, unsafe, or code. It strips executable sections and
checks every payload using the native reader before writing the hex data.

Generated timestamps can change when rebuilding. Record new decoded hashes
deliberately after validating the payloads. The ordinary offline test suite never
downloads or invokes a compiler or installer.
