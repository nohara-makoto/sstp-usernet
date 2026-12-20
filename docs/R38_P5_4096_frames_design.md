# P5: 4096-frame budget vs cumulative-byte limit — design analysis (R38)

## Observed constraint (R37)
credit DOWNLOAD 512MiB stopped at 268435456 (256MiB) = max_frames(4096) *
max_message(65536). max_total default 1GiB is NOT reached first. So for credit
mode, the FRAME COUNT (4096) caps total at 256MiB when frames are 64KiB.

## What the frame budget is for (intended purpose)
- Bound the number of in-flight/queued frames and the total frame accounting per
  session, to prevent unbounded frame accumulation/state in the credit/reassembly
  logic and to keep the cumulative budget finite and auditable.
- It is a COUNT limit, orthogonal to the BYTE budget (max_total) and to memory
  (window/max_frame/buffers).

## Problem with the current combination
- 4096 frames x 64KiB = 256MiB cap, reached before max_total (1GiB). Small frames
  (e.g., if Engineioxide/adapter delivers <64KiB) or high-frame-rate traffic hit
  4096 sooner in BYTES, capping long-lived/low-frequency sessions earlier than
  intended. A low-frequency long session sending many small frames could hit
  4096 frames at a modest byte total.
- max_total (bytes, 1GiB) and max_frames (count, 4096) are separate budgets; the
  effective cap is min(byte budget, frame_count x frame_size).

## Design options (report; do not unilaterally change)
1. Increase max_frames (e.g., 16384/65536) while keeping max_total and memory
   bounds — raises the frame-count cap so max_total (bytes) dominates for large
   streams, for both large-frame and small-frame traffic. Requires verifying
   frame accounting/overflow safety (u64, guarded) and that 4096 wasn't guarding
   a real resource (it appears to be an accounting cap, not memory).
2. Decouple: make max_frames configurable / derive it from max_total and max_frame
   so the frame count can't cap below the byte budget for normal streams.
3. Keep 4096 but document the 256MiB credit ceiling and require operators needing
   >256MiB credit to use non-credit or raise max_frames explicitly.

## Consistency & safety
- max_total (u64, guarded subtraction, <=2^48) and max_frames (u64) counters are
  overflow-safe; max_total <= 2^48. Raising max_frames must not bypass max_total
  (bytes still capped) or memory (window/max_frame/buffers unchanged).
- Cumulative-byte budget (max_total) and real resource limits (memory, concurrency,
  queues, frames-in-flight, rate) remain separate; the frame count is an accounting
  cap, not a memory limit. Do not conflate.
- Long-lived sessions should continue within ONE Engine.IO session (no re-auth,
  TCP reconnect, or resumption) for normal continuous streams; Make-Before-Break
  remains a future candidate (not used to hide bugs or bypass limits).

## Recommendation (approval item, no unilateral change)
Raise max_frames to a value that does not cap below max_total for realistic frame
sizes (e.g., keep max_total as the effective byte cap and set max_frames high enough
that frame_count x max_frame >= max_total, or make it configurable), while keeping
max_total, memory, concurrency, and rate limits intact. Document the effective
credit ceiling (min(max_total, max_frames x max_frame)) and require explicit
operator action for >256MiB credit if max_frames stays 4096. Non-credit path is
unaffected (no credit frame budget).

Counter safety: u64 counters, guarded subtraction, max_total <= 2^48; raising
max_frames must not overflow or bypass max_total/memory.