# cidg

<!-- ccid:security:begin (rendered by ccid render; do not edit by hand) -->
**Security and dependencies:** watched by Renovate (with OSV vulnerability alerts); an update is merged only when its tests pass. See the [security policy](SECURITY.md).
<!-- ccid:security:end -->

The gate letter of the forge family `cid`: the tools around the paced write gate that carries a forge's repositories to outside forges (GitHub, GitLab, Bitbucket) and the files that gate reads.

The packages of this letter are the members of one Cargo workspace, each in a directory of its own. Code shared with other letters (`pyjson`, `cliargs`) comes from the library letter `cidl` as a git dependency on its main branch; the placement tools (`apply-transfers`, `record-ids`) are in the letter `cidp`.

| Package | Kind | What |
|---|---|---|
| `gatehook` | library and binaries `cidg-hook`, `cidg-flag-probe` | `cidg-hook` is the command of the bridge's push hook: it resolves the gate key, refreshes the source mirror, enqueues, mirrors every queued repository that has none, runs one flush and prints the gate's status (`cfrg`, `git` and `cidx` stay child processes; a public repository goes through the [exchange check](#the-exchange-check) first). `cidg-flag-probe` is the daily probe of the outside organisations: three anonymous requests per organisation classify it, state files are kept, Prometheus text metrics are written and served for a short while |
| `render` | library and binary `cidg-render` | `gate`, `replicate`, `placement` and `all`: render the gate's `gate-config.json`, `orgs.json` and `enqueue.json` from the forge's repositories, the list of repositories the content replication covers, and the daily placement document (Nix stays a child process). Every fact of a deployment (names, paths, the outside forge's address) is read from one settings file the caller gives; `--check` writes nothing and names the stale file |
| `cfrgg` | library | the GitHub write gate of cfrg: budgets, the ledger, the queue order and the verdict for one mutation. Moved here from the cfrg repository |

## The exchange check

A repository whose entry in the gate configuration does not say `"private": true` is public. Before `cidg-hook` enqueues one, the new state has to pass `cidx check --history <mirror> --rev <commit> --patterns FILE --require-patterns --format json` (the program `cidx` of the letter `cidx`, found on `PATH`; `FILE` is `cidg-hook --patterns`), once for every commit of `git merge-base --independent` over the branch and tag tips, so that the history behind every branch and tag a flush would push is walked. What `cidx check --history` does not read today is listed below.

| Case | What happens |
|---|---|
| nothing found | the mirror takes the new branches and tags; enqueue, flush and status as before |
| a finding | exit 1, no enqueue, no flush; one line names the part and kind of the findings, never a value or a path |
| the check cannot run (no `--patterns`, no `cidx`, a configuration error, a report that does not fit, a ref that names no commit) | exit 1, no enqueue, no flush |

A refusal is kept in `<state>/gate/refused.json` (gate key, time, the same line without values) until the repository passes; `cidg-flag-probe` exports the number of entries as `github_flag_probe_gate_refused_repositories`. The alert on it belongs to the deployment.

The new refs wait under `refs/cidg/incoming/` (a new mirror is cloned beside its place) until they have passed, so a refused state reaches no branch or tag of the mirror: a repository that an earlier call queued can still be flushed, with the last state that passed. A mirror that passed carries the file `cidg-checked`, which a refresh of a private repository removes; before the flush every public mirror without it (filled while the repository was private, or by an earlier version) is removed, and a queued repository without a mirror is checked before it is cloned. A lock file beside each mirror (`<mirror>.lock`) is held from the fetch until the refs have moved.

Gaps of `cidx check --history` as it is, each of which lets a value through: content that only a merge commit brings in; the rest of a commit's diff after a `\x01` byte; the path of a pure rename or of an empty file; annotated tag messages; ref names; the names and addresses of authors and committers; LFS payloads.

## Deliberate differences from the former scripts

| What | Former script | Now |
|---|---|---|
| `cidg-hook`: a public repository | enqueued as it was | only after the exchange check passed |
| `cidg-hook`: the gate configuration cannot be read or is not valid JSON | `jq` failed, the key came out empty and every push was answered "not listed", exit 0 (a broken gate passed silently) | one line on stderr naming the file, exit 1, nothing is done |

One program, `cidg` (tag `v<version>`, the workspace's version), releases all three binaries, `cidg-hook`, `cidg-flag-probe` and `cidg-render`, as static Linux x86_64 artifacts under their own names in a forge release of this repository.

CI is declared once, in `.ci/ccid.toml`; the adapters are rendered by `ccid render`.
