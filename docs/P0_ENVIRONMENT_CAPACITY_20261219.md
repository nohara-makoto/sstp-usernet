# P0 — environment/capacity management (2026-12-19)

## Mount verification (`findmnt -T`)

- `/tmp` and `/tmp/opencode`: **same tmpfs** (3.9 G total, 1.2 G used, 2.8 G
  avail / ~31% at start). `/tmp/opencode` is not a separate mount, so it is
  not used for large artifacts.
- `/home`: `/dev/sdb1` ext4, 294.2 G total, 68.7 G used, 210.5 G avail
  (~25%).
- `/home/makoto/build/tmp`: on `/home`, 12 M used (old `sstp-acl-*` dirs;
  retained as unknown/possibly evidence, not deleted).
- `/home/makoto/build/sstp-usernet/target`: 32 G existing normal-dev target.
- `/home/makoto/build/env.sh`: sets `TMPDIR=/home/makoto/build/tmp`; recommends
  `CARGO_TARGET_DIR=/home/makoto/build/sstp-usernet/target` for normal dev.
  Formal/Soak/frozen worktrees keep separate targets.

## Harness changes

- `client/qa_suite.sh`:
  - `umask 077`; `TMPDIR` default `/home/makoto/build/tmp`;
    `CARGO_TARGET_DIR` default `/home/makoto/build/sstp-usernet/target`;
    `mktemp -d "$TMPDIR/sstp-qa.XXXXXX"` (0700 run dir).
  - `capacity_preflight`: estimates payload+output bytes (+20% headroom) and
    peak parallel batch; `/tmp` ≥70% warn / ≥85% stop new temp generation;
    `/home` <50 G warn / <30 G stop; TMPDIR avail < required stops before
    starting. Called for `basic` and `matrix`.
  - Echo body spool now under `$TMP/spool` (not `/tmp`).
  - Each cell's payload/output is removed after verification **even with
    KEEP=1**; KEEP retains only TSV/SHA/err/logs (small). `batches`/TSV include
    expected/actual hashes and request IDs.
- `client/qa_memory_staged.sh`:
  - Same TMPDIR/target defaults, `umask 077`, `WORK` under TMPDIR (0700),
    binary existence and capacity preflight, per-batch `make_payload`, and
    `rm -f out.<tag>.* payload.bin` after each batch. Keeps
    `stages.tsv`/`batches.txt`/logs (small); batches record the payload SHA256.
- `tests/feature-soak.sh`: log default → `/home/makoto/build/tmp/feature-soak`.
- `tests/oci/run-all.sh`: results default →
  `/home/makoto/build/tmp/sstp-oci-results/<ts>`.
- `deploy/oci_test.sh` (embedded doc script): temp Dockerfile/binary/context →
  `${TMPDIR:-/home/makoto/build/tmp}/...`.
- `wstp/tests/nginx-interop.sh`: `NGINX_ROOT` default
  `/home/makoto/build/tmp/nginx` (override for an existing `/tmp/nginx`).
- `tests/soak-local.sh`: already disk-backed by design; old soak protected and
  not changed (driver log is small).

## /tmp direct-usage audit (before → after)

| File | Before | After |
|---|---|---|
| `client/qa_suite.sh` | `mktemp ${TMPDIR:-/tmp}`, echo spool `/tmp`, KEEP retained payloads, old target paths | `$TMPDIR` (build tmp), spool under `$TMP/spool`, payloads always collected, P0 targets |
| `client/qa_memory_staged.sh` | `WORK /tmp/opencode/p4`, old `/tmp/opencode/unified/target` and `client/target` paths, retained outs/payload | `$TMPDIR/p4`, P0 target defaults, per-batch cleanup, capacity/binary checks |
| `tests/feature-soak.sh` | log `/tmp/opencode/feature-soak` | `/home/makoto/build/tmp/feature-soak` |
| `tests/oci/run-all.sh` | results `/tmp/opencode/sstp-oci-results` | `/home/makoto/build/tmp/sstp-oci-results` |
| `deploy/oci_test.sh` (embedded) | Dockerfile/binary/context `/tmp/opencode` | `${TMPDIR:-/home/makoto/build/tmp}` |
| `wstp/tests/nginx-interop.sh` | `/tmp/nginx` module tree | `NGINX_ROOT` default `/home/makoto/build/tmp/nginx` |
| `tests/soak-local.sh` | disk-backed by design; small driver log | unchanged (old soak protected) |
| `wstp/*.sh` | no `/tmp` direct | unchanged (audited) |

## Protection / cleanup

- Maildir/mail/old soak/evidence were not touched. Old `/tmp/opencode/p4.*`
  and `/tmp/sstp-qa.*` are disposable QA temp (results recorded) and may be
  removed after confirming no running processes; old `sstp-acl-*` dirs in
  `/home/makoto/build/tmp` are retained (unknown/possibly evidence).
- `/tmp/opencode/unified/target` and `client/target` are regenerable build
  outputs. Migrate builds to `/home/makoto/build/{sstp-usernet,unified}/target`
  and verify no running processes/evidence references before removing `/tmp`
  targets.
- No master integration/tags/Release/production/real customers, no force push,
  no host route/DNS/FW changes, no unsafe/upstream forks, no new 24 h soak.

## Verification

- `bash -n` passes for both QA scripts and the patched test/interop scripts.
- Capacity preflight dry run with a small matrix; small smoke with
  `TMPDIR=/home/makoto/build/tmp`, `MATRIX_OUT` under the build area; verify
  the CAPACITY line, TSV/SHA/echo log retention, and that payload/out are
  gone after cells (including KEEP=1).
- Build policy: U-CLIENT QA uses
  `/home/makoto/build/sstp-usernet/target`; unified uses
  `/home/makoto/build/unified/target` (to be built). No concurrent heavy
  builds/tests; normal dev may use `env.sh` settings (`CARGO_INCREMENTAL=0`,
  dev/test debug=0), formal/Soak keep their own targets.