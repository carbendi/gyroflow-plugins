# gyroflow-core, patched

`src/core` of [gyroflow/gyroflow](https://github.com/gyroflow/gyroflow) at commit `933d16d` (the revision gyroflow-plugins
v3.0.1 uses), with one change: "Let the source rect reach outside of the input buffer".

Hosts that crop a clip to fill their frame (DaVinci Resolve's "Scale full frame with crop" and "Center crop with no
resizing" on the Edit and Color pages) hand a buffer that holds only part of the clip. The plugin describes where the
whole clip is with a source rect that starts outside of the buffer. `KernelParams::reserved2` is now
`source_buffer_height`, and with it the wgpu, OpenCL and CPU kernels treat pixels outside of the buffer as background
instead of reading past it.

Second change: `source_window` in `StabilizationParams` and `ComputeParams` makes the zoom keep the output inside the part
of the frame the host has pixels of (`zooming/fov_iterative.rs`).

`resources/camera_presets/profiles.cbor.gz` is downloaded by `src/core/build.rs` at build time.
