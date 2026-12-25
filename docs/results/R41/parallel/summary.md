# R41.5 Parallel Connections Independence

Current architecture (approved): 1 SOCKS5 CONNECT = 1 Engine.IO session = 1 Yamux connection = 1 logical stream.
Front/Server are resident processes. Single-Yamux multi-stream = NOT APPLICABLE.

## Results (4 reps per N)

| N | reps | PASS | FAIL | INVALID | HARNESS_ERROR | all_ok |
|---|------|------|------|---------|---------------|--------|
| 2 | 4 | 4 | 0 | 0 | 0 | True |
| 4 | 4 | 4 | 0 | 0 | 0 | True |
| 8 | 4 | 4 | 0 | 0 | 0 | True |
| 16 | 4 | 4 | 0 | 0 | 0 | True |

## Total: 16 reps, PASS 16, FAIL 0

## Per-connection data separation
- Each connection used its own payload dir (p0..p15) with distinct seeds/sha256
- Each received full size with SHA match; no cross-connection mixing observed

## FD
- front/server FD captured before/after (not None); returned to baseline after close