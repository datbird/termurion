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

2. DX12 `Queue::present` avoids blocking DWM `Present(1, 0)` and resets on `WAS_STILL_DRAWING`.
   In `src/dx12/mod.rs`, `Queue::present` adds `Dxgi::DXGI_PRESENT_DO_NOT_WAIT` to `flags` for
   `PresentMode::Fifo` and `PresentMode::Mailbox` (never combined with `DXGI_PRESENT_ALLOW_TEARING`
   on `Immediate`). When `Present` returns `Dxgi::DXGI_ERROR_WAS_STILL_DRAWING`, it sets
   `SwapChain::needs_reconfigure = true` and returns `Err(crate::SurfaceError::Timeout)` instead of
   `DeviceError::Lost`. On the next `Surface::acquire_texture`, before calling `sc.wait(timeout)`,
   it resets `sc.needs_reconfigure` and returns `Err(crate::SurfaceError::Outdated)` so the
   swapchain reconfigures and resets the DXGI frame-latency waitable semaphore cleanly.

3. DX12 `Device::wait_for_present_queue_idle` uses a bounded timeout. In `src/dx12/device.rs`,
   `WaitForSingleObject(event.0, INFINITE)` is replaced with `PRESENT_QUEUE_IDLE_TIMEOUT_MS = 2000`,
   returning `Ok(())` on `WAIT_OBJECT_0` and `Err(crate::DeviceError::Lost)` with `log::error!`
   on `WAIT_TIMEOUT`, `WAIT_ABANDONED`, `WAIT_FAILED`, or any unexpected wait status.
4. DX12 `Surface::configure` makes a new swapchain when the alpha mode changes. Stock `configure`
   reuses an existing swapchain through `ResizeBuffers`, which cannot change `AlphaMode`, so a
   DirectComposition surface first configured `Opaque` (`DXGI_ALPHA_MODE_IGNORE`) and then
   `PreMultiplied` kept ignoring alpha: a see-through window drew its premultiplied colors over
   black. `SwapChain` keeps `alpha_mode`; `configure` releases a swapchain whose mode differs and
   creates one with the new mode (a composition swapchain is set as the visual's content again).

To update wgpu-hal, copy the new version here and apply these changes again (or drop the patches once
upstream fixes them).
