# cidg

<!-- ccid:security:begin (rendered by ccid render; do not edit by hand) -->
**Security and dependencies:** watched by Renovate (with OSV vulnerability alerts); an update is merged only when its tests pass. See the [security policy](SECURITY.md).
<!-- ccid:security:end -->

The gate letter of the forge family `cid`: the tools around the paced write gate that carries a forge's repositories to outside forges (GitHub, GitLab, Bitbucket) and the files that gate reads.

The packages of this letter are the members of one Cargo workspace, each in a directory of its own. Code shared with other letters (`pyjson`, `cliargs`) comes from the library letter `cidl` as a git dependency on its main branch; the placement tools (`apply-transfers`, `record-ids`) are in the letter `cidp`.

| Package | Kind | What |
|---|---|---|
| `gatehook` | library and binaries `cidg-hook`, `cidg-flag-probe` | `cidg-hook` is the command of the bridge's push hook: it resolves the gate key, refreshes the source mirror, enqueues, mirrors every queued repository that has none, runs one flush and prints the gate's status (`cfrg` and `git` stay child processes). `cidg-flag-probe` is the daily probe of the outside organisations: three anonymous requests per organisation classify it, state files are kept, Prometheus text metrics are written and served for a short while. Without a repository it flushes what is queued. It exits 75 when the flush left work that a wait alone releases (a creation or repository gap, the first push after a creation, the time GitHub named): the caller runs it again |
| `render` | library and binary `cidg-render` | `gate`, `replicate`, `placement` and `all`: render the gate's `gate-config.json`, `orgs.json` and `enqueue.json` from the forge's repositories, the list of repositories the content replication covers, and the daily placement document (Nix stays a child process). Every fact of a deployment (names, paths, the outside forge's address) is read from one settings file the caller gives; `--check` writes nothing and names the stale file |
| `cfrgg` | library | the GitHub write gate of cfrg: budgets, the ledger, the queue order, the verdict for one mutation and the [exchange check](#the-exchange-check) in front of every public push. Moved here from the cfrg repository. Nothing is created for a repository the forge does not have under exactly that name (`CFRG_FORGEJO_TOKEN` shows it the private ones), and a copy that was there and is gone is not created again by itself (`<state>/seen.json`; `gate create` does it) |

## The exchange check

A destination whose entry in the gate configuration does not say `"private": true` is public. `cfrg gate flush` creates or pushes it only after `cidx check` (the program of the letter `cidx`) has passed what the push adds there: the flush takes the branches and tags of the source once, hands their names and object ids to

`cidx check --history <source> --rev <main> --refs <file> --patterns <list> --report-only date [--not <commit of the destination>]... --require-patterns --format json`

and pushes those same ids. A ref that moves meanwhile goes out with a later flush, after its own check. So it does not matter when a repository turned public, what an earlier call queued or how two calls overlap. Commits the destination has already are not read, and of the branches and tags only those that are new or moved: what is there cannot be made private by holding a later push. A destination that does not exist is read in full, and so is the first push of a repository that turns public: every flush notes the repositories the configuration calls private (`unread.json` in the state directory), whoever pushed to them before. A repository that had turned public before the first flush of this version is not known as such: run `cidx check --history` over it once.

| Outcome | What happens |
|---|---|
| nothing found | the push goes on |
| private values or secrets found | nothing is created or pushed; the repository is held (`check-refused` in `diverged.json`, shown by `cfrg gate status`) and not read again until a ref on either side, the pattern list or the licence setting changes |
| only licence findings | the push goes on and the findings are reported; with `--licence-stops` they hold it like the others |
| the check cannot run (no pattern list, no `cidx`, a configuration error, a report that does not fit, no answer within 15 minutes, a repository that declares `"lfs": "payload"`, whose payloads nothing reads) | nothing is created or pushed; the next flush tries again |
| a `diverged.json` record with a word this version does not know (after a rollback) | the repository is held, reason unknown, until a person removes the record |
| accept entries that match nothing | reported, never a reason to hold |

A judged finding is accepted by an entry in the repository's `.leak-allow` (see `cidx`); an entry that was added is a new commit, so the repository is read again. A newer `cidx` alone does not lift a hold.

Every outcome with a finding, and every check that cannot run, is one event (`cevt`, the event envelope of the letter `chqe`): kind `gate.publish_check`, source `cfrg`, subject the repository, data `repository`, `stopped`, and either the number of findings per part (`private`, `secrets`, `licence`, `stale_allow`, and `report_only` if there are findings of kinds that are listed and never hold) or `error`. No path, ref name or value is in it. A dry run reads and reports but writes no event and holds nothing. Who is alerted belongs to the deployment.

| Option of `cfrg gate` | Variable | Meaning |
|---|---|---|
| `--patterns FILE` | `CFRG_PATTERNS` | the private values with their kinds and exceptions (what `cidx check --patterns` reads); without it nothing public goes out |
| `--check-program PROGRAM` | `CFRG_CHECK_PROGRAM` | the `cidx` program (default: `cidx` on `PATH`) |
| `--licence-stops` | `CFRG_LICENCE_STOPS` | licence findings hold a push |
| `--events-file FILE` | `CFRG_EVENTS_FILE` | the events file (default: `events.jsonl` in the state directory) |

The check covers content, not the description a new destination gets from the gate configuration.

## Deliberate differences from the former scripts

| What | Former script | Now |
|---|---|---|
| `cidg-hook`: the gate configuration cannot be read or is not valid JSON | `jq` failed, the key came out empty and every push was answered "not listed", exit 0 (a broken gate passed silently) | one line on stderr naming the file, exit 1, nothing is done |

One program, `cidg` (tag `v<version>`, the workspace's version), releases all three binaries, `cidg-hook`, `cidg-flag-probe` and `cidg-render`, as static Linux x86_64 artifacts under their own names in a forge release of this repository.

CI is declared once, in `.ci/ccid.toml`; the adapters are rendered by `ccid render`.

## Copies on GitHub

Without `--execute` the same command is a preview: one line for every copy it would create (public or private), rename or
make public, one for each listed repository it would leave alone and why, and a line of totals. It decides with the code
the executing run decides with and writes nothing. It asks GitHub for the lists of the organisations (one request for
each 100 repositories) and two for each due rename; under the kill switch, during a wait GitHub asked for and without the
credential it asks GitHub nothing and uses the lists a fill has read.

An executing fill (`gate flush --create --execute`) lists every organisation that has a listed repository and keeps the
list in `copies.json` of the state directory. From it:

- a listed repository with no copy is queued without a push, as many as today's creation budgets allow;
- a private copy of a public repository is made public, when the forge has every ref the copy holds and the exchange
  check, reading everything, passes (it counts as a push);
- `gate status` says under `copies` which repositories have a copy, which only one under an old name, which none, which
  failed and why, and which are in an organisation that could not be listed.

Nothing is created under a name that a rename is still to give. A creation that fails is recorded in `failed.json`, the
fill goes on, and the repository is tried again after everything else. One flush renames as many repositories as the
creation gap (`create_min_gap_secs`) allows, which with a gap is one.

A fill also writes the description of a copy, and its homepage and topics if the configuration names them, where they
differ from what GitHub lists: one write per repository and run, counted with the creations. These writes are recorded in
`settings.jsonl`, not in `ledger.jsonl`, so that a gate of an earlier version can take the state directory over (it does
not count them). Words GitHub refuses (HTTP 400 or 422) are not sent again until the configured words change; the preview
and `gate status` (`settings_refused`) name them.

An entry with `"held": true` is one the primary holds: the gate creates, pushes, publishes, renames, deletes and sets
nothing there and enables or dispatches no Actions. The preview, the flush and `gate status` (`held`) name it, and what is
queued stays queued.
