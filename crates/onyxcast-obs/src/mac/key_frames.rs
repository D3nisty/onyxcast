//! Key frames of Apple's encoders at the same moments in every stream.
//!
//! OBS' plugin only tells an encoder how many seconds may pass between two
//! of them (`mac-videotoolbox/encoder.c`), and it then makes one a frame or
//! two early. How early depends on the frame rate, so with Twitch's
//! Enhanced Broadcasting the quality with half the frame rate soon had its
//! key frames elsewhere than the others, and viewers can only change to
//! another quality where all have one. So they are asked for here, whenever
//! a picture is the first of an interval; the encoder's own limit is moved
//! out of the way.

use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::sync::Mutex;

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFString, CFType};

/// `CMTime`: `value / timescale` seconds.
#[repr(C)]
#[derive(Clone, Copy)]
struct Time {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

type Encode = unsafe extern "C" fn(
    session: *mut c_void,
    picture: *mut c_void,
    at: Time,
    duration: Time,
    options: *const CFDictionary,
    context: *mut c_void,
    info: *mut u32,
) -> c_int;
type Invalidate = unsafe extern "C" fn(session: *mut c_void);

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    static kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration: &'static CFString;
    static kVTCompressionPropertyKey_MaxKeyFrameInterval: &'static CFString;
    static kVTEncodeFrameOptionKey_ForceKeyFrame: &'static CFString;
    fn VTCompressionSessionEncodeFrame(
        session: *mut c_void,
        picture: *mut c_void,
        at: Time,
        duration: Time,
        options: *const CFDictionary,
        context: *mut c_void,
        info: *mut u32,
    ) -> c_int;
    fn VTCompressionSessionInvalidate(session: *mut c_void);
    fn VTSessionSetProperty(session: *mut c_void, key: &CFString, value: &CFType) -> c_int;
    fn VTSessionCopyProperty(
        session: *mut c_void,
        key: &CFString,
        allocator: *const c_void,
        value: *mut c_void,
    ) -> c_int;
}

/// An encoder at work.
struct Rhythm {
    /// Seconds between key frames; 0 leaves them to the encoder.
    interval: i64,
    /// The interval the last picture was in.
    last: Option<i64>,
}

impl Rhythm {
    /// Whether the picture at `at` starts an interval.
    fn starts(&mut self, at: Time) -> bool {
        if self.interval <= 0 || at.timescale <= 0 {
            return false;
        }
        let now = at.value.div_euclid(i64::from(at.timescale) * self.interval);
        self.last.replace(now) != Some(now)
    }
}

static RHYTHMS: Mutex<Option<HashMap<usize, Rhythm>>> = Mutex::new(None);

/// How often the plugin wants key frames, in seconds; from then on the
/// encoder makes none by itself.
///
/// # Safety
/// `session` must be a live compression session without a picture so far.
unsafe fn take_over(session: *mut c_void) -> i64 {
    let mut found: *const CFNumber = std::ptr::null();
    // SAFETY: per the contract; the keys are constants, the value of this one
    // is a number, and we own the copy.
    let interval = unsafe {
        let key = kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration;
        let asked = VTSessionCopyProperty(session, key, std::ptr::null(), (&raw mut found).cast());
        match std::ptr::NonNull::new(found.cast_mut()) {
            Some(number) if asked == 0 => {
                let number = objc2_core_foundation::CFRetained::from_raw(number);
                number.as_f64().unwrap_or(0.0)
            }
            _ => 0.0,
        }
    };
    let whole = interval.round() as i64;
    if whole <= 0 {
        return 0;
    }
    // Twice as long is never reached, but a stream would go on having key
    // frames should the encoder not listen.
    // SAFETY: as above.
    let set = unsafe {
        VTSessionSetProperty(
            session,
            kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration,
            &CFNumber::new_f64(interval * 2.0),
        ) | VTSessionSetProperty(
            session,
            kVTCompressionPropertyKey_MaxKeyFrameInterval,
            &CFNumber::new_i32(i32::MAX),
        )
    };
    if set != 0 {
        log::warn!("the encoder places key frames itself too ({set})");
    }
    whole
}

/// Stands in for `VTCompressionSessionEncodeFrame`.
unsafe extern "C" fn encode(
    session: *mut c_void,
    picture: *mut c_void,
    at: Time,
    duration: Time,
    options: *const CFDictionary,
    context: *mut c_void,
    info: *mut u32,
) -> c_int {
    let starts = RHYTHMS.lock().is_ok_and(|mut rhythms| {
        let rhythms = rhythms.get_or_insert_default();
        let rhythm = rhythms.entry(session as usize).or_insert_with(|| Rhythm {
            // SAFETY: the plugin's session, and this is its first picture.
            interval: unsafe { take_over(session) },
            last: None,
        });
        rhythm.starts(at)
    });
    // The plugin passes no options of its own.
    let force = (starts && options.is_null()).then(|| {
        // SAFETY: a constant of the system.
        let key = unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame };
        CFDictionary::from_slices(&[key], &[CFBoolean::new(true)])
    });
    let options = match &force {
        Some(force) => (&raw const **force).cast(),
        None => options,
    };
    // SAFETY: the arguments are the plugin's, meant for this very function,
    // and the options live through the call.
    unsafe {
        VTCompressionSessionEncodeFrame(session, picture, at, duration, options, context, info)
    }
}

/// Stands in for `VTCompressionSessionInvalidate`: another session may get
/// the same address.
unsafe extern "C" fn invalidate(session: *mut c_void) {
    if let Ok(mut rhythms) = RHYTHMS.lock()
        && let Some(rhythms) = rhythms.as_mut()
    {
        rhythms.remove(&(session as usize));
    }
    // SAFETY: the plugin's argument.
    unsafe { VTCompressionSessionInvalidate(session) }
}

/// Has OBS' plugin for Apple's encoders, loaded as `module`, place its key
/// frames evenly.
///
/// # Safety
/// `module` must be a loaded plugin none of whose code runs yet.
pub(crate) unsafe fn align(module: *mut c_void) {
    let (from, to): (Invalidate, Invalidate) = (VTCompressionSessionInvalidate, invalidate);
    let (from_encode, to_encode): (Encode, Encode) = (VTCompressionSessionEncodeFrame, encode);
    // SAFETY: per the contract; each pair has the same type. Without the
    // first the second would mix up sessions, so it comes first.
    let done = unsafe {
        crate::picture_loads::redirect(module, from as *const (), to as *const ())
            && crate::picture_loads::redirect(
                module,
                from_encode as *const (),
                to_encode as *const (),
            )
    };
    if !done {
        log::warn!("key frames of Apple's encoders are where these want them");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_the_frame_rate_has_the_same_moments() {
        // As the plugin counts: 30 frames a second in steps of 1 or 2.
        let moments = |step: usize, interval| {
            let mut rhythm = Rhythm {
                interval,
                last: None,
            };
            (0..200)
                .step_by(step)
                .filter(|&value| {
                    rhythm.starts(Time {
                        value,
                        timescale: 30,
                        flags: 1,
                        epoch: 0,
                    })
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(moments(1, 2), [0, 60, 120, 180]);
        assert_eq!(moments(2, 2), [0, 60, 120, 180]);
        assert_eq!(moments(1, 0), [0i64; 0]);
    }
}
