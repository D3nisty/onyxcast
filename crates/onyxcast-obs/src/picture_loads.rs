//! Looks at every GIF right before a plugin has libobs load it. The checks
//! in [`crate::pictures`] see the settings a source gets, but the image
//! source and the mask filter also load a file again by themselves when it
//! changes on the disk, and a GIF that is damaged or half written at that
//! moment would hang libobs for ever.
//!
//! The plugins call libobs through their import address table, so the entry
//! for `gs_image_file_ex_init` is replaced by [`load`] once a plugin is
//! opened, before it runs.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;

use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

/// `void gs_image_file_ex_init(gs_image_file_ex_t *image, const char *file,
/// enum gs_image_alpha_mode alpha_mode)`
type Load = unsafe extern "C" fn(*mut c_void, *const c_char, c_int);

/// libobs's own function; `None` if this libobs has none by that name.
fn original() -> Option<Load> {
    static ORIGINAL: OnceLock<Option<Load>> = OnceLock::new();
    *ORIGINAL.get_or_init(|| {
        let name: Vec<u16> = "obs.dll\0".encode_utf16().collect();
        // SAFETY: both names are NUL-terminated; obs.dll stays loaded as
        // long as the program runs, and the signature is the header's.
        unsafe {
            let obs = GetModuleHandleW(name.as_ptr());
            if obs.is_null() {
                return None;
            }
            let found = GetProcAddress(obs, c"gs_image_file_ex_init".as_ptr().cast())?;
            Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                Load,
            >(found))
        }
    })
}

/// Stands in for [`original`]: a damaged GIF loads as no picture at all.
unsafe extern "C" fn load(image: *mut c_void, file: *const c_char, alpha_mode: c_int) {
    let Some(original) = original() else { return };
    let damaged = !file.is_null()
        && std::panic::catch_unwind(|| {
            // SAFETY: a plugin's argument for libobs: a NUL-terminated string.
            let file = unsafe { CStr::from_ptr(file) };
            crate::pictures::refuse_damaged(&file.to_string_lossy())
        })
        .unwrap_or(true);
    let file = if damaged { std::ptr::null() } else { file };
    // SAFETY: the arguments are the plugin's; without a file libobs only
    // empties `image`.
    unsafe { original(image, file, alpha_mode) }
}

/// Has the plugin whose DLL is loaded at `module` load pictures through
/// [`load`]. Returns whether it loads any.
///
/// # Safety
/// `module` must be a loaded DLL none of whose code runs yet besides its
/// `DllMain`.
pub(crate) unsafe fn watch(module: *mut c_void) -> bool {
    let Some(original) = original() else {
        return false;
    };
    // SAFETY: per the contract; `import_addresses` gives the table's
    // pointer-sized, aligned entries inside the loaded DLL.
    unsafe {
        let Some((table, count)) = import_addresses(module.cast()) else {
            return false;
        };
        let mut found = false;
        for i in 0..count {
            let entry = table.add(i);
            if entry.read() != original as usize {
                continue;
            }
            let mut before = 0;
            if VirtualProtect(
                entry.cast(),
                size_of::<usize>(),
                PAGE_READWRITE,
                &mut before,
            ) == 0
            {
                log::warn!("can't watch the pictures a plugin loads");
                return false;
            }
            entry.write(load as *const () as usize);
            VirtualProtect(entry.cast(), size_of::<usize>(), before, &mut before);
            found = true;
        }
        found
    }
}

/// The import address table of the 64-bit DLL loaded at `base`, and how many
/// entries it has. Offsets as in the PE format's specification.
///
/// # Safety
/// `base` must be where a DLL is loaded.
unsafe fn import_addresses(base: *mut u8) -> Option<(*mut usize, usize)> {
    /// Where the optional header has the table's address and size: the 13th
    /// of its data directories, which start at 112.
    const TABLE: usize = 112 + 12 * 8;
    // SAFETY: Windows loaded the DLL, so its headers are whole.
    unsafe {
        if base.is_null() || base.cast::<[u8; 2]>().read() != *b"MZ" {
            return None;
        }
        let header = base.add(base.add(0x3C).cast::<u32>().read() as usize);
        // The signature (4 bytes) and the file header (20) come first.
        let optional = header.add(24);
        if header.cast::<[u8; 4]>().read() != *b"PE\0\0"
            || optional.cast::<u16>().read() != 0x20B
            || optional.add(108).cast::<u32>().read() <= 12
        {
            return None;
        }
        let at = optional.add(TABLE).cast::<u32>().read() as usize;
        let size = optional.add(TABLE + 4).cast::<u32>().read() as usize;
        (at != 0).then(|| (base.add(at).cast(), size / size_of::<usize>()))
    }
}
