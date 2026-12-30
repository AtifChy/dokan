# Manifest schema and validation

Dokan parses Scoop manifests against two explicit contracts so real-world
recipes keep loading while maintainers and tests can enforce the full pinned
JSON Schema.

## Pinned upstream schema

`crates/dokan-core/tests/fixtures/scoop/schema.json` is the verbatim upstream
`schema.json` from `ScoopInstaller/Scoop` commit
`e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f`. Its source URL and SHA-256 digest
live in `crates/dokan-core/tests/fixtures/scoop/schema-provenance.json`.

The `schema_fields` test verifies that digest and checks exact set equality
between the pinned schema's object properties/enums and the constants exported
from `dokan_core::manifest::schema`:

- `ROOT_FIELDS` (31 root fields)
- `ARCHITECTURE_KEYS` (`32bit`, `64bit`, `arm64`)
- `ARCHITECTURE_FIELDS` (14 fields, excluding `extract_to` and `innosetup`)
- `AUTOUPDATE_FIELDS` (13 fields) and `AUTOUPDATE_ARCH_FIELDS` (8 fields)
- `AUTOUPDATE_INSTALLER_FIELDS` (`file` only)
- `INSTALLER_FIELDS` and `UNINSTALLER_FIELDS`
- `CHECKVER_FIELDS`, `SOURCEFORGE_FIELDS`, and `HASH_EXTRACTION_FIELDS`
- `HASH_EXTRACTION_MODES` and `HASH_EXTRACTION_TYPES`
- `LICENSE_FIELDS` and `PSMODULE_FIELDS`

## Tolerant loading vs strict validation

| Aspect | Tolerant (`LoadedManifest::from_slice` / `from_path`) | Strict (`LoadedManifest::validate_schema`) |
| --- | --- | --- |
| Unknown extension fields | Preserved in typed `extensions` maps and raw `document()` | Rejected with `SchemaRule::UnknownField` |
| Context restrictions | `architecture.*` allows `extract_to`/`innosetup` | Enforces exact `additionalProperties: false` per context |
| Optional `null` values | Accepted (inherit root values under `architecture.*`) | Rejected with `SchemaRule::NullValue` |
| Empty arrays (`[]`) | Preserved where needed for Scoop hook truthiness fallback | Rejected with `SchemaRule::EmptyArray` |
| `uninstaller` | Allows both `file` and `script` (runtime runs `file` before `script`) | Enforces `oneOf`: exactly one of `file` or `script` |
| `version` | Non-empty and no ASCII control bytes (preserves opaque strings including `/` and `:` because versions are metadata, not path components) | Matches `^[A-Za-z0-9_.\-+]+$` (still non-SemVer opaque strings) |
| Error reporting | Fails on first structural error | Collects all violations sorted by path, rule, and message |

Tolerant loading runs during ordinary discovery, inspection, and installation.
Strict validation is opt-in and performs no network, filesystem, or process
calls. It inspects the preserved raw JSON document so explicit `null` values,
missing required properties, and disallowed keys are never hidden by typed
deserialization defaults.

## Field rules and intentional differences

### Required fields and conditional `url`

Strict mode requires `version`, `homepage`, and `license`. Following the
schema's `if`/`then` rule, root `url` is required when none of
`architecture.{32bit,64bit,arm64}` defines a non-null `url`.

### URIs and templates by context

- `homepage`, `$schema`, `license.url`, `checkver.url`, and `checkver.github`
  must parse as valid URIs.
- Root `url` and `architecture.*.url` must parse as valid URIs without `$`
  template characters, with `minItems: 1` and `uniqueItems: true`.
- `autoupdate.url` and `autoupdate.architecture.*.url` permit Scoop
  placeholders (`$name` and `${name}`) before URI parsing, with `minItems: 1`
  and `uniqueItems: true`.
- `autoupdate.hash.url` accepts strings containing `$url`/`$baseurl` or valid
  template-aware URIs.

### Hashes and extraction metadata

Root and architecture `hash` entries must parse as `ExpectedDigest` (bare
64-hex SHA-256 or `md5|sha1|sha256|sha512:<exact hex>`), with `minItems: 1` and
`uniqueItems: true`. Strict mode enforces the pinned enum sets for
`autoupdate.hash.mode` and `autoupdate.hash.type`.

### `.NET` regex, JSONPath, and XPath validation

- Regex fields (`checkver` string, `checkver.re`, `checkver.regex`,
  `hash.find`, `hash.regex`) must be non-empty. Patterns accepted by Rust's
  `regex` crate pass immediately. Patterns using recognized `.NET`-only
  constructs (lookarounds, atomic groups, backreferences, conditionals, or
  `.NET` named groups) pass syntax validation when their parentheses and
  character classes are balanced.
- `jp`/`jsonpath` must start with `$.` or `$[` (length > 2) with balanced `[]`
  and quotes.
- `xpath` must be non-empty with balanced `[]`, `()`, and quotes.
- Evaluation of `checkver`/`autoupdate` rules remains separate future work.

### `cookie` and `env_set` maps

Scoop's `schema.json` declares `cookie` and `env_set` as untyped JSON objects.
Dokan intentionally keeps `BTreeMap<String, String>` in its typed model because
runtime HTTP headers and environment variables are string-valued. Strict mode
reports non-string values as `SchemaRule::InvalidType` and `null` values as
`SchemaRule::NullValue`.

For HTTP transfers, `dokan_core::manifest_cookie_headers` supports both
unquoted RFC 6265 `cookie-octet` values and quoted `"..."` values containing
valid `cookie-octet`s, enforces a 16 KiB header limit, marks header values
sensitive, and omits cookie contents from errors.

### `bin` and `persist` tuple limits

In both modes, `bin` accepts scalar strings or tuples of 1 to 3 elements
(`[path, alias, arguments]`), and `persist` accepts scalar strings or tuples of
1 to 2 elements (`[source, target]`). `shortcuts` requires arrays of 2 to 4
elements (`[target, name, arguments, icon]`). These match Scoop's positional
runtime semantics even though `schema.json` leaves nested `bin`/`persist` array
lengths unbounded above 1.

## Download filenames

`DownloadSource` accepts validated UTF-8 Unicode filenames that satisfy
Windows component rules (`1..=255` UTF-8 bytes, no control characters, no
`<>:"/\|?*`, no trailing `.` or space, and no reserved Windows device names
including superscript `COM¹/²/³` and `LPT¹/²/³`). Operation planning detects
filename collisions using Windows ordinal case rules.
