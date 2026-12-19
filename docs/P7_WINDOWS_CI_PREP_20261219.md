# P7 — Windows native CI preparation (2026-12-19, draft/unverified)

Status: preparation only. Windows host-runner access and real Windows
execution are **not verified** in this environment. This document and the
workflow draft must not be reported as a green CI result until the workflow
runs on a Windows runner and the evidence is recorded.

## Separation required by P7

Every result must state one of:

- `BUILD_ONLY`: the Windows target compiled, but runtime/real comms not run
  (or blocked).
- `REAL_COMMS`: the Windows-native client/server performed real loopback or
  isolated comms with the observed results.
- `BLOCKED`: a specific blocker (runner access, missing target/toolchain,
  platform-specific API) with the reason.

Do not conflate build success with real comms, and do not use admin rights as
a substitute for a standard non-admin runtime test.

## Planned native targets/tools

- Windows host runner (`windows-latest`), x86_64-pc-windows-msvc, stable Rust.
- Build (release): root `sstp-usernet`, `sstp-client` (client workspace),
  `wstp-e0` (`--features client-bin,engineio-client`).
- The product v0.1 targets Linux (native/Docker/rootless Podman/Kubernetes);
  Windows native is a CI/interop verification path. If the SSTP server uses
  Unix-only APIs, record that as a platform constraint and use the WSTP
  native pair for REAL_COMMS, with the SSTP server BUILD_ONLY/blocked reason
  explicit.

## Real-comms scenarios (when a runner is available)

1. WSTP native client ↔ WSTP native server over loopback (WS and WSS where
   TLS is available), SOCKS5/HTTP CONNECT, parallel, small/large, integrity.
2. SSTP native client ↔ SSTP server if the server runs on Windows: connect,
   IP assignment, internal/external TCP/UDP, wrong-password rejection,
   disconnect/reconnect, process/port cleanup.
3. Proxy mode: verify no OS route/DNS changes; explicit front only.
4. Cert rejection (untrusted/name mismatch) and auth failure fail closed.

## Workflow draft (`.github/workflows/windows-native.yml`)

- Job `build` (windows-latest, MSVC): install toolchain/target, `cargo build
  --release` for the root bins and the client workspace bins, build
  `wstp-e0` with the client features, upload artifacts, and emit
  BUILD_ONLY if any build step is unavailable.
- Job `real-comms` (separate, `needs: build`): run the native WSTP pair on
  loopback for real comms; attempt the SSTP pair only if the server runs on
  Windows. Record REAL_COMMS vs BUILD_ONLY vs BLOCKED per scenario. Do not
  weaken auth/ACL/Crypto Binding; no OS route/DNS/FW changes; cleanup
  processes/ports in a trap.
- The workflow must not use `--privileged`-style or host-network assumptions;
  Windows runner isolation is the default.

## Constraints

No master integration/tags/Release/production, no real customers/third-party
devices, no auth/ACL/Crypto Binding weakening, no new unsafe/upstream forks,
no host route/DNS/FW changes, preserve Maildir/mail/old soak/evidence, and
do not report unverified Windows execution as passed.
## R21 (2026-12-19) — CI status and workflow correction

- Run 50428492485 (commit db2c363) failed in the single combined build step:
  `sstp-usernet` (lib) did not compile on Windows due to Unix-only APIs
  (`std::os::unix`, `tokio::signal::unix`, `tokio::net::UnixStream`,
  `DirBuilder/OpenOptionsExt::mode`), so the WSTP build/upload and
  real-comms were skipped. Root server is Linux-native; this is a platform
  constraint, not a client defect.
- Workflow rewritten (`windows-native.yml`): independent
  `build-sstp-client`, `build-wstp-client`, `build-root-server`
  (BUILD_ONLY with explicit reason/exit 0, does not block), and
  `real-comms` (needs WSTP build only, not continue-on-error). Every cargo
  call checks `$LASTEXITCODE`; missing `.exe` artifacts are errors; workspace
  targets verified (`client/target/release/*.exe`, root `target/release/*.exe`).
  REAL_COMMS reuses `tests/windows_transport_matrix.sh` and the
  windows-client.yml checks (unit/client-only/key mgmt); SSTP server is
  BUILD_ONLY (Unix-only) and not claimed as REAL_COMMS. Cleanup is owned by
  the test scripts (their PIDs), not broad workflow kills.
- Re-run triggered on the corrected workflow; results/logs to be recorded per
  R21.10 (fix/rerun/logs until resolved). R23: product binaries unchanged by
  this CI/test work, so the R19 manifest remains valid; any product rebuild
  issues a new manifest.

## R21 verification (2026-12-19, after c3ef6fd / 9924026)

- Run 50431306909 (c3ef6fd): all jobs **success** — `build-sstp-client`,
  `build-wstp-client`, `build-root-server` (BUILD_ONLY path recorded, exit 0),
  `real-comms` (success). The previously failing `build-sstp-client`
  (Unix-only APIs in the root lib) now builds on Windows because those APIs
  are cfg-gated; `pap_saslauthd` is rejected on non-unix at config load and
  the saslauthd transport fails closed.
- Run 50431890110 (9924026, adds `wstp --queue-capacity`): also success.
- real-comms job 155608572236 log: fixed `Copy-Item -Path ... -Destination
  work`; `tests/windows_transport_matrix.sh` ran to
  `TRANSPORT_MATRIX_FAIL=0` (negative inner/outer-CA/default-CA rejection
  PASS, ws/wss/polling/HTTPS-polling/HTTP CONNECT exercised); SSTP server
  step records `RESULT=BUILD_ONLY` (Unix-only) and the summary explicitly
  states no SSTP REAL_COMMS is claimed on Windows. No `continue-on-error`
  masks REAL_COMMS; cleanup is owned by the matrix/test PIDs.
- Runs 50434030064 (efa2f78) and 50434352203 (ad7ec35, includes the R22
  harness/default-queue source changes) also completed **success** with all
  jobs including `real-comms`; the workflow content is the c3ef6fd version.
  R21.10 (fix/rerun/logs) is satisfied for the Windows native
  build/real-comms path. SSTP server
  REAL_COMMS on Windows remains BLOCKED by the Linux-native Unix API
  constraint (documented, not faked).
