//! Zero-copy Unix external-memory (`VK_KHR_external_memory_fd`) and Linux DRM
//! PRIME DMA-BUF (`VK_EXT_external_memory_dma_buf`) presentation rings for
//! `forge-app`'s `Screen::share` / `Screen::dmabuf` paths.

use std::os::fd::OwnedFd;

use ash::vk;

use crate::vulkan::{Buffer, ComputePipeline, Image2D, VkContext};

/// Number of buffers in each presentation ring.
const RING_SLOTS: usize = 3;

/// Exported Vulkan device memory buffer and sync semaphores handed once to
/// `forge-app`'s `Screen::share` on Unix.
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
#[derive(Debug)]
pub struct SharedPresent {
    /// Newly created or resized buffers to import via `Screen::share`.
    pub new_buffers: Vec<SharedBufferExport>,
    /// The frame just rendered into one of the shared buffers.
    pub frame: SharedFrame,
}

/// Zero-copy DMA-BUF exported frame handed to `forge-app`'s `Screen::dmabuf` /
/// `Screen::dmabuf_push` on Unix.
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
    /// Row stride in bytes (256-byte aligned for VA-API / NVENC).
    pub stride: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlotState {
    /// Never presented to the host yet (no release semaphore wait needed).
    FreeFresh,
    /// Host returned this slot ID via `released_ids` (wait on `released_sem` before reusing).
    FreeReleased,
    /// Currently owned or queued for display by the host (must NEVER be reused until released).
    InUseByHost,
}

struct SharedSlot {
    id: u32,
    buffer: Buffer,
    ready_sem: vk::Semaphore,
    released_sem: vk::Semaphore,
    present_set: vk::DescriptorSet,
    state: SlotState,
}

pub(crate) struct SharedRing {
    slots: Vec<SharedSlot>,
    capacity_bytes: u64,
    next_id: u32,
    cursor: usize,
}

impl SharedRing {
    pub(crate) fn new() -> Self {
        Self { slots: Vec::new(), capacity_bytes: 0, next_id: 1, cursor: 0 }
    }

    pub(crate) fn destroy_all(&mut self, vk: &VkContext) {
        if self.slots.is_empty() {
            return;
        }
        vk.wait_idle();
        for slot in self.slots.drain(..) {
            vk.free_descriptor_set(slot.present_set);
            vk.destroy_semaphore(slot.ready_sem);
            vk.destroy_semaphore(slot.released_sem);
            vk.destroy_buffer(slot.buffer);
        }
        self.capacity_bytes = 0;
        self.cursor = 0;
    }

    pub(crate) fn ensure_capacity(
        &mut self,
        vk: &VkContext,
        needed_bytes: u64,
        present_pipe: &ComputePipeline,
        src_image: &Image2D,
    ) -> Result<Vec<SharedBufferExport>, String> {
        let aligned = needed_bytes.max(4096).next_multiple_of(4096);
        if !self.slots.is_empty() && self.capacity_bytes >= aligned {
            return Ok(Vec::new());
        }
        self.destroy_all(vk);

        let mut exports = Vec::with_capacity(RING_SLOTS);
        for _ in 0..RING_SLOTS {
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1).max(1);
            let (buffer, handles) = vk.create_exportable_buffer(aligned)?;
            let present_set =
                vk.alloc_present_descriptor_set(present_pipe.desc_layout, src_image, &buffer)?;
            exports.push(SharedBufferExport {
                id,
                memory: handles.memory_fd,
                allocation: buffer.allocation_size,
                size: buffer.size,
                dedicated: buffer.dedicated,
                ready: handles.ready_fd,
                released: handles.released_fd,
            });
            self.slots.push(SharedSlot {
                id,
                buffer,
                ready_sem: handles.ready_sem,
                released_sem: handles.released_sem,
                present_set,
                state: SlotState::FreeFresh,
            });
        }
        self.capacity_bytes = aligned;
        self.cursor = 0;
        Ok(exports)
    }

    pub(crate) fn rebind_source(&self, vk: &VkContext, src_image: &Image2D) {
        for slot in &self.slots {
            vk.update_present_descriptor_set(slot.present_set, src_image, &slot.buffer);
        }
    }

    /// Marks every slot ID returned by the host as released and eligible for reuse.
    pub(crate) fn mark_released(&mut self, released_ids: &[u32]) {
        for &id in released_ids {
            if let Some(slot) = self.slots.iter_mut().find(|s| s.id == id)
                && slot.state == SlotState::InUseByHost
            {
                slot.state = SlotState::FreeReleased;
            }
        }
    }

    /// Picks the next free slot without blocking; returns `None` if all slots are
    /// still owned by the host (preventing GPU semaphore AB-BA deadlocks).
    pub(crate) fn try_next_slot(
        &mut self,
    ) -> Option<(u32, vk::DescriptorSet, Option<vk::Semaphore>, vk::Semaphore)> {
        let len = self.slots.len();
        if len == 0 {
            return None;
        }
        for offset in 0..len {
            let idx = (self.cursor + offset) % len;
            let state = self.slots[idx].state;
            if state != SlotState::InUseByHost {
                self.cursor = (idx + 1) % len;
                let slot = &mut self.slots[idx];
                let wait_sem =
                    if state == SlotState::FreeReleased { Some(slot.released_sem) } else { None };
                slot.state = SlotState::InUseByHost;
                return Some((slot.id, slot.present_set, wait_sem, slot.ready_sem));
            }
        }
        None
    }
}

struct DmabufSlot {
    id: u32,
    buffer: Buffer,
    fd: OwnedFd,
    present_set: vk::DescriptorSet,
    state: SlotState,
}

pub(crate) struct DmabufRing {
    slots: Vec<DmabufSlot>,
    capacity_bytes: u64,
    next_id: u32,
    cursor: usize,
}

impl DmabufRing {
    pub(crate) fn new() -> Self {
        Self { slots: Vec::new(), capacity_bytes: 0, next_id: 1, cursor: 0 }
    }

    pub(crate) fn destroy_all(&mut self, vk: &VkContext) {
        if self.slots.is_empty() {
            return;
        }
        vk.wait_idle();
        for slot in self.slots.drain(..) {
            vk.free_descriptor_set(slot.present_set);
            vk.destroy_buffer(slot.buffer);
        }
        self.capacity_bytes = 0;
        self.cursor = 0;
    }

    pub(crate) fn ensure_capacity(
        &mut self,
        vk: &VkContext,
        needed_bytes: u64,
        present_pipe: &ComputePipeline,
        src_image: &Image2D,
    ) -> Result<(), String> {
        let aligned = needed_bytes.max(4096).next_multiple_of(4096);
        if self.slots.len() >= RING_SLOTS && self.capacity_bytes >= aligned {
            return Ok(());
        }
        self.destroy_all(vk);
        for _ in 0..RING_SLOTS {
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1).max(1);
            let (buffer, fd) = vk.create_dmabuf_buffer(aligned)?;
            let present_set =
                vk.alloc_present_descriptor_set(present_pipe.desc_layout, src_image, &buffer)?;
            self.slots.push(DmabufSlot {
                id,
                buffer,
                fd,
                present_set,
                state: SlotState::FreeFresh,
            });
        }
        self.capacity_bytes = aligned;
        self.cursor = 0;
        Ok(())
    }

    pub(crate) fn rebind_source(&self, vk: &VkContext, src_image: &Image2D) {
        for slot in &self.slots {
            vk.update_present_descriptor_set(slot.present_set, src_image, &slot.buffer);
        }
    }

    /// Marks every DMA-BUF slot ID returned by the host as free for reuse.
    pub(crate) fn mark_released(&mut self, released_ids: &[u32]) {
        for &id in released_ids {
            if let Some(slot) = self.slots.iter_mut().find(|s| s.id == id)
                && slot.state == SlotState::InUseByHost
            {
                slot.state = SlotState::FreeReleased;
            }
        }
    }

    /// Picks the next free DMA-BUF slot without blocking; returns `Ok(None)` if
    /// all slots are currently owned by the host.
    pub(crate) fn try_next_slot(
        &mut self,
    ) -> Result<Option<(u32, OwnedFd, vk::DescriptorSet)>, String> {
        let len = self.slots.len();
        if len == 0 {
            return Ok(None);
        }
        for offset in 0..len {
            let idx = (self.cursor + offset) % len;
            if self.slots[idx].state != SlotState::InUseByHost {
                self.cursor = (idx + 1) % len;
                let slot = &mut self.slots[idx];
                let dup =
                    slot.fd.try_clone().map_err(|e| format!("failed to dup DMA-BUF fd: {e}"))?;
                slot.state = SlotState::InUseByHost;
                return Ok(Some((slot.id, dup, slot.present_set)));
            }
        }
        Ok(None)
    }
}
