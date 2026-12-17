#![allow(dead_code)]
use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;
use std::path::Path;

use crate::unity::serialized::UnityValue;

#[derive(Debug, Clone)]
pub struct DecodedUnityTexture {
    pub path_id: i64,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub format_id: i32,
    pub format_name: &'static str,
    pub mip_count: i32,
    /// Top-to-bottom tightly packed RGBA8 pixels (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

pub fn unity_texture_format_name(fmt: i32) -> &'static str {
    match fmt {
        1 => "Alpha8",
        2 => "ARGB4444",
        3 => "RGB24",
        4 => "RGBA32",
        5 => "ARGB32",
        7 => "RGB565",
        9 => "R16",
        10 => "DXT1 (BC1)",
        12 => "DXT5 (BC3)",
        13 => "RGBA4444",
        14 => "BGRA32",
        15 => "RHalf",
        16 => "RGHalf",
        17 => "RGBAHalf",
        18 => "RFloat",
        19 => "RGFloat",
        20 => "RGBAFloat",
        22 => "RGB9e5Float",
        24 => "BC6H",
        25 => "BC7",
        26 => "BC4",
        27 => "BC5",
        28 => "DXT1Crunched",
        29 => "DXT5Crunched",
        30 => "PVRTC_RGB2",
        31 => "PVRTC_RGBA2",
        32 => "PVRTC_RGB4",
        33 => "PVRTC_RGBA4",
        34 => "ETC_RGB4",
        35 => "ATC_RGB4",
        36 => "ATC_RGBA8",
        41 => "EAC_R",
        42 => "EAC_R_SIGNED",
        43 => "EAC_RG",
        44 => "EAC_RG_SIGNED",
        45 => "ETC2_RGB",
        46 => "ETC2_RGBA1",
        47 => "ETC2_RGBA8",
        48 => "ASTC_4x4",
        49 => "ASTC_5x5",
        50 => "ASTC_6x6",
        51 => "ASTC_8x8",
        52 => "ASTC_10x10",
        53 => "ASTC_12x12",
        54 => "ASTC_RGBA_4x4",
        55 => "ASTC_RGBA_5x5",
        56 => "ASTC_RGBA_6x6",
        57 => "ASTC_RGBA_8x8",
        58 => "ASTC_RGBA_10x10",
        59 => "ASTC_RGBA_12x12",
        60 => "ETC_RGB4_3DS",
        61 => "ETC_RGBA8_3DS",
        62 => "RG16",
        63 => "R8",
        64 => "ETC_RGB4Crunched",
        65 => "ETC2_RGBA8Crunched",
        66 => "ASTC_HDR_4x4",
        67 => "ASTC_HDR_5x5",
        68 => "ASTC_HDR_6x6",
        69 => "ASTC_HDR_8x8",
        70 => "ASTC_HDR_10x10",
        71 => "ASTC_HDR_12x12",
        72 => "RG32",
        73 => "RGB48",
        74 => "RGBA64",
        _ => "Unknown",
    }
}

pub fn decode_unity_texture2d(
    path_id: i64,
    val: &UnityValue,
    resources: &HashMap<String, Vec<u8>>,
    source_dir: Option<&Path>,
) -> Result<DecodedUnityTexture> {
    let name = val
        .get_str("m_Name")
        .unwrap_or("Texture2D")
        .to_string();
    let width = val.get_i64("m_Width").unwrap_or(0) as u32;
    let height = val.get_i64("m_Height").unwrap_or(0) as u32;
    let format_id = val.get_i64("m_TextureFormat").unwrap_or(0) as i32;
    let mip_count = val.get_i64("m_MipCount").unwrap_or(1) as i32;

    if width == 0 || height == 0 {
        bail!("Texture2D {:?} has zero dimensions {}x{}", name, width, height);
    }

    // Locate raw image bytes: inline `image data` or `m_StreamData`
    let raw_owned: Vec<u8>;
    let raw_slice: &[u8] = if let Some(inline) = val.get_bytes("image data") {
        if !inline.is_empty() {
            inline
        } else {
            raw_owned = load_stream_data(val, resources, source_dir)?;
            &raw_owned
        }
    } else {
        raw_owned = load_stream_data(val, resources, source_dir)?;
        &raw_owned
    };

    if raw_slice.is_empty() {
        bail!("Texture2D {:?} has empty image data", name);
    }

    let rgba_bottom_up = decode_texture_bytes(raw_slice, width as usize, height as usize, format_id)?;
    let rgba = flip_vertical_rgba(&rgba_bottom_up, width as usize, height as usize);

    Ok(DecodedUnityTexture {
        path_id,
        name,
        width,
        height,
        format_id,
        format_name: unity_texture_format_name(format_id),
        mip_count,
        rgba,
    })
}

fn load_stream_data(
    val: &UnityValue,
    resources: &HashMap<String, Vec<u8>>,
    source_dir: Option<&Path>,
) -> Result<Vec<u8>> {
    let stream = val
        .get("m_StreamData")
        .ok_or_else(|| anyhow!("Texture2D has neither inline image data nor m_StreamData"))?;
    let offset = stream.get_u64("offset").unwrap_or(0) as usize;
    let size = stream.get_u64("size").unwrap_or(0) as usize;
    let path = stream.get_str("path").unwrap_or("");
    if size == 0 || path.is_empty() {
        bail!("Texture2D m_StreamData is empty (path={:?}, size={})", path, size);
    }

    // Match resource node name (e.g. "archive:/CAB-xxx/CAB-xxx.resS" -> "CAB-xxx.resS")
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
        let end = offset.saturating_add(size);
        if end > buf.len() {
            bail!(
                "StreamData range {}..{} out of bounds for resource {:?} (len={})",
                offset,
                end,
                basename,
                buf.len()
            );
        }
        return Ok(buf[offset..end].to_vec());
    }

    // Fallback: try external sibling file on disk
    if let Some(dir) = source_dir {
        let candidate = dir.join(basename);
        if candidate.is_file() {
            let bytes = std::fs::read(&candidate)?;
            let end = offset.saturating_add(size);
            if end <= bytes.len() {
                return Ok(bytes[offset..end].to_vec());
            }
        }
    }

    bail!("Missing external resource stream {:?} (basename={:?})", path, basename)
}

fn flip_vertical_rgba(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let row_bytes = w * 4;
    let mut dst = vec![0u8; row_bytes * h];
    for y in 0..h {
        let src_row = &src[y * row_bytes..(y + 1) * row_bytes];
        let dst_y = h - 1 - y;
        dst[dst_y * row_bytes..(dst_y + 1) * row_bytes].copy_from_slice(src_row);
    }
    dst
}

fn bgra_u32_to_rgba_bytes(buf: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(buf.len() * 4);
    for &px in buf {
        let [b, g, r, a] = px.to_le_bytes();
        out.push(r);
        out.push(g);
        out.push(b);
        out.push(a);
    }
    out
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
        let e = exp + (127 - 15);
        f32::from_bits((sign << 31) | (e << 23) | (frac << 13))
    }
}

fn f32_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

pub fn decode_texture_bytes(data: &[u8], w: usize, h: usize, fmt: i32) -> Result<Vec<u8>> {
    let px_count = w * h;
    match fmt {
        // Alpha8
        1 => {
            if data.len() < px_count {
                bail!("Alpha8 buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for &a in &data[..px_count] {
                out.extend_from_slice(&[255, 255, 255, a]);
            }
            Ok(out)
        }
        // ARGB4444
        2 => {
            if data.len() < px_count * 2 {
                bail!("ARGB4444 buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for ch in data[..px_count * 2].chunks_exact(2) {
                let v = u16::from_le_bytes([ch[0], ch[1]]);
                let b = ((v & 0xF) * 17) as u8;
                let g = (((v >> 4) & 0xF) * 17) as u8;
                let r = (((v >> 8) & 0xF) * 17) as u8;
                let a = (((v >> 12) & 0xF) * 17) as u8;
                out.extend_from_slice(&[r, g, b, a]);
            }
            Ok(out)
        }
        // RGB24
        3 => {
            if data.len() < px_count * 3 {
                bail!("RGB24 buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for ch in data[..px_count * 3].chunks_exact(3) {
                out.extend_from_slice(&[ch[0], ch[1], ch[2], 255]);
            }
            Ok(out)
        }
        // RGBA32
        4 => {
            if data.len() < px_count * 4 {
                bail!("RGBA32 buffer too small");
            }
            Ok(data[..px_count * 4].to_vec())
        }
        // ARGB32
        5 => {
            if data.len() < px_count * 4 {
                bail!("ARGB32 buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for ch in data[..px_count * 4].chunks_exact(4) {
                out.extend_from_slice(&[ch[1], ch[2], ch[3], ch[0]]);
            }
            Ok(out)
        }
        // RGB565
        7 => {
            if data.len() < px_count * 2 {
                bail!("RGB565 buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for ch in data[..px_count * 2].chunks_exact(2) {
                let v = u16::from_le_bytes([ch[0], ch[1]]);
                let r = (((v >> 11) & 0x1F) * 255 / 31) as u8;
                let g = (((v >> 5) & 0x3F) * 255 / 63) as u8;
                let b = ((v & 0x1F) * 255 / 31) as u8;
                out.extend_from_slice(&[r, g, b, 255]);
            }
            Ok(out)
        }
        // R16
        9 => {
            if data.len() < px_count * 2 {
                bail!("R16 buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for ch in data[..px_count * 2].chunks_exact(2) {
                let v = ch[1];
                out.extend_from_slice(&[v, v, v, 255]);
            }
            Ok(out)
        }
        // RGBA4444
        13 => {
            if data.len() < px_count * 2 {
                bail!("RGBA4444 buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for ch in data[..px_count * 2].chunks_exact(2) {
                let v = u16::from_le_bytes([ch[0], ch[1]]);
                let a = ((v & 0xF) * 17) as u8;
                let b = (((v >> 4) & 0xF) * 17) as u8;
                let g = (((v >> 8) & 0xF) * 17) as u8;
                let r = (((v >> 12) & 0xF) * 17) as u8;
                out.extend_from_slice(&[r, g, b, a]);
            }
            Ok(out)
        }
        // BGRA32
        14 => {
            if data.len() < px_count * 4 {
                bail!("BGRA32 buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for ch in data[..px_count * 4].chunks_exact(4) {
                out.extend_from_slice(&[ch[2], ch[1], ch[0], ch[3]]);
            }
            Ok(out)
        }
        // RHalf
        15 => {
            if data.len() < px_count * 2 {
                bail!("RHalf buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for ch in data[..px_count * 2].chunks_exact(2) {
                let r = f32_to_u8(f16_to_f32(u16::from_le_bytes([ch[0], ch[1]])));
                out.extend_from_slice(&[r, r, r, 255]);
            }
            Ok(out)
        }
        // RGHalf
        16 => {
            if data.len() < px_count * 4 {
                bail!("RGHalf buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for ch in data[..px_count * 4].chunks_exact(4) {
                let r = f32_to_u8(f16_to_f32(u16::from_le_bytes([ch[0], ch[1]])));
                let g = f32_to_u8(f16_to_f32(u16::from_le_bytes([ch[2], ch[3]])));
                out.extend_from_slice(&[r, g, 0, 255]);
            }
            Ok(out)
        }
        // RGBAHalf
        17 => {
            if data.len() < px_count * 8 {
                bail!("RGBAHalf buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for ch in data[..px_count * 8].chunks_exact(8) {
                let r = f32_to_u8(f16_to_f32(u16::from_le_bytes([ch[0], ch[1]])));
                let g = f32_to_u8(f16_to_f32(u16::from_le_bytes([ch[2], ch[3]])));
                let b = f32_to_u8(f16_to_f32(u16::from_le_bytes([ch[4], ch[5]])));
                let a = f32_to_u8(f16_to_f32(u16::from_le_bytes([ch[6], ch[7]])));
                out.extend_from_slice(&[r, g, b, a]);
            }
            Ok(out)
        }
        // RFloat
        18 => {
            if data.len() < px_count * 4 {
                bail!("RFloat buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for ch in data[..px_count * 4].chunks_exact(4) {
                let r = f32_to_u8(f32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]));
                out.extend_from_slice(&[r, r, r, 255]);
            }
            Ok(out)
        }
        // RGFloat
        19 => {
            if data.len() < px_count * 8 {
                bail!("RGFloat buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for ch in data[..px_count * 8].chunks_exact(8) {
                let r = f32_to_u8(f32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]));
                let g = f32_to_u8(f32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]));
                out.extend_from_slice(&[r, g, 0, 255]);
            }
            Ok(out)
        }
        // RGBAFloat
        20 => {
            if data.len() < px_count * 16 {
                bail!("RGBAFloat buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for ch in data[..px_count * 16].chunks_exact(16) {
                let r = f32_to_u8(f32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]));
                let g = f32_to_u8(f32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]));
                let b = f32_to_u8(f32::from_le_bytes([ch[8], ch[9], ch[10], ch[11]]));
                let a = f32_to_u8(f32::from_le_bytes([ch[12], ch[13], ch[14], ch[15]]));
                out.extend_from_slice(&[r, g, b, a]);
            }
            Ok(out)
        }
        // RG16
        62 => {
            if data.len() < px_count * 2 {
                bail!("RG16 buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for ch in data[..px_count * 2].chunks_exact(2) {
                out.extend_from_slice(&[ch[0], ch[1], 0, 255]);
            }
            Ok(out)
        }
        // R8
        63 => {
            if data.len() < px_count {
                bail!("R8 buffer too small");
            }
            let mut out = Vec::with_capacity(px_count * 4);
            for &r in &data[..px_count] {
                out.extend_from_slice(&[r, r, r, 255]);
            }
            Ok(out)
        }
        // Compressed formats via texture2ddecoder
        _ => {
            let mut buf = vec![0u32; px_count];
            let res: std::result::Result<(), &'static str> = match fmt {
                10 => texture2ddecoder::decode_bc1(data, w, h, &mut buf),
                12 => texture2ddecoder::decode_bc3(data, w, h, &mut buf),
                24 => texture2ddecoder::decode_bc6_unsigned(data, w, h, &mut buf),
                25 => texture2ddecoder::decode_bc7(data, w, h, &mut buf),
                26 => texture2ddecoder::decode_bc4(data, w, h, &mut buf),
                27 => texture2ddecoder::decode_bc5(data, w, h, &mut buf),
                30 | 31 => texture2ddecoder::decode_pvrtc_2bpp(data, w, h, &mut buf),
                32 | 33 => texture2ddecoder::decode_pvrtc_4bpp(data, w, h, &mut buf),
                34 | 60 => texture2ddecoder::decode_etc1(data, w, h, &mut buf),
                35 => texture2ddecoder::decode_atc_rgb4(data, w, h, &mut buf),
                36 => texture2ddecoder::decode_atc_rgba8(data, w, h, &mut buf),
                41 => texture2ddecoder::decode_eacr(data, w, h, &mut buf),
                42 => texture2ddecoder::decode_eacr_signed(data, w, h, &mut buf),
                43 => texture2ddecoder::decode_eacrg(data, w, h, &mut buf),
                44 => texture2ddecoder::decode_eacrg_signed(data, w, h, &mut buf),
                45 => texture2ddecoder::decode_etc2_rgb(data, w, h, &mut buf),
                46 => texture2ddecoder::decode_etc2_rgba1(data, w, h, &mut buf),
                47 | 61 => texture2ddecoder::decode_etc2_rgba8(data, w, h, &mut buf),
                48 | 54 | 66 => texture2ddecoder::decode_astc(data, w, h, 4, 4, &mut buf),
                49 | 55 | 67 => texture2ddecoder::decode_astc(data, w, h, 5, 5, &mut buf),
                50 | 56 | 68 => texture2ddecoder::decode_astc(data, w, h, 6, 6, &mut buf),
                51 | 57 | 69 => texture2ddecoder::decode_astc(data, w, h, 8, 8, &mut buf),
                52 | 58 | 70 => texture2ddecoder::decode_astc(data, w, h, 10, 10, &mut buf),
                53 | 59 | 71 => texture2ddecoder::decode_astc(data, w, h, 12, 12, &mut buf),
                28 | 29 | 64 | 65 => texture2ddecoder::decode_unity_crunch(data, w, h, &mut buf)
                    .or_else(|_| texture2ddecoder::decode_crunch(data, w, h, &mut buf)),
                _ => {
                    bail!(
                        "Unsupported Unity TextureFormat {} ({})",
                        fmt,
                        unity_texture_format_name(fmt)
                    );
                }
            };
            res.map_err(|e| {
                anyhow!(
                    "Failed decoding TextureFormat {} ({}): {}",
                    fmt,
                    unity_texture_format_name(fmt),
                    e
                )
            })?;
            Ok(bgra_u32_to_rgba_bytes(&buf))
        }
    }
}
