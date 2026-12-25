# R41.3 Reconnect Test Results (v2: FD fix + R41.3-A/B)

Total: 24
PASS: 24
FAIL: 0
INVALID: 0
HARNESS_ERROR: 0

## Modes
- R41.3-A: full transfer, then front kill/restart, new full transfer
- R41.3-B: transfer IN PROGRESS when front killed, then new full transfer with DIFFERENT payload (data separation)

## FD measurement fix
- fd_count_detail distinguishes pid_invalid / process_exited / procfs_fail / permission_denied
- front FD captured before kill and after restart (not None)
- server FD captured after kill

## Key fixes
- Removed --direct (was bypassing SOCKS5 front; kill didn't abort)
- Fixed payload dir_b manifest (was swapping a/b metadata)
- Added front2 readiness check
- Cleaned stale timing files (fd_async3 Timing appends)

## Per-rep

| Rep | Mode | Status | Partial | Reconnect | DataSep |
|-----|------|--------|---------|-----------|---------|
| 1 | R41.3-A | PASS | - | 67108864 | - |
| 1 | R41.3-B | PASS | 0 | 67108864 | True |
| 2 | R41.3-A | PASS | - | 67108864 | - |
| 2 | R41.3-B | PASS | 0 | 67108864 | True |
| 3 | R41.3-A | PASS | - | 67108864 | - |
| 3 | R41.3-B | PASS | 0 | 67108864 | True |
| 4 | R41.3-A | PASS | - | 67108864 | - |
| 4 | R41.3-B | PASS | 0 | 67108864 | True |
| 5 | R41.3-A | PASS | - | 67108864 | - |
| 5 | R41.3-B | PASS | 0 | 67108864 | True |
| 6 | R41.3-A | PASS | - | 67108864 | - |
| 6 | R41.3-B | PASS | 0 | 67108864 | True |
| 7 | R41.3-A | PASS | - | 67108864 | - |
| 7 | R41.3-B | PASS | 0 | 67108864 | True |
| 8 | R41.3-A | PASS | - | 67108864 | - |
| 8 | R41.3-B | PASS | 0 | 67108864 | True |
| 9 | R41.3-A | PASS | - | 67108864 | - |
| 9 | R41.3-B | PASS | 0 | 67108864 | True |
| 10 | R41.3-A | PASS | - | 67108864 | - |
| 10 | R41.3-B | PASS | 0 | 67108864 | True |
| 11 | R41.3-A | PASS | - | 67108864 | - |
| 11 | R41.3-B | PASS | 0 | 67108864 | True |
| 12 | R41.3-A | PASS | - | 67108864 | - |
| 12 | R41.3-B | PASS | 0 | 67108864 | True |