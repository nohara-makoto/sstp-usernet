# R41.3 Reconnect Test Results

Total: 12
PASS: 12
FAIL: 0
INVALID: 0
HARNESS_ERROR: 0

## Per-rep results

| Rep | Status | First recv | Reconnect recv | Server alive |
|-----|--------|-----------|---------------|--------------|
| 1 | PASS | 67108864 | 67108864 | True |
| 2 | PASS | 67108864 | 67108864 | True |
| 3 | PASS | 67108864 | 67108864 | True |
| 4 | PASS | 67108864 | 67108864 | True |
| 5 | PASS | 67108864 | 67108864 | True |
| 6 | PASS | 67108864 | 67108864 | True |
| 7 | PASS | 67108864 | 67108864 | True |
| 8 | PASS | 67108864 | 67108864 | True |
| 9 | PASS | 67108864 | 67108864 | True |
| 10 | PASS | 67108864 | 67108864 | True |
| 11 | PASS | 67108864 | 67108864 | True |
| 12 | PASS | 67108864 | 67108864 | True |

## Notes
- Front proxy is one-shot (exits after connection); restarted for reconnect
- Server survives front kill and new front establishes new session
- Full 67108864 bytes transferred with SHA-256 match on reconnect
- FD capture: front2 exits after connection, so FD=None (harness limitation)