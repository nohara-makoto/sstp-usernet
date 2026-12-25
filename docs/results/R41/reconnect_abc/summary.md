# R41.3-A/B + R41.4 Results (36 reps)

Total: 36, PASS: 36, FAIL: 0, INVALID: 0, HARNESS_ERROR: 0

## Breakdown

- R41.3-A: 12 PASS
- R41.3-B: 12 PASS
- R41.4: 12 PASS

## R41.3-A: full transfer -> front kill/restart -> new full transfer (12)
## R41.3-B: transfer in progress -> front kill mid-transfer -> new full transfer with DIFFERENT payload, data separation (12)
## R41.4: target mid-transfer pause (pause_after=1MiB, pause=3s) -> resume -> full transfer + SHA match (12)

## FD measurement
- fd_count_detail distinguishes process_exited/procfs_fail/permission/pid_invalid
- front/server FD captured before/after (not None)