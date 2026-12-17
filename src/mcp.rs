use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use crate::editor::{
    apply_region_edit_layer_rgba, apply_texture_adjustments_rgba, extract_region_for_live2d_part,
    extract_texture_regions, mod_tex_idx_to_l2d_slot, ModEditSession, RegionEditLayer,
    RegionGroupingMode, TextureAdjustments,
};
use crate::live2d::moc3_edit::{ArtMeshEdit, NewArtMeshSpec};
use crate::mod_loader::{load_mod_from_path, LoadedMod};
use crate::renderer::live2d_cpu::render_live2d_rgba;
use crate::unity::writer::{save_patched_unity_mod, BundleCompression, UnityModPatch};
use crate::unity::HierarchyNode;

const SERVER_NAME: &str = "mod-previewer-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Session cache so consecutive MCP tool calls on the same mod file don't re-unpack UnityFS.
struct McpState {
    cached: Option<(PathBuf, LoadedMod)>,
    generation: u64,
}

impl McpState {
    fn new() -> Self {
        Self {
            cached: None,
            generation: 0,
        }
    }

    fn get_or_load_mut(&mut self, path_str: &str) -> Result<&mut LoadedMod> {
        let path = PathBuf::from(path_str);
        let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let needs_load = match &self.cached {
            Some((cached_path, _)) => *cached_path != canonical,
            None => true,
        };
        if needs_load {
            self.generation += 1;
            let loaded = load_mod_from_path(&path, self.generation)?;
            self.cached = Some((canonical, loaded));
        }
        Ok(&mut self.cached.as_mut().unwrap().1)
    }
}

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

        // Notifications have no `id` field and must NOT receive a JSON-RPC response.
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        if id.is_none() {
            // Handle notifications quietly (e.g. notifications/initialized, notifications/cancelled)
            continue;
        }

        let id = id.unwrap();
        let response = match handle_request(&mut state, method, &params) {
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

        write_message(&mut writer, &response, framing)?;
    }

    Ok(())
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
            // Consume remaining headers until blank line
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

fn handle_request(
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
            // Echo supported MCP versions cleanly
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
                "instructions": "Universal UnityFS / Live2D / 3D Mesh / Texture Mod Previewer & Editor MCP Server. Use inspect_mod first to discover what assets a mod contains, then call specialized tools (list_live2d_details, list_texture_regions, render_live2d_preview, export_texture_png, list_mod_assets, get_asset_json, export_live2d_folder, export_mesh_obj, patch_unity_mod, launch_gui_preview)."
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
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

fn tool_definitions() -> Value {
    let region_edit_item_schema = json!({
        "type": "object",
        "properties": {
            "part_id": { "type": "string", "description": "Live2D Part ID (auto-links all ArtMeshes of that part & its children)." },
            "drawable_id": { "type": "string", "description": "Individual Live2D ArtMesh ID." },
            "region_id": { "type": "string", "description": "Exact region_id from list_texture_regions." },
            "image_path": { "type": "string", "description": "Optional replacement image for just this UV region." },
            "brightness": { "type": "number" },
            "contrast": { "type": "number" },
            "saturation": { "type": "number" },
            "hue_deg": { "type": "number" },
            "alpha_scale": { "type": "number" },
            "tint_rgb": { "type": "array", "items": { "type": "number" }, "description": "Optional RGB multiplier [r,g,b] in 0..1." },
            "tint_strength": { "type": "number", "description": "Tint blend strength 0.0..1.0." },
            "erase_transparent": { "type": "boolean", "description": "Erase only this region's pixels to transparent." },
            "flip_h": { "type": "boolean" },
            "flip_v": { "type": "boolean" },
            "pad_px": { "type": "integer", "description": "UV mask edge dilation in pixels (default 2)." },
            "feather_px": { "type": "integer", "description": "UV mask feather blur radius in pixels (default 1)." }
        }
    });

    let atlas_op_item_schema = json!({
        "type": "object",
        "properties": {
            "op": { "type": "string", "enum": ["add_sprite", "repack"], "description": "Insert an image into an existing atlas with guaranteed zero-overlap auto-repacking (no mesh/part binding required) or compact-repack an existing atlas." },
            "texture_index": { "type": "integer", "description": "0-based texture index (default 0)." },
            "image_path": { "type": "string", "description": "Image file path (required for 'add_sprite')." },
            "allow_shrink": { "type": "boolean", "description": "Allow compacting atlas to a smaller power-of-two size when repacking (default true for 'repack')." }
        },
        "required": ["op"]
    });

    let part_edit_item_schema = json!({
        "type": "object",
        "properties": {
            "op": { "type": "string", "enum": ["add", "edit", "rename", "delete"] },
            "id": { "type": "string", "description": "New Part ID (for 'add')." },
            "part_id": { "type": "string", "description": "Existing Part ID (for 'edit', 'rename', 'delete')." },
            "new_id": { "type": "string", "description": "Renamed Part ID (for 'edit'/'rename')." },
            "display_name": { "type": "string", "description": "Optional display name." },
            "parent_part_id": { "type": "string", "description": "Optional parent Part ID (empty string or null for root)." },
            "repack_atlas": { "type": "boolean", "description": "Auto-repack affected texture atlases after deleting a part (default true)." }
        },
        "required": ["op"]
    });

    let mesh_edit_item_schema = json!({
        "type": "object",
        "properties": {
            "op": { "type": "string", "enum": ["add", "edit", "delete"] },
            "id": { "type": "string", "description": "New ArtMesh ID (for 'add')." },
            "drawable_id": { "type": "string", "description": "Existing ArtMesh ID (for 'edit'/'delete')." },
            "new_id": { "type": "string", "description": "Renamed ArtMesh ID (for 'edit')." },
            "parent_part_id": { "type": "string", "description": "Parent Part ID (empty string for root)." },
            "texture_index": { "type": "integer", "description": "0-based texture index (default 0)." },
            "sprite_index": { "type": "integer", "description": "Optional 0-based index into newly added sprites from atlas_operations to bind UVs automatically." },
            "uv_rect": { "type": "array", "items": { "type": "number" }, "description": "Optional explicit [u0, v0, u1, v1] UV rectangle." },
            "world_rect": { "type": "array", "items": { "type": "number" }, "description": "Optional explicit [x0, y0, x1, y1] world rectangle for 'add'." },
            "scale": { "type": "number", "description": "Relative size factor for newly added quad mesh (default 0.35)." },
            "draw_order": { "type": "number" },
            "opacity": { "type": "number" },
            "blend_mode": { "type": "integer", "description": "0=Normal, 1=Additive, 2=Multiply." },
            "translate_xy": { "type": "array", "items": { "type": "number" }, "description": "World offset [dx, dy] for 'edit'." },
            "scale_xy": { "type": "array", "items": { "type": "number" }, "description": "Local scale [sx, sy] around centroid for 'edit'." },
            "repack_atlas": { "type": "boolean", "description": "Auto-repack affected texture atlas after deleting a mesh (default true)." }
        },
        "required": ["op"]
    });

    Value::Array(vec![
        json!({
            "name": "inspect_mod",
            "description": "Inspect any mod file or directory (UnityFS AssetBundle, .assets, Live2D .model3.json/.moc3 folder, or image). Returns mod type, UnityFS container metadata, asset class breakdown, texture list, 3D mesh list, Live2D model stats, animation clips, physics rigs, and warnings.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute or relative path to the mod file or directory." }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "list_mod_assets",
            "description": "List and search Unity objects inside a UnityFS AssetBundle or .assets file with pagination and class filtering.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the UnityFS / .assets mod file." },
                    "class_filter": { "type": "string", "description": "Optional Unity class filter prefix (e.g., 'Texture2D', 'AnimationClip', 'MonoBehaviour', 'Mesh', 'Material')." },
                    "search": { "type": "string", "description": "Optional case-insensitive substring match against asset name, class, or PathID." },
                    "offset": { "type": "integer", "description": "Pagination start offset (default 0)." },
                    "limit": { "type": "integer", "description": "Maximum number of entries to return (default 50, max 200)." }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "get_asset_json",
            "description": "Deserialize any Unity object by PathID via its generic TypeTree into readable JSON.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the UnityFS / .assets mod file." },
                    "path_id": { "type": "integer", "description": "Unity object PathID from list_mod_assets." }
                },
                "required": ["path", "path_id"]
            }
        }),
        json!({
            "name": "get_mod_hierarchy",
            "description": "Return the GameObject Transform hierarchy tree of a UnityFS mod bundle.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the UnityFS / .assets mod file." },
                    "search": { "type": "string", "description": "Optional substring filter to return only matching branches." },
                    "max_depth": { "type": "integer", "description": "Maximum tree depth (default 4)." }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "list_live2d_details",
            "description": "List Live2D model parameters (with display names & min/max/default ranges), parts, motions, expressions, and Physics3 rigs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the Live2D mod file or directory." },
                    "include_parameters": { "type": "boolean", "description": "Include parameter list (default true)." },
                    "include_parts": { "type": "boolean", "description": "Include part list (default true)." },
                    "include_motions": { "type": "boolean", "description": "Include motion & expression list (default true)." },
                    "include_physics": { "type": "boolean", "description": "Include Physics3 rig list (default true)." },
                    "search": { "type": "string", "description": "Optional case-insensitive filter across IDs and display names." }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "list_texture_regions",
            "description": "List all used UV regions on a mod's texture atlas, automatically linked to their owning Live2D Parts / ArtMeshes or Unity 3D Meshes (including pixel bounding boxes, UV bounds, display names, and part hierarchy breadcrumbs).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the mod file or directory." },
                    "texture_index": { "type": "integer", "description": "0-based texture index (default 0)." },
                    "grouping": { "type": "string", "enum": ["part", "mesh"], "description": "Group used texture regions by owning Live2D Part ('part', default) or individual ArtMesh/3D Mesh ('mesh')." },
                    "search": { "type": "string", "description": "Optional case-insensitive filter across region label, Part ID, or display name." }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "export_texture_png",
            "description": "Decode a Texture2D (ASTC/BC1-7/ETC2/PVRTC/Crunch/RGBA) or image from a mod to PNG. Can save to disk and/or return an inline base64 PNG image.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the mod file or directory." },
                    "texture_index": { "type": "integer", "description": "0-based texture index (default 0)." },
                    "texture_name": { "type": "string", "description": "Optional texture name to match instead of index." },
                    "output_path": { "type": "string", "description": "Optional destination .png file path to save the full-resolution texture." },
                    "return_image": { "type": "boolean", "description": "Return a base64 PNG image directly in MCP content (default true if output_path omitted)." },
                    "max_preview_size": { "type": "integer", "description": "Max width/height in pixels for inline returned preview image (default 768)." }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "render_live2d_preview",
            "description": "Headlessly render a Live2D mod into a PNG preview image at an optional animation clip, timestamp, custom parameter overrides, and part opacities. Works without opening a GUI window.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the Live2D mod file or directory." },
                    "output_path": { "type": "string", "description": "Optional .png path to save the rendered preview." },
                    "motion_name": { "type": "string", "description": "Optional animation clip or motion name to evaluate (e.g. 'idle', 'wedding')." },
                    "motion_time": { "type": "number", "description": "Timestamp in seconds within the motion (default 0.0)." },
                    "parameters": {
                        "type": "object",
                        "description": "Optional map of parameter ID -> numeric value override (e.g. {\"ParamAngleX\": 20.0}).",
                        "additionalProperties": { "type": "number" }
                    },
                    "part_opacities": {
                        "type": "object",
                        "description": "Optional map of part ID -> opacity 0.0..1.0.",
                        "additionalProperties": { "type": "number" }
                    },
                    "solo_part": { "type": "string", "description": "Optional Part ID to strictly isolate (renders ONLY drawables of this Part and its descendants, excluding ancestor container drawables)." },
                    "solo_drawable": { "type": "string", "description": "Optional individual ArtMesh/drawable ID to strictly isolate." },
                    "width": { "type": "integer", "description": "Output image width in pixels (default 768, max 2048)." },
                    "height": { "type": "integer", "description": "Output image height in pixels (default 768, max 2048)." },
                    "transparent": { "type": "boolean", "description": "Use transparent background instead of dark studio background (default false)." },
                    "return_image": { "type": "boolean", "description": "Return inline base64 PNG image in MCP content (default true)." }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "export_live2d_folder",
            "description": "Export a UnityFS Live2D mod (or loaded Live2D model) into a standard Live2D directory (.moc3, textures/*.png, .physics3.json, .cdi3.json, motions/*.motion3.json, .model3.json).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the source mod file or directory." },
                    "output_dir": { "type": "string", "description": "Destination directory path to write the extracted Live2D model." }
                },
                "required": ["path", "output_dir"]
            }
        }),
        json!({
            "name": "export_mesh_obj",
            "description": "Export a Unity 3D Mesh from a UnityFS mod bundle to Wavefront .obj format.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the UnityFS / .assets mod file." },
                    "mesh_index": { "type": "integer", "description": "0-based mesh index (default 0)." },
                    "mesh_name": { "type": "string", "description": "Optional mesh name to match." },
                    "output_path": { "type": "string", "description": "Destination .obj file path." }
                },
                "required": ["path", "output_path"]
            }
        }),
        json!({
            "name": "patch_unity_mod",
            "description": "Edit any UnityFS AssetBundle or .assets mod (whole-texture or localized UV-masked part/mesh region edits, TextAsset edits, Live2D .moc3 replacement, CubismParameter/CubismPart defaults, or generic TypeTree JSON patches) and repack/save as a brand-new game-loadable mod file.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Source UnityFS / .assets mod file path." },
                    "output_path": { "type": "string", "description": "Destination file path for the newly repacked mod." },
                    "compression": { "type": "string", "enum": ["lz4", "none"], "description": "UnityFS compression format (default 'lz4')." },
                    "replace_textures": {
                        "type": "array",
                        "description": "List of texture replacements, color adjustments, or localized UV-masked region_edits.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "texture_index": { "type": "integer", "description": "0-based texture index (default 0 if texture_name omitted)." },
                                "texture_name": { "type": "string", "description": "Optional texture name to match instead of index." },
                                "image_path": { "type": "string", "description": "Optional external PNG/JPG/WebP path to replace texture pixels." },
                                "brightness": { "type": "number" },
                                "contrast": { "type": "number" },
                                "saturation": { "type": "number" },
                                "hue_deg": { "type": "number" },
                                "alpha_scale": { "type": "number" },
                                "flip_h": { "type": "boolean" },
                                "flip_v": { "type": "boolean" },
                                "region_edits": {
                                    "type": "array",
                                    "description": "Localized UV-masked edits affecting ONLY the selected Live2D Part / ArtMesh / 3D Mesh region(s).",
                                    "items": region_edit_item_schema
                                }
                            }
                        }
                    },
                    "replace_text_assets": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path_id": { "type": "integer" },
                                "name": { "type": "string" },
                                "content": { "type": "string" }
                            },
                            "required": ["content"]
                        }
                    },
                    "replace_moc3_path": { "type": "string", "description": "Optional path to a replacement Live2D .moc3 binary file." },
                    "cubism_parameters": {
                        "type": "object",
                        "additionalProperties": { "type": "number" }
                    },
                    "cubism_parts": {
                        "type": "object",
                        "additionalProperties": { "type": "number" }
                    },
                    "atlas_operations": {
                        "type": "array",
                        "description": "Insert images into existing texture atlases or repack atlases with guaranteed zero-overlap MaxRects packing and automatic UV remapping.",
                        "items": atlas_op_item_schema
                    },
                    "live2d_part_edits": {
                        "type": "array",
                        "description": "Add, edit/rename, or delete Live2D Parts directly in .moc3 (deleting also auto-repacks affected atlases if repack_atlas != false).",
                        "items": part_edit_item_schema
                    },
                    "live2d_mesh_edits": {
                        "type": "array",
                        "description": "Add, edit, or delete Live2D ArtMeshes directly in .moc3 (can bind new meshes to added atlas sprites via sprite_index).",
                        "items": mesh_edit_item_schema
                    },
                    "patch_assets": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path_id": { "type": "integer" },
                                "json_patch": { "type": "object" }
                            },
                            "required": ["path_id", "json_patch"]
                        }
                    }
                },
                "required": ["path", "output_path"]
            }
        }),
        json!({
            "name": "launch_gui_preview",
            "description": "Launch the interactive desktop GUI previewer (mod-previewer.exe) in the background, optionally pre-loading a mod file or directory.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Optional path to a mod file or directory to open immediately in the GUI." }
                }
            }
        }),
    ])
}

fn require_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("Missing required string argument '{}'", key))
}

fn dispatch_tool(state: &mut McpState, name: &str, args: &Value) -> Result<Vec<Value>> {
    match name {
        "inspect_mod" => tool_inspect_mod(state, args),
        "list_mod_assets" => tool_list_mod_assets(state, args),
        "get_asset_json" => tool_get_asset_json(state, args),
        "get_mod_hierarchy" => tool_get_mod_hierarchy(state, args),
        "list_live2d_details" => tool_list_live2d_details(state, args),
        "list_texture_regions" => tool_list_texture_regions(state, args),
        "export_texture_png" => tool_export_texture_png(state, args),
        "render_live2d_preview" => tool_render_live2d_preview(state, args),
        "export_live2d_folder" => tool_export_live2d_folder(state, args),
        "export_mesh_obj" => tool_export_mesh_obj(state, args),
        "patch_unity_mod" => tool_patch_unity_mod(state, args),
        "launch_gui_preview" => tool_launch_gui_preview(args),
        _ => bail!("Unknown tool: {}", name),
    }
}

fn tool_inspect_mod(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path = require_str(args, "path")?;
    let loaded = state.get_or_load_mut(path)?;

    let textures: Vec<Value> = loaded
        .textures()
        .iter()
        .enumerate()
        .map(|(i, t)| {
            json!({
                "index": i,
                "name": t.name,
                "width": t.width,
                "height": t.height,
                "format": t.format_name
            })
        })
        .collect();

    let meshes: Vec<Value> = loaded
        .meshes()
        .iter()
        .enumerate()
        .map(|(i, m)| {
            json!({
                "index": i,
                "name": m.name,
                "vertices": m.positions.len(),
                "triangles": m.triangle_count(),
                "bounds_min": m.bounds_min,
                "bounds_max": m.bounds_max
            })
        })
        .collect();

    let unity_info = loaded.unity.as_ref().map(|u| {
        json!({
            "bundle_header": u.bundle_header.as_ref().map(|h| json!({
                "signature": h.signature,
                "format_version": h.format_version,
                "unity_version": h.unity_version,
                "unity_revision": h.unity_revision,
                "total_size": h.total_size,
                "flags": format!("0x{:X}", h.flags)
            })),
            "serialized_file_count": u.serialized_files.len(),
            "resource_stream_count": u.resources.len(),
            "total_assets": u.assets.len(),
            "class_counts": u.class_counts,
            "container_paths": u.container_paths.iter().take(30).map(|(p, pid)| json!({"path": p, "path_id": pid})).collect::<Vec<_>>(),
            "text_assets": u.text_assets.iter().map(|t| json!({"name": t.name, "size": t.raw_bytes.len()})).collect::<Vec<_>>(),
            "animation_clip_count": u.animations.len()
        })
    });

    let live2d_info = loaded.live2d.as_ref().map(|l| {
        let c = l.runtime.canvas();
        let infos: Vec<_> = l
            .runtime
            .meshes()
            .iter()
            .map(mocari::render::common::DrawableInfo::from_mesh)
            .collect();
        let plan = mocari::render::common::ClippingPlan::from_drawables(&infos);
        json!({
            "model_name": l.model_name,
            "canvas_width_px": c.width(),
            "canvas_height_px": c.height(),
            "pixels_per_unit": c.pixels_per_unit(),
            "drawable_count": l.runtime.meshes().len(),
            "clipping_context_count": plan.contexts().len(),
            "parameter_count": l.runtime.parameter_ids().len(),
            "part_count": l.runtime.part_ids().len(),
            "display_name_count": {
                "parameters": l.param_display_names.len(),
                "parts": l.part_display_names.len()
            },
            "motion_names": l.motions.iter().map(|m| json!({
                "name": m.name(),
                "duration": m.duration(),
                "tracks": m.track_count(),
                "loop": m.is_looping_default()
            })).collect::<Vec<_>>(),
            "expression_names": l.expressions.iter().map(|(n, _)| n).collect::<Vec<_>>(),
            "has_physics": l.physics.is_some(),
            "physics_rigs": l.physics.as_ref().map(|p| p.rig_infos.iter().map(|r| json!({
                "id": r.id, "name": r.name, "inputs": r.input_count, "outputs": r.output_count, "vertices": r.vertex_count
            })).collect::<Vec<_>>()).unwrap_or_default(),
            "hit_areas": l.hit_area_names,
            "look_parameter_count": l.look_parameters.len(),
            "moc3_bytes_size": l.moc3_bytes.len()
        })
    });

    let summary = json!({
        "display_name": loaded.display_name,
        "source_path": loaded.source_path.display().to_string(),
        "kind": loaded.kind.label(),
        "textures": textures,
        "meshes": meshes,
        "unity": unity_info,
        "live2d": live2d_info,
        "warnings": loaded.load_warnings
    });

    Ok(vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&summary)?
    })])
}

fn tool_list_mod_assets(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path = require_str(args, "path")?;
    let loaded = state.get_or_load_mut(path)?;
    let Some(ref unity) = loaded.unity else {
        bail!("Target mod is not a UnityFS / .assets container");
    };

    let class_filter = args.get("class_filter").and_then(|v| v.as_str()).unwrap_or("");
    let search = args
        .get("search")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(50)
        .clamp(1, 200) as usize;

    let matched: Vec<Value> = unity
        .assets
        .iter()
        .filter(|a| {
            if !class_filter.is_empty() && !a.class_name.starts_with(class_filter) {
                return false;
            }
            if !search.is_empty() {
                let nm = a.name.to_ascii_lowercase().contains(&search);
                let cm = a.class_name.to_ascii_lowercase().contains(&search);
                let pm = a.path_id.to_string().contains(&search);
                return nm || cm || pm;
            }
            true
        })
        .map(|a| {
            json!({
                "path_id": a.path_id,
                "class": a.class_name,
                "name": a.name,
                "byte_size": a.byte_size
            })
        })
        .collect();

    let total_matched = matched.len();
    let page: Vec<Value> = matched.into_iter().skip(offset).take(limit).collect();

    let out = json!({
        "total_assets": unity.assets.len(),
        "total_matched": total_matched,
        "offset": offset,
        "returned": page.len(),
        "assets": page
    });

    Ok(vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&out)?
    })])
}

fn tool_get_asset_json(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path = require_str(args, "path")?;
    let path_id = args
        .get("path_id")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| anyhow!("Missing required integer argument 'path_id'"))?;
    let loaded = state.get_or_load_mut(path)?;
    let Some(ref unity) = loaded.unity else {
        bail!("Target mod is not a UnityFS / .assets container");
    };
    let entry = unity
        .assets
        .iter()
        .find(|a| a.path_id == path_id)
        .ok_or_else(|| anyhow!("No asset found with PathID {}", path_id))?;

    let text = unity.read_asset_json(entry);
    Ok(vec![json!({
        "type": "text",
        "text": text
    })])
}

fn tool_get_mod_hierarchy(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path = require_str(args, "path")?;
    let search = args
        .get("search")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let max_depth = args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(4) as usize;

    let loaded = state.get_or_load_mut(path)?;
    let Some(ref unity) = loaded.unity else {
        bail!("Target mod does not contain a Unity Transform hierarchy");
    };

    let trees: Vec<Value> = unity
        .hierarchy
        .iter()
        .filter_map(|n| hierarchy_to_json(n, &search, 0, max_depth))
        .collect();

    Ok(vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&trees)?
    })])
}

fn hierarchy_to_json(
    node: &HierarchyNode,
    search: &str,
    depth: usize,
    max_depth: usize,
) -> Option<Value> {
    let self_matches = search.is_empty() || node.name.to_ascii_lowercase().contains(search);
    let children: Vec<Value> = if depth < max_depth {
        node.children
            .iter()
            .filter_map(|c| hierarchy_to_json(c, search, depth + 1, max_depth))
            .collect()
    } else {
        Vec::new()
    };

    if !self_matches && children.is_empty() {
        return None;
    }

    let mut obj = serde_json::Map::new();
    obj.insert("name".into(), json!(node.name));
    obj.insert("path_id".into(), json!(node.game_object_path_id));
    if !node.relative_path.is_empty() {
        obj.insert("path".into(), json!(node.relative_path));
    }
    if !children.is_empty() {
        obj.insert("children".into(), Value::Array(children));
    } else if !node.children.is_empty() {
        obj.insert("omitted_children_count".into(), json!(node.children.len()));
    }
    Some(Value::Object(obj))
}

fn tool_list_live2d_details(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path = require_str(args, "path")?;
    let inc_params = args
        .get("include_parameters")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let inc_parts = args
        .get("include_parts")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let inc_motions = args
        .get("include_motions")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let inc_physics = args
        .get("include_physics")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let search = args
        .get("search")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let loaded = state.get_or_load_mut(path)?;
    let Some(ref l2d) = loaded.live2d else {
        bail!("No Live2D model found in {:?}", path);
    };

    let mut out = serde_json::Map::new();
    out.insert("model_name".into(), json!(l2d.model_name));

    if inc_params {
        let params: Vec<Value> = l2d
            .runtime
            .parameter_infos()
            .filter(|p| {
                if search.is_empty() {
                    return true;
                }
                let disp = l2d.param_display_names.get(p.id()).map(|s| s.as_str()).unwrap_or("");
                p.id().to_ascii_lowercase().contains(&search)
                    || disp.to_ascii_lowercase().contains(&search)
            })
            .map(|p| {
                json!({
                    "id": p.id(),
                    "display_name": l2d.param_display_names.get(p.id()),
                    "min": p.minimum(),
                    "max": p.maximum(),
                    "default": p.default()
                })
            })
            .collect();
        out.insert("parameters".into(), Value::Array(params));
    }

    if inc_parts {
        let parts: Vec<Value> = l2d
            .runtime
            .part_ids()
            .iter()
            .filter(|id| {
                if search.is_empty() {
                    return true;
                }
                let disp = l2d.part_display_names.get(*id).map(|s| s.as_str()).unwrap_or("");
                id.to_ascii_lowercase().contains(&search)
                    || disp.to_ascii_lowercase().contains(&search)
            })
            .map(|id| {
                json!({
                    "id": id,
                    "display_name": l2d.part_display_names.get(id)
                })
            })
            .collect();
        out.insert("parts".into(), Value::Array(parts));
    }

    if inc_motions {
        let motions: Vec<Value> = l2d
            .motions
            .iter()
            .filter(|m| search.is_empty() || m.name().to_ascii_lowercase().contains(&search))
            .map(|m| {
                json!({
                    "name": m.name(),
                    "duration": m.duration(),
                    "tracks": m.track_count(),
                    "loop": m.is_looping_default()
                })
            })
            .collect();
        out.insert("motions".into(), Value::Array(motions));
        out.insert(
            "expressions".into(),
            json!(l2d.expressions.iter().map(|(n, _)| n).collect::<Vec<_>>()),
        );
    }

    if inc_physics {
        let rigs: Vec<Value> = l2d
            .physics
            .as_ref()
            .map(|p| {
                p.rig_infos
                    .iter()
                    .map(|r| {
                        json!({
                            "id": r.id,
                            "name": r.name,
                            "inputs": r.input_count,
                            "outputs": r.output_count,
                            "vertices": r.vertex_count
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.insert("physics_rigs".into(), Value::Array(rigs));
    }

    Ok(vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&Value::Object(out))?
    })])
}

fn tool_list_texture_regions(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path = require_str(args, "path")?;
    let tex_idx = args
        .get("texture_index")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let mode = match args
        .get("grouping")
        .and_then(|v| v.as_str())
        .unwrap_or("part")
        .to_ascii_lowercase()
        .as_str()
    {
        "mesh" | "drawable" => RegionGroupingMode::ByMesh,
        _ => RegionGroupingMode::ByPart,
    };
    let search = args
        .get("search")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let loaded = state.get_or_load_mut(path)?;
    let tex = loaded
        .textures()
        .get(tex_idx)
        .ok_or_else(|| anyhow!("Texture index {} out of range", tex_idx))?;
    let tex_name = tex.name.clone();
    let (tw, th) = (tex.width, tex.height);

    let regions = extract_texture_regions(loaded, tex_idx, mode);
    let items: Vec<Value> = regions
        .iter()
        .filter(|r| {
            if search.is_empty() {
                return true;
            }
            r.label.to_ascii_lowercase().contains(&search)
                || r.sub_label.to_ascii_lowercase().contains(&search)
                || r.part_id
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().contains(&search))
        })
        .map(|r| {
            json!({
                "region_id": r.id,
                "label": r.label,
                "sub_label": r.sub_label,
                "part_id": r.part_id,
                "part_name": r.part_name,
                "part_breadcrumb": r.part_breadcrumb.iter().map(|(_, s)| s).collect::<Vec<_>>(),
                "drawable_count": r.drawable_indices.len(),
                "triangle_count": r.uv_triangles.len(),
                "pixel_bounds": r.pixel_bounds,
                "pixel_size": [
                    r.pixel_bounds[2].saturating_sub(r.pixel_bounds[0]),
                    r.pixel_bounds[3].saturating_sub(r.pixel_bounds[1])
                ],
                "uv_bounds": r.uv_bounds
            })
        })
        .collect();

    Ok(vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&json!({
            "texture_index": tex_idx,
            "texture_name": tex_name,
            "texture_size": [tw, th],
            "grouping": match mode { RegionGroupingMode::ByPart => "part", RegionGroupingMode::ByMesh => "mesh" },
            "region_count": items.len(),
            "regions": items
        }))?
    })])
}

fn tool_export_texture_png(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path = require_str(args, "path")?;
    let loaded = state.get_or_load_mut(path)?;
    let textures = loaded.textures();
    if textures.is_empty() {
        bail!("No textures found in {:?}", path);
    }

    let tex = if let Some(name) = args.get("texture_name").and_then(|v| v.as_str()) {
        textures
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| anyhow!("Texture {:?} not found", name))?
    } else {
        let idx = args
            .get("texture_index")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        textures
            .get(idx)
            .ok_or_else(|| anyhow!("Texture index {} out of range ({})", idx, textures.len()))?
    };

    let img = image::RgbaImage::from_raw(tex.width, tex.height, tex.rgba.clone())
        .ok_or_else(|| anyhow!("Invalid RGBA buffer for texture {:?}", tex.name))?;

    let output_path = args.get("output_path").and_then(|v| v.as_str());
    let return_image = args
        .get("return_image")
        .and_then(|v| v.as_bool())
        .unwrap_or(output_path.is_none());
    let max_preview_size = args
        .get("max_preview_size")
        .and_then(|v| v.as_u64())
        .unwrap_or(768)
        .clamp(64, 2048) as u32;

    if let Some(out_p) = output_path {
        let p = Path::new(out_p);
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        img.save(p)?;
    }

    let mut content = vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&json!({
            "texture_name": tex.name,
            "width": tex.width,
            "height": tex.height,
            "format": tex.format_name,
            "saved_to": output_path
        }))?
    })];

    if return_image {
        let preview = resize_if_larger(img, max_preview_size);
        let png_bytes = encode_rgba_png(&preview)?;
        content.push(json!({
            "type": "image",
            "data": base64_encode(&png_bytes),
            "mimeType": "image/png"
        }));
    }

    Ok(content)
}

fn tool_render_live2d_preview(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path = require_str(args, "path")?;
    let loaded = state.get_or_load_mut(path)?;
    let Some(ref mut l2d) = loaded.live2d else {
        bail!("No Live2D model found in {:?}", path);
    };

    let width = args
        .get("width")
        .and_then(|v| v.as_u64())
        .unwrap_or(768)
        .clamp(64, 2048) as u32;
    let height = args
        .get("height")
        .and_then(|v| v.as_u64())
        .unwrap_or(768)
        .clamp(64, 2048) as u32;
    let transparent = args
        .get("transparent")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let output_path = args.get("output_path").and_then(|v| v.as_str());
    let return_image = args
        .get("return_image")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    // Apply requested motion, timestamp, parameter overrides, part opacities, and solo isolation
    l2d.manual_param_overrides.clear();
    l2d.manual_part_opacities.clear();
    l2d.solo_part_index = None;
    l2d.solo_drawable_index = None;
    l2d.look_at_enabled = false;
    l2d.breathing_enabled = false;
    l2d.physics_enabled = false;

    let applied_solo_part = if let Some(pid) = args.get("solo_part").and_then(|v| v.as_str()) {
        let idx = l2d
            .runtime
            .part_index(pid)
            .ok_or_else(|| anyhow!("Part {:?} not found", pid))?;
        l2d.solo_part_index = Some(idx);
        Some(pid.to_string())
    } else {
        None
    };

    let applied_solo_drawable =
        if let Some(did) = args.get("solo_drawable").and_then(|v| v.as_str()) {
            let idx = l2d
                .drawable_ids
                .iter()
                .position(|id| id == did)
                .ok_or_else(|| anyhow!("Drawable/ArtMesh {:?} not found", did))?;
            l2d.solo_drawable_index = Some(idx);
            Some(did.to_string())
        } else {
            None
        };

    let applied_motion: Option<String> =
        if let Some(mname) = args.get("motion_name").and_then(|v| v.as_str()) {
            let idx = l2d
                .motions
                .iter()
                .position(|m| m.name().eq_ignore_ascii_case(mname))
                .ok_or_else(|| anyhow!("Motion {:?} not found", mname))?;
            l2d.select_motion(Some(idx));
            l2d.motion_time = args
                .get("motion_time")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as f32;
            l2d.playing = false;
            Some(l2d.motions[idx].name().to_string())
        } else {
            l2d.select_motion(None);
            None
        };

    if let Some(map) = args.get("parameters").and_then(|v| v.as_object()) {
        let mut param_map: HashMap<String, f32> = HashMap::new();
        for (k, v) in map {
            if let Some(num) = v.as_f64() {
                param_map.insert(k.clone(), num as f32);
            }
        }
        for (k, v) in param_map {
            if let Some(idx) = l2d.runtime.parameter_index(&k) {
                l2d.manual_param_overrides.insert(idx, v);
            }
        }
    }

    if let Some(map) = args.get("part_opacities").and_then(|v| v.as_object()) {
        for (k, v) in map {
            if let Some(num) = v.as_f64() {
                if let Some(idx) = l2d.runtime.part_index(k) {
                    l2d.manual_part_opacities.insert(idx, num as f32);
                }
            }
        }
    }

    l2d.step(0.0, None);

    let bg = if transparent {
        None
    } else {
        Some([18, 22, 30, 255])
    };
    let img = render_live2d_rgba(l2d, width, height, bg);

    if let Some(out_p) = output_path {
        let p = Path::new(out_p);
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        img.save(p)?;
    }

    let mut content = vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&json!({
            "model_name": l2d.model_name,
            "width": width,
            "height": height,
            "motion": applied_motion,
            "motion_time": l2d.motion_time,
            "solo_part": applied_solo_part,
            "solo_drawable": applied_solo_drawable,
            "saved_to": output_path
        }))?
    })];

    if return_image {
        let png_bytes = encode_rgba_png(&img)?;
        content.push(json!({
            "type": "image",
            "data": base64_encode(&png_bytes),
            "mimeType": "image/png"
        }));
    }

    Ok(content)
}

fn tool_export_live2d_folder(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path = require_str(args, "path")?;
    let out_dir = require_str(args, "output_dir")?;
    let loaded = state.get_or_load_mut(path)?;
    let Some(ref l2d) = loaded.live2d else {
        bail!("No Live2D model found in {:?}", path);
    };

    let (count, final_dir) = l2d.export_standard_live2d_folder(Path::new(out_dir))?;
    Ok(vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&json!({
            "model_name": l2d.model_name,
            "output_dir": final_dir.display().to_string(),
            "files_written": count
        }))?
    })])
}

fn tool_export_mesh_obj(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path = require_str(args, "path")?;
    let output_path = require_str(args, "output_path")?;
    let loaded = state.get_or_load_mut(path)?;
    let meshes = loaded.meshes();
    if meshes.is_empty() {
        bail!("No 3D meshes found in {:?}", path);
    }

    let mesh = if let Some(name) = args.get("mesh_name").and_then(|v| v.as_str()) {
        meshes
            .iter()
            .find(|m| m.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| anyhow!("Mesh {:?} not found", name))?
    } else {
        let idx = args
            .get("mesh_index")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        meshes
            .get(idx)
            .ok_or_else(|| anyhow!("Mesh index {} out of range ({})", idx, meshes.len()))?
    };

    let p = Path::new(output_path);
    if let Some(parent) = p.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(p, mesh.to_obj_string())?;

    Ok(vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&json!({
            "mesh_name": mesh.name,
            "vertices": mesh.positions.len(),
            "triangles": mesh.triangle_count(),
            "saved_to": output_path
        }))?
    })])
}

fn tool_patch_unity_mod(state: &mut McpState, args: &Value) -> Result<Vec<Value>> {
    let path = require_str(args, "path")?;
    let output_path = require_str(args, "output_path")?;
    let compression = match args
        .get("compression")
        .and_then(|v| v.as_str())
        .unwrap_or("lz4")
        .to_ascii_lowercase()
        .as_str()
    {
        "none" | "uncompressed" => BundleCompression::None,
        _ => BundleCompression::Lz4,
    };

    let has_structural = args.get("atlas_operations").and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty())
        || args.get("live2d_part_edits").and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty())
        || args.get("live2d_mesh_edits").and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty());

    // When structural atlas/part/mesh edits are requested, operate on a fresh LoadedMod copy via ModEditSession
    // so we reuse the exact same battle-tested pipeline as the GUI without mutating the MCP read cache.
    let mut fresh_working: Option<LoadedMod> = if has_structural {
        Some(load_mod_from_path(Path::new(path), 0)?)
    } else {
        None
    };

    let mut patch = UnityModPatch::default();
    let mut actions: Vec<String> = Vec::new();
    let mut sprite_reports: Vec<Value> = Vec::new();

    if let Some(ref mut working) = fresh_working {
        if working.unity.is_none() {
            bail!("Target mod {:?} is not a UnityFS / .assets container", path);
        }
        let mut session = ModEditSession::default();

        // Optional base .moc3 replacement applied first before structural edits
        if let Some(moc_p) = args.get("replace_moc3_path").and_then(|v| v.as_str()) {
            session.replace_moc3_from_file(working, Path::new(moc_p))?;
            actions.push(format!("replace moc3 ← {}", moc_p));
        }

        // A. Atlas operations (insert image into existing atlas with guaranteed zero-overlap auto-repack, or repack)
        let mut added_sprites: Vec<(usize, crate::atlas::LooseAtlasSprite, u32, u32)> = Vec::new();
        if let Some(arr) = args.get("atlas_operations").and_then(|v| v.as_array()) {
            for item in arr {
                let op = item.get("op").and_then(|v| v.as_str()).unwrap_or("");
                let tex_idx = item
                    .get("texture_index")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                match op {
                    "add_sprite" => {
                        let img_p = item
                            .get("image_path")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| anyhow!("atlas_operations add_sprite requires 'image_path'"))?;
                        let (sp, nw, nh) =
                            session.add_sprite_to_existing_atlas(working, tex_idx, Path::new(img_p))?;
                        let uv = sp.uv_rect(nw, nh);
                        sprite_reports.push(json!({
                            "sprite_index": added_sprites.len(),
                            "id": sp.id,
                            "name": sp.name,
                            "texture_index": tex_idx,
                            "atlas_size": [nw, nh],
                            "rect_in_atlas": sp.rect_in_atlas,
                            "uv_rect": uv
                        }));
                        actions.push(format!(
                            "atlas #{} add_sprite '{}' ({}x{}) → repacked {}x{} at {:?}",
                            tex_idx, sp.name, sp.width, sp.height, nw, nh, sp.rect_in_atlas
                        ));
                        added_sprites.push((tex_idx, sp, nw, nh));
                    }
                    "repack" => {
                        let allow_shrink = item
                            .get("allow_shrink")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(true);
                        let (nw, nh, cnt) =
                            session.repack_atlas_now(working, tex_idx, allow_shrink)?;
                        actions.push(format!(
                            "atlas #{} repack ({} islands) → {}x{}",
                            tex_idx, cnt, nw, nh
                        ));
                    }
                    other => bail!("Unsupported atlas_operations op: {:?}", other),
                }
            }
        }

        // B. Live2D Part edits (add / edit / rename / delete)
        if let Some(arr) = args.get("live2d_part_edits").and_then(|v| v.as_array()) {
            for item in arr {
                let op = item.get("op").and_then(|v| v.as_str()).unwrap_or("");
                match op {
                    "add" => {
                        let id = item
                            .get("id")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| anyhow!("live2d_part_edits add requires 'id'"))?;
                        let disp = item
                            .get("display_name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let parent_idx = if let Some(pid) = item
                            .get("parent_part_id")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            Some(
                                working
                                    .live2d
                                    .as_ref()
                                    .and_then(|l| l.runtime.part_index(pid))
                                    .ok_or_else(|| anyhow!("parent_part_id {:?} not found", pid))?,
                            )
                        } else {
                            None
                        };
                        let idx = session.add_live2d_part(working, id, disp, parent_idx)?;
                        actions.push(format!("part add '{}' (#{})", id, idx));
                    }
                    "edit" | "rename" => {
                        let pid = item
                            .get("part_id")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| anyhow!("live2d_part_edits edit requires 'part_id'"))?;
                        let part_idx = working
                            .live2d
                            .as_ref()
                            .and_then(|l| l.runtime.part_index(pid))
                            .ok_or_else(|| anyhow!("Part {:?} not found", pid))?;
                        let new_id = item.get("new_id").and_then(|v| v.as_str());
                        let new_disp = item.get("display_name").and_then(|v| v.as_str());
                        let new_parent = if let Some(v) = item.get("parent_part_id") {
                            if v.is_null() || v.as_str() == Some("") {
                                Some(None)
                            } else if let Some(pp) = v.as_str() {
                                let pi = working
                                    .live2d
                                    .as_ref()
                                    .and_then(|l| l.runtime.part_index(pp))
                                    .ok_or_else(|| anyhow!("parent_part_id {:?} not found", pp))?;
                                Some(Some(pi))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        session.edit_live2d_part(working, part_idx, new_id, new_disp, new_parent)?;
                        actions.push(format!("part edit '{}'", pid));
                    }
                    "delete" => {
                        let pid = item
                            .get("part_id")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| anyhow!("live2d_part_edits delete requires 'part_id'"))?;
                        let part_idx = working
                            .live2d
                            .as_ref()
                            .and_then(|l| l.runtime.part_index(pid))
                            .ok_or_else(|| anyhow!("Part {:?} not found", pid))?;
                        let repack = item
                            .get("repack_atlas")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(true);
                        let del_cnt = session.delete_live2d_part(working, part_idx, repack)?;
                        actions.push(format!(
                            "part delete '{}' (removed {} meshes, repack={})",
                            pid, del_cnt, repack
                        ));
                    }
                    other => bail!("Unsupported live2d_part_edits op: {:?}", other),
                }
            }
        }

        // C. Live2D ArtMesh edits (add / edit / delete)
        if let Some(arr) = args.get("live2d_mesh_edits").and_then(|v| v.as_array()) {
            for item in arr {
                let op = item.get("op").and_then(|v| v.as_str()).unwrap_or("");
                match op {
                    "add" => {
                        let id = item
                            .get("id")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| anyhow!("live2d_mesh_edits add requires 'id'"))?;
                        let parent_part_idx = if let Some(pid) = item
                            .get("parent_part_id")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            Some(
                                working
                                    .live2d
                                    .as_ref()
                                    .and_then(|l| l.runtime.part_index(pid))
                                    .ok_or_else(|| anyhow!("parent_part_id {:?} not found", pid))?,
                            )
                        } else {
                            None
                        };

                        let (tex_idx, uv_rect, aspect) =
                            if let Some(si) = item.get("sprite_index").and_then(|v| v.as_u64()) {
                                let (tidx, ref sp, aw, ah) = added_sprites
                                    .get(si as usize)
                                    .ok_or_else(|| anyhow!("sprite_index {} out of range", si))?;
                                // Refresh sprite's latest rect if a subsequent repack moved it
                                let live_sp = session
                                    .loose_sprites
                                    .get(tidx)
                                    .and_then(|v| v.iter().find(|s| s.id == sp.id))
                                    .unwrap_or(sp);
                                let (cur_w, cur_h) = working
                                    .textures()
                                    .get(*tidx)
                                    .map(|t| (t.width, t.height))
                                    .unwrap_or((*aw, *ah));
                                let asp = live_sp.width.max(1) as f32 / live_sp.height.max(1) as f32;
                                (*tidx, live_sp.uv_rect(cur_w, cur_h), asp)
                            } else {
                                let tidx = item
                                    .get("texture_index")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(0) as usize;
                                let uv = item
                                    .get("uv_rect")
                                    .and_then(|v| v.as_array())
                                    .filter(|a| a.len() >= 4)
                                    .map(|a| {
                                        [
                                            a[0].as_f64().unwrap_or(0.0) as f32,
                                            a[1].as_f64().unwrap_or(0.0) as f32,
                                            a[2].as_f64().unwrap_or(1.0) as f32,
                                            a[3].as_f64().unwrap_or(1.0) as f32,
                                        ]
                                    })
                                    .unwrap_or([0.0, 0.0, 1.0, 1.0]);
                                let (tw, th) = working
                                    .textures()
                                    .get(tidx)
                                    .map(|t| (t.width.max(1) as f32, t.height.max(1) as f32))
                                    .unwrap_or((1.0, 1.0));
                                let asp = (((uv[2] - uv[0]).abs() * tw).max(1.0))
                                    / (((uv[3] - uv[1]).abs() * th).max(1.0));
                                (tidx, uv, asp)
                            };

                        let l2d_slot = mod_tex_idx_to_l2d_slot(working, tex_idx).unwrap_or(0) as i32;
                        let world_rect = if let Some(wr) = item
                            .get("world_rect")
                            .and_then(|v| v.as_array())
                            .filter(|a| a.len() >= 4)
                        {
                            [
                                wr[0].as_f64().unwrap_or(-0.5) as f32,
                                wr[1].as_f64().unwrap_or(-0.5) as f32,
                                wr[2].as_f64().unwrap_or(0.5) as f32,
                                wr[3].as_f64().unwrap_or(0.5) as f32,
                            ]
                        } else {
                            let scale = item
                                .get("scale")
                                .and_then(|v| v.as_f64())
                                .unwrap_or(0.35) as f32;
                            let b = working
                                .live2d
                                .as_ref()
                                .map(|l| l.model_bounds)
                                .unwrap_or([-1.0, -1.0, 1.0, 1.0]);
                            let cx = (b[0] + b[2]) * 0.5;
                            let cy = (b[1] + b[3]) * 0.5;
                            let half_h = (b[3] - b[1]).max(0.2) * 0.5 * scale.clamp(0.05, 1.5);
                            let half_w = half_h * aspect.clamp(0.1, 10.0);
                            [cx - half_w, cy - half_h, cx + half_w, cy + half_h]
                        };

                        let spec = NewArtMeshSpec {
                            id: id.to_string(),
                            parent_part_idx,
                            texture_index: l2d_slot,
                            world_rect,
                            uv_rect,
                            draw_order: item
                                .get("draw_order")
                                .and_then(|v| v.as_f64())
                                .unwrap_or(900.0) as f32,
                            opacity: item
                                .get("opacity")
                                .and_then(|v| v.as_f64())
                                .unwrap_or(1.0) as f32,
                            blend_flags: item
                                .get("blend_mode")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0) as u8,
                        };
                        let new_idx = session.add_live2d_mesh(working, spec)?;
                        actions.push(format!("mesh add '{}' (#{})", id, new_idx));
                    }
                    "edit" => {
                        let did = item
                            .get("drawable_id")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| anyhow!("live2d_mesh_edits edit requires 'drawable_id'"))?;
                        let mesh_idx = working
                            .live2d
                            .as_ref()
                            .and_then(|l| l.drawable_ids.iter().position(|s| s == did))
                            .ok_or_else(|| anyhow!("ArtMesh {:?} not found", did))?;
                        let mut edit = ArtMeshEdit::default();
                        edit.new_id = item
                            .get("new_id")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        if let Some(v) = item.get("parent_part_id") {
                            if v.is_null() || v.as_str() == Some("") {
                                edit.parent_part_idx = Some(None);
                            } else if let Some(pp) = v.as_str() {
                                let pi = working
                                    .live2d
                                    .as_ref()
                                    .and_then(|l| l.runtime.part_index(pp))
                                    .ok_or_else(|| anyhow!("parent_part_id {:?} not found", pp))?;
                                edit.parent_part_idx = Some(Some(pi));
                            }
                        }
                        if let Some(tidx) = item.get("texture_index").and_then(|v| v.as_u64()) {
                            let slot =
                                mod_tex_idx_to_l2d_slot(working, tidx as usize).unwrap_or(0) as i32;
                            edit.texture_index = Some(slot);
                        }
                        edit.blend_mode = item
                            .get("blend_mode")
                            .and_then(|v| v.as_u64())
                            .map(|v| v as u8);
                        edit.opacity_set = item
                            .get("opacity")
                            .and_then(|v| v.as_f64())
                            .map(|v| v as f32);
                        edit.draw_order_set = item
                            .get("draw_order")
                            .and_then(|v| v.as_f64())
                            .map(|v| v as f32);
                        if let Some(arr_t) = item.get("translate_xy").and_then(|v| v.as_array()) {
                            if arr_t.len() >= 2 {
                                edit.translate_xy = Some([
                                    arr_t[0].as_f64().unwrap_or(0.0) as f32,
                                    arr_t[1].as_f64().unwrap_or(0.0) as f32,
                                ]);
                            }
                        }
                        if let Some(arr_s) = item.get("scale_xy").and_then(|v| v.as_array()) {
                            if arr_s.len() >= 2 {
                                edit.scale_xy = Some([
                                    arr_s[0].as_f64().unwrap_or(1.0) as f32,
                                    arr_s[1].as_f64().unwrap_or(1.0) as f32,
                                ]);
                            }
                        }
                        if let Some(arr_u) = item.get("uv_rect").and_then(|v| v.as_array()) {
                            if arr_u.len() >= 4 {
                                edit.uv_rect_set = Some([
                                    arr_u[0].as_f64().unwrap_or(0.0) as f32,
                                    arr_u[1].as_f64().unwrap_or(0.0) as f32,
                                    arr_u[2].as_f64().unwrap_or(1.0) as f32,
                                    arr_u[3].as_f64().unwrap_or(1.0) as f32,
                                ]);
                            }
                        }
                        session.edit_live2d_mesh(working, mesh_idx, edit)?;
                        actions.push(format!("mesh edit '{}'", did));
                    }
                    "delete" => {
                        let did = item
                            .get("drawable_id")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| anyhow!("live2d_mesh_edits delete requires 'drawable_id'"))?;
                        let mesh_idx = working
                            .live2d
                            .as_ref()
                            .and_then(|l| l.drawable_ids.iter().position(|s| s == did))
                            .ok_or_else(|| anyhow!("ArtMesh {:?} not found", did))?;
                        let repack = item
                            .get("repack_atlas")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(true);
                        session.delete_live2d_mesh(working, mesh_idx, repack)?;
                        actions.push(format!("mesh delete '{}' (repack={})", did, repack));
                    }
                    other => bail!("Unsupported live2d_mesh_edits op: {:?}", other),
                }
            }
        }

        patch = session.patch;
    }

    let loaded: &mut LoadedMod = match fresh_working {
        Some(ref mut w) => w,
        None => state.get_or_load_mut(path)?,
    };
    let Some(ref unity) = loaded.unity else {
        bail!("Target mod {:?} is not a UnityFS / .assets container", path);
    };

    // 1. Texture replacements / color adjustments / localized UV region edits
    if let Some(arr) = args.get("replace_textures").and_then(|v| v.as_array()) {
        for item in arr {
            let (tex_idx, tex_pid, tex_name, tex_w, tex_h, tex_rgba) =
                if let Some(name) = item.get("texture_name").and_then(|v| v.as_str()) {
                    let (i, t) = unity
                        .textures
                        .iter()
                        .enumerate()
                        .find(|(_, t)| t.name.eq_ignore_ascii_case(name))
                        .ok_or_else(|| anyhow!("Texture {:?} not found", name))?;
                    (i, t.path_id, t.name.clone(), t.width, t.height, t.rgba.clone())
                } else {
                    let idx = item
                        .get("texture_index")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                    let t = unity
                        .textures
                        .get(idx)
                        .ok_or_else(|| anyhow!("Texture index {} out of range", idx))?;
                    (idx, t.path_id, t.name.clone(), t.width, t.height, t.rgba.clone())
                };

            let (w, h, base_rgba) = if let Some(img_p) =
                item.get("image_path").and_then(|v| v.as_str())
            {
                let img = image::open(img_p)?.to_rgba8();
                let (iw, ih) = img.dimensions();
                (iw, ih, img.into_raw())
            } else {
                (tex_w, tex_h, tex_rgba)
            };

            let adj = TextureAdjustments {
                brightness: item.get("brightness").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                contrast: item.get("contrast").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                saturation: item.get("saturation").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                hue_deg: item.get("hue_deg").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                alpha_scale: item.get("alpha_scale").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                flip_h: item.get("flip_h").and_then(|v| v.as_bool()).unwrap_or(false),
                flip_v: item.get("flip_v").and_then(|v| v.as_bool()).unwrap_or(false),
            };
            let mut final_rgba = apply_texture_adjustments_rgba(w, h, &base_rgba, &adj);

            // Optional localized UV-masked region edits (linked to Live2D Parts / ArtMeshes / 3D Meshes)
            if let Some(reg_edits) = item.get("region_edits").and_then(|v| v.as_array()) {
                let part_regions =
                    extract_texture_regions(loaded, tex_idx, RegionGroupingMode::ByPart);
                let mesh_regions =
                    extract_texture_regions(loaded, tex_idx, RegionGroupingMode::ByMesh);

                for re in reg_edits {
                    let target_region = if let Some(pid) =
                        re.get("part_id").and_then(|v| v.as_str())
                    {
                        if let Some(p_idx) = loaded
                            .live2d
                            .as_ref()
                            .and_then(|l| l.runtime.part_index(pid))
                        {
                            extract_region_for_live2d_part(loaded, tex_idx, p_idx)
                        } else {
                            None
                        }
                    } else if let Some(did) = re.get("drawable_id").and_then(|v| v.as_str()) {
                        mesh_regions
                            .iter()
                            .find(|r| r.label.eq_ignore_ascii_case(did))
                            .cloned()
                    } else if let Some(rid) = re.get("region_id").and_then(|v| v.as_str()) {
                        part_regions
                            .iter()
                            .chain(mesh_regions.iter())
                            .find(|r| r.id == rid)
                            .cloned()
                    } else {
                        bail!("region_edits item requires 'part_id', 'drawable_id', or 'region_id'");
                    };

                    let region = target_region.ok_or_else(|| {
                        anyhow!("Matching UV texture region not found on texture #{}", tex_idx)
                    })?;

                    let mut layer = RegionEditLayer::from_region(&region);
                    layer.pad_px = re.get("pad_px").and_then(|v| v.as_u64()).unwrap_or(2) as u32;
                    layer.feather_px =
                        re.get("feather_px").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
                    layer.erase_transparent = re
                        .get("erase_transparent")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    layer.adjustments = TextureAdjustments {
                        brightness: re.get("brightness").and_then(|v| v.as_f64()).unwrap_or(0.0)
                            as f32,
                        contrast: re.get("contrast").and_then(|v| v.as_f64()).unwrap_or(1.0)
                            as f32,
                        saturation: re.get("saturation").and_then(|v| v.as_f64()).unwrap_or(1.0)
                            as f32,
                        hue_deg: re.get("hue_deg").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                        alpha_scale: re.get("alpha_scale").and_then(|v| v.as_f64()).unwrap_or(1.0)
                            as f32,
                        flip_h: re.get("flip_h").and_then(|v| v.as_bool()).unwrap_or(false),
                        flip_v: re.get("flip_v").and_then(|v| v.as_bool()).unwrap_or(false),
                    };
                    if let Some(arr_rgb) = re.get("tint_rgb").and_then(|v| v.as_array()) {
                        if arr_rgb.len() >= 3 {
                            layer.tint_rgb = [
                                arr_rgb[0].as_f64().unwrap_or(1.0) as f32,
                                arr_rgb[1].as_f64().unwrap_or(1.0) as f32,
                                arr_rgb[2].as_f64().unwrap_or(1.0) as f32,
                            ];
                        }
                    }
                    layer.tint_strength =
                        re.get("tint_strength").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;

                    if let Some(img_p) = re.get("image_path").and_then(|v| v.as_str()) {
                        let img = image::open(img_p)?.to_rgba8();
                        let (rw, rh) = img.dimensions();
                        let fit = !(rw == w && rh == h);
                        layer.replacement_image = Some((rw, rh, img.into_raw(), fit));
                    }

                    apply_region_edit_layer_rgba(w, h, &mut final_rgba, &layer);
                    actions.push(format!(
                        "region '{}' on texture '{}'",
                        region.label, tex_name
                    ));
                }
            }

            patch
                .texture_replacements
                .insert(tex_pid, (w, h, final_rgba));
            actions.push(format!("texture '{}' ({}x{})", tex_name, w, h));
        }
    }

    // 2. TextAsset replacements
    if let Some(arr) = args.get("replace_text_assets").and_then(|v| v.as_array()) {
        for item in arr {
            let content = item
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("replace_text_assets item missing 'content'"))?;
            let ta = if let Some(pid) = item.get("path_id").and_then(|v| v.as_i64()) {
                unity
                    .text_assets
                    .iter()
                    .find(|t| t.path_id == pid)
                    .ok_or_else(|| anyhow!("TextAsset PathID {} not found", pid))?
            } else if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                unity
                    .text_assets
                    .iter()
                    .find(|t| t.name.eq_ignore_ascii_case(name))
                    .ok_or_else(|| anyhow!("TextAsset {:?} not found", name))?
            } else {
                bail!("replace_text_assets item requires 'path_id' or 'name'");
            };
            patch
                .text_replacements
                .insert(ta.path_id, content.to_string());
            actions.push(format!("text_asset '{}' ({} B)", ta.name, content.len()));
        }
    }

    // 3. Replacement .moc3 (when not already applied before structural edits)
    if !has_structural {
        if let Some(moc_p) = args.get("replace_moc3_path").and_then(|v| v.as_str()) {
            let bytes = std::fs::read(moc_p)?;
            if !bytes.starts_with(b"MOC3") {
                bail!("File {:?} is not a valid Live2D .moc3 binary", moc_p);
            }
            let _ = mocari::moc3::Moc3CanvasInfo::parse(&bytes)
                .map_err(|e| anyhow!("Invalid .moc3 file {:?}: {}", moc_p, e))?;
            actions.push(format!("moc3 ({} B)", bytes.len()));
            patch.moc3_replacement = Some(bytes);
        }
    }

    // 4. CubismParameter default values
    if let Some(map) = args.get("cubism_parameters").and_then(|v| v.as_object()) {
        for (k, v) in map {
            if let Some(num) = v.as_f64() {
                patch.cubism_param_defaults.insert(k.clone(), num as f32);
                actions.push(format!("param '{}' = {}", k, num));
            }
        }
    }

    // 5. CubismPart opacities
    if let Some(map) = args.get("cubism_parts").and_then(|v| v.as_object()) {
        for (k, v) in map {
            if let Some(num) = v.as_f64() {
                patch.cubism_part_opacities.insert(k.clone(), num as f32);
                actions.push(format!("part '{}' = {}", k, num));
            }
        }
    }

    // If moc3_replacement was already created by structural ops AND cubism_parts/cubism_parameters were also given,
    // bake those part opacities / param defaults into the modified .moc3 as well so hidden parts persist permanently.
    if patch.moc3_replacement.is_some()
        && (!patch.cubism_part_opacities.is_empty() || !patch.cubism_param_defaults.is_empty())
    {
        if let Some(ref l2d) = loaded.live2d {
            let (baked, _) = l2d.baked_moc3_bytes(
                &patch.cubism_part_opacities,
                &patch.cubism_param_defaults,
            )?;
            patch.moc3_replacement = Some(baked);
        }
    }

    // 6. Generic TypeTree JSON patches
    if let Some(arr) = args.get("patch_assets").and_then(|v| v.as_array()) {
        for item in arr {
            let pid = item
                .get("path_id")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| anyhow!("patch_assets item missing integer 'path_id'"))?;
            let json_patch = item
                .get("json_patch")
                .ok_or_else(|| anyhow!("patch_assets item missing 'json_patch'"))?;
            let entry = unity
                .assets
                .iter()
                .find(|a| a.path_id == pid)
                .ok_or_else(|| anyhow!("Asset PathID {} not found", pid))?;
            let sf = &unity.serialized_files[entry.sf_index];
            let obj = &sf.objects[entry.obj_index];
            let mut val = sf.read_object_value(obj)?;
            val.merge_json(json_patch)?;
            let serialized = sf.write_object_value(obj, &val)?;
            patch
                .raw_object_overrides
                .insert((entry.sf_index, pid), serialized);
            actions.push(format!("asset [{}] '{}'", entry.class_name, entry.name));
        }
    }

    let out_p = Path::new(output_path);
    let modified = save_patched_unity_mod(unity, &patch, out_p, compression)?;
    let out_size = std::fs::metadata(out_p).map(|m| m.len()).unwrap_or(0);

    let mut resp = json!({
        "source_path": path,
        "output_path": output_path,
        "output_size_bytes": out_size,
        "compression": match compression {
            BundleCompression::Lz4 => "lz4",
            BundleCompression::None => "none",
        },
        "modified_objects": modified,
        "applied_changes": actions
    });
    if !sprite_reports.is_empty() {
        resp["added_sprites"] = Value::Array(sprite_reports);
    }

    Ok(vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&resp)?
    })])
}

fn tool_launch_gui_preview(args: &Value) -> Result<Vec<Value>> {
    let current_exe = std::env::current_exe()?;
    let gui_name = if cfg!(target_os = "windows") {
        "mod-previewer.exe"
    } else {
        "mod-previewer"
    };
    let gui_exe = current_exe
        .parent()
        .map(|d| d.join(gui_name))
        .filter(|p| p.is_file())
        .unwrap_or(current_exe);

    let mut cmd = std::process::Command::new(&gui_exe);
    let target = args.get("path").and_then(|v| v.as_str());
    if let Some(p) = target {
        cmd.arg(p);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;

    Ok(vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&json!({
            "launched": gui_exe.display().to_string(),
            "target": target
        }))?
    })])
}

fn resize_if_larger(img: image::RgbaImage, max_dim: u32) -> image::RgbaImage {
    let (w, h) = img.dimensions();
    if w <= max_dim && h <= max_dim {
        return img;
    }
    let scale = (max_dim as f32 / w as f32).min(max_dim as f32 / h as f32);
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
}

fn encode_rgba_png(img: &image::RgbaImage) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut buf);
    img.write_to(&mut cursor, image::ImageFormat::Png)?;
    Ok(buf)
}

fn base64_encode(input: &[u8]) -> String {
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
