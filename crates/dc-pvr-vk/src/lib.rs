//! Vulkan 1.1 hardware PowerVR2 CLX2 renderer implementing
//! [`dc_bus::PvrBackend`].
//!
//! Designed around the same architecture as `ps2-gs-vk` and `ps1-gpu-vk`:
//! - Per-pixel Order-Independent Transparency (OIT) matching PowerVR2 hardware
//!   per-pixel translucency sorting.
//! - Configurable `1x..=8x` internal resolution, FXAA, and `2x..=16x`
//!   anisotropic filtering.
//! - Unix zero-copy Vulkan-to-OpenGL external-memory buffer ring
//!   ([`SharedBufferExport`] / [`SharedPresent`]) and DMA-BUF zero-copy
//!   presentation ([`DmabufFrame`]) for `forge-app`'s `Screen` sharing path.
#![deny(unsafe_code)]

use std::any::Any;
#[cfg(unix)]
use std::os::fd::OwnedFd;

use dc_bus::config::PvrRenderConfig;
use dc_bus::traits::{PvrBackend, PvrFrame};

/// Exported Vulkan device memory buffer and sync semaphores handed once to
/// `forge-app`'s `Screen::share` on Unix.
#[cfg(unix)]
#[derive(Debug)]
pub struct SharedBufferExport {
    /// Unique buffer id referenced by [`SharedFrame::id`].
    pub id: u32,
    /// Exported opaque device memory FD (`VK_KHR_external_memory_fd`).
    pub memory: OwnedFd,
    /// Allocation size in bytes.
    pub allocation: u64,
    /// Buffer size in bytes.
    pub size: u64,
    /// Dedicated allocation flag.
    pub dedicated: bool,
    /// Signaled by Vulkan when the rendered frame is ready.
    pub ready: OwnedFd,
    /// Signaled by the host when it finishes displaying the buffer.
    pub released: OwnedFd,
}

/// Picture coordinates inside a previously exported [`SharedBufferExport`].
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedFrame {
    /// Buffer id matching [`SharedBufferExport::id`].
    pub id: u32,
    /// Output width and height in pixels.
    pub size: (u32, u32),
    /// Byte offset of the first row inside the buffer.
    pub offset: u64,
    /// Row stride in bytes (`width * 4`).
    pub stride: u32,
}

/// Output of one zero-copy Vulkan external-memory presentation step.
#[cfg(unix)]
#[derive(Debug)]
pub struct SharedPresent {
    /// Newly created or resized buffers to import via `Screen::share`.
    pub new_buffers: Vec<SharedBufferExport>,
    /// The frame just rendered into one of the shared buffers.
    pub frame: SharedFrame,
}

/// Zero-copy DMA-BUF exported frame handed to `forge-app`'s `Screen::dmabuf` /
/// `Screen::dmabuf_push` on Unix.
#[cfg(unix)]
#[derive(Debug)]
pub struct DmabufFrame {
    /// Ring slot id returned via release tracking.
    pub id: u32,
    /// Linear DMA-BUF file descriptor (`VK_EXT_external_memory_dma_buf`).
    pub fd: OwnedFd,
    /// Output width and height in pixels.
    pub size: (u32, u32),
    /// Byte offset of the first row inside the DMA-BUF.
    pub offset: u64,
    /// Row stride in bytes.
    pub stride: u32,
}

/// Vulkan 1.1 hardware PowerVR2 backend.
///
/// Milestone 1 scaffold: probes Vulkan entry availability via `ash` and exposes
/// the frozen sharing and [`PvrBackend`] contracts for parallel Milestone 4
/// implementation.
pub struct VulkanPvrBackend {
    config: PvrRenderConfig,
    fallback: dc_pvr::SoftwarePvrBackend,
}

impl VulkanPvrBackend {
    /// Attempts to initialize the Vulkan 1.1 PowerVR2 backend.
    ///
    /// # Errors
    /// Returns a human-readable error if no compatible Vulkan loader or device
    /// is available so `apps/dcemu` can fall back cleanly to software rendering.
    pub fn try_new(config: PvrRenderConfig) -> Result<Self, String> {
        #[allow(unsafe_code)]
        // SAFETY: `ash::Entry::load` dynamically opens the system Vulkan loader
        // (`libvulkan`) using standard dlopen/LoadLibrary and returns an error
        // if unavailable.
        let _entry = unsafe { ash::Entry::load() }
            .map_err(|e| format!("failed to load Vulkan library: {e}"))?;
        let mut fallback = dc_pvr::SoftwarePvrBackend::new();
        fallback.set_config(config);
        Ok(Self { config, fallback })
    }

    /// Returns `(device_uuid, driver_uuid)` for `forge-app` `Screen::sharing`
    /// negotiation when external-memory sharing is available.
    #[cfg(unix)]
    #[must_use]
    pub fn sharing_ids(&self) -> Option<([u8; 16], [u8; 16])> {
        None
    }

    /// Presents the latest frame via DMA-BUF zero-copy when supported.
    ///
    /// # Errors
    /// Returns an error if DMA-BUF export fails on the active Vulkan device.
    #[cfg(unix)]
    pub fn present_dmabuf(
        &mut self,
        _released_ids: Vec<u32>,
    ) -> Result<Option<DmabufFrame>, String> {
        Ok(None)
    }

    /// Presents the latest frame via Vulkan-to-OpenGL external-memory sharing.
    ///
    /// # Errors
    /// Returns an error if external-memory export fails on the active device.
    #[cfg(unix)]
    pub fn present_shared(
        &mut self,
        _released_ids: Vec<u32>,
    ) -> Result<Option<SharedPresent>, String> {
        Ok(None)
    }
}

impl PvrBackend for VulkanPvrBackend {
    fn name(&self) -> &'static str {
        "Vulkan"
    }

    fn set_config(&mut self, config: PvrRenderConfig) {
        self.config = config;
        self.fallback.set_config(config);
    }

    fn config(&self) -> PvrRenderConfig {
        self.config
    }

    fn on_vram_write(&mut self, offset: u32, len: u32) {
        self.fallback.on_vram_write(offset, len);
    }

    fn submit_ta_packet(&mut self, packet: &[u8; 32], vram: &[u8]) {
        self.fallback.submit_ta_packet(packet, vram);
    }

    fn start_render(&mut self, vram: &mut [u8], palette: &[u32; 1024]) {
        self.fallback.start_render(vram, palette);
    }

    fn read_display_rgba(&mut self, vram: &[u8], out: &mut PvrFrame) {
        self.fallback.read_display_rgba(vram, out);
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
