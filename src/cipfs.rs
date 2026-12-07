//! Thin, safe wrapper over the `cipfs-sys` FFI (libipfs.a — the c-ipfs
//! embed archive). ALL unsafety in the crate is concentrated in this module;
//! callers get plain Rust types and RAII handles.
//!
//! Ownership follows `include/ipfs/ffi/ffi.h`: `char*` returns are freed
//! with `ipfs_ffi_free_string`, buffers with `ipfs_ffi_free_buffer`;
//! `ipfs_ffi_last_error`/`ipfs_ffi_version` return borrowed statics and are
//! never freed.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::path::Path;

use anyhow::{Context, Result, bail};

/// An online c-ipfs node booted from a repo path.
pub struct Node {
    handle: u64,
}

/// A pubsub subscription; unsubscribes on drop.
pub struct Subscription {
    handle: u64,
}

/// Take ownership of an FFI string, copy it out, free it.
/// Returns None on NULL (the FFI signals errors with NULL + last_error).
unsafe fn take_string(p: *mut c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { cipfs_sys::ipfs_ffi_free_string(p) };
    Some(s)
}

/// Borrowed static error text — never freed.
fn last_error() -> String {
    let p = unsafe { cipfs_sys::ipfs_ffi_last_error() };
    if p.is_null() {
        return "unknown FFI error".to_string();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

fn cstring(s: &str) -> Result<CString> {
    CString::new(s).with_context(|| "string contains an interior NUL byte")
}

/// libipfs version string (borrowed static).
pub fn version() -> String {
    let p = unsafe { cipfs_sys::ipfs_ffi_version() };
    if p.is_null() {
        return "unknown".to_string();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// Initialize a repo when the path does not look initialized yet.
/// No-op when a config already exists.
pub fn init_repo_if_needed(path: &Path) -> Result<()> {
    if path.join("config").exists() {
        return Ok(());
    }
    let c_path = cstring(&path.to_string_lossy())?;
    let rc = unsafe { cipfs_sys::ipfs_ffi_init_repo_networked(c_path.as_ptr()) };
    if rc != 0 {
        bail!("ipfs_ffi_init_repo_networked({}): {rc}: {}", path.display(), last_error());
    }
    Ok(())
}

/// Initialize a fresh repo with an explicit Swarm/API port (TCP only).
/// `ipfs_ffi_init_repo_with_config` runs the normal init first, then
/// overlays the given keys — Bootstrap and everything else keep defaults.
pub fn init_repo_with_ports(path: &Path, swarm_port: u16, api_port: u16) -> Result<()> {
    let c_path = cstring(&path.to_string_lossy())?;
    let config = format!(
        "{{\"Addresses\":{{\"Swarm\":[\"/ip4/0.0.0.0/tcp/{swarm_port}\"],\
         \"API\":\"/ip4/127.0.0.1/tcp/{api_port}\"}}}}"
    );
    let c_config = cstring(&config)?;
    let rc =
        unsafe { cipfs_sys::ipfs_ffi_init_repo_with_config(c_path.as_ptr(), c_config.as_ptr()) };
    if rc != 0 {
        bail!(
            "ipfs_ffi_init_repo_with_config({}): {rc}: {}",
            path.display(),
            last_error()
        );
    }
    Ok(())
}

/// Redirect fd 1 to /dev/null until dropped (restores the original).
/// The c-ipfs init path prints its banner ("initializing ipfs node…") to
/// stdout; holding this across repo init + node start keeps our stdout
/// JSON-clean. Pair with [`flush_c_streams`] before dropping so buffered
/// C stdio output is discarded while still redirected.
#[cfg(unix)]
pub struct StdoutSilencer {
    saved: Option<std::os::unix::io::RawFd>,
}

#[cfg(unix)]
impl StdoutSilencer {
    pub fn silence() -> Self {
        // SAFETY: plain dup/dup2/open/close on valid fds; callers must not
        // write to Rust stdout while the redirect is armed.
        let saved = unsafe { libc::dup(1) };
        if saved == -1 {
            return Self { saved: None };
        }
        let devnull = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY) };
        if devnull == -1 {
            unsafe { libc::close(saved) };
            return Self { saved: None };
        }
        unsafe {
            libc::dup2(devnull, 1);
            libc::close(devnull);
        }
        Self { saved: Some(saved) }
    }
}

#[cfg(unix)]
impl Drop for StdoutSilencer {
    fn drop(&mut self) {
        if let Some(saved) = self.saved {
            // SAFETY: restore fd 1 to the duplicated original.
            unsafe {
                libc::dup2(saved, 1);
                libc::close(saved);
            }
        }
    }
}

#[cfg(not(unix))]
pub struct StdoutSilencer;

#[cfg(not(unix))]
impl StdoutSilencer {
    pub fn silence() -> Self {
        Self
    }
}

/// Flush all C stdio streams so buffered banner output is written while the
/// silencer (if any) is still armed. No-op on non-unix.
#[cfg(unix)]
pub fn flush_c_streams() {
    // SAFETY: fflush(NULL) is always safe.
    unsafe {
        libc::fflush(std::ptr::null_mut());
    }
}

/// Flush all C stdio streams so buffered banner output is written while the
/// silencer (if any) is still armed. No-op on non-unix.
#[cfg(not(unix))]
pub fn flush_c_streams() {}

/// Redirect the c-ipfs v2 logger (stdout by default — see
/// c-libp2p/v2/src/utils/logger.c) away from stdout so comms' JSON output
/// stays clean. The symbol ships in the same libipfs.a as the ipfs_ffi_*
/// bindings but is not part of the cipfs-sys binding surface, so it is
/// declared here in the consumer crate. Intentionally never closed —
/// process-lifetime. Set GNOSTR_COMMS_DEBUG=1 to mirror protocol logs to
/// stderr instead of discarding them.
#[cfg(unix)]
pub fn silence_v2_logger() {
    unsafe extern "C" {
        fn libp2p_v2_logger_set_stream(stream: *mut std::ffi::c_void);
    }
    let to_stderr = std::env::var_os("GNOSTR_COMMS_DEBUG").is_some_and(|v| !v.is_empty());
    let mode = if to_stderr { c"w".as_ptr() } else { c"a".as_ptr() };
    let path = if to_stderr { c"/dev/stderr".as_ptr() } else { c"/dev/null".as_ptr() };
    // SAFETY: fopen on a literal path; the handle is intentionally leaked
    // (redirect stays armed for the life of the process).
    unsafe {
        let f = libc::fopen(path, mode);
        if !f.is_null() {
            libp2p_v2_logger_set_stream(f.cast());
        }
    }
}

#[cfg(not(unix))]
pub fn silence_v2_logger() {}

/// Parse a kubo-shaped string list: `{"Strings":[...]}` or a plain array.
fn parse_string_list(json_str: &str) -> Result<Vec<String>> {
    let v: serde_json::Value =
        serde_json::from_str(json_str).with_context(|| "parsing JSON string list")?;
    let arr = if let Some(a) = v.as_array() {
        a
    } else if let Some(a) = v.get("Strings").and_then(serde_json::Value::as_array) {
        a
    } else {
        bail!("unexpected JSON shape for string list: {json_str}");
    };
    Ok(arr
        .iter()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect())
}

impl Node {
    /// Boot a node from `path`. `online = true` joins the libp2p swarm
    /// (required for pubsub); `false` is repo-local only.
    pub fn start(path: &Path, online: bool) -> Result<Self> {
        let c_path = cstring(&path.to_string_lossy())?;
        let handle = unsafe { cipfs_sys::ipfs_ffi_node_start(c_path.as_ptr(), u8::from(online)) };
        if handle == 0 {
            bail!("ipfs_ffi_node_start({}): {}", path.display(), last_error());
        }
        Ok(Self { handle })
    }

    pub fn peer_id(&self) -> Result<String> {
        // SAFETY: handle is live; returned char* is freed inside take_string.
        let s = unsafe { take_string(cipfs_sys::ipfs_ffi_node_peer_id(self.handle)) };
        s.with_context(|| format!("ipfs_ffi_node_peer_id: {}", last_error()))
    }

    /// Swarm listen address specs from the repo config, one per line
    /// (`/ip4/0.0.0.0/…` = all interfaces). Newline-separated, NOT JSON.
    pub fn listening_addrs(&self) -> Result<Vec<String>> {
        // SAFETY: handle is live; returned char* is freed inside take_string.
        let s = unsafe { take_string(cipfs_sys::ipfs_ffi_node_listening_addrs(self.handle)) }
            .with_context(|| format!("ipfs_ffi_node_listening_addrs: {}", last_error()))?;
        Ok(s.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect())
    }

    /// Dial a peer multiaddr (e.g. `/ip4/1.2.3.4/tcp/4001/p2p/<peer_id>`).
    pub fn connect(&self, addr: &str) -> Result<()> {
        let c_addr = cstring(addr)?;
        let rc = unsafe { cipfs_sys::ipfs_ffi_node_connect(self.handle, c_addr.as_ptr()) };
        if rc != 0 {
            bail!("ipfs_ffi_node_connect({addr}): {rc}: {}", last_error());
        }
        Ok(())
    }

    /// Publish one message on a gossipsub topic.
    pub fn pubsub_publish(&self, topic: &str, data: &[u8]) -> Result<()> {
        let c_topic = cstring(topic)?;
        let rc = unsafe {
            cipfs_sys::ipfs_ffi_pubsub_publish(
                self.handle,
                c_topic.as_ptr(),
                data.as_ptr(),
                data.len(),
            )
        };
        if rc != 0 {
            bail!("ipfs_ffi_pubsub_publish({topic}): {rc}: {}", last_error());
        }
        Ok(())
    }

    /// Subscribe the node to a topic.
    pub fn pubsub_subscribe(&self, topic: &str) -> Result<Subscription> {
        let c_topic = cstring(topic)?;
        let handle = unsafe { cipfs_sys::ipfs_ffi_pubsub_subscribe(self.handle, c_topic.as_ptr()) };
        if handle == 0 {
            bail!("ipfs_ffi_pubsub_subscribe({topic}): {}", last_error());
        }
        Ok(Subscription { handle })
    }

    /// Mesh peers on a topic (gossipsub `pubsub peers`), parsed from the
    /// kubo-shaped `{"Strings":[...]}` JSON the FFI returns.
    pub fn pubsub_peers(&self, topic: &str) -> Result<Vec<String>> {
        let c_topic = cstring(topic)?;
        // SAFETY: handle is live; returned char* is freed inside take_string.
        let s = unsafe { take_string(cipfs_sys::ipfs_ffi_pubsub_peers(self.handle, c_topic.as_ptr())) }
            .with_context(|| format!("ipfs_ffi_pubsub_peers({topic}): {}", last_error()))?;
        parse_string_list(&s)
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        if self.handle != 0 {
            // SAFETY: handle was valid at start; idempotent stop is fine
            // during unwind since the FFI owns the node state.
            let _ = unsafe { cipfs_sys::ipfs_ffi_node_stop(self.handle) };
            self.handle = 0;
        }
    }
}

impl Subscription {
    /// Wait up to `timeout_ms` for the next message.
    /// Ok(None) on timeout; Err after unsubscribe.
    pub fn next(&self, timeout_ms: i64) -> Result<Option<(Vec<u8>, Option<String>)>> {
        let mut out: *mut u8 = std::ptr::null_mut();
        let mut out_len: usize = 0;
        let mut from_out: *mut c_char = std::ptr::null_mut();
        let rc = unsafe {
            cipfs_sys::ipfs_ffi_pubsub_next(
                self.handle,
                timeout_ms,
                &mut out,
                &mut out_len,
                &mut from_out,
            )
        };
        match rc {
            1 => {
                let data = if out.is_null() {
                    Vec::new()
                } else {
                    // SAFETY: FFI malloc'd out_len bytes for us.
                    let v = unsafe { std::slice::from_raw_parts(out, out_len) }.to_vec();
                    unsafe { cipfs_sys::ipfs_ffi_free_buffer(out) };
                    v
                };
                let from = unsafe { take_string(from_out) };
                Ok(Some((data, from)))
            }
            0 => Ok(None),
            _ => bail!("ipfs_ffi_pubsub_next: {rc}: {}", last_error()),
        }
    }

    pub fn unsubscribe(&self) -> Result<()> {
        let rc = unsafe { cipfs_sys::ipfs_ffi_pubsub_unsubscribe(self.handle) };
        if rc != 0 {
            bail!("ipfs_ffi_pubsub_unsubscribe: {rc}: {}", last_error());
        }
        Ok(())
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if self.handle != 0 {
            let _ = unsafe { cipfs_sys::ipfs_ffi_pubsub_unsubscribe(self.handle) };
            self.handle = 0;
        }
    }
}
