# Changelog

## v0.1.0-rc6

### Features

- Add the main bucket automatically on first install
- Support BZip2 and duplicate Inno destinations
- Show live progress during Dokan self-update
- Reuse package update visuals for self-update
- Expand standalone streams through the 7-Zip helper
- Decode bounded LZMA streams and tar archives
- Support Deflate64, BZip2, LZMA and PPMd ZIP entries
- Recognize PE ZIP overlays and WinZip sections
- Extract PE embedded CABINET resources
- Extract CRC-verified NSIS LZMA installers without running setup
- Accept Scoop wildcard targets for reset, cleanup and cache
- Match installed apps by regex and test the daily package lifecycle
- Show recorded launcher and arguments in verbose shim info
- Read bounded HTTP and HTTPS Scoopfiles
- Resolve generated Scoopfile entries from bucket history
- Let users choose a provider with shim alter
- Show preparing packages under fetching packages
- Settle live phase headings with animated ellipses
- Allow bounded multi-deferral and clarify busy cleanup errors

### Fixes

- Align top-level diagnostics beneath result rows
- Reject ZIP input to installer-specific helpers
- Validate deflated empty ZIP directories
- Align architecture aliases and pin everyday Scoop command forms
- Wrap Scoopfile help within 80 columns
- Defer locked old-generation restore and skip pending updates in env checks
- Align package output and unheaded hook gutters with row diagnostics

### Performance

- Use CRT-free Windows entry point and shrink release launcher

## v0.1.0-rc5

### Features

- Implement --independent flag for install and update
- Support historical APP@VERSION installs and shallow bucket deepening
- Implement checkup command and core health diagnostics
- Add validated settings and refresh preferences
- Add download concurrency and segment limit settings
- Add PowerShell and Nushell completions for config settings

### Fixes

- Prune quarantined search cache files in cleanup and cache rm

## v0.1.0-rc4

### Fixes

- Preserve untouched files and roll back only completed moves
- Preserve verified file identity and enforce index limits on publication
- Reuse held dependencies and enforce the package limit
- Truncate notes and hook output at complete UTF-16 pairs
- Report Scoopfile hold restoration accurately and skip empty hold work

### Performance

- Skip unchanged Git inventories for modern bucket layouts
- Cache graph reachability, reuse removal inventory, and share helpers
- Stream hook output with frame bounds and simplify runtime helpers
- Use ordered MSI media pass, unified entry copier, and artifact cleanups
- Binary-search catalogs, unify cache reporting, and simplify buckets

## v0.1.0-rc3

### Features

- Align committed fetch rows and byte-weighted dashboard totals
- Show live 0.1s elapsed timer on active package rows
- Extend live 0.1s timer across bucket and phase spinners
- Add source refresh workflow to BucketStore
- Add explicit opt-in default root resolvers
- Preserve bucket order during concurrent bucket sync
- Move available-update checking into dokan-core
- Add explicit opt-in integration target and PowerShell discovery helpers
- Move shim inspection, resolution, and argument quoting into dokan-core
- Move Scoopfile parsing, export, and import planning into dokan-core

### Fixes

- Report outdated buckets as normal status output
- Keep successful status summaries green

### Performance

- Stream cabinet folders in a single pass
- Index preceding PATH entries once for shim listing

## v0.1.0-rc2

### Features

- Reuse identical Burn payload destinations
- Add self-update for bootstrap installations

### Fixes

- Increment release candidates automatically

## v0.1.0-rc1

### Features

- Support numbered release candidates

### Fixes

- Avoid stderr lock deadlock with active progress spinners
- Reconcile published PR labels before running Release Please
- Ignore empty PATH entries

## v0.0.20

### Fixes

- Let the core secure fresh global roots before installing
- Resolve global hook bucket assets from the user root
- Validate release PR changes from the merge base and sync main

## v0.0.19

### Features

- Distinguish fresh roots from partial installation state

### Fixes

- Guide first searches and leave absent caches untouched
- Handle empty package inventories before the first install

See [GitHub Releases](https://github.com/AtifChy/dokan/releases) for earlier versions.
