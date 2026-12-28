//! "Default" is the Mac's own microphone, not the one macOS has as its
//! default: that becomes the headphones' as soon as Bluetooth ones connect.
//! Opening theirs turns their sound down to that of a phone call, and it
//! sounds worse than the Mac's. Whoever wants another microphone still
//! chooses it by its name.
//!
//! OBS' plugin asks macOS for the default input whenever a source uses it
//! (`mac-capture/mac-audio.c`), so that one question is answered here. That
//! covers the mixer, scenes and imported collections alike, and what is
//! saved stays "default". A Mac without a microphone uses macOS' default.

use std::ffi::c_void;

/// `AudioObjectPropertyAddress`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

const fn code(name: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*name)
}

/// `kAudioObjectSystemObject`: what knows all devices.
const SYSTEM: u32 = 1;
const GLOBAL: u32 = code(b"glob");
const INPUT: u32 = code(b"inpt");
/// `kAudioHardwarePropertyDefaultInputDevice`.
const DEFAULT_INPUT: u32 = code(b"dIn ");
/// `kAudioHardwarePropertyDevices`.
const DEVICES: u32 = code(b"dev#");
/// `kAudioDevicePropertyStreams`.
const STREAMS: u32 = code(b"stm#");
/// `kAudioDevicePropertyTransportType` and its `…BuiltIn`.
const TRANSPORT: u32 = code(b"tran");
const BUILT_IN: u32 = code(b"bltn");

type Get = unsafe extern "C" fn(
    object: u32,
    address: *const Address,
    qualifier_size: u32,
    qualifier: *const c_void,
    size: *mut u32,
    data: *mut c_void,
) -> i32;

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyData(
        object: u32,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        data: *mut c_void,
    ) -> i32;
    fn AudioObjectGetPropertyDataSize(
        object: u32,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
    ) -> i32;
}

/// A property that is a list of numbers; empty if there is none.
fn numbers(object: u32, selector: u32, scope: u32) -> Vec<u32> {
    let address = Address {
        selector,
        scope,
        element: 0,
    };
    let mut size = 0;
    // SAFETY: the address and the size live through the call.
    let asked =
        unsafe { AudioObjectGetPropertyDataSize(object, &address, 0, std::ptr::null(), &mut size) };
    if asked != 0 {
        return Vec::new();
    }
    let mut list = vec![0u32; size as usize / 4];
    let mut size = (list.len() * 4) as u32;
    // SAFETY: as above; the list has room for `size` bytes.
    let asked = unsafe {
        AudioObjectGetPropertyData(
            object,
            &address,
            0,
            std::ptr::null(),
            &mut size,
            list.as_mut_ptr().cast(),
        )
    };
    list.truncate(if asked == 0 { size as usize / 4 } else { 0 });
    list
}

/// The Mac's own microphone. Only asks, opens nothing.
fn built_in() -> Option<u32> {
    (numbers(SYSTEM, DEVICES, GLOBAL).into_iter()).find(|&device| {
        numbers(device, TRANSPORT, GLOBAL) == [BUILT_IN]
            && !numbers(device, STREAMS, INPUT).is_empty()
    })
}

/// Stands in for `AudioObjectGetPropertyData`.
unsafe extern "C" fn get(
    object: u32,
    address: *const Address,
    qualifier_size: u32,
    qualifier: *const c_void,
    size: *mut u32,
    data: *mut c_void,
) -> i32 {
    // SAFETY: the arguments are the plugin's, meant for this very function.
    unsafe {
        let asked =
            AudioObjectGetPropertyData(object, address, qualifier_size, qualifier, size, data);
        if asked == 0
            && object == SYSTEM
            && (*address).selector == DEFAULT_INPUT
            && let Some(own) = built_in()
        {
            data.cast::<u32>().write_unaligned(own);
        }
        asked
    }
}

/// Has OBS' audio plugin, loaded as `module`, take the Mac's microphone as
/// the default one.
///
/// # Safety
/// `module` must be a loaded plugin none of whose code runs yet.
pub(crate) unsafe fn prefer_built_in(module: *mut c_void) {
    let (from, to): (Get, Get) = (AudioObjectGetPropertyData, get);
    // SAFETY: per the contract; both have the same type.
    if !unsafe { crate::picture_loads::redirect(module, from as *const (), to as *const ()) } {
        log::warn!("the default microphone is the one of macOS, maybe the headphones'");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_the_macs_own_microphone() {
        // A Mac mini has none.
        let Some(own) = built_in() else {
            return;
        };
        let address = Address {
            selector: DEFAULT_INPUT,
            scope: GLOBAL,
            element: 0,
        };
        let (mut device, mut size) = (0u32, 4u32);
        // SAFETY: all of them live through the call.
        let asked = unsafe {
            get(
                SYSTEM,
                &address,
                0,
                std::ptr::null(),
                &mut size,
                (&raw mut device).cast(),
            )
        };
        assert_eq!((asked, device), (0, own));
        assert_eq!(numbers(device, TRANSPORT, GLOBAL), [BUILT_IN]);
    }
}
