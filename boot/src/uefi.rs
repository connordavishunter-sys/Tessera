//! Hand-written UEFI bindings: only the tables, protocols and fields the
//! loader uses. Function slots we never call are `usize` placeholders that
//! keep the layout right.

use core::ffi::c_void;
use core::fmt::Write;
use core::ptr::null_mut;

pub type Handle = *mut c_void;
pub type Status = usize;
pub const SUCCESS: Status = 0;
const ERR: Status = 1 << 63;
pub const BUFFER_TOO_SMALL: Status = ERR | 5;

/// A short name for a UEFI status, for error messages.
pub fn status_name(s: Status) -> &'static str {
    match s {
        SUCCESS => "success",
        x if x == ERR | 1 => "load error",
        x if x == ERR | 2 => "invalid parameter",
        x if x == ERR | 3 => "unsupported",
        x if x == ERR | 5 => "buffer too small",
        x if x == ERR | 7 => "device error",
        x if x == ERR | 9 => "out of resources",
        x if x == ERR | 10 => "volume corrupted",
        x if x == ERR | 14 => "not found",
        x if x == ERR | 15 => "access denied",
        _ => "error",
    }
}

#[repr(C)]
pub struct TableHeader {
    pub signature: u64,
    pub revision: u32,
    pub header_size: u32,
    pub crc32: u32,
    pub reserved: u32,
}

#[repr(C)]
pub struct SimpleTextOutput {
    pub reset: usize,
    pub output_string: extern "efiapi" fn(*mut SimpleTextOutput, *const u16) -> Status,
}

#[repr(C)]
pub struct SystemTable {
    pub hdr: TableHeader,
    pub firmware_vendor: *const u16,
    pub firmware_revision: u32,
    pub console_in_handle: Handle,
    pub con_in: *mut c_void,
    pub console_out_handle: Handle,
    pub con_out: *mut SimpleTextOutput,
    pub stderr_handle: Handle,
    pub std_err: *mut c_void,
    pub runtime_services: *mut c_void,
    pub boot_services: *mut BootServices,
    pub number_of_table_entries: usize,
    pub configuration_table: *mut c_void,
}

#[repr(C)]
pub struct BootServices {
    pub hdr: TableHeader,
    pub raise_tpl: usize,
    pub restore_tpl: usize,
    pub allocate_pages: extern "efiapi" fn(u32, u32, usize, *mut u64) -> Status,
    pub free_pages: extern "efiapi" fn(u64, usize) -> Status,
    pub get_memory_map:
        extern "efiapi" fn(*mut usize, *mut u8, *mut usize, *mut usize, *mut u32) -> Status,
    pub allocate_pool: usize,
    pub free_pool: usize,
    pub create_event: usize,
    pub set_timer: usize,
    pub wait_for_event: usize,
    pub signal_event: usize,
    pub close_event: usize,
    pub check_event: usize,
    pub install_protocol_interface: usize,
    pub reinstall_protocol_interface: usize,
    pub uninstall_protocol_interface: usize,
    pub handle_protocol: extern "efiapi" fn(Handle, *const Guid, *mut *mut c_void) -> Status,
    pub reserved: usize,
    pub register_protocol_notify: usize,
    pub locate_handle: usize,
    pub locate_device_path: usize,
    pub install_configuration_table: usize,
    pub load_image: usize,
    pub start_image: usize,
    pub exit: usize,
    pub unload_image: usize,
    pub exit_boot_services: extern "efiapi" fn(Handle, usize) -> Status,
    pub get_next_monotonic_count: usize,
    pub stall: usize,
    pub set_watchdog_timer: extern "efiapi" fn(usize, u64, usize, *const u16) -> Status,
    pub connect_controller: usize,
    pub disconnect_controller: usize,
    pub open_protocol: usize,
    pub close_protocol: usize,
    pub open_protocol_information: usize,
    pub protocols_per_handle: usize,
    pub locate_handle_buffer: usize,
    pub locate_protocol: extern "efiapi" fn(*const Guid, *mut c_void, *mut *mut c_void) -> Status,
}

#[repr(C)]
#[derive(PartialEq, Eq)]
pub struct Guid(pub u32, pub u16, pub u16, pub [u8; 8]);

/// An entry of the system table's configuration table.
#[repr(C)]
pub struct ConfigurationTable {
    pub vendor_guid: Guid,
    pub vendor_table: *const c_void,
}

pub const ACPI_20_TABLE_GUID: Guid =
    Guid(0x8868e871, 0xe4f1, 0x11d3, [0xbc, 0x22, 0x00, 0x80, 0xc7, 0x3c, 0x88, 0x81]);
pub const ACPI_10_TABLE_GUID: Guid =
    Guid(0xeb9d2d30, 0x2d88, 0x11d3, [0x9a, 0x16, 0x00, 0x90, 0x27, 0x3f, 0xc1, 0x4d]);

/// The ACPI RSDP's physical address from the configuration table: the ACPI
/// 2.0+ one if the firmware lists it, else ACPI 1.0's, else 0.
pub fn find_rsdp() -> u64 {
    let st = unsafe { &*ST };
    let tables = unsafe {
        core::slice::from_raw_parts(st.configuration_table as *const ConfigurationTable, st.number_of_table_entries)
    };
    let find = |g: &Guid| tables.iter().find(|t| t.vendor_guid == *g).map(|t| t.vendor_table as u64);
    find(&ACPI_20_TABLE_GUID).or_else(|| find(&ACPI_10_TABLE_GUID)).unwrap_or(0)
}

pub const GOP_GUID: Guid =
    Guid(0x9042a9de, 0x23dc, 0x4a38, [0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a]);
pub const LOADED_IMAGE_GUID: Guid =
    Guid(0x5b1b31a1, 0x9562, 0x11d2, [0x8e, 0x3f, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b]);
pub const SIMPLE_FS_GUID: Guid =
    Guid(0x964e5b22, 0x6459, 0x11d2, [0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b]);
pub const FILE_INFO_GUID: Guid =
    Guid(0x09576e92, 0x6d3f, 0x11d2, [0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b]);

#[repr(C)]
pub struct GraphicsOutput {
    pub query_mode: usize,
    pub set_mode: usize,
    pub blt: usize,
    pub mode: *const GopMode,
}

#[repr(C)]
pub struct GopMode {
    pub max_mode: u32,
    pub mode: u32,
    pub info: *const GopModeInfo,
    pub size_of_info: usize,
    pub frame_buffer_base: u64,
    pub frame_buffer_size: usize,
}

#[repr(C)]
pub struct GopModeInfo {
    pub version: u32,
    pub horizontal_resolution: u32,
    pub vertical_resolution: u32,
    pub pixel_format: u32,
    pub pixel_information: [u32; 4],
    pub pixels_per_scan_line: u32,
}

#[repr(C)]
pub struct LoadedImage {
    pub revision: u32,
    pub parent_handle: Handle,
    pub system_table: *mut SystemTable,
    /// The device (here: the ESP's partition) this image was loaded from.
    pub device_handle: Handle,
    pub file_path: *const c_void,
    pub reserved: *const c_void,
    pub load_options_size: u32,
    pub load_options: *const c_void,
    /// Where the firmware put this program, and its size in bytes.
    pub image_base: *const c_void,
    pub image_size: u64,
    // ... more fields we don't use.
}

#[repr(C)]
pub struct SimpleFileSystem {
    pub revision: u64,
    pub open_volume: extern "efiapi" fn(*mut SimpleFileSystem, *mut *mut File) -> Status,
}

#[repr(C)]
pub struct File {
    pub revision: u64,
    pub open: extern "efiapi" fn(*mut File, *mut *mut File, *const u16, u64, u64) -> Status,
    pub close: extern "efiapi" fn(*mut File) -> Status,
    pub delete: usize,
    pub read: extern "efiapi" fn(*mut File, *mut usize, *mut u8) -> Status,
    pub write: usize,
    pub get_position: usize,
    pub set_position: usize,
    pub get_info: extern "efiapi" fn(*mut File, *const Guid, *mut usize, *mut u8) -> Status,
}

pub const FILE_MODE_READ: u64 = 1;
/// EFI_FILE_INFO: Size, FileSize, PhysicalSize (u64 each), three 16-byte
/// EFI_TIMEs, Attribute (u64), then the NUL-terminated UTF-16 FileName.
pub const FILE_INFO_FILE_SIZE: usize = 8;
pub const FILE_INFO_ATTRIBUTE: usize = 72;
pub const FILE_INFO_NAME: usize = 80;
pub const FILE_DIRECTORY: u64 = 0x10;

#[repr(C)]
pub struct MemoryDescriptor {
    pub kind: u32,
    pub _pad: u32,
    pub physical_start: u64,
    pub virtual_start: u64,
    pub number_of_pages: u64,
    pub attribute: u64,
}

pub const ALLOCATE_MAX_ADDRESS: u32 = 1;
pub const LOADER_DATA: u32 = 2;

// ---------------------------------------------------------------------------
// Global system table and console (only valid before ExitBootServices)
// ---------------------------------------------------------------------------

pub static mut ST: *mut SystemTable = null_mut();

pub fn bs() -> &'static BootServices {
    unsafe {
        let st = ST;
        assert!(!st.is_null(), "boot services are gone");
        &*(*st).boot_services
    }
}

pub struct Con;

impl Write for Con {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        unsafe {
            let st = ST;
            if st.is_null() {
                return Ok(());
            }
            let out = (*st).con_out;
            let mut buf = [0u16; 128];
            let mut i = 0;
            for c in s.chars() {
                if c == '\n' {
                    buf[i] = '\r' as u16;
                    i += 1;
                }
                buf[i] = if (c as u32) < 0x10000 { c as u16 } else { '?' as u16 };
                i += 1;
                if i >= buf.len() - 3 {
                    buf[i] = 0;
                    ((*out).output_string)(out, buf.as_ptr());
                    i = 0;
                }
            }
            buf[i] = 0;
            ((*out).output_string)(out, buf.as_ptr());
        }
        Ok(())
    }
}

pub fn halt() -> ! {
    loop {
        unsafe { core::arch::asm!("cli; hlt") };
    }
}
