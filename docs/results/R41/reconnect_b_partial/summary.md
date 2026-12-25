# R41.3-B Partial Receive Data (12 reps)

Total 12, PASS 12, FAIL 0, INVALID 0, HARNESS_ERROR 0

## Partial receive measurement (fix)
- client partial (bytes delivered to client before kill) and target partial (bytes echoed by target)
- authoritative = target-side receiver bytes (0<bytes<size), not the old 0
- prefix integrity: structural (single echo tunnel); reconnect uses DIFFERENT payload with full SHA match

## Per-rep

| Rep | Planned | Target partial | Client partial | Midway | Recv | DataSep | End reason |
|-----|---------|----------------|----------------|--------|------|---------|-----------|
| 1 | 67108864 | 766080 | 344064 | True | 67108864 | True | front_killed_mid_transfer |
| 2 | 67108864 | 262144 | 0 | True | 67108864 | True | front_killed_mid_transfer |
| 3 | 67108864 | 352256 | 40960 | True | 67108864 | True | front_killed_mid_transfer |
| 4 | 67108864 | 262144 | 8192 | True | 67108864 | True | front_killed_mid_transfer |
| 5 | 67108864 | 655360 | 40960 | True | 67108864 | True | front_killed_mid_transfer |
| 6 | 67108864 | 262144 | 0 | True | 67108864 | True | front_killed_mid_transfer |
| 7 | 67108864 | 1765504 | 1048576 | True | 67108864 | True | front_killed_mid_transfer |
| 8 | 67108864 | 1421440 | 778240 | True | 67108864 | True | front_killed_mid_transfer |
| 9 | 67108864 | 1077376 | 532480 | True | 67108864 | True | front_killed_mid_transfer |
| 10 | 67108864 | 1671936 | 786432 | True | 67108864 | True | front_killed_mid_transfer |
| 11 | 67108864 | 262144 | 0 | True | 67108864 | True | front_killed_mid_transfer |
| 12 | 67108864 | 857984 | 598016 | True | 67108864 | True | front_killed_mid_transfer |