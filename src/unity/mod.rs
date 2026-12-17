#![allow(dead_code)]
pub mod anim;
pub mod bundle;
pub mod mesh;
pub mod serialized;
pub mod texture;
pub mod writer;

use anyhow::{bail, Result};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anim::{decode_unity_animation_clip, DecodedAnimationClip};
use bundle::{is_unity_bundle, parse_unity_bundle, BundleHeader};
use mesh::{decode_unity_mesh, DecodedUnityMesh};
use serialized::{
    class_id_name, looks_like_serialized_file, parse_serialized_file, SerializedFile, UnityValue,
};
use texture::{decode_unity_texture2d, DecodedUnityTexture};

#[derive(Debug, Clone)]
pub struct AssetEntry {
    pub sf_index: usize,
    pub obj_index: usize,
    pub path_id: i64,
    pub class_id: i32,
    pub class_name: String,
    pub script_name: Option<String>,
    pub name: String,
    pub byte_size: usize,
}

#[derive(Debug, Clone)]
pub struct HierarchyNode {
    pub game_object_path_id: i64,
    pub name: String,
    pub relative_path: String,
    pub children: Vec<HierarchyNode>,
}

#[derive(Debug, Clone)]
pub struct TextAssetEntry {
    pub path_id: i64,
    pub name: String,
    pub text: String,
    pub raw_bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct LookParamConfig {
    pub parameter_id: String,
    /// 0 = X, 1 = Y, 2 = Z (CubismLookAxis)
    pub axis: i32,
    pub factor: f32,
}

#[derive(Debug, Clone)]
pub struct UnityLive2dExtract {
    pub model_name: String,
    pub moc3_bytes: Vec<u8>,
    pub texture_indices: Vec<usize>, // indices into UnityModPackage::textures in atlas order
    pub physics3_json: Option<String>,
    pub pose3_json: Option<String>,
    pub param_display_names: HashMap<String, String>,
    pub part_display_names: HashMap<String, String>,
    pub look_parameters: Vec<LookParamConfig>,
    pub hit_area_names: Vec<String>,
    pub extra_motion3_jsons: Vec<(String, String)>,
    pub extra_exp3_jsons: Vec<(String, String)>,
}

pub struct UnityModPackage {
    pub source_path: PathBuf,
    pub bundle_header: Option<BundleHeader>,
    pub serialized_files: Vec<SerializedFile>,
    pub resources: HashMap<String, Vec<u8>>,
    pub assets: Vec<AssetEntry>,
    pub class_counts: BTreeMap<String, usize>,
    pub hierarchy: Vec<HierarchyNode>,
    pub container_paths: Vec<(String, i64)>,
    pub textures: Vec<DecodedUnityTexture>,
    pub meshes: Vec<DecodedUnityMesh>,
    pub animations: Vec<DecodedAnimationClip>,
    pub text_assets: Vec<TextAssetEntry>,
    pub live2d: Option<UnityLive2dExtract>,
    pub warnings: Vec<String>,
}

impl UnityModPackage {
    pub fn load_from_file(path: &Path) -> Result<Self> {
        let data = std::fs::read(path)?;
        let source_dir = path.parent();
        let mut warnings = Vec::new();

        let (bundle_header, serialized_files, resources) = if is_unity_bundle(&data) {
            let bundle = parse_unity_bundle(&data)?;
            let mut sfs = Vec::new();
            let mut res = HashMap::new();
            for node in bundle.nodes {
                if node.is_serialized() || looks_like_serialized_file(&node.data) {
                    match parse_serialized_file(node.name.clone(), node.data) {
                        Ok(sf) => sfs.push(sf),
                        Err(e) => warnings.push(format!("解析节点 {} 失败: {}", node.name, e)),
                    }
                } else {
                    res.insert(node.name, node.data);
                }
            }
            (Some(bundle.header), sfs, res)
        } else if looks_like_serialized_file(&data) {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "assets".to_string());
            let sf = parse_serialized_file(name, data)?;
            (None, vec![sf], HashMap::new())
        } else {
            bail!("文件不是有效的 UnityFS AssetBundle 或 SerializedFile");
        };

        let mut assets = Vec::new();
        let mut class_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut all_hierarchy = Vec::new();
        let mut container_paths = Vec::new();
        let mut textures = Vec::new();
        let mut meshes = Vec::new();
        let mut animations = Vec::new();
        let mut text_assets = Vec::new();

        // Live2D extraction accumulators
        let mut moc3_candidate: Option<(String, Vec<u8>)> = None;
        let mut physics3_json: Option<String> = None;
        let mut physics_pptr_hint: Option<i64> = None;
        let mut pose3_json: Option<String> = None;
        let mut param_display_names: HashMap<String, String> = HashMap::new();
        let mut part_display_names: HashMap<String, String> = HashMap::new();
        let mut look_parameters: Vec<LookParamConfig> = Vec::new();
        let mut hit_area_names: Vec<String> = Vec::new();
        let mut extra_motion3_jsons: Vec<(String, String)> = Vec::new();
        let mut extra_exp3_jsons: Vec<(String, String)> = Vec::new();
        let mut cubism_model_go_name: Option<String> = None;
        // Map texture PathID -> index in `textures`
        let mut tex_pid_to_idx: HashMap<i64, usize> = HashMap::new();
        // Observed (renderer texture pid) in order
        let mut renderer_tex_pids: Vec<i64> = Vec::new();

        for (sf_idx, sf) in serialized_files.iter().enumerate() {
            // 1. Collect MonoScript names & GameObject names
            let mut script_names: HashMap<i64, String> = HashMap::new();
            let mut go_names: HashMap<i64, String> = HashMap::new();
            for obj in &sf.objects {
                if obj.class_id == 115 {
                    if let Some(name) = sf.peek_object_name(obj) {
                        script_names.insert(obj.path_id, name);
                    }
                } else if obj.class_id == 1 {
                    if let Some(name) = sf.peek_object_name(obj) {
                        go_names.insert(obj.path_id, name);
                    }
                }
            }

            // 2. Build Transform hierarchy & CRC32 path map for AnimationClip resolution
            let (roots, path_hash_map) = build_transform_hierarchy(sf, &go_names);
            all_hierarchy.extend(roots);

            // 3. First pass: decode Texture2D, TextAsset, Mesh, AssetBundle, and catalog all objects
            for (obj_idx, obj) in sf.objects.iter().enumerate() {
                let base_class = class_id_name(obj.class_id);
                let mut script_name = None;
                let mut display_class = base_class.to_string();
                let mut obj_name = sf.peek_object_name(obj).unwrap_or_default();

                if obj.class_id == 114 {
                    if let Some((go_pid, ms_pid)) = sf.peek_monobehaviour_refs(obj) {
                        if let Some(sn) = script_names.get(&ms_pid) {
                            script_name = Some(sn.clone());
                            display_class = format!("MonoBehaviour ({})", sn);
                        }
                        if obj_name.is_empty() {
                            if let Some(gn) = go_names.get(&go_pid) {
                                obj_name = gn.clone();
                            }
                        }
                    }
                } else if obj_name.is_empty() && matches!(obj.class_id, 4 | 23 | 33 | 95 | 137 | 212 | 224) {
                    if let Ok(val) = sf.read_object_value(obj) {
                        if let Some((_, go_pid)) = val.get_pptr("m_GameObject") {
                            if let Some(gn) = go_names.get(&go_pid) {
                                obj_name = gn.clone();
                            }
                        }
                    }
                }

                if obj_name.is_empty() {
                    obj_name = format!("{}#{}", base_class, obj.path_id);
                }

                *class_counts.entry(base_class.to_string()).or_default() += 1;
                assets.push(AssetEntry {
                    sf_index: sf_idx,
                    obj_index: obj_idx,
                    path_id: obj.path_id,
                    class_id: obj.class_id,
                    class_name: display_class,
                    script_name: script_name.clone(),
                    name: obj_name.clone(),
                    byte_size: obj.byte_size,
                });

                match obj.class_id {
                    // AssetBundle container table
                    142 => {
                        if let Ok(val) = sf.read_object_value(obj) {
                            if let Some(arr) = val.get("m_Container").and_then(|c| c.as_array()) {
                                for pair in arr {
                                    if let Some(k) = pair.get_str("first") {
                                        let pid = pair
                                            .get("second")
                                            .and_then(|s| s.get_pptr("asset"))
                                            .map(|(_, p)| p)
                                            .unwrap_or(0);
                                        container_paths.push((k.to_string(), pid));
                                    }
                                }
                            }
                        }
                    }
                    // Texture2D
                    28 => match sf.read_object_value(obj) {
                        Ok(val) => match decode_unity_texture2d(obj.path_id, &val, &resources, source_dir) {
                            Ok(tex) => {
                                tex_pid_to_idx.insert(obj.path_id, textures.len());
                                textures.push(tex);
                            }
                            Err(e) => warnings.push(format!("解码贴图 {} 失败: {}", obj_name, e)),
                        },
                        Err(e) => warnings.push(format!("解析 Texture2D {} 失败: {}", obj_name, e)),
                    },
                    // Mesh
                    43 => match sf.read_object_value(obj) {
                        Ok(val) => match decode_unity_mesh(obj.path_id, &val, &resources, source_dir) {
                            Ok(m) => meshes.push(m),
                            Err(e) => warnings.push(format!("解析 Mesh {} 失败: {}", obj_name, e)),
                        },
                        Err(e) => warnings.push(format!("读取 Mesh {} 失败: {}", obj_name, e)),
                    },
                    // TextAsset
                    49 => {
                        if let Ok(val) = sf.read_object_value(obj) {
                            let name = val.get_str("m_Name").unwrap_or(&obj_name).to_string();
                            let (text, raw_bytes) = match val.get("m_Script") {
                                Some(UnityValue::String(s)) => (s.clone(), s.as_bytes().to_vec()),
                                Some(UnityValue::Bytes(b)) => (
                                    String::from_utf8_lossy(b).into_owned(),
                                    b.clone(),
                                ),
                                _ => (String::new(), Vec::new()),
                            };
                            if raw_bytes.starts_with(b"MOC3") && moc3_candidate.is_none() {
                                moc3_candidate = Some((name.clone(), raw_bytes.clone()));
                            } else if (name.contains("physics3") || text.contains("\"PhysicsSettings\""))
                                && physics3_json.is_none()
                            {
                                physics3_json = Some(text.clone());
                            } else if (name.contains("pose3") || text.contains("\"FadeInTime\""))
                                && pose3_json.is_none()
                            {
                                pose3_json = Some(text.clone());
                            } else if name.contains("motion3") || text.contains("\"Curves\"") {
                                extra_motion3_jsons.push((name.clone(), text.clone()));
                            } else if name.contains("exp3") || (text.contains("\"Type\"") && text.contains("\"Live2D Expression\"")) {
                                extra_exp3_jsons.push((name.clone(), text.clone()));
                            }
                            text_assets.push(TextAssetEntry {
                                path_id: obj.path_id,
                                name,
                                text,
                                raw_bytes,
                            });
                        }
                    }
                    // AnimationClip
                    74 => {
                        if let Ok(val) = sf.read_object_value(obj) {
                            let clip = decode_unity_animation_clip(
                                obj.path_id,
                                &val,
                                &path_hash_map,
                                &script_names,
                            );
                            animations.push(clip);
                        }
                    }
                    // MonoBehaviour (check Cubism / Live2D components generically)
                    114 => {
                        if let Some(ref sn) = script_name {
                            match sn.as_str() {
                                "CubismMoc" => {
                                    if let Ok(val) = sf.read_object_value(obj) {
                                        if let Some(bytes) = val.get_bytes("_bytes") {
                                            if bytes.starts_with(b"MOC3") {
                                                let nm = val
                                                    .get_str("m_Name")
                                                    .filter(|s| !s.is_empty())
                                                    .unwrap_or(&obj_name)
                                                    .to_string();
                                                moc3_candidate = Some((nm, bytes.to_vec()));
                                            }
                                        }
                                    }
                                }
                                "CubismModel" => {
                                    if let Some((go_pid, _)) = sf.peek_monobehaviour_refs(obj) {
                                        if let Some(gn) = go_names.get(&go_pid) {
                                            cubism_model_go_name = Some(gn.clone());
                                        }
                                    }
                                }
                                "CubismDisplayInfoParameterName" => {
                                    if let Ok(val) = sf.read_object_value(obj) {
                                        let go_name = sf
                                            .peek_monobehaviour_refs(obj)
                                            .and_then(|(gp, _)| go_names.get(&gp).cloned());
                                        let disp_field = val.get_str("DisplayName").unwrap_or("");
                                        let name_field = val.get_str("Name").unwrap_or("");
                                        // Unity Cubism SDK stores the display label in `Name` (or `DisplayName`)
                                        // while the parameter ID is the owning GameObject's name!
                                        let label = if !disp_field.is_empty() {
                                            disp_field
                                        } else {
                                            name_field
                                        };
                                        if let Some(id) = go_name {
                                            if !label.is_empty() {
                                                param_display_names.insert(id, label.to_string());
                                            }
                                        }
                                    }
                                }
                                "CubismDisplayInfoPartName" => {
                                    if let Ok(val) = sf.read_object_value(obj) {
                                        let go_name = sf
                                            .peek_monobehaviour_refs(obj)
                                            .and_then(|(gp, _)| go_names.get(&gp).cloned());
                                        let disp_field = val.get_str("DisplayName").unwrap_or("");
                                        let name_field = val.get_str("Name").unwrap_or("");
                                        let label = if !disp_field.is_empty() {
                                            disp_field
                                        } else {
                                            name_field
                                        };
                                        if let Some(id) = go_name {
                                            if !label.is_empty() {
                                                part_display_names.insert(id, label.to_string());
                                            }
                                        }
                                    }
                                }
                                "CubismLookParameter" => {
                                    if let Ok(val) = sf.read_object_value(obj) {
                                        if let Some((go_pid, _)) = sf.peek_monobehaviour_refs(obj) {
                                            if let Some(param_id) = go_names.get(&go_pid) {
                                                let axis = val.get_i64("Axis").unwrap_or(0) as i32;
                                                let factor = val.get_f32("Factor").unwrap_or(30.0);
                                                look_parameters.push(LookParamConfig {
                                                    parameter_id: param_id.clone(),
                                                    axis,
                                                    factor,
                                                });
                                            }
                                        }
                                    }
                                }
                                "CubismRaycastable" => {
                                    if let Some((go_pid, _)) = sf.peek_monobehaviour_refs(obj) {
                                        if let Some(gn) = go_names.get(&go_pid) {
                                            hit_area_names.push(gn.clone());
                                        }
                                    }
                                }
                                "CubismRenderer" => {
                                    if let Ok(val) = sf.read_object_value(obj) {
                                        if let Some((_, tpid)) = val.get_pptr("_mainTexture") {
                                            if tpid != 0 && !renderer_tex_pids.contains(&tpid) {
                                                renderer_tex_pids.push(tpid);
                                            }
                                        }
                                    }
                                }
                                "Live2dChar" => {
                                    if let Ok(val) = sf.read_object_value(obj) {
                                        if let Some((_, pid)) = val.get_pptr("physicsFile") {
                                            if pid != 0 {
                                                physics_pptr_hint = Some(pid);
                                            }
                                        }
                                    }
                                }
                                _ => {
                                    // Generic fallback: if a large MonoBehaviour contains MOC3 bytes in any field
                                    if obj.byte_size > 1024 && moc3_candidate.is_none() {
                                        if let Ok(slice) = sf.object_slice(obj) {
                                            if let Some(pos) = find_bytes(slice, b"MOC3") {
                                                if pos >= 4 {
                                                    let len = u32::from_le_bytes([
                                                        slice[pos - 4],
                                                        slice[pos - 3],
                                                        slice[pos - 2],
                                                        slice[pos - 1],
                                                    ]) as usize;
                                                    if len > 64 && pos + len <= slice.len() {
                                                        moc3_candidate = Some((
                                                            obj_name.clone(),
                                                            slice[pos..pos + len].to_vec(),
                                                        ));
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        // Resolve hinted physics TextAsset if found
        if let Some(hint_pid) = physics_pptr_hint {
            if let Some(ta) = text_assets.iter().find(|t| t.path_id == hint_pid) {
                physics3_json = Some(ta.text.clone());
            }
        }

        // Sort animations alphabetically (putting "idle" first if present for nice UX)
        animations.sort_by(|a, b| {
            let a_idle = a.name.eq_ignore_ascii_case("idle");
            let b_idle = b.name.eq_ignore_ascii_case("idle");
            b_idle.cmp(&a_idle).then_with(|| a.name.cmp(&b.name))
        });

        let live2d = moc3_candidate.map(|(moc_name, moc3_bytes)| {
            // Order textures for Live2D atlas indices:
            // Prefer textures sorted by name (`texture_00`, `texture_01`, ...) if matching pattern,
            // otherwise by CubismRenderer reference order, falling back to all textures.
            let mut texture_indices: Vec<usize> = (0..textures.len()).collect();
            let all_numbered = !textures.is_empty()
                && textures
                    .iter()
                    .all(|t| t.name.to_ascii_lowercase().starts_with("texture_"));
            if all_numbered {
                texture_indices.sort_by(|&a, &b| textures[a].name.cmp(&textures[b].name));
            } else if !renderer_tex_pids.is_empty() {
                let mut ordered: Vec<usize> = renderer_tex_pids
                    .iter()
                    .filter_map(|pid| tex_pid_to_idx.get(pid).copied())
                    .collect();
                ordered.sort_by(|&a, &b| textures[a].name.cmp(&textures[b].name));
                for idx in 0..textures.len() {
                    if !ordered.contains(&idx) {
                        ordered.push(idx);
                    }
                }
                texture_indices = ordered;
            }

            let model_name = cubism_model_go_name
                .or_else(|| if !moc_name.is_empty() { Some(moc_name) } else { None })
                .unwrap_or_else(|| {
                    path.file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "live2d_model".to_string())
                });

            UnityLive2dExtract {
                model_name,
                moc3_bytes,
                texture_indices,
                physics3_json,
                pose3_json,
                param_display_names,
                part_display_names,
                look_parameters,
                hit_area_names,
                extra_motion3_jsons,
                extra_exp3_jsons,
            }
        });

        Ok(Self {
            source_path: path.to_path_buf(),
            bundle_header,
            serialized_files,
            resources,
            assets,
            class_counts,
            hierarchy: all_hierarchy,
            container_paths,
            textures,
            meshes,
            animations,
            text_assets,
            live2d,
            warnings,
        })
    }

    pub fn read_asset_json(&self, entry: &AssetEntry) -> String {
        let Some(sf) = self.serialized_files.get(entry.sf_index) else {
            return "{}".to_string();
        };
        let Some(obj) = sf.objects.get(entry.obj_index) else {
            return "{}".to_string();
        };
        match sf.read_object_value(obj) {
            Ok(val) => {
                let json = val.to_json_preview(64);
                serde_json::to_string_pretty(&json).unwrap_or_else(|_| "{}".to_string())
            }
            Err(e) => format!("// 无法解析 TypeTree: {}", e),
        }
    }

    pub fn read_asset_raw_bytes(&self, entry: &AssetEntry) -> Option<&[u8]> {
        let sf = self.serialized_files.get(entry.sf_index)?;
        let obj = sf.objects.get(entry.obj_index)?;
        sf.object_slice(obj).ok()
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn build_transform_hierarchy(
    sf: &SerializedFile,
    go_names: &HashMap<i64, String>,
) -> (Vec<HierarchyNode>, HashMap<u32, String>) {
    // Transform PathID -> (go_pid, father_transform_pid, children_transform_pids)
    let mut transforms: HashMap<i64, (i64, i64, Vec<i64>)> = HashMap::new();
    for obj in &sf.objects {
        if obj.class_id == 4 || obj.class_id == 224 {
            if let Ok(val) = sf.read_object_value(obj) {
                let go_pid = val.get_pptr("m_GameObject").map(|(_, p)| p).unwrap_or(0);
                let father_pid = val.get_pptr("m_Father").map(|(_, p)| p).unwrap_or(0);
                let mut children = Vec::new();
                if let Some(ch_arr) = val.get("m_Children").and_then(|c| c.as_array()) {
                    for ch in ch_arr {
                        if let Some((_, cpid)) = ch.as_pptr() {
                            if cpid != 0 {
                                children.push(cpid);
                            }
                        }
                    }
                }
                transforms.insert(obj.path_id, (go_pid, father_pid, children));
            }
        }
    }

    let mut root_tids: Vec<i64> = transforms
        .iter()
        .filter(|(_, (_, father, _))| *father == 0 || !transforms.contains_key(father))
        .map(|(&tid, _)| tid)
        .collect();
    root_tids.sort();

    let mut path_hash_map: HashMap<u32, String> = HashMap::new();
    let mut roots = Vec::new();

    for tid in root_tids {
        let mut ancestors: Vec<String> = Vec::new();
        if let Some(node) = build_node_rec(
            tid,
            &transforms,
            go_names,
            &mut ancestors,
            &mut path_hash_map,
            0,
        ) {
            roots.push(node);
        }
    }

    (roots, path_hash_map)
}

fn build_node_rec(
    tid: i64,
    transforms: &HashMap<i64, (i64, i64, Vec<i64>)>,
    go_names: &HashMap<i64, String>,
    ancestors: &mut Vec<String>,
    path_hash_map: &mut HashMap<u32, String>,
    depth: usize,
) -> Option<HierarchyNode> {
    if depth > 64 {
        return None;
    }
    let (go_pid, _, children_tids) = transforms.get(&tid)?;
    let name = go_names
        .get(go_pid)
        .cloned()
        .unwrap_or_else(|| format!("GameObject#{}", go_pid));

    // Register relative path from every ancestor level (so Animator at root or any parent resolves!)
    let rel_from_root = if ancestors.len() <= 1 {
        if ancestors.is_empty() {
            String::new()
        } else {
            name.clone()
        }
    } else {
        format!("{}/{}", ancestors[1..].join("/"), name)
    };

    for start in 1..=ancestors.len() {
        let rel = if start == ancestors.len() {
            name.clone()
        } else {
            format!("{}/{}", ancestors[start..].join("/"), name)
        };
        let hash = crc32fast::hash(rel.as_bytes());
        path_hash_map.entry(hash).or_insert(rel);
    }
    // Also hash full path including root
    let full = if ancestors.is_empty() {
        name.clone()
    } else {
        format!("{}/{}", ancestors.join("/"), name)
    };
    path_hash_map
        .entry(crc32fast::hash(full.as_bytes()))
        .or_insert(full);

    ancestors.push(name.clone());
    let mut children = Vec::new();
    for &ctid in children_tids {
        if let Some(child) = build_node_rec(
            ctid,
            transforms,
            go_names,
            ancestors,
            path_hash_map,
            depth + 1,
        ) {
            children.push(child);
        }
    }
    ancestors.pop();

    Some(HierarchyNode {
        game_object_path_id: *go_pid,
        name,
        relative_path: rel_from_root,
        children,
    })
}
