use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;
use std::path::Path;

use crate::unity::{
    bundle::BundleHeader,
    mesh::{apply_decoded_mesh_to_unity_value, DecodedUnityMesh},
    serialized::UnityValue,
    UnityModPackage,
};

const CHUNK_SIZE: usize = 0x20000; // Standard UnityFS 128 KB block chunk size

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleCompression {
    Lz4,
    None,
}

impl BundleCompression {
    pub fn label(self) -> &'static str {
        match self {
            BundleCompression::Lz4 => "LZ4 (推荐 · 游戏兼容)",
            BundleCompression::None => "无压缩 (最快)",
        }
    }
}

/// Pending edits to apply when saving a UnityFS or `.assets` mod to a new file.
#[derive(Debug, Clone, Default)]
pub struct UnityModPatch {
    /// Texture2D PathID -> new top-to-bottom RGBA8 `(width, height, rgba_bytes)`
    pub texture_replacements: HashMap<i64, (u32, u32, Vec<u8>)>,
    /// TextAsset PathID -> new UTF-8 text content
    pub text_replacements: HashMap<i64, String>,
    /// TextAsset PathID -> raw binary bytes content (preserves non-UTF-8 binary TextAssets)
    pub text_binary_replacements: HashMap<i64, Vec<u8>>,
    /// Unity 3D Mesh PathID -> replacement decoded mesh geometry/normals/UVs/indices
    pub mesh_replacements: HashMap<i64, DecodedUnityMesh>,
    /// CubismMoc / raw MOC3 bytes replacement
    pub moc3_replacement: Option<Vec<u8>>,
    /// Live2D CubismParameter name -> new default `Value`
    pub cubism_param_defaults: HashMap<String, f32>,
    /// Live2D CubismPart name -> new `Opacity` (0.0..=1.0)
    pub cubism_part_opacities: HashMap<String, f32>,
    /// Generic TypeTree-serialized or raw object binary overrides: `(sf_index, path_id) -> raw_bytes`
    pub raw_object_overrides: HashMap<(usize, i64), Vec<u8>>,
    /// UnityFS resource stream overrides (e.g. `.resS`, `.resource`): `resource_name -> raw_bytes`
    pub raw_resource_overrides: HashMap<String, Vec<u8>>,
}

impl UnityModPatch {
    pub fn total_edit_count(&self) -> usize {
        self.texture_replacements.len()
            + self.text_replacements.len()
            + self.text_binary_replacements.len()
            + self.mesh_replacements.len()
            + usize::from(self.moc3_replacement.is_some())
            + self.cubism_param_defaults.len()
            + self.cubism_part_opacities.len()
            + self.raw_object_overrides.len()
            + self.raw_resource_overrides.len()
    }

    pub fn is_empty(&self) -> bool {
        self.total_edit_count() == 0
    }

    pub fn clear(&mut self) {
        self.texture_replacements.clear();
        self.text_replacements.clear();
        self.text_binary_replacements.clear();
        self.mesh_replacements.clear();
        self.moc3_replacement = None;
        self.cubism_param_defaults.clear();
        self.cubism_part_opacities.clear();
        self.raw_object_overrides.clear();
        self.raw_resource_overrides.clear();
    }
}

/// Flip top-to-bottom RGBA8 image to Unity's bottom-to-top RGBA32 layout.
pub fn flip_rgba_top_to_bottom(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let row_bytes = w * 4;
    let mut dst = vec![0u8; row_bytes * h];
    for y in 0..h {
        let src_row = &src[y * row_bytes..(y + 1) * row_bytes];
        let dst_y = h - 1 - y;
        dst[dst_y * row_bytes..(dst_y + 1) * row_bytes].copy_from_slice(src_row);
    }
    dst
}

/// Apply all edits in `patch` to `pkg` and save as a new, game-loadable UnityFS (or `.assets`) file.
pub fn save_patched_unity_mod(
    pkg: &UnityModPackage,
    patch: &UnityModPatch,
    output_path: &Path,
    compression: BundleCompression,
) -> Result<usize> {
    // Clone mutable resource map (.resS streams) and apply explicit raw resource overrides
    let mut resources: HashMap<String, Vec<u8>> = pkg.resources.clone();
    for (rname, rbytes) in &patch.raw_resource_overrides {
        resources.insert(rname.clone(), rbytes.clone());
    }
    let mut per_sf_overrides: Vec<HashMap<i64, Vec<u8>>> =
        vec![HashMap::new(); pkg.serialized_files.len()];

    // Start with explicit raw TypeTree overrides
    for (&(sf_idx, pid), bytes) in &patch.raw_object_overrides {
        if let Some(map) = per_sf_overrides.get_mut(sf_idx) {
            map.insert(pid, bytes.clone());
        }
    }

    let mut modified_objects = patch.raw_object_overrides.len() + patch.raw_resource_overrides.len();

    // Pick primary .resS node name (if bundle has one) for writing modified Texture2D streams
    let primary_ress_name: Option<String> = pkg
        .resources
        .keys()
        .find(|k| k.ends_with(".resS"))
        .cloned();
    let primary_sf_name: String = pkg
        .serialized_files
        .first()
        .map(|sf| sf.name.clone())
        .unwrap_or_else(|| "CAB-mod".to_string());

    // 1. Apply Texture2D replacements (encode as lossless universal RGBA32, format = 4)
    for (&tex_pid, (w, h, rgba_top_down)) in &patch.texture_replacements {
        let Some(entry) = pkg.assets.iter().find(|a| a.path_id == tex_pid && a.class_id == 28) else {
            continue;
        };
        let sf = &pkg.serialized_files[entry.sf_index];
        let obj = &sf.objects[entry.obj_index];
        let mut val = sf.read_object_value(obj)?;

        let rgba_bottom_up = flip_rgba_top_to_bottom(rgba_top_down, *w as usize, *h as usize);
        let byte_len = rgba_bottom_up.len();

        val.set_field("m_Width", UnityValue::Int(*w as i64));
        val.set_field("m_Height", UnityValue::Int(*h as i64));
        val.set_field("m_CompleteImageSize", UnityValue::UInt(byte_len as u64));
        val.set_field("m_TextureFormat", UnityValue::Int(4)); // RGBA32 — universally supported
        val.set_field("m_MipCount", UnityValue::Int(1));
        val.set_field("m_MipsStripped", UnityValue::Int(0));
        val.set_field("m_StreamingMipmaps", UnityValue::Bool(false));

        // Write into .resS if bundle uses streaming resources, otherwise inline in `image data`
        let use_ress = pkg.bundle_header.is_some() && val.get("m_StreamData").is_some();
        if use_ress {
            let ress_name = primary_ress_name
                .clone()
                .unwrap_or_else(|| format!("{}.resS", primary_sf_name));
            let res_buf = resources.entry(ress_name.clone()).or_default();
            // Align stream offset to 16 bytes
            let rem = res_buf.len() % 16;
            if rem != 0 {
                res_buf.resize(res_buf.len() + (16 - rem), 0);
            }
            let new_offset = res_buf.len() as u64;
            res_buf.extend_from_slice(&rgba_bottom_up);

            val.set_field("image data", UnityValue::Bytes(Vec::new()));
            let archive_path = format!("archive:/{}/{}", primary_sf_name, ress_name);
            if let Some(sd) = val.get_mut("m_StreamData") {
                sd.set_field("offset", UnityValue::UInt(new_offset));
                sd.set_field("size", UnityValue::UInt(byte_len as u64));
                sd.set_field("path", UnityValue::String(archive_path));
            }
        } else {
            val.set_field("image data", UnityValue::Bytes(rgba_bottom_up));
            if let Some(sd) = val.get_mut("m_StreamData") {
                sd.set_field("offset", UnityValue::UInt(0));
                sd.set_field("size", UnityValue::UInt(0));
                sd.set_field("path", UnityValue::String(String::new()));
            }
        }

        let serialized = sf.write_object_value(obj, &val)?;
        per_sf_overrides[entry.sf_index].insert(tex_pid, serialized);
        modified_objects += 1;
    }

    // 2. Apply TextAsset replacements (UTF-8 text & raw binary)
    for (&text_pid, new_text) in &patch.text_replacements {
        let Some(entry) = pkg.assets.iter().find(|a| a.path_id == text_pid && a.class_id == 49) else {
            continue;
        };
        let sf = &pkg.serialized_files[entry.sf_index];
        let obj = &sf.objects[entry.obj_index];
        let mut val = sf.read_object_value(obj)?;
        val.set_field("m_Script", UnityValue::String(new_text.clone()));
        let serialized = sf.write_object_value(obj, &val)?;
        per_sf_overrides[entry.sf_index].insert(text_pid, serialized);
        modified_objects += 1;
    }

    for (&text_pid, raw_bytes) in &patch.text_binary_replacements {
        let Some(entry) = pkg.assets.iter().find(|a| a.path_id == text_pid && a.class_id == 49) else {
            continue;
        };
        let sf = &pkg.serialized_files[entry.sf_index];
        let obj = &sf.objects[entry.obj_index];
        let mut val = sf.read_object_value(obj)?;
        val.set_field("m_Script", UnityValue::Bytes(raw_bytes.clone()));
        let serialized = sf.write_object_value(obj, &val)?;
        per_sf_overrides[entry.sf_index].insert(text_pid, serialized);
        modified_objects += 1;
    }

    // 2.5 Apply 3D Mesh replacements (e.g. .obj import or repacked UV baking)
    for (&mesh_pid, mesh) in &patch.mesh_replacements {
        let Some(entry) = pkg.assets.iter().find(|a| a.path_id == mesh_pid && a.class_id == 43) else {
            continue;
        };
        let sf = &pkg.serialized_files[entry.sf_index];
        let obj = &sf.objects[entry.obj_index];
        let mut val = sf.read_object_value(obj)?;
        apply_decoded_mesh_to_unity_value(mesh, &mut val)?;
        let serialized = sf.write_object_value(obj, &val)?;
        per_sf_overrides[entry.sf_index].insert(mesh_pid, serialized);
        modified_objects += 1;
    }

    // 3. Apply CubismMoc `_bytes` replacement (also automatically bake cubism_part_opacities / cubism_param_defaults into .moc3!)
    let mut effective_moc3: Option<Vec<u8>> = patch.moc3_replacement.clone();
    if effective_moc3.is_none()
        && (!patch.cubism_part_opacities.is_empty() || !patch.cubism_param_defaults.is_empty())
    {
        if let Some(ref ext) = pkg.live2d {
            let mut moc = ext.moc3_bytes.clone();
            if let Ok(ids) = mocari::moc3::Moc3Ids::parse(&moc) {
                let mut part_idx_ops = HashMap::new();
                for (pid, &op) in &patch.cubism_part_opacities {
                    if let Some(idx) = ids.parts().iter().position(|s| s == pid) {
                        part_idx_ops.insert(idx, op);
                    }
                }
                if !part_idx_ops.is_empty() {
                    let _ = crate::live2d::moc3_edit::patch_moc3_part_opacities(&mut moc, &part_idx_ops);
                }
                let mut param_idx_defs = HashMap::new();
                for (pid, &val) in &patch.cubism_param_defaults {
                    if let Some(idx) = ids.parameters().iter().position(|s| s == pid) {
                        param_idx_defs.insert(idx, val);
                    }
                }
                if !param_idx_defs.is_empty() {
                    let _ = crate::live2d::moc3_edit::patch_moc3_parameter_defaults(
                        &mut moc,
                        &param_idx_defs,
                    );
                }
                effective_moc3 = Some(moc);
            }
        }
    }

    if let Some(ref new_moc3) = effective_moc3 {
        if let Some(entry) = pkg
            .assets
            .iter()
            .find(|a| a.script_name.as_deref() == Some("CubismMoc"))
        {
            let sf = &pkg.serialized_files[entry.sf_index];
            let obj = &sf.objects[entry.obj_index];
            let mut val = sf.read_object_value(obj)?;
            val.set_field("_bytes", UnityValue::Bytes(new_moc3.clone()));
            let serialized = sf.write_object_value(obj, &val)?;
            per_sf_overrides[entry.sf_index].insert(entry.path_id, serialized);
            modified_objects += 1;
        }
    }

    // 4. Apply CubismParameter default `Value` edits
    if !patch.cubism_param_defaults.is_empty() {
        for entry in pkg
            .assets
            .iter()
            .filter(|a| a.script_name.as_deref() == Some("CubismParameter"))
        {
            if let Some(&new_val) = patch.cubism_param_defaults.get(&entry.name) {
                let sf = &pkg.serialized_files[entry.sf_index];
                let obj = &sf.objects[entry.obj_index];
                let mut val = sf.read_object_value(obj)?;
                if val.set_field("Value", UnityValue::Float(new_val as f64)) {
                    let serialized = sf.write_object_value(obj, &val)?;
                    per_sf_overrides[entry.sf_index].insert(entry.path_id, serialized);
                    modified_objects += 1;
                }
            }
        }
    }

    // 5. Apply CubismPart `Opacity` edits
    if !patch.cubism_part_opacities.is_empty() {
        for entry in pkg
            .assets
            .iter()
            .filter(|a| a.script_name.as_deref() == Some("CubismPart"))
        {
            if let Some(&new_op) = patch.cubism_part_opacities.get(&entry.name) {
                let sf = &pkg.serialized_files[entry.sf_index];
                let obj = &sf.objects[entry.obj_index];
                let mut val = sf.read_object_value(obj)?;
                if val.set_field("Opacity", UnityValue::Float(new_op as f64)) {
                    let serialized = sf.write_object_value(obj, &val)?;
                    per_sf_overrides[entry.sf_index].insert(entry.path_id, serialized);
                    modified_objects += 1;
                }
            }
        }
    }

    // Rebuild all SerializedFiles
    let mut rebuilt_sfs: Vec<(String, Vec<u8>)> = Vec::with_capacity(pkg.serialized_files.len());
    for (idx, sf) in pkg.serialized_files.iter().enumerate() {
        let bytes = sf.rebuild(&per_sf_overrides[idx])?;
        rebuilt_sfs.push((sf.name.clone(), bytes));
    }

    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    // Save either as UnityFS bundle or standalone SerializedFile
    if let Some(ref hdr) = pkg.bundle_header {
        let mut nodes: Vec<(String, u32, Vec<u8>)> = Vec::new();
        for (name, bytes) in rebuilt_sfs {
            nodes.push((name, 4, bytes));
        }
        // Deterministic ordering of resource nodes
        let mut res_keys: Vec<String> = resources.keys().cloned().collect();
        res_keys.sort();
        for key in res_keys {
            if let Some(bytes) = resources.remove(&key) {
                nodes.push((key, 0, bytes));
            }
        }
        let bundle_bytes = write_unity_fs(hdr, &nodes, compression)?;
        std::fs::write(output_path, bundle_bytes)?;
    } else if let Some((_, bytes)) = rebuilt_sfs.into_iter().next() {
        std::fs::write(output_path, bytes)?;
    } else {
        bail!("没有可写入的 Unity 序列化数据");
    }

    Ok(modified_objects)
}

/// Write a standard `UnityFS` AssetBundle binary (v6/v7/v8 compatible, LZ4 or Uncompressed).
pub fn write_unity_fs(
    orig_header: &BundleHeader,
    nodes: &[(String, u32, Vec<u8>)],
    compression: BundleCompression,
) -> Result<Vec<u8>> {
    // 1. Concatenate all node payloads into one contiguous uncompressed stream & build directory entries
    let mut uncomp_stream = Vec::new();
    let mut dir_entries: Vec<(u64, u64, u32, &str)> = Vec::with_capacity(nodes.len());
    for (name, nflags, data) in nodes {
        let offset = uncomp_stream.len() as u64;
        let size = data.len() as u64;
        uncomp_stream.extend_from_slice(data);
        dir_entries.push((offset, size, *nflags, name.as_str()));
    }

    // 2. Chunk stream into 128KB blocks and compress
    let mut block_descs: Vec<(u32, u32, u16)> = Vec::new();
    let mut blocks_payload = Vec::new();
    for chunk in uncomp_stream.chunks(CHUNK_SIZE) {
        let uncomp_sz = chunk.len() as u32;
        match compression {
            BundleCompression::Lz4 => {
                let comp = lz4_flex::block::compress(chunk);
                if comp.len() < chunk.len() {
                    block_descs.push((uncomp_sz, comp.len() as u32, 0x0043)); // LZ4HC/LZ4 + streamed
                    blocks_payload.extend_from_slice(&comp);
                } else {
                    block_descs.push((uncomp_sz, uncomp_sz, 0x0040)); // Uncompressed fallback
                    blocks_payload.extend_from_slice(chunk);
                }
            }
            BundleCompression::None => {
                block_descs.push((uncomp_sz, uncomp_sz, 0x0040));
                blocks_payload.extend_from_slice(chunk);
            }
        }
    }

    // 3. Serialize BlocksInfo (uncompressed)
    let mut info_uncomp = Vec::new();
    info_uncomp.extend_from_slice(&[0u8; 16]); // 16-byte hash (0 = unchecked by Unity)
    info_uncomp.extend_from_slice(&(block_descs.len() as u32).to_be_bytes());
    for (u_sz, c_sz, bflags) in &block_descs {
        info_uncomp.extend_from_slice(&u_sz.to_be_bytes());
        info_uncomp.extend_from_slice(&c_sz.to_be_bytes());
        info_uncomp.extend_from_slice(&bflags.to_be_bytes());
    }
    info_uncomp.extend_from_slice(&(dir_entries.len() as u32).to_be_bytes());
    for (off, sz, nflags, name) in &dir_entries {
        info_uncomp.extend_from_slice(&off.to_be_bytes());
        info_uncomp.extend_from_slice(&sz.to_be_bytes());
        info_uncomp.extend_from_slice(&nflags.to_be_bytes());
        info_uncomp.extend_from_slice(name.as_bytes());
        info_uncomp.push(0);
    }

    // 4. Compress BlocksInfo
    let (info_bytes, info_comp_flag): (Vec<u8>, u32) = match compression {
        BundleCompression::Lz4 => {
            let c = lz4_flex::block::compress(&info_uncomp);
            if c.len() < info_uncomp.len() {
                (c, 3) // LZ4HC flag (decoded identically by LZ4 block decoder)
            } else {
                (info_uncomp.clone(), 0)
            }
        }
        BundleCompression::None => (info_uncomp.clone(), 0),
    };

    // Preserve original format version & block-start padding flag (0x200)
    let fmt_ver = orig_header.format_version.max(6);
    let pad_blocks_start = (orig_header.flags & 0x200) != 0;
    let flags: u32 = 0x40 // BlocksAndDirectoryInfoCombined
        | info_comp_flag
        | if pad_blocks_start { 0x200 } else { 0 };

    // 5. Assemble final UnityFS buffer
    let mut out = Vec::with_capacity(128 + info_bytes.len() + blocks_payload.len());
    out.extend_from_slice(b"UnityFS\0");
    out.extend_from_slice(&fmt_ver.to_be_bytes());
    out.extend_from_slice(orig_header.unity_version.as_bytes());
    out.push(0);
    out.extend_from_slice(orig_header.unity_revision.as_bytes());
    out.push(0);

    let size_pos = out.len();
    out.extend_from_slice(&0u64.to_be_bytes()); // total_size placeholder
    out.extend_from_slice(&(info_bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(&(info_uncomp.len() as u32).to_be_bytes());
    out.extend_from_slice(&flags.to_be_bytes());

    // UnityFS v7+ and Unity 2019.4.15+ / 2020.3+ / 2021+ v6 header alignment before BlocksInfo
    let needs_header_align = fmt_ver >= 7
        || (!orig_header.unity_revision.is_empty()
            && crate::unity::bundle::unity_revision_needs_align(&orig_header.unity_revision));
    if needs_header_align {
        let rem = out.len() % 16;
        if rem != 0 {
            out.resize(out.len() + (16 - rem), 0);
        }
    }

    out.extend_from_slice(&info_bytes);

    if pad_blocks_start {
        let rem = out.len() % 16;
        if rem != 0 {
            out.resize(out.len() + (16 - rem), 0);
        }
    }

    out.extend_from_slice(&blocks_payload);

    // Patch final total_size
    let total_size = out.len() as u64;
    out[size_pos..size_pos + 8].copy_from_slice(&total_size.to_be_bytes());

    if total_size == 0 {
        return Err(anyhow!("Generated empty UnityFS bundle"));
    }
    Ok(out)
}
