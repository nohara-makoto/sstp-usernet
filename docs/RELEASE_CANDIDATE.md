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
