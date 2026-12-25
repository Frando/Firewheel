# Pinned branch

Upstream `main` (964455d) plus these draft pull requests on this fork:

- #1 fix-underflow-detection: underrun detection in firewheel-cpal
- #2 fix-long-callbacks: callbacks longer than the max block in blocks
- #3 fix-output-drop-error: a dropped output callback reports an output error
- #4 fix-realtime-log-alloc: no allocation when logging a non-finite output
- #5 fix-converted-output-chunks: underflow measured once per device callback (non-f32 output)

Rebase: reset to the new upstream main and merge each branch again.

Also on this branch only: examples/cpal_check, a device harness (`cargo run -p cpal_check -- run pulse 1024 input 0 10`).
