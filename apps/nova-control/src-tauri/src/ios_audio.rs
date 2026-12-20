//! iOS audio session operations. Called on the dedicated capture thread, never the UI thread.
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

pub fn request_record_permission() -> Result<(), PermissionError> {
    let (tx, rx) = mpsc::sync_channel(1);
    let callback = RcBlock::new(move |granted: Bool| {
        let _ = tx.send(granted.as_bool());
    });
    unsafe { let _: () = msg_send![session(), requestRecordPermission: &*callback]; }
    match rx.recv_timeout(PERMISSION_TIMEOUT) {
        Ok(true) => Ok(()),
        Ok(false) => Err(PermissionError::Denied),
        Err(_) => Err(PermissionError::Unavailable),
    }
}

pub fn configure_session() -> Result<(), ()> {
    // AVAudioSessionCategoryOptionAllowBluetooth = 1 << 2;
    // AVAudioSessionCategoryOptionDefaultToSpeaker = 1 << 3.
    let session = session();
    let mut error: *mut AnyObject = std::ptr::null_mut();
    unsafe {
        let ok: Bool = msg_send![session, setCategory: ns_string!("AVAudioSessionCategoryPlayAndRecord") withOptions: 12usize error: &mut error];
        if !ok.as_bool() { return Err(()); }
        let ok: Bool = msg_send![session, setMode: ns_string!("AVAudioSessionModeVoiceChat") error: &mut error];
        if !ok.as_bool() { return Err(()); }
        let ok: Bool = msg_send![session, setActive: Bool::YES error: &mut error];
        if !ok.as_bool() { return Err(()); }
    }
    Ok(())
}

pub fn deactivate_session() {
    let mut error: *mut AnyObject = std::ptr::null_mut();
    unsafe { let _: Bool = msg_send![session(), setActive: Bool::NO error: &mut error]; }
}

pub struct ActiveSession;
impl Drop for ActiveSession {
    fn drop(&mut self) { deactivate_session(); }
}
