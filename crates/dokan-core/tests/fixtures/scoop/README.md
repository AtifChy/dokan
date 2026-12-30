# Pinned Scoop hook reference

`reference.ps1` contains unmodified function extents extracted with PowerShell's
parser from Scoop revision `e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f`.
`provenance.json` records upstream source hashes, function names and the combined
excerpt hash. LF endings are enforced by the repository's `.gitattributes`.
The accompanying upstream license permits distribution under MIT or Unlicense.

Source links:

- [core.ps1](https://github.com/ScoopInstaller/Scoop/blob/e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f/lib/core.ps1)
- [install.ps1](https://github.com/ScoopInstaller/Scoop/blob/e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f/lib/install.ps1)
- [manifest.ps1](https://github.com/ScoopInstaller/Scoop/blob/e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f/lib/manifest.ps1)

`driver.ps1` is dokan's test harness. It supplies an explicit operation scope and
calls these upstream functions. Tests compare it with dokan's independently
implemented session and helper subset using the same engine, inputs and phase
sequence. They compare effective JSON and stdout, with separate assertions for
stderr and failures. No user Scoop installation or remote service is used.

This establishes parity for the tested subset. It does not test the full Scoop
installer, native installer files, dependency execution or integration helpers.

`install-reference.ps1` retains the upstream extraction selector, command helper,
shim writer and literal substitution functions from the same revision.
`independent.ps1` retains its dependency-expansion branch. Source hashes are in
`install-provenance.json`. The install-contract driver substitutes inert extraction,
process and integration functions and writes only in its supplied temporary root.
It pins extraction-slot selection, native-file-before-script ordering, argument
substitution, generated script wrappers and independent dependency selection.
These reference checks do not establish runtime support in dokan. Native extraction,
ownership journals and strict conflict rejection are intentional implementation
differences. Scalar installer arguments become one argument in dokan rather than
characters when splatted to a PowerShell file by the pinned implementation.
External extractor fallback remains deferred.

`versions.ps1` and `update.ps1` additionally retain unmodified Compare-Version /
SplitVersion and package-update function extents from that same revision.
`updates-provenance.json` records their normalized source and excerpt hashes.
[versions.ps1](https://github.com/ScoopInstaller/Scoop/blob/e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f/lib/versions.ps1)
and [scoop-update.ps1](https://github.com/ScoopInstaller/Scoop/blob/e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f/libexec/scoop-update.ps1)
are the pinned sources. `update-driver.ps1` compares native Rust ordering with
the upstream implementation and runs the upstream update function against inert
fixture integrations to pin old/new phase order. These fixtures make no network
calls or installed-package changes. Update lifecycle regressions separately
exercise real dokan hooks and native integrations in temporary roots.

`schema.json` is the verbatim upstream manifest JSON Schema from that same
revision, with LF line endings. `schema-provenance.json` records its source URL
and SHA-256 digest. `schema_fields` verifies that digest and compares the
pinned property sets and enums against `dokan-core`'s strict schema contract.
