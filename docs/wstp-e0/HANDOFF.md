# WSTP Experimental — HANDOFF (2026-12-15)

Branch: `experimental/wstp` (base master `64b7a0d`). Independent crate
`wstp/` only; SSTP product code untouched. No merge/release/deploy.

## Latest HEADs

| Item | Value |
|---|---|
| WSTP branch HEAD | `8995474` (+ this HANDOFF commit) |
| SSTP feature HEAD | `4436a16` (frozen; see SSTP HANDOFF) |
| master | `64b7a0d` |
| WSTP CI (latest full PASS) | run `49477775116` at `c4ce6ee` (code-identical successor of `5911f2f`; `49455766280` was the `5911f2f` run) (E0+E1+E2+E3 steps incl. users-e2e, musl, PT_INTERP check, fuzz-smoke) |
| musl binary SHA-256 | `411871ac09c51e20ee22d84ee9694d27c33c3dc300a86c8f8414ea24470d0de6` (8.0 MiB, static-pie, no PT_INTERP/DT_NEEDED at build time; CI re-verifies) |

## Phase status (E0–E6)

| Phase | State | Evidence |
|---|---|---|
| E0 上流技術成立性 | PASS (formal, with limitations in `E0_ADDENDUM.md`) | RPK/US/Polling/musl/OCI/proxy/interop/capture/audit |
| E1 最小TCP中継 | PASS (PoC) | SOCKS5 loopback, 1 flow = 1 session, ACL, half-close; hardening B1 applied (caps, timeouts, RAII permits, FD-leak fix) |
| E2 ユーザー管理 | PASS (independent crate) | users.toml, multi-user/key, revoke/disable/degrant termination, hot reload, per-user limits (`E2_REPORT.md`) |
| E3 HTTP CONNECT・プロキシ | PARTIAL | Local HTTP CONNECT front PASS; env-proxy (CONNECT/absolute-form/auth) PASS; **explicit proxy URL API: BLOCKED upstream** (raw engineio builder has no public proxy setter); reverse-proxy (Caddy) interop NOT RUN (`E3_REPORT.md`) |
| E4 Long Polling統合 | PARTIAL | Polling relay PASS (E0/E1/E2E); proxy-buffering/retry edge cases NOT RUN |
| E5 UDP中継 | PASS (PoC) | SOCKS5 UDP ASSOCIATE framed over inner TLS, per-flow ACL sockets, bounded queues, control-close cleanup (`tests/udp_relay.rs`); HOL note in E5 spec §13 applies; formal completion is separate |
| E6 性能・堅牢化 | PARTIAL | wstp-soak.sh 180s: 4972 cycles ok, FD stable at 7 after leak fix, RSS 18.4→19.6 MB. Fuzzing/perf comparison NOT RUN |

## Test IDs

T01–T42 are SSTP v0.1 tests — see SSTP `docs/HANDOFF.md` /
`docs/TEST_MATRIX.md` (current: T36/T37/T43 PASS, T42/T45 PARTIAL,
T44 BLOCKED). WSTP-specific:

| ID | State | Evidence |
|---|---|---|
| T43 Engine.IO採用判定・記録 | PASS | `E0_REPORT.md`, `E0_ADDENDUM.md`, `LICENSES.md`, `SBOM.json`, `NOTICE` |
| T44 WS/Polling両方でRPK | PASS | `tests/engineio_rpk.rs`, `tests/outer_tls.rs` (wss) |
| T45 分割・結合・キュー飽和 | PASS | `tests/adapter_rpk.rs` (split/coalesce, oversized, empty-not-EOF), bounded queues, backpressure/close-on-full documented |
| T46 1フロー1セッション・終了処理・回収 | PASS | `tests/socks5_relay.rs` (echo, half-close, abrupt-drop reclaim), FD-leak fix + soak FD-stable |
| T47 明示搬送選択・プロキシ経路維持 | PARTIAL | Explicit transport selection in client; env proxy works; **explicit proxy API BLOCKED upstream**; deny → no fallback verified; proxy-required gate implemented |
| T48 musl静的・非特権OCI実通信 | PASS | musl build (no PT_INTERP/DT_NEEDED in CI), `tests/oci-wstp.sh` (both containers, bulk SHA match) |
| T49 上流無改変の根拠 | PASS | No upstream patches; rust_engineio rejection + repro test recorded (`tests/rust_engineio_repro.rs`), upstream posting awaits approval |
| T50 公式仕様・既存実装相互運用、Polling負荷 | PARTIAL | python-engineio interop PASS (ws+polling binary); Polling load/overhead measurement NOT RUN |
| T51 外側TLSなしws/httpで内側RPK＋中継 | PASS | E0/E1/E2E over ws:// and http:// polling without outer certs/443 |
| T52 暗号化境界・平文非露出・検証失敗時拒否 | PASS | TCP tap capture (marker absent both directions); negative tests (wrong pin/signature/TLS1.2/anonymous) |

## Performance snapshot (2026-12-15, loopback, this host)

- WSTP WS relay: 64 MiB in ~0.41 s (≈156 MiB/s); Polling: ~0.69 s (≈93 MiB/s)
  (curl through SOCKS5, python http.server source — system-level numbers, not guarantees).
- Outer-TLS routes (musl release, same rig): WSS ~0.49–0.65 s (≈100–130 MiB/s);
  HTTPS polling ~1.34–1.43 s (≈45 MiB/s). Debug-build numbers were ~3–4x slower.
- musl SHA-256 at current code: `e5f470815496abf3920a2c19e85607697eac0df55d6013c4888a06dc432d0c0f`.
- Single-process soak (`tests/wstp-soak.sh`): 180 s validation 4972 cycles ok,
  FD constant at 7 after the transport-close fix (was leaking 1 FD/session).
  **3600 s soak PASS** (musl binary): 50459 cycles ok, 5045 denied attempts,
  0 retries/failures, RSS 7744–8040 kB, FD 7–9, wall 3600 s.
  Evidence: /home/makoto/sstp-evidence-archive/wstp-soak-3600s-0882c7c/ (and fd-fix dir for the 180 s runs).
  Re-run on the post-keymgmt/UDP musl binary (SHA `e5f47081…`): 50197 cycles ok,
  5019 denied, 0 retries/failures, RSS 7936–8156 kB, FD constant 7, wall 3600 s.
  Evidence: /home/makoto/sstp-evidence-archive/wstp-soak3600-latest-e5f47081/.
- fuzz-smoke tests pass (adapter random, read_connect random, HTTP CONNECT garbage resilience).

## Resume commands (exact)

```bash
git fetch origin
git -C /home/makoto/sstp-wstp checkout experimental/wstp   # 81911d0+
cd /home/makoto/sstp-wstp/wstp
export PATH="$HOME/.cargo/bin:$PATH"
cargo fmt --all -- --check
cargo clippy --all-targets --features engineio-client -- -D warnings
cargo test --features engineio-client
cargo build --release --target x86_64-unknown-linux-musl --features engineio-client --bin wstp-e0
bash tests/oci-wstp.sh        # needs podman; musl bin above
bash tests/users-e2e.sh       # needs debug bin: cargo build --features engineio-client
bash tests/wstp-soak.sh 300   # single-process churn soak
# rust_engineio repro (needs OpenSSL headers, glibc only):
OPENSSL_DIR=<libssl-dev prefix> cargo test --features rust-engineio-repro --test rust_engineio_repro
```

## BLOCKED / NOT RUN (do not upgrade)

- Explicit upstream proxy configuration API (raw engineio builder is env-only) — BLOCKED upstream, see `E3_REPORT.md`.
- Caddy/reverse-proxy interop — NOT RUN.
- Polling performance/load measurement, fuzzing — NOT RUN.
- Bad-signature wire test via forged peer — PARTIAL (mismatched-keypair handshake test covers verification failure path).
- TLS ticket observation on the wire — NOT RUN (config-level verification only).
- E5 UDP — NOT RUN (deferred by instruction).
- Upstream issue/PR for rust_engineio WS binary splitting — prepared as repro test + analysis, posting awaits approval.
- SSTP: Windows real client (T44 BLOCKED), physical VTEP — BLOCKED (no equipment). Real Kubernetes is excluded from required completion conditions (2026-12-15 policy); Docker/rootless-Podman OCI on rd.aristowork.com is the criterion (access provisioning pending), K8s-specific behaviour NOT RUN. Independent iperf3 via sstpc on that host is planned. See SSTP HANDOFF.
