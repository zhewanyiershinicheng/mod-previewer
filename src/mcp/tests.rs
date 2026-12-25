use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use super::state::McpState;
use super::{dispatch_tool, handle_jsonrpc_message};
use crate::renderer::mesh_cpu::{render_mesh_rgba, Mesh3dRenderOptions};
use crate::unity::mesh::DecodedUnityMesh;
use crate::unity::serialized::UnityValue;

fn call_json(state: &mut McpState, tool: &str, args: Value) -> Value {
    let content = dispatch_tool(state, tool, &args)
        .unwrap_or_else(|e| panic!("tool {} failed: {:#}", tool, e));
    let txt = content[0]
        .get("text")
        .and_then(|v| v.as_str())
        .expect("text content");
    serde_json::from_str(txt).unwrap_or_else(|e| panic!("invalid JSON from {}: {} ({})", tool, e, txt))
}

fn unique_tmp_path(name: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("mod_previewer_mcp_test_{}_{}_{}", std::process::id(), n, name))
}

#[test]
fn protocol_initialize_and_tools_list_complete() {
    let mut state = McpState::new();

    // Notification must return None
    let notif = json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {} });
    assert!(handle_jsonrpc_message(&mut state, &notif).is_none());

    // Initialize
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "test", "version": "1.0" } }
    });
    let init_resp = handle_jsonrpc_message(&mut state, &init_req).unwrap();
    assert_eq!(init_resp["result"]["protocolVersion"], "2025-03-26");

    // tools/list
    let list_req = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} });
    let list_resp = handle_jsonrpc_message(&mut state, &list_req).unwrap();
    let tools = list_resp["result"]["tools"].as_array().expect("tools array");
    assert!(tools.len() >= 30, "expected >=30 tools, got {}", tools.len());

    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for expected in [
        "inspect_mod",
        "list_bundle_nodes",
        "list_mod_assets",
        "get_asset_json",
        "get_asset_references",
        "read_text_asset",
        "get_mod_hierarchy",
        "list_live2d_details",
        "list_live2d_drawables",
        "get_live2d_drawable_details",
        "inspect_live2d_moc3_structure",
        "inspect_live2d_motion",
        "list_texture_regions",
        "pick_live2d_point",
        "hit_test_texture_uv",
        "export_texture_png",
        "export_texture_region_png",
        "render_live2d_preview",
        "render_mesh_preview",
        "export_live2d_folder",
        "export_mesh_obj",
        "export_raw_asset",
        "diff_mods",
        "patch_mod",
        "patch_unity_mod",
        "edit_session_open",
        "edit_session_apply",
        "edit_session_status",
        "edit_session_revert",
        "edit_session_save",
        "edit_session_close",
        "launch_gui_preview",
    ] {
        assert!(names.contains(&expected), "missing MCP tool: {}", expected);
    }

    // Unknown tool returns isError: true
    let bad_req = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": { "name": "nonexistent_tool", "arguments": {} }
    });
    let bad_resp = handle_jsonrpc_message(&mut state, &bad_req).unwrap();
    assert_eq!(bad_resp["result"]["isError"], true);
}

#[test]
fn cache_invalidation_and_standalone_image_session_lifecycle() {
    let mut state = McpState::new();
    let img_path = unique_tmp_path("base.png");
    let sticker_path = unique_tmp_path("sticker.png");
    let out_path = unique_tmp_path("edited.png");

    // 1. Write 32x32 blue image and inspect it
    image::RgbaImage::from_pixel(32, 32, image::Rgba([20, 40, 200, 255]))
        .save(&img_path)
        .unwrap();
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
        .save(&sticker_path)
        .unwrap();

    let info1 = call_json(&mut state, "inspect_mod", json!({ "path": img_path }));
    assert_eq!(info1["textures"][0]["width"], 32);

    // 2. Overwrite same path with 64x48 image -> cache MUST detect change immediately!
    image::RgbaImage::from_pixel(64, 48, image::Rgba([10, 180, 30, 255]))
        .save(&img_path)
        .unwrap();
    let info2 = call_json(&mut state, "inspect_mod", json!({ "path": img_path }));
    assert_eq!(info2["textures"][0]["width"], 64);
    assert_eq!(info2["textures"][0]["height"], 48);

    // 3. Open stateful edit session, paste sticker, diff live session vs original, revert, re-apply, save
    let opened = call_json(
        &mut state,
        "edit_session_open",
        json!({ "path": img_path, "session_id": "img_sess" }),
    );
    assert_eq!(opened["session_id"], "img_sess");

    let applied = call_json(
        &mut state,
        "edit_session_apply",
        json!({
            "session_id": "img_sess",
            "replace_textures": [{
                "texture_index": 0,
                "paste_images": [{ "image_path": sticker_path, "x": 4, "y": 4, "alpha_blend": false }]
            }]
        }),
    );
    assert!(applied["pending_edit_count"].as_u64().unwrap() >= 1);

    // Diff original file vs live in-memory session -> exactly 8*8 = 64 pixels changed!
    let diff = call_json(
        &mut state,
        "diff_mods",
        json!({ "path_a": img_path, "session_id_b": "img_sess" }),
    );
    assert_eq!(diff["textures"]["changed_count"], 1);
    assert_eq!(diff["textures"]["changes"][0]["changed_pixels"], 64);

    // Inspect via `path: "session:img_sess"` and export cropped channel R
    let exp_content = dispatch_tool(
        &mut state,
        "export_texture_png",
        &json!({
            "path": "session:img_sess",
            "channel": "r",
            "crop_rect": [4, 4, 8, 8],
            "return_image": true
        }),
    )
    .unwrap();
    assert_eq!(exp_content.len(), 2);
    let exp_meta: Value = serde_json::from_str(exp_content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(exp_meta["output_size"], json!([8, 8]));
    assert_eq!(exp_content[1]["mimeType"], "image/png");

    // Save session to disk & verify
    let saved = call_json(
        &mut state,
        "edit_session_save",
        json!({ "session_id": "img_sess", "output_path": out_path }),
    );
    assert!(saved["output_size_bytes"].as_u64().unwrap() > 0);
    let saved_img = image::open(&out_path).unwrap().to_rgba8();
    assert_eq!(saved_img.get_pixel(5, 5).0, [255, 0, 0, 255]);
    assert_eq!(saved_img.get_pixel(0, 0).0, [10, 180, 30, 255]);

    // Revert texture inside session -> diff becomes 0!
    let rev = call_json(
        &mut state,
        "edit_session_revert",
        json!({ "session_id": "img_sess", "scope": "texture", "texture_index": 0 }),
    );
    assert_eq!(rev["reverted"], true);
    let diff2 = call_json(
        &mut state,
        "diff_mods",
        json!({ "path_a": img_path, "session_id_b": "img_sess" }),
    );
    assert_eq!(diff2["textures"]["changed_count"], 0);

    // Close session
    let closed = call_json(&mut state, "edit_session_close", json!({ "session_id": "img_sess" }));
    assert_eq!(closed["closed"], true);

    let _ = std::fs::remove_file(&img_path);
    let _ = std::fs::remove_file(&sticker_path);
    let _ = std::fs::remove_file(&out_path);
}

#[test]
fn unity_value_helpers_and_cpu_3d_mesh_roundtrip() {
    // 1. UnityValue path lookup, PPtr collection, and untruncated JSON output
    let long_str = "a".repeat(3500);
    let val = UnityValue::Object(vec![
        ("m_Name".into(), UnityValue::String("HeroMat".into())),
        ("m_Long".into(), UnityValue::String(long_str.clone())),
        (
            "m_Items".into(),
            UnityValue::Array(vec![UnityValue::Object(vec![
                ("m_FileID".into(), UnityValue::Int(0)),
                ("m_PathID".into(), UnityValue::Int(424242)),
            ])]),
        ),
    ]);

    assert_eq!(val.get_by_path("m_Items[0].m_PathID").and_then(|v| v.as_i64()), Some(424242));
    assert_eq!(val.get_by_path("m_Items.0.m_PathID").and_then(|v| v.as_i64()), Some(424242));

    let mut pptrs = Vec::new();
    val.collect_pptrs("", &mut pptrs);
    assert_eq!(pptrs, vec![("m_Items[0]".to_string(), 0, 424242)]);

    let trunc = val.to_json_with_limits(Some(64), Some(2000));
    assert!(trunc["m_Long"].as_str().unwrap().len() < 2100);
    let full = val.to_json_with_limits(None, None);
    assert_eq!(full["m_Long"].as_str().unwrap().len(), 3500);

    // 2. OBJ parse -> export -> headless CPU 3D render
    let obj = "\
v -1 -1 0
v 1 -1 0
v 1 1 0
v -1 1 0
vt 0 0
vt 1 0
vt 1 1
vt 0 1
f 1/1 2/2 3/3 4/4
";
    let mesh = DecodedUnityMesh::from_obj_string("Quad", obj).unwrap();
    assert_eq!(mesh.positions.len(), 4);
    assert_eq!(mesh.triangle_count(), 2);
    let obj_out = mesh.to_obj_string();
    assert!(obj_out.contains("o Quad"));

    let img = render_mesh_rgba(
        &mesh,
        None,
        &Mesh3dRenderOptions {
            width: 128,
            height: 128,
            wireframe: true,
            bg_rgba: None,
            ..Default::default()
        },
    );
    assert_eq!(img.dimensions(), (128, 128));
    // Center pixel should be shaded (opaque)
    assert_eq!(img.get_pixel(64, 64).0[3], 255);
}

#[test]
fn real_live2d_unityfs_full_mcp_workflow() {
    let sample = Path::new(r"c:\Users\az\Music\fengyun_4");
    if !sample.is_file() {
        return;
    }

    let mut state = McpState::new();
    let sample_s = sample.to_string_lossy().into_owned();

    // 1. Deep Unity & Live2D inspection
    let insp = call_json(&mut state, "inspect_mod", json!({ "path": &sample_s }));
    assert!(insp["live2d"]["drawable_count"].as_u64().unwrap() > 10);

    let nodes = call_json(&mut state, "list_bundle_nodes", json!({ "path": &sample_s }));
    assert!(!nodes["serialized_files"].as_array().unwrap().is_empty());

    let moc_st = call_json(&mut state, "inspect_live2d_moc3_structure", json!({ "path": &sample_s }));
    assert!(moc_st["counts"]["art_meshes"].as_u64().unwrap() > 10);

    let drawables = call_json(
        &mut state,
        "list_live2d_drawables",
        json!({ "path": &sample_s, "only_visible": true, "sort_by": "draw_order_desc", "limit": 10 }),
    );
    let first_draw_id = drawables["drawables"][0]["id"].as_str().unwrap().to_string();

    let draw_det = call_json(
        &mut state,
        "get_live2d_drawable_details",
        json!({ "path": &sample_s, "drawable_id": &first_draw_id, "include_indices": true }),
    );
    assert!(draw_det["vertex_count"].as_u64().unwrap() >= 3);

    // 2. Motion inspection
    let mot = call_json(
        &mut state,
        "inspect_live2d_motion",
        json!({ "path": &sample_s, "sample_count": 5 }),
    );
    assert!(mot["track_count"].as_u64().unwrap() > 0);

    // 3. Read full TextAsset (untruncated)
    if let Some(ta) = insp["unity"]["text_assets"].as_array().and_then(|a| a.first()) {
        let ta_pid = ta["path_id"].as_i64().unwrap();
        let read_ta = call_json(
            &mut state,
            "read_text_asset",
            json!({ "path": &sample_s, "path_id": ta_pid }),
        );
        assert_eq!(read_ta["truncated"], false);
    }

    // 4. Asset references & untruncated JSON with TypeTree
    let assets = call_json(
        &mut state,
        "list_mod_assets",
        json!({ "path": &sample_s, "class_filter": "GameObject", "limit": 5 }),
    );
    let go_pid = assets["assets"][0]["path_id"].as_i64().unwrap();
    let refs = call_json(&mut state, "get_asset_references", json!({ "path": &sample_s, "path_id": go_pid }));
    assert!(refs["outgoing_count"].as_u64().unwrap() >= 1);
    let go_json = call_json(
        &mut state,
        "get_asset_json",
        json!({ "path": &sample_s, "path_id": go_pid, "include_typetree": true }),
    );
    assert!(go_json["typetree"]["children"].is_array());

    // 5. Render preview + pick_live2d_point + export_texture_region_png
    let render_res = dispatch_tool(
        &mut state,
        "render_live2d_preview",
        &json!({
            "path": &sample_s,
            "width": 256,
            "height": 256,
            "wireframe": true,
            "auto_frame_solo": true,
            "solo_drawable": &first_draw_id
        }),
    )
    .unwrap();
    assert_eq!(render_res.len(), 2);

    let pick = call_json(
        &mut state,
        "pick_live2d_point",
        json!({ "path": &sample_s, "normalized": [0.5, 0.5], "width": 256, "height": 256 }),
    );
    assert!(pick["camera_bounds"].is_array());

    let reg_exp = dispatch_tool(
        &mut state,
        "export_texture_region_png",
        &json!({ "path": &sample_s, "drawable_id": &first_draw_id, "return_image": true }),
    )
    .unwrap();
    assert_eq!(reg_exp.len(), 2);

    // 6. Live edit session: edit drawable & parameter, diff against original, save to Standalone Live2D folder & patch Standalone Live2D!
    let _ = call_json(
        &mut state,
        "edit_session_open",
        json!({ "path": &sample_s, "session_id": "l2d_s" }),
    );
    let _ = call_json(
        &mut state,
        "edit_session_apply",
        json!({
            "session_id": "l2d_s",
            "live2d_mesh_edits": [{
                "op": "edit",
                "drawable_id": &first_draw_id,
                "rotate_deg": 5.0,
                "is_double_sided": true,
                "opacity_scale": 0.5
            }]
        }),
    );
    let diff = call_json(
        &mut state,
        "diff_mods",
        json!({ "path_a": &sample_s, "session_id_b": "l2d_s", "compare_pixels": false }),
    );
    assert_eq!(diff["live2d"]["moc3_identical"], false);
    assert!(diff["live2d"]["drawables_modified_count"].as_u64().unwrap() >= 1);

    let l2d_dir = unique_tmp_path("l2d_export");
    let l2d_patched = unique_tmp_path("l2d_patched");
    let exp_dir = call_json(
        &mut state,
        "export_live2d_folder",
        json!({ "session_id": "l2d_s", "output_dir": &l2d_dir }),
    );
    let exported_model_dir = exp_dir["output_dir"].as_str().unwrap().to_string();

    // Patch the exported Standalone Live2D folder directly with patch_mod!
    let patched_l2d = call_json(
        &mut state,
        "patch_mod",
        json!({
            "path": &exported_model_dir,
            "output_path": &l2d_patched,
            "live2d_part_edits": [{ "op": "add", "id": "PartMcpStandaloneTest", "display_name": "MCP测试部件" }]
        }),
    );
    assert!(!patched_l2d["applied_changes"].as_array().unwrap().is_empty());

    let verify_l2d = call_json(&mut state, "list_live2d_details", json!({ "path": &l2d_patched, "search": "PartMcpStandaloneTest" }));
    assert_eq!(verify_l2d["parts"].as_array().unwrap().len(), 1);

    let _ = std::fs::remove_dir_all(&l2d_dir);
    let _ = std::fs::remove_dir_all(&l2d_patched);
}

/// Build a real, spec-compliant UnityFS v6 bundle containing a v17 SerializedFile with:
/// - GameObject (PathID 10) referencing Transform (PathID 20)
/// - Transform (PathID 20) referencing GameObject (PathID 10)
/// - TextAsset (PathID 30) with >3000-char JSON text (tests untruncated read_text_asset + get_asset_json)
/// - Texture2D (PathID 40) 8x8 RGBA32 streamed from `CAB-test.resS`
/// - Mesh (PathID 50) 3D triangle mesh (tests render_mesh_preview + export_mesh_obj + replace_meshes)
fn build_synthetic_unityfs_bundle(out_path: &Path) {
    use crate::unity::bundle::BundleHeader;
    use crate::unity::serialized::EndianWriter;
    use crate::unity::writer::{write_unity_fs, BundleCompression};

    struct NodeSpec<'a> {
        level: u8,
        type_flags: u8,
        ty: &'a str,
        name: &'a str,
        meta_flag: u32,
    }

    fn write_type(w: &mut EndianWriter, class_id: i32, nodes: &[NodeSpec]) {
        w.write_i32(class_id);
        w.write_u8(0); // is_stripped
        w.write_i16(-1); // script_type_index
        w.write_bytes(&[0u8; 16]); // old_type_hash

        let mut str_buf = Vec::new();
        let mut intern = |s: &str| -> u32 {
            let off = str_buf.len() as u32;
            str_buf.extend_from_slice(s.as_bytes());
            str_buf.push(0);
            off
        };

        let mut raw_nodes = Vec::new();
        for (i, n) in nodes.iter().enumerate() {
            let to = intern(n.ty);
            let no = intern(n.name);
            raw_nodes.push((n.level, n.type_flags, to, no, i as i32, n.meta_flag));
        }

        w.write_i32(raw_nodes.len() as i32);
        w.write_i32(str_buf.len() as i32);
        for (lvl, tf, to, no, idx, mf) in raw_nodes {
            w.write_u16(1);
            w.write_u8(lvl);
            w.write_u8(tf);
            w.write_u32(to);
            w.write_u32(no);
            w.write_i32(-1);
            w.write_i32(idx);
            w.write_u32(mf);
        }
        w.write_bytes(&str_buf);
    }

    // Type 0: GameObject (class 1)
    let go_nodes = [
        NodeSpec { level: 0, type_flags: 0, ty: "GameObject", name: "Base", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "vector", name: "m_Component", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 1, ty: "Array", name: "Array", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 0, ty: "int", name: "size", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 0, ty: "ComponentPair", name: "data", meta_flag: 0 },
        NodeSpec { level: 4, type_flags: 0, ty: "PPtr<Component>", name: "component", meta_flag: 0 },
        NodeSpec { level: 5, type_flags: 0, ty: "int", name: "m_FileID", meta_flag: 0 },
        NodeSpec { level: 5, type_flags: 0, ty: "SInt64", name: "m_PathID", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "unsigned int", name: "m_Layer", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "string", name: "m_Name", meta_flag: 0x4000 },
        NodeSpec { level: 1, type_flags: 0, ty: "bool", name: "m_IsActive", meta_flag: 0x4000 },
    ];
    // Type 1: Transform (class 4)
    let tr_nodes = [
        NodeSpec { level: 0, type_flags: 0, ty: "Transform", name: "Base", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "PPtr<GameObject>", name: "m_GameObject", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "int", name: "m_FileID", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "SInt64", name: "m_PathID", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "vector", name: "m_Children", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 1, ty: "Array", name: "Array", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 0, ty: "int", name: "size", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 0, ty: "PPtr<Transform>", name: "data", meta_flag: 0 },
        NodeSpec { level: 4, type_flags: 0, ty: "int", name: "m_FileID", meta_flag: 0 },
        NodeSpec { level: 4, type_flags: 0, ty: "SInt64", name: "m_PathID", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "PPtr<Transform>", name: "m_Father", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "int", name: "m_FileID", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "SInt64", name: "m_PathID", meta_flag: 0 },
    ];
    // Type 2: TextAsset (class 49)
    let ta_nodes = [
        NodeSpec { level: 0, type_flags: 0, ty: "TextAsset", name: "Base", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "string", name: "m_Name", meta_flag: 0x4000 },
        NodeSpec { level: 1, type_flags: 0, ty: "string", name: "m_Script", meta_flag: 0x4000 },
    ];
    // Type 3: Texture2D (class 28)
    let tex_nodes = [
        NodeSpec { level: 0, type_flags: 0, ty: "Texture2D", name: "Base", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "string", name: "m_Name", meta_flag: 0x4000 },
        NodeSpec { level: 1, type_flags: 0, ty: "int", name: "m_Width", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "int", name: "m_Height", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "unsigned int", name: "m_CompleteImageSize", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "int", name: "m_TextureFormat", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "int", name: "m_MipCount", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "int", name: "m_MipsStripped", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "bool", name: "m_StreamingMipmaps", meta_flag: 0x4000 },
        NodeSpec { level: 1, type_flags: 0, ty: "TypelessData", name: "image data", meta_flag: 0x4000 },
        NodeSpec { level: 1, type_flags: 0, ty: "StreamingInfo", name: "m_StreamData", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "unsigned int", name: "offset", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "unsigned int", name: "size", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "string", name: "path", meta_flag: 0x4000 },
    ];
    // Type 4: Mesh (class 43)
    let mesh_nodes = [
        NodeSpec { level: 0, type_flags: 0, ty: "Mesh", name: "Base", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "string", name: "m_Name", meta_flag: 0x4000 },
        NodeSpec { level: 1, type_flags: 0, ty: "vector", name: "m_SubMeshes", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 1, ty: "Array", name: "Array", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 0, ty: "int", name: "size", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 0, ty: "SubMesh", name: "data", meta_flag: 0 },
        NodeSpec { level: 4, type_flags: 0, ty: "unsigned int", name: "firstByte", meta_flag: 0 },
        NodeSpec { level: 4, type_flags: 0, ty: "unsigned int", name: "indexCount", meta_flag: 0 },
        NodeSpec { level: 4, type_flags: 0, ty: "int", name: "topology", meta_flag: 0 },
        NodeSpec { level: 4, type_flags: 0, ty: "unsigned int", name: "baseVertex", meta_flag: 0 },
        NodeSpec { level: 4, type_flags: 0, ty: "unsigned int", name: "firstVertex", meta_flag: 0 },
        NodeSpec { level: 4, type_flags: 0, ty: "unsigned int", name: "vertexCount", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "int", name: "m_IndexFormat", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "vector", name: "m_IndexBuffer", meta_flag: 0x4000 },
        NodeSpec { level: 2, type_flags: 1, ty: "Array", name: "Array", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 0, ty: "int", name: "size", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 0, ty: "UInt8", name: "data", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "VertexData", name: "m_VertexData", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "unsigned int", name: "m_VertexCount", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "vector", name: "m_Channels", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 1, ty: "Array", name: "Array", meta_flag: 0 },
        NodeSpec { level: 4, type_flags: 0, ty: "int", name: "size", meta_flag: 0 },
        NodeSpec { level: 4, type_flags: 0, ty: "ChannelInfo", name: "data", meta_flag: 0 },
        NodeSpec { level: 5, type_flags: 0, ty: "UInt8", name: "stream", meta_flag: 0 },
        NodeSpec { level: 5, type_flags: 0, ty: "UInt8", name: "offset", meta_flag: 0 },
        NodeSpec { level: 5, type_flags: 0, ty: "UInt8", name: "format", meta_flag: 0 },
        NodeSpec { level: 5, type_flags: 0, ty: "UInt8", name: "dimension", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "TypelessData", name: "m_DataSize", meta_flag: 0x4000 },
        NodeSpec { level: 1, type_flags: 0, ty: "AABB", name: "m_LocalAABB", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "Vector3f", name: "m_Center", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 0, ty: "float", name: "x", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 0, ty: "float", name: "y", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 0, ty: "float", name: "z", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "Vector3f", name: "m_Extent", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 0, ty: "float", name: "x", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 0, ty: "float", name: "y", meta_flag: 0 },
        NodeSpec { level: 3, type_flags: 0, ty: "float", name: "z", meta_flag: 0 },
        NodeSpec { level: 1, type_flags: 0, ty: "StreamingInfo", name: "m_StreamData", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "unsigned int", name: "offset", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "unsigned int", name: "size", meta_flag: 0 },
        NodeSpec { level: 2, type_flags: 0, ty: "string", name: "path", meta_flag: 0x4000 },
    ];

    // Serialize object payloads
    let mut go_w = EndianWriter::new(false);
    go_w.write_i32(1); // 1 component
    go_w.write_i32(0); // fileID
    go_w.write_i64(20); // Transform PathID
    go_w.write_u32(0); // m_Layer
    go_w.write_aligned_string("HeroRoot");
    go_w.write_u8(1); // m_IsActive
    go_w.align(4);
    let go_bytes = go_w.into_bytes();

    let mut tr_w = EndianWriter::new(false);
    tr_w.write_i32(0);
    tr_w.write_i64(10); // GameObject PathID
    tr_w.write_i32(0); // 0 children
    tr_w.write_i32(0);
    tr_w.write_i64(0); // father = 0
    let tr_bytes = tr_w.into_bytes();

    let long_cfg = format!("{{\"note\":\"{}\",\"flag\":true}}", "X".repeat(3200));
    let mut ta_w = EndianWriter::new(false);
    ta_w.write_aligned_string("config_json");
    ta_w.write_aligned_string(&long_cfg);
    let ta_bytes = ta_w.into_bytes();

    let mut ress_bytes = Vec::new();
    for _ in 0..(8 * 8) {
        ress_bytes.extend_from_slice(&[40u8, 120, 220, 255]);
    }
    let mut tex_w = EndianWriter::new(false);
    tex_w.write_aligned_string("hero_diffuse");
    tex_w.write_i32(8);
    tex_w.write_i32(8);
    tex_w.write_u32(ress_bytes.len() as u32);
    tex_w.write_i32(4); // RGBA32
    tex_w.write_i32(1);
    tex_w.write_i32(0);
    tex_w.write_u8(0);
    tex_w.align(4);
    tex_w.write_i32(0); // empty inline image data
    tex_w.align(4);
    tex_w.write_u32(0); // stream offset
    tex_w.write_u32(ress_bytes.len() as u32);
    tex_w.write_aligned_string("archive:/CAB-test/CAB-test.resS");
    let tex_bytes = tex_w.into_bytes();

    let mut mesh_w = EndianWriter::new(false);
    mesh_w.write_aligned_string("HeroTri");
    mesh_w.write_i32(1); // 1 submesh
    mesh_w.write_u32(0);
    mesh_w.write_u32(3);
    mesh_w.write_i32(0);
    mesh_w.write_u32(0);
    mesh_w.write_u32(0);
    mesh_w.write_u32(3);
    mesh_w.write_i32(0); // UInt16 indices
    mesh_w.write_i32(6); // 3 * 2 bytes
    for idx in [0u16, 1, 2] {
        mesh_w.write_u16(idx);
    }
    mesh_w.align(4);
    mesh_w.write_u32(3); // vertex count
    mesh_w.write_i32(5); // 5 channels (0=pos, 1=norm, 2=tan, 3=col, 4=uv0)
    // ch 0: pos
    mesh_w.write_bytes(&[0, 0, 0, 3]);
    // ch 1: norm
    mesh_w.write_bytes(&[0, 12, 0, 3]);
    // ch 2..3 unused
    mesh_w.write_bytes(&[0, 0, 0, 0]);
    mesh_w.write_bytes(&[0, 0, 0, 0]);
    // ch 4: uv0
    mesh_w.write_bytes(&[0, 24, 0, 2]);
    // 3 vertices * 32 bytes
    let verts: [([f32; 3], [f32; 3], [f32; 2]); 3] = [
        ([-1.0, -1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0]),
        ([1.0, -1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0]),
        ([0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.5, 1.0]),
    ];
    mesh_w.write_i32((3 * 32) as i32);
    for (p, n, uv) in verts {
        for c in p { mesh_w.write_f32(c); }
        for c in n { mesh_w.write_f32(c); }
        for c in uv { mesh_w.write_f32(c); }
    }
    mesh_w.align(4);
    // m_LocalAABB
    for f in [0.0f32, 0.0, 0.0, 1.0, 1.0, 0.1] { mesh_w.write_f32(f); }
    // m_StreamData
    mesh_w.write_u32(0);
    mesh_w.write_u32(0);
    mesh_w.write_aligned_string("");
    let mesh_bytes = mesh_w.into_bytes();

    // Build v17 SerializedFile metadata
    let mut meta = EndianWriter::new(false);
    meta.write_bytes(b"2021.3.0f1\0");
    meta.write_i32(19);
    meta.write_u8(1); // enable_type_tree
    meta.write_i32(5); // type_count
    write_type(&mut meta, 1, &go_nodes);
    write_type(&mut meta, 4, &tr_nodes);
    write_type(&mut meta, 49, &ta_nodes);
    write_type(&mut meta, 28, &tex_nodes);
    write_type(&mut meta, 43, &mesh_nodes);

    let objs: [(i64, i32, &[u8]); 5] = [
        (10, 0, &go_bytes),
        (20, 1, &tr_bytes),
        (30, 2, &ta_bytes),
        (40, 3, &tex_bytes),
        (50, 4, &mesh_bytes),
    ];
    meta.write_i32(objs.len() as i32);
    let mut data_section = Vec::new();
    for (pid, tid, payload) in objs {
        meta.align(4);
        let rem = data_section.len() % 8;
        if rem != 0 {
            data_section.resize(data_section.len() + (8 - rem), 0);
        }
        let start = data_section.len() as u32;
        data_section.extend_from_slice(payload);
        meta.write_i64(pid);
        meta.write_u32(start);
        meta.write_u32(payload.len() as u32);
        meta.write_i32(tid);
    }
    // Footer tables (scriptTypes, externals, userInfo) empty
    meta.write_i32(0);
    meta.write_i32(0);
    meta.write_u8(0);
    let meta_bytes = meta.into_bytes();

    let header_len = 20usize;
    let mut data_offset = header_len + meta_bytes.len();
    if data_offset % 16 != 0 {
        data_offset += 16 - (data_offset % 16);
    }
    let total_size = data_offset + data_section.len();

    let mut sf_out = Vec::with_capacity(total_size);
    sf_out.extend_from_slice(&(meta_bytes.len() as u32).to_be_bytes());
    sf_out.extend_from_slice(&(total_size as u32).to_be_bytes());
    sf_out.extend_from_slice(&17u32.to_be_bytes());
    sf_out.extend_from_slice(&(data_offset as u32).to_be_bytes());
    sf_out.extend_from_slice(&[0u8, 0, 0, 0]);
    sf_out.extend_from_slice(&meta_bytes);
    sf_out.resize(data_offset, 0);
    sf_out.extend_from_slice(&data_section);

    let hdr = BundleHeader {
        signature: "UnityFS".into(),
        format_version: 6,
        unity_version: "5.x.x".into(),
        unity_revision: "2021.3.0f1".into(),
        total_size: 0,
        flags: 0x43,
    };
    let nodes = vec![
        ("CAB-test".to_string(), 4u32, sf_out),
        ("CAB-test.resS".to_string(), 0u32, ress_bytes),
    ];
    let bundle = write_unity_fs(&hdr, &nodes, BundleCompression::Lz4).unwrap();
    std::fs::write(out_path, bundle).unwrap();
}

#[test]
fn synthetic_unityfs_bundle_end_to_end_mcp_workflow() {
    let bundle_path = unique_tmp_path("synth.unity3d");
    let patched_path = unique_tmp_path("synth_patched.unity3d");
    let obj_path = unique_tmp_path("replacement.obj");
    let raw_out = unique_tmp_path("extracted_ress.bin");
    build_synthetic_unityfs_bundle(&bundle_path);

    let mut state = McpState::new();

    // 1. Inspect mod + list bundle nodes + list assets + hierarchy with components
    let insp = call_json(&mut state, "inspect_mod", json!({ "path": &bundle_path }));
    assert_eq!(insp["unity"]["total_assets"], 5);
    assert_eq!(insp["textures"].as_array().unwrap().len(), 1);
    assert_eq!(insp["meshes"].as_array().unwrap().len(), 1);
    assert_eq!(insp["unity"]["text_assets"][0]["path_id"], 30);

    let nodes = call_json(&mut state, "list_bundle_nodes", json!({ "path": &bundle_path }));
    assert_eq!(nodes["serialized_files"].as_array().unwrap().len(), 1);
    assert_eq!(nodes["resources"][0]["name"], "CAB-test.resS");

    let hier = call_json(
        &mut state,
        "get_mod_hierarchy",
        json!({ "path": &bundle_path, "include_components": true }),
    );
    assert_eq!(hier[0]["name"], "HeroRoot");
    assert_eq!(hier[0]["components"][0]["path_id"], 20);

    // 2. PPtr references (GameObject 10 <-> Transform 20)
    let refs = call_json(
        &mut state,
        "get_asset_references",
        json!({ "path": &bundle_path, "path_id": 10 }),
    );
    assert_eq!(refs["outgoing"][0]["path_id"], 20);
    assert_eq!(refs["incoming"][0]["path_id"], 20);

    // 3. Untruncated read_text_asset & untruncated get_asset_json with field_path + include_typetree
    let ta = call_json(
        &mut state,
        "read_text_asset",
        json!({ "path": &bundle_path, "name": "config_json" }),
    );
    assert_eq!(ta["truncated"], false);
    assert!(ta["content"].as_str().unwrap().len() > 3200);

    let asset_full = call_json(
        &mut state,
        "get_asset_json",
        json!({
            "path": &bundle_path,
            "path_id": 30,
            "field_path": "m_Script",
            "max_string_length": 0,
            "include_typetree": true
        }),
    );
    assert!(asset_full["data"].as_str().unwrap().len() > 3200);
    assert!(asset_full["typetree"]["children"].is_array());

    // 4. Headless 3D Mesh preview + raw resource extraction
    let mesh_png = dispatch_tool(
        &mut state,
        "render_mesh_preview",
        &json!({ "path": &bundle_path, "mesh_index": 0, "width": 128, "height": 128, "wireframe": true }),
    )
    .unwrap();
    assert_eq!(mesh_png.len(), 2);

    let raw_ext = call_json(
        &mut state,
        "export_raw_asset",
        json!({ "path": &bundle_path, "target": "resource", "resource_name": "CAB-test.resS", "output_path": &raw_out }),
    );
    assert_eq!(raw_ext["extracted_bytes"], 8 * 8 * 4);
    assert_eq!(std::fs::read(&raw_out).unwrap().len(), 256);

    // 5. Stateful edit session: sequential TypeTree patch_assets (including array resize!),
    //    TextAsset edit, 3D Mesh .obj replacement, live get_asset_json & diff_mods, then save & reload!
    let _ = call_json(
        &mut state,
        "edit_session_open",
        json!({ "path": &bundle_path, "session_id": "unity_s" }),
    );
    std::fs::write(
        &obj_path,
        "v -1 -1 0\nv 1 -1 0\nv 1 1 0\nv -1 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nf 1/1 2/2 3/3 4/4\n",
    )
    .unwrap();

    // First patch GameObject name & layer
    let _ = call_json(
        &mut state,
        "edit_session_apply",
        json!({
            "session_id": "unity_s",
            "patch_assets": [{
                "path_id": 10,
                "json_patch": { "m_Name": "HeroRootEdited", "m_Layer": 5 }
            }]
        }),
    );
    // Second sequential patch on SAME PathID 10 resizing m_Component array from 1 -> 2!
    let _ = call_json(
        &mut state,
        "edit_session_apply",
        json!({
            "session_id": "unity_s",
            "patch_assets": [{
                "path_id": 10,
                "json_patch": {
                    "m_Component": [
                        { "component": { "m_FileID": 0, "m_PathID": 20 } },
                        { "component": { "m_FileID": 0, "m_PathID": 50 } }
                    ]
                }
            }],
            "replace_text_assets": [{ "path_id": 30, "content": "{\"updated\":true}" }],
            "replace_meshes": [{ "mesh_index": 0, "obj_path": &obj_path }],
            "replace_textures": [{ "texture_index": 0, "brightness": 0.25 }]
        }),
    );

    // Live get_asset_json on session sees BOTH sequential patches!
    let live_go = call_json(
        &mut state,
        "get_asset_json",
        json!({ "session_id": "unity_s", "path_id": 10 }),
    );
    assert_eq!(live_go["m_Name"], "HeroRootEdited");
    assert_eq!(live_go["m_Layer"], 5);
    assert_eq!(live_go["m_Component"].as_array().unwrap().len(), 2);

    // Diff original bundle vs live session
    let live_diff = call_json(
        &mut state,
        "diff_mods",
        json!({ "path_a": &bundle_path, "session_id_b": "unity_s" }),
    );
    assert_eq!(live_diff["textures"]["changed_count"], 1);
    assert!(live_diff["unity"]["modified_count"].as_u64().unwrap() >= 1);

    // Save repacked UnityFS to disk & verify reloaded bundle!
    let _ = call_json(
        &mut state,
        "edit_session_save",
        json!({ "session_id": "unity_s", "output_path": &patched_path, "compression": "lz4", "close_after_save": true }),
    );

    let reloaded = call_json(&mut state, "inspect_mod", json!({ "path": &patched_path }));
    assert_eq!(reloaded["meshes"][0]["vertices"], 4);
    assert_eq!(reloaded["meshes"][0]["triangles"], 2);

    let reloaded_go = call_json(&mut state, "get_asset_json", json!({ "path": &patched_path, "path_id": 10 }));
    assert_eq!(reloaded_go["m_Name"], "HeroRootEdited");
    assert_eq!(reloaded_go["m_Component"].as_array().unwrap().len(), 2);

    let reloaded_ta = call_json(&mut state, "read_text_asset", json!({ "path": &patched_path, "path_id": 30 }));
    assert_eq!(reloaded_ta["content"], "{\"updated\":true}");

    let saved_diff = call_json(
        &mut state,
        "diff_mods",
        json!({ "path_a": &bundle_path, "path_b": &patched_path }),
    );
    assert_eq!(saved_diff["textures"]["changed_count"], 1);
    assert_eq!(saved_diff["unity"]["text_assets_modified"].as_array().unwrap().len(), 1);
    assert!(saved_diff["unity"]["modified_count"].as_u64().unwrap() >= 3);

    let _ = std::fs::remove_file(&bundle_path);
    let _ = std::fs::remove_file(&patched_path);
    let _ = std::fs::remove_file(&obj_path);
    let _ = std::fs::remove_file(&raw_out);
}

