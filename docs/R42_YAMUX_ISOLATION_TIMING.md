# R42 Yamux isolation — timing correlation note (2026-12-26)

## Scope
Investigation of `docs/results/R42/yamux/iso7_*`, `iso9_*`, `iso10_*` per review 8088238748.
No product code change. Cause layer not pinpointed; status remains FAIL/BLOCKED.

## Run-start wall-clock spread (per-connection, relative to run_start)

Measured from `run_start.wall_us` in each `iso{N}_{i}.json` (NDJSON). Values are raw recorded wall_us.

| run | conn0 wall_us | conn1 | conn2 | conn3 | spread (ms) |
|---|---|---|---|---|---|
| iso7 (polling+yamux) | 1798265069102797.2 | 1798265069094558.0 | 1798265069104559.5 | 1798265069094558.0 | 10.002 |
| iso9 (polling+yamux) | 1798265376674467.0 | 1798265376674134.2 | 1798265376673854.0 | 1798265376671357.2 | 3.110 |
| iso10 (ws+yamux) | 1798265495525523.5 | 1798265495524937.8 | 1798265495520254.0 | 1798265495521287.2 | 5.269 |

Note: iso7 spread is ~10 ms, not ~5 ms. The earlier "all four connections within ~5 ms" wording does not match the recorded iso7 values; iso9 (3.1 ms) and iso10 (5.3 ms) are closer to but still not uniformly within 5 ms.

## Per-connection completion (terminal events)

| run | conn | sender_end | receiver_end | bytes | SHA match | eof (peer_close) | note |
|---|---|---|---|---|---|---|---|
| iso7 | 0 | none (stalled) | none | partial (send ~28 MiB, recv ~22 MiB) | n/a | n/a | loop_tick only, no terminal event |
| iso7 | 1 | 4088.1 ms | 4630.7 ms | 67108864 | true | false | completed |
| iso7 | 2 | 4238.6 ms | 4787.1 ms | 67108864 | true | false | completed |
| iso7 | 3 | none (stalled) | none | partial | n/a | n/a | 2032 loop_ticks, no terminal event |
| iso9 | 0 | none (stalled) | none | partial | n/a | n/a | no terminal event |
| iso9 | 1 | none (stalled) | none | partial | n/a | n/a | no terminal event |
| iso9 | 2 | 4033.6 ms | 4414.4 ms | 67108864 | true | false | completed |
| iso9 | 3 | 4225.1 ms | 4629.1 ms | 67108864 | true | false | completed |
| iso10 | 0 | none (stalled) | none | partial (~13 MiB send, ~4 MiB recv) | n/a | n/a | early stall |
| iso10 | 1 | 426.6 ms | 503.2 ms | 67108864 | true | false | completed in <1s |
| iso10 | 2 | none (stalled) | none | partial | n/a | n/a | early stall |
| iso10 | 3 | none (stalled) | none | partial | n/a | n/a | early stall |

`full_write_eof` ok=True where completed; `full_eof_timeout` occurred (echo server does not close). All completed runs reported match:true.

## Timing interpretation

- The nominal "kill conn0 at 2s" schedule is consistent with the coordinator wall clock for the connections that started together.
- However, in iso10, conn1 completed in ~0.5s, i.e. before the nominal 2s kill. Its failure cannot be attributed solely to a kill at 2s; shared-state/teardown or another trigger is possible.
- For stalled connections, no kill timestamp is recorded in the evidence, so kill causation cannot be confirmed from these logs alone.
- Conclusion wording (corrected): at least non-target completion within the deadline could not be confirmed for the stalled connections. Cause remains undetermined.

## Conclusion
- Phenomenon reproduced in evidence (iso7/iso9/iso10): at least one in-flight CONNECT stalls or resets when another is killed; victim varies and includes connections that completed early (iso10 conn1) and connections that never reached a terminal event.
- Cause layer (front yamux teardown vs server relay-yamux vs yamux connection state) is NOT pinpointed by timing alone. No minimal product fix applied.
- Status remains FAIL/BLOCKED. R43 large-scale repetition stays postponed until a controlled small-scale fixture isolates the layer and a regression test exists.
- No external targets tested; no host/network/sysctl changes made.
