# Release candidate notes (integration branch, not a release)

Status: **candidate for review — no release/tag/deployment has been made.**

## Artifacts (reference builds, this host)

| Artifact | SHA-256 | Notes |
|---|---|---|
| Linux x86_64 musl static `sstp-usernet` (integrated) | `af7083ba4ea9f85643683cf49bd2f4a66963a8bad228845156bb72a63c42618c` | Bit-reproducible: clean-copy rebuild in a different directory produced the identical SHA. PT_INTERP/DT_NEEDED absent. |
| Linux x86_64 musl static `wstp-e0` (standalone) | `e5f470815496abf3920a2c19e85607697eac0df55d6013c4888a06dc432d0c0f` | Standalone WSTP binary (experimental branch). |
| Windows x64 `wstp-e0.exe` | CI artifact `wstp-client-windows-x64` (run 49497576864) | Native MSVC build; SHA recorded in that run's artifact. |

## Verification summary

- Main CI (integration HEAD code): all 7 jobs PASS incl. host+musl
  full regression (incl. 30-min idle test), fault-injection, clippy.
- Feature-check: real saslauthd + real kernel VXLAN + both short soaks PASS.
- Durability soaks: see `docs/INTEGRATION_HANDOFF.md` (integrated
  3600 s attempt 2 PASS on SHA `af7083ba…`; 6 h soak result recorded
  there when complete).
- Dependency audit: `cargo audit --deny warnings` rc=0
  (serde yanked 1.0.229 bumped to 1.0.230).
- SBOM: `docs/INTEGRATION_SBOM.json` (283 components, unified lock).
  License categories: see `docs/wstp-e0/LICENSES.md` (counts there
  predate integration; the SBOM is authoritative for the integrated
  lock). No GPL/AGPL packages in the resolved graph.

## Known limitations (do not publish as supported)

- Real Kubernetes: NOT RUN (excluded from required conditions by
  2026-12-15 policy; manifest is an unproven example).
- HAProxy: verified locally (Debian package present on test host);
  explicit upstream-proxy configuration: BLOCKED upstream (env-only).
- Windows SSTP real client, physical VTEP, independent iperf3 on
  WAN: NOT RUN/BLOCKED (no equipment; sstpc on the test host is
  blocked by `/dev/ppp` permissions).
- Linux TUN client mode: PoC only (glibc, TCP), not in the
  integrated binary.
- Super Crazy mode exists for isolated manual PAP testing only
  (debug build + loopback + explicit flag + banner); production use
  is prohibited by design.

## Install sketch (Linux server)

```bash
# from a release directory containing the static binary + examples:
./sstp-usernet init                      # interactive first setup
./sstp-usernet check-config --config config/config.toml
podman run --rm -it --cap-drop=ALL --security-opt=no-new-privileges \
    --read-only -v "$PWD/config:/config:ro" \
    -p 127.0.0.1:8443:8443 localhost/sstp-usernet:integrated \
    serve --config /config/config.toml
```

See `docs/INTEGRATION_HANDOFF.md` for modes, evidence locations and
resume commands, and `docs/maintenance-sidecar/README.md` for the
WSTP sidecar deployment shapes.

## 2026-12-16 updates

- CI at `390bdb3`: main `49788140152` 7/7 PASS; feature-check `49788144588` 5/5 PASS.
- Windows transport matrix PASS: run `49785775997` (duplicate
  `49785775591` also success) at `5ae5120`, both jobs success,
  `TRANSPORT_MATRIX_FAIL=0`; covers ws/wss/polling/HTTPS polling/HTTP
  CONNECT/UDP ASSOCIATE/negative inner/outer/default CA/after-negatives/
  cleanup. Evidence:
  `/home/makoto/sstp-evidence-archive/20261216-windows-matrix/`.
  This is the WSTP client/harness matrix, not the Windows standard SSTP
  real-client test.
- Client-only `wstp-client`: Linux musl SHA `8da1cb7c…`, Windows
  artifact `87bbcb17…`; gated `client-bin` feature/bin, rejects
  `serve`; integrated binary unchanged at `af7083ba…`.
- Research TUN PoC musl TCP+UDP PASS: `research/tun-udp` a2d899b,
  `tun_poc` `0a8de67c…`, WSTP `wstp-e0` `7616030d…`,
  `TUN_UDP_POC_OK`; server unprivileged/client NET_ADMIN only;
  cleanup/licences documented. Not in the integrated binary.
- Build reproducibility: local default/`--bin` builds at 75e5cbc =
  `af7083ba…`; CI artifact `de4e36f7…` is a distinct environment build
  (path remap alone insufficient: 828ff59b/ef87402c). Do not transfer
  soak evidence between them.
- Updated limitations: Windows standard SSTP real client NOT RUN;
  real saslauthd/VXLAN single-process 24 h soak NOT RUN (short
  feature-check soaks PASS); 4096 global-flow real-traffic test NOT
  RUN (unit/expiry/per-session 128 PASS); 24 h integrated soak
  RUNNING/partial with `af7083ba…` (26109/2610, fail=0, RSS ~7992 kB,
  FD 11, threads 9 at 20:36 JST; started 19:25 JST, frozen worktree);
  direct WAN BLOCKED; K8s excluded/not run.
- Super Crazy: banner/PAP tests pass; release rejects
  `pap_debug_plaintext` without the debug feature; normal mode
  unaffected. Distribution scan: no private-key blocks/real NT hashes
  in tracked files or the integrated binary; the public `clientPass`
  test vector is the only credential-like string; SBOM/audit valid.
  Master merge/tag/release/deployment not performed. TUN UDP is on
  `research/tun-udp`, separate. See
  `docs/RELEASE_ADDENDUM_20261216.md` for full evidence.

## 2026-12-21 (R40) — ローカル配布候補（公開なし）

- WSTP experimental リリースバイナリ（host, engineio-client+relay-credits）:
  `target/release/wstp-e0`（8.7MB）
  sha256 `d84482f06760f5e1e9c408b6eaa70954fd3ff6b4354c61748278d87fb78097bd`
- 状態: Credit Relay は GO（非対称 Window 修正・R33 suite・P8 16/16 並列・clean
  full 32MiB PASS）。P0 queue-capacity 反映・P4 build/timeout・P5 ハーネス FIXED。
- non-credit 大容量 upload/full-duplex は P1/P2 NO-GO（engineioxide 同期 on_binary
  のバックプレッシャ制約）— v0.2.0-rc1 のブロッカー。upstream async-ingestion か
  承認済み設計変更が前提。
- 正式リリース操作（tag/Release/GHCR/デプロイ）は未実施・禁止範囲。Windows EXE /
  musl 静的 / OCI 画像は P9/P12 で別途（OCI ビルド可否は環境依存、未検証）。
