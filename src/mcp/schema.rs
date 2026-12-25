use serde_json::{json, Value};

fn target_props(desc: &str) -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    m.insert(
        "path".into(),
        json!({ "type": "string", "description": format!("{} Alternatively pass 'session:<id>' or set 'session_id'.", desc) }),
    );
    m.insert(
        "session_id".into(),
        json!({ "type": "string", "description": "Optional active in-memory edit session ID from edit_session_open (inspects/renders live unsaved edits)." }),
    );
    m
}

fn edit_payload_properties() -> serde_json::Map<String, Value> {
    let region_edit_item_schema = json!({
        "type": "object",
        "properties": {
            "part_id": { "type": "string", "description": "Live2D Part ID (auto-links all ArtMeshes of that part & its children)." },
            "drawable_id": { "type": "string", "description": "Individual Live2D ArtMesh ID." },
            "region_id": { "type": "string", "description": "Exact region_id from list_texture_regions." },
            "image_path": { "type": "string", "description": "Optional replacement image for just this UV region." },
            "fit_to_bounds": { "type": "boolean", "description": "Optional explicit toggle: true=stretch image to region bbox, false=sample in full-atlas coordinates (auto-detected if omitted)." },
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

    let paste_image_item_schema = json!({
        "type": "object",
        "properties": {
            "image_path": { "type": "string", "description": "Image file path to paste onto the texture." },
            "x": { "type": "integer", "description": "Destination X pixel coordinate (top-left origin)." },
            "y": { "type": "integer", "description": "Destination Y pixel coordinate (top-left origin)." },
            "width": { "type": "integer", "description": "Optional destination width (resizes source image if specified)." },
            "height": { "type": "integer", "description": "Optional destination height (resizes source image if specified)." },
            "alpha_blend": { "type": "boolean", "description": "Alpha-composite over existing pixels (default true; false overwrites RGBA directly)." }
        },
        "required": ["image_path", "x", "y"]
    });

    let atlas_op_item_schema = json!({
        "type": "object",
        "properties": {
            "op": { "type": "string", "enum": ["add_sprite", "repack", "remove_sprite"], "description": "Insert image with zero-overlap MaxRects auto-repack, compact-repack existing atlas, or remove an unbound loose sprite." },
            "texture_index": { "type": "integer", "description": "0-based texture index (default 0)." },
            "image_path": { "type": "string", "description": "Image file path (required for 'add_sprite')." },
            "sprite_id": { "type": "string", "description": "Loose sprite ID (required for 'remove_sprite')." },
            "allow_shrink": { "type": "boolean", "description": "Allow compacting atlas to smaller power-of-two size when repacking (default true for 'repack')." }
        },
        "required": ["op"]
    });

    let texture_page_op_schema = json!({
        "type": "object",
        "properties": {
            "op": { "type": "string", "enum": ["add_page", "delete_page"], "description": "Add a new standalone texture page or delete an existing texture page (primarily for Standalone Live2D mods)." },
            "image_path": { "type": "string", "description": "Image file path (required for 'add_page')." },
            "texture_index": { "type": "integer", "description": "0-based texture index (required for 'delete_page')." }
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
            "drawable_index": { "type": "integer", "description": "Optional 0-based ArtMesh index (alternative to drawable_id)." },
            "new_id": { "type": "string", "description": "Renamed ArtMesh ID (for 'edit')." },
            "parent_part_id": { "type": "string", "description": "Parent Part ID (empty string or null for root)." },
            "parent_deformer_id": { "type": "string", "description": "Parent Deformer ID (empty string or null to detach from deformer). Lets added/edited accessories deform with head/body!" },
            "parent_deformer_index": { "type": "integer", "description": "Optional 0-based Deformer index (-1 to detach)." },
            "copy_deformer_from": { "type": "string", "description": "Copy parent_deformer from an existing ArtMesh ID (super convenient for attaching new accessories!)." },
            "texture_index": { "type": "integer", "description": "0-based mod texture index." },
            "sprite_index": { "type": "integer", "description": "Optional 0-based index into newly added sprites from atlas_operations (works for BOTH 'add' and 'edit'!)." },
            "uv_rect": { "type": "array", "items": { "type": "number" }, "description": "Explicit [u0, v0, u1, v1] normalized top-down UV rectangle." },
            "world_rect": { "type": "array", "items": { "type": "number" }, "description": "Explicit [x0, y0, x1, y1] world rectangle for 'add'." },
            "scale": { "type": "number", "description": "Relative size factor for newly added quad mesh (default 0.35)." },
            "draw_order": { "type": "number", "description": "Absolute draw order (0..1000)." },
            "draw_order_delta": { "type": "number", "description": "Relative draw order offset for 'edit'." },
            "opacity": { "type": "number", "description": "Absolute opacity (0.0..1.0)." },
            "opacity_scale": { "type": "number", "description": "Multiplicative opacity factor for 'edit'." },
            "blend_mode": { "type": "integer", "description": "0=Normal, 1=Additive, 2=Multiply." },
            "is_visible": { "type": "boolean", "description": "Toggle ArtMesh binary visibility flag in .moc3." },
            "is_enabled": { "type": "boolean", "description": "Toggle ArtMesh binary enabled flag in .moc3." },
            "is_double_sided": { "type": "boolean", "description": "Toggle double-sided rendering (disables backface culling)." },
            "is_inverted_mask": { "type": "boolean", "description": "Toggle inverted clipping mask flag." },
            "clear_masks": { "type": "boolean", "description": "Clear all clipping masks on this ArtMesh." },
            "copy_masks_from": { "type": "string", "description": "Copy clipping mask list from another ArtMesh ID." },
            "translate_xy": { "type": "array", "items": { "type": "number" }, "description": "World offset [dx, dy] across all keyforms for 'edit'." },
            "scale_xy": { "type": "array", "items": { "type": "number" }, "description": "Local scale [sx, sy] around centroid for 'edit'." },
            "rotate_deg": { "type": "number", "description": "Counter-clockwise rotation in degrees around centroid for 'edit'." },
            "set_vertices": { "type": "array", "items": { "type": "array", "items": { "type": "number" } }, "description": "Exact [[x, y], ...] world positions matching ArtMesh vertex_count." },
            "set_uvs": { "type": "array", "items": { "type": "array", "items": { "type": "number" } }, "description": "Exact [[u, v], ...] top-down UVs matching ArtMesh vertex_count." },
            "repack_atlas": { "type": "boolean", "description": "Auto-repack affected texture atlas after deleting a mesh (default true)." }
        },
        "required": ["op"]
    });

    let param_edit_item_schema = json!({
        "type": "object",
        "properties": {
            "parameter_id": { "type": "string", "description": "Existing Live2D Parameter ID." },
            "new_id": { "type": "string", "description": "Optional renamed Parameter ID in .moc3." },
            "display_name": { "type": "string", "description": "Optional display name." },
            "min": { "type": "number", "description": "Optional new minimum parameter value in .moc3." },
            "max": { "type": "number", "description": "Optional new maximum parameter value in .moc3." },
            "default": { "type": "number", "description": "Optional new default parameter value in .moc3." }
        },
        "required": ["parameter_id"]
    });

    let mut props = serde_json::Map::new();
    props.insert(
        "replace_moc3_path".into(),
        json!({ "type": "string", "description": "Optional path to a replacement Live2D .moc3 binary file." }),
    );
    props.insert(
        "texture_page_operations".into(),
        json!({ "type": "array", "description": "Add or delete standalone texture pages.", "items": texture_page_op_schema }),
    );
    props.insert(
        "atlas_operations".into(),
        json!({ "type": "array", "description": "Insert sprites with zero-overlap MaxRects auto-repacking, repack atlases, or remove loose sprites.", "items": atlas_op_item_schema }),
    );
    props.insert(
        "live2d_part_edits".into(),
        json!({ "type": "array", "description": "Add, edit/rename/reparent, or delete Live2D Parts directly in .moc3.", "items": part_edit_item_schema }),
    );
    props.insert(
        "live2d_mesh_edits".into(),
        json!({ "type": "array", "description": "Add, edit (metadata/deformer/visibility/masks/transform/vertices/UVs/sprite rebind), or delete Live2D ArtMeshes in .moc3.", "items": mesh_edit_item_schema }),
    );
    props.insert(
        "live2d_parameter_edits".into(),
        json!({ "type": "array", "description": "Edit Live2D Parameter ID, display name, min, max, or default directly in .moc3.", "items": param_edit_item_schema }),
    );
    props.insert(
        "replace_textures".into(),
        json!({
            "type": "array",
            "description": "Whole-texture replacements, color/flip grading, pixel-rect paste_images, or localized UV-masked region_edits.",
            "items": {
                "type": "object",
                "properties": {
                    "texture_index": { "type": "integer", "description": "0-based texture index (default 0 if texture_name/path_id omitted)." },
                    "texture_name": { "type": "string", "description": "Optional texture name to match." },
                    "path_id": { "type": "integer", "description": "Optional Unity Texture2D PathID to match." },
                    "image_path": { "type": "string", "description": "Optional external PNG/JPG/WebP/BMP path to replace texture pixels." },
                    "brightness": { "type": "number" },
                    "contrast": { "type": "number" },
                    "saturation": { "type": "number" },
                    "hue_deg": { "type": "number" },
                    "alpha_scale": { "type": "number" },
                    "flip_h": { "type": "boolean" },
                    "flip_v": { "type": "boolean" },
                    "paste_images": { "type": "array", "description": "Paste/composite images onto specific pixel coordinates.", "items": paste_image_item_schema },
                    "region_edits": { "type": "array", "description": "Localized UV-masked edits affecting ONLY selected Live2D Part / ArtMesh / 3D Mesh regions.", "items": region_edit_item_schema }
                }
            }
        }),
    );
    props.insert(
        "replace_text_assets".into(),
        json!({
            "type": "array",
            "description": "Replace Unity TextAssets (or Standalone Live2D physics3.json) via inline content, file_path, or base64 raw bytes.",
            "items": {
                "type": "object",
                "properties": {
                    "path_id": { "type": "integer" },
                    "name": { "type": "string" },
                    "content": { "type": "string", "description": "Inline UTF-8 text content." },
                    "file_path": { "type": "string", "description": "Load replacement text/bytes from a file on disk." },
                    "base64": { "type": "string", "description": "Base64-encoded raw bytes for binary TextAssets." },
                    "binary": { "type": "boolean", "description": "When using file_path, treat payload as raw binary bytes instead of UTF-8 text." }
                }
            }
        }),
    );
    props.insert(
        "replace_meshes".into(),
        json!({
            "type": "array",
            "description": "Replace Unity 3D Mesh geometry/normals/UVs/indices from a Wavefront .obj file.",
            "items": {
                "type": "object",
                "properties": {
                    "mesh_index": { "type": "integer" },
                    "mesh_name": { "type": "string" },
                    "path_id": { "type": "integer" },
                    "obj_path": { "type": "string", "description": "Path to Wavefront .obj file." }
                },
                "required": ["obj_path"]
            }
        }),
    );
    props.insert(
        "cubism_parameters".into(),
        json!({
            "type": "object",
            "description": "Map of Live2D Parameter ID -> default numeric value (baked into .moc3 & Unity CubismParameter).",
            "additionalProperties": { "type": "number" }
        }),
    );
    props.insert(
        "cubism_parts".into(),
        json!({
            "type": "object",
            "description": "Map of Live2D Part ID -> opacity 0.0..1.0 (baked permanently into .moc3 keyforms & Unity CubismPart).",
            "additionalProperties": { "type": "number" }
        }),
    );
    props.insert(
        "patch_assets".into(),
        json!({
            "type": "array",
            "description": "Generic TypeTree JSON patches for any Unity object. Supports resizing arrays and patching Bytes fields via {\"$base64\": \"...\"} or {\"$file\": \"...\"}.",
            "items": {
                "type": "object",
                "properties": {
                    "sf_index": { "type": "integer", "description": "Optional SerializedFile index (default: first match)." },
                    "path_id": { "type": "integer" },
                    "json_patch": { "type": "object" }
                },
                "required": ["path_id", "json_patch"]
            }
        }),
    );
    props.insert(
        "replace_raw_objects".into(),
        json!({
            "type": "array",
            "description": "Replace raw binary bytes of any Unity object directly (works even for classes without TypeTree).",
            "items": {
                "type": "object",
                "properties": {
                    "sf_index": { "type": "integer" },
                    "path_id": { "type": "integer" },
                    "file_path": { "type": "string" },
                    "base64": { "type": "string" }
                },
                "required": ["path_id"]
            }
        }),
    );
    props.insert(
        "replace_resources".into(),
        json!({
            "type": "array",
            "description": "Replace or add UnityFS binary resource streams (e.g. .resS / .resource nodes).",
            "items": {
                "type": "object",
                "properties": {
                    "resource_name": { "type": "string" },
                    "file_path": { "type": "string" },
                    "base64": { "type": "string" }
                },
                "required": ["resource_name"]
            }
        }),
    );
    props
}

pub fn tool_definitions() -> Value {
    let mut patch_mod_props = serde_json::Map::new();
    patch_mod_props.insert("path".into(), json!({ "type": "string", "description": "Source mod file or directory (UnityFS, .assets, Live2D .model3.json/.moc3 folder, or image)." }));
    patch_mod_props.insert("output_path".into(), json!({ "type": "string", "description": "Destination file path (or directory for Standalone Live2D) for the saved mod." }));
    patch_mod_props.insert("compression".into(), json!({ "type": "string", "enum": ["lz4", "none"], "description": "UnityFS compression format (default 'lz4')." }));
    patch_mod_props.extend(edit_payload_properties());

    let mut session_apply_props = serde_json::Map::new();
    session_apply_props.insert("session_id".into(), json!({ "type": "string", "description": "Active edit session ID from edit_session_open." }));
    session_apply_props.extend(edit_payload_properties());

    let inspect_props = target_props("Path to any mod file or directory.");

    let mut bundle_nodes_props = target_props("Path to UnityFS / .assets mod.");
    bundle_nodes_props.insert("search_container".into(), json!({ "type": "string", "description": "Optional substring filter on AssetBundle container paths." }));
    bundle_nodes_props.insert("container_offset".into(), json!({ "type": "integer", "description": "Pagination offset for container_paths (default 0)." }));
    bundle_nodes_props.insert("container_limit".into(), json!({ "type": "integer", "description": "Max container_paths returned (default 100, max 1000)." }));

    let mut list_assets_props = target_props("Path to UnityFS / .assets mod.");
    list_assets_props.insert("sf_index".into(), json!({ "type": "integer", "description": "Optional SerializedFile index filter." }));
    list_assets_props.insert("class_filter".into(), json!({ "type": "string", "description": "Optional Unity class prefix filter (e.g. 'Texture2D', 'AnimationClip', 'MonoBehaviour', 'Mesh', 'Material')." }));
    list_assets_props.insert("script_filter".into(), json!({ "type": "string", "description": "Optional case-insensitive MonoBehaviour script name filter (e.g. 'CubismRenderer', 'CubismPart')." }));
    list_assets_props.insert("search".into(), json!({ "type": "string", "description": "Optional case-insensitive substring match against name, class, script, container path, or PathID." }));
    list_assets_props.insert("sort_by".into(), json!({ "type": "string", "enum": ["index", "size_desc", "name", "path_id"], "description": "Sort order (default 'index')." }));
    list_assets_props.insert("offset".into(), json!({ "type": "integer", "description": "Pagination start offset (default 0)." }));
    list_assets_props.insert("limit".into(), json!({ "type": "integer", "description": "Max entries to return (default 50, max 500)." }));

    let mut get_asset_json_props = target_props("Path to UnityFS / .assets mod.");
    get_asset_json_props.insert("path_id".into(), json!({ "type": "integer", "description": "Unity object PathID from list_mod_assets." }));
    get_asset_json_props.insert("sf_index".into(), json!({ "type": "integer", "description": "Optional SerializedFile index (default: first matching PathID)." }));
    get_asset_json_props.insert("field_path".into(), json!({ "type": "string", "description": "Optional dot/bracket field path (e.g. 'm_SavedProperties.m_TexEnvs[0]') to inspect a nested field directly." }));
    get_asset_json_props.insert("max_array_items".into(), json!({ "type": "integer", "description": "Max array elements to serialize (default 64; set 0 for UNLIMITED untruncated arrays)." }));
    get_asset_json_props.insert("max_string_length".into(), json!({ "type": "integer", "description": "Max string bytes before truncating (default 2000; set 0 for UNLIMITED untruncated strings)." }));
    get_asset_json_props.insert("include_typetree".into(), json!({ "type": "boolean", "description": "Also include the full Unity TypeTree field schema for this object (default false)." }));

    let mut get_refs_props = target_props("Path to UnityFS / .assets mod.");
    get_refs_props.insert("path_id".into(), json!({ "type": "integer", "description": "Target Unity object PathID." }));
    get_refs_props.insert("sf_index".into(), json!({ "type": "integer", "description": "Optional SerializedFile index." }));
    get_refs_props.insert("include_outgoing".into(), json!({ "type": "boolean", "description": "Include PPtrs referenced BY this object (default true)." }));
    get_refs_props.insert("include_incoming".into(), json!({ "type": "boolean", "description": "Scan bundle for objects referencing THIS PathID (default true)." }));
    get_refs_props.insert("max_incoming".into(), json!({ "type": "integer", "description": "Max incoming references to return (default 100)." }));

    let mut read_text_props = target_props("Path to UnityFS / .assets mod (or Live2D folder for physics3.json).");
    read_text_props.insert("path_id".into(), json!({ "type": "integer", "description": "TextAsset PathID." }));
    read_text_props.insert("name".into(), json!({ "type": "string", "description": "TextAsset name (case-insensitive exact or substring fallback)." }));
    read_text_props.insert("index".into(), json!({ "type": "integer", "description": "0-based index into unity.text_assets." }));
    read_text_props.insert("start_line".into(), json!({ "type": "integer", "description": "Optional 1-based start line for reading large files in chunks." }));
    read_text_props.insert("line_count".into(), json!({ "type": "integer", "description": "Optional number of lines to return from start_line." }));
    read_text_props.insert("max_chars".into(), json!({ "type": "integer", "description": "Optional character cap (default 200000; 0 = unlimited)." }));
    read_text_props.insert("output_path".into(), json!({ "type": "string", "description": "Optional file path to save the full TextAsset to disk." }));

    let mut hierarchy_props = target_props("Path to UnityFS / .assets mod.");
    hierarchy_props.insert("search".into(), json!({ "type": "string", "description": "Optional substring filter to return only matching branches." }));
    hierarchy_props.insert("max_depth".into(), json!({ "type": "integer", "description": "Maximum tree depth (default 6)." }));
    hierarchy_props.insert("include_components".into(), json!({ "type": "boolean", "description": "Include attached Component / MonoBehaviour script names on each GameObject (default false)." }));

    let mut l2d_details_props = target_props("Path to Live2D mod file or directory.");
    l2d_details_props.insert("include_parameters".into(), json!({ "type": "boolean", "description": "Include parameter list with ranges & display names (default true)." }));
    l2d_details_props.insert("include_parts".into(), json!({ "type": "boolean", "description": "Include part hierarchy, drawable counts, texture slot, hidden/deleted status (default true)." }));
    l2d_details_props.insert("include_drawable_ids".into(), json!({ "type": "boolean", "description": "Include per-part list of owned ArtMesh IDs (default false)." }));
    l2d_details_props.insert("include_motions".into(), json!({ "type": "boolean", "description": "Include motions and expressions (with expression parameter deltas) (default true)." }));
    l2d_details_props.insert("include_physics".into(), json!({ "type": "boolean", "description": "Include Physics3 rigs with input/output parameter bindings (default true)." }));
    l2d_details_props.insert("include_physics_json".into(), json!({ "type": "boolean", "description": "Include raw physics3.json text if present (default false)." }));
    l2d_details_props.insert("search".into(), json!({ "type": "string", "description": "Optional case-insensitive filter across IDs and display names." }));

    let mut l2d_drawables_props = target_props("Path to Live2D mod file or directory.");
    l2d_drawables_props.insert("part_id".into(), json!({ "type": "string", "description": "Optional Part ID filter." }));
    l2d_drawables_props.insert("include_descendants".into(), json!({ "type": "boolean", "description": "When filtering by part_id, include descendant parts (default true)." }));
    l2d_drawables_props.insert("texture_index".into(), json!({ "type": "integer", "description": "Optional 0-based mod texture index filter." }));
    l2d_drawables_props.insert("search".into(), json!({ "type": "string", "description": "Case-insensitive filter on ArtMesh ID, parent Part ID/name, or deformer ID." }));
    l2d_drawables_props.insert("only_visible".into(), json!({ "type": "boolean", "description": "Return only drawables with opacity > 0.001 and non-empty triangles (default false)." }));
    l2d_drawables_props.insert("only_masked".into(), json!({ "type": "boolean", "description": "Return only drawables that use clipping masks (default false)." }));
    l2d_drawables_props.insert("include_deleted".into(), json!({ "type": "boolean", "description": "Include 0-triangle deleted drawables (default true)." }));
    l2d_drawables_props.insert("sort_by".into(), json!({ "type": "string", "enum": ["index", "draw_order", "draw_order_desc", "opacity", "vertex_count"], "description": "Sort order (default 'index')." }));
    l2d_drawables_props.insert("offset".into(), json!({ "type": "integer", "description": "Pagination offset (default 0)." }));
    l2d_drawables_props.insert("limit".into(), json!({ "type": "integer", "description": "Max drawables to return (default 100, max 500)." }));

    let mut l2d_drawable_detail_props = target_props("Path to Live2D mod file or directory.");
    l2d_drawable_detail_props.insert("drawable_id".into(), json!({ "type": "string", "description": "ArtMesh/Drawable ID." }));
    l2d_drawable_detail_props.insert("drawable_index".into(), json!({ "type": "integer", "description": "0-based ArtMesh/Drawable index." }));
    l2d_drawable_detail_props.insert("include_vertices".into(), json!({ "type": "boolean", "description": "Include world XY vertex array (default true)." }));
    l2d_drawable_detail_props.insert("include_uvs".into(), json!({ "type": "boolean", "description": "Include top-down UV array (default true)." }));
    l2d_drawable_detail_props.insert("include_indices".into(), json!({ "type": "boolean", "description": "Include triangle index array (default false)." }));
    l2d_drawable_detail_props.insert("motion_name".into(), json!({ "type": "string", "description": "Optional motion to evaluate before reading deformed vertices." }));
    l2d_drawable_detail_props.insert("motion_time".into(), json!({ "type": "number", "description": "Motion timestamp in seconds (default 0.0)." }));
    l2d_drawable_detail_props.insert("parameters".into(), json!({ "type": "object", "additionalProperties": { "type": "number" } }));

    let mut moc3_struct_props = target_props("Path to Live2D mod file or directory.");
    moc3_struct_props.insert("search_deformers".into(), json!({ "type": "string", "description": "Optional filter on deformer IDs." }));
    moc3_struct_props.insert("include_deformers".into(), json!({ "type": "boolean", "description": "Include full deformer hierarchy list (default true)." }));

    let mut motion_inspect_props = target_props("Path to Live2D or UnityFS mod.");
    motion_inspect_props.insert("motion_name".into(), json!({ "type": "string", "description": "Motion or AnimationClip name." }));
    motion_inspect_props.insert("path_id".into(), json!({ "type": "integer", "description": "Optional Unity AnimationClip PathID." }));
    motion_inspect_props.insert("search_tracks".into(), json!({ "type": "string", "description": "Optional filter across track target IDs or display names." }));
    motion_inspect_props.insert("include_other_tracks".into(), json!({ "type": "boolean", "description": "Include non-Live2D Unity Transform/Other tracks (default false)." }));
    motion_inspect_props.insert("sample_count".into(), json!({ "type": "integer", "description": "Optional number of evenly spaced time samples per track (e.g. 10, max 120)." }));
    motion_inspect_props.insert("sample_times".into(), json!({ "type": "array", "items": { "type": "number" }, "description": "Optional explicit timestamps in seconds to evaluate each track." }));
    motion_inspect_props.insert("export_motion3_path".into(), json!({ "type": "string", "description": "Optional output path to export standard .motion3.json." }));
    motion_inspect_props.insert("return_motion3_json".into(), json!({ "type": "boolean", "description": "Return full .motion3.json text inline (default false)." }));

    let mut tex_regions_props = target_props("Path to mod file or directory.");
    tex_regions_props.insert("texture_index".into(), json!({ "type": "integer", "description": "0-based texture index (default 0)." }));
    tex_regions_props.insert("grouping".into(), json!({ "type": "string", "enum": ["part", "mesh"], "description": "Group by Live2D Part ('part', default) or individual ArtMesh/3D Mesh ('mesh')." }));
    tex_regions_props.insert("search".into(), json!({ "type": "string", "description": "Optional case-insensitive filter across region label, Part ID, or display name." }));

    let mut pick_l2d_props = target_props("Path to Live2D mod file or directory.");
    pick_l2d_props.insert("pixel".into(), json!({ "type": "array", "items": { "type": "number" }, "description": "[x, y] pixel coordinates on a rendered preview image of size (width x height)." }));
    pick_l2d_props.insert("normalized".into(), json!({ "type": "array", "items": { "type": "number" }, "description": "[nx, ny] normalized 0..1 top-left coordinates on the rendered image." }));
    pick_l2d_props.insert("world".into(), json!({ "type": "array", "items": { "type": "number" }, "description": "Direct Live2D world coordinates [wx, wy]." }));
    pick_l2d_props.insert("width".into(), json!({ "type": "integer", "description": "Rendered viewport width matching render_live2d_preview (default 768)." }));
    pick_l2d_props.insert("height".into(), json!({ "type": "integer", "description": "Rendered viewport height matching render_live2d_preview (default 768)." }));
    pick_l2d_props.insert("camera_zoom".into(), json!({ "type": "number", "description": "Camera zoom matching render_live2d_preview (default 1.0)." }));
    pick_l2d_props.insert("camera_pan".into(), json!({ "type": "array", "items": { "type": "number" }, "description": "Camera pan [dx, dy] matching render_live2d_preview." }));
    pick_l2d_props.insert("world_rect".into(), json!({ "type": "array", "items": { "type": "number" }, "description": "Explicit [min_x, min_y, max_x, max_y] matching render_live2d_preview." }));
    pick_l2d_props.insert("auto_frame_solo".into(), json!({ "type": "boolean" }));
    pick_l2d_props.insert("motion_name".into(), json!({ "type": "string" }));
    pick_l2d_props.insert("motion_time".into(), json!({ "type": "number" }));
    pick_l2d_props.insert("expression_name".into(), json!({ "type": "string" }));
    pick_l2d_props.insert("parameters".into(), json!({ "type": "object", "additionalProperties": { "type": "number" } }));
    pick_l2d_props.insert("part_opacities".into(), json!({ "type": "object", "additionalProperties": { "type": "number" } }));
    pick_l2d_props.insert("solo_part".into(), json!({ "type": "string" }));
    pick_l2d_props.insert("solo_drawable".into(), json!({ "type": "string" }));
    pick_l2d_props.insert("alpha_threshold".into(), json!({ "type": "integer", "description": "Minimum texture alpha 0..255 to count as opaque hit (default 16; set 0 to hit transparent geometry too)." }));
    pick_l2d_props.insert("include_hidden".into(), json!({ "type": "boolean", "description": "Include 0-opacity drawables in hit stack (default false)." }));

    let mut hit_uv_props = target_props("Path to mod file or directory.");
    hit_uv_props.insert("texture_index".into(), json!({ "type": "integer", "description": "0-based texture index (default 0)." }));
    hit_uv_props.insert("texture_name".into(), json!({ "type": "string", "description": "Optional texture name." }));
    hit_uv_props.insert("pixel".into(), json!({ "type": "array", "items": { "type": "number" }, "description": "[x, y] pixel coordinates on the texture." }));
    hit_uv_props.insert("uv".into(), json!({ "type": "array", "items": { "type": "number" }, "description": "[u, v] normalized top-down 0..1 texture coordinates." }));
    hit_uv_props.insert("grouping".into(), json!({ "type": "string", "enum": ["part", "mesh"], "description": "Hit-test against Part regions or individual ArtMesh/3D Mesh regions (default 'mesh')." }));

    let mut export_tex_props = target_props("Path to mod file or directory.");
    export_tex_props.insert("texture_index".into(), json!({ "type": "integer", "description": "0-based texture index (default 0)." }));
    export_tex_props.insert("texture_name".into(), json!({ "type": "string", "description": "Optional texture name to match." }));
    export_tex_props.insert("path_id".into(), json!({ "type": "integer", "description": "Optional Unity Texture2D PathID to match." }));
    export_tex_props.insert("channel".into(), json!({ "type": "string", "enum": ["rgba", "rgb", "r", "g", "b", "a"], "description": "Color channel inspection mode (default 'rgba')." }));
    export_tex_props.insert("crop_rect".into(), json!({ "type": "array", "items": { "type": "integer" }, "description": "Optional pixel crop [x, y, width, height] for 1:1 detail inspection." }));
    export_tex_props.insert("overlay_uv".into(), json!({ "type": "boolean", "description": "Draw UV mesh wireframes and bounding boxes onto the exported texture image (default false)." }));
    export_tex_props.insert("overlay_grouping".into(), json!({ "type": "string", "enum": ["part", "mesh"], "description": "UV overlay grouping mode (default 'part')." }));
    export_tex_props.insert("highlight_part_id".into(), json!({ "type": "string", "description": "Highlight a specific Live2D Part's UV region in bright gold on the texture." }));
    export_tex_props.insert("highlight_drawable_id".into(), json!({ "type": "string", "description": "Highlight a specific ArtMesh's UV region in bright gold on the texture." }));
    export_tex_props.insert("output_path".into(), json!({ "type": "string", "description": "Optional destination .png path to save full-resolution image." }));
    export_tex_props.insert("return_image".into(), json!({ "type": "boolean", "description": "Return inline base64 PNG image (default true if output_path omitted)." }));
    export_tex_props.insert("max_preview_size".into(), json!({ "type": "integer", "description": "Max width/height in pixels for inline returned preview image (default 768)." }));

    let mut export_region_props = target_props("Path to mod file or directory.");
    export_region_props.insert("texture_index".into(), json!({ "type": "integer", "description": "0-based texture index (default 0; auto-inferred from part_id/drawable_id when possible)." }));
    export_region_props.insert("part_id".into(), json!({ "type": "string", "description": "Live2D Part ID to crop and export." }));
    export_region_props.insert("drawable_id".into(), json!({ "type": "string", "description": "Individual Live2D ArtMesh ID to crop and export." }));
    export_region_props.insert("region_id".into(), json!({ "type": "string", "description": "Exact region_id from list_texture_regions." }));
    export_region_props.insert("pad_px".into(), json!({ "type": "integer", "description": "Edge dilation padding in pixels (default 2)." }));
    export_region_props.insert("mask_outside".into(), json!({ "type": "boolean", "description": "Mask pixels outside the UV triangles to transparent (default true)." }));
    export_region_props.insert("output_path".into(), json!({ "type": "string", "description": "Optional .png path to save the cropped UV region." }));
    export_region_props.insert("return_image".into(), json!({ "type": "boolean", "description": "Return inline base64 PNG image (default true if output_path omitted)." }));
    export_region_props.insert("max_preview_size".into(), json!({ "type": "integer", "description": "Max width/height for inline preview (default 768)." }));

    let mut render_l2d_props = target_props("Path to Live2D mod file or directory.");
    render_l2d_props.insert("output_path".into(), json!({ "type": "string", "description": "Optional .png path to save rendered preview." }));
    render_l2d_props.insert("motion_name".into(), json!({ "type": "string", "description": "Optional animation clip or motion name (e.g. 'idle')." }));
    render_l2d_props.insert("motion_time".into(), json!({ "type": "number", "description": "Timestamp in seconds within motion (default 0.0)." }));
    render_l2d_props.insert("expression_name".into(), json!({ "type": "string", "description": "Optional Live2D Expression3 name to apply." }));
    render_l2d_props.insert("look_at".into(), json!({ "type": "array", "items": { "type": "number" }, "description": "Optional gaze target [x, y] in -1.0..1.0." }));
    render_l2d_props.insert("simulate_physics_seconds".into(), json!({ "type": "number", "description": "Optional Physics3 warmup duration in seconds (at 60 FPS, max 5.0s)." }));
    render_l2d_props.insert("gravity".into(), json!({ "type": "array", "items": { "type": "number" }, "description": "Optional physics gravity vector [gx, gy]." }));
    render_l2d_props.insert("wind".into(), json!({ "type": "array", "items": { "type": "number" }, "description": "Optional physics wind vector [wx, wy]." }));
    render_l2d_props.insert("parameters".into(), json!({ "type": "object", "description": "Optional map of parameter ID -> value override.", "additionalProperties": { "type": "number" } }));
    render_l2d_props.insert("part_opacities".into(), json!({ "type": "object", "description": "Optional map of part ID -> opacity 0.0..1.0.", "additionalProperties": { "type": "number" } }));
    render_l2d_props.insert("hide_parts".into(), json!({ "type": "array", "items": { "type": "string" }, "description": "Optional list of Part IDs (and descendants) to hide." }));
    render_l2d_props.insert("hide_drawables".into(), json!({ "type": "array", "items": { "type": "string" }, "description": "Optional list of individual ArtMesh IDs to hide." }));
    render_l2d_props.insert("solo_part".into(), json!({ "type": "string", "description": "Optional Part ID to strictly isolate." }));
    render_l2d_props.insert("solo_parts".into(), json!({ "type": "array", "items": { "type": "string" }, "description": "Optional list of Part IDs to isolate together." }));
    render_l2d_props.insert("solo_drawable".into(), json!({ "type": "string", "description": "Optional single ArtMesh ID to strictly isolate." }));
    render_l2d_props.insert("solo_drawables".into(), json!({ "type": "array", "items": { "type": "string" }, "description": "Optional list of ArtMesh IDs to isolate together." }));
    render_l2d_props.insert("auto_frame_solo".into(), json!({ "type": "boolean", "description": "Zoom camera tightly onto the soloed Part/Drawable bounding box (default false)." }));
    render_l2d_props.insert("camera_zoom".into(), json!({ "type": "number", "description": "Camera zoom multiplier (default 1.0, range 0.1..20.0)." }));
    render_l2d_props.insert("camera_pan".into(), json!({ "type": "array", "items": { "type": "number" }, "description": "Camera pan [dx, dy] in fractions of model bounds." }));
    render_l2d_props.insert("world_rect".into(), json!({ "type": "array", "items": { "type": "number" }, "description": "Explicit world viewport [min_x, min_y, max_x, max_y]." }));
    render_l2d_props.insert("wireframe".into(), json!({ "type": "boolean", "description": "Overlay cyan triangle wireframe on rendered ArtMeshes (default false)." }));
    render_l2d_props.insert("width".into(), json!({ "type": "integer", "description": "Output width in pixels (default 768, max 2048)." }));
    render_l2d_props.insert("height".into(), json!({ "type": "integer", "description": "Output height in pixels (default 768, max 2048)." }));
    render_l2d_props.insert("transparent".into(), json!({ "type": "boolean", "description": "Use transparent background (default false)." }));
    render_l2d_props.insert("background_rgba".into(), json!({ "type": "array", "items": { "type": "integer" }, "description": "Optional custom [r, g, b, a] background color." }));
    render_l2d_props.insert("return_image".into(), json!({ "type": "boolean", "description": "Return inline base64 PNG image (default true)." }));

    let mut render_mesh_props = target_props("Path to UnityFS / .assets mod containing 3D Mesh.");
    render_mesh_props.insert("mesh_index".into(), json!({ "type": "integer", "description": "0-based mesh index (default 0)." }));
    render_mesh_props.insert("mesh_name".into(), json!({ "type": "string", "description": "Optional mesh name." }));
    render_mesh_props.insert("texture_index".into(), json!({ "type": "integer", "description": "Optional 0-based texture index to map onto the mesh (default: 0 if textures exist and apply_texture!=false)." }));
    render_mesh_props.insert("texture_name".into(), json!({ "type": "string", "description": "Optional texture name to map onto the mesh." }));
    render_mesh_props.insert("apply_texture".into(), json!({ "type": "boolean", "description": "Apply texture mapping if UVs and textures exist (default true)." }));
    render_mesh_props.insert("yaw_deg".into(), json!({ "type": "number", "description": "Orbit camera yaw in degrees (default 25.0)." }));
    render_mesh_props.insert("pitch_deg".into(), json!({ "type": "number", "description": "Orbit camera pitch in degrees (default 15.0)." }));
    render_mesh_props.insert("distance".into(), json!({ "type": "number", "description": "Camera distance from normalized unit sphere (default 2.8)." }));
    render_mesh_props.insert("pan".into(), json!({ "type": "array", "items": { "type": "number" }, "description": "Camera pan [dx, dy]." }));
    render_mesh_props.insert("fov_deg".into(), json!({ "type": "number", "description": "Vertical field of view in degrees (default 45.0)." }));
    render_mesh_props.insert("wireframe".into(), json!({ "type": "boolean", "description": "Overlay wireframe edges (default false)." }));
    render_mesh_props.insert("width".into(), json!({ "type": "integer", "description": "Output width in pixels (default 768, max 2048)." }));
    render_mesh_props.insert("height".into(), json!({ "type": "integer", "description": "Output height in pixels (default 768, max 2048)." }));
    render_mesh_props.insert("transparent".into(), json!({ "type": "boolean", "description": "Transparent background (default false)." }));
    render_mesh_props.insert("output_path".into(), json!({ "type": "string", "description": "Optional .png path to save rendered preview." }));
    render_mesh_props.insert("return_image".into(), json!({ "type": "boolean", "description": "Return inline base64 PNG image (default true)." }));

    let mut export_l2d_props = target_props("Path to source mod file or directory.");
    export_l2d_props.insert("output_dir".into(), json!({ "type": "string", "description": "Destination parent directory (writes into <output_dir>/<model_name>/)." }));

    let mut export_obj_props = target_props("Path to UnityFS / .assets mod.");
    export_obj_props.insert("mesh_index".into(), json!({ "type": "integer", "description": "0-based mesh index (default 0)." }));
    export_obj_props.insert("mesh_name".into(), json!({ "type": "string", "description": "Optional mesh name." }));
    export_obj_props.insert("output_path".into(), json!({ "type": "string", "description": "Destination .obj file path." }));

    let mut export_raw_props = target_props("Path to mod file or directory.");
    export_raw_props.insert("target".into(), json!({ "type": "string", "enum": ["asset", "moc3", "resource", "serialized_file", "text_asset"], "description": "What binary payload to extract." }));
    export_raw_props.insert("path_id".into(), json!({ "type": "integer", "description": "Unity object PathID (for 'asset' or 'text_asset')." }));
    export_raw_props.insert("sf_index".into(), json!({ "type": "integer", "description": "SerializedFile index (default 0 for 'serialized_file', or filter for 'asset')." }));
    export_raw_props.insert("name".into(), json!({ "type": "string", "description": "Name lookup (for 'text_asset' or 'resource')." }));
    export_raw_props.insert("resource_name".into(), json!({ "type": "string", "description": "Resource node name e.g. 'CAB-xxx.resS' (for 'resource')." }));
    export_raw_props.insert("offset".into(), json!({ "type": "integer", "description": "Optional byte offset slice." }));
    export_raw_props.insert("length".into(), json!({ "type": "integer", "description": "Optional byte length slice." }));
    export_raw_props.insert("output_path".into(), json!({ "type": "string", "description": "Optional destination file path to write extracted bytes." }));
    export_raw_props.insert("return_base64".into(), json!({ "type": "boolean", "description": "Return base64-encoded bytes inline (default false; capped at 512KB)." }));

    Value::Array(vec![
        json!({
            "name": "inspect_mod",
            "description": "Inspect any mod file, directory, or active edit session (UnityFS AssetBundle, .assets, Live2D .model3.json/.moc3 folder, or image). Returns mod type, UnityFS nodes, class counts, textures, 3D meshes, TextAssets (with PathIDs), Live2D model stats, motions, expressions, physics rigs, and warnings.",
            "inputSchema": { "type": "object", "properties": inspect_props }
        }),
        json!({
            "name": "list_bundle_nodes",
            "description": "List all UnityFS bundle nodes (SerializedFiles with format version/object counts, and .resS/.resource binary streams) plus full paginated/searchable AssetBundle container_paths.",
            "inputSchema": { "type": "object", "properties": bundle_nodes_props }
        }),
        json!({
            "name": "list_mod_assets",
            "description": "List and search Unity objects inside a UnityFS AssetBundle or .assets file with pagination, class filtering, MonoBehaviour script filtering, and sorting.",
            "inputSchema": { "type": "object", "properties": list_assets_props }
        }),
        json!({
            "name": "get_asset_json",
            "description": "Deserialize any Unity object by PathID via its generic TypeTree into JSON. Supports untruncated reads (max_array_items=0, max_string_length=0), dot/bracket field_path drill-down, and optional TypeTree schema export.",
            "inputSchema": { "type": "object", "properties": get_asset_json_props, "required": ["path_id"] }
        }),
        json!({
            "name": "get_asset_references",
            "description": "Trace Unity PPtr object references: returns all outgoing PPtrs referenced BY an object and all incoming objects referencing THIS PathID (great for finding GameObject <-> Material <-> Texture2D <-> AnimationClip links).",
            "inputSchema": { "type": "object", "properties": get_refs_props, "required": ["path_id"] }
        }),
        json!({
            "name": "read_text_asset",
            "description": "Read full untruncated content (or line range) of any Unity TextAsset (physics3.json, pose3.json, scripts, JSON configs) by PathID, name, or index, optionally saving to disk.",
            "inputSchema": { "type": "object", "properties": read_text_props }
        }),
        json!({
            "name": "get_mod_hierarchy",
            "description": "Return the GameObject Transform hierarchy tree of a UnityFS mod bundle, optionally including attached Components & MonoBehaviour scripts.",
            "inputSchema": { "type": "object", "properties": hierarchy_props }
        }),
        json!({
            "name": "list_live2d_details",
            "description": "List Live2D parameters (index, display name, min/max/default/value), full Part hierarchy (parent, breadcrumb, drawable count, primary texture, hidden/deleted flags), motions, expressions (with parameter deltas), and Physics3 rig input/output bindings.",
            "inputSchema": { "type": "object", "properties": l2d_details_props }
        }),
        json!({
            "name": "list_live2d_drawables",
            "description": "List, filter, and sort all Live2D ArtMeshes/Drawables with complete metadata: parent Part, parent Deformer, texture slot, draw_order, render_order, opacity, blend_mode, double_sided, inverted_mask, clipping mask IDs, visibility/enabled flags, vertex/triangle/keyform counts, world_bounds, uv_bounds, and pixel_bounds.",
            "inputSchema": { "type": "object", "properties": l2d_drawables_props }
        }),
        json!({
            "name": "get_live2d_drawable_details",
            "description": "Deeply inspect a single Live2D ArtMesh: deformer ancestor chain, keyform opacities/draw orders, masks, and optional exact deformed vertices, UVs, and triangle indices (at default or evaluated motion/parameter pose).",
            "inputSchema": { "type": "object", "properties": l2d_drawable_detail_props }
        }),
        json!({
            "name": "inspect_live2d_moc3_structure",
            "description": "Inspect raw .moc3 binary header, endianness, section counts, and full Deformer hierarchy (Warp/Rotation deformers, parent parts, parent deformers) needed for rigging/deformer attachment.",
            "inputSchema": { "type": "object", "properties": moc3_struct_props }
        }),
        json!({
            "name": "inspect_live2d_motion",
            "description": "Inspect decoded tracks & curves of any Live2D motion or Unity AnimationClip (Parameter, PartOpacity, Other tracks with min/max/start/end values and optional sampled curves), and optionally export to .motion3.json.",
            "inputSchema": { "type": "object", "properties": motion_inspect_props }
        }),
        json!({
            "name": "list_texture_regions",
            "description": "List all used UV regions on a mod's texture atlas linked to Live2D Parts/ArtMeshes or Unity 3D Meshes (including pixel/UV bounds, display names, part breadcrumbs, and unbound loose sprites in edit sessions).",
            "inputSchema": { "type": "object", "properties": tex_regions_props }
        }),
        json!({
            "name": "pick_live2d_point",
            "description": "Pixel-exact front-to-back hit-test at rendered pixel [x,y], normalized [nx,ny], or world [wx,wy] coordinates in Live2D space (matching render_live2d_preview camera & pose). Returns topmost hit and full overlapping ArtMesh/Part stack with sampled alpha and texture UV.",
            "inputSchema": { "type": "object", "properties": pick_l2d_props }
        }),
        json!({
            "name": "hit_test_texture_uv",
            "description": "Hit-test a texture atlas at pixel [x,y] or normalized [u,v] to find which Live2D Parts/ArtMeshes or 3D Meshes cover that point, plus the exact RGBA pixel color.",
            "inputSchema": { "type": "object", "properties": hit_uv_props }
        }),
        json!({
            "name": "export_texture_png",
            "description": "Decode/export a Texture2D or image to PNG with optional RGBA channel filtering, pixel crop_rect, and UV mesh wireframe/highlight overlay visualization.",
            "inputSchema": { "type": "object", "properties": export_tex_props }
        }),
        json!({
            "name": "export_texture_region_png",
            "description": "Crop and UV-mask a single Live2D Part, ArtMesh, or 3D Mesh region from a texture atlas as a clean PNG (for inspection or external repainting before re-importing via region_edits).",
            "inputSchema": { "type": "object", "properties": export_region_props }
        }),
        json!({
            "name": "render_live2d_preview",
            "description": "Headlessly render a Live2D mod (or live edit session) to PNG with motion, expression, gaze look_at, Physics3 simulation, parameter/part overrides, hide lists, multi-part/drawable solo with auto_frame_solo zoom, custom camera zoom/pan/world_rect, and wireframe overlay.",
            "inputSchema": { "type": "object", "properties": render_l2d_props }
        }),
        json!({
            "name": "render_mesh_preview",
            "description": "Headlessly render a Unity 3D Mesh to PNG using a pure-Rust Z-buffered CPU renderer with orbit camera (yaw/pitch/distance/pan), optional texture mapping, lighting, and wireframe overlay.",
            "inputSchema": { "type": "object", "properties": render_mesh_props }
        }),
        json!({
            "name": "export_live2d_folder",
            "description": "Export a UnityFS Live2D mod, standalone Live2D model, or active edit session into a standard Live2D directory (<output_dir>/<model_name>/).",
            "inputSchema": { "type": "object", "properties": export_l2d_props, "required": ["output_dir"] }
        }),
        json!({
            "name": "export_mesh_obj",
            "description": "Export a Unity 3D Mesh to Wavefront .obj format.",
            "inputSchema": { "type": "object", "properties": export_obj_props, "required": ["output_path"] }
        }),
        json!({
            "name": "export_raw_asset",
            "description": "Extract raw binary bytes from a mod (any Unity object by PathID, Live2D .moc3 binary, .resS/.resource stream, SerializedFile node, or TextAsset raw bytes) to disk and/or base64.",
            "inputSchema": { "type": "object", "properties": export_raw_props, "required": ["target"] }
        }),
        json!({
            "name": "diff_mods",
            "description": "Compare two mods (or a mod vs an active edit session) across textures (dimensions & exact pixel diff metrics), Live2D parts/drawables/parameters/motions, Unity assets (added/removed/modified PathIDs), and TextAssets.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path_a": { "type": "string", "description": "Baseline mod path (or 'session:<id>')." },
                    "session_id_a": { "type": "string", "description": "Optional baseline edit session ID." },
                    "path_b": { "type": "string", "description": "Target/modified mod path (or 'session:<id>')." },
                    "session_id_b": { "type": "string", "description": "Optional target edit session ID." },
                    "compare_pixels": { "type": "boolean", "description": "Compute exact pixel-by-pixel diff counts on matching textures (default true)." }
                }
            }
        }),
        json!({
            "name": "patch_mod",
            "description": "Universal one-shot mod editor & repacker supporting ALL mod formats (UnityFS AssetBundle, .assets, Standalone Live2D folder/.moc3, and Standalone Images). Supports whole/region/paste texture edits, zero-overlap MaxRects atlas sprite insertion/repacking, full .moc3 Part/ArtMesh/Deformer/Mask/Parameter editing, 3D Mesh .obj replacement, TextAsset text/file/binary replacement, TypeTree JSON patching (with array resizing & $base64/$file), raw object/resource binary replacement, and permanent hiding/baking.",
            "inputSchema": { "type": "object", "properties": patch_mod_props.clone(), "required": ["path", "output_path"] }
        }),
        json!({
            "name": "patch_unity_mod",
            "description": "Backwards-compatible alias of patch_mod for editing and repacking UnityFS / .assets (and standalone) mods.",
            "inputSchema": { "type": "object", "properties": patch_mod_props, "required": ["path", "output_path"] }
        }),
        json!({
            "name": "edit_session_open",
            "description": "Open a mod into a live in-memory editing session so you can apply edits, visually preview via render_live2d_preview/export_texture_png/pick_live2d_point in milliseconds without repacking to disk, selectively revert mistakes, and save once ready.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Source mod file or directory." },
                    "session_id": { "type": "string", "description": "Optional custom session ID (auto-generated if omitted)." }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "edit_session_apply",
            "description": "Apply any combination of edits (textures, regions, pastes, atlas ops, texture pages, Live2D parts/meshes/parameters/moc3, 3D meshes, TextAssets, TypeTree JSON, raw objects/resources) immediately in memory to an open edit session.",
            "inputSchema": { "type": "object", "properties": session_apply_props, "required": ["session_id"] }
        }),
        json!({
            "name": "edit_session_status",
            "description": "Inspect pending edits, change log, and loose atlas sprites of an active edit session (or list all open sessions if session_id is omitted).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Optional session ID (lists all active sessions if omitted)." }
                }
            }
        }),
        json!({
            "name": "edit_session_revert",
            "description": "Selectively or completely revert edits in an active edit session without losing unrelated edits.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Active edit session ID." },
                    "scope": { "type": "string", "enum": ["all", "texture", "region", "moc3", "text_asset", "asset", "loose_sprite"], "description": "What to revert." },
                    "texture_index": { "type": "integer", "description": "0-based texture index (for 'texture', 'region', 'loose_sprite')." },
                    "region_id": { "type": "string", "description": "Region ID (for 'region')." },
                    "sprite_id": { "type": "string", "description": "Loose sprite ID (for 'loose_sprite')." },
                    "path_id": { "type": "integer", "description": "Unity PathID (for 'text_asset' or 'asset')." },
                    "name": { "type": "string", "description": "TextAsset name (for 'text_asset')." }
                },
                "required": ["session_id", "scope"]
            }
        }),
        json!({
            "name": "edit_session_save",
            "description": "Save/repack all pending changes in an active edit session to disk (supports UnityFS, .assets, Standalone Live2D folder, .moc3, and Standalone Images) and invalidate read caches.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Active edit session ID." },
                    "output_path": { "type": "string", "description": "Destination file or directory path." },
                    "compression": { "type": "string", "enum": ["lz4", "none"], "description": "UnityFS compression format (default 'lz4')." },
                    "close_after_save": { "type": "boolean", "description": "Close the session automatically after saving (default false)." }
                },
                "required": ["session_id", "output_path"]
            }
        }),
        json!({
            "name": "edit_session_close",
            "description": "Close an active edit session and free its memory.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Active edit session ID to close." }
                },
                "required": ["session_id"]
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
