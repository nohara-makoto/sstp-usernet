# 24h integrated soak — INTERRUPTED record (2026-12-17)

Status: **INTERRUPTED** (planned early stop by the owner due to disk exhaustion).
This is **not** a 24h completion and **not** a sustained network-test failure verdict.
Do not aggregate this run with other results or treat it as a 24h PASS.

- Soak ID: `integrated-20261216192558`
- Worktree: `/home/makoto/sstp-soak24` @ `07bfb0d14c21fc91a2117c4440426da42be038a8` (detached)
- Binary: `/home/makoto/sstp-soak24/bin/sstp-usernet`
- Binary SHA256: `af7083ba4ea9f85643683cf49bd2f4a66963a8bad228845156bb72a63c42618c`
- Cargo.lock serde: `1.0.230`
- Start: 2026-12-16 19:25:58 JST (results directory name / harness start)
- Final log: 2026-12-17 02:57:34 JST
- Actual elapsed: `27096s` (7h31m36s) of configured `86400s` (24h) = 31.4%
- Final SUMMARY: `wstp_ok=172960 sstp_ok=17295 fail=1 real_elapsed=27096s configured=86400s`
- Last healthy cycle before the final interruption: `2026-12-17T02:57:32+09:00 cycle wstp_ok=172959 sstp_ok=17295 fail=0 rss_kb=8052 fd=11 threads=9`
- Final sampled cycle: `rss_kb=8052 fd=11 threads=9`; server lifecycle `rss_min_kb=7492 rss_max_kb=12416`; `server_exit_rc=0`; `sstp_port_free=yes wstp_port_free=yes`
- Final console.log SHA256: `e9a92fd4ddfd3f157b21c91670b07b2c9eb2f99c08e7b77de2360cab6100a41d` (16,403,060 bytes)

## What happened at the end

The final log shows the soak script's periodic check:

```
tests/product-soak-integrated.sh: 97: 3585702 強制終了  timeout 120 cargo test --locked \
  --manifest-path "$REPO/Cargo.toml" --test pap_auth pap_external_env >> "$RESULTS/client.log" 2>&1
2026-12-17T02:57:32+09:00 SSTP cycle FAILED w_ok=172960 s_ok=17295 fail=1
2026-12-17T02:57:34+09:00 server_exit_rc=0 ... SUMMARY wstp_ok=172960 sstp_ok=17295 fail=1 ...
```

`client.log` shows `pap_external_env ... FAILED` with `UnexpectedEof` / peer closed without TLS close_notify.
The periodic cargo test was killed by its 120s timeout / forced termination at 02:57:32, the SSTP cycle
was marked FAILED, and the script exited with SUMMARY at 02:57:34. The owner then stopped all dev
processes and the soak manually due to disk exhaustion.

Classification: **INTERRUPTED**. The `fail=1` is the final interrupted cycle (periodic cargo test /
forced termination), not a sustained 24h network failure. The preceding cycles were healthy (fail=0).
The soak reached 27096/86400s and was not allowed to finish.

## Evidence preserved

In `/home/makoto/sstp-soak-results/integrated-20261216192558/`:

- `console.log` (also `/home/makoto/sstp-soak24/console.log`), 16,403,060 bytes
- `evidence.log` 16,402,868 bytes (no final SUMMARY; collector would not mark a 24h PASS)
- `serve.log` 12,123,351 bytes, `http.log` 11,934,240 bytes, `client.log` 5,647,350 bytes
- `config/`, `alice.pkcs8.der`, `alice.spki.der`, `wserver.pkcs8.der`, `wserver.spki.der`,
  `init.out`, `hello.txt`, `socks.log`
- Soak worktree `bin/sstp-usernet` (SHA above), `Cargo.lock`, and the frozen worktree @ `07bfb0d`

The old soak worktree/target and results were preserved. No old soak restart is needed.

## Auto-collection

Automation `aut_27f2b1849001DabQ9BbXCruvL9` ("24h integrated soak final evidence collection",
scheduled 2026-12-17 19:35 JST) was **paused** to prevent a misleading final/24h collection from
the interrupted run. It can be resumed/changed only after the owner decides the next durability
plan. The collector's full mode would have looked for a final SUMMARY and process `880496`;
`evidence.log` has no SUMMARY and process 880496 is dead.

## Next durability test

The next comprehensive durability test is planned after integration development, with a separate
candidate/worktree/evidence set. This interrupted run is not reused as a 24h result.