#![allow(dead_code)]
use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;
use std::path::Path;

use crate::unity::serialized::UnityValue;

#[derive(Debug, Clone)]
pub struct DecodedUnityMesh {
    pub path_id: i64,
    pub name: String,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    pub submesh_count: usize,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
}

impl DecodedUnityMesh {
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    pub fn to_obj_string(&self) -> String {
        use std::fmt::Write;
        let mut s = String::new();
        let _ = writeln!(s, "# Exported by mod-previewer");
        let _ = writeln!(s, "o {}", self.name);
        for p in &self.positions {
            let _ = writeln!(s, "v {} {} {}", p[0], p[1], p[2]);
        }
        for uv in &self.uvs {
            let _ = writeln!(s, "vt {} {}", uv[0], uv[1]);
        }
        for n in &self.normals {
            let _ = writeln!(s, "vn {} {} {}", n[0], n[1], n[2]);
        }
        let has_uv = self.uvs.len() == self.positions.len();
        let has_n = self.normals.len() == self.positions.len();
        for tri in self.indices.chunks_exact(3) {
            let a = tri[0] + 1;
            let b = tri[1] + 1;
            let c = tri[2] + 1;
            match (has_uv, has_n) {
                (true, true) => {
                    let _ = writeln!(s, "f {a}/{a}/{a} {b}/{b}/{b} {c}/{c}/{c}");
                }
                (true, false) => {
                    let _ = writeln!(s, "f {a}/{a} {b}/{b} {c}/{c}");
                }
                (false, true) => {
                    let _ = writeln!(s, "f {a}//{a} {b}//{b} {c}//{c}");
                }
                (false, false) => {
                    let _ = writeln!(s, "f {a} {b} {c}");
                }
            }
        }
        s
    }
}

#[derive(Debug, Clone, Copy)]
struct ChannelInfo {
    stream: usize,
    offset: usize,
    format: u8,
    dimension: usize,
}

fn format_component_size(format: u8) -> usize {
    match format {
        0 => 4, // Float32
        1 => 2, // Float16
        2 => 1, // UNorm8
        3 => 1, // SNorm8
        4 => 2, // UNorm16
        5 => 2, // SNorm16
        6 => 1, // UInt8
        7 => 1, // SInt8
        8 => 2, // UInt16
        9 => 2, // SInt16
        10 => 4, // UInt32
        11 => 4, // SInt32
        _ => 4,
    }
}

fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) & 1) as u32;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let frac = (bits & 0x3FF) as u32;
    if exp == 0 {
        if frac == 0 {
            f32::from_bits(sign << 31)
        } else {
            let mut m = frac;
            let mut e = 127 - 14;
            while (m & 0x400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x3FF;
            f32::from_bits((sign << 31) | (e << 23) | (m << 13))
        }
    } else if exp == 31 {
        f32::from_bits((sign << 31) | (0xFF << 23) | (frac << 13))
    } else {
        f32::from_bits((sign << 31) | ((exp + 112) << 23) | (frac << 13))
    }
}

fn read_component_f32(buf: &[u8], off: usize, fmt: u8) -> f32 {
    match fmt {
        0 => {
            if off + 4 <= buf.len() {
                f32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
            } else {
                0.0
            }
        }
        1 => {
            if off + 2 <= buf.len() {
                f16_to_f32(u16::from_le_bytes([buf[off], buf[off + 1]]))
            } else {
                0.0
            }
        }
        2 => buf.get(off).copied().unwrap_or(0) as f32 / 255.0,
        3 => (buf.get(off).copied().unwrap_or(0) as i8) as f32 / 127.0,
        4 => {
            if off + 2 <= buf.len() {
                u16::from_le_bytes([buf[off], buf[off + 1]]) as f32 / 65535.0
            } else {
                0.0
            }
        }
        5 => {
            if off + 2 <= buf.len() {
                i16::from_le_bytes([buf[off], buf[off + 1]]) as f32 / 32767.0
            } else {
                0.0
            }
        }
        _ => 0.0,
    }
}

pub fn decode_unity_mesh(
    path_id: i64,
    val: &UnityValue,
    resources: &HashMap<String, Vec<u8>>,
    source_dir: Option<&Path>,
) -> Result<DecodedUnityMesh> {
    let name = val.get_str("m_Name").unwrap_or("Mesh").to_string();
    let index_format = val.get_i64("m_IndexFormat").unwrap_or(0); // 0 = UInt16, 1 = UInt32

    let vdata = val
        .get("m_VertexData")
        .ok_or_else(|| anyhow!("Mesh {:?} missing m_VertexData", name))?;
    let vertex_count = vdata.get_u64("m_VertexCount").unwrap_or(0) as usize;
    if vertex_count == 0 {
        bail!("Mesh {:?} has 0 vertices", name);
    }

    let raw_vertex_bytes: Vec<u8> = if let Some(inline) = vdata.get_bytes("m_DataSize") {
        if !inline.is_empty() {
            inline.to_vec()
        } else {
            load_mesh_stream(val, resources, source_dir)?
        }
    } else {
        load_mesh_stream(val, resources, source_dir)?
    };

    if raw_vertex_bytes.is_empty() {
        bail!("Mesh {:?} has empty vertex buffer", name);
    }

    let mut channels = Vec::new();
    if let Some(ch_arr) = vdata.get("m_Channels").and_then(|c| c.as_array()) {
        for ch in ch_arr {
            channels.push(ChannelInfo {
                stream: ch.get_u64("stream").unwrap_or(0) as usize,
                offset: ch.get_u64("offset").unwrap_or(0) as usize,
                format: ch.get_u64("format").unwrap_or(0) as u8,
                dimension: (ch.get_u64("dimension").unwrap_or(0) & 0x0F) as usize,
            });
        }
    }

    // Compute per-stream stride & byte offsets
    let max_stream = channels
        .iter()
        .filter(|c| c.dimension > 0)
        .map(|c| c.stream)
        .max()
        .unwrap_or(0);
    let mut stream_strides = vec![0usize; max_stream + 1];
    for ch in &channels {
        if ch.dimension > 0 {
            let end = ch.offset + ch.dimension * format_component_size(ch.format);
            if end > stream_strides[ch.stream] {
                stream_strides[ch.stream] = end;
            }
        }
    }
    let mut stream_offsets = vec![0usize; max_stream + 1];
    let mut running = 0usize;
    for s in 0..=max_stream {
        // Align each stream start to 16 bytes (Unity vertex stream alignment)
        if s > 0 && running % 16 != 0 {
            running += 16 - (running % 16);
        }
        stream_offsets[s] = running;
        running += stream_strides[s] * vertex_count;
    }

    // Channel 0 = Position, Channel 1 = Normal, Channel 4 = UV0 (Unity 2018+) or Channel 3 (older)
    let pos_ch = channels.first().copied().filter(|c| c.dimension >= 3);
    let norm_ch = channels.get(1).copied().filter(|c| c.dimension >= 3);
    let uv_ch = channels
        .get(4)
        .copied()
        .filter(|c| c.dimension >= 2)
        .or_else(|| channels.get(3).copied().filter(|c| c.dimension >= 2));

    let Some(pos_ch) = pos_ch else {
        bail!("Mesh {:?} has no position vertex channel", name);
    };

    let mut positions = Vec::with_capacity(vertex_count);
    let mut bounds_min = [f32::INFINITY; 3];
    let mut bounds_max = [f32::NEG_INFINITY; 3];

    let pos_stride = stream_strides[pos_ch.stream];
    let pos_base = stream_offsets[pos_ch.stream];
    let pos_comp_sz = format_component_size(pos_ch.format);
    for v in 0..vertex_count {
        let base = pos_base + v * pos_stride + pos_ch.offset;
        let x = read_component_f32(&raw_vertex_bytes, base, pos_ch.format);
        let y = read_component_f32(&raw_vertex_bytes, base + pos_comp_sz, pos_ch.format);
        let z = read_component_f32(&raw_vertex_bytes, base + pos_comp_sz * 2, pos_ch.format);
        for i in 0..3 {
            let val = [x, y, z][i];
            if val.is_finite() {
                bounds_min[i] = bounds_min[i].min(val);
                bounds_max[i] = bounds_max[i].max(val);
            }
        }
        positions.push([x, y, z]);
    }

    let mut normals = Vec::with_capacity(vertex_count);
    if let Some(nc) = norm_ch {
        let stride = stream_strides[nc.stream];
        let base_s = stream_offsets[nc.stream];
        let csz = format_component_size(nc.format);
        for v in 0..vertex_count {
            let base = base_s + v * stride + nc.offset;
            let nx = read_component_f32(&raw_vertex_bytes, base, nc.format);
            let ny = read_component_f32(&raw_vertex_bytes, base + csz, nc.format);
            let nz = read_component_f32(&raw_vertex_bytes, base + csz * 2, nc.format);
            normals.push([nx, ny, nz]);
        }
    }

    let mut uvs = Vec::with_capacity(vertex_count);
    if let Some(uc) = uv_ch {
        let stride = stream_strides[uc.stream];
        let base_s = stream_offsets[uc.stream];
        let csz = format_component_size(uc.format);
        for v in 0..vertex_count {
            let base = base_s + v * stride + uc.offset;
            let u = read_component_f32(&raw_vertex_bytes, base, uc.format);
            let tv = read_component_f32(&raw_vertex_bytes, base + csz, uc.format);
            uvs.push([u, tv]);
        }
    }

    // Parse IndexBuffer
    let idx_bytes = val.get_bytes("m_IndexBuffer").unwrap_or(&[]);
    let mut indices = Vec::new();
    if index_format == 1 {
        for ch in idx_bytes.chunks_exact(4) {
            indices.push(u32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]));
        }
    } else {
        for ch in idx_bytes.chunks_exact(2) {
            indices.push(u16::from_le_bytes([ch[0], ch[1]]) as u32);
        }
    }

    // Generate smooth normals if missing
    if normals.len() != positions.len() {
        normals = vec![[0.0, 0.0, 0.0]; positions.len()];
        for tri in indices.chunks_exact(3) {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if i0 < positions.len() && i1 < positions.len() && i2 < positions.len() {
                let p0 = positions[i0];
                let p1 = positions[i1];
                let p2 = positions[i2];
                let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
                let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
                let n = [
                    e1[1] * e2[2] - e1[2] * e2[1],
                    e1[2] * e2[0] - e1[0] * e2[2],
                    e1[0] * e2[1] - e1[1] * e2[0],
                ];
                for &idx in &[i0, i1, i2] {
                    normals[idx][0] += n[0];
                    normals[idx][1] += n[1];
                    normals[idx][2] += n[2];
                }
            }
        }
        for n in &mut normals {
            let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if l > 1e-6 {
                n[0] /= l;
                n[1] /= l;
                n[2] /= l;
            } else {
                *n = [0.0, 1.0, 0.0];
            }
        }
    }

    let submesh_count = val
        .get("m_SubMeshes")
        .and_then(|s| s.as_array())
        .map(|a| a.len())
        .unwrap_or(1);

    Ok(DecodedUnityMesh {
        path_id,
        name,
        positions,
        normals,
        uvs,
        indices,
        submesh_count,
        bounds_min,
        bounds_max,
    })
}

fn load_mesh_stream(
    val: &UnityValue,
    resources: &HashMap<String, Vec<u8>>,
    source_dir: Option<&Path>,
) -> Result<Vec<u8>> {
    let Some(stream) = val.get("m_StreamData") else {
        return Ok(Vec::new());
    };
    let offset = stream.get_u64("offset").unwrap_or(0) as usize;
    let size = stream.get_u64("size").unwrap_or(0) as usize;
    let path = stream.get_str("path").unwrap_or("");
    if size == 0 || path.is_empty() {
        return Ok(Vec::new());
    }
    let basename = path.rsplit('/').next().unwrap_or(path);
    if let Some(buf) = resources
        .get(path)
        .or_else(|| resources.get(basename))
        .or_else(|| {
            resources
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(basename) || k.ends_with(basename))
                .map(|(_, v)| v)
        })
    {
        if offset + size <= buf.len() {
            return Ok(buf[offset..offset + size].to_vec());
        }
    }
    if let Some(dir) = source_dir {
        let p = dir.join(basename);
        if p.is_file() {
            let bytes = std::fs::read(p)?;
            if offset + size <= bytes.len() {
                return Ok(bytes[offset..offset + size].to_vec());
            }
        }
    }
    Ok(Vec::new())
}
