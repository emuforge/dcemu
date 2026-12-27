//! Isolated Vulkan 1.1 FFI wrapper for `dc-pvr-vk`.
//!
//! All `unsafe` Vulkan calls in the crate live exclusively in this module behind
//! safe RAII wrappers with explicit `// SAFETY:` justifications.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString};
use std::ptr::NonNull;

use ash::vk;
use dc_pvr::{BlendFactor, CullingMode, DepthMode};

use crate::shaders::to_words;

/// Physical Vulkan device classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    /// Dedicated discrete GPU.
    Discrete,
    /// Integrated GPU sharing system memory.
    Integrated,
    /// Virtualized GPU.
    Virtual,
    /// Software CPU Vulkan driver (e.g., llvmpipe).
    Cpu,
    /// Other or unclassified Vulkan adapter.
    Other,
}

/// Summary of an available Vulkan 1.1+ physical device.
#[derive(Clone, Debug)]
pub struct DeviceInfo {
    /// Device index in Vulkan enumeration order.
    pub index: usize,
    /// Human-readable adapter name.
    pub name: String,
    /// Adapter classification.
    pub kind: DeviceKind,
}

/// Memory placement for a Vulkan buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferMem {
    DeviceLocal,
    HostUpload,
    HostReadback,
}

/// Owned Vulkan buffer with optional persistent host mapping.
pub(crate) struct Buffer {
    pub(crate) handle: vk::Buffer,
    pub(crate) memory: vk::DeviceMemory,
    pub(crate) size: u64,
    #[cfg(unix)]
    pub(crate) allocation_size: u64,
    #[cfg(unix)]
    pub(crate) dedicated: bool,
    mapped: Option<NonNull<u8>>,
}

// SAFETY: `Buffer` owns its Vulkan handle, memory, and mapped pointer exclusively
// and is accessed only through `&mut self` or synchronized GPU submissions.
unsafe impl Send for Buffer {}

impl Buffer {
    pub(crate) const fn null() -> Self {
        Self {
            handle: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
            size: 0,
            #[cfg(unix)]
            allocation_size: 0,
            #[cfg(unix)]
            dedicated: false,
            mapped: None,
        }
    }

    pub(crate) fn copy_from_bytes(&mut self, src: &[u8]) {
        if src.is_empty() || src.len() as u64 > self.size {
            return;
        }
        let Some(ptr) = self.mapped else {
            return;
        };
        // SAFETY: `ptr` is persistently mapped for `self.size >= src.len()` bytes
        // and `&mut self` guarantees exclusive non-overlapping access.
        unsafe {
            std::ptr::copy_nonoverlapping(src.as_ptr(), ptr.as_ptr(), src.len());
        }
    }

    pub(crate) fn copy_from_slice<T: Copy>(&mut self, src: &[T]) {
        let byte_len = std::mem::size_of_val(src);
        if byte_len == 0 || byte_len as u64 > self.size {
            return;
        }
        let Some(ptr) = self.mapped else {
            return;
        };
        // SAFETY: `T: Copy` has valid raw bytes, `ptr` is mapped for `self.size >= byte_len`,
        // and `&mut self` prevents aliasing.
        unsafe {
            std::ptr::copy_nonoverlapping(src.as_ptr().cast::<u8>(), ptr.as_ptr(), byte_len);
        }
    }

    pub(crate) fn as_slice(&self) -> Option<&[u8]> {
        let ptr = self.mapped?;
        // SAFETY: `ptr` is persistently mapped for `self.size` bytes and `&self` prevents writes.
        Some(unsafe { std::slice::from_raw_parts(ptr.as_ptr(), self.size as usize) })
    }
}

/// Exported opaque-FD handles for a shared external-memory buffer and its
/// `ready` / `released` binary semaphores on Unix.
#[cfg(unix)]
pub(crate) struct ExportedHandles {
    pub(crate) memory_fd: std::os::fd::OwnedFd,
    pub(crate) ready_sem: vk::Semaphore,
    pub(crate) ready_fd: std::os::fd::OwnedFd,
    pub(crate) released_sem: vk::Semaphore,
    pub(crate) released_fd: std::os::fd::OwnedFd,
}

/// Opaque borrowed Metal or CoreFoundation object handle exported from Vulkan
/// via `VK_EXT_metal_objects` (`MTLDevice`, `MTLBuffer`, `MTLTexture`,
/// `IOSurfaceRef`, or `MTLSharedEvent`).
///
/// The handle stays valid for as long as the owning Vulkan object inside
/// [`crate::VulkanPvrBackend`] remains alive.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetalObjectHandle(NonNull<std::ffi::c_void>);

#[cfg(target_os = "macos")]
// SAFETY: Metal and CoreFoundation handles (`MTLDevice`, `MTLBuffer`,
// `MTLTexture`, `IOSurfaceRef`, `MTLSharedEvent`) are thread-safe Cocoa/CF
// objects that may cross between the emulation worker and Metal presentation
// threads while the owning ring slot stays alive.
unsafe impl Send for MetalObjectHandle {}

#[cfg(target_os = "macos")]
// SAFETY: Shared references to immutable pointer wrappers carry no interior
// unsynchronized mutation.
unsafe impl Sync for MetalObjectHandle {}

#[cfg(target_os = "macos")]
impl MetalObjectHandle {
    /// Returns the raw non-null Objective-C / CoreFoundation object pointer.
    #[inline]
    #[must_use]
    pub const fn as_ptr(self) -> *mut std::ffi::c_void {
        self.0.as_ptr()
    }
}

/// Exported Metal buffer and shared-event semaphore handles on macOS
/// (`VK_EXT_metal_objects`).
#[cfg(target_os = "macos")]
pub(crate) struct MetalExportedHandles {
    pub(crate) mtl_buffer: MetalObjectHandle,
    pub(crate) ready_sem: vk::Semaphore,
    pub(crate) ready_event: MetalObjectHandle,
    pub(crate) released_sem: vk::Semaphore,
    pub(crate) released_event: MetalObjectHandle,
}

/// Owned 2D Vulkan image (`R8G8B8A8_UNORM` or depth-stencil) with view & layout tracking.
pub(crate) struct Image2D {
    pub(crate) handle: vk::Image,
    pub(crate) view: vk::ImageView,
    pub(crate) memory: vk::DeviceMemory,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) aspect: vk::ImageAspectFlags,
    pub(crate) layout: vk::ImageLayout,
}

/// Owned compute pipeline + layout + descriptor set layout.
pub(crate) struct ComputePipeline {
    pub(crate) pipeline: vk::Pipeline,
    pub(crate) layout: vk::PipelineLayout,
    pub(crate) desc_layout: vk::DescriptorSetLayout,
}

/// Graphics pipeline permutation key for PowerVR2 draw calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum GraphicsPipelineKind {
    /// Standard color pass (opaque, punch-through, background, or pre-sorted translucent).
    Color {
        depth_mode: DepthMode,
        depth_write: bool,
        culling: CullingMode,
        blend: Option<(BlendFactor, BlendFactor)>,
        /// Write `0x04` (shadow_affected bit) to stencil when true.
        mark_shadow_affected: bool,
        /// Test stencil `(val & 0x02) == 0x02` for Two-Volume inside pass.
        two_volume_stencil_test: bool,
    },
    /// Per-pixel OIT linked-list capture pass (depth test GEQUAL, no color/depth write).
    OitCapture { culling: CullingMode },
    /// Modifier volume parity invert pass (depth test GREATER, stencil XOR bit 0).
    ModifierParity { culling: CullingMode },
    /// Full-screen stencil transfer: Inclusion (`set bit 1, clear bit 0`) or Exclusion (`clear bits 0..1`).
    ModifierResolve { inclusion: bool },
    /// Full-screen Cheap Shadow multiplicative pass gated on stencil `(val & 0x06) == 0x06`.
    CheapShadowApply,
}

/// GPU vertex format matching `shaders/pvr.vert` (`96` bytes, tightly packed `f32`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GpuVertex {
    pub(crate) pos_z: [f32; 4],
    pub(crate) uv: [f32; 4],
    pub(crate) base0: [f32; 4],
    pub(crate) off0: [f32; 4],
    pub(crate) base1: [f32; 4],
    pub(crate) off1: [f32; 4],
}

/// Push constant block shared by all PowerVR2 graphics shaders (`112` bytes <= 128B Vulkan 1.1 min).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PvrPushConstants {
    pub(crate) vp_fog: [f32; 4],
    pub(crate) fog_ram: [f32; 4],
    pub(crate) fog_vert: [f32; 4],
    pub(crate) clamp_min: [f32; 4],
    pub(crate) clamp_max: [f32; 4],
    pub(crate) flags: [u32; 4],
}

/// Push constant block for compute passes (`16` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ComputeDimsPush {
    pub(crate) dims: [u32; 4],
}

fn load_entry() -> Result<ash::Entry, String> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let mut candidates: Vec<std::path::PathBuf> = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            #[cfg(target_os = "macos")]
            if let Some(contents) = exe.parent().and_then(std::path::Path::parent) {
                candidates.push(contents.join("Frameworks/libMoltenVK.dylib"));
                candidates.push(contents.join("Frameworks/MoltenVK.framework/MoltenVK"));
            }
            #[cfg(target_os = "ios")]
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("Frameworks/MoltenVK.framework/MoltenVK"));
                candidates.push(dir.join("Frameworks/libMoltenVK.dylib"));
            }
        }
        #[cfg(target_os = "macos")]
        candidates.extend(
            [
                "libvulkan.1.dylib",
                "libvulkan.dylib",
                "/opt/homebrew/lib/libvulkan.1.dylib",
                "/opt/homebrew/opt/molten-vk/lib/libMoltenVK.dylib",
                "/usr/local/lib/libvulkan.1.dylib",
                "/usr/local/lib/libMoltenVK.dylib",
            ]
            .map(std::path::PathBuf::from),
        );
        for path in &candidates {
            // SAFETY: Loading a platform Vulkan / MoltenVK loader shared library.
            if let Ok(entry) = unsafe { ash::Entry::load_from(path) } {
                return Ok(entry);
            }
        }
    }
    // SAFETY: Loading the system Vulkan loader library has no preconditions.
    unsafe { ash::Entry::load() }.map_err(|e| format!("failed to load Vulkan library: {e}"))
}

fn create_instance(entry: &ash::Entry) -> Result<ash::Instance, String> {
    let app_name = CString::new("dcemu").expect("static string");
    let app_info = vk::ApplicationInfo::default()
        .application_name(&app_name)
        .application_version(vk::make_api_version(0, 0, 1, 0))
        .engine_name(&app_name)
        .engine_version(vk::make_api_version(0, 0, 1, 0))
        .api_version(vk::API_VERSION_1_1);

    #[allow(unused_mut)]
    let mut exts: Vec<*const std::ffi::c_char> = Vec::new();
    #[allow(unused_mut)]
    let mut flags = vk::InstanceCreateFlags::empty();

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        // SAFETY: Querying available instance extensions before instance creation.
        if let Ok(avail) = unsafe { entry.enumerate_instance_extension_properties(None) } {
            let port = ash::khr::portability_enumeration::NAME;
            if avail.iter().any(|p| {
                // SAFETY: `extension_name` is a NUL-terminated fixed-size C string.
                unsafe { CStr::from_ptr(p.extension_name.as_ptr()) == port }
            }) {
                exts.push(port.as_ptr());
                flags |= vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR;
            }
        }
    }

    #[allow(unused_mut)]
    let mut create_info = vk::InstanceCreateInfo::default()
        .application_info(&app_info)
        .enabled_extension_names(&exts)
        .flags(flags);
    #[cfg(target_os = "macos")]
    let mut export_metal_dev = vk::ExportMetalObjectCreateInfoEXT::default()
        .export_object_type(vk::ExportMetalObjectTypeFlagsEXT::METAL_DEVICE);
    #[cfg(target_os = "macos")]
    {
        create_info = create_info.push_next(&mut export_metal_dev);
    }
    // SAFETY: `create_info`, `app_info`, `exts`, and macOS chained structs stay live across `create_instance`.
    unsafe { entry.create_instance(&create_info, None) }
        .map_err(|e| format!("vkCreateInstance failed: {e}"))
}

/// Enumerates Vulkan 1.1+ devices with a graphics + compute queue family.
pub fn enumerate_devices() -> Result<Vec<DeviceInfo>, String> {
    let entry = load_entry()?;
    let instance = create_instance(&entry)?;
    // SAFETY: `instance` is valid and destroyed before returning.
    let phys = unsafe { instance.enumerate_physical_devices() }
        .map_err(|e| format!("enumerate_physical_devices failed: {e}"))?;
    let mut out = Vec::new();
    for (index, pd) in phys.into_iter().enumerate() {
        // SAFETY: `pd` is a valid physical device from `instance`.
        let props = unsafe { instance.get_physical_device_properties(pd) };
        if props.api_version < vk::API_VERSION_1_1 {
            continue;
        }
        // SAFETY: `pd` is valid.
        let families = unsafe { instance.get_physical_device_queue_family_properties(pd) };
        let ok = families.iter().any(|q| {
            q.queue_count > 0
                && q.queue_flags.contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
        });
        if !ok {
            continue;
        }
        // SAFETY: `device_name` is a NUL-terminated fixed-size C string from Vulkan.
        let name =
            unsafe { CStr::from_ptr(props.device_name.as_ptr()) }.to_string_lossy().into_owned();
        let kind = match props.device_type {
            vk::PhysicalDeviceType::DISCRETE_GPU => DeviceKind::Discrete,
            vk::PhysicalDeviceType::INTEGRATED_GPU => DeviceKind::Integrated,
            vk::PhysicalDeviceType::VIRTUAL_GPU => DeviceKind::Virtual,
            vk::PhysicalDeviceType::CPU => DeviceKind::Cpu,
            _ => DeviceKind::Other,
        };
        out.push(DeviceInfo { index, name, kind });
    }
    // SAFETY: No child Vulkan objects remain alive on `instance`.
    unsafe { instance.destroy_instance(None) };
    Ok(out)
}

/// Total command buffer / fence slots in `VkContext`:
/// - Slots `0..2`: 2-in-flight async 3D render frame submissions.
/// - Slots `2..5`: 3-slot rotating auxiliary / async present submissions.
pub(crate) const CMD_SLOT_COUNT: usize = 5;

/// Owning Vulkan 1.1 device, queue, command pool, descriptor pool, and extensions.
pub(crate) struct VkContext {
    _entry: ash::Entry,
    instance: ash::Instance,
    pub(crate) device: ash::Device,
    pub(crate) queue: vk::Queue,
    pub(crate) cmd_pool: vk::CommandPool,
    pub(crate) cmds: [vk::CommandBuffer; CMD_SLOT_COUNT],
    pub(crate) fences: [vk::Fence; CMD_SLOT_COUNT],
    pub(crate) in_flight: [bool; CMD_SLOT_COUNT],
    pub(crate) active_slot: usize,
    pub(crate) desc_pool: vk::DescriptorPool,
    mem_props: vk::PhysicalDeviceMemoryProperties,
    pub(crate) device_name: String,
    pub(crate) depth_stencil_format: vk::Format,
    pub(crate) max_anisotropy: f32,
    pub(crate) supports_anisotropy: bool,
    pub(crate) supports_fragment_atomics: bool,
    #[cfg(unix)]
    device_uuid: [u8; 16],
    #[cfg(unix)]
    driver_uuid: [u8; 16],
    #[cfg(unix)]
    ext_mem_fd: Option<ash::khr::external_memory_fd::Device>,
    #[cfg(unix)]
    ext_sem_fd: Option<ash::khr::external_semaphore_fd::Device>,
    #[cfg(unix)]
    pub(crate) can_export_dmabuf: bool,
    #[cfg(unix)]
    pub(crate) can_export_shared: bool,
    #[cfg(target_os = "macos")]
    ext_metal: Option<ash::ext::metal_objects::Device>,
    #[cfg(target_os = "macos")]
    metal_device: Option<MetalObjectHandle>,
    #[cfg(target_os = "macos")]
    pub(crate) can_export_metal: bool,
}

// SAFETY: `VkContext` exclusively owns its Vulkan handles and is only used via `&mut self`.
unsafe impl Send for VkContext {}

impl VkContext {
    pub(crate) fn new() -> Result<Self, String> {
        let entry = load_entry()?;
        let instance = create_instance(&entry)?;
        // SAFETY: `instance` is valid.
        let phys_list = unsafe { instance.enumerate_physical_devices() }
            .map_err(|e| format!("vkEnumeratePhysicalDevices failed: {e}"))?;

        let mut best: Option<(u32, vk::PhysicalDevice, u32, String)> = None;
        for pd in phys_list {
            // SAFETY: `pd` is valid.
            let props = unsafe { instance.get_physical_device_properties(pd) };
            if props.api_version < vk::API_VERSION_1_1 {
                continue;
            }
            // SAFETY: `pd` is valid.
            let families = unsafe { instance.get_physical_device_queue_family_properties(pd) };
            let Some(qf) = families.iter().position(|q| {
                q.queue_count > 0
                    && q.queue_flags.contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
            }) else {
                continue;
            };
            let rank = match props.device_type {
                vk::PhysicalDeviceType::DISCRETE_GPU => 4,
                vk::PhysicalDeviceType::INTEGRATED_GPU => 3,
                vk::PhysicalDeviceType::VIRTUAL_GPU => 2,
                vk::PhysicalDeviceType::CPU => 1,
                _ => 0,
            };
            // SAFETY: `device_name` is a NUL-terminated C string from Vulkan.
            let name = unsafe { CStr::from_ptr(props.device_name.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            if best.as_ref().is_none_or(|b| rank > b.0) {
                best = Some((rank, pd, qf as u32, name));
            }
        }

        let Some((_, physical_device, queue_family, device_name)) = best else {
            // SAFETY: Cleaning up instance before returning error.
            unsafe { instance.destroy_instance(None) };
            return Err("no Vulkan 1.1+ graphics+compute GPU found".into());
        };

        // SAFETY: `physical_device` belongs to `instance`.
        let mem_props = unsafe { instance.get_physical_device_memory_properties(physical_device) };
        // SAFETY: `physical_device` belongs to `instance`.
        let props = unsafe { instance.get_physical_device_properties(physical_device) };
        // SAFETY: `physical_device` belongs to `instance`.
        let avail_features = unsafe { instance.get_physical_device_features(physical_device) };

        let supports_anisotropy = avail_features.sampler_anisotropy == vk::TRUE;
        let max_anisotropy =
            if supports_anisotropy { props.limits.max_sampler_anisotropy.max(1.0) } else { 1.0 };
        let supports_fragment_atomics = avail_features.fragment_stores_and_atomics == vk::TRUE;

        // Pick a supported depth-stencil format (`D32_SFLOAT_S8_UINT` preferred, `D24_UNORM_S8_UINT` fallback).
        let depth_stencil_format = [
            vk::Format::D32_SFLOAT_S8_UINT,
            vk::Format::D24_UNORM_S8_UINT,
            vk::Format::D16_UNORM_S8_UINT,
        ]
        .into_iter()
        .find(|&fmt| {
            // SAFETY: `physical_device` is valid.
            let fp =
                unsafe { instance.get_physical_device_format_properties(physical_device, fmt) };
            fp.optimal_tiling_features.contains(vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT)
        })
        .ok_or_else(|| {
            // SAFETY: Cleaning up instance on format probe failure.
            unsafe { instance.destroy_instance(None) };
            "Vulkan GPU does not support any depth-stencil attachment format".to_string()
        })?;

        #[cfg(unix)]
        let (device_uuid, driver_uuid) = {
            let mut id_props = vk::PhysicalDeviceIDProperties::default();
            let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut id_props);
            // SAFETY: `props2` and `id_props` stay live for the Vulkan 1.1 query.
            unsafe { instance.get_physical_device_properties2(physical_device, &mut props2) };
            (id_props.device_uuid, id_props.driver_uuid)
        };

        // Probe optional device extensions.
        #[cfg(unix)]
        // SAFETY: `physical_device` is valid.
        let avail_exts = unsafe { instance.enumerate_device_extension_properties(physical_device) }
            .unwrap_or_default();
        #[cfg(unix)]
        let has_ext = |name: &CStr| -> bool {
            avail_exts.iter().any(|e| {
                // SAFETY: `extension_name` is a NUL-terminated fixed-size C string.
                unsafe { CStr::from_ptr(e.extension_name.as_ptr()) == name }
            })
        };

        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut enabled_exts: Vec<*const std::ffi::c_char> = Vec::new();
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            let port_sub = c"VK_KHR_portability_subset";
            if has_ext(port_sub) {
                enabled_exts.push(port_sub.as_ptr());
            }
        }
        #[cfg(target_os = "macos")]
        let (has_metal_objects, has_timeline_sem) = {
            let metal = has_ext(ash::ext::metal_objects::NAME);
            let timeline = has_ext(ash::khr::timeline_semaphore::NAME);
            if metal && timeline {
                enabled_exts.push(ash::ext::metal_objects::NAME.as_ptr());
                enabled_exts.push(ash::khr::timeline_semaphore::NAME.as_ptr());
            }
            (metal && timeline, timeline)
        };

        #[cfg(unix)]
        let (has_ext_mem_fd, has_ext_sem_fd, has_dmabuf) = {
            let mem_fd = has_ext(ash::khr::external_memory_fd::NAME);
            let sem_fd = has_ext(ash::khr::external_semaphore_fd::NAME);
            let dmabuf = mem_fd && has_ext(ash::ext::external_memory_dma_buf::NAME);
            if mem_fd {
                enabled_exts.push(ash::khr::external_memory_fd::NAME.as_ptr());
            }
            if sem_fd {
                enabled_exts.push(ash::khr::external_semaphore_fd::NAME.as_ptr());
            }
            if dmabuf {
                enabled_exts.push(ash::ext::external_memory_dma_buf::NAME.as_ptr());
            }
            (mem_fd, sem_fd, dmabuf)
        };

        let queue_priority = [1.0f32];
        let queue_info = vk::DeviceQueueCreateInfo::default()
            .queue_family_index(queue_family)
            .queue_priorities(&queue_priority);
        let enabled_features = vk::PhysicalDeviceFeatures::default()
            .sampler_anisotropy(supports_anisotropy)
            .fragment_stores_and_atomics(supports_fragment_atomics);
        #[cfg(target_os = "macos")]
        let mut timeline_features =
            vk::PhysicalDeviceTimelineSemaphoreFeatures::default().timeline_semaphore(true);
        #[allow(unused_mut)]
        let mut dev_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(std::slice::from_ref(&queue_info))
            .enabled_extension_names(&enabled_exts)
            .enabled_features(&enabled_features);
        #[cfg(target_os = "macos")]
        if has_metal_objects && has_timeline_sem {
            dev_info = dev_info.push_next(&mut timeline_features);
        }

        // SAFETY: `dev_info` and all referenced arrays live for the duration of `create_device`.
        let device =
            unsafe { instance.create_device(physical_device, &dev_info, None) }.map_err(|e| {
                // SAFETY: Clean up `instance` on device creation failure.
                unsafe { instance.destroy_instance(None) };
                format!("vkCreateDevice failed: {e}")
            })?;

        // SAFETY: `queue_family` and index 0 were requested in `dev_info`.
        let queue = unsafe { device.get_device_queue(queue_family, 0) };

        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(queue_family)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        // SAFETY: `device` is valid.
        let cmd_pool = unsafe { device.create_command_pool(&pool_info, None) }
            .map_err(|e| format!("vkCreateCommandPool failed: {e}"))?;

        let alloc_cmd = vk::CommandBufferAllocateInfo::default()
            .command_pool(cmd_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(CMD_SLOT_COUNT as u32);
        // SAFETY: `cmd_pool` belongs to `device`.
        let cmd_vec = unsafe { device.allocate_command_buffers(&alloc_cmd) }
            .map_err(|e| format!("vkAllocateCommandBuffers failed: {e}"))?;
        let cmds: [vk::CommandBuffer; CMD_SLOT_COUNT] =
            cmd_vec.try_into().map_err(|_| "unexpected command buffer count".to_string())?;

        let fence_info = vk::FenceCreateInfo::default();
        let mut fences = [vk::Fence::null(); CMD_SLOT_COUNT];
        for (idx, slot) in fences.iter_mut().enumerate() {
            // SAFETY: `device` is valid.
            match unsafe { device.create_fence(&fence_info, None) } {
                Ok(f) => *slot = f,
                Err(e) => {
                    for &created in &fences[..idx] {
                        // SAFETY: Cleaning up already-created fences on error.
                        unsafe { device.destroy_fence(created, None) };
                    }
                    // SAFETY: Clean up pool, device, and instance on error.
                    unsafe {
                        device.destroy_command_pool(cmd_pool, None);
                        device.destroy_device(None);
                        instance.destroy_instance(None);
                    }
                    return Err(format!("vkCreateFence failed: {e}"));
                }
            }
        }

        let pool_sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(2048),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(2048),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(256),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_IMAGE)
                .descriptor_count(256),
        ];
        let dp_info = vk::DescriptorPoolCreateInfo::default()
            .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
            .max_sets(2560)
            .pool_sizes(&pool_sizes);
        // SAFETY: `device` is valid and `pool_sizes` outlives this call.
        let desc_pool = unsafe { device.create_descriptor_pool(&dp_info, None) }
            .map_err(|e| format!("vkCreateDescriptorPool failed: {e}"))?;

        #[cfg(unix)]
        let ext_mem_fd =
            has_ext_mem_fd.then(|| ash::khr::external_memory_fd::Device::new(&instance, &device));
        #[cfg(unix)]
        let ext_sem_fd = has_ext_sem_fd
            .then(|| ash::khr::external_semaphore_fd::Device::new(&instance, &device));
        #[cfg(target_os = "macos")]
        let (ext_metal, metal_device) = if has_metal_objects {
            let loader = ash::ext::metal_objects::Device::new(&instance, &device);
            let mut dev_export = vk::ExportMetalDeviceInfoEXT::default();
            let mut info = vk::ExportMetalObjectsInfoEXT::default().push_next(&mut dev_export);
            // SAFETY: `loader` was created with `VK_EXT_metal_objects` enabled and
            // `dev_export` remains live for `vkExportMetalObjectsEXT`.
            unsafe { (loader.fp().export_metal_objects_ext)(loader.device(), &mut info) };
            let handle = NonNull::new(dev_export.mtl_device).map(MetalObjectHandle);
            (Some(loader), handle)
        } else {
            (None, None)
        };

        Ok(Self {
            _entry: entry,
            instance,
            device,
            queue,
            cmd_pool,
            cmds,
            fences,
            in_flight: [false; CMD_SLOT_COUNT],
            active_slot: 0,
            desc_pool,
            mem_props,
            device_name,
            depth_stencil_format,
            max_anisotropy,
            supports_anisotropy,
            supports_fragment_atomics,
            #[cfg(unix)]
            device_uuid,
            #[cfg(unix)]
            driver_uuid,
            #[cfg(unix)]
            ext_mem_fd,
            #[cfg(unix)]
            ext_sem_fd,
            #[cfg(unix)]
            can_export_dmabuf: has_dmabuf,
            #[cfg(unix)]
            can_export_shared: has_ext_mem_fd && has_ext_sem_fd,
            #[cfg(target_os = "macos")]
            ext_metal,
            #[cfg(target_os = "macos")]
            metal_device,
            #[cfg(target_os = "macos")]
            can_export_metal: has_metal_objects,
        })
    }

    #[cfg(unix)]
    pub(crate) fn sharing_ids(&self) -> Option<([u8; 16], [u8; 16])> {
        self.can_export_shared.then_some((self.device_uuid, self.driver_uuid))
    }

    #[cfg(target_os = "macos")]
    pub(crate) const fn metal_device(&self) -> Option<MetalObjectHandle> {
        self.metal_device
    }

    pub(crate) fn wait_idle(&self) {
        // SAFETY: `device` is valid and owned by `self`.
        let _ = unsafe { self.device.device_wait_idle() };
    }

    pub(crate) fn wait_idle_and_clear_slots(&mut self) {
        self.wait_idle();
        self.in_flight.fill(false);
    }

    pub(crate) fn wait_slot(&mut self, slot: usize, timeout_ns: u64) -> Result<(), String> {
        if !self.in_flight[slot] {
            return Ok(());
        }
        // SAFETY: `self.fences[slot]` is valid and currently in flight.
        unsafe {
            self.device
                .wait_for_fences(&[self.fences[slot]], true, timeout_ns)
                .map_err(|e| format!("vkWaitForFences(slot {slot}) failed: {e}"))?;
        }
        self.in_flight[slot] = false;
        Ok(())
    }

    #[inline]
    fn active_cmd(&self) -> vk::CommandBuffer {
        self.cmds[self.active_slot]
    }

    pub(crate) fn find_memory_type(
        &self,
        type_bits: u32,
        required: vk::MemoryPropertyFlags,
        preferred: vk::MemoryPropertyFlags,
    ) -> Result<u32, String> {
        let count = self.mem_props.memory_type_count;
        for i in 0..count {
            if (type_bits & (1 << i)) != 0 {
                let flags = self.mem_props.memory_types[i as usize].property_flags;
                if flags.contains(required | preferred) {
                    return Ok(i);
                }
            }
        }
        for i in 0..count {
            if (type_bits & (1 << i)) != 0 {
                let flags = self.mem_props.memory_types[i as usize].property_flags;
                if flags.contains(required) {
                    return Ok(i);
                }
            }
        }
        Err("no matching Vulkan memory type found".into())
    }

    pub(crate) fn create_buffer(
        &self,
        size: u64,
        usage: vk::BufferUsageFlags,
        mem: BufferMem,
    ) -> Result<Buffer, String> {
        let size = size.max(16);
        let buf_info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: `device` is valid.
        let handle = unsafe { self.device.create_buffer(&buf_info, None) }
            .map_err(|e| format!("vkCreateBuffer failed: {e}"))?;
        // SAFETY: `handle` belongs to `device`.
        let req = unsafe { self.device.get_buffer_memory_requirements(handle) };

        let (required, preferred) = match mem {
            BufferMem::DeviceLocal => {
                (vk::MemoryPropertyFlags::DEVICE_LOCAL, vk::MemoryPropertyFlags::empty())
            }
            BufferMem::HostUpload => (
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                vk::MemoryPropertyFlags::empty(),
            ),
            BufferMem::HostReadback => (
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                vk::MemoryPropertyFlags::HOST_CACHED,
            ),
        };
        let mem_idx = match self.find_memory_type(req.memory_type_bits, required, preferred) {
            Ok(idx) => idx,
            Err(e) => {
                // SAFETY: Cleanup handle on error.
                unsafe { self.device.destroy_buffer(handle, None) };
                return Err(e);
            }
        };

        let alloc_info =
            vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(mem_idx);
        // SAFETY: `alloc_info` is valid.
        let memory = unsafe { self.device.allocate_memory(&alloc_info, None) }.map_err(|e| {
            // SAFETY: Cleanup handle on allocation failure.
            unsafe { self.device.destroy_buffer(handle, None) };
            format!("vkAllocateMemory failed: {e}")
        })?;
        // SAFETY: `memory` satisfies `req` and is not yet bound.
        if let Err(e) = unsafe { self.device.bind_buffer_memory(handle, memory, 0) } {
            // SAFETY: Cleanup buffer and memory on bind failure.
            unsafe {
                self.device.destroy_buffer(handle, None);
                self.device.free_memory(memory, None);
            }
            return Err(format!("vkBindBufferMemory failed: {e}"));
        }

        let mapped = if matches!(mem, BufferMem::HostUpload | BufferMem::HostReadback) {
            // SAFETY: Memory was allocated with `HOST_VISIBLE`.
            let raw =
                unsafe { self.device.map_memory(memory, 0, size, vk::MemoryMapFlags::empty()) }
                    .map_err(|e| {
                        // SAFETY: Cleanup on map failure.
                        unsafe {
                            self.device.destroy_buffer(handle, None);
                            self.device.free_memory(memory, None);
                        }
                        format!("vkMapMemory failed: {e}")
                    })?;
            NonNull::new(raw.cast::<u8>())
        } else {
            None
        };

        Ok(Buffer {
            handle,
            memory,
            size,
            #[cfg(unix)]
            allocation_size: req.size,
            #[cfg(unix)]
            dedicated: false,
            mapped,
        })
    }

    pub(crate) fn destroy_buffer(&self, buf: Buffer) {
        // SAFETY: `buf` was created on `self.device` and is no longer referenced by the GPU.
        unsafe {
            if buf.mapped.is_some() {
                self.device.unmap_memory(buf.memory);
            }
            self.device.destroy_buffer(buf.handle, None);
            self.device.free_memory(buf.memory, None);
        }
    }

    pub(crate) fn create_image_2d(
        &self,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        aspect: vk::ImageAspectFlags,
    ) -> Result<Image2D, String> {
        let img_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D { width: width.max(1), height: height.max(1), depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: `self.device` is valid.
        let handle = unsafe { self.device.create_image(&img_info, None) }
            .map_err(|e| format!("vkCreateImage failed: {e}"))?;
        // SAFETY: `handle` belongs to `self.device`.
        let req = unsafe { self.device.get_image_memory_requirements(handle) };
        let mem_idx = match self.find_memory_type(
            req.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
            vk::MemoryPropertyFlags::empty(),
        ) {
            Ok(i) => i,
            Err(e) => {
                // SAFETY: Cleanup image on failure.
                unsafe { self.device.destroy_image(handle, None) };
                return Err(e);
            }
        };
        let alloc =
            vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(mem_idx);
        // SAFETY: `alloc` is valid.
        let memory = unsafe { self.device.allocate_memory(&alloc, None) }.map_err(|e| {
            // SAFETY: Cleanup image on failure.
            unsafe { self.device.destroy_image(handle, None) };
            format!("vkAllocateMemory(image) failed: {e}")
        })?;
        // SAFETY: `memory` satisfies `req` and is unbound.
        if let Err(e) = unsafe { self.device.bind_image_memory(handle, memory, 0) } {
            // SAFETY: Cleanup image and memory on bind failure.
            unsafe {
                self.device.destroy_image(handle, None);
                self.device.free_memory(memory, None);
            }
            return Err(format!("vkBindImageMemory failed: {e}"));
        }

        let view_info = vk::ImageViewCreateInfo::default()
            .image(handle)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: aspect,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        // SAFETY: `handle` is bound to `memory`.
        let view = unsafe { self.device.create_image_view(&view_info, None) }.map_err(|e| {
            // SAFETY: Cleanup image and memory on view creation failure.
            unsafe {
                self.device.destroy_image(handle, None);
                self.device.free_memory(memory, None);
            }
            format!("vkCreateImageView failed: {e}")
        })?;

        Ok(Image2D {
            handle,
            view,
            memory,
            width: width.max(1),
            height: height.max(1),
            aspect,
            layout: vk::ImageLayout::UNDEFINED,
        })
    }

    pub(crate) fn destroy_image(&self, img: Image2D) {
        // SAFETY: `img` belongs to `self.device` and is idle.
        unsafe {
            self.device.destroy_image_view(img.view, None);
            self.device.destroy_image(img.handle, None);
            self.device.free_memory(img.memory, None);
        }
    }

    pub(crate) fn create_sampler(
        &self,
        bilinear: bool,
        anisotropy: u8,
    ) -> Result<vk::Sampler, String> {
        let filter = if bilinear { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
        let aniso_enable = self.supports_anisotropy && anisotropy > 1;
        let max_aniso =
            if aniso_enable { f32::from(anisotropy).min(self.max_anisotropy) } else { 1.0 };
        let info = vk::SamplerCreateInfo::default()
            .mag_filter(filter)
            .min_filter(filter)
            .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .anisotropy_enable(aniso_enable)
            .max_anisotropy(max_aniso);
        // SAFETY: `self.device` is valid.
        unsafe { self.device.create_sampler(&info, None) }
            .map_err(|e| format!("vkCreateSampler failed: {e}"))
    }

    pub(crate) fn destroy_sampler(&self, sampler: vk::Sampler) {
        // SAFETY: `sampler` belongs to `self.device`.
        unsafe { self.device.destroy_sampler(sampler, None) };
    }

    pub(crate) fn create_shader_module(
        &self,
        spv_bytes: &[u8],
    ) -> Result<vk::ShaderModule, String> {
        let words = to_words(spv_bytes);
        let info = vk::ShaderModuleCreateInfo::default().code(&words);
        // SAFETY: `words` is a valid aligned SPIR-V stream.
        unsafe { self.device.create_shader_module(&info, None) }
            .map_err(|e| format!("vkCreateShaderModule failed: {e}"))
    }

    pub(crate) fn destroy_shader_module(&self, module: vk::ShaderModule) {
        // SAFETY: `module` belongs to `self.device`.
        unsafe { self.device.destroy_shader_module(module, None) };
    }

    pub(crate) fn create_render_pass(&self) -> Result<vk::RenderPass, String> {
        let attachments = [
            vk::AttachmentDescription::default()
                .format(vk::Format::R8G8B8A8_UNORM)
                .samples(vk::SampleCountFlags::TYPE_1)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::STORE)
                .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .final_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL),
            vk::AttachmentDescription::default()
                .format(self.depth_stencil_format)
                .samples(vk::SampleCountFlags::TYPE_1)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::DONT_CARE)
                .stencil_load_op(vk::AttachmentLoadOp::CLEAR)
                .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .final_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL),
        ];
        let color_ref = vk::AttachmentReference {
            attachment: 0,
            layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        };
        let depth_ref = vk::AttachmentReference {
            attachment: 1,
            layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
        };
        let subpass = vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(std::slice::from_ref(&color_ref))
            .depth_stencil_attachment(&depth_ref);
        let dependency = vk::SubpassDependency::default()
            .src_subpass(vk::SUBPASS_EXTERNAL)
            .dst_subpass(0)
            .src_stage_mask(
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                    | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                    | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS
                    | vk::PipelineStageFlags::COMPUTE_SHADER
                    | vk::PipelineStageFlags::TRANSFER,
            )
            .dst_stage_mask(
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                    | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                    | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
            )
            .src_access_mask(
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE
                    | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE
                    | vk::AccessFlags::SHADER_READ
                    | vk::AccessFlags::SHADER_WRITE
                    | vk::AccessFlags::TRANSFER_READ
                    | vk::AccessFlags::TRANSFER_WRITE,
            )
            .dst_access_mask(
                vk::AccessFlags::COLOR_ATTACHMENT_READ
                    | vk::AccessFlags::COLOR_ATTACHMENT_WRITE
                    | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                    | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
            );
        let rp_info = vk::RenderPassCreateInfo::default()
            .attachments(&attachments)
            .subpasses(std::slice::from_ref(&subpass))
            .dependencies(std::slice::from_ref(&dependency));
        // SAFETY: All slices stay live across `create_render_pass`.
        unsafe { self.device.create_render_pass(&rp_info, None) }
            .map_err(|e| format!("vkCreateRenderPass failed: {e}"))
    }

    pub(crate) fn destroy_render_pass(&self, rp: vk::RenderPass) {
        // SAFETY: `rp` belongs to `self.device`.
        unsafe { self.device.destroy_render_pass(rp, None) };
    }

    pub(crate) fn create_framebuffer(
        &self,
        rp: vk::RenderPass,
        color: &Image2D,
        depth: &Image2D,
    ) -> Result<vk::Framebuffer, String> {
        let views = [color.view, depth.view];
        let info = vk::FramebufferCreateInfo::default()
            .render_pass(rp)
            .attachments(&views)
            .width(color.width)
            .height(color.height)
            .layers(1);
        // SAFETY: `rp` and `views` belong to `self.device`.
        unsafe { self.device.create_framebuffer(&info, None) }
            .map_err(|e| format!("vkCreateFramebuffer failed: {e}"))
    }

    pub(crate) fn destroy_framebuffer(&self, fb: vk::Framebuffer) {
        // SAFETY: `fb` belongs to `self.device`.
        unsafe { self.device.destroy_framebuffer(fb, None) };
    }

    pub(crate) fn create_descriptor_set_layout(
        &self,
        bindings: &[vk::DescriptorSetLayoutBinding<'_>],
    ) -> Result<vk::DescriptorSetLayout, String> {
        let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(bindings);
        // SAFETY: `bindings` outlives this call.
        unsafe { self.device.create_descriptor_set_layout(&info, None) }
            .map_err(|e| format!("vkCreateDescriptorSetLayout failed: {e}"))
    }

    pub(crate) fn destroy_descriptor_set_layout(&self, layout: vk::DescriptorSetLayout) {
        // SAFETY: `layout` belongs to `self.device`.
        unsafe { self.device.destroy_descriptor_set_layout(layout, None) };
    }

    pub(crate) fn create_pipeline_layout(
        &self,
        set_layouts: &[vk::DescriptorSetLayout],
        push_size: u32,
        push_stages: vk::ShaderStageFlags,
    ) -> Result<vk::PipelineLayout, String> {
        let range =
            vk::PushConstantRange::default().stage_flags(push_stages).offset(0).size(push_size);
        let ranges = if push_size > 0 { std::slice::from_ref(&range) } else { &[] };
        let info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(set_layouts)
            .push_constant_ranges(ranges);
        // SAFETY: `set_layouts` and `ranges` outlive this call.
        unsafe { self.device.create_pipeline_layout(&info, None) }
            .map_err(|e| format!("vkCreatePipelineLayout failed: {e}"))
    }

    pub(crate) fn destroy_pipeline_layout(&self, layout: vk::PipelineLayout) {
        // SAFETY: `layout` belongs to `self.device`.
        unsafe { self.device.destroy_pipeline_layout(layout, None) };
    }

    pub(crate) fn destroy_pipeline(&self, pipeline: vk::Pipeline) {
        // SAFETY: `pipeline` belongs to `self.device`.
        unsafe { self.device.destroy_pipeline(pipeline, None) };
    }

    pub(crate) fn alloc_descriptor_set(
        &self,
        layout: vk::DescriptorSetLayout,
    ) -> Result<vk::DescriptorSet, String> {
        let info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.desc_pool)
            .set_layouts(std::slice::from_ref(&layout));
        // SAFETY: `self.desc_pool` and `layout` belong to `self.device`.
        let sets = unsafe { self.device.allocate_descriptor_sets(&info) }
            .map_err(|e| format!("vkAllocateDescriptorSets failed: {e}"))?;
        Ok(sets[0])
    }

    pub(crate) fn free_descriptor_set(&self, set: vk::DescriptorSet) {
        // SAFETY: `self.desc_pool` was created with `FREE_DESCRIPTOR_SET`.
        let _ = unsafe { self.device.free_descriptor_sets(self.desc_pool, &[set]) };
    }

    pub(crate) fn update_tex_fog_set(
        &self,
        set: vk::DescriptorSet,
        image: &Image2D,
        sampler: vk::Sampler,
        fog_ubo: &Buffer,
    ) {
        let img_info = vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(image.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        let buf_info = vk::DescriptorBufferInfo::default()
            .buffer(fog_ubo.handle)
            .offset(0)
            .range(fog_ubo.size);
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(std::slice::from_ref(&img_info)),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .buffer_info(std::slice::from_ref(&buf_info)),
        ];
        // SAFETY: All descriptors and handles stay valid across `update_descriptor_sets`.
        unsafe { self.device.update_descriptor_sets(&writes, &[]) };
    }

    pub(crate) fn update_oit_capture_set(
        &self,
        set: vk::DescriptorSet,
        counter: &Buffer,
        heads: &Buffer,
        nodes: &Buffer,
    ) {
        let b0 = vk::DescriptorBufferInfo::default().buffer(counter.handle).range(counter.size);
        let b1 = vk::DescriptorBufferInfo::default().buffer(heads.handle).range(heads.size);
        let b2 = vk::DescriptorBufferInfo::default().buffer(nodes.handle).range(nodes.size);
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(std::slice::from_ref(&b0)),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(std::slice::from_ref(&b1)),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(std::slice::from_ref(&b2)),
        ];
        // SAFETY: Buffer descriptors are live for this call.
        unsafe { self.device.update_descriptor_sets(&writes, &[]) };
    }

    pub(crate) fn update_oit_resolve_set(
        &self,
        set: vk::DescriptorSet,
        color: &Image2D,
        heads: &Buffer,
        nodes: &Buffer,
    ) {
        let img = vk::DescriptorImageInfo::default()
            .image_view(color.view)
            .image_layout(vk::ImageLayout::GENERAL);
        let b1 = vk::DescriptorBufferInfo::default().buffer(heads.handle).range(heads.size);
        let b2 = vk::DescriptorBufferInfo::default().buffer(nodes.handle).range(nodes.size);
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(std::slice::from_ref(&img)),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(std::slice::from_ref(&b1)),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(std::slice::from_ref(&b2)),
        ];
        // SAFETY: Image and buffer descriptors are live for this call.
        unsafe { self.device.update_descriptor_sets(&writes, &[]) };
    }

    pub(crate) fn update_fxaa_set(&self, set: vk::DescriptorSet, src: &Image2D, dst: &Image2D) {
        let i0 = vk::DescriptorImageInfo::default()
            .image_view(src.view)
            .image_layout(vk::ImageLayout::GENERAL);
        let i1 = vk::DescriptorImageInfo::default()
            .image_view(dst.view)
            .image_layout(vk::ImageLayout::GENERAL);
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(std::slice::from_ref(&i0)),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(std::slice::from_ref(&i1)),
        ];
        // SAFETY: Image views are valid and live for this call.
        unsafe { self.device.update_descriptor_sets(&writes, &[]) };
    }

    pub(crate) fn alloc_present_descriptor_set(
        &self,
        layout: vk::DescriptorSetLayout,
        src: &Image2D,
        out_buf: &Buffer,
    ) -> Result<vk::DescriptorSet, String> {
        let set = self.alloc_descriptor_set(layout)?;
        self.update_present_descriptor_set(set, src, out_buf);
        Ok(set)
    }

    pub(crate) fn update_present_descriptor_set(
        &self,
        set: vk::DescriptorSet,
        src: &Image2D,
        out_buf: &Buffer,
    ) {
        let img = vk::DescriptorImageInfo::default()
            .image_view(src.view)
            .image_layout(vk::ImageLayout::GENERAL);
        let buf = vk::DescriptorBufferInfo::default().buffer(out_buf.handle).range(out_buf.size);
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(std::slice::from_ref(&img)),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(std::slice::from_ref(&buf)),
        ];
        // SAFETY: Image and buffer handles stay valid for this call.
        unsafe { self.device.update_descriptor_sets(&writes, &[]) };
    }

    pub(crate) fn create_compute_pipeline(
        &self,
        spv_bytes: &[u8],
        bindings: &[vk::DescriptorSetLayoutBinding<'_>],
        push_size: u32,
    ) -> Result<ComputePipeline, String> {
        let desc_layout = self.create_descriptor_set_layout(bindings)?;
        let layout =
            self.create_pipeline_layout(&[desc_layout], push_size, vk::ShaderStageFlags::COMPUTE)?;
        let module = self.create_shader_module(spv_bytes)?;
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(module)
            .name(c"main");
        let info = vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout);
        // SAFETY: `module` and `layout` are valid; `module` is destroyed after pipeline creation.
        let res = unsafe {
            self.device.create_compute_pipelines(vk::PipelineCache::null(), &[info], None)
        };
        self.destroy_shader_module(module);
        let pipeline = res.map_err(|(_, e)| format!("vkCreateComputePipelines failed: {e}"))?[0];
        Ok(ComputePipeline { pipeline, layout, desc_layout })
    }

    pub(crate) fn destroy_compute_pipeline(&self, pipe: ComputePipeline) {
        self.destroy_pipeline(pipe.pipeline);
        self.destroy_pipeline_layout(pipe.layout);
        self.destroy_descriptor_set_layout(pipe.desc_layout);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_graphics_pipeline(
        &self,
        kind: GraphicsPipelineKind,
        render_pass: vk::RenderPass,
        layout: vk::PipelineLayout,
        pvr_vert: vk::ShaderModule,
        pvr_frag: vk::ShaderModule,
        oit_frag: vk::ShaderModule,
        modvol_vert: vk::ShaderModule,
        modvol_frag: vk::ShaderModule,
        fullscreen_vert: vk::ShaderModule,
        shadow_frag: vk::ShaderModule,
    ) -> Result<vk::Pipeline, String> {
        let (vert_mod, frag_mod) = match kind {
            GraphicsPipelineKind::Color { .. } => (pvr_vert, pvr_frag),
            GraphicsPipelineKind::OitCapture { .. } => (pvr_vert, oit_frag),
            GraphicsPipelineKind::ModifierParity { .. } => (modvol_vert, modvol_frag),
            GraphicsPipelineKind::ModifierResolve { .. }
            | GraphicsPipelineKind::CheapShadowApply => (fullscreen_vert, shadow_frag),
        };

        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(vert_mod)
                .name(c"main"),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(frag_mod)
                .name(c"main"),
        ];

        let pvr_binding = vk::VertexInputBindingDescription::default()
            .binding(0)
            .stride(std::mem::size_of::<GpuVertex>() as u32)
            .input_rate(vk::VertexInputRate::VERTEX);
        let pvr_attrs = [
            vk::VertexInputAttributeDescription::default()
                .location(0)
                .binding(0)
                .format(vk::Format::R32G32B32A32_SFLOAT)
                .offset(0),
            vk::VertexInputAttributeDescription::default()
                .location(1)
                .binding(0)
                .format(vk::Format::R32G32B32A32_SFLOAT)
                .offset(16),
            vk::VertexInputAttributeDescription::default()
                .location(2)
                .binding(0)
                .format(vk::Format::R32G32B32A32_SFLOAT)
                .offset(32),
            vk::VertexInputAttributeDescription::default()
                .location(3)
                .binding(0)
                .format(vk::Format::R32G32B32A32_SFLOAT)
                .offset(48),
            vk::VertexInputAttributeDescription::default()
                .location(4)
                .binding(0)
                .format(vk::Format::R32G32B32A32_SFLOAT)
                .offset(64),
            vk::VertexInputAttributeDescription::default()
                .location(5)
                .binding(0)
                .format(vk::Format::R32G32B32A32_SFLOAT)
                .offset(80),
        ];

        let mod_binding = vk::VertexInputBindingDescription::default()
            .binding(0)
            .stride(12)
            .input_rate(vk::VertexInputRate::VERTEX);
        let mod_attrs = [vk::VertexInputAttributeDescription::default()
            .location(0)
            .binding(0)
            .format(vk::Format::R32G32B32_SFLOAT)
            .offset(0)];

        let vertex_input = match kind {
            GraphicsPipelineKind::Color { .. } | GraphicsPipelineKind::OitCapture { .. } => {
                vk::PipelineVertexInputStateCreateInfo::default()
                    .vertex_binding_descriptions(std::slice::from_ref(&pvr_binding))
                    .vertex_attribute_descriptions(&pvr_attrs)
            }
            GraphicsPipelineKind::ModifierParity { .. } => {
                vk::PipelineVertexInputStateCreateInfo::default()
                    .vertex_binding_descriptions(std::slice::from_ref(&mod_binding))
                    .vertex_attribute_descriptions(&mod_attrs)
            }
            GraphicsPipelineKind::ModifierResolve { .. }
            | GraphicsPipelineKind::CheapShadowApply => {
                vk::PipelineVertexInputStateCreateInfo::default()
            }
        };

        let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);

        let viewport_state =
            vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);

        let cull_mode = match kind {
            GraphicsPipelineKind::Color { culling, .. }
            | GraphicsPipelineKind::OitCapture { culling }
            | GraphicsPipelineKind::ModifierParity { culling } => map_cull_mode(culling),
            GraphicsPipelineKind::ModifierResolve { .. }
            | GraphicsPipelineKind::CheapShadowApply => vk::CullModeFlags::NONE,
        };

        let rasterizer = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(cull_mode)
            .front_face(vk::FrontFace::CLOCKWISE)
            .line_width(1.0);

        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);

        let depth_stencil = match kind {
            GraphicsPipelineKind::Color {
                depth_mode,
                depth_write,
                mark_shadow_affected,
                two_volume_stencil_test,
                ..
            } => {
                let mut ds = vk::PipelineDepthStencilStateCreateInfo::default()
                    .depth_test_enable(true)
                    .depth_write_enable(depth_write)
                    .depth_compare_op(map_depth_mode(depth_mode));
                if two_volume_stencil_test {
                    let st = vk::StencilOpState::default()
                        .fail_op(vk::StencilOp::KEEP)
                        .pass_op(vk::StencilOp::KEEP)
                        .depth_fail_op(vk::StencilOp::KEEP)
                        .compare_op(vk::CompareOp::EQUAL)
                        .compare_mask(0x02)
                        .write_mask(0x00)
                        .reference(0x02);
                    ds = ds.stencil_test_enable(true).front(st).back(st);
                } else if mark_shadow_affected {
                    let st = vk::StencilOpState::default()
                        .fail_op(vk::StencilOp::KEEP)
                        .pass_op(vk::StencilOp::REPLACE)
                        .depth_fail_op(vk::StencilOp::KEEP)
                        .compare_op(vk::CompareOp::ALWAYS)
                        .compare_mask(0xFF)
                        .write_mask(0x04)
                        .reference(0x04);
                    ds = ds.stencil_test_enable(true).front(st).back(st);
                } else {
                    let st = vk::StencilOpState::default()
                        .fail_op(vk::StencilOp::KEEP)
                        .pass_op(vk::StencilOp::REPLACE)
                        .depth_fail_op(vk::StencilOp::KEEP)
                        .compare_op(vk::CompareOp::ALWAYS)
                        .compare_mask(0xFF)
                        .write_mask(0x04)
                        .reference(0x00);
                    ds = ds.stencil_test_enable(true).front(st).back(st);
                }
                ds
            }
            GraphicsPipelineKind::OitCapture { .. } => {
                vk::PipelineDepthStencilStateCreateInfo::default()
                    .depth_test_enable(true)
                    .depth_write_enable(false)
                    .depth_compare_op(vk::CompareOp::GREATER_OR_EQUAL)
                    .stencil_test_enable(false)
            }
            GraphicsPipelineKind::ModifierParity { .. } => {
                let st = vk::StencilOpState::default()
                    .fail_op(vk::StencilOp::KEEP)
                    .pass_op(vk::StencilOp::INVERT)
                    .depth_fail_op(vk::StencilOp::KEEP)
                    .compare_op(vk::CompareOp::ALWAYS)
                    .compare_mask(0x01)
                    .write_mask(0x01)
                    .reference(0x01);
                vk::PipelineDepthStencilStateCreateInfo::default()
                    .depth_test_enable(true)
                    .depth_write_enable(false)
                    .depth_compare_op(vk::CompareOp::GREATER)
                    .stencil_test_enable(true)
                    .front(st)
                    .back(st)
            }
            GraphicsPipelineKind::ModifierResolve { inclusion } => {
                // Inclusion: test `(stencil & 1) != (0x02 & 1) == 0` (i.e. bit 0 == 1),
                // then REPLACE with `0x02` under write_mask `0x03` (sets bit 1, clears bit 0).
                // Exclusion: test `(stencil & 1) == 1`, then ZERO under write_mask `0x03`.
                let st = vk::StencilOpState::default()
                    .fail_op(vk::StencilOp::KEEP)
                    .pass_op(if inclusion { vk::StencilOp::REPLACE } else { vk::StencilOp::ZERO })
                    .depth_fail_op(vk::StencilOp::KEEP)
                    .compare_op(if inclusion {
                        vk::CompareOp::NOT_EQUAL
                    } else {
                        vk::CompareOp::EQUAL
                    })
                    .compare_mask(0x01)
                    .write_mask(0x03)
                    .reference(if inclusion { 0x02 } else { 0x01 });
                vk::PipelineDepthStencilStateCreateInfo::default()
                    .depth_test_enable(false)
                    .depth_write_enable(false)
                    .stencil_test_enable(true)
                    .front(st)
                    .back(st)
            }
            GraphicsPipelineKind::CheapShadowApply => {
                let st = vk::StencilOpState::default()
                    .fail_op(vk::StencilOp::KEEP)
                    .pass_op(vk::StencilOp::KEEP)
                    .depth_fail_op(vk::StencilOp::KEEP)
                    .compare_op(vk::CompareOp::EQUAL)
                    .compare_mask(0x06)
                    .write_mask(0x00)
                    .reference(0x06);
                vk::PipelineDepthStencilStateCreateInfo::default()
                    .depth_test_enable(false)
                    .depth_write_enable(false)
                    .stencil_test_enable(true)
                    .front(st)
                    .back(st)
            }
        };

        let blend_att = match kind {
            GraphicsPipelineKind::Color { blend: None, .. } => {
                vk::PipelineColorBlendAttachmentState::default()
                    .blend_enable(false)
                    .color_write_mask(vk::ColorComponentFlags::RGBA)
            }
            GraphicsPipelineKind::Color { blend: Some((sf, df)), .. } => {
                vk::PipelineColorBlendAttachmentState::default()
                    .blend_enable(true)
                    .src_color_blend_factor(map_blend_factor(sf, true))
                    .dst_color_blend_factor(map_blend_factor(df, false))
                    .color_blend_op(vk::BlendOp::ADD)
                    .src_alpha_blend_factor(map_blend_factor(sf, true))
                    .dst_alpha_blend_factor(map_blend_factor(df, false))
                    .alpha_blend_op(vk::BlendOp::ADD)
                    .color_write_mask(vk::ColorComponentFlags::RGBA)
            }
            GraphicsPipelineKind::OitCapture { .. }
            | GraphicsPipelineKind::ModifierParity { .. }
            | GraphicsPipelineKind::ModifierResolve { .. } => {
                vk::PipelineColorBlendAttachmentState::default()
                    .blend_enable(false)
                    .color_write_mask(vk::ColorComponentFlags::empty())
            }
            GraphicsPipelineKind::CheapShadowApply => {
                vk::PipelineColorBlendAttachmentState::default()
                    .blend_enable(true)
                    .src_color_blend_factor(vk::BlendFactor::DST_COLOR)
                    .dst_color_blend_factor(vk::BlendFactor::ZERO)
                    .color_blend_op(vk::BlendOp::ADD)
                    .src_alpha_blend_factor(vk::BlendFactor::ZERO)
                    .dst_alpha_blend_factor(vk::BlendFactor::ONE)
                    .alpha_blend_op(vk::BlendOp::ADD)
                    .color_write_mask(vk::ColorComponentFlags::RGBA)
            }
        };

        let color_blend = vk::PipelineColorBlendStateCreateInfo::default()
            .attachments(std::slice::from_ref(&blend_att));
        let dyn_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic_state =
            vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);

        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport_state)
            .rasterization_state(&rasterizer)
            .multisample_state(&multisample)
            .depth_stencil_state(&depth_stencil)
            .color_blend_state(&color_blend)
            .dynamic_state(&dynamic_state)
            .layout(layout)
            .render_pass(render_pass)
            .subpass(0);

        // SAFETY: All pipeline create structs and modules stay valid for this call.
        let pipelines = unsafe {
            self.device.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
        }
        .map_err(|(_, e)| format!("vkCreateGraphicsPipelines failed: {e}"))?;
        Ok(pipelines[0])
    }

    pub(crate) fn begin_slot(&mut self, slot: usize, timeout_ns: u64) -> Result<(), String> {
        self.wait_slot(slot, timeout_ns)?;
        self.active_slot = slot;
        let cmd = self.cmds[slot];
        // SAFETY: `cmd` is not in flight after `wait_slot` succeeded.
        unsafe {
            self.device
                .reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .map_err(|e| format!("vkResetCommandBuffer failed: {e}"))?;
            let begin = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            self.device
                .begin_command_buffer(cmd, &begin)
                .map_err(|e| format!("vkBeginCommandBuffer failed: {e}"))?;
        }
        Ok(())
    }

    pub(crate) fn submit_slot_async(&mut self, slot: usize) -> Result<(), String> {
        let cmd = self.cmds[slot];
        let fence = self.fences[slot];
        // SAFETY: `cmd` was begun by `begin_slot(slot)` and `fence` is idle.
        unsafe {
            self.device
                .end_command_buffer(cmd)
                .map_err(|e| format!("vkEndCommandBuffer failed: {e}"))?;
            self.device.reset_fences(&[fence]).map_err(|e| format!("vkResetFences failed: {e}"))?;
            let submit = vk::SubmitInfo::default().command_buffers(std::slice::from_ref(&cmd));
            self.device
                .queue_submit(self.queue, &[submit], fence)
                .map_err(|e| format!("vkQueueSubmit failed: {e}"))?;
        }
        self.in_flight[slot] = true;
        Ok(())
    }

    pub(crate) fn submit_slot_and_wait(&mut self, slot: usize) -> Result<(), String> {
        self.submit_slot_async(slot)?;
        self.wait_slot(slot, 10_000_000_000)
    }

    #[cfg(unix)]
    pub(crate) fn submit_slot_with_semaphores_async(
        &mut self,
        slot: usize,
        wait_sem: Option<vk::Semaphore>,
        signal_sem: vk::Semaphore,
    ) -> Result<(), String> {
        let cmd = self.cmds[slot];
        let fence = self.fences[slot];
        // SAFETY: `cmd` is recording, `fence` is idle, semaphores belong to `self.device`.
        unsafe {
            self.device
                .end_command_buffer(cmd)
                .map_err(|e| format!("vkEndCommandBuffer failed: {e}"))?;
            self.device.reset_fences(&[fence]).map_err(|e| format!("vkResetFences failed: {e}"))?;
            let wait_stages = [vk::PipelineStageFlags::COMPUTE_SHADER];
            let wait_arr;
            let mut submit = vk::SubmitInfo::default()
                .command_buffers(std::slice::from_ref(&cmd))
                .signal_semaphores(std::slice::from_ref(&signal_sem));
            if let Some(w) = wait_sem {
                wait_arr = [w];
                submit = submit.wait_semaphores(&wait_arr).wait_dst_stage_mask(&wait_stages);
            }
            self.device
                .queue_submit(self.queue, &[submit], fence)
                .map_err(|e| format!("vkQueueSubmit(shared) failed: {e}"))?;
        }
        self.in_flight[slot] = true;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn submit_slot_with_timeline_semaphores_async(
        &mut self,
        slot: usize,
        wait: Option<(vk::Semaphore, u64)>,
        signal: (vk::Semaphore, u64),
    ) -> Result<(), String> {
        let cmd = self.cmds[slot];
        let fence = self.fences[slot];
        // SAFETY: `cmd` is recording, `fence` is idle, timeline semaphores belong to `self.device`.
        unsafe {
            self.device
                .end_command_buffer(cmd)
                .map_err(|e| format!("vkEndCommandBuffer failed: {e}"))?;
            self.device.reset_fences(&[fence]).map_err(|e| format!("vkResetFences failed: {e}"))?;
            let wait_stages = [vk::PipelineStageFlags::COMPUTE_SHADER];
            let signal_sems = [signal.0];
            let signal_vals = [signal.1];
            let wait_sems;
            let wait_vals;
            let mut timeline_info =
                vk::TimelineSemaphoreSubmitInfo::default().signal_semaphore_values(&signal_vals);
            let mut submit = vk::SubmitInfo::default()
                .command_buffers(std::slice::from_ref(&cmd))
                .signal_semaphores(&signal_sems);
            if let Some((w_sem, w_val)) = wait {
                wait_sems = [w_sem];
                wait_vals = [w_val];
                timeline_info = timeline_info.wait_semaphore_values(&wait_vals);
                submit = submit.wait_semaphores(&wait_sems).wait_dst_stage_mask(&wait_stages);
            }
            submit = submit.push_next(&mut timeline_info);
            self.device
                .queue_submit(self.queue, &[submit], fence)
                .map_err(|e| format!("vkQueueSubmit(metal) failed: {e}"))?;
        }
        self.in_flight[slot] = true;
        Ok(())
    }

    pub(crate) fn cmd_update_buffer<T: Copy>(&self, dst: &Buffer, data: &[T]) {
        let byte_len = std::mem::size_of_val(data);
        if byte_len == 0 || byte_len as u64 > dst.size || byte_len > 65536 {
            return;
        }
        // SAFETY: `T: Copy` has valid initialized bytes; `self.active_cmd()` is recording outside a render pass.
        let bytes = unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), byte_len) };
        // SAFETY: `dst` has `TRANSFER_DST` usage and `byte_len` is <= 65536 and a multiple of 4.
        unsafe {
            self.device.cmd_update_buffer(self.active_cmd(), dst.handle, 0, bytes);
        }
    }

    pub(crate) fn cmd_transition_image(
        &self,
        img: &mut Image2D,
        new_layout: vk::ImageLayout,
        src_stage: vk::PipelineStageFlags,
        dst_stage: vk::PipelineStageFlags,
        src_access: vk::AccessFlags,
        dst_access: vk::AccessFlags,
    ) {
        if img.layout == new_layout {
            return;
        }
        let barrier = vk::ImageMemoryBarrier::default()
            .old_layout(img.layout)
            .new_layout(new_layout)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(img.handle)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: img.aspect,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            })
            .src_access_mask(src_access)
            .dst_access_mask(dst_access);
        // SAFETY: `self.active_cmd()` is recording and `img` belongs to `self.device`.
        unsafe {
            self.device.cmd_pipeline_barrier(
                self.active_cmd(),
                src_stage,
                dst_stage,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
        }
        img.layout = new_layout;
    }

    pub(crate) fn cmd_memory_barrier(
        &self,
        src_stage: vk::PipelineStageFlags,
        dst_stage: vk::PipelineStageFlags,
        src_access: vk::AccessFlags,
        dst_access: vk::AccessFlags,
    ) {
        let barrier =
            vk::MemoryBarrier::default().src_access_mask(src_access).dst_access_mask(dst_access);
        // SAFETY: `self.active_cmd()` is currently recording.
        unsafe {
            self.device.cmd_pipeline_barrier(
                self.active_cmd(),
                src_stage,
                dst_stage,
                vk::DependencyFlags::empty(),
                &[barrier],
                &[],
                &[],
            );
        }
    }

    pub(crate) fn cmd_upload_image_2d(&self, staging: &Buffer, dst: &mut Image2D) {
        self.cmd_upload_image_2d_offset(staging, 0, dst);
    }

    pub(crate) fn cmd_upload_image_2d_offset(
        &self,
        staging: &Buffer,
        src_offset: u64,
        dst: &mut Image2D,
    ) {
        let (src_stage, src_access) = match dst.layout {
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => {
                (vk::PipelineStageFlags::FRAGMENT_SHADER, vk::AccessFlags::SHADER_READ)
            }
            vk::ImageLayout::TRANSFER_DST_OPTIMAL => {
                (vk::PipelineStageFlags::TRANSFER, vk::AccessFlags::TRANSFER_WRITE)
            }
            _ => (vk::PipelineStageFlags::TOP_OF_PIPE, vk::AccessFlags::empty()),
        };
        self.cmd_transition_image(
            dst,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            src_stage,
            vk::PipelineStageFlags::TRANSFER,
            src_access,
            vk::AccessFlags::TRANSFER_WRITE,
        );
        let region = vk::BufferImageCopy::default()
            .buffer_offset(src_offset)
            .image_subresource(vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            })
            .image_extent(vk::Extent3D { width: dst.width, height: dst.height, depth: 1 });
        // SAFETY: `staging` is large enough for `src_offset + dst.width * dst.height * 4` bytes.
        unsafe {
            self.device.cmd_copy_buffer_to_image(
                self.active_cmd(),
                staging.handle,
                dst.handle,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
            );
        }
    }

    pub(crate) fn cmd_blit_image_2d(&self, src: &mut Image2D, dst: &mut Image2D) {
        self.cmd_transition_image(
            src,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::TRANSFER,
            vk::AccessFlags::MEMORY_WRITE,
            vk::AccessFlags::TRANSFER_READ,
        );
        self.cmd_transition_image(
            dst,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::TRANSFER,
            vk::AccessFlags::empty(),
            vk::AccessFlags::TRANSFER_WRITE,
        );
        let region = vk::ImageBlit::default()
            .src_subresource(vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            })
            .src_offsets([
                vk::Offset3D { x: 0, y: 0, z: 0 },
                vk::Offset3D { x: src.width as i32, y: src.height as i32, z: 1 },
            ])
            .dst_subresource(vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            })
            .dst_offsets([
                vk::Offset3D { x: 0, y: 0, z: 0 },
                vk::Offset3D { x: dst.width as i32, y: dst.height as i32, z: 1 },
            ]);
        // SAFETY: `src` and `dst` are transitioned to transfer layouts and valid.
        unsafe {
            self.device.cmd_blit_image(
                self.active_cmd(),
                src.handle,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                dst.handle,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
                vk::Filter::LINEAR,
            );
        }
    }

    pub(crate) fn cmd_copy_image_to_buffer(&self, src: &mut Image2D, dst: &Buffer) {
        self.cmd_transition_image(
            src,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::TRANSFER,
            vk::AccessFlags::MEMORY_WRITE,
            vk::AccessFlags::TRANSFER_READ,
        );
        let region = vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            })
            .image_extent(vk::Extent3D { width: src.width, height: src.height, depth: 1 });
        // SAFETY: `dst` buffer has at least `src.width * src.height * 4` bytes.
        unsafe {
            self.device.cmd_copy_image_to_buffer(
                self.active_cmd(),
                src.handle,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                dst.handle,
                &[region],
            );
        }
    }

    pub(crate) fn cmd_push_pvr_constants(&self, layout: vk::PipelineLayout, pc: &PvrPushConstants) {
        // SAFETY: `PvrPushConstants` is `#[repr(C)]` plain data (`112` bytes).
        let bytes = unsafe {
            std::slice::from_raw_parts(
                std::ptr::from_ref(pc).cast::<u8>(),
                std::mem::size_of::<PvrPushConstants>(),
            )
        };
        // SAFETY: `layout` declares matching vertex + fragment push constant range.
        unsafe {
            self.device.cmd_push_constants(
                self.active_cmd(),
                layout,
                vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                0,
                bytes,
            );
        }
    }

    pub(crate) fn cmd_fill_buffer(&self, buf: &Buffer, value: u32) {
        // SAFETY: `self.active_cmd()` is recording and `buf` belongs to `self.device`.
        unsafe {
            self.device.cmd_fill_buffer(self.active_cmd(), buf.handle, 0, vk::WHOLE_SIZE, value);
        }
    }

    pub(crate) fn cmd_begin_render_pass(
        &self,
        render_pass: vk::RenderPass,
        framebuffer: vk::Framebuffer,
        width: u32,
        height: u32,
        clear_color: [f32; 4],
        clear_depth: f32,
    ) {
        let clears = [
            vk::ClearValue { color: vk::ClearColorValue { float32: clear_color } },
            vk::ClearValue {
                depth_stencil: vk::ClearDepthStencilValue { depth: clear_depth, stencil: 0 },
            },
        ];
        let info = vk::RenderPassBeginInfo::default()
            .render_pass(render_pass)
            .framebuffer(framebuffer)
            .render_area(vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: vk::Extent2D { width, height },
            })
            .clear_values(&clears);
        // SAFETY: `render_pass` and `framebuffer` belong to `self.device` and `clears` outlives call.
        unsafe {
            self.device.cmd_begin_render_pass(
                self.active_cmd(),
                &info,
                vk::SubpassContents::INLINE,
            );
        }
    }

    pub(crate) fn cmd_end_render_pass(&self) {
        // SAFETY: `self.active_cmd()` has an active render pass.
        unsafe {
            self.device.cmd_end_render_pass(self.active_cmd());
        }
    }

    pub(crate) fn cmd_set_viewport_scissor(
        &self,
        vp_w: f32,
        vp_h: f32,
        sc_x: i32,
        sc_y: i32,
        sc_w: u32,
        sc_h: u32,
    ) {
        let vp = vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: vp_w,
            height: vp_h,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        let sc = vk::Rect2D {
            offset: vk::Offset2D { x: sc_x, y: sc_y },
            extent: vk::Extent2D { width: sc_w.max(1), height: sc_h.max(1) },
        };
        // SAFETY: `self.active_cmd()` is recording inside a render pass with dynamic viewport & scissor.
        unsafe {
            self.device.cmd_set_viewport(self.active_cmd(), 0, &[vp]);
            self.device.cmd_set_scissor(self.active_cmd(), 0, &[sc]);
        }
    }

    pub(crate) fn cmd_bind_graphics(
        &self,
        pipeline: vk::Pipeline,
        layout: vk::PipelineLayout,
        sets: &[vk::DescriptorSet],
    ) {
        let cmd = self.active_cmd();
        // SAFETY: `pipeline`, `layout`, and `sets` belong to `self.device`.
        unsafe {
            self.device.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipeline);
            if !sets.is_empty() {
                self.device.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::GRAPHICS,
                    layout,
                    0,
                    sets,
                    &[],
                );
            }
        }
    }

    pub(crate) fn cmd_bind_graphics_pipeline(&self, pipeline: vk::Pipeline) {
        // SAFETY: `pipeline` belongs to `self.device` and `self.active_cmd()` is recording.
        unsafe {
            self.device.cmd_bind_pipeline(
                self.active_cmd(),
                vk::PipelineBindPoint::GRAPHICS,
                pipeline,
            );
        }
    }

    pub(crate) fn cmd_bind_graphics_sets(
        &self,
        layout: vk::PipelineLayout,
        sets: &[vk::DescriptorSet],
    ) {
        if sets.is_empty() {
            return;
        }
        // SAFETY: `layout` and `sets` belong to `self.device`.
        unsafe {
            self.device.cmd_bind_descriptor_sets(
                self.active_cmd(),
                vk::PipelineBindPoint::GRAPHICS,
                layout,
                0,
                sets,
                &[],
            );
        }
    }

    pub(crate) fn cmd_bind_vertex_index(&self, vtx: &Buffer, idx: &Buffer) {
        let cmd = self.active_cmd();
        // SAFETY: `vtx` and `idx` belong to `self.device`.
        unsafe {
            self.device.cmd_bind_vertex_buffers(cmd, 0, &[vtx.handle], &[0]);
            self.device.cmd_bind_index_buffer(cmd, idx.handle, 0, vk::IndexType::UINT32);
        }
    }

    pub(crate) fn cmd_bind_vertex_only(&self, vtx: &Buffer) {
        // SAFETY: `vtx` belongs to `self.device`.
        unsafe {
            self.device.cmd_bind_vertex_buffers(self.active_cmd(), 0, &[vtx.handle], &[0]);
        }
    }

    pub(crate) fn cmd_draw_indexed(&self, index_count: u32, first_index: u32) {
        // SAFETY: Bound vertex/index buffers and graphics pipeline are valid for this draw.
        unsafe {
            self.device.cmd_draw_indexed(self.active_cmd(), index_count, 1, first_index, 0, 0);
        }
    }

    pub(crate) fn cmd_draw(&self, vertex_count: u32, first_vertex: u32) {
        // SAFETY: Bound graphics pipeline (and optional vertex buffer) is valid for this draw.
        unsafe {
            self.device.cmd_draw(self.active_cmd(), vertex_count, 1, first_vertex, 0);
        }
    }

    pub(crate) fn cmd_dispatch_compute(
        &self,
        pipe: &ComputePipeline,
        set: vk::DescriptorSet,
        push: &ComputeDimsPush,
        gx: u32,
        gy: u32,
    ) {
        // SAFETY: `ComputeDimsPush` is `#[repr(C)]` plain data (`16` bytes).
        let bytes = unsafe {
            std::slice::from_raw_parts(
                std::ptr::from_ref(push).cast::<u8>(),
                std::mem::size_of::<ComputeDimsPush>(),
            )
        };
        let cmd = self.active_cmd();
        // SAFETY: `pipe` and `set` belong to `self.device` and `cmd` is recording.
        unsafe {
            self.device.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipe.pipeline);
            self.device.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                pipe.layout,
                0,
                &[set],
                &[],
            );
            self.device.cmd_push_constants(
                cmd,
                pipe.layout,
                vk::ShaderStageFlags::COMPUTE,
                0,
                bytes,
            );
            self.device.cmd_dispatch(cmd, gx, gy, 1);
        }
    }

    #[cfg(unix)]
    pub(crate) fn destroy_semaphore(&self, sem: vk::Semaphore) {
        // SAFETY: `sem` belongs to `self.device`.
        unsafe { self.device.destroy_semaphore(sem, None) };
    }

    #[cfg(unix)]
    pub(crate) fn create_exportable_buffer(
        &self,
        size: u64,
    ) -> Result<(Buffer, ExportedHandles), String> {
        use std::os::fd::{FromRawFd, OwnedFd};

        let ext_mem = self
            .ext_mem_fd
            .as_ref()
            .ok_or_else(|| "VK_KHR_external_memory_fd not enabled".to_string())?;
        let ext_sem = self
            .ext_sem_fd
            .as_ref()
            .ok_or_else(|| "VK_KHR_external_semaphore_fd not enabled".to_string())?;

        let size = size.max(256);
        let mut ext_buf = vk::ExternalMemoryBufferCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
        let buf_info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(
                vk::BufferUsageFlags::STORAGE_BUFFER
                    | vk::BufferUsageFlags::TRANSFER_DST
                    | vk::BufferUsageFlags::TRANSFER_SRC,
            )
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .push_next(&mut ext_buf);
        // SAFETY: `self.device` is valid and `ext_buf` outlives the call.
        let handle = unsafe { self.device.create_buffer(&buf_info, None) }
            .map_err(|e| format!("vkCreateBuffer(external) failed: {e}"))?;
        // SAFETY: `handle` belongs to `self.device`.
        let req = unsafe { self.device.get_buffer_memory_requirements(handle) };
        let mem_idx = match self.find_memory_type(
            req.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
            vk::MemoryPropertyFlags::empty(),
        ) {
            Ok(i) => i,
            Err(e) => {
                // SAFETY: Clean up `handle` on error.
                unsafe { self.device.destroy_buffer(handle, None) };
                return Err(e);
            }
        };

        let mut export_alloc = vk::ExportMemoryAllocateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(handle);
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_idx)
            .push_next(&mut export_alloc)
            .push_next(&mut dedicated);
        // SAFETY: Chained structs stay live for `allocate_memory`.
        let memory = unsafe { self.device.allocate_memory(&alloc, None) }.map_err(|e| {
            // SAFETY: Clean up `handle` on allocation failure.
            unsafe { self.device.destroy_buffer(handle, None) };
            format!("vkAllocateMemory(external) failed: {e}")
        })?;
        // SAFETY: `memory` satisfies `req` and is unbound.
        if let Err(e) = unsafe { self.device.bind_buffer_memory(handle, memory, 0) } {
            // SAFETY: Clean up buffer and memory on bind failure.
            unsafe {
                self.device.destroy_buffer(handle, None);
                self.device.free_memory(memory, None);
            }
            return Err(format!("vkBindBufferMemory(external) failed: {e}"));
        }

        let fd_info = vk::MemoryGetFdInfoKHR::default()
            .memory(memory)
            .handle_type(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
        // SAFETY: `memory` was allocated with `OPAQUE_FD` export flag.
        let raw_mem_fd = unsafe { ext_mem.get_memory_fd(&fd_info) }.map_err(|e| {
            // SAFETY: Clean up buffer and memory on fd export failure.
            unsafe {
                self.device.destroy_buffer(handle, None);
                self.device.free_memory(memory, None);
            }
            format!("vkGetMemoryFdKHR failed: {e}")
        })?;
        // SAFETY: Vulkan transferred ownership of `raw_mem_fd` to this process.
        let memory_fd = unsafe { OwnedFd::from_raw_fd(raw_mem_fd) };

        let make_sem = || -> Result<(vk::Semaphore, OwnedFd), String> {
            let mut export_sem = vk::ExportSemaphoreCreateInfo::default()
                .handle_types(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD);
            let sem_info = vk::SemaphoreCreateInfo::default().push_next(&mut export_sem);
            // SAFETY: `self.device` is valid and `export_sem` outlives the call.
            let sem = unsafe { self.device.create_semaphore(&sem_info, None) }
                .map_err(|e| format!("vkCreateSemaphore(external) failed: {e}"))?;
            let get_fd = vk::SemaphoreGetFdInfoKHR::default()
                .semaphore(sem)
                .handle_type(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD);
            // SAFETY: `sem` was created with `OPAQUE_FD` export support.
            let raw_fd = unsafe { ext_sem.get_semaphore_fd(&get_fd) }.map_err(|e| {
                // SAFETY: Clean up `sem` on fd export failure.
                unsafe { self.device.destroy_semaphore(sem, None) };
                format!("vkGetSemaphoreFdKHR failed: {e}")
            })?;
            // SAFETY: Vulkan transferred ownership of `raw_fd` to this process.
            Ok((sem, unsafe { OwnedFd::from_raw_fd(raw_fd) }))
        };

        let (ready_sem, ready_fd) = match make_sem() {
            Ok(p) => p,
            Err(e) => {
                // SAFETY: Clean up buffer and memory on semaphore failure.
                unsafe {
                    self.device.destroy_buffer(handle, None);
                    self.device.free_memory(memory, None);
                }
                return Err(e);
            }
        };
        let (released_sem, released_fd) = match make_sem() {
            Ok(p) => p,
            Err(e) => {
                // SAFETY: Clean up buffer, memory, and `ready_sem` on failure.
                unsafe {
                    self.device.destroy_semaphore(ready_sem, None);
                    self.device.destroy_buffer(handle, None);
                    self.device.free_memory(memory, None);
                }
                return Err(e);
            }
        };

        Ok((
            Buffer {
                handle,
                memory,
                size,
                allocation_size: req.size,
                dedicated: true,
                mapped: None,
            },
            ExportedHandles { memory_fd, ready_sem, ready_fd, released_sem, released_fd },
        ))
    }

    #[cfg(unix)]
    pub(crate) fn create_dmabuf_buffer(
        &self,
        size: u64,
    ) -> Result<(Buffer, std::os::fd::OwnedFd), String> {
        use std::os::fd::{FromRawFd, OwnedFd};

        if !self.can_export_dmabuf {
            return Err("VK_EXT_external_memory_dma_buf not enabled".into());
        }
        let ext_mem = self
            .ext_mem_fd
            .as_ref()
            .ok_or_else(|| "VK_KHR_external_memory_fd not enabled".to_string())?;

        let size = size.max(256);
        let mut ext_buf = vk::ExternalMemoryBufferCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let buf_info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(
                vk::BufferUsageFlags::STORAGE_BUFFER
                    | vk::BufferUsageFlags::TRANSFER_DST
                    | vk::BufferUsageFlags::TRANSFER_SRC,
            )
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .push_next(&mut ext_buf);
        // SAFETY: `self.device` is valid and `ext_buf` outlives the call.
        let handle = unsafe { self.device.create_buffer(&buf_info, None) }
            .map_err(|e| format!("vkCreateBuffer(dmabuf) failed: {e}"))?;
        // SAFETY: `handle` belongs to `self.device`.
        let req = unsafe { self.device.get_buffer_memory_requirements(handle) };
        let mem_idx = match self.find_memory_type(
            req.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
            vk::MemoryPropertyFlags::empty(),
        ) {
            Ok(i) => i,
            Err(e) => {
                // SAFETY: Clean up `handle` on failure.
                unsafe { self.device.destroy_buffer(handle, None) };
                return Err(e);
            }
        };

        let mut export_alloc = vk::ExportMemoryAllocateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(handle);
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_idx)
            .push_next(&mut export_alloc)
            .push_next(&mut dedicated);
        // SAFETY: Chained structs outlive `allocate_memory`.
        let memory = unsafe { self.device.allocate_memory(&alloc, None) }.map_err(|e| {
            // SAFETY: Clean up `handle` on allocation failure.
            unsafe { self.device.destroy_buffer(handle, None) };
            format!("vkAllocateMemory(dmabuf) failed: {e}")
        })?;
        // SAFETY: `memory` satisfies `req` and is unbound.
        if let Err(e) = unsafe { self.device.bind_buffer_memory(handle, memory, 0) } {
            // SAFETY: Clean up buffer and memory on bind failure.
            unsafe {
                self.device.destroy_buffer(handle, None);
                self.device.free_memory(memory, None);
            }
            return Err(format!("vkBindBufferMemory(dmabuf) failed: {e}"));
        }

        let fd_info = vk::MemoryGetFdInfoKHR::default()
            .memory(memory)
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        // SAFETY: `memory` was allocated with `DMA_BUF_EXT` export support.
        let raw_fd = unsafe { ext_mem.get_memory_fd(&fd_info) }.map_err(|e| {
            // SAFETY: Clean up buffer and memory on fd export failure.
            unsafe {
                self.device.destroy_buffer(handle, None);
                self.device.free_memory(memory, None);
            }
            format!("vkGetMemoryFdKHR(dmabuf) failed: {e}")
        })?;
        // SAFETY: Vulkan transferred ownership of `raw_fd` to this process.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

        Ok((
            Buffer {
                handle,
                memory,
                size,
                allocation_size: req.size,
                dedicated: true,
                mapped: None,
            },
            fd,
        ))
    }

    /// Creates a `VkBuffer` backed by an exported `MTLBuffer` plus two
    /// `VkSemaphore`s backed by exported `MTLSharedEvent`s (`VK_EXT_metal_objects`)
    /// for zero-copy Vulkan-to-Metal presentation on macOS.
    #[cfg(target_os = "macos")]
    pub(crate) fn create_metal_exportable_buffer(
        &self,
        size: u64,
    ) -> Result<(Buffer, MetalExportedHandles), String> {
        let ext_metal = self
            .ext_metal
            .as_ref()
            .ok_or_else(|| "VK_EXT_metal_objects not enabled".to_string())?;

        let size = size.max(256);
        let buf_info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(
                vk::BufferUsageFlags::STORAGE_BUFFER
                    | vk::BufferUsageFlags::TRANSFER_DST
                    | vk::BufferUsageFlags::TRANSFER_SRC,
            )
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: `self.device` is valid.
        let handle = unsafe { self.device.create_buffer(&buf_info, None) }
            .map_err(|e| format!("vkCreateBuffer(metal) failed: {e}"))?;
        // SAFETY: `handle` belongs to `self.device`.
        let req = unsafe { self.device.get_buffer_memory_requirements(handle) };

        // Prefer Apple Silicon unified memory (`DEVICE_LOCAL | HOST_VISIBLE | HOST_COHERENT`),
        // falling back to `DEVICE_LOCAL` on discrete Intel Macs.
        let mem_idx = match self.find_memory_type(
            req.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        ) {
            Ok(i) => i,
            Err(e) => {
                // SAFETY: Clean up `handle` on error.
                unsafe { self.device.destroy_buffer(handle, None) };
                return Err(e);
            }
        };
        let is_host_visible = self.mem_props.memory_types[mem_idx as usize]
            .property_flags
            .contains(vk::MemoryPropertyFlags::HOST_VISIBLE);

        let mut export_mem = vk::ExportMetalObjectCreateInfoEXT::default()
            .export_object_type(vk::ExportMetalObjectTypeFlagsEXT::METAL_BUFFER);
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(handle);
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_idx)
            .push_next(&mut export_mem)
            .push_next(&mut dedicated);
        // SAFETY: Chained structs stay live for `allocate_memory`.
        let memory = unsafe { self.device.allocate_memory(&alloc, None) }.map_err(|e| {
            // SAFETY: Clean up `handle` on allocation failure.
            unsafe { self.device.destroy_buffer(handle, None) };
            format!("vkAllocateMemory(metal) failed: {e}")
        })?;
        // SAFETY: `memory` satisfies `req` and is unbound.
        if let Err(e) = unsafe { self.device.bind_buffer_memory(handle, memory, 0) } {
            // SAFETY: Clean up buffer and memory on bind failure.
            unsafe {
                self.device.destroy_buffer(handle, None);
                self.device.free_memory(memory, None);
            }
            return Err(format!("vkBindBufferMemory(metal) failed: {e}"));
        }

        let mapped = if is_host_visible {
            // SAFETY: Memory type has `HOST_VISIBLE` on unified-memory Apple Silicon.
            unsafe { self.device.map_memory(memory, 0, size, vk::MemoryMapFlags::empty()) }
                .ok()
                .and_then(|p| NonNull::new(p.cast::<u8>()))
        } else {
            None
        };

        let make_metal_sem = || -> Result<vk::Semaphore, String> {
            let mut sem_type = vk::SemaphoreTypeCreateInfo::default()
                .semaphore_type(vk::SemaphoreType::TIMELINE)
                .initial_value(0);
            let mut export_sem = vk::ExportMetalObjectCreateInfoEXT::default()
                .export_object_type(vk::ExportMetalObjectTypeFlagsEXT::METAL_SHARED_EVENT);
            let sem_info = vk::SemaphoreCreateInfo::default()
                .push_next(&mut sem_type)
                .push_next(&mut export_sem);
            // SAFETY: `self.device` is valid and chained structs outlive the call.
            unsafe { self.device.create_semaphore(&sem_info, None) }
                .map_err(|e| format!("vkCreateSemaphore(metal) failed: {e}"))
        };

        let ready_sem = match make_metal_sem() {
            Ok(s) => s,
            Err(e) => {
                // SAFETY: Clean up buffer and memory on failure.
                unsafe {
                    if mapped.is_some() {
                        self.device.unmap_memory(memory);
                    }
                    self.device.destroy_buffer(handle, None);
                    self.device.free_memory(memory, None);
                }
                return Err(e);
            }
        };
        let released_sem = match make_metal_sem() {
            Ok(s) => s,
            Err(e) => {
                // SAFETY: Clean up `ready_sem`, buffer, and memory on failure.
                unsafe {
                    self.device.destroy_semaphore(ready_sem, None);
                    if mapped.is_some() {
                        self.device.unmap_memory(memory);
                    }
                    self.device.destroy_buffer(handle, None);
                    self.device.free_memory(memory, None);
                }
                return Err(e);
            }
        };

        let mut buf_export = vk::ExportMetalBufferInfoEXT::default().memory(memory);
        let mut ready_export = vk::ExportMetalSharedEventInfoEXT::default().semaphore(ready_sem);
        let mut released_export =
            vk::ExportMetalSharedEventInfoEXT::default().semaphore(released_sem);
        let mut export_info = vk::ExportMetalObjectsInfoEXT::default()
            .push_next(&mut buf_export)
            .push_next(&mut ready_export)
            .push_next(&mut released_export);
        // SAFETY: `VK_EXT_metal_objects` is enabled and all chained structs outlive this call.
        unsafe { (ext_metal.fp().export_metal_objects_ext)(ext_metal.device(), &mut export_info) };

        let mtl_buffer = NonNull::new(buf_export.mtl_buffer).map(MetalObjectHandle);
        let ready_event = NonNull::new(ready_export.mtl_shared_event).map(MetalObjectHandle);
        let released_event = NonNull::new(released_export.mtl_shared_event).map(MetalObjectHandle);
        let (Some(mtl_buffer), Some(ready_event), Some(released_event)) =
            (mtl_buffer, ready_event, released_event)
        else {
            // SAFETY: Clean up created Vulkan objects when Metal handle export returns null.
            unsafe {
                self.device.destroy_semaphore(released_sem, None);
                self.device.destroy_semaphore(ready_sem, None);
                if mapped.is_some() {
                    self.device.unmap_memory(memory);
                }
                self.device.destroy_buffer(handle, None);
                self.device.free_memory(memory, None);
            }
            return Err(format!(
                "vkExportMetalObjectsEXT returned null Metal handle (mtl_buffer={:?}, ready_event={:?}, released_event={:?})",
                buf_export.mtl_buffer,
                ready_export.mtl_shared_event,
                released_export.mtl_shared_event
            ));
        };

        Ok((
            Buffer { handle, memory, size, allocation_size: req.size, dedicated: true, mapped },
            MetalExportedHandles {
                mtl_buffer,
                ready_sem,
                ready_event,
                released_sem,
                released_event,
            },
        ))
    }

    /// Creates a 2D `R8G8B8A8_UNORM` Vulkan image backed by an exported macOS
    /// `IOSurfaceRef` and `MTLTexture` (`VK_EXT_metal_objects`) for zero-copy
    /// compositor or Metal texture sharing.
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn create_metal_iosurface_image(
        &self,
        width: u32,
        height: u32,
    ) -> Result<(Image2D, MetalObjectHandle, MetalObjectHandle), String> {
        let ext_metal = self
            .ext_metal
            .as_ref()
            .ok_or_else(|| "VK_EXT_metal_objects not enabled".to_string())?;

        let w = width.max(1);
        let h = height.max(1);
        let mut export_ios = vk::ExportMetalObjectCreateInfoEXT::default()
            .export_object_type(vk::ExportMetalObjectTypeFlagsEXT::METAL_IOSURFACE);
        let mut export_tex = vk::ExportMetalObjectCreateInfoEXT::default()
            .export_object_type(vk::ExportMetalObjectTypeFlagsEXT::METAL_TEXTURE);
        let img_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::R8G8B8A8_UNORM)
            .extent(vk::Extent3D { width: w, height: h, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(
                vk::ImageUsageFlags::TRANSFER_DST
                    | vk::ImageUsageFlags::SAMPLED
                    | vk::ImageUsageFlags::STORAGE,
            )
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut export_ios)
            .push_next(&mut export_tex);
        // SAFETY: `self.device` is valid and chained structs outlive `create_image`.
        let handle = unsafe { self.device.create_image(&img_info, None) }
            .map_err(|e| format!("vkCreateImage(iosurface) failed: {e}"))?;
        // SAFETY: `handle` belongs to `self.device`.
        let req = unsafe { self.device.get_image_memory_requirements(handle) };
        let mem_idx = match self.find_memory_type(
            req.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
            vk::MemoryPropertyFlags::empty(),
        ) {
            Ok(i) => i,
            Err(e) => {
                // SAFETY: Clean up `handle` on error.
                unsafe { self.device.destroy_image(handle, None) };
                return Err(e);
            }
        };
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(handle);
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_idx)
            .push_next(&mut dedicated);
        // SAFETY: Chained struct outlives `allocate_memory`.
        let memory = unsafe { self.device.allocate_memory(&alloc, None) }.map_err(|e| {
            // SAFETY: Clean up `handle` on allocation failure.
            unsafe { self.device.destroy_image(handle, None) };
            format!("vkAllocateMemory(iosurface) failed: {e}")
        })?;
        // SAFETY: `memory` satisfies `req` and is unbound.
        if let Err(e) = unsafe { self.device.bind_image_memory(handle, memory, 0) } {
            // SAFETY: Clean up image and memory on bind failure.
            unsafe {
                self.device.destroy_image(handle, None);
                self.device.free_memory(memory, None);
            }
            return Err(format!("vkBindImageMemory(iosurface) failed: {e}"));
        }
        let view_info = vk::ImageViewCreateInfo::default()
            .image(handle)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(vk::Format::R8G8B8A8_UNORM)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        // SAFETY: `handle` is bound and valid.
        let view = unsafe { self.device.create_image_view(&view_info, None) }.map_err(|e| {
            // SAFETY: Clean up image and memory on view failure.
            unsafe {
                self.device.destroy_image(handle, None);
                self.device.free_memory(memory, None);
            }
            format!("vkCreateImageView(iosurface) failed: {e}")
        })?;

        let mut ios_info = vk::ExportMetalIOSurfaceInfoEXT::default().image(handle);
        let mut tex_info = vk::ExportMetalTextureInfoEXT::default()
            .image(handle)
            .plane(vk::ImageAspectFlags::COLOR);
        let mut export_info = vk::ExportMetalObjectsInfoEXT::default()
            .push_next(&mut ios_info)
            .push_next(&mut tex_info);
        // SAFETY: `VK_EXT_metal_objects` is enabled and chained structs outlive the call.
        unsafe { (ext_metal.fp().export_metal_objects_ext)(ext_metal.device(), &mut export_info) };

        let img = Image2D {
            handle,
            view,
            memory,
            width: w,
            height: h,
            aspect: vk::ImageAspectFlags::COLOR,
            layout: vk::ImageLayout::UNDEFINED,
        };
        let (Some(ios_handle), Some(tex_handle)) = (
            NonNull::new(ios_info.io_surface).map(MetalObjectHandle),
            NonNull::new(tex_info.mtl_texture).map(MetalObjectHandle),
        ) else {
            self.destroy_image(img);
            return Err("vkExportMetalObjectsEXT returned null IOSurface/MTLTexture".into());
        };
        Ok((img, ios_handle, tex_handle))
    }
}

impl Drop for VkContext {
    fn drop(&mut self) {
        // SAFETY: Caller has destroyed child resources; wait idle then release core handles.
        unsafe {
            let _ = self.device.device_wait_idle();
            self.device.destroy_descriptor_pool(self.desc_pool, None);
            for fence in self.fences {
                self.device.destroy_fence(fence, None);
            }
            self.device.destroy_command_pool(self.cmd_pool, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

const fn map_depth_mode(mode: DepthMode) -> vk::CompareOp {
    match mode {
        DepthMode::Never => vk::CompareOp::NEVER,
        DepthMode::Less => vk::CompareOp::LESS,
        DepthMode::Equal => vk::CompareOp::EQUAL,
        DepthMode::LessOrEqual => vk::CompareOp::LESS_OR_EQUAL,
        DepthMode::Greater => vk::CompareOp::GREATER,
        DepthMode::NotEqual => vk::CompareOp::NOT_EQUAL,
        DepthMode::GreaterOrEqual => vk::CompareOp::GREATER_OR_EQUAL,
        DepthMode::Always => vk::CompareOp::ALWAYS,
    }
}

const fn map_cull_mode(culling: CullingMode) -> vk::CullModeFlags {
    match culling {
        CullingMode::None | CullingMode::Small => vk::CullModeFlags::NONE,
        // Front face is CLOCKWISE (det > 0 on screen +Y down); BACK = CCW (det < 0).
        CullingMode::NegativeCcw => vk::CullModeFlags::BACK,
        CullingMode::PositiveCw => vk::CullModeFlags::FRONT,
    }
}

const fn map_blend_factor(factor: BlendFactor, is_src: bool) -> vk::BlendFactor {
    match factor {
        BlendFactor::Zero => vk::BlendFactor::ZERO,
        BlendFactor::One => vk::BlendFactor::ONE,
        BlendFactor::OtherColor => {
            if is_src {
                vk::BlendFactor::DST_COLOR
            } else {
                vk::BlendFactor::SRC_COLOR
            }
        }
        BlendFactor::InvOtherColor => {
            if is_src {
                vk::BlendFactor::ONE_MINUS_DST_COLOR
            } else {
                vk::BlendFactor::ONE_MINUS_SRC_COLOR
            }
        }
        BlendFactor::SrcAlpha => vk::BlendFactor::SRC_ALPHA,
        BlendFactor::InvSrcAlpha => vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
        BlendFactor::DstAlpha => vk::BlendFactor::DST_ALPHA,
        BlendFactor::InvDstAlpha => vk::BlendFactor::ONE_MINUS_DST_ALPHA,
    }
}
