//! Per-user Windows named-pipe transport. The DACL grants only the current token's SID.
use super::{serve_one, Pending, MAX_CALLS, MAX_REQUEST};
use nova_proto::Envelope;
use serde_json::Value;
use std::{io, mem, os::windows::ffi::OsStringExt, ptr, sync::Arc, time::Duration};
use tokio::{io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader}, net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions}, sync::{mpsc, watch}};
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree, ERROR_PIPE_BUSY, HANDLE},
    Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER, SECURITY_ATTRIBUTES},
    Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
    System::{Threading::{GetCurrentProcess, OpenProcessToken}, WindowsProgramming::GetUserNameW},
};

struct Token(HANDLE);
impl Drop for Token { fn drop(&mut self) { unsafe { CloseHandle(self.0); } } }
struct Local(*mut std::ffi::c_void);
impl Drop for Local { fn drop(&mut self) { unsafe { LocalFree(self.0); } } }

fn pipe_name() -> Result<String, String> {
    let mut buffer = vec![0u16; 257];
    let mut size = buffer.len() as u32;
    // SAFETY: buffer is writable for `size` UTF-16 elements; Windows returns a NUL-terminated name.
    if unsafe { GetUserNameW(buffer.as_mut_ptr(), &mut size) } == 0 { return Err(io::Error::last_os_error().to_string()); }
    let name = std::ffi::OsString::from_wide(&buffer[..size.saturating_sub(1) as usize]);
    let name = name.to_str().ok_or("Windows username is not UTF-8")?;
    Ok(format!(r"\\.\pipe\nova-desktop-{name}"))
}

fn current_sid() -> io::Result<String> {
    // SAFETY: all Windows output pointers refer to correctly sized, live storage; the token
    // handle and LocalAlloc string are released by guards, and TOKEN_USER's SID is consumed
    // while the aligned token-information buffer is alive.
    unsafe {
        let mut raw = mem::zeroed();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) == 0 { return Err(io::Error::last_os_error()); }
        let token = Token(raw);
        let mut size = 0u32;
        GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut size);
        if size == 0 { return Err(io::Error::last_os_error()); }
        let mut buffer = vec![0usize; (size as usize).div_ceil(mem::size_of::<usize>())];
        if GetTokenInformation(token.0, TokenUser, buffer.as_mut_ptr().cast(), size, &mut size) == 0 { return Err(io::Error::last_os_error()); }
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut sid = ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut sid) == 0 { return Err(io::Error::last_os_error()); }
        let _owned = Local(sid.cast());
        let mut length = 0;
        while *sid.add(length) != 0 { length += 1; }
        Ok(String::from_utf16_lossy(std::slice::from_raw_parts(sid, length)))
    }
}

fn create_pipe(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    let sid = current_sid()?;
    let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})").encode_utf16().chain(Some(0)).collect();
    // SAFETY: SDDL is NUL-terminated and the descriptor lives through CreateNamedPipe;
    // Windows copies the security descriptor when it creates the pipe. It is then freed.
    unsafe {
        let mut descriptor = ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut descriptor, ptr::null_mut()) == 0 { return Err(io::Error::last_os_error()); }
        let _owned = Local(descriptor);
        let mut attributes = SECURITY_ATTRIBUTES { nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor, bInheritHandle: 0 };
        let mut options = ServerOptions::new();
        options.first_pipe_instance(first).reject_remote_clients(true);
        options.create_with_security_attributes_raw(name, (&mut attributes as *mut SECURITY_ATTRIBUTES).cast())
    }
}

pub(super) fn listen(node: String, outbound: mpsc::Sender<Envelope>, online: watch::Receiver<bool>, pending: Pending) -> Result<tokio::task::JoinHandle<()>, String> {
    listen_named(pipe_name()?, node, outbound, online, pending)
}

fn listen_named(name: String, node: String, outbound: mpsc::Sender<Envelope>, online: watch::Receiver<bool>, pending: Pending) -> Result<tokio::task::JoinHandle<()>, String> {
    let first = create_pipe(&name, true).map_err(|e| e.to_string())?;
    Ok(tokio::spawn(async move {
        let permits = Arc::new(tokio::sync::Semaphore::new(MAX_CALLS));
        let mut server = first;
        loop {
            if let Err(error) = server.connect().await { eprintln!("desktop IPC connect: {error}"); break; }
            let next = match create_pipe(&name, false) { Ok(next) => next, Err(error) => { eprintln!("desktop IPC create: {error}"); break; } };
            let connected = std::mem::replace(&mut server, next);
            let Ok(permit) = permits.clone().try_acquire_owned() else { continue };
            let (node, outbound, online, pending) = (node.clone(), outbound.clone(), online.clone(), pending.clone());
            tokio::spawn(async move { let _permit = permit; serve_one(connected, node, outbound, online, pending).await; });
        }
    }))
}

/// Send one bounded request to the current user's daemon pipe.
pub async fn exchange(request: Value, timeout: Duration) -> Result<Value, String> {
    exchange_named(&pipe_name()?, request, timeout).await
}

async fn exchange_named(name: &str, request: Value, timeout: Duration) -> Result<Value, String> {
    tokio::time::timeout(timeout, async {
        let mut client = loop {
            match ClientOptions::new().open(name) {
                Ok(client) => break client,
                Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => tokio::time::sleep(Duration::from_millis(25)).await,
                Err(error) => return Err(error.to_string()),
            }
        };
        let mut bytes = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        client.write_all(&bytes).await.map_err(|e| e.to_string())?;
        let mut line = Vec::new();
        BufReader::new(client).take(MAX_REQUEST + 1).read_until(b'\n', &mut line).await.map_err(|e| e.to_string())?;
        if line.len() as u64 > MAX_REQUEST || line.last() != Some(&b'\n') { return Err("invalid daemon response".into()); }
        serde_json::from_slice(&line).map_err(|e| e.to_string())
    }).await.map_err(|_| "desktop IPC timed out".to_owned())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_proto::{Message, NodeDesktopResult};
    use serde_json::json;
    use std::{collections::HashMap, sync::Mutex};

    #[tokio::test]
    #[ignore = "requires a Windows user session"]
    async fn live_pipe_round_trip_with_fake_forwarder() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let name = format!(r"\\.\pipe\nova-desktop-test-{}", std::process::id());
            let pending = Arc::new(Mutex::new(HashMap::new()));
            let (outbound, mut calls) = mpsc::channel(1);
            let (_online, state) = watch::channel(true);
            let listener = listen_named(name.clone(), "node".into(), outbound, state, pending.clone()).unwrap();
            let call = tokio::spawn(async move {
                exchange_named(&name, json!({"caller":"agent","op":"wait","args":{"ticket":"t"}}), Duration::from_secs(5)).await.unwrap()
            });
            let envelope = calls.recv().await.unwrap();
            let Message::NodeDesktopCall(request) = envelope.message else { panic!("expected node desktop call") };
            assert_eq!(request.caller, "agent");
            assert_eq!(request.args, json!({"ticket":"t"}));
            let sender = pending.lock().unwrap().remove(&request.call_id).unwrap();
            sender.send(NodeDesktopResult { call_id: request.call_id, ok: true, result: Some(json!({"token":"s"})), error: None }).unwrap();
            assert_eq!(call.await.unwrap(), json!({"ok":true,"result":{"token":"s"}}));
            listener.abort();
        }).await.unwrap();
    }
}
