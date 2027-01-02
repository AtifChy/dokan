# Common recipe integrations

The core executor supports `notes`, `env_add_path`, `shortcuts`, `psmodule` and
`cookie`. These features participate in installation and update. Native effects
are recorded before publication and cleaned up by the existing journals.
Inspection remains read-only and preserves recipe text.

## Core caller options

Supply `InstallOptions::powershell` for hooks, `env_set` and nonempty notes.
Expanded notes are included in `InstalledPackage::script_output` after post-install.
The caller renders that bounded capture through its existing output path. Notes
retain authored blank lines and expand in the retained Scoop scope, including
`$dir`, `$original_dir`, `$persist_dir` and script-scope variables.

`env_add_path` takes a scalar or list of paths relative to the package payload.
Each directory must exist after pre-install. `.` selects the stable current
prefix. Traversal, absolute paths, reserved Windows names and path-list separators
are rejected. Supply `environment_target` for persistent PATH changes.
No PowerShell process is needed for an otherwise native-only PATH recipe.

When `InstallOptions::shim_launcher` is supplied, top-level `.com`, `.exe`, `.bat`,
`.cmd` and `.ps1` files in those relative directories also become owned command
shims. Explicit `bin` entries take precedence, followed by directories in recipe
order and then by extension priority `.com`, `.exe`, `.bat`, `.cmd`, `.ps1`.
Script commands remain PATH-only when their interpreter is unavailable.
Discovery scans at most 4,096 entries across the relative directories and uses
the per-package limit of 128 command shims. Directories are not scanned
recursively. Absolute entries and files created later, such as globally
installed npm commands, remain PATH-only.

For Node.js, the distribution ships `node.exe`, `npm.cmd`, and `npx.cmd` at
the package root. Its persisted `bin` and `cache` directories start empty on a
fresh install. npm uses them for the global installation prefix and cache.

Select absolute destination directories explicitly:

```rust
options.integrations = dokan_core::IntegrationTargets {
    shortcuts: Some(shortcut_directory),
    modules: Some(module_directory),
};
```

The core checks ordinary ancestors, creates missing ordinary directories lazily
and rejects redirected destinations. Unconfigured destinations remain unsupported
capability errors before transfer. Shortcut
entries accept target, name, optional arguments and optional icon. Targets and
icons stay inside the payload. Names can contain subdirectories. Arguments retain
literal text with `$dir`, `$original_dir` and `$persist_dir` substitution. Windows
Shell COM creates the `.lnk` files without launching their targets.
The Scoop `shortcut_folder` helper returns only the explicit destination recorded
for the current install/update/removal lifecycle. It never creates that directory
and rejects mismatched or unavailable destinations. `startmenu_shortcut` is accepted
only during `post_install` when its requested scope matches the active operation. Requests are queued in PowerShell and
staged/published natively after the hook; targets and optional icons must resolve
within the candidate payload. `$dir` and `$original_dir` in its path/argument
inputs both resolve to the candidate's physical generation payload, even when
the hook's `$dir` is the `current` junction. This physical target is intentional
for OpenSCAD-style launcher layouts, where the link needs to keep addressing the
retained generation rather than a later `current` target. Null arguments/icons
are treated as omitted. PowerShell does not create or mutate `.lnk` files
directly through this helper.
For arguments, Dokan preserves the supplied string verbatim and does not tokenize,
evaluate, or shell-escape it. Its only textual substitutions are `$dir` and
`$original_dir`; other argument text is not interpreted by Dokan.

`psmodule.name` is required and must name one directory. The module junction is
`<module_directory>/<package>/<module-name>`, pointing at that package generation.
The package search directory is prepended to user PSModulePath. This per-package
directory gives each path entry its own removal owner. Post-install hooks can
import the module. Supply `environment_target` even for a module-only recipe.
Other module search directories supplied in the child environment remain available.

Cookies accept string-valued maps with HTTP token names and unquoted ASCII
cookie-octet values, including empty values. The combined header is limited to
16 KiB. Spaces, quotes, semicolons, control bytes and non-ASCII values are rejected
before network work. Same-origin redirects retain the header. Cross-origin
redirects drop it permanently. Response cookies are not collected, and checked
artifact cache identity remains the expected digest.

## Ownership and recovery

PATH and PSModulePath removal affects only entries dokan inserted. Preexisting
entries, other package additions, later unrelated edits and original registry
types are retained. By default, Dokan stores `env_add_path`, `bin`, and `shims`
entries in `DOKAN_PATH` (user scope) or `DOKAN_GLOBAL_PATH` (machine scope) and
keeps only `%DOKAN_PATH%` or `%DOKAN_GLOBAL_PATH%` in an expandable `PATH`.
When the Dokan path variable becomes empty, Dokan deletes it and removes its
`%VAR%` reference from `PATH`. Set `dokan config use_dokan_path false` to write
directly to `PATH`. Whole-value `env_set` cannot share a variable with a
path-list integration. Environment values and headers are omitted from
diagnostics.

Uninstall removes shortcuts only when their bytes still match the saved digest,
and module junctions only when their target still matches the recorded generation.
Foreign replacements are preserved. Updates check old ownership before downloading,
deactivate the old effects after its removal hooks, and restore owned old effects
if the new operation fails. Removing integration fields in an updated recipe
removes the previous generation's effects. Recovery does not replay scripts.
Empty destination folders can remain after cleanup.

## CLI behavior

The active CLI supplies PowerShell, the user environment and per-user destinations
through the shared lifecycle-options helper used by install, update and uninstall.
Shortcuts live in `%APPDATA%\Microsoft\Windows\Start Menu\Programs\dokan Apps`.
Modules live in `%LOCALAPPDATA%\dokan\modules\<package>\<module-name>`.
The core creates missing ordinary folders only for recipes needing them. Uninstall
uses recorded destinations even if the current profile environment changes.

Profile paths must be absolute. If APPDATA or LOCALAPPDATA is unavailable, recipes
requiring the corresponding capability fail before transfer. Other portable
recipes remain usable. The module directory is separate from disposable caches
and from the selected installation root. Different roots cannot replace an
already occupied integration name silently.

The shim-directory PATH hint remains manual. Recipe PATH additions and module
search paths are persisted for future processes. Open a new shell to pick them up.
Global installation uses `%ProgramData%\dokan` (or `DOKAN_GLOBAL_ROOT`), requires
an already-elevated terminal for mutations, targets the machine environment block
and all-users Start Menu under `%ProgramData%`, and stores modules under
`<global root>\modules`. Core tests use private HKCU keys, and
binary shortcut tests redirect profile paths into owned temporary directories.

Use the global `--powershell PATH` option to select an executable for install,
package update and uninstall. It accepts an explicit path or a name on PATH.
The default prefers pwsh.exe, then powershell.exe. Invalid explicit selections
fail without falling back. Read-only commands do not start or validate an engine.
The selected executable is also retained in PowerShell command shim sidecars.
Native installer files, PowerShell installer files and external-command helpers
use the same lifecycle options and existing output/error reporting.
