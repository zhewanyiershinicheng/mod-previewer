pub mod diff;
pub mod edit;
pub mod inspect;
pub mod render;
pub mod schema;
pub mod state;

#[cfg(test)]
mod tests;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Write};

use state::McpState;

pub const SERVER_NAME: &str = "mod-previewer-mcp";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy)]
enum TransportFraming {
    NewlineDelimited,
    ContentLength,
}

/// Run a spec-compliant MCP (Model Context Protocol) JSON-RPC 2.0 server over stdio.
/// Automatically handles both standard newline-delimited JSON and LSP-style Content-Length framing.
pub fn run_mcp_stdio() -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    let mut state = McpState::new();

    while let Some((msg_str, framing)) = read_next_message(&mut reader)? {
        let trimmed = msg_str.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32700,
                        "message": format!("Parse error: {}", e)
                    }
                });
                write_message(&mut writer, &err_resp, framing)?;
                continue;
            }
        };

        // If the single-instance Mod Studio host is already running with HTTP MCP enabled,
        // transparently bridge stdio requests to it so cache, edit sessions, and GUI stay unified.
        if let Some(forwarded) = crate::host::forward_mcp_to_running_host(&req) {
            match forwarded {
                Ok(Some(response)) => {
                    write_message(&mut writer, &response, framing)?;
                    continue;
                }
                Ok(None) => {
                    continue;
                }
                Err(_) => {
                    // Host stopped or errored mid-request; fall through to local handling
                }
            }
        }

        if let Some(response) = handle_jsonrpc_message(&mut state, &req) {
            write_message(&mut writer, &response, framing)?;
        }
    }

    Ok(())
}

/// Process a single parsed JSON-RPC 2.0 message. Returns `None` for notifications (no `id`).
pub fn handle_jsonrpc_message(state: &mut McpState, req: &Value) -> Option<Value> {
    let id = req.get("id").cloned()?;
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    let response = match handle_request(state, method, &params) {
        Ok(result) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result
        }),
        Err((code, message)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message
            }
        }),
    };
    Some(response)
}

fn read_next_message<R: BufRead>(reader: &mut R) -> Result<Option<(String, TransportFraming)>> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
            let len: usize = rest
                .trim()
                .parse()
                .map_err(|_| anyhow!("Invalid Content-Length header"))?;
            loop {
                line.clear();
                let h = reader.read_line(&mut line)?;
                if h == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0u8; len];
            reader.read_exact(&mut body)?;
            let s = String::from_utf8_lossy(&body).into_owned();
            return Ok(Some((s, TransportFraming::ContentLength)));
        } else {
            return Ok(Some((line, TransportFraming::NewlineDelimited)));
        }
    }
}

fn write_message<W: Write>(
    writer: &mut W,
    value: &Value,
    framing: TransportFraming,
) -> Result<()> {
    let body = serde_json::to_string(value)?;
    match framing {
        TransportFraming::NewlineDelimited => {
            writer.write_all(body.as_bytes())?;
            writer.write_all(b"\n")?;
        }
        TransportFraming::ContentLength => {
            write!(writer, "Content-Length: {}\r\n\r\n{}", body.len(), body)?;
        }
    }
    writer.flush()?;
    Ok(())
}

pub fn handle_request(
    state: &mut McpState,
    method: &str,
    params: &Value,
) -> std::result::Result<Value, (i32, String)> {
    match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("2024-11-05");
            let negotiated = match client_ver {
                "2025-03-26" | "2024-11-05" => client_ver,
                _ => "2024-11-05",
            };
            Ok(json!({
                "protocolVersion": negotiated,
                "capabilities": {
                    "tools": { "listChanged": false }
                },
                "serverInfo": {
                    "name": SERVER_NAME,
                    "version": SERVER_VERSION
                },
                "instructions": "Universal UnityFS / Live2D / 3D Mesh / Texture Mod Previewer & Editor MCP Server. Every inspection, rendering, picking, and export tool accepts either a file/dir `path` OR an in-memory `session_id` from `edit_session_open`. Workflow: (1) Call `inspect_mod` to discover structure; (2) Use deep inspection tools (`list_bundle_nodes`, `list_mod_assets`, `get_asset_json`, `get_asset_references`, `read_text_asset`, `get_mod_hierarchy`, `list_live2d_details`, `list_live2d_drawables`, `get_live2d_drawable_details`, `inspect_live2d_moc3_structure`, `inspect_live2d_motion`, `list_texture_regions`, `pick_live2d_point`, `hit_test_texture_uv`); (3) Visually verify or extract via `render_live2d_preview`, `render_mesh_preview`, `export_texture_png`, `export_texture_region_png`, `export_live2d_folder`, `export_mesh_obj`, `export_raw_asset`; (4) Edit one-shot with `patch_mod`/`patch_unity_mod` or iteratively in memory with `edit_session_open`/`edit_session_apply`/`edit_session_revert`/`edit_session_save`, and verify changes with `diff_mods`."
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": schema::tool_definitions() })),
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| (-32602, "Missing tool name".to_string()))?;
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match dispatch_tool(state, name, &args) {
                Ok(content) => Ok(json!({
                    "content": content,
                    "isError": false
                })),
                Err(e) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": format!("Error executing {}: {:#}", name, e)
                    }],
                    "isError": true
                })),
            }
        }
        "resources/list" => Ok(json!({ "resources": [] })),
        "prompts/list" => Ok(json!({ "prompts": [] })),
        _ => Err((-32601, format!("Method not found: {}", method))),
    }
}

pub fn dispatch_tool(state: &mut McpState, name: &str, args: &Value) -> Result<Vec<Value>> {
    match name {
        // Inspection & Discovery
        "inspect_mod" => inspect::tool_inspect_mod(state, args),
        "list_bundle_nodes" => inspect::tool_list_bundle_nodes(state, args),
        "list_mod_assets" => inspect::tool_list_mod_assets(state, args),
        "get_asset_json" => inspect::tool_get_asset_json(state, args),
        "get_asset_references" => inspect::tool_get_asset_references(state, args),
        "read_text_asset" => inspect::tool_read_text_asset(state, args),
        "get_mod_hierarchy" => inspect::tool_get_mod_hierarchy(state, args),
        "list_live2d_details" => inspect::tool_list_live2d_details(state, args),
        "list_live2d_drawables" => inspect::tool_list_live2d_drawables(state, args),
        "get_live2d_drawable_details" => inspect::tool_get_live2d_drawable_details(state, args),
        "inspect_live2d_moc3_structure" => inspect::tool_inspect_live2d_moc3_structure(state, args),
        "inspect_live2d_motion" => inspect::tool_inspect_live2d_motion(state, args),
        "list_texture_regions" => inspect::tool_list_texture_regions(state, args),
        "pick_live2d_point" => inspect::tool_pick_live2d_point(state, args),
        "hit_test_texture_uv" => inspect::tool_hit_test_texture_uv(state, args),
        // Rendering & Export
        "export_texture_png" => render::tool_export_texture_png(state, args),
        "export_texture_region_png" => render::tool_export_texture_region_png(state, args),
        "render_live2d_preview" => render::tool_render_live2d_preview(state, args),
        "render_mesh_preview" => render::tool_render_mesh_preview(state, args),
        "export_live2d_folder" => render::tool_export_live2d_folder(state, args),
        "export_mesh_obj" => render::tool_export_mesh_obj(state, args),
        "export_raw_asset" => render::tool_export_raw_asset(state, args),
        "launch_gui_preview" => render::tool_launch_gui_preview(args),
        // Comparison
        "diff_mods" => diff::tool_diff_mods(state, args),
        // Editing & Stateful Sessions
        "patch_mod" | "patch_unity_mod" => edit::tool_patch_mod(state, args),
        "edit_session_open" => edit::tool_edit_session_open(state, args),
        "edit_session_apply" => edit::tool_edit_session_apply(state, args),
        "edit_session_status" => edit::tool_edit_session_status(state, args),
        "edit_session_revert" => edit::tool_edit_session_revert(state, args),
        "edit_session_save" => edit::tool_edit_session_save(state, args),
        "edit_session_close" => edit::tool_edit_session_close(state, args),
        _ => bail!("Unknown tool: {}", name),
    }
}

pub(crate) fn require_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("Missing required string argument '{}'", key))
}

pub(crate) fn json_text_result(val: &Value) -> Result<Vec<Value>> {
    Ok(vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(val)?
    })])
}

pub(crate) fn resize_if_larger(img: image::RgbaImage, max_dim: u32) -> image::RgbaImage {
    let (w, h) = img.dimensions();
    if w <= max_dim && h <= max_dim {
        return img;
    }
    let scale = (max_dim as f32 / w as f32).min(max_dim as f32 / h as f32);
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
}

pub(crate) fn encode_rgba_png(img: &image::RgbaImage) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut buf);
    img.write_to(&mut cursor, image::ImageFormat::Png)?;
    Ok(buf)
}

pub(crate) fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub(crate) fn base64_decode(input: &str) -> Result<Vec<u8>> {
    crate::unity::serialized::decode_base64_bytes(input)
}
