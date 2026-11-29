# Read-only tables

`list`, `bucket list`, and `bucket known` use the CLI's shared table renderer.
Table style is selected from stdout, independently of stderr and mutation
progress.

| Command | Columns |
| --- | --- |
| `dokan list` | Name, Version, Source, Updated |
| `dokan bucket list` | Name, Source, Manifests, Updated |
| `dokan bucket known` | Name, Source |

On a terminal, tables use rounded borders, colored headers, and wrap to the
available width. Redirected stdout uses uncolored ASCII borders at natural
content width. Both modes include headers for nonempty tables and preserve
Unicode text and authored line breaks. Redirecting only stderr does not change
the table style.

`Updated` in `list` is the UTC timestamp recorded before installation or update
commit intent, displayed in the system time zone as `YYYY-MM-DD HH:MM`.
`bucket list` uses the committer time of the registered Git revision. Local
buckets and older records without a timestamp display `-`.

An empty `list` or `bucket known` emits no rows. An empty `bucket list` prints
an explanatory message. `bucket known` does not need an initialized package
root. Broken-pipe errors follow the CLI's normal output policy.

The renderer lives in `dokan-cli`; core storage types do not define presentation
columns. For related table behavior, see the `list` and bucket sections in
[`TODO.md`](../TODO.md).
