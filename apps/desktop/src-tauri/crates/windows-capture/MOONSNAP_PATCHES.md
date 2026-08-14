# MoonSnap patches

This crate is vendored from `windows-capture` 2.0.0-alpha.7 so MoonSnap can
submit D3D11 surfaces produced by `scap-direct3d` without a CPU readback.

MoonSnap-specific encoder changes:

- Accept an ABI-compatible raw `IDirect3DSurface` pointer across `windows-rs`
  versions.
- Retain a caller-provided capture/texture lease until `MediaStreamSample`
  reports that processing completed.
- Bound the video input queue to prevent unbounded GPU-resource retention when
  the encoder cannot keep up with capture.

Keep the package version aligned with the upstream version so dependency and
security tooling can identify its origin.
