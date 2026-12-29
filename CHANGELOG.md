# Changelog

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
