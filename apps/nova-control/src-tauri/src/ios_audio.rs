//! Shared iOS audio session operations, called on the audio threads.
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2::{class, msg_send, runtime::{AnyObject, Bool}};
use objc2_foundation::ns_string;
use objc2_avf_audio as _;

// Ensure the Objective-C class is linked even though it is accessed dynamically.
#[link(name = "AVFAudio", kind = "framework")]
extern "C" {}

const PERMISSION_TIMEOUT: Duration = Duration::from_secs(120);

fn session() -> *mut AnyObject {
    unsafe { msg_send![class!(AVAudioSession), sharedInstance] }
}

pub enum PermissionError { Denied, Unavailable }

pub fn request_record_permission() -> Result<bool, PermissionError> {
    // AVAudioSessionRecordPermissionUndetermined = 'undt'.
    let permission: usize = unsafe { msg_send![session(), recordPermission] };
    let undetermined = permission == 0x756e6474;
    let (tx, rx) = mpsc::sync_channel(1);
    let callback = RcBlock::new(move |granted: Bool| {
        let _ = tx.send(granted.as_bool());
    });
    unsafe { let _: () = msg_send![session(), requestRecordPermission: &*callback]; }
    match rx.recv_timeout(PERMISSION_TIMEOUT) {
        Ok(true) => Ok(undetermined),
        Ok(false) => Err(PermissionError::Denied),
        Err(_) => Err(PermissionError::Unavailable),
    }
}

fn session_error(step: &str, error: *mut AnyObject) -> String {
    if error.is_null() { return format!("{step}: error desconocido"); }
    unsafe {
        let description: *mut objc2_foundation::NSString = msg_send![error, localizedDescription];
        if description.is_null() { format!("{step}: error desconocido") } else { format!("{step}: {}", &*description) }
    }
}

fn configure_session() -> Result<(), String> {
    // AVAudioSessionCategoryOptionAllowBluetooth = 1 << 2;
    // AVAudioSessionCategoryOptionDefaultToSpeaker = 1 << 3;
    // AVAudioSessionCategoryOptionAllowBluetoothA2DP = 1 << 5.
    let session = session();
    let mut error: *mut AnyObject = std::ptr::null_mut();
    unsafe {
        let ok: Bool = msg_send![session, setCategory: ns_string!("AVAudioSessionCategoryPlayAndRecord") withOptions: 44usize error: &mut error];
        if !ok.as_bool() { return Err(session_error("setCategory", error)); }
        let ok: Bool = msg_send![session, setMode: ns_string!("AVAudioSessionModeVoiceChat") error: &mut error];
        if !ok.as_bool() { return Err(session_error("setMode", error)); }
        let ok: Bool = msg_send![session, setActive: Bool::YES error: &mut error];
        if !ok.as_bool() { return Err(session_error("setActive", error)); }
    }
    Ok(())
}

fn deactivate_session() {
    let mut error: *mut AnyObject = std::ptr::null_mut();
    // AVAudioSessionSetActiveOptionNotifyOthersOnDeactivation = 1.
    unsafe {
        let ok: Bool = msg_send![session(), setActive: Bool::NO withOptions: 1usize error: &mut error];
        if !ok.as_bool() { eprintln!("iOS audio session deactivation failed: {error:?}"); }
    }
}

static REFS: super::audio_session_refs::SessionRefs = super::audio_session_refs::SessionRefs::new();

pub fn acquire_session() -> Result<super::audio_session_refs::SessionGuard<'static>, String> {
    REFS.acquire(configure_session, &deactivate_session)
}

static VOICE_SESSION: std::sync::Mutex<Option<super::audio_session_refs::SessionGuard<'static>>> = std::sync::Mutex::new(None);

pub fn set_voice_enabled(enabled: bool) -> Result<(), String> {
    let mut guard = VOICE_SESSION.lock().unwrap_or_else(|e| e.into_inner());
    if enabled && guard.is_none() { *guard = Some(acquire_session()?); }
    if !enabled { *guard = None; }
    Ok(())
}

pub fn restart_session() -> Result<(), String> {
    REFS.restart(deactivate_session, configure_session)
}

pub fn prepare_playback_route() -> Result<String, String> {
    unsafe {
        let session = session();
        let route: *mut AnyObject = msg_send![session, currentRoute];
        let outputs: *mut AnyObject = msg_send![route, outputs];
        let count: usize = msg_send![outputs, count];
        if count == 1 {
            let port: *mut AnyObject = msg_send![outputs, objectAtIndex: 0usize];
            let kind: *mut AnyObject = msg_send![port, portType];
            let receiver: Bool = msg_send![kind, isEqualToString: ns_string!("Receiver")];
            if receiver.as_bool() {
                let mut error: *mut AnyObject = std::ptr::null_mut();
                // AVAudioSessionPortOverrideSpeaker = 1.
                let ok: Bool = msg_send![session, overrideOutputAudioPort: 1usize error: &mut error];
                if !ok.as_bool() { return Err(format!("iOS audio speaker override failed: {error:?}")); }
            }
        }
        let route: *mut AnyObject = msg_send![session, currentRoute];
        let category: *mut AnyObject = msg_send![session, category];
        let mode: *mut objc2_foundation::NSString = msg_send![session, mode];
        let route_description: *mut objc2_foundation::NSString = msg_send![route, description];
        let category = &*(category as *const objc2_foundation::NSString);
        Ok(format!("category={} mode={} route={}", category, &*mode, &*route_description))
    }
}
