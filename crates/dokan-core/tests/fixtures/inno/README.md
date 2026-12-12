# Non-executable Inno extraction fixtures

These hexadecimal files contain modified Inno Setup format data from synthetic
installers authored for dokan. They are not executable installers.
The executable PE code, setup engine and trailing executable data were removed.
A small inert legacy locator points to the retained header and payload data.
`provenance.json` records decoded fixture hashes and the compiler download hash.
Upstream Inno Setup copyright and terms are retained in `INNO-LICENSE`.

`fixture.iss` and `payload.txt` are the authored inputs. `stored.hex` uses Stored
data, `solid.hex` uses LZMA2 solid compression, and `unsafe.hex` deliberately uses
an `{app}\..\escape` destination. All three logical user files share one payload
location. Tests verify that extraction returns every copy and checks unselected
file data without running setup logic. The fixture text contains no PE executable.
`code.hex` was compiled with Inno Setup 7.1.1 and adds `{app}` and
`{code:GetInstallDir}` members to exercise both Zed 1.32.0 extraction calls
against the same inert archive.

`generate.rs` is a standalone regeneration program. Create an ignored Cargo
package at `work/inno-fixture` with edition 2024, its own `[workspace]`, and
dependencies `inno = { version = "=0.7.6", features = ["extract"] }`,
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
