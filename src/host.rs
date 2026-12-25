use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::mcp::state::McpState;

pub const DEFAULT_MCP_PORT: u16 = 17865;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceInfo {
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub mcp_enabled: bool,
}

pub fn runtime_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(local).join("ModStudio");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
            return PathBuf::from(xdg).join("mod-studio");
        }
    }
    std::env::temp_dir().join("ModStudio")
}

pub fn instance_file_path() -> PathBuf {
    runtime_dir().join("instance.json")
}

pub fn read_instance_info() -> Option<InstanceInfo> {
    let path = instance_file_path();
    let s = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&s).ok()
}

fn write_instance_info(info: &InstanceInfo) {
    let path = instance_file_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(s) = serde_json::to_string_pretty(info) {
        let _ = std::fs::write(&path, s);
    }
}

pub fn remove_instance_info_if_self() {
    let pid = std::process::id();
    if let Some(info) = read_instance_info() {
        if info.pid == pid {
            let _ = std::fs::remove_file(instance_file_path());
        }
    }
}

fn generate_ipc_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u128;
    let mixed = nanos ^ (pid.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    format!("{:032x}", mixed)
}

// ── Single-Instance OS Guard ────────────────────────────────────────────────

pub struct SingleInstanceGuard {
    #[cfg(target_os = "windows")]
    handle: isize,
    #[cfg(not(target_os = "windows"))]
    lock_path: PathBuf,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        remove_instance_info_if_self();
        #[cfg(target_os = "windows")]
        {
            if self.handle != 0 {
                unsafe {
                    win_sys::CloseHandle(self.handle);
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = std::fs::remove_file(&self.lock_path);
        }
    }
}

/// Acquire the process-wide single-instance lock.
/// Returns `Ok(Some(guard))` if this process is the primary host instance,
/// or `Ok(None)` if another Mod Studio host instance is already running.
pub fn acquire_single_instance() -> Result<Option<SingleInstanceGuard>> {
    #[cfg(target_os = "windows")]
    {
        let name: Vec<u16> = "Local\\ModStudio_SingleInstance_v1\0"
            .encode_utf16()
            .collect();
        let handle = unsafe { win_sys::CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle == 0 {
            bail!("CreateMutexW failed");
        }
        let last_err = unsafe { win_sys::GetLastError() };
        const ERROR_ALREADY_EXISTS: u32 = 183;
        if last_err == ERROR_ALREADY_EXISTS {
            unsafe {
                win_sys::CloseHandle(handle);
            }
            return Ok(None);
        }
        Ok(Some(SingleInstanceGuard { handle }))
    }

    #[cfg(not(target_os = "windows"))]
    {
        let dir = runtime_dir();
        std::fs::create_dir_all(&dir)?;
        let lock_path = dir.join("mod-studio.lock");
        if lock_path.exists() {
            if let Some(info) = read_instance_info() {
                if ping_existing_instance(&info).is_ok() {
                    return Ok(None);
                }
            }
            let _ = std::fs::remove_file(&lock_path);
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", std::process::id());
                Ok(Some(SingleInstanceGuard { lock_path }))
            }
            Err(_) => Ok(None),
        }
    }
}

// ── Host Controller & Global In-Process Hook ───────────────────────────────

#[derive(Debug, Clone)]
pub enum HostCommand {
    ShowGui(Option<PathBuf>),
    HideGui,
    Quit,
}

pub struct HostController {
    mcp_state: Arc<Mutex<McpState>>,
    ipc_token: String,
    persist_instance_file: bool,
    configured_mcp_port: AtomicU16,
    actual_port: AtomicU16,
    mcp_enabled_flag: AtomicBool,
    gui_visible: AtomicBool,
    gui_started: AtomicBool,
    force_quit: AtomicBool,
    shutdown: AtomicBool,
    server_gen: AtomicU64,
    pending_cmds: Mutex<VecDeque<HostCommand>>,
    egui_ctx: Mutex<Option<eframe::egui::Context>>,
    native_hwnd: AtomicIsize,
    main_wake: (Mutex<bool>, Condvar),
}

static GLOBAL_HOST: OnceLock<Mutex<Option<Weak<HostController>>>> = OnceLock::new();

pub fn register_global_host(host: &Arc<HostController>) {
    let slot = GLOBAL_HOST.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(Arc::downgrade(host));
    }
}

pub fn global_host() -> Option<Arc<HostController>> {
    let slot = GLOBAL_HOST.get()?;
    slot.lock().ok()?.as_ref()?.upgrade()
}

/// Called by the `launch_gui_preview` MCP tool when running inside the unified host process.
pub fn try_show_host_gui(path: Option<PathBuf>) -> bool {
    if let Some(host) = global_host() {
        host.request_show_gui(path);
        return true;
    }
    false
}

impl HostController {
    pub fn new(initial_mcp_enabled: bool, initial_mcp_port: u16) -> Arc<Self> {
        let port = if initial_mcp_port == 0 {
            DEFAULT_MCP_PORT
        } else {
            initial_mcp_port
        };
        let host = Self::new_internal(initial_mcp_enabled, port, true);
        register_global_host(&host);
        host
    }

    fn new_internal(
        initial_mcp_enabled: bool,
        initial_mcp_port: u16,
        persist_instance_file: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            mcp_state: Arc::new(Mutex::new(McpState::new())),
            ipc_token: generate_ipc_token(),
            persist_instance_file,
            configured_mcp_port: AtomicU16::new(initial_mcp_port),
            actual_port: AtomicU16::new(0),
            mcp_enabled_flag: AtomicBool::new(initial_mcp_enabled),
            gui_visible: AtomicBool::new(false),
            gui_started: AtomicBool::new(false),
            force_quit: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            server_gen: AtomicU64::new(0),
            pending_cmds: Mutex::new(VecDeque::new()),
            egui_ctx: Mutex::new(None),
            native_hwnd: AtomicIsize::new(0),
            main_wake: (Mutex::new(false), Condvar::new()),
        })
    }

    pub fn configured_mcp_port(&self) -> u16 {
        self.configured_mcp_port.load(Ordering::Relaxed)
    }

    pub fn actual_port(&self) -> u16 {
        self.actual_port.load(Ordering::Relaxed)
    }

    pub fn is_mcp_enabled(&self) -> bool {
        self.mcp_enabled_flag.load(Ordering::Relaxed)
    }

    pub fn mcp_url(&self) -> Option<String> {
        let port = self.actual_port();
        if port != 0 && self.is_mcp_enabled() {
            Some(format!("http://127.0.0.1:{}/mcp", port))
        } else {
            None
        }
    }

    /// Enable the local HTTP MCP server on `port` immediately (rebinds from ephemeral IPC port).
    pub fn enable_mcp(self: &Arc<Self>, port: u16) -> Result<u16> {
        let target_port = if port == 0 { DEFAULT_MCP_PORT } else { port };
        self.configured_mcp_port.store(target_port, Ordering::Relaxed);
        self.mcp_enabled_flag.store(true, Ordering::Relaxed);
        self.rebind_server_for_current_mode()
    }

    /// Disable the local HTTP MCP server and release the configured MCP port
    /// (keeps an ephemeral loopback IPC port solely for single-instance window wakeup).
    pub fn disable_mcp(self: &Arc<Self>) -> Result<()> {
        self.mcp_enabled_flag.store(false, Ordering::Relaxed);
        let _ = self.rebind_server_for_current_mode()?;
        Ok(())
    }

    pub fn is_gui_visible(&self) -> bool {
        self.gui_visible.load(Ordering::Relaxed)
    }

    pub fn set_gui_visible(&self, visible: bool) {
        self.gui_visible.store(visible, Ordering::Relaxed);
    }

    pub fn mark_gui_started(&self, ctx: eframe::egui::Context) {
        self.gui_started.store(true, Ordering::Relaxed);
        if let Ok(mut guard) = self.egui_ctx.lock() {
            *guard = Some(ctx);
        }
    }

    pub fn set_native_hwnd(&self, hwnd: isize) {
        if hwnd != 0 {
            self.native_hwnd.store(hwnd, Ordering::Relaxed);
        }
    }

    pub fn native_hwnd(&self) -> isize {
        self.native_hwnd.load(Ordering::Relaxed)
    }

    pub fn is_force_quit(&self) -> bool {
        self.force_quit.load(Ordering::Relaxed)
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Relaxed)
    }

    fn push_cmd(&self, cmd: HostCommand) {
        if let Ok(mut q) = self.pending_cmds.lock() {
            q.push_back(cmd);
        }
    }

    pub fn drain_commands(&self) -> Vec<HostCommand> {
        if let Ok(mut q) = self.pending_cmds.lock() {
            q.drain(..).collect()
        } else {
            Vec::new()
        }
    }

    fn wake_main_loop(&self) {
        let (lock, cvar) = &self.main_wake;
        if let Ok(mut ready) = lock.lock() {
            *ready = true;
            cvar.notify_all();
        }
    }

    fn wake_egui(&self) {
        if let Ok(guard) = self.egui_ctx.lock() {
            if let Some(ref ctx) = *guard {
                ctx.request_repaint();
            }
        }
    }

    pub fn request_show_gui(&self, path: Option<PathBuf>) {
        self.push_cmd(HostCommand::ShowGui(path));
        self.wake_main_loop();

        // On Windows, directly unhide & foreground the Win32 HWND so eframe wakes up
        // immediately even when previously hidden via SW_HIDE (avoids egui #5229 freeze).
        #[cfg(target_os = "windows")]
        {
            let hwnd = self.native_hwnd.load(Ordering::Relaxed);
            if hwnd != 0 {
                unsafe {
                    win_sys::show_and_focus_hwnd(hwnd);
                }
            }
        }

        if let Ok(guard) = self.egui_ctx.lock() {
            if let Some(ref ctx) = *guard {
                ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Focus);
                ctx.request_repaint();
            }
        }
    }

    pub fn request_hide_gui(&self) {
        self.set_gui_visible(false);
        self.push_cmd(HostCommand::HideGui);
        #[cfg(target_os = "windows")]
        {
            let hwnd = self.native_hwnd.load(Ordering::Relaxed);
            if hwnd != 0 {
                unsafe {
                    win_sys::hide_hwnd(hwnd);
                }
            }
        }
        if let Ok(guard) = self.egui_ctx.lock() {
            if let Some(ref ctx) = *guard {
                ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Visible(false));
                ctx.request_repaint();
            }
        }
    }

    pub fn request_quit(&self) {
        self.force_quit.store(true, Ordering::Relaxed);
        self.shutdown.store(true, Ordering::Relaxed);
        self.push_cmd(HostCommand::Quit);
        self.wake_main_loop();

        #[cfg(target_os = "windows")]
        {
            let hwnd = self.native_hwnd.load(Ordering::Relaxed);
            if hwnd != 0 {
                unsafe {
                    win_sys::post_close_hwnd(hwnd);
                }
            }
        }

        if let Ok(guard) = self.egui_ctx.lock() {
            if let Some(ref ctx) = *guard {
                ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Close);
                ctx.request_repaint();
            }
        }
        self.wake_http_listener();
    }

    /// Block the main thread cleanly while running in pure headless background mode
    /// (before the GUI is ever requested). Returns `Some(open_path)` when GUI should launch,
    /// or `None` when full quit was requested.
    pub fn wait_in_background_until_gui_or_quit(&self) -> Option<Option<PathBuf>> {
        let (lock, cvar) = &self.main_wake;
        loop {
            if self.is_shutdown() {
                return None;
            }
            let cmds = self.drain_commands();
            let mut open_path: Option<PathBuf> = None;
            let mut should_show = false;
            for cmd in cmds {
                match cmd {
                    HostCommand::ShowGui(p) => {
                        should_show = true;
                        if p.is_some() {
                            open_path = p;
                        }
                    }
                    HostCommand::Quit => return None,
                    HostCommand::HideGui => {}
                }
            }
            if should_show {
                return Some(open_path);
            }

            let mut ready = lock.lock().unwrap();
            while !*ready && !self.is_shutdown() {
                let (g, _) = cvar.wait_timeout(ready, Duration::from_millis(400)).unwrap();
                ready = g;
                if self
                    .pending_cmds
                    .lock()
                    .map(|q| !q.is_empty())
                    .unwrap_or(false)
                {
                    break;
                }
            }
            *ready = false;
        }
    }

    fn wake_http_listener(&self) {
        let port = self.actual_port.load(Ordering::Relaxed);
        if port != 0 {
            let _ = TcpStream::connect_timeout(
                &SocketAddr::from(([127, 0, 0, 1], port)),
                Duration::from_millis(80),
            );
        }
    }

    /// Start (or restart) the loopback listener:
    /// - When `mcp_enabled` is true: binds `configured_mcp_port` (or nearby fallback) and serves `/mcp` + `/_ipc/*`.
    /// - When `mcp_enabled` is false: binds an ephemeral port `0` solely for single-instance `/_ipc/*` wakeup
    ///   without occupying the MCP port.
    pub fn start_http_server(self: &Arc<Self>) -> Result<u16> {
        let mcp_on = self.is_mcp_enabled();
        let desired_port = self.configured_mcp_port();
        let gen = self.server_gen.fetch_add(1, Ordering::SeqCst) + 1;

        let listener = if !mcp_on || desired_port == 0 {
            TcpListener::bind(("127.0.0.1", 0))?
        } else {
            let mut bound = None;
            for offset in 0u16..=16 {
                let p = desired_port.saturating_add(offset);
                if p == 0 {
                    continue;
                }
                if let Ok(l) = TcpListener::bind(("127.0.0.1", p)) {
                    bound = Some(l);
                    break;
                }
            }
            match bound {
                Some(l) => l,
                None => TcpListener::bind(("127.0.0.1", 0))?,
            }
        };

        let bound_port = listener.local_addr()?.port();
        self.actual_port.store(bound_port, Ordering::Relaxed);
        if self.persist_instance_file {
            write_instance_info(&InstanceInfo {
                pid: std::process::id(),
                port: bound_port,
                token: self.ipc_token.clone(),
                mcp_enabled: mcp_on,
            });
        }

        let host = Arc::clone(self);
        std::thread::Builder::new()
            .name(format!("mod-studio-http-{}", gen))
            .spawn(move || {
                for incoming in listener.incoming() {
                    if host.is_shutdown() || host.server_gen.load(Ordering::SeqCst) != gen {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        continue;
                    };
                    let host_c = Arc::clone(&host);
                    std::thread::spawn(move || {
                        let _ = handle_http_connection(stream, &host_c);
                    });
                }
            })?;

        self.wake_egui();
        Ok(bound_port)
    }

    fn rebind_server_for_current_mode(self: &Arc<Self>) -> Result<u16> {
        let old_port = self.actual_port.load(Ordering::Relaxed);
        let _ = self.server_gen.fetch_add(1, Ordering::SeqCst);
        if old_port != 0 {
            let _ = TcpStream::connect_timeout(
                &SocketAddr::from(([127, 0, 0, 1], old_port)),
                Duration::from_millis(80),
            );
            std::thread::sleep(Duration::from_millis(40));
        }
        self.start_http_server()
    }

    pub fn shutdown_all(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        self.wake_http_listener();
        if self.persist_instance_file {
            remove_instance_info_if_self();
        }
    }
}

// ── Minimal HTTP/1.1 Server for Streamable MCP + Local IPC ────────────────

struct HttpRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn read_http_request<R: BufRead>(reader: &mut R) -> Result<Option<HttpRequest>> {
    let mut first_line = String::new();
    let n = reader.read_line(&mut first_line)?;
    if n == 0 {
        return Ok(None);
    }
    let trimmed = first_line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let mut parts = trimmed.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let raw_target = parts.next().unwrap_or("/").to_string();
    let path = raw_target.split('?').next().unwrap_or("/").to_string();

    let mut headers = Vec::new();
    let mut content_length: usize = 0;
    let mut is_chunked = false;

    loop {
        let mut line = String::new();
        let h = reader.read_line(&mut line)?;
        if h == 0 {
            break;
        }
        let t = line.trim_end_matches(&['\r', '\n'][..]);
        if t.is_empty() {
            break;
        }
        if let Some((k, v)) = t.split_once(':') {
            let key = k.trim().to_string();
            let val = v.trim().to_string();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse().unwrap_or(0);
            } else if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
            headers.push((key, val));
        }
    }

    let mut body = Vec::new();
    if is_chunked {
        loop {
            let mut sz_line = String::new();
            if reader.read_line(&mut sz_line)? == 0 {
                break;
            }
            let sz_hex = sz_line.trim().split(';').next().unwrap_or("0").trim();
            let chunk_len = usize::from_str_radix(sz_hex, 16).unwrap_or(0);
            if chunk_len == 0 {
                let mut trail = String::new();
                let _ = reader.read_line(&mut trail);
                break;
            }
            let start = body.len();
            body.resize(start + chunk_len, 0);
            reader.read_exact(&mut body[start..])?;
            let mut crlf = [0u8; 2];
            let _ = reader.read_exact(&mut crlf);
        }
    } else if content_length > 0 {
        if content_length > 64 * 1024 * 1024 {
            bail!("HTTP body too large");
        }
        body.resize(content_length, 0);
        reader.read_exact(&mut body)?;
    }

    Ok(Some(HttpRequest {
        method,
        path,
        headers,
        body,
    }))
}

fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: &[u8],
    keep_alive: bool,
) -> Result<()> {
    let mut header = format!(
        "HTTP/1.1 {} {}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, DELETE, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type, Accept, Mcp-Session-Id, X-ModStudio-Token\r\nContent-Length: {}\r\nConnection: {}\r\n",
        status,
        reason,
        body.len(),
        if keep_alive { "keep-alive" } else { "close" }
    );
    if let Some(ct) = content_type {
        header.push_str(&format!("Content-Type: {}\r\n", ct));
    }
    for (k, v) in extra_headers {
        header.push_str(&format!("{}: {}\r\n", k, v));
    }
    header.push_str("\r\n");
    stream.write_all(header.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()?;
    Ok(())
}

fn handle_http_connection(stream: TcpStream, host: &Arc<HostController>) -> Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let mut write_stream = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    loop {
        let req = match read_http_request(&mut reader) {
            Ok(Some(r)) => r,
            _ => break,
        };
        let keep_alive = !req
            .header("connection")
            .is_some_and(|v| v.eq_ignore_ascii_case("close"));

        if req.method == "OPTIONS" {
            write_http_response(&mut write_stream, 204, "No Content", None, &[], &[], keep_alive)?;
            if !keep_alive {
                break;
            }
            continue;
        }

        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/health") => {
                let payload = json!({
                    "status": "ok",
                    "name": "Mod Studio",
                    "version": env!("CARGO_PKG_VERSION"),
                    "pid": std::process::id(),
                    "mcp_enabled": host.is_mcp_enabled(),
                    "mcp_url": host.mcp_url(),
                    "gui_visible": host.is_gui_visible()
                });
                let bytes = serde_json::to_vec(&payload)?;
                write_http_response(
                    &mut write_stream,
                    200,
                    "OK",
                    Some("application/json; charset=utf-8"),
                    &[],
                    &bytes,
                    keep_alive,
                )?;
            }
            ("POST", "/mcp") | ("POST", "/") => {
                if !host.is_mcp_enabled() {
                    let err = json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32000, "message": "MCP HTTP service is currently stopped in Mod Studio" }
                    });
                    let bytes = serde_json::to_vec(&err)?;
                    write_http_response(
                        &mut write_stream,
                        503,
                        "Service Unavailable",
                        Some("application/json; charset=utf-8"),
                        &[],
                        &bytes,
                        keep_alive,
                    )?;
                } else {
                    match serde_json::from_slice::<Value>(&req.body) {
                        Err(e) => {
                            let err = json!({
                                "jsonrpc": "2.0",
                                "id": Value::Null,
                                "error": { "code": -32700, "message": format!("Parse error: {}", e) }
                            });
                            let bytes = serde_json::to_vec(&err)?;
                            write_http_response(
                                &mut write_stream,
                                400,
                                "Bad Request",
                                Some("application/json; charset=utf-8"),
                                &[],
                                &bytes,
                                keep_alive,
                            )?;
                        }
                        Ok(Value::Array(items)) => {
                            let mut responses = Vec::new();
                            if let Ok(mut state) = host.mcp_state.lock() {
                                for item in &items {
                                    if let Some(resp) =
                                        crate::mcp::handle_jsonrpc_message(&mut state, item)
                                    {
                                        responses.push(resp);
                                    }
                                }
                            }
                            if responses.is_empty() {
                                write_http_response(
                                    &mut write_stream,
                                    202,
                                    "Accepted",
                                    None,
                                    &[("Mcp-Session-Id", "mod-studio-host")],
                                    &[],
                                    keep_alive,
                                )?;
                            } else {
                                let bytes = serde_json::to_vec(&Value::Array(responses))?;
                                write_http_response(
                                    &mut write_stream,
                                    200,
                                    "OK",
                                    Some("application/json; charset=utf-8"),
                                    &[("Mcp-Session-Id", "mod-studio-host")],
                                    &bytes,
                                    keep_alive,
                                )?;
                            }
                        }
                        Ok(single) => {
                            let resp_opt = if let Ok(mut state) = host.mcp_state.lock() {
                                crate::mcp::handle_jsonrpc_message(&mut state, &single)
                            } else {
                                Some(json!({
                                    "jsonrpc": "2.0",
                                    "id": single.get("id").cloned().unwrap_or(Value::Null),
                                    "error": { "code": -32603, "message": "MCP state lock poisoned" }
                                }))
                            };
                            if let Some(resp) = resp_opt {
                                let bytes = serde_json::to_vec(&resp)?;
                                write_http_response(
                                    &mut write_stream,
                                    200,
                                    "OK",
                                    Some("application/json; charset=utf-8"),
                                    &[("Mcp-Session-Id", "mod-studio-host")],
                                    &bytes,
                                    keep_alive,
                                )?;
                            } else {
                                write_http_response(
                                    &mut write_stream,
                                    202,
                                    "Accepted",
                                    None,
                                    &[("Mcp-Session-Id", "mod-studio-host")],
                                    &[],
                                    keep_alive,
                                )?;
                            }
                        }
                    }
                }
            }
            ("GET", "/mcp") => {
                write_http_response(
                    &mut write_stream,
                    405,
                    "Method Not Allowed",
                    None,
                    &[("Allow", "POST, DELETE, OPTIONS")],
                    &[],
                    keep_alive,
                )?;
            }
            ("DELETE", "/mcp") => {
                write_http_response(
                    &mut write_stream,
                    200,
                    "OK",
                    Some("application/json; charset=utf-8"),
                    &[],
                    br#"{"ok":true}"#,
                    keep_alive,
                )?;
            }
            ("POST", "/_ipc/wake") => {
                if req.header("x-modstudio-token") != Some(host.ipc_token.as_str()) {
                    write_http_response(
                        &mut write_stream,
                        403,
                        "Forbidden",
                        None,
                        &[],
                        &[],
                        false,
                    )?;
                    break;
                }
                let payload: Value = serde_json::from_slice(&req.body).unwrap_or_else(|_| json!({}));
                let show_gui = payload
                    .get("show_gui")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let enable_mcp = payload
                    .get("enable_mcp")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let port_opt = payload
                    .get("port")
                    .and_then(|v| v.as_u64())
                    .and_then(|v| u16::try_from(v).ok())
                    .filter(|&p| p > 0);
                let open_path = payload
                    .get("path")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);

                let resp_bytes = serde_json::to_vec(&json!({
                    "ok": true,
                    "pid": std::process::id(),
                    "mcp_enabled": host.is_mcp_enabled() || enable_mcp,
                    "port": port_opt.unwrap_or_else(|| host.actual_port())
                }))?;
                write_http_response(
                    &mut write_stream,
                    200,
                    "OK",
                    Some("application/json; charset=utf-8"),
                    &[],
                    &resp_bytes,
                    false,
                )?;

                if enable_mcp {
                    let target_port = port_opt.unwrap_or_else(|| host.configured_mcp_port());
                    let _ = host.enable_mcp(target_port);
                }
                if show_gui || open_path.is_some() {
                    host.request_show_gui(open_path);
                }
                break;
            }
            ("POST", "/_ipc/quit") => {
                if req.header("x-modstudio-token") != Some(host.ipc_token.as_str()) {
                    write_http_response(
                        &mut write_stream,
                        403,
                        "Forbidden",
                        None,
                        &[],
                        &[],
                        false,
                    )?;
                    break;
                }
                write_http_response(
                    &mut write_stream,
                    200,
                    "OK",
                    Some("application/json; charset=utf-8"),
                    &[],
                    br#"{"ok":true}"#,
                    false,
                )?;
                host.request_quit();
                break;
            }
            ("GET", "/_ipc/status") => {
                if req.header("x-modstudio-token") != Some(host.ipc_token.as_str()) {
                    write_http_response(
                        &mut write_stream,
                        403,
                        "Forbidden",
                        None,
                        &[],
                        &[],
                        false,
                    )?;
                    break;
                }
                let payload = json!({
                    "pid": std::process::id(),
                    "port": host.actual_port(),
                    "configured_mcp_port": host.configured_mcp_port(),
                    "mcp_enabled": host.is_mcp_enabled(),
                    "mcp_url": host.mcp_url(),
                    "gui_visible": host.is_gui_visible()
                });
                let bytes = serde_json::to_vec(&payload)?;
                write_http_response(
                    &mut write_stream,
                    200,
                    "OK",
                    Some("application/json; charset=utf-8"),
                    &[],
                    &bytes,
                    keep_alive,
                )?;
            }
            _ => {
                write_http_response(
                    &mut write_stream,
                    404,
                    "Not Found",
                    Some("application/json; charset=utf-8"),
                    &[],
                    br#"{"error":"Not Found"}"#,
                    keep_alive,
                )?;
            }
        }

        if !keep_alive {
            break;
        }
    }
    Ok(())
}

// ── Local HTTP Client Helpers (IPC Wake / Quit / Stdio-to-HTTP Bridge) ────

fn send_local_http(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &[u8],
    timeout: Duration,
) -> Result<(u16, Vec<u8>)> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(300)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let mut req = format!(
        "{} {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        method,
        path,
        port,
        body.len()
    );
    if let Some(tok) = token {
        req.push_str(&format!("X-ModStudio-Token: {}\r\n", tok));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    if reader.read_line(&mut status_line)? == 0 {
        bail!("Empty HTTP response");
    }
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow!("Malformed HTTP status line"))?;

    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let t = line.trim_end_matches(&['\r', '\n'][..]);
        if t.is_empty() {
            break;
        }
        if let Some((k, v)) = t.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().ok();
            }
        }
    }

    let mut resp_body = Vec::new();
    if let Some(cl) = content_length {
        resp_body.resize(cl, 0);
        reader.read_exact(&mut resp_body)?;
    } else {
        reader.read_to_end(&mut resp_body)?;
    }
    Ok((status, resp_body))
}

#[cfg(not(target_os = "windows"))]
fn ping_existing_instance(info: &InstanceInfo) -> Result<()> {
    let (status, _) = send_local_http(
        info.port,
        "GET",
        "/_ipc/status",
        Some(&info.token),
        &[],
        Duration::from_millis(250),
    )?;
    if status == 200 {
        Ok(())
    } else {
        bail!("Status {}", status)
    }
}

/// Notify an already-running primary Mod Studio instance to show GUI / open a path / enable MCP.
pub fn notify_existing_instance_wake_ex(
    show_gui: bool,
    open_path: Option<&PathBuf>,
    enable_mcp: bool,
    port: Option<u16>,
) -> bool {
    for _ in 0..8 {
        if let Some(info) = read_instance_info() {
            let body = serde_json::to_vec(&json!({
                "show_gui": show_gui,
                "enable_mcp": enable_mcp,
                "port": port,
                "path": open_path.map(|p| p.display().to_string()),
            }))
            .unwrap_or_default();
            if let Ok((200, _)) = send_local_http(
                info.port,
                "POST",
                "/_ipc/wake",
                Some(&info.token),
                &body,
                Duration::from_millis(400),
            ) {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    false
}

pub fn notify_existing_instance_wake(show_gui: bool, open_path: Option<&PathBuf>) -> bool {
    notify_existing_instance_wake_ex(show_gui, open_path, false, None)
}

/// Ask an already-running primary Mod Studio instance to shut down cleanly.
pub fn notify_existing_instance_quit() -> bool {
    if let Some(info) = read_instance_info() {
        if let Ok((200, _)) = send_local_http(
            info.port,
            "POST",
            "/_ipc/quit",
            Some(&info.token),
            &[],
            Duration::from_millis(500),
        ) {
            return true;
        }
    }
    false
}

/// Query status JSON from an already-running primary Mod Studio instance.
pub fn query_existing_instance_status() -> Option<Value> {
    let info = read_instance_info()?;
    let (200, body) = send_local_http(
        info.port,
        "GET",
        "/_ipc/status",
        Some(&info.token),
        &[],
        Duration::from_millis(400),
    )
    .ok()?
    else {
        return None;
    };
    serde_json::from_slice(&body).ok()
}

/// Forward a single MCP JSON-RPC message from a `--mcp` stdio child process to the running
/// single-instance host's HTTP MCP server, if available and enabled.
pub fn forward_mcp_to_running_host(req: &Value) -> Option<Result<Option<Value>>> {
    let info = read_instance_info()?;
    if !info.mcp_enabled {
        return None;
    }
    let body = serde_json::to_vec(req).ok()?;
    let (status, resp_bytes) = send_local_http(
        info.port,
        "POST",
        "/mcp",
        None,
        &body,
        Duration::from_millis(250),
    )
    .ok()?;

    match status {
        202 => Some(Ok(None)),
        200 => match serde_json::from_slice::<Value>(&resp_bytes) {
            Ok(v) => Some(Ok(Some(v))),
            Err(e) => Some(Err(anyhow!("Invalid JSON-RPC response from host: {}", e))),
        },
        _ => None,
    }
}

// ── Platform Utilities (CLI vs Double-Click Detection, Console, HWND, Tray) ──

/// Detect whether this process was launched from a command-line / terminal / script
/// versus a GUI shell (double-click in File Explorer, desktop shortcut, Start Menu).
///
/// On Windows (`windows_subsystem = "windows"`):
/// - If parent process has a console (`AttachConsole(ATTACH_PARENT_PROCESS) != 0`), it's a CLI launch
///   and we also stay attached temporarily so we can print startup status.
/// - Or if stdout/stdin are redirected to a pipe/file (`FILE_TYPE_PIPE` / `FILE_TYPE_DISK`), it's CLI.
/// - Otherwise (double-click from Explorer / shortcut), returns `false`.
pub fn detect_and_attach_cli_console() -> bool {
    #[cfg(target_os = "windows")]
    unsafe {
        if win_sys::AttachConsole(0xFFFF_FFFF) != 0 {
            return true;
        }
        // Check for redirected stdio (e.g. Git Bash/mintty pipes or scripts)
        const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
        const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
        const FILE_TYPE_DISK: u32 = 0x0001;
        const FILE_TYPE_CHAR: u32 = 0x0002;
        const FILE_TYPE_PIPE: u32 = 0x0003;
        for id in [STD_OUTPUT_HANDLE, STD_INPUT_HANDLE] {
            let h = win_sys::GetStdHandle(id);
            if h != 0 && h != -1 {
                let ft = win_sys::GetFileType(h);
                if matches!(ft, FILE_TYPE_PIPE | FILE_TYPE_CHAR | FILE_TYPE_DISK) {
                    return true;
                }
            }
        }
        false
    }
    #[cfg(not(target_os = "windows"))]
    {
        true
    }
}

/// Detach from parent console once CLI status output is printed, so closing the terminal
/// will never terminate the background MCP host.
pub fn detach_console() {
    #[cfg(target_os = "windows")]
    unsafe {
        win_sys::FreeConsole();
    }
}

/// Discover this process's main GUI HWND (titled "Mod Studio") so background threads
/// can cleanly unhide/foreground/close it even when hidden.
pub fn find_own_main_hwnd() -> isize {
    #[cfg(target_os = "windows")]
    {
        unsafe { win_sys::find_main_window_for_current_pid() }
    }
    #[cfg(not(target_os = "windows"))]
    {
        0
    }
}

pub struct TrayHandle {
    #[cfg(target_os = "windows")]
    hwnd: Arc<AtomicIsize>,
    #[cfg(target_os = "windows")]
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        {
            let h = self.hwnd.load(Ordering::Relaxed);
            if h != 0 {
                unsafe {
                    win_sys::post_close_hwnd(h);
                }
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

pub fn start_system_tray(host: Arc<HostController>) -> Option<TrayHandle> {
    #[cfg(target_os = "windows")]
    {
        win_tray::start_tray(host)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = host;
        None
    }
}

#[cfg(target_os = "windows")]
mod win_sys {
    use std::ffi::c_void;

    pub const SW_HIDE: i32 = 0;
    pub const SW_SHOW: i32 = 5;
    pub const SW_RESTORE: i32 = 9;
    pub const WM_NULL: u32 = 0x0000;
    pub const WM_DESTROY: u32 = 0x0002;
    pub const WM_CLOSE: u32 = 0x0010;
    pub const WM_USER: u32 = 0x0400;
    pub const WM_LBUTTONUP: u32 = 0x0202;
    pub const WM_LBUTTONDBLCLK: u32 = 0x0203;
    pub const WM_RBUTTONUP: u32 = 0x0205;

    pub const HWND_MESSAGE: isize = -3;

    pub const NIF_MESSAGE: u32 = 0x0000_0001;
    pub const NIF_ICON: u32 = 0x0000_0002;
    pub const NIF_TIP: u32 = 0x0000_0004;
    pub const NIM_ADD: u32 = 0x0000_0000;
    pub const NIM_DELETE: u32 = 0x0000_0002;

    pub const MF_STRING: u32 = 0x0000_0000;
    pub const MF_GRAYED: u32 = 0x0000_0001;
    pub const MF_SEPARATOR: u32 = 0x0000_0800;

    pub const TPM_RIGHTBUTTON: u32 = 0x0002;
    pub const TPM_NONOTIFY: u32 = 0x0080;
    pub const TPM_RETURNCMD: u32 = 0x0100;

    pub const CF_UNICODETEXT: u32 = 13;
    pub const GMEM_MOVEABLE: u32 = 0x0002;

    pub const BI_RGB: u32 = 0;
    pub const DIB_RGB_COLORS: u32 = 0;

    #[repr(C)]
    pub struct POINT {
        pub x: i32,
        pub y: i32,
    }

    #[repr(C)]
    pub struct MSG {
        pub hwnd: isize,
        pub message: u32,
        pub wparam: usize,
        pub lparam: isize,
        pub time: u32,
        pub pt: POINT,
    }

    #[repr(C)]
    pub struct WNDCLASSEXW {
        pub cb_size: u32,
        pub style: u32,
        pub lpfn_wnd_proc: Option<unsafe extern "system" fn(isize, u32, usize, isize) -> isize>,
        pub cb_cls_extra: i32,
        pub cb_wnd_extra: i32,
        pub h_instance: isize,
        pub h_icon: isize,
        pub h_cursor: isize,
        pub hbr_background: isize,
        pub lpsz_menu_name: *const u16,
        pub lpsz_class_name: *const u16,
        pub h_icon_sm: isize,
    }

    #[repr(C)]
    pub struct NOTIFYICONDATAW {
        pub cb_size: u32,
        pub h_wnd: isize,
        pub u_id: u32,
        pub u_flags: u32,
        pub u_callback_message: u32,
        pub h_icon: isize,
        pub sz_tip: [u16; 128],
        pub dw_state: u32,
        pub dw_state_mask: u32,
        pub sz_info: [u16; 256],
        pub u_timeout_or_version: u32,
        pub sz_info_title: [u16; 64],
        pub dw_info_flags: u32,
        pub guid_item: [u8; 16],
        pub h_balloon_icon: isize,
    }

    #[repr(C)]
    pub struct BITMAPINFOHEADER {
        pub bi_size: u32,
        pub bi_width: i32,
        pub bi_height: i32,
        pub bi_planes: u16,
        pub bi_bit_count: u16,
        pub bi_compression: u32,
        pub bi_size_image: u32,
        pub bi_x_pels_per_meter: i32,
        pub bi_y_pels_per_meter: i32,
        pub bi_clr_used: u32,
        pub bi_clr_important: u32,
    }

    #[repr(C)]
    pub struct BITMAPINFO {
        pub bmi_header: BITMAPINFOHEADER,
        pub bmi_colors: [u32; 1],
    }

    #[repr(C)]
    pub struct ICONINFO {
        pub f_icon: i32,
        pub x_hotspot: u32,
        pub y_hotspot: u32,
        pub hbm_mask: isize,
        pub hbm_color: isize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateMutexW(
            lp_mutex_attributes: *const c_void,
            b_initial_owner: i32,
            lp_name: *const u16,
        ) -> isize;
        pub fn CloseHandle(h_object: isize) -> i32;
        pub fn GetLastError() -> u32;
        pub fn GetModuleHandleW(lp_module_name: *const u16) -> isize;
        pub fn GetCurrentProcessId() -> u32;
        pub fn AttachConsole(dw_process_id: u32) -> i32;
        pub fn FreeConsole() -> i32;
        pub fn GetStdHandle(n_std_handle: u32) -> isize;
        pub fn GetFileType(h_file: isize) -> u32;
        pub fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> isize;
        pub fn GlobalLock(h_mem: isize) -> *mut c_void;
        pub fn GlobalUnlock(h_mem: isize) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn RegisterClassExW(lpwcx: *const WNDCLASSEXW) -> u16;
        pub fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            h_wnd_parent: isize,
            h_menu: isize,
            h_instance: isize,
            lp_param: *const c_void,
        ) -> isize;
        pub fn DestroyWindow(h_wnd: isize) -> i32;
        pub fn DefWindowProcW(h_wnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
        pub fn GetMessageW(
            lp_msg: *mut MSG,
            h_wnd: isize,
            w_msg_filter_min: u32,
            w_msg_filter_max: u32,
        ) -> i32;
        pub fn TranslateMessage(lp_msg: *const MSG) -> i32;
        pub fn DispatchMessageW(lp_msg: *const MSG) -> isize;
        pub fn PostQuitMessage(n_exit_code: i32);
        pub fn PostMessageW(h_wnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
        pub fn ShowWindow(h_wnd: isize, n_cmd_show: i32) -> i32;
        pub fn IsIconic(h_wnd: isize) -> i32;
        pub fn SetForegroundWindow(h_wnd: isize) -> i32;
        pub fn CreatePopupMenu() -> isize;
        pub fn DestroyMenu(h_menu: isize) -> i32;
        pub fn AppendMenuW(
            h_menu: isize,
            u_flags: u32,
            u_id_new_item: usize,
            lp_new_item: *const u16,
        ) -> i32;
        pub fn TrackPopupMenu(
            h_menu: isize,
            u_flags: u32,
            x: i32,
            y: i32,
            n_reserved: i32,
            h_wnd: isize,
            prc_rect: *const c_void,
        ) -> i32;
        pub fn GetCursorPos(lp_point: *mut POINT) -> i32;
        pub fn CreateIconIndirect(piconinfo: *const ICONINFO) -> isize;
        pub fn DestroyIcon(h_icon: isize) -> i32;
        pub fn GetDC(h_wnd: isize) -> isize;
        pub fn ReleaseDC(h_wnd: isize, h_dc: isize) -> i32;
        pub fn OpenClipboard(h_wnd_new_owner: isize) -> i32;
        pub fn EmptyClipboard() -> i32;
        pub fn SetClipboardData(u_format: u32, h_mem: isize) -> isize;
        pub fn CloseClipboard() -> i32;
        pub fn EnumWindows(
            lp_enum_func: unsafe extern "system" fn(isize, isize) -> i32,
            lparam: isize,
        ) -> i32;
        pub fn GetWindowThreadProcessId(h_wnd: isize, lpdw_process_id: *mut u32) -> u32;
        pub fn GetWindowTextW(h_wnd: isize, lp_string: *mut u16, n_max_count: i32) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        pub fn CreateDIBSection(
            hdc: isize,
            pbmi: *const BITMAPINFO,
            usage: u32,
            ppv_bits: *mut *mut c_void,
            h_section: isize,
            offset: u32,
        ) -> isize;
        pub fn CreateBitmap(
            n_width: i32,
            n_height: i32,
            n_planes: u32,
            n_bit_count: u32,
            lp_bits: *const c_void,
        ) -> isize;
        pub fn DeleteObject(ho: isize) -> i32;
    }

    #[link(name = "shell32")]
    extern "system" {
        pub fn Shell_NotifyIconW(dw_message: u32, lp_data: *mut NOTIFYICONDATAW) -> i32;
    }

    pub unsafe fn show_and_focus_hwnd(hwnd: isize) {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        } else {
            ShowWindow(hwnd, SW_SHOW);
        }
        SetForegroundWindow(hwnd);
    }

    pub unsafe fn hide_hwnd(hwnd: isize) {
        ShowWindow(hwnd, SW_HIDE);
    }

    pub unsafe fn post_close_hwnd(hwnd: isize) {
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
    }

    pub unsafe fn copy_text_to_clipboard(text: &str) {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = wide.len() * 2;
        if OpenClipboard(0) == 0 {
            return;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if hmem != 0 {
            let ptr = GlobalLock(hmem) as *mut u16;
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                GlobalUnlock(hmem);
                SetClipboardData(CF_UNICODETEXT, hmem);
            }
        }
        CloseClipboard();
    }

    pub unsafe fn find_main_window_for_current_pid() -> isize {
        struct SearchCtx {
            pid: u32,
            found: isize,
        }
        unsafe extern "system" fn enum_cb(hwnd: isize, lparam: isize) -> i32 {
            let ctx = &mut *(lparam as *mut SearchCtx);
            let mut wpid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut wpid);
            if wpid == ctx.pid {
                let mut buf = [0u16; 128];
                let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
                if len > 0 {
                    let title = String::from_utf16_lossy(&buf[..len as usize]);
                    if title.starts_with("Mod Studio") {
                        ctx.found = hwnd;
                        return 0;
                    }
                }
            }
            1
        }
        let mut ctx = SearchCtx {
            pid: GetCurrentProcessId(),
            found: 0,
        };
        EnumWindows(enum_cb, (&mut ctx as *mut SearchCtx) as isize);
        ctx.found
    }

    pub unsafe fn create_hicon_from_rgba(rgba: &[u8], width: u32, height: u32) -> isize {
        let bmi = BITMAPINFO {
            bmi_header: BITMAPINFOHEADER {
                bi_size: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                bi_width: width as i32,
                bi_height: -(height as i32), // top-down DIB
                bi_planes: 1,
                bi_bit_count: 32,
                bi_compression: BI_RGB,
                bi_size_image: 0,
                bi_x_pels_per_meter: 0,
                bi_y_pels_per_meter: 0,
                bi_clr_used: 0,
                bi_clr_important: 0,
            },
            bmi_colors: [0],
        };
        let hdc = GetDC(0);
        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbm_color = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, 0, 0);
        ReleaseDC(0, hdc);
        if hbm_color == 0 || bits.is_null() {
            return 0;
        }
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (width * height * 4) as usize);
        for (src_px, dst_px) in rgba.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            dst_px[0] = src_px[2];
            dst_px[1] = src_px[1];
            dst_px[2] = src_px[0];
            dst_px[3] = src_px[3];
        }
        let hbm_mask = CreateBitmap(width as i32, height as i32, 1, 1, std::ptr::null());
        let icon_info = ICONINFO {
            f_icon: 1,
            x_hotspot: 0,
            y_hotspot: 0,
            hbm_mask,
            hbm_color,
        };
        let hicon = CreateIconIndirect(&icon_info);
        DeleteObject(hbm_color);
        if hbm_mask != 0 {
            DeleteObject(hbm_mask);
        }
        hicon
    }
}

#[cfg(target_os = "windows")]
mod win_tray {
    use super::win_sys::*;
    use super::{HostController, TrayHandle};
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    const WM_TRAY_ICON: u32 = WM_USER + 42;
    const TRAY_ICON_ID: u32 = 1;

    const CMD_SHOW_GUI: i32 = 1001;
    const CMD_HIDE_GUI: i32 = 1002;
    const CMD_COPY_MCP: i32 = 1003;
    const CMD_TOGGLE_MCP: i32 = 1004;
    const CMD_QUIT: i32 = 1006;

    static TRAY_HOST: OnceLock<Mutex<Option<Arc<HostController>>>> = OnceLock::new();

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: isize,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        match msg {
            WM_TRAY_ICON => {
                let ev = (lparam as u32) & 0xFFFF;
                if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                    if let Some(host) = TRAY_HOST
                        .get()
                        .and_then(|m| m.lock().ok())
                        .and_then(|g| g.clone())
                    {
                        host.request_show_gui(None);
                    }
                } else if ev == WM_RBUTTONUP {
                    show_context_menu(hwnd);
                }
                0
            }
            WM_CLOSE => {
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    unsafe fn show_context_menu(hwnd: isize) {
        let Some(host) = TRAY_HOST
            .get()
            .and_then(|m| m.lock().ok())
            .and_then(|g| g.clone())
        else {
            return;
        };
        let mcp_url = host.mcp_url();

        let hmenu = CreatePopupMenu();
        if hmenu == 0 {
            return;
        }

        let lbl_show = to_wide("打开 Mod Studio 主界面");
        AppendMenuW(hmenu, MF_STRING, CMD_SHOW_GUI as usize, lbl_show.as_ptr());

        if host.is_gui_visible() {
            let lbl_hide = to_wide("隐藏界面到托盘");
            AppendMenuW(hmenu, MF_STRING, CMD_HIDE_GUI as usize, lbl_hide.as_ptr());
        }

        AppendMenuW(hmenu, MF_SEPARATOR, 0, std::ptr::null());

        if let Some(ref url) = mcp_url {
            let lbl_mcp = to_wide(&format!("MCP 运行中: {} (点击复制)", url));
            AppendMenuW(hmenu, MF_STRING, CMD_COPY_MCP as usize, lbl_mcp.as_ptr());
            let lbl_stop = to_wide("停止 MCP 服务");
            AppendMenuW(hmenu, MF_STRING, CMD_TOGGLE_MCP as usize, lbl_stop.as_ptr());
        } else {
            let lbl_mcp = to_wide("MCP 服务: 未开启");
            AppendMenuW(hmenu, MF_STRING | MF_GRAYED, 0, lbl_mcp.as_ptr());
            let lbl_start = to_wide(&format!(
                "开启 MCP 服务 (:{})",
                host.configured_mcp_port()
            ));
            AppendMenuW(hmenu, MF_STRING, CMD_TOGGLE_MCP as usize, lbl_start.as_ptr());
        }

        AppendMenuW(hmenu, MF_SEPARATOR, 0, std::ptr::null());

        let lbl_quit = to_wide("完全退出 Mod Studio");
        AppendMenuW(hmenu, MF_STRING, CMD_QUIT as usize, lbl_quit.as_ptr());

        SetForegroundWindow(hwnd);
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let cmd = TrackPopupMenu(
            hmenu,
            TPM_RIGHTBUTTON | TPM_NONOTIFY | TPM_RETURNCMD,
            pt.x,
            pt.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(hmenu);

        match cmd {
            CMD_SHOW_GUI => host.request_show_gui(None),
            CMD_HIDE_GUI => host.request_hide_gui(),
            CMD_COPY_MCP => {
                if let Some(url) = mcp_url {
                    copy_text_to_clipboard(&url);
                }
            }
            CMD_TOGGLE_MCP => {
                if host.is_mcp_enabled() {
                    let _ = host.disable_mcp();
                } else {
                    let port = host.configured_mcp_port();
                    let _ = host.enable_mcp(port);
                }
            }
            CMD_QUIT => host.request_quit(),
            _ => {}
        }
    }

    pub fn start_tray(host: Arc<HostController>) -> Option<TrayHandle> {
        let slot = TRAY_HOST.get_or_init(|| Mutex::new(None));
        if let Ok(mut g) = slot.lock() {
            *g = Some(Arc::clone(&host));
        }

        let hwnd_shared = Arc::new(AtomicIsize::new(0));
        let hwnd_bg = Arc::clone(&hwnd_shared);
        let icon_data = crate::app::create_app_icon();

        let thread = std::thread::Builder::new()
            .name("mod-studio-tray".to_string())
            .spawn(move || unsafe {
                let hinst = GetModuleHandleW(std::ptr::null());
                let cls_name = to_wide("ModStudioTrayClass_v1");
                let wc = WNDCLASSEXW {
                    cb_size: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    style: 0,
                    lpfn_wnd_proc: Some(tray_wnd_proc),
                    cb_cls_extra: 0,
                    cb_wnd_extra: 0,
                    h_instance: hinst,
                    h_icon: 0,
                    h_cursor: 0,
                    hbr_background: 0,
                    lpsz_menu_name: std::ptr::null(),
                    lpsz_class_name: cls_name.as_ptr(),
                    h_icon_sm: 0,
                };
                RegisterClassExW(&wc);

                let hwnd = CreateWindowExW(
                    0,
                    cls_name.as_ptr(),
                    std::ptr::null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    0,
                    hinst,
                    std::ptr::null(),
                );
                if hwnd == 0 {
                    return;
                }
                hwnd_bg.store(hwnd, Ordering::Relaxed);

                let hicon =
                    create_hicon_from_rgba(&icon_data.rgba, icon_data.width, icon_data.height);
                let mut tip = [0u16; 128];
                let tip_str: Vec<u16> = "Mod Studio · MCP 后台服务".encode_utf16().collect();
                let copy_len = tip_str.len().min(tip.len() - 1);
                tip[..copy_len].copy_from_slice(&tip_str[..copy_len]);

                let mut nid = NOTIFYICONDATAW {
                    cb_size: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    h_wnd: hwnd,
                    u_id: TRAY_ICON_ID,
                    u_flags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                    u_callback_message: WM_TRAY_ICON,
                    h_icon: hicon,
                    sz_tip: tip,
                    dw_state: 0,
                    dw_state_mask: 0,
                    sz_info: [0; 256],
                    u_timeout_or_version: 0,
                    sz_info_title: [0; 64],
                    dw_info_flags: 0,
                    guid_item: [0; 16],
                    h_balloon_icon: 0,
                };
                Shell_NotifyIconW(NIM_ADD, &mut nid);

                let mut msg = MSG {
                    hwnd: 0,
                    message: 0,
                    wparam: 0,
                    lparam: 0,
                    time: 0,
                    pt: POINT { x: 0, y: 0 },
                };
                while GetMessageW(&mut msg, 0, 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                Shell_NotifyIconW(NIM_DELETE, &mut nid);
                if hicon != 0 {
                    DestroyIcon(hicon);
                }
                hwnd_bg.store(0, Ordering::Relaxed);
                if let Some(s) = TRAY_HOST.get() {
                    if let Ok(mut g) = s.lock() {
                        *g = None;
                    }
                }
            })
            .ok()?;

        Some(TrayHandle {
            hwnd: hwnd_shared,
            thread: Some(thread),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_mcp_server_start_stop_and_ipc_wake() {
        // 1. Start with MCP disabled (non-CLI / double-click default): /mcp returns 503, IPC still works!
        let host = HostController::new_internal(false, 0, false);
        let ipc_port = host.start_http_server().expect("start ipc server");
        assert!(ipc_port > 0);
        assert!(!host.is_mcp_enabled());
        assert!(host.mcp_url().is_none());

        let init_req = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "test", "version": "1.0" } }
        }))
        .unwrap();
        let (status, _) = send_local_http(
            ipc_port,
            "POST",
            "/mcp",
            None,
            &init_req,
            Duration::from_secs(2),
        )
        .expect("POST /mcp when disabled");
        assert_eq!(status, 503);

        // 2. Enable MCP at runtime on an ephemeral port (simulates user clicking 开启 MCP in GUI)
        host.configured_mcp_port.store(0, Ordering::Relaxed);
        host.mcp_enabled_flag.store(true, Ordering::Relaxed);
        let mcp_port = host.rebind_server_for_current_mode().expect("enable mcp");
        assert!(mcp_port > 0);
        assert!(host.mcp_url().is_some());

        let (status, body) = send_local_http(
            mcp_port,
            "POST",
            "/mcp",
            None,
            &init_req,
            Duration::from_secs(2),
        )
        .expect("POST /mcp when enabled");
        assert_eq!(status, 200);
        let resp: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(resp["id"], 1);
        assert_eq!(resp["result"]["protocolVersion"], "2025-03-26");

        // 3. Notification returns 202 Accepted
        let notif = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {}
        }))
        .unwrap();
        let (status, _) =
            send_local_http(mcp_port, "POST", "/mcp", None, &notif, Duration::from_secs(2))
                .expect("POST /mcp notification");
        assert_eq!(status, 202);

        // 4. Unauthorized IPC is rejected with 403
        let (status, _) = send_local_http(
            mcp_port,
            "POST",
            "/_ipc/wake",
            Some("wrong-token"),
            b"{}",
            Duration::from_secs(2),
        )
        .expect("POST /_ipc/wake unauthorized");
        assert_eq!(status, 403);

        // 5. Authorized IPC wake queues ShowGui command
        let (status, _) = send_local_http(
            mcp_port,
            "POST",
            "/_ipc/wake",
            Some(&host.ipc_token),
            br#"{"show_gui":true,"path":"C:\\demo.unity3d"}"#,
            Duration::from_secs(2),
        )
        .expect("POST /_ipc/wake authorized");
        assert_eq!(status, 200);
        let cmds = host.drain_commands();
        assert!(cmds
            .iter()
            .any(|c| matches!(c, HostCommand::ShowGui(Some(_)))));

        // 6. Disable MCP again -> /mcp returns 503
        host.disable_mcp().expect("disable mcp");
        assert!(!host.is_mcp_enabled());
        let post_port = host.actual_port();
        let (status, _) = send_local_http(
            post_port,
            "POST",
            "/mcp",
            None,
            &init_req,
            Duration::from_secs(2),
        )
        .expect("POST /mcp after disable");
        assert_eq!(status, 503);

        host.shutdown_all();
    }
}
