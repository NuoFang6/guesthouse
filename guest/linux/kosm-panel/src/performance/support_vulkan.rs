//! Vulkan support probe shared between Linux (`libvulkan.so.1`) and Windows (`vulkan-1.dll`).
//! Loads the loader at run time, picks the first hardware physical device (else the first), creates
//! a logical device with one queue, reads its `apiVersion` and `deviceName`, and frees everything.

#[cfg(any(target_os = "linux", windows))]
use super::wire::classify;
use super::wire::is_software_name;
#[cfg(any(target_os = "linux", windows))]
use crate::performance::model::Support;

/// `VK_PHYSICAL_DEVICE_TYPE_CPU` from the Vulkan specification.
const VK_PHYSICAL_DEVICE_TYPE_CPU: u32 = 4;

/// Summary of one Vulkan physical device used to pick which one to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DeviceSummary {
    pub api_version: u32,
    pub device_type: u32,
    pub name: String,
}

/// Formats `major.minor` from a Vulkan packed `apiVersion` (7-bit major at bit 22, 10-bit minor at bit 12).
pub(super) fn vulkan_version(api_version: u32) -> String {
    let major = (api_version >> 22) & 0x7f;
    let minor = (api_version >> 12) & 0x3ff;
    format!("{major}.{minor}")
}

/// Picks the first hardware device (not CPU type and not a software name), else the first device.
pub(super) fn pick_device(devices: &[DeviceSummary]) -> Option<usize> {
    if devices.is_empty() {
        return None;
    }
    devices
        .iter()
        .position(|dev| dev.device_type != VK_PHYSICAL_DEVICE_TYPE_CPU && !is_software_name(&dev.name))
        .or(Some(0))
}

/// Reads a NUL-terminated UTF-8 device name from a fixed-size Vulkan buffer.
pub(super) fn c_bytes_to_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

#[cfg(any(target_os = "linux", windows))]
pub(super) fn probe() -> Support {
    native::probe()
}

#[cfg(any(target_os = "linux", windows))]
mod native {
    use super::*;
    use std::ffi::{CStr, c_char, c_void};
    use std::ptr::{null, null_mut};

    const VK_SUCCESS: i32 = 0;
    const VK_INCOMPLETE: i32 = 5;
    const VK_ERROR_INCOMPATIBLE_DRIVER: i32 = -9;

    const VK_STRUCTURE_TYPE_APPLICATION_INFO: u32 = 0;
    const VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO: u32 = 1;
    const VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO: u32 = 2;
    const VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO: u32 = 3;

    const VK_QUEUE_GRAPHICS_BIT: u32 = 1;
    /// Request Vulkan 1.0 on the instance so every 1.x loader succeeds while physical devices still
    /// report their own highest supported `apiVersion`.
    const VK_API_VERSION_1_0: u32 = 1 << 22;

    const MAX_DEVICES: u32 = 64;
    const MAX_QUEUE_FAMILIES: u32 = 64;
    const VK_MAX_PHYSICAL_DEVICE_NAME_SIZE: usize = 256;
    /// `sizeof(VkPhysicalDeviceProperties)` is 824 bytes; pad well past it so the driver never overruns.
    const PROPERTIES_TAIL_PAD: usize = 1024;

    type VkInstance = *mut c_void;
    type VkPhysicalDevice = *mut c_void;
    type VkDevice = *mut c_void;
    type VkResult = i32;

    type PfnGetInstanceProcAddr = unsafe extern "system" fn(VkInstance, *const c_char) -> *const c_void;
    type PfnGetDeviceProcAddr = unsafe extern "system" fn(VkDevice, *const c_char) -> *const c_void;
    type PfnCreateInstance =
        unsafe extern "system" fn(*const VkInstanceCreateInfo, *const c_void, *mut VkInstance) -> VkResult;
    type PfnDestroyInstance = unsafe extern "system" fn(VkInstance, *const c_void);
    type PfnEnumeratePhysicalDevices =
        unsafe extern "system" fn(VkInstance, *mut u32, *mut VkPhysicalDevice) -> VkResult;
    type PfnGetPhysicalDeviceProperties =
        unsafe extern "system" fn(VkPhysicalDevice, *mut VkPhysicalDevicePropertiesBuf);
    type PfnGetPhysicalDeviceQueueFamilyProperties =
        unsafe extern "system" fn(VkPhysicalDevice, *mut u32, *mut VkQueueFamilyProperties);
    type PfnCreateDevice = unsafe extern "system" fn(
        VkPhysicalDevice,
        *const VkDeviceCreateInfo,
        *const c_void,
        *mut VkDevice,
    ) -> VkResult;
    type PfnDestroyDevice = unsafe extern "system" fn(VkDevice, *const c_void);

    #[repr(C)]
    struct VkApplicationInfo {
        s_type: u32,
        p_next: *const c_void,
        p_application_name: *const c_char,
        application_version: u32,
        p_engine_name: *const c_char,
        engine_version: u32,
        api_version: u32,
    }

    #[repr(C)]
    struct VkInstanceCreateInfo {
        s_type: u32,
        p_next: *const c_void,
        flags: u32,
        p_application_info: *const VkApplicationInfo,
        enabled_layer_count: u32,
        pp_enabled_layer_names: *const *const c_char,
        enabled_extension_count: u32,
        pp_enabled_extension_names: *const *const c_char,
    }

    #[repr(C, align(8))]
    struct VkPhysicalDevicePropertiesBuf {
        api_version: u32,
        driver_version: u32,
        vendor_id: u32,
        device_id: u32,
        device_type: u32,
        device_name: [u8; VK_MAX_PHYSICAL_DEVICE_NAME_SIZE],
        _rest: [u8; PROPERTIES_TAIL_PAD],
    }

    const _: () = assert!(size_of::<VkPhysicalDevicePropertiesBuf>() >= 824);
    const _: () = assert!(align_of::<VkPhysicalDevicePropertiesBuf>() >= 8);

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct VkQueueFamilyProperties {
        queue_flags: u32,
        queue_count: u32,
        timestamp_valid_bits: u32,
        min_image_transfer_granularity: [u32; 3],
    }

    #[repr(C)]
    struct VkDeviceQueueCreateInfo {
        s_type: u32,
        p_next: *const c_void,
        flags: u32,
        queue_family_index: u32,
        queue_count: u32,
        p_queue_priorities: *const f32,
    }

    #[repr(C)]
    struct VkDeviceCreateInfo {
        s_type: u32,
        p_next: *const c_void,
        flags: u32,
        queue_create_info_count: u32,
        p_queue_create_infos: *const VkDeviceQueueCreateInfo,
        enabled_layer_count: u32,
        pp_enabled_layer_names: *const *const c_char,
        enabled_extension_count: u32,
        pp_enabled_extension_names: *const *const c_char,
        p_enabled_features: *const c_void,
    }

    #[cfg(target_os = "linux")]
    struct VkLibrary(*mut c_void);

    #[cfg(target_os = "linux")]
    impl VkLibrary {
        fn open() -> Result<Self, Support> {
            // SAFETY: Constant NUL-terminated library name; null return means not installed.
            let handle =
                unsafe { libc::dlopen(c"libvulkan.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if handle.is_null() {
                return Err(Support::Missing("Vulkan loader (libvulkan.so.1) is not installed".to_owned()));
            }
            Ok(Self(handle))
        }

        fn symbol(&self, name: &CStr) -> Option<*const c_void> {
            // SAFETY: `self.0` is an open `dlopen` handle and `name` is NUL-terminated.
            let ptr = unsafe { libc::dlsym(self.0, name.as_ptr()) };
            (!ptr.is_null()).then_some(ptr.cast_const())
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for VkLibrary {
        fn drop(&mut self) {
            // SAFETY: Owned handle opened in `open` and closed once after all Vulkan objects drop.
            unsafe { libc::dlclose(self.0) };
        }
    }

    #[cfg(windows)]
    struct VkLibrary(super::super::windows::Library);

    #[cfg(windows)]
    impl VkLibrary {
        fn open() -> Result<Self, Support> {
            super::super::windows::Library::open(
                "vulkan-1.dll",
                "Vulkan loader (vulkan-1.dll) is not installed",
            )
            .map(Self)
        }

        fn symbol(&self, name: &CStr) -> Option<*const c_void> {
            self.0.symbol(name).ok()
        }
    }

    struct InstanceGuard {
        handle: VkInstance,
        destroy: PfnDestroyInstance,
    }

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            // SAFETY: Valid instance created by `vkCreateInstance`, destroyed once before library unload.
            unsafe { (self.destroy)(self.handle, null()) };
        }
    }

    struct DeviceGuard {
        handle: VkDevice,
        destroy: PfnDestroyDevice,
    }

    impl Drop for DeviceGuard {
        fn drop(&mut self) {
            // SAFETY: Valid logical device created by `vkCreateDevice`, destroyed before its instance.
            unsafe { (self.destroy)(self.handle, null()) };
        }
    }

    fn load_instance_fn<T>(
        get_proc: PfnGetInstanceProcAddr,
        instance: VkInstance,
        name: &CStr,
    ) -> Result<T, Support> {
        // SAFETY: `get_proc` is `vkGetInstanceProcAddr`, `name` is NUL-terminated, and callers pass
        // the exact Vulkan C function pointer type matching `name`.
        let ptr = unsafe { get_proc(instance, name.as_ptr()) };
        if ptr.is_null() {
            return Err(Support::Failed(format!("Vulkan loader is missing {}", name.to_string_lossy())));
        }
        // SAFETY: Non-null function pointer returned for `name` matches `T`, which has pointer size.
        Ok(unsafe { std::mem::transmute_copy::<*const c_void, T>(&ptr) })
    }

    pub(super) fn probe() -> Support {
        match probe_inner() {
            Ok(support) | Err(support) => support,
        }
    }

    fn probe_inner() -> Result<Support, Support> {
        let lib = VkLibrary::open()?;
        let get_proc_ptr = lib
            .symbol(c"vkGetInstanceProcAddr")
            .ok_or_else(|| Support::Failed("Vulkan loader has no vkGetInstanceProcAddr".to_owned()))?;
        // SAFETY: `vkGetInstanceProcAddr` signature matches the Vulkan 1.0 specification.
        let get_instance_proc: PfnGetInstanceProcAddr = unsafe { std::mem::transmute(get_proc_ptr) };

        let create_instance: PfnCreateInstance =
            load_instance_fn(get_instance_proc, null_mut(), c"vkCreateInstance")?;

        let app_info = VkApplicationInfo {
            s_type: VK_STRUCTURE_TYPE_APPLICATION_INFO,
            p_next: null(),
            p_application_name: c"kosm-panel-probe".as_ptr(),
            application_version: 1,
            p_engine_name: null(),
            engine_version: 0,
            api_version: VK_API_VERSION_1_0,
        };
        let create_info = VkInstanceCreateInfo {
            s_type: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
            p_next: null(),
            flags: 0,
            p_application_info: &app_info,
            enabled_layer_count: 0,
            pp_enabled_layer_names: null(),
            enabled_extension_count: 0,
            pp_enabled_extension_names: null(),
        };
        let mut raw_instance: VkInstance = null_mut();
        // SAFETY: Valid `VkInstanceCreateInfo` and output slot; null allocator uses default host memory.
        let res = unsafe { create_instance(&create_info, null(), &mut raw_instance) };
        if res == VK_ERROR_INCOMPATIBLE_DRIVER {
            return Ok(Support::Missing("no Vulkan driver is installed".to_owned()));
        }
        if res != VK_SUCCESS || raw_instance.is_null() {
            return Ok(Support::Failed(format!("vkCreateInstance failed ({res})")));
        }

        let destroy_instance: PfnDestroyInstance =
            load_instance_fn(get_instance_proc, raw_instance, c"vkDestroyInstance")?;
        let instance = InstanceGuard { handle: raw_instance, destroy: destroy_instance };

        let enum_devices: PfnEnumeratePhysicalDevices =
            load_instance_fn(get_instance_proc, instance.handle, c"vkEnumeratePhysicalDevices")?;
        let get_props: PfnGetPhysicalDeviceProperties =
            load_instance_fn(get_instance_proc, instance.handle, c"vkGetPhysicalDeviceProperties")?;
        let get_queues: PfnGetPhysicalDeviceQueueFamilyProperties = load_instance_fn(
            get_instance_proc,
            instance.handle,
            c"vkGetPhysicalDeviceQueueFamilyProperties",
        )?;
        let create_device: PfnCreateDevice =
            load_instance_fn(get_instance_proc, instance.handle, c"vkCreateDevice")?;

        let mut count = 0u32;
        // SAFETY: Valid instance handle and count pointer to query available physical device count.
        let res = unsafe { enum_devices(instance.handle, &mut count, null_mut()) };
        if res != VK_SUCCESS && res != VK_INCOMPLETE {
            return Ok(Support::Failed(format!("vkEnumeratePhysicalDevices failed ({res})")));
        }
        let capped = count.min(MAX_DEVICES);
        if capped == 0 {
            return Ok(Support::Missing("no Vulkan graphics device was found".to_owned()));
        }
        let mut phys_devices = vec![null_mut(); capped as usize];
        let mut actual = capped;
        // SAFETY: `phys_devices` has capacity for `actual` handles.
        let res = unsafe { enum_devices(instance.handle, &mut actual, phys_devices.as_mut_ptr()) };
        if res != VK_SUCCESS && res != VK_INCOMPLETE {
            return Ok(Support::Failed(format!("vkEnumeratePhysicalDevices failed ({res})")));
        }
        phys_devices.truncate((actual as usize).min(phys_devices.len()));
        phys_devices.retain(|p| !p.is_null());

        let summaries: Vec<DeviceSummary> = phys_devices
            .iter()
            .map(|&phys| {
                // SAFETY: All-zero initialization is valid for a raw POD properties buffer.
                let mut props: VkPhysicalDevicePropertiesBuf = unsafe { std::mem::zeroed() };
                // SAFETY: `phys` is a valid physical device and `props` is 8-byte aligned and larger
                // than `sizeof(VkPhysicalDeviceProperties)`.
                unsafe { get_props(phys, &mut props) };
                DeviceSummary {
                    api_version: props.api_version,
                    device_type: props.device_type,
                    name: c_bytes_to_string(&props.device_name),
                }
            })
            .collect();

        let Some(picked_index) = pick_device(&summaries) else {
            return Ok(Support::Missing("no Vulkan graphics device was found".to_owned()));
        };
        let phys = phys_devices[picked_index];
        let picked = &summaries[picked_index];

        let mut q_count = 0u32;
        // SAFETY: Valid physical device handle and count pointer.
        unsafe { get_queues(phys, &mut q_count, null_mut()) };
        let q_capped = q_count.min(MAX_QUEUE_FAMILIES);
        if q_capped == 0 {
            return Ok(Support::Failed("Vulkan device exposes no queue families".to_owned()));
        }
        let mut families = vec![VkQueueFamilyProperties::default(); q_capped as usize];
        let mut q_actual = q_capped;
        // SAFETY: `families` has room for `q_actual` `VkQueueFamilyProperties` entries.
        unsafe { get_queues(phys, &mut q_actual, families.as_mut_ptr()) };
        families.truncate((q_actual as usize).min(families.len()));

        let queue_family_index = families
            .iter()
            .position(|f| f.queue_count > 0 && (f.queue_flags & VK_QUEUE_GRAPHICS_BIT) != 0)
            .or_else(|| families.iter().position(|f| f.queue_count > 0));
        let Some(queue_family_index) = queue_family_index else {
            return Ok(Support::Failed("Vulkan device exposes no usable queues".to_owned()));
        };

        let priority = 1.0f32;
        let queue_info = VkDeviceQueueCreateInfo {
            s_type: VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
            p_next: null(),
            flags: 0,
            queue_family_index: queue_family_index as u32,
            queue_count: 1,
            p_queue_priorities: &priority,
        };
        let device_info = VkDeviceCreateInfo {
            s_type: VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
            p_next: null(),
            flags: 0,
            queue_create_info_count: 1,
            p_queue_create_infos: &queue_info,
            enabled_layer_count: 0,
            pp_enabled_layer_names: null(),
            enabled_extension_count: 0,
            pp_enabled_extension_names: null(),
            p_enabled_features: null(),
        };
        let mut raw_device: VkDevice = null_mut();
        // SAFETY: Valid physical device, queue create info, and output pointer.
        let res = unsafe { create_device(phys, &device_info, null(), &mut raw_device) };
        if res != VK_SUCCESS || raw_device.is_null() {
            return Ok(Support::Failed(format!("vkCreateDevice failed ({res})")));
        }

        let destroy_device: PfnDestroyDevice = if let Ok(get_dev_proc) =
            load_instance_fn::<PfnGetDeviceProcAddr>(
                get_instance_proc,
                instance.handle,
                c"vkGetDeviceProcAddr",
            ) {
            // SAFETY: Valid device handle and NUL-terminated Vulkan function name.
            let ptr = unsafe { get_dev_proc(raw_device, c"vkDestroyDevice".as_ptr()) };
            if !ptr.is_null() {
                // SAFETY: `vkDestroyDevice` pointer matches `PfnDestroyDevice`.
                unsafe { std::mem::transmute::<*const c_void, PfnDestroyDevice>(ptr) }
            } else {
                load_instance_fn(get_instance_proc, instance.handle, c"vkDestroyDevice")?
            }
        } else {
            load_instance_fn(get_instance_proc, instance.handle, c"vkDestroyDevice")?
        };
        let device = DeviceGuard { handle: raw_device, destroy: destroy_device };

        let answer = classify(
            vulkan_version(picked.api_version),
            picked.name.clone(),
            picked.device_type == VK_PHYSICAL_DEVICE_TYPE_CPU,
        );
        drop(device);
        drop(instance);
        drop(lib);
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vulkan_version_unpacks_major_and_minor() {
        let make = |maj: u32, min: u32, patch: u32| (maj << 22) | (min << 12) | patch;
        assert_eq!(vulkan_version(make(1, 4, 341)), "1.4");
        assert_eq!(vulkan_version(make(1, 3, 0)), "1.3");
        assert_eq!(vulkan_version(make(1, 0, 68)), "1.0");
    }

    #[test]
    fn picks_first_hardware_device_else_first() {
        let cpu = DeviceSummary {
            api_version: (1 << 22) | (4 << 12),
            device_type: VK_PHYSICAL_DEVICE_TYPE_CPU,
            name: "llvmpipe (LLVM 19.1.7, 128 bits)".to_owned(),
        };
        let gpu = DeviceSummary {
            api_version: (1 << 22) | (4 << 12),
            device_type: 1, // integrated GPU
            name: "Apple M5".to_owned(),
        };
        let virt = DeviceSummary {
            api_version: (1 << 22) | (3 << 12),
            device_type: 3, // virtual GPU
            name: "KosmicKrisp".to_owned(),
        };
        assert_eq!(pick_device(&[]), None);
        assert_eq!(pick_device(&[cpu.clone(), gpu.clone()]), Some(1));
        assert_eq!(pick_device(&[cpu.clone(), virt.clone()]), Some(1));
        assert_eq!(pick_device(&[cpu]), Some(0));
    }
}
