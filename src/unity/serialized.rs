#![allow(dead_code)]
use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;

/// Unity's built-in TypeTree CommonString table (bit 31 set in string offset).
const COMMON_STRINGS: &[(u32, &str)] = &[
    (0, "AABB"),
    (5, "AnimationClip"),
    (19, "AnimationCurve"),
    (34, "AnimationState"),
    (49, "Array"),
    (55, "Base"),
    (60, "BitField"),
    (69, "bitset"),
    (76, "bool"),
    (81, "char"),
    (86, "ColorRGBA"),
    (96, "Component"),
    (106, "data"),
    (111, "deque"),
    (117, "double"),
    (124, "dynamic_array"),
    (138, "FastPropertyName"),
    (155, "first"),
    (161, "float"),
    (167, "Font"),
    (172, "GameObject"),
    (183, "Generic Mono"),
    (196, "GradientNEW"),
    (208, "GUID"),
    (213, "GUIStyle"),
    (222, "int"),
    (226, "list"),
    (231, "long long"),
    (241, "map"),
    (245, "Matrix4x4f"),
    (256, "MdFour"),
    (263, "MonoBehaviour"),
    (277, "MonoScript"),
    (288, "m_ByteSize"),
    (299, "m_Curve"),
    (307, "m_EditorClassIdentifier"),
    (331, "m_EditorHideFlags"),
    (349, "m_Enabled"),
    (359, "m_ExtensionPtr"),
    (374, "m_GameObject"),
    (387, "m_Index"),
    (395, "m_IsArray"),
    (405, "m_IsStatic"),
    (416, "m_MetaFlag"),
    (427, "m_Name"),
    (434, "m_ObjectHideFlags"),
    (452, "m_PrefabInternal"),
    (469, "m_PrefabParentObject"),
    (490, "m_Script"),
    (499, "m_StaticEditorFlags"),
    (519, "m_Type"),
    (526, "m_Version"),
    (536, "Object"),
    (543, "pair"),
    (548, "PPtr<Component>"),
    (564, "PPtr<GameObject>"),
    (581, "PPtr<Material>"),
    (596, "PPtr<MonoBehaviour>"),
    (616, "PPtr<MonoScript>"),
    (633, "PPtr<Object>"),
    (646, "PPtr<Prefab>"),
    (659, "PPtr<Sprite>"),
    (672, "PPtr<TextAsset>"),
    (688, "PPtr<Texture>"),
    (702, "PPtr<Texture2D>"),
    (718, "PPtr<Transform>"),
    (734, "Prefab"),
    (741, "Quaternionf"),
    (753, "Rectf"),
    (759, "RectInt"),
    (767, "RectOffset"),
    (778, "second"),
    (785, "set"),
    (789, "short"),
    (795, "size"),
    (800, "SInt16"),
    (807, "SInt32"),
    (814, "SInt64"),
    (821, "SInt8"),
    (827, "staticvector"),
    (840, "string"),
    (847, "TextAsset"),
    (857, "TextMesh"),
    (866, "Texture"),
    (874, "Texture2D"),
    (884, "Transform"),
    (894, "TypelessData"),
    (907, "UInt16"),
    (914, "UInt32"),
    (921, "UInt64"),
    (928, "UInt8"),
    (934, "unsigned int"),
    (947, "unsigned long long"),
    (966, "unsigned short"),
    (981, "vector"),
    (988, "Vector2f"),
    (997, "Vector3f"),
    (1006, "Vector4f"),
    (1015, "m_ScriptingClassIdentifier"),
    (1042, "Gradient"),
    (1051, "Type*"),
    (1057, "int2_storage"),
    (1070, "int3_storage"),
    (1083, "BoundsInt"),
    (1093, "m_CorrespondingSourceObject"),
    (1121, "m_PrefabInstance"),
    (1138, "m_PrefabAsset"),
    (1152, "FileSize"),
    (1161, "Hash128"),
    (1169, "RenderingLayerMask"),
    (1188, "m_Version"),
    (1198, "m_TagString"),
    (1210, "m_IsActive"),
    (1221, "m_Layer"),
    (1229, "m_Tag"),
    (1235, "m_Icon"),
    (1242, "m_NavMeshLayer"),
    (1257, "m_StaticBatchRoot"),
    (1275, "m_ProbeAnchor"),
    (1289, "m_LightProbeVolumeOverride"),
    (1316, "m_ScaleInLightmap"),
    (1334, "m_ReceiveGI"),
    (1346, "m_PreserveUVs"),
    (1360, "m_IgnoreNormalsForChartDetection"),
    (1393, "m_ImportantGI"),
];

pub fn class_id_name(class_id: i32) -> &'static str {
    match class_id {
        1 => "GameObject",
        2 => "Component",
        4 => "Transform",
        12 => "ParticleAnimator",
        20 => "Camera",
        21 => "Material",
        23 => "MeshRenderer",
        27 => "Texture",
        28 => "Texture2D",
        33 => "MeshFilter",
        43 => "Mesh",
        48 => "Shader",
        49 => "TextAsset",
        54 => "Rigidbody",
        64 => "MeshCollider",
        65 => "BoxCollider",
        74 => "AnimationClip",
        81 => "AudioListener",
        82 => "AudioSource",
        83 => "AudioClip",
        84 => "RenderTexture",
        89 => "Cubemap",
        90 => "Avatar",
        91 => "AnimatorController",
        95 => "Animator",
        108 => "Light",
        111 => "Animation",
        114 => "MonoBehaviour",
        115 => "MonoScript",
        128 => "Font",
        135 => "SphereCollider",
        136 => "CapsuleCollider",
        137 => "SkinnedMeshRenderer",
        142 => "AssetBundle",
        198 => "ParticleSystem",
        199 => "ParticleSystemRenderer",
        212 => "SpriteRenderer",
        213 => "Sprite",
        221 => "AnimatorOverrideController",
        222 => "CanvasRenderer",
        223 => "Canvas",
        224 => "RectTransform",
        225 => "CanvasGroup",
        328 => "VideoPlayer",
        329 => "VideoClip",
        687078895 => "SpriteAtlas",
        _ => "Unknown",
    }
}

#[derive(Debug, Clone)]
pub struct TypeTreeNode {
    pub version: u16,
    pub level: u8,
    pub type_flags: u8,
    pub type_name: String,
    pub name: String,
    pub byte_size: i32,
    pub index: i32,
    pub meta_flag: u32,
}

impl TypeTreeNode {
    pub fn needs_align(&self) -> bool {
        (self.meta_flag & 0x4000) != 0
    }
}

#[derive(Debug, Clone)]
pub struct SerializedType {
    pub class_id: i32,
    pub is_stripped: bool,
    pub script_type_index: i16,
    pub nodes: Vec<TypeTreeNode>,
}

#[derive(Debug, Clone)]
pub struct ObjectInfo {
    pub path_id: i64,
    pub byte_start: usize,
    pub byte_size: usize,
    pub type_id: usize,
    pub class_id: i32,
    /// Exact byte offset inside `SerializedFile::raw_data` where this object's `byte_start` field is stored.
    pub table_byte_start_offset: usize,
}

#[derive(Debug, Clone)]
pub struct SerializedFile {
    pub name: String,
    pub version: u32,
    pub big_endian: bool,
    pub unity_version: String,
    pub target_platform: i32,
    pub enable_type_tree: bool,
    pub data_offset: usize,
    pub types: Vec<SerializedType>,
    pub objects: Vec<ObjectInfo>,
    pub raw_data: Vec<u8>,
    pub path_id_index: HashMap<i64, usize>,
}

impl SerializedFile {
    pub fn object_slice(&self, obj: &ObjectInfo) -> Result<&[u8]> {
        let start = self.data_offset + obj.byte_start;
        let end = start + obj.byte_size;
        if end > self.raw_data.len() {
            bail!(
                "Object {} range {}..{} out of bounds ({})",
                obj.path_id,
                start,
                end,
                self.raw_data.len()
            );
        }
        Ok(&self.raw_data[start..end])
    }

    pub fn get_object(&self, path_id: i64) -> Option<&ObjectInfo> {
        self.path_id_index.get(&path_id).map(|&i| &self.objects[i])
    }

    pub fn read_object_value(&self, obj: &ObjectInfo) -> Result<UnityValue> {
        let slice = self.object_slice(obj)?;
        self.read_object_value_from_slice(obj, slice)
    }

    pub fn read_object_value_from_slice(&self, obj: &ObjectInfo, slice: &[u8]) -> Result<UnityValue> {
        let ty = self
            .types
            .get(obj.type_id)
            .ok_or_else(|| anyhow!("Invalid type_id {}", obj.type_id))?;
        if ty.nodes.is_empty() {
            bail!(
                "TypeTree not present for class {} ({})",
                obj.class_id,
                class_id_name(obj.class_id)
            );
        }
        let mut reader = EndianReader::new(slice, self.big_endian);
        let (val, _) = read_node(&ty.nodes, 0, &mut reader)?;
        Ok(val)
    }

    /// Serialize a modified `UnityValue` back into exact binary object bytes using this file's TypeTree.
    pub fn write_object_value(&self, obj: &ObjectInfo, val: &UnityValue) -> Result<Vec<u8>> {
        let ty = self
            .types
            .get(obj.type_id)
            .ok_or_else(|| anyhow!("Invalid type_id {}", obj.type_id))?;
        if ty.nodes.is_empty() {
            bail!(
                "TypeTree not present for class {} ({})",
                obj.class_id,
                class_id_name(obj.class_id)
            );
        }
        let mut writer = EndianWriter::new(self.big_endian);
        write_node(&ty.nodes, 0, val, &mut writer)?;
        Ok(writer.into_bytes())
    }

    /// Merge a JSON patch onto `val` with full TypeTree awareness (supports resizing arrays
    /// and patching binary Bytes fields via `{"$base64": "..."}`, `{"$file": "..."}`, or byte arrays).
    pub fn merge_object_json(
        &self,
        obj: &ObjectInfo,
        val: &mut UnityValue,
        json: &serde_json::Value,
    ) -> Result<()> {
        let ty = self
            .types
            .get(obj.type_id)
            .ok_or_else(|| anyhow!("Invalid type_id {}", obj.type_id))?;
        if ty.nodes.is_empty() {
            return val.merge_json(json);
        }
        merge_node_json(&ty.nodes, 0, val, json)
    }

    /// Return the TypeTree schema for `obj` as structured JSON so callers can inspect exact field names & types.
    pub fn typetree_to_json(&self, obj: &ObjectInfo) -> Result<serde_json::Value> {
        let ty = self
            .types
            .get(obj.type_id)
            .ok_or_else(|| anyhow!("Invalid type_id {}", obj.type_id))?;
        if ty.nodes.is_empty() {
            bail!(
                "TypeTree not present for class {} ({})",
                obj.class_id,
                class_id_name(obj.class_id)
            );
        }
        Ok(typetree_node_to_json(&ty.nodes, 0))
    }

    /// Rebuild this `SerializedFile` with optional per-object raw binary overrides (`path_id -> bytes`).
    /// Preserves all original headers, TypeTrees, ScriptTypes, Externals, RefTypes, and UserInformation verbatim.
    pub fn rebuild(&self, overrides: &HashMap<i64, Vec<u8>>) -> Result<Vec<u8>> {
        if self.data_offset > self.raw_data.len() {
            bail!("Invalid SerializedFile data_offset {}", self.data_offset);
        }
        let mut out = self.raw_data[..self.data_offset].to_vec();

        // Write object payloads (8-byte aligned per Unity SerializedFile spec) and patch ObjectInfo table in-place
        for obj in &self.objects {
            let rem = (out.len() - self.data_offset) % 8;
            if rem != 0 {
                out.resize(out.len() + (8 - rem), 0);
            }
            let new_byte_start = out.len() - self.data_offset;
            let payload: &[u8] = if let Some(ov) = overrides.get(&obj.path_id) {
                ov.as_slice()
            } else {
                self.object_slice(obj)?
            };
            let new_byte_size = payload.len();
            out.extend_from_slice(payload);

            let off = obj.table_byte_start_offset;
            if self.version >= 22 {
                let bs_bytes = if self.big_endian {
                    (new_byte_start as i64).to_be_bytes()
                } else {
                    (new_byte_start as i64).to_le_bytes()
                };
                let sz_bytes = if self.big_endian {
                    (new_byte_size as u32).to_be_bytes()
                } else {
                    (new_byte_size as u32).to_le_bytes()
                };
                out[off..off + 8].copy_from_slice(&bs_bytes);
                out[off + 8..off + 12].copy_from_slice(&sz_bytes);
            } else {
                let bs_bytes = if self.big_endian {
                    (new_byte_start as u32).to_be_bytes()
                } else {
                    (new_byte_start as u32).to_le_bytes()
                };
                let sz_bytes = if self.big_endian {
                    (new_byte_size as u32).to_be_bytes()
                } else {
                    (new_byte_size as u32).to_le_bytes()
                };
                out[off..off + 4].copy_from_slice(&bs_bytes);
                out[off + 4..off + 8].copy_from_slice(&sz_bytes);
            }
        }

        // Patch total file_size in SerializedFile header (always big-endian)
        let total_len = out.len() as u64;
        if self.version >= 22 {
            out[24..32].copy_from_slice(&total_len.to_be_bytes());
        } else {
            out[4..8].copy_from_slice(&(total_len as u32).to_be_bytes());
        }

        Ok(out)
    }

    /// Quick peek of object's `m_Name` without deserializing huge arrays (fast for indexing 5,000+ objects).
    pub fn peek_object_name(&self, obj: &ObjectInfo) -> Option<String> {
        let slice = self.object_slice(obj).ok()?;
        let mut r = EndianReader::new(slice, self.big_endian);
        match obj.class_id {
            // Standard NamedObjects start with string m_Name
            21 | 28 | 43 | 48 | 49 | 74 | 83 | 89 | 90 | 91 | 115 | 128 | 142 | 213 | 329 => {
                let s = r.read_aligned_string().ok()?;
                if s.is_empty() { None } else { Some(s) }
            }
            // GameObject: vector<ComponentPair> m_Component, int m_Layer, string m_Name
            1 => {
                // Use TypeTree if available for exact layout across Unity versions
                let ty = self.types.get(obj.type_id)?;
                if !ty.nodes.is_empty() {
                    if let Ok(val) = self.read_object_value(obj) {
                        return val.get_str("m_Name").map(|s| s.to_string()).filter(|s| !s.is_empty());
                    }
                }
                let comp_cnt = r.read_i32().ok()? as usize;
                let entry_sz = if self.version >= 17 { 12 } else { 16 };
                r.skip(comp_cnt.checked_mul(entry_sz)?).ok()?;
                let _layer = r.read_i32().ok()?;
                let s = r.read_aligned_string().ok()?;
                if s.is_empty() { None } else { Some(s) }
            }
            // MonoBehaviour: PPtr<GameObject> (12), UInt8 m_Enabled (4 aligned), PPtr<MonoScript> (12), string m_Name
            114 => {
                r.skip(12 + 4 + 12).ok()?;
                let s = r.read_aligned_string().ok()?;
                if s.is_empty() { None } else { Some(s) }
            }
            _ => None,
        }
    }

    /// Fast peek of MonoBehaviour's `(game_object_path_id, script_path_id)` without parsing payload.
    pub fn peek_monobehaviour_refs(&self, obj: &ObjectInfo) -> Option<(i64, i64)> {
        if obj.class_id != 114 {
            return None;
        }
        let slice = self.object_slice(obj).ok()?;
        let mut r = EndianReader::new(slice, self.big_endian);
        let _go_fid = r.read_i32().ok()?;
        let go_pid = r.read_i64().ok()?;
        let _enabled = r.read_u8().ok()?;
        r.align(4);
        let _ms_fid = r.read_i32().ok()?;
        let ms_pid = r.read_i64().ok()?;
        Some((go_pid, ms_pid))
    }
}

#[derive(Debug, Clone)]
pub enum UnityValue {
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    String(String),
    Bytes(Vec<u8>),
    FloatArray(Vec<f32>),
    IntArray(Vec<i32>),
    UIntArray(Vec<u32>),
    Array(Vec<UnityValue>),
    Object(Vec<(String, UnityValue)>),
}

impl UnityValue {
    pub fn get(&self, key: &str) -> Option<&UnityValue> {
        match self {
            UnityValue::Object(fields) => {
                fields.iter().find(|(k, _)| k == key).map(|(_, v)| v)
            }
            _ => None,
        }
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut UnityValue> {
        match self {
            UnityValue::Object(fields) => {
                fields.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
            }
            _ => None,
        }
    }

    pub fn set_field(&mut self, key: &str, value: UnityValue) -> bool {
        if let Some(slot) = self.get_mut(key) {
            *slot = value;
            true
        } else {
            false
        }
    }

    /// Recursively patch fields from edited JSON onto this `UnityValue` while preserving binary `<Bytes ...>` blobs
    /// and truncated `... (+N more ...)` preview placeholders cleanly.
    pub fn merge_json(&mut self, json: &serde_json::Value) -> Result<()> {
        match (self, json) {
            (UnityValue::Bool(b), serde_json::Value::Bool(jb)) => *b = *jb,
            (UnityValue::Int(i), serde_json::Value::Number(n)) => {
                if let Some(v) = n.as_i64() {
                    *i = v;
                } else if let Some(v) = n.as_f64() {
                    *i = v as i64;
                }
            }
            (UnityValue::UInt(u), serde_json::Value::Number(n)) => {
                if let Some(v) = n.as_u64() {
                    *u = v;
                } else if let Some(v) = n.as_i64() {
                    *u = v as u64;
                }
            }
            (UnityValue::Float(f), serde_json::Value::Number(n)) => {
                if let Some(v) = n.as_f64() {
                    *f = v;
                }
            }
            (UnityValue::String(s), serde_json::Value::String(js)) => {
                // Skip if user left a truncated preview placeholder untouched
                if !js.ends_with(" bytes)") {
                    *s = js.clone();
                }
            }
            (UnityValue::Bytes(_), serde_json::Value::String(js)) => {
                // Keep original bytes when `<Bytes len=...>` placeholder is untouched
                if !js.starts_with("<Bytes ") {
                    bail!("Cannot overwrite binary Bytes field directly with plain text");
                }
            }
            (UnityValue::Bytes(b), serde_json::Value::Object(map)) => {
                if let Some(b64) = map.get("$base64").and_then(|v| v.as_str()) {
                    *b = decode_base64_bytes(b64)?;
                } else if let Some(fp) = map.get("$file").and_then(|v| v.as_str()) {
                    *b = std::fs::read(fp)?;
                } else {
                    bail!("Bytes object patch must specify '$base64' or '$file'");
                }
            }
            (UnityValue::String(s), serde_json::Value::Object(map)) => {
                if let Some(fp) = map.get("$file").and_then(|v| v.as_str()) {
                    *s = std::fs::read_to_string(fp)?;
                } else {
                    bail!("String object patch must specify '$file'");
                }
            }
            (UnityValue::Bytes(b), serde_json::Value::Array(arr)) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    out.push(item.as_u64().unwrap_or(0) as u8);
                }
                *b = out;
            }
            (UnityValue::FloatArray(v), serde_json::Value::Array(arr)) => {
                let has_ellipsis = arr
                    .last()
                    .and_then(|x| x.as_str())
                    .is_some_and(|s| s.starts_with("... (+"));
                if !has_ellipsis {
                    *v = arr.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect();
                }
            }
            (UnityValue::IntArray(v), serde_json::Value::Array(arr)) => {
                let has_ellipsis = arr
                    .last()
                    .and_then(|x| x.as_str())
                    .is_some_and(|s| s.starts_with("... (+"));
                if !has_ellipsis {
                    *v = arr.iter().filter_map(|x| x.as_i64().map(|n| n as i32)).collect();
                }
            }
            (UnityValue::UIntArray(v), serde_json::Value::Array(arr)) => {
                let has_ellipsis = arr
                    .last()
                    .and_then(|x| x.as_str())
                    .is_some_and(|s| s.starts_with("... (+"));
                if !has_ellipsis {
                    *v = arr.iter().filter_map(|x| x.as_u64().map(|n| n as u32)).collect();
                }
            }
            (UnityValue::Array(items), serde_json::Value::Array(arr)) => {
                let has_ellipsis = arr
                    .last()
                    .and_then(|x| x.as_str())
                    .is_some_and(|s| s.starts_with("... (+"));
                if has_ellipsis {
                    for (item, jitem) in items.iter_mut().zip(arr.iter().take(arr.len() - 1)) {
                        item.merge_json(jitem)?;
                    }
                } else if items.len() == arr.len() {
                    for (item, jitem) in items.iter_mut().zip(arr.iter()) {
                        item.merge_json(jitem)?;
                    }
                }
            }
            (UnityValue::Object(fields), serde_json::Value::Object(map)) => {
                for (k, v) in fields.iter_mut() {
                    if let Some(jv) = map.get(k) {
                        v.merge_json(jv)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(|v| v.as_str())
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(|v| v.as_i64())
    }

    pub fn get_u64(&self, key: &str) -> Option<u64> {
        self.get(key).and_then(|v| v.as_u64())
    }

    pub fn get_f64(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(|v| v.as_f64())
    }

    pub fn get_f32(&self, key: &str) -> Option<f32> {
        self.get_f64(key).map(|f| f as f32)
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(|v| v.as_bool())
    }

    pub fn get_bytes(&self, key: &str) -> Option<&[u8]> {
        self.get(key).and_then(|v| v.as_bytes())
    }

    pub fn get_pptr(&self, key: &str) -> Option<(i32, i64)> {
        self.get(key).and_then(|v| v.as_pptr())
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            UnityValue::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            UnityValue::Int(v) => Some(*v),
            UnityValue::UInt(v) => Some(*v as i64),
            UnityValue::Bool(b) => Some(if *b { 1 } else { 0 }),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            UnityValue::UInt(v) => Some(*v),
            UnityValue::Int(v) => Some(*v as u64),
            UnityValue::Bool(b) => Some(if *b { 1 } else { 0 }),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            UnityValue::Float(v) => Some(*v),
            UnityValue::Int(v) => Some(*v as f64),
            UnityValue::UInt(v) => Some(*v as f64),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            UnityValue::Bool(b) => Some(*b),
            UnityValue::Int(v) => Some(*v != 0),
            UnityValue::UInt(v) => Some(*v != 0),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            UnityValue::Bytes(b) => Some(b.as_slice()),
            UnityValue::Object(fields) => {
                if fields.len() == 1 && fields[0].0 == "Array" {
                    fields[0].1.as_bytes()
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[UnityValue]> {
        match self {
            UnityValue::Array(a) => Some(a.as_slice()),
            UnityValue::Object(fields) => {
                if fields.len() == 1 && fields[0].0 == "Array" {
                    fields[0].1.as_array()
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn as_f32_slice(&self) -> Option<&[f32]> {
        match self {
            UnityValue::FloatArray(a) => Some(a.as_slice()),
            UnityValue::Object(fields) => {
                if fields.len() == 1 && fields[0].0 == "Array" {
                    fields[0].1.as_f32_slice()
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn as_u32_slice(&self) -> Option<&[u32]> {
        match self {
            UnityValue::UIntArray(a) => Some(a.as_slice()),
            UnityValue::Object(fields) => {
                if fields.len() == 1 && fields[0].0 == "Array" {
                    fields[0].1.as_u32_slice()
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn as_i32_slice(&self) -> Option<&[i32]> {
        match self {
            UnityValue::IntArray(a) => Some(a.as_slice()),
            UnityValue::Object(fields) => {
                if fields.len() == 1 && fields[0].0 == "Array" {
                    fields[0].1.as_i32_slice()
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn as_pptr(&self) -> Option<(i32, i64)> {
        let fid = self.get_i64("m_FileID")? as i32;
        let pid = self.get_i64("m_PathID")?;
        Some((fid, pid))
    }

    /// Navigate nested fields/arrays by dot or bracket path (e.g. `"m_SavedProperties.m_TexEnvs.0.first"`).
    pub fn get_by_path(&self, path: &str) -> Option<&UnityValue> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Some(self);
        }
        let mut cur = self;
        for raw_seg in trimmed.split('.') {
            if raw_seg.is_empty() {
                continue;
            }
            // Support optional `[idx]` suffixes on segments, e.g. `m_Component[0]`
            let mut rest = raw_seg;
            while !rest.is_empty() {
                if let Some(br_open) = rest.find('[') {
                    let key = &rest[..br_open];
                    if !key.is_empty() {
                        cur = cur.step_segment(key)?;
                    }
                    let after = &rest[br_open + 1..];
                    let br_close = after.find(']')?;
                    let idx_str = &after[..br_close];
                    cur = cur.step_segment(idx_str)?;
                    rest = &after[br_close + 1..];
                } else {
                    cur = cur.step_segment(rest)?;
                    break;
                }
            }
        }
        Some(cur)
    }

    fn step_segment(&self, seg: &str) -> Option<&UnityValue> {
        match self {
            UnityValue::Object(fields) => {
                if let Some((_, v)) = fields.iter().find(|(k, _)| k == seg) {
                    return Some(v);
                }
                // Transparently unwrap Unity's single-field `Array` wrapper if indexing numerically
                if fields.len() == 1 && fields[0].0 == "Array" {
                    return fields[0].1.step_segment(seg);
                }
                None
            }
            UnityValue::Array(items) => seg.parse::<usize>().ok().and_then(|i| items.get(i)),
            _ => None,
        }
    }

    /// Recursively collect all `PPtr` references `(field_path, m_FileID, m_PathID)` inside this value.
    pub fn collect_pptrs(&self, prefix: &str, out: &mut Vec<(String, i32, i64)>) {
        match self {
            UnityValue::Object(fields) => {
                if fields.len() == 2 {
                    if let Some((fid, pid)) = self.as_pptr() {
                        if pid != 0 {
                            out.push((prefix.to_string(), fid, pid));
                        }
                        return;
                    }
                }
                for (k, v) in fields {
                    let next = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{}.{}", prefix, k)
                    };
                    v.collect_pptrs(&next, out);
                }
            }
            UnityValue::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    let next = format!("{}[{}]", prefix, i);
                    item.collect_pptrs(&next, out);
                }
            }
            _ => {}
        }
    }

    pub fn to_json_preview(&self, max_array_items: usize) -> serde_json::Value {
        self.to_json_with_limits(Some(max_array_items), Some(2000))
    }

    /// Convert to JSON with configurable array/string truncation limits (`None` = untruncated).
    pub fn to_json_with_limits(
        &self,
        max_array_items: Option<usize>,
        max_string_len: Option<usize>,
    ) -> serde_json::Value {
        use serde_json::{Map, Number, Value};
        let arr_lim = max_array_items.filter(|&n| n > 0);
        let str_lim = max_string_len.filter(|&n| n > 0);
        match self {
            UnityValue::Bool(b) => Value::Bool(*b),
            UnityValue::Int(i) => Value::Number((*i).into()),
            UnityValue::UInt(u) => Value::Number((*u).into()),
            UnityValue::Float(f) => Number::from_f64(*f)
                .map(Value::Number)
                .unwrap_or_else(|| Value::String(format!("{}", f))),
            UnityValue::String(s) => {
                if let Some(lim) = str_lim {
                    if s.len() > lim {
                        let cut = floor_char_boundary_compat(s, lim);
                        return Value::String(format!("{}... ({} bytes)", &s[..cut], s.len()));
                    }
                }
                Value::String(s.clone())
            }
            UnityValue::Bytes(b) => {
                let preview_len = b.len().min(32);
                let hex: String = b[..preview_len]
                    .iter()
                    .map(|x| format!("{:02X}", x))
                    .collect::<Vec<_>>()
                    .join(" ");
                Value::String(format!(
                    "<Bytes len={} head=[{}{}]>",
                    b.len(),
                    hex,
                    if b.len() > 32 { " ..." } else { "" }
                ))
            }
            UnityValue::FloatArray(v) => {
                if let Some(lim) = arr_lim {
                    if v.len() > lim {
                        let mut out: Vec<Value> = v[..lim]
                            .iter()
                            .map(|&f| {
                                Number::from_f64(f as f64)
                                    .map(Value::Number)
                                    .unwrap_or(Value::Null)
                            })
                            .collect();
                        out.push(Value::String(format!("... (+{} more floats)", v.len() - lim)));
                        return Value::Array(out);
                    }
                }
                Value::Array(
                    v.iter()
                        .map(|&f| {
                            Number::from_f64(f as f64)
                                .map(Value::Number)
                                .unwrap_or(Value::Null)
                        })
                        .collect(),
                )
            }
            UnityValue::IntArray(v) => {
                if let Some(lim) = arr_lim {
                    if v.len() > lim {
                        let mut out: Vec<Value> =
                            v[..lim].iter().map(|&x| Value::Number(x.into())).collect();
                        out.push(Value::String(format!("... (+{} more ints)", v.len() - lim)));
                        return Value::Array(out);
                    }
                }
                Value::Array(v.iter().map(|&x| Value::Number(x.into())).collect())
            }
            UnityValue::UIntArray(v) => {
                if let Some(lim) = arr_lim {
                    if v.len() > lim {
                        let mut out: Vec<Value> =
                            v[..lim].iter().map(|&x| Value::Number(x.into())).collect();
                        out.push(Value::String(format!("... (+{} more uints)", v.len() - lim)));
                        return Value::Array(out);
                    }
                }
                Value::Array(v.iter().map(|&x| Value::Number(x.into())).collect())
            }
            UnityValue::Array(items) => {
                if let Some(lim) = arr_lim {
                    if items.len() > lim {
                        let mut out: Vec<Value> = items[..lim]
                            .iter()
                            .map(|x| x.to_json_with_limits(max_array_items, max_string_len))
                            .collect();
                        out.push(Value::String(format!(
                            "... (+{} more items)",
                            items.len() - lim
                        )));
                        return Value::Array(out);
                    }
                }
                Value::Array(
                    items
                        .iter()
                        .map(|x| x.to_json_with_limits(max_array_items, max_string_len))
                        .collect(),
                )
            }
            UnityValue::Object(fields) => {
                let mut map = Map::new();
                for (k, v) in fields {
                    map.insert(k.clone(), v.to_json_with_limits(max_array_items, max_string_len));
                }
                Value::Object(map)
            }
        }
    }
}

fn floor_char_boundary_compat(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut i = max_bytes;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub fn decode_base64_bytes(input: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => bail!("Invalid base64 byte: 0x{:02X}", b),
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

fn typetree_node_to_json(nodes: &[TypeTreeNode], idx: usize) -> serde_json::Value {
    let node = &nodes[idx];
    let end = subtree_end(nodes, idx);
    let mut children = Vec::new();
    let mut c = idx + 1;
    while c < end {
        children.push(typetree_node_to_json(nodes, c));
        c = subtree_end(nodes, c);
    }
    let mut obj = serde_json::Map::new();
    obj.insert("name".into(), serde_json::json!(node.name));
    obj.insert("type".into(), serde_json::json!(node.type_name));
    if node.byte_size >= 0 {
        obj.insert("byte_size".into(), serde_json::json!(node.byte_size));
    }
    if node.needs_align() {
        obj.insert("align4".into(), serde_json::json!(true));
    }
    if (node.type_flags & 1) != 0 || node.type_name == "Array" {
        obj.insert("is_array".into(), serde_json::json!(true));
    }
    if !children.is_empty() {
        obj.insert("children".into(), serde_json::Value::Array(children));
    }
    serde_json::Value::Object(obj)
}

fn default_unity_value_for_node(nodes: &[TypeTreeNode], idx: usize) -> UnityValue {
    let node = &nodes[idx];
    let end = subtree_end(nodes, idx);
    match node.type_name.as_str() {
        "SInt8" | "SInt16" | "short" | "SInt32" | "int" | "SInt64" | "long long" => {
            UnityValue::Int(0)
        }
        "UInt8" | "char" | "UInt16" | "unsigned short" | "UInt32" | "unsigned int" | "Type*"
        | "UInt64" | "unsigned long long" | "FileSize" => UnityValue::UInt(0),
        "float" | "double" => UnityValue::Float(0.0),
        "bool" => UnityValue::Bool(false),
        "string" => UnityValue::String(String::new()),
        "TypelessData" => UnityValue::Bytes(Vec::new()),
        _ => {
            let is_array = node.type_name == "Array" || (node.type_flags & 1) != 0;
            let arr_idx = if is_array {
                Some(idx)
            } else if idx + 1 < end
                && (nodes[idx + 1].type_name == "Array" || (nodes[idx + 1].type_flags & 1) != 0)
                && subtree_end(nodes, idx + 1) == end
            {
                Some(idx + 1)
            } else {
                None
            };
            if let Some(ai) = arr_idx {
                if ai + 2 < end && !nodes[ai + 2].needs_align() {
                    match nodes[ai + 2].type_name.as_str() {
                        "UInt8" | "SInt8" | "char" => return UnityValue::Bytes(Vec::new()),
                        "float" => return UnityValue::FloatArray(Vec::new()),
                        "SInt32" | "int" => return UnityValue::IntArray(Vec::new()),
                        "UInt32" | "unsigned int" => return UnityValue::UIntArray(Vec::new()),
                        _ => {}
                    }
                }
                return UnityValue::Array(Vec::new());
            }
            let mut fields = Vec::new();
            let mut c = idx + 1;
            while c < end {
                let name = nodes[c].name.clone();
                fields.push((name, default_unity_value_for_node(nodes, c)));
                c = subtree_end(nodes, c);
            }
            UnityValue::Object(fields)
        }
    }
}

fn merge_node_json(
    nodes: &[TypeTreeNode],
    idx: usize,
    val: &mut UnityValue,
    json: &serde_json::Value,
) -> Result<()> {
    let node = &nodes[idx];
    let end = subtree_end(nodes, idx);
    let is_array = node.type_name == "Array" || (node.type_flags & 1) != 0;
    let arr_idx = if is_array {
        Some(idx)
    } else if idx + 1 < end
        && (nodes[idx + 1].type_name == "Array" || (nodes[idx + 1].type_flags & 1) != 0)
        && subtree_end(nodes, idx + 1) == end
    {
        Some(idx + 1)
    } else {
        None
    };

    if let Some(ai) = arr_idx {
        if let (UnityValue::Array(items), serde_json::Value::Array(jarr)) = (&mut *val, json) {
            let has_ellipsis = jarr
                .last()
                .and_then(|x| x.as_str())
                .is_some_and(|s| s.starts_with("... (+"));
            let elem_idx = ai + 2;
            if has_ellipsis {
                for (item, jitem) in items.iter_mut().zip(jarr.iter().take(jarr.len() - 1)) {
                    if elem_idx < end {
                        merge_node_json(nodes, elem_idx, item, jitem)?;
                    } else {
                        item.merge_json(jitem)?;
                    }
                }
            } else if elem_idx < end {
                let mut new_items = Vec::with_capacity(jarr.len());
                for (i, jitem) in jarr.iter().enumerate() {
                    let mut elem = if i < items.len() {
                        items[i].clone()
                    } else {
                        default_unity_value_for_node(nodes, elem_idx)
                    };
                    merge_node_json(nodes, elem_idx, &mut elem, jitem)?;
                    new_items.push(elem);
                }
                *items = new_items;
            }
            return Ok(());
        }
        return val.merge_json(json);
    }

    if let (UnityValue::Object(fields), serde_json::Value::Object(map)) = (&mut *val, json) {
        let mut child_idx = idx + 1;
        while child_idx < end {
            let fname = &nodes[child_idx].name;
            if let Some(jv) = map.get(fname) {
                if let Some((_, fv)) = fields.iter_mut().find(|(k, _)| k == fname) {
                    merge_node_json(nodes, child_idx, fv, jv)?;
                }
            }
            child_idx = subtree_end(nodes, child_idx);
        }
        return Ok(());
    }

    val.merge_json(json)
}

pub struct EndianReader<'a> {
    data: &'a [u8],
    pos: usize,
    big_endian: bool,
}

impl<'a> EndianReader<'a> {
    pub fn new(data: &'a [u8], big_endian: bool) -> Self {
        Self {
            data,
            pos: 0,
            big_endian,
        }
    }

    pub fn skip(&mut self, n: usize) -> Result<()> {
        if self.pos + n > self.data.len() {
            bail!("Unexpected EOF skipping {} bytes at {}", n, self.pos);
        }
        self.pos += n;
        Ok(())
    }

    pub fn align(&mut self, alignment: usize) {
        let rem = self.pos % alignment;
        if rem != 0 {
            self.pos = (self.pos + alignment - rem).min(self.data.len());
        }
    }

    pub fn read_bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.pos + n > self.data.len() {
            bail!(
                "Unexpected EOF reading {} bytes at {} (len={})",
                n,
                self.pos,
                self.data.len()
            );
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    pub fn read_cstr(&mut self) -> Result<String> {
        let start = self.pos;
        while self.pos < self.data.len() && self.data[self.pos] != 0 {
            self.pos += 1;
        }
        if self.pos >= self.data.len() {
            bail!("Unexpected EOF reading C-string at {}", start);
        }
        let s = String::from_utf8_lossy(&self.data[start..self.pos]).into_owned();
        self.pos += 1;
        Ok(s)
    }

    pub fn read_u8(&mut self) -> Result<u8> {
        Ok(self.read_bytes(1)?[0])
    }

    pub fn read_i8(&mut self) -> Result<i8> {
        Ok(self.read_u8()? as i8)
    }

    pub fn read_u16(&mut self) -> Result<u16> {
        let b = self.read_bytes(2)?;
        Ok(if self.big_endian {
            u16::from_be_bytes([b[0], b[1]])
        } else {
            u16::from_le_bytes([b[0], b[1]])
        })
    }

    pub fn read_i16(&mut self) -> Result<i16> {
        Ok(self.read_u16()? as i16)
    }

    pub fn read_u32(&mut self) -> Result<u32> {
        let b = self.read_bytes(4)?;
        Ok(if self.big_endian {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        })
    }

    pub fn read_u32_be(&mut self) -> Result<u32> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn read_u64_be(&mut self) -> Result<u64> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    pub fn read_i32(&mut self) -> Result<i32> {
        Ok(self.read_u32()? as i32)
    }

    pub fn read_u64(&mut self) -> Result<u64> {
        let b = self.read_bytes(8)?;
        Ok(if self.big_endian {
            u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
        } else {
            u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
        })
    }

    pub fn read_i64(&mut self) -> Result<i64> {
        Ok(self.read_u64()? as i64)
    }

    pub fn read_f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.read_u32()?))
    }

    pub fn read_f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    pub fn read_aligned_string(&mut self) -> Result<String> {
        let len = self.read_i32()? as usize;
        if len > 16 * 1024 * 1024 {
            bail!("Implausible Unity string length: {}", len);
        }
        let bytes = self.read_bytes(len)?;
        let s = String::from_utf8_lossy(bytes).into_owned();
        self.align(4);
        Ok(s)
    }
}

fn lookup_type_string(str_buf: &[u8], offset: u32) -> String {
    if (offset & 0x8000_0000) != 0 {
        let key = offset & 0x7FFF_FFFF;
        for &(k, s) in COMMON_STRINGS {
            if k == key {
                return s.to_string();
            }
        }
        format!("CommonStr#{}", key)
    } else {
        let start = offset as usize;
        if start >= str_buf.len() {
            return format!("Str#{}", offset);
        }
        let mut end = start;
        while end < str_buf.len() && str_buf[end] != 0 {
            end += 1;
        }
        String::from_utf8_lossy(&str_buf[start..end]).into_owned()
    }
}

fn subtree_end(nodes: &[TypeTreeNode], idx: usize) -> usize {
    let base_level = nodes[idx].level;
    let mut i = idx + 1;
    while i < nodes.len() && nodes[i].level > base_level {
        i += 1;
    }
    i
}

fn read_node(nodes: &[TypeTreeNode], idx: usize, r: &mut EndianReader) -> Result<(UnityValue, usize)> {
    let node = &nodes[idx];
    let end = subtree_end(nodes, idx);
    let align_after = node.needs_align();

    let val = match node.type_name.as_str() {
        "SInt8" => UnityValue::Int(r.read_i8()? as i64),
        "UInt8" | "char" => UnityValue::UInt(r.read_u8()? as u64),
        "SInt16" | "short" => UnityValue::Int(r.read_i16()? as i64),
        "UInt16" | "unsigned short" => UnityValue::UInt(r.read_u16()? as u64),
        "SInt32" | "int" => UnityValue::Int(r.read_i32()? as i64),
        "UInt32" | "unsigned int" | "Type*" => UnityValue::UInt(r.read_u32()? as u64),
        "SInt64" | "long long" => UnityValue::Int(r.read_i64()?),
        "UInt64" | "unsigned long long" | "FileSize" => UnityValue::UInt(r.read_u64()?),
        "float" => UnityValue::Float(r.read_f32()? as f64),
        "double" => UnityValue::Float(r.read_f64()?),
        "bool" => UnityValue::Bool(r.read_u8()? != 0),
        "string" => {
            let s = r.read_aligned_string()?;
            UnityValue::String(s)
        }
        "TypelessData" => {
            let len = r.read_i32()? as usize;
            let bytes = r.read_bytes(len)?.to_vec();
            UnityValue::Bytes(bytes)
        }
        _ => {
            // Check if this is a container wrapping a single `Array` child (e.g. vector, map, set, list, staticvector)
            let is_array_node = node.type_name == "Array" || (node.type_flags & 1) != 0;
            if is_array_node {
                read_array_node(nodes, idx, end, r)?
            } else if idx + 1 < end
                && (nodes[idx + 1].type_name == "Array" || (nodes[idx + 1].type_flags & 1) != 0)
                && subtree_end(nodes, idx + 1) == end
            {
                let arr_align = nodes[idx + 1].needs_align();
                let v = read_array_node(nodes, idx + 1, end, r)?;
                if arr_align {
                    r.align(4);
                }
                v
            } else {
                // Compound struct: read direct children in sequence
                let mut fields = Vec::new();
                let mut child_idx = idx + 1;
                while child_idx < end {
                    let field_name = nodes[child_idx].name.clone();
                    let (child_val, next_idx) = read_node(nodes, child_idx, r)?;
                    fields.push((field_name, child_val));
                    child_idx = next_idx;
                }
                UnityValue::Object(fields)
            }
        }
    };

    if align_after {
        r.align(4);
    }
    Ok((val, end))
}

fn read_array_node(
    nodes: &[TypeTreeNode],
    idx: usize,
    end: usize,
    r: &mut EndianReader,
) -> Result<UnityValue> {
    // Standard Unity Array has 2 direct children: `size` (idx+1) and `data` (idx+2)
    let count = r.read_i32()? as usize;
    if count > 64 * 1024 * 1024 {
        bail!("Implausible array count: {}", count);
    }
    if idx + 2 >= end {
        return Ok(UnityValue::Array(Vec::new()));
    }
    let elem_idx = idx + 2;
    let elem_node = &nodes[elem_idx];
    let elem_align = elem_node.needs_align();

    // Fast paths for primitive vectors (bytes, floats, ints, uints)
    if !elem_align {
        match elem_node.type_name.as_str() {
            "UInt8" | "SInt8" | "char" => {
                let bytes = r.read_bytes(count)?.to_vec();
                return Ok(UnityValue::Bytes(bytes));
            }
            "float" => {
                let mut out = Vec::with_capacity(count);
                for _ in 0..count {
                    out.push(r.read_f32()?);
                }
                return Ok(UnityValue::FloatArray(out));
            }
            "SInt32" | "int" => {
                let mut out = Vec::with_capacity(count);
                for _ in 0..count {
                    out.push(r.read_i32()?);
                }
                return Ok(UnityValue::IntArray(out));
            }
            "UInt32" | "unsigned int" => {
                let mut out = Vec::with_capacity(count);
                for _ in 0..count {
                    out.push(r.read_u32()?);
                }
                return Ok(UnityValue::UIntArray(out));
            }
            _ => {}
        }
    }

    let mut out = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        let (v, _) = read_node(nodes, elem_idx, r)?;
        out.push(v);
    }
    Ok(UnityValue::Array(out))
}

pub fn parse_serialized_file(name: String, data: Vec<u8>) -> Result<SerializedFile> {
    let mut r = EndianReader::new(&data, false);
    let meta_size_old = r.read_u32_be()? as u64;
    let file_size_old = r.read_u32_be()? as u64;
    let version = r.read_u32_be()?;
    let data_offset_old = r.read_u32_be()? as u64;

    if version < 9 || version > 30 {
        bail!("Unsupported SerializedFile version: {}", version);
    }

    let (big_endian, _meta_size, _file_size, data_offset) = if version >= 22 {
        let endian = r.read_u8()?;
        let _reserved = r.read_bytes(3)?;
        let meta_size = r.read_u32_be()? as u64;
        let file_size = r.read_u64_be()?;
        let data_offset = r.read_u64_be()?;
        let _unknown = r.read_u64_be()?;
        (endian != 0, meta_size, file_size, data_offset as usize)
    } else {
        let endian = r.read_u8()?;
        let _reserved = r.read_bytes(3)?;
        (
            endian != 0,
            meta_size_old,
            file_size_old,
            data_offset_old as usize,
        )
    };

    r.big_endian = big_endian;

    let unity_version = if version >= 7 {
        r.read_cstr()?
    } else {
        String::new()
    };
    let target_platform = if version >= 8 { r.read_i32()? } else { 0 };
    let enable_type_tree = if version >= 13 {
        r.read_u8()? != 0
    } else {
        true
    };

    let type_count = r.read_i32()? as usize;
    let mut types = Vec::with_capacity(type_count);
    for _ in 0..type_count {
        types.push(read_serialized_type(&mut r, version, enable_type_tree, false)?);
    }

    let big_id_enabled = if (7..14).contains(&version) {
        r.read_i32()? != 0
    } else {
        false
    };

    let object_count = r.read_i32()? as usize;
    let mut objects = Vec::with_capacity(object_count);
    let mut path_id_index = HashMap::with_capacity(object_count);

    for i in 0..object_count {
        if version >= 14 {
            r.align(4);
        }
        let path_id = if version >= 14 || big_id_enabled {
            r.read_i64()?
        } else {
            r.read_i32()? as i64
        };
        let table_byte_start_offset = r.pos;
        let byte_start = if version >= 22 {
            r.read_i64()? as usize
        } else {
            r.read_u32()? as usize
        };
        let byte_size = r.read_u32()? as usize;
        let type_id_raw = r.read_i32()?;

        let (type_id, class_id) = if version < 16 {
            let cid = r.read_u16()? as i32;
            let idx = types
                .iter()
                .position(|t| t.class_id == cid)
                .unwrap_or(0);
            (idx, cid)
        } else {
            let idx = type_id_raw as usize;
            let cid = types.get(idx).map(|t| t.class_id).unwrap_or(type_id_raw);
            (idx, cid)
        };

        if version <= 10 {
            let _is_destroyed = r.read_u16()?;
        }
        if (11..=16).contains(&version) {
            let _script_type_index = r.read_i16()?;
        }
        if version == 15 || version == 16 {
            let _stripped = r.read_u8()?;
        }

        path_id_index.insert(path_id, i);
        objects.push(ObjectInfo {
            path_id,
            byte_start,
            byte_size,
            type_id,
            class_id,
            table_byte_start_offset,
        });
    }

    Ok(SerializedFile {
        name,
        version,
        big_endian,
        unity_version,
        target_platform,
        enable_type_tree,
        data_offset,
        types,
        objects,
        raw_data: data,
        path_id_index,
    })
}

fn read_serialized_type(
    r: &mut EndianReader,
    version: u32,
    enable_type_tree: bool,
    is_ref_type: bool,
) -> Result<SerializedType> {
    let class_id = r.read_i32()?;
    let is_stripped = if version >= 16 { r.read_u8()? != 0 } else { false };
    let script_type_index = if version >= 17 { r.read_i16()? } else { -1 };

    if version >= 13 {
        let has_script_hash = (is_ref_type && script_type_index >= 0)
            || (version < 16 && class_id < 0)
            || (version >= 16 && class_id == 114);
        if has_script_hash {
            let _script_id = r.read_bytes(16)?;
        }
        let _old_type_hash = r.read_bytes(16)?;
    }

    let mut nodes = Vec::new();
    if enable_type_tree {
        if version >= 12 || version == 10 {
            let node_count = r.read_i32()? as usize;
            let string_buf_size = r.read_i32()? as usize;
            let mut raw = Vec::with_capacity(node_count);
            for _ in 0..node_count {
                let ver = r.read_u16()?;
                let level = r.read_u8()?;
                let type_flags = r.read_u8()?;
                let type_str_off = r.read_u32()?;
                let name_str_off = r.read_u32()?;
                let byte_size = r.read_i32()?;
                let index = r.read_i32()?;
                let meta_flag = r.read_u32()?;
                if version >= 19 {
                    let _ref_type_hash = r.read_u64()?;
                }
                raw.push((ver, level, type_flags, type_str_off, name_str_off, byte_size, index, meta_flag));
            }
            let str_buf = r.read_bytes(string_buf_size)?;
            for (ver, level, type_flags, to, no, bsz, idx, mf) in raw {
                nodes.push(TypeTreeNode {
                    version: ver,
                    level,
                    type_flags,
                    type_name: lookup_type_string(str_buf, to),
                    name: lookup_type_string(str_buf, no),
                    byte_size: bsz,
                    index: idx,
                    meta_flag: mf,
                });
            }
            if version >= 21 {
                if is_ref_type {
                    let _class_name = r.read_cstr()?;
                    let _namespace = r.read_cstr()?;
                    let _asm_name = r.read_cstr()?;
                } else {
                    let dep_count = r.read_i32()? as usize;
                    let _deps = r.read_bytes(dep_count * 4)?;
                }
            }
        }
    }

    Ok(SerializedType {
        class_id,
        is_stripped,
        script_type_index,
        nodes,
    })
}

pub fn looks_like_serialized_file(data: &[u8]) -> bool {
    if data.len() < 20 {
        return false;
    }
    let version = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
    (9..=25).contains(&version) && (data[16] == 0 || data[16] == 1)
}

pub struct EndianWriter {
    buf: Vec<u8>,
    big_endian: bool,
}

impl EndianWriter {
    pub fn new(big_endian: bool) -> Self {
        Self {
            buf: Vec::with_capacity(256),
            big_endian,
        }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn align(&mut self, alignment: usize) {
        let rem = self.buf.len() % alignment;
        if rem != 0 {
            self.buf.resize(self.buf.len() + (alignment - rem), 0);
        }
    }

    pub fn write_bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }

    pub fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn write_i8(&mut self, v: i8) {
        self.buf.push(v as u8);
    }

    pub fn write_u16(&mut self, v: u16) {
        let b = if self.big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
        self.buf.extend_from_slice(&b);
    }

    pub fn write_i16(&mut self, v: i16) {
        self.write_u16(v as u16);
    }

    pub fn write_u32(&mut self, v: u32) {
        let b = if self.big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
        self.buf.extend_from_slice(&b);
    }

    pub fn write_i32(&mut self, v: i32) {
        self.write_u32(v as u32);
    }

    pub fn write_u64(&mut self, v: u64) {
        let b = if self.big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
        self.buf.extend_from_slice(&b);
    }

    pub fn write_i64(&mut self, v: i64) {
        self.write_u64(v as u64);
    }

    pub fn write_f32(&mut self, v: f32) {
        self.write_u32(v.to_bits());
    }

    pub fn write_f64(&mut self, v: f64) {
        self.write_u64(v.to_bits());
    }

    pub fn write_aligned_string(&mut self, s: &str) {
        let bytes = s.as_bytes();
        self.write_i32(bytes.len() as i32);
        self.write_bytes(bytes);
        self.align(4);
    }
}

fn write_node(
    nodes: &[TypeTreeNode],
    idx: usize,
    val: &UnityValue,
    w: &mut EndianWriter,
) -> Result<usize> {
    let node = &nodes[idx];
    let end = subtree_end(nodes, idx);
    let align_after = node.needs_align();

    match node.type_name.as_str() {
        "SInt8" => w.write_i8(val.as_i64().unwrap_or(0) as i8),
        "UInt8" | "char" => w.write_u8(val.as_u64().unwrap_or(0) as u8),
        "SInt16" | "short" => w.write_i16(val.as_i64().unwrap_or(0) as i16),
        "UInt16" | "unsigned short" => w.write_u16(val.as_u64().unwrap_or(0) as u16),
        "SInt32" | "int" => w.write_i32(val.as_i64().unwrap_or(0) as i32),
        "UInt32" | "unsigned int" | "Type*" => w.write_u32(val.as_u64().unwrap_or(0) as u32),
        "SInt64" | "long long" => w.write_i64(val.as_i64().unwrap_or(0)),
        "UInt64" | "unsigned long long" | "FileSize" => w.write_u64(val.as_u64().unwrap_or(0)),
        "float" => w.write_f32(val.as_f64().unwrap_or(0.0) as f32),
        "double" => w.write_f64(val.as_f64().unwrap_or(0.0)),
        "bool" => w.write_u8(u8::from(val.as_bool().unwrap_or(false))),
        "string" => {
            if let UnityValue::Bytes(b) = val {
                w.write_i32(b.len() as i32);
                w.write_bytes(b);
                w.align(4);
            } else {
                w.write_aligned_string(val.as_str().unwrap_or(""));
            }
        }
        "TypelessData" => {
            let bytes = val.as_bytes().unwrap_or(&[]);
            w.write_i32(bytes.len() as i32);
            w.write_bytes(bytes);
        }
        _ => {
            let is_array_node = node.type_name == "Array" || (node.type_flags & 1) != 0;
            if is_array_node {
                write_array_node(nodes, idx, end, val, w)?;
            } else if idx + 1 < end
                && (nodes[idx + 1].type_name == "Array" || (nodes[idx + 1].type_flags & 1) != 0)
                && subtree_end(nodes, idx + 1) == end
            {
                let arr_align = nodes[idx + 1].needs_align();
                write_array_node(nodes, idx + 1, end, val, w)?;
                if arr_align {
                    w.align(4);
                }
            } else {
                let mut child_idx = idx + 1;
                while child_idx < end {
                    let field_name = &nodes[child_idx].name;
                    let child_val = val
                        .get(field_name)
                        .ok_or_else(|| anyhow!("Missing field {:?} when serializing {}", field_name, node.type_name))?;
                    child_idx = write_node(nodes, child_idx, child_val, w)?;
                }
            }
        }
    }

    if align_after {
        w.align(4);
    }
    Ok(end)
}

fn write_array_node(
    nodes: &[TypeTreeNode],
    idx: usize,
    end: usize,
    val: &UnityValue,
    w: &mut EndianWriter,
) -> Result<()> {
    if idx + 2 >= end {
        w.write_i32(0);
        return Ok(());
    }
    let elem_idx = idx + 2;
    let elem_node = &nodes[elem_idx];
    let elem_align = elem_node.needs_align();

    if !elem_align {
        match elem_node.type_name.as_str() {
            "UInt8" | "SInt8" | "char" => {
                let bytes = val.as_bytes().unwrap_or(&[]);
                w.write_i32(bytes.len() as i32);
                w.write_bytes(bytes);
                return Ok(());
            }
            "float" => {
                if let Some(sl) = val.as_f32_slice() {
                    w.write_i32(sl.len() as i32);
                    for &f in sl {
                        w.write_f32(f);
                    }
                    return Ok(());
                }
            }
            "SInt32" | "int" => {
                if let Some(sl) = val.as_i32_slice() {
                    w.write_i32(sl.len() as i32);
                    for &n in sl {
                        w.write_i32(n);
                    }
                    return Ok(());
                }
            }
            "UInt32" | "unsigned int" => {
                if let Some(sl) = val.as_u32_slice() {
                    w.write_i32(sl.len() as i32);
                    for &n in sl {
                        w.write_u32(n);
                    }
                    return Ok(());
                }
            }
            _ => {}
        }
    }

    let items = val.as_array().unwrap_or(&[]);
    w.write_i32(items.len() as i32);
    for item in items {
        write_node(nodes, elem_idx, item, w)?;
    }
    Ok(())
}
