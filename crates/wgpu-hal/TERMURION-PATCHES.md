# Termurion patches to wgpu-hal 30.0.1

This is wgpu-hal 30.0.1 from crates.io (MIT OR Apache-2.0, see LICENSE.MIT and LICENSE.APACHE),
used through `[patch.crates-io]` in Termurion's Cargo.toml. The `examples/` directory is left out.
Each changed site carries a `// Termurion patch:` comment. Changes:

1. DX12 `Surface::acquire_texture` honors `WAIT_TIMEOUT`. In `src/dx12/mod.rs`, `SwapChain::wait`
   returns `Ok(false)` when `WaitForSingleObject` times out on the frame-latency waitable object,
   and stock `acquire_texture` discarded that `bool` and proceeded into `GetCurrentBackBufferIndex`
   and a blocking `Present(1, 0)`. The patch returns `Err(crate::SurfaceError::Timeout)` when
   `sc.wait(timeout)?` returns `false`, so `wgpu::Surface::get_current_texture` reports `Timeout`
   and the UI thread returns to the Win32 message loop instead of hanging cross-process on DWM.

To update wgpu-hal, copy the new version here and apply this change again (or drop the patch once
upstream fixes it).
