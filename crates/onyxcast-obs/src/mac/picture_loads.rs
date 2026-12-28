//! Looks at every GIF right before a plugin has libobs load it
//! (`../picture_loads.rs`), for macOS: the plugins call libobs through
//! tables of addresses, which macOS makes read-only once they are filled in.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::NonNull;

use crate::mac::library;

/// See `../picture_loads.rs`.
type Load = unsafe extern "C" fn(*mut c_void, *const c_char, c_int);

/// libobs's own function.
fn original() -> Load {
    unsafe extern "C" {
        fn gs_image_file_ex_init(image: *mut c_void, file: *const c_char, alpha_mode: c_int);
    }
    gs_image_file_ex_init
}

/// Stands in for [`original`]: a damaged GIF loads as no picture at all.
unsafe extern "C" fn load(image: *mut c_void, file: *const c_char, alpha_mode: c_int) {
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
    unsafe { original()(image, file, alpha_mode) }
}

/// Has the plugin loaded as `module` load pictures through [`load`].
/// Returns whether it loads any.
///
/// # Safety
/// `module` must be a loaded plugin none of whose code runs yet.
pub(crate) unsafe fn watch(module: *mut c_void) -> bool {
    // SAFETY: per the contract, and both are a [`Load`].
    unsafe { redirect(module, original() as *const (), load as *const ()) }
}

/// Has the plugin loaded as `module` call `to` instead of `from`, a function
/// of another library. Returns whether it calls that at all.
///
/// # Safety
/// `module` must be a loaded plugin none of whose code runs yet, and both
/// functions of the same type.
pub(crate) unsafe fn redirect(module: *mut c_void, from: *const (), to: *const ()) -> bool {
    let header = NonNull::new(module)
        .and_then(|m| library::symbol(m, c"obs_module_load"))
        .and_then(header_of);
    let Some(header) = header else {
        return false;
    };
    let mut found = false;
    // SAFETY: per the contract; `tables` gives pointer-sized, aligned entries
    // inside the loaded plugin.
    unsafe {
        for (table, count) in tables(header) {
            for i in 0..count {
                let entry = table.add(i);
                if entry.read() == from as usize {
                    if !write(entry, to as usize) {
                        log::warn!("can't change what a plugin calls");
                        return false;
                    }
                    found = true;
                }
            }
        }
    }
    found
}

/// Where the library with this symbol starts.
fn header_of(symbol: NonNull<c_void>) -> Option<NonNull<u8>> {
    // SAFETY: zeroes are a valid value: four pointers.
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    // SAFETY: looks the address up and writes to `info`.
    let known = unsafe { libc::dladdr(symbol.as_ptr(), &mut info) } != 0;
    NonNull::new(info.dli_fbase.cast()).filter(|_| known)
}

/// Replaces an entry of a read-only table.
///
/// # Safety
/// `entry` must be one of [`tables`]' entries, and `value` a function of the
/// same type as the one there.
unsafe fn write(entry: *mut usize, value: usize) -> bool {
    unsafe extern "C" {
        static mach_task_self_: u32;
        fn mach_vm_protect(task: u32, at: u64, size: u64, max: c_int, protection: c_int) -> c_int;
    }
    const READ: c_int = 1;
    const WRITE: c_int = 2;
    /// The page becomes this process' own.
    const COPY: c_int = 0x10;
    let set = |protection| {
        // SAFETY: of this process' memory, only the entry's page.
        unsafe { mach_vm_protect(mach_task_self_, entry as u64, 8, 0, protection) == 0 }
    };
    if !set(READ | WRITE | COPY) {
        return false;
    }
    // SAFETY: per the contract, and writable now.
    unsafe { entry.write(value) };
    set(READ);
    true
}

/// The tables of addresses from other libraries in the 64-bit library at
/// `header`, and how many entries each has. Offsets as in `mach-o/loader.h`.
///
/// # Safety
/// `header` must be where a library is loaded.
unsafe fn tables(header: NonNull<u8>) -> Vec<(*mut usize, usize)> {
    const MAGIC_64: u32 = 0xFEED_FACF;
    const SEGMENT_64: u32 = 0x19;
    /// `S_NON_LAZY_SYMBOL_POINTERS` and `S_LAZY_SYMBOL_POINTERS`.
    const POINTERS: [u32; 2] = [6, 7];
    let base = header.as_ptr();
    let mut tables = Vec::new();
    // SAFETY: macOS loaded the library, so its headers are whole. Addresses
    // in it count from its first segment's, where the header is.
    unsafe {
        let word = |at: *mut u8| at.cast::<u32>().read_unaligned();
        let long = |at: *mut u8| at.cast::<u64>().read_unaligned();
        if word(base) != MAGIC_64 {
            return tables;
        }
        let mut command = base.add(32);
        let mut first = None;
        for _ in 0..word(base.add(16)) {
            if word(command) == SEGMENT_64 {
                let start = *first.get_or_insert(long(command.add(24)));
                for i in 0..word(command.add(64)) as usize {
                    let section = command.add(72 + i * 80);
                    if POINTERS.contains(&(word(section.add(64)) & 0xFF)) {
                        let at = (long(section.add(32)) - start) as usize;
                        let size = long(section.add(40)) as usize;
                        tables.push((base.add(at).cast(), size / size_of::<usize>()));
                    }
                }
            }
            command = command.add(word(command.add(4)) as usize);
        }
    }
    tables
}
