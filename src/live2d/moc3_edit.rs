use anyhow::{anyhow, bail, Result};
use mocari::moc3::{
    Endianness, Moc3ArtMeshKeyforms, Moc3ArtMeshes, Moc3CountInfo, Moc3DrawOrderGroups, Moc3Header,
    Moc3Ids, Moc3OffscreenInfo, Moc3Parts, Moc3SectionOffsets,
};
use std::collections::HashMap;

const OFFSET_TABLE_START: usize = 0x40;
const STR64_SIZE: usize = 64;

// Part slots
const PART_RUNTIME_SPACE_SLOT: usize = 2;
const PART_IDS_SLOT: usize = 3;
const PART_KEYFORM_BINDING_BAND_INDICES_SLOT: usize = 4;
const PART_KEYFORM_BEGIN_INDICES_SLOT: usize = 5;
const PART_KEYFORM_COUNTS_SLOT: usize = 6;
const PART_IS_VISIBLE_SLOT: usize = 7;
const PART_IS_ENABLED_SLOT: usize = 8;
const PART_PARENT_PART_INDICES_SLOT: usize = 9;
const PART_OFFSCREEN_INDICES_SLOT: usize = 149;

// ArtMesh slots
const ART_MESH_RUNTIME_SLOTS: [usize; 4] = [29, 30, 31, 32];
const ART_MESH_IDS_SLOT: usize = 33;
const ART_MESH_KEYFORM_BINDING_BAND_INDICES_SLOT: usize = 34;
const ART_MESH_KEYFORM_BEGIN_INDICES_SLOT: usize = 35;
const ART_MESH_KEYFORM_COUNTS_SLOT: usize = 36;
const ART_MESH_IS_VISIBLE_SLOT: usize = 37;
const ART_MESH_IS_ENABLED_SLOT: usize = 38;
const DRAWABLE_PARENT_PART_INDICES_SLOT: usize = 39;
const ART_MESH_PARENT_DEFORMER_INDICES_SLOT: usize = 40;
const TEXTURE_INDICES_SLOT: usize = 41;
const DRAWABLE_FLAGS_SLOT: usize = 42;
const VERTEX_COUNTS_SLOT: usize = 43;
const UV_BEGIN_INDICES_SLOT: usize = 44;
const POSITION_INDEX_BEGIN_INDICES_SLOT: usize = 45;
const POSITION_INDEX_COUNTS_SLOT: usize = 46;
const MASK_BEGIN_INDICES_SLOT: usize = 47;
const MASK_COUNTS_SLOT: usize = 48;
const ART_MESH_KEYFORM_COLOR_BEGIN_INDICES_SLOT: usize = 107;

// Parameter slots
const PARAMETER_DEFAULT_VALUES_SLOT: usize = 53;

// ArtMesh keyform & geometry slots
const ART_MESH_KEYFORM_OPACITIES_SLOT: usize = 68;
const ART_MESH_KEYFORM_DRAW_ORDERS_SLOT: usize = 69;
const KEYFORM_POSITION_BEGIN_INDICES_SLOT: usize = 70;
const KEYFORM_POSITION_XYS_SLOT: usize = 71;
const UV_XYS_SLOT: usize = 78;
const POSITION_INDICES_SLOT: usize = 79;

// DrawOrderGroup slots
const GROUP_OBJECT_BEGIN_INDICES_SLOT: usize = 81;
const GROUP_OBJECT_COUNTS_SLOT: usize = 82;
const GROUP_SUBTREE_COUNTS_SLOT: usize = 83;
const GROUP_MAX_DRAW_ORDERS_SLOT: usize = 84;
const GROUP_BASE_DRAW_ORDERS_SLOT: usize = 85;
const OBJECT_TYPES_SLOT: usize = 86;
const OBJECT_INDICES_SLOT: usize = 87;
const OBJECT_SELF_GROUP_IDX_SLOT: usize = 88;

// CountInfo word indices
const COUNT_PARTS: usize = 0;
const COUNT_ART_MESHES: usize = 4;
const COUNT_ART_MESH_KEYFORMS: usize = 9;
const COUNT_KEYFORM_POSITIONS: usize = 10;
const COUNT_UVS: usize = 15;
const COUNT_POSITION_INDICES: usize = 16;
const COUNT_DRAW_ORDER_GROUP_OBJECTS: usize = 19;

#[derive(Debug, Clone, Copy)]
pub struct UvAffineTransform {
    pub scale_u: f32,
    pub offset_u: f32,
    pub scale_v: f32,
    pub offset_v: f32,
}

impl UvAffineTransform {
    pub fn apply(&self, u: f32, v: f32) -> (f32, f32) {
        (u * self.scale_u + self.offset_u, v * self.scale_v + self.offset_v)
    }
}

#[derive(Debug, Clone)]
pub struct NewArtMeshSpec {
    pub id: String,
    pub parent_part_idx: Option<usize>,
    pub texture_index: i32,
    /// `[min_x, min_y, max_x, max_y]` in model world coordinates
    pub world_rect: [f32; 4],
    /// `[u0, v0, u1, v1]` in top-to-bottom normalized texture UV
    pub uv_rect: [f32; 4],
    pub draw_order: f32,
    pub opacity: f32,
    pub blend_flags: u8,
}

#[derive(Debug, Clone, Default)]
pub struct ArtMeshEdit {
    pub new_id: Option<String>,
    pub parent_part_idx: Option<Option<usize>>,
    pub texture_index: Option<i32>,
    pub blend_mode: Option<u8>, // 0 = normal, 1 = additive, 2 = multiply
    pub opacity_set: Option<f32>,
    pub draw_order_set: Option<f32>,
    pub translate_xy: Option<[f32; 2]>,
    pub scale_xy: Option<[f32; 2]>,
    pub uv_rect_set: Option<[f32; 4]>,
}

#[inline]
fn read_u32(bytes: &[u8], off: usize, e: Endianness) -> u32 {
    let raw: [u8; 4] = bytes[off..off + 4].try_into().unwrap();
    match e {
        Endianness::Little => u32::from_le_bytes(raw),
        Endianness::Big => u32::from_be_bytes(raw),
    }
}

#[inline]
fn read_i32(bytes: &[u8], off: usize, e: Endianness) -> i32 {
    let raw: [u8; 4] = bytes[off..off + 4].try_into().unwrap();
    match e {
        Endianness::Little => i32::from_le_bytes(raw),
        Endianness::Big => i32::from_be_bytes(raw),
    }
}

#[inline]
fn read_f32(bytes: &[u8], off: usize, e: Endianness) -> f32 {
    let raw: [u8; 4] = bytes[off..off + 4].try_into().unwrap();
    match e {
        Endianness::Little => f32::from_le_bytes(raw),
        Endianness::Big => f32::from_be_bytes(raw),
    }
}

#[inline]
fn write_u32(bytes: &mut [u8], off: usize, val: u32, e: Endianness) {
    let raw = match e {
        Endianness::Little => val.to_le_bytes(),
        Endianness::Big => val.to_be_bytes(),
    };
    bytes[off..off + 4].copy_from_slice(&raw);
}

#[inline]
fn write_i32(bytes: &mut [u8], off: usize, val: i32, e: Endianness) {
    let raw = match e {
        Endianness::Little => val.to_le_bytes(),
        Endianness::Big => val.to_be_bytes(),
    };
    bytes[off..off + 4].copy_from_slice(&raw);
}

#[inline]
fn write_i16(bytes: &mut [u8], off: usize, val: i16, e: Endianness) {
    let raw = match e {
        Endianness::Little => val.to_le_bytes(),
        Endianness::Big => val.to_be_bytes(),
    };
    bytes[off..off + 2].copy_from_slice(&raw);
}

#[inline]
fn write_f32(bytes: &mut [u8], off: usize, val: f32, e: Endianness) {
    let raw = match e {
        Endianness::Little => val.to_le_bytes(),
        Endianness::Big => val.to_be_bytes(),
    };
    bytes[off..off + 4].copy_from_slice(&raw);
}

fn encode_str64(s: &str) -> [u8; STR64_SIZE] {
    let mut buf = [0u8; STR64_SIZE];
    let bytes = s.as_bytes();
    let n = bytes.len().min(STR64_SIZE - 1);
    buf[..n].copy_from_slice(&bytes[..n]);
    buf
}

fn align_vec_64(bytes: &mut Vec<u8>) {
    let rem = bytes.len() % 64;
    if rem != 0 {
        bytes.resize(bytes.len() + (64 - rem), 0);
    }
}

fn set_section_offset(bytes: &mut [u8], slot: usize, new_off: u32, e: Endianness) {
    write_u32(bytes, OFFSET_TABLE_START + slot * 4, new_off, e);
}

fn set_count_word(bytes: &mut [u8], count_off: usize, word_idx: usize, val: u32, e: Endianness) {
    write_u32(bytes, count_off + word_idx * 4, val, e);
}

/// Relocate a section to the 64-byte-aligned end of `bytes`, copying `old_byte_len` bytes
/// from its old offset, appending `extra`, and updating its offset table slot.
/// Does nothing if the slot offset is currently 0 (optional/absent section).
fn relocate_and_append_section(
    bytes: &mut Vec<u8>,
    slot: usize,
    old_byte_len: usize,
    extra: &[u8],
    e: Endianness,
) -> Result<bool> {
    let old_off = read_u32(bytes, OFFSET_TABLE_START + slot * 4, e) as usize;
    if old_off == 0 {
        return Ok(false);
    }
    if old_off + old_byte_len > bytes.len() {
        bail!(
            "moc3 section slot {} range {}..{} out of bounds ({})",
            slot,
            old_off,
            old_off + old_byte_len,
            bytes.len()
        );
    }
    let old_data = bytes[old_off..old_off + old_byte_len].to_vec();
    align_vec_64(bytes);
    let new_off = u32::try_from(bytes.len()).map_err(|_| anyhow!("moc3 exceeds 4GB"))?;
    bytes.extend_from_slice(&old_data);
    bytes.extend_from_slice(extra);
    align_vec_64(bytes);
    set_section_offset(bytes, slot, new_off, e);
    Ok(true)
}

/// Permanently bake part opacity overrides (especially hidden parts `0.0`) directly into `.moc3`
/// by scaling/zeroing all keyform opacities of drawables owned by each overridden part (and its descendants).
/// Because Live2D multiplies `drawable_opacity * part_opacity`, zeroing drawable keyform opacities
/// ensures hidden parts stay hidden even when Unity AnimationClips animate `CubismPart.Opacity = 1.0`.
pub fn patch_moc3_part_opacities(
    moc: &mut [u8],
    part_opacities: &HashMap<usize, f32>,
) -> Result<usize> {
    if part_opacities.is_empty() {
        return Ok(0);
    }
    let header = Moc3Header::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let offsets = Moc3SectionOffsets::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let counts = Moc3CountInfo::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let parts = Moc3Parts::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let offscreen = Moc3OffscreenInfo::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let e = header.endianness();

    let part_count = counts.parts() as usize;
    let mesh_count = counts.art_meshes() as usize;

    // Build effective multiplier per part (propagating parent overrides down to descendants)
    let mut effective_mult: HashMap<usize, f32> = HashMap::new();
    for (&pidx, &op) in part_opacities {
        if pidx >= part_count {
            continue;
        }
        let op = op.clamp(0.0, 1.0);
        // Gather pidx + descendants
        let mut stack = vec![pidx];
        let mut idx = 0;
        while idx < stack.len() {
            let cur = stack[idx];
            idx += 1;
            let entry = effective_mult.entry(cur).or_insert(1.0);
            *entry = (*entry).min(op);
            for child in 0..part_count {
                if parts.parent_part_index(child) == Some(cur as i32) && !stack.contains(&child) {
                    stack.push(child);
                }
            }
        }
    }

    // Also update Slot 7 (PART_IS_VISIBLE) if present for hidden parts
    if let Some(vis_off) = offsets.section_offset(PART_IS_VISIBLE_SLOT).filter(|&o| o != 0) {
        let vis_off = vis_off as usize;
        for (&pidx, &mult) in &effective_mult {
            if mult <= 0.001 && vis_off + (pidx + 1) * 4 <= moc.len() {
                write_i32(moc, vis_off + pidx * 4, 0, e);
            }
        }
    }

    let kf_begin_off = offsets
        .section_offset(ART_MESH_KEYFORM_BEGIN_INDICES_SLOT)
        .ok_or_else(|| anyhow!("Missing keyform begin slot"))? as usize;
    let kf_count_off = offsets
        .section_offset(ART_MESH_KEYFORM_COUNTS_SLOT)
        .ok_or_else(|| anyhow!("Missing keyform count slot"))? as usize;
    let kf_op_off = offsets
        .section_offset(ART_MESH_KEYFORM_OPACITIES_SLOT)
        .ok_or_else(|| anyhow!("Missing keyform opacity slot"))? as usize;
    let total_kfs = counts.art_mesh_keyforms() as usize;

    let mut modified_meshes = 0usize;
    for didx in 0..mesh_count {
        let Some(p) = offscreen
            .drawable_parent_part_index(didx)
            .and_then(|v| usize::try_from(v).ok())
        else {
            continue;
        };
        let Some(&mult) = effective_mult.get(&p) else {
            continue;
        };
        let begin = read_i32(moc, kf_begin_off + didx * 4, e).max(0) as usize;
        let cnt = read_i32(moc, kf_count_off + didx * 4, e).max(0) as usize;
        for k in begin..(begin + cnt).min(total_kfs) {
            let off = kf_op_off + k * 4;
            let cur = read_f32(moc, off, e);
            let next = if mult <= 0.001 {
                0.0
            } else {
                (cur * mult).clamp(0.0, 1.0)
            };
            write_f32(moc, off, next, e);
        }
        modified_meshes += 1;
    }

    Ok(modified_meshes)
}

/// Permanently write parameter default values into `.moc3` Slot 53 (`PARAMETER_DEFAULT_VALUES`).
pub fn patch_moc3_parameter_defaults(
    moc: &mut [u8],
    param_defaults: &HashMap<usize, f32>,
) -> Result<usize> {
    if param_defaults.is_empty() {
        return Ok(0);
    }
    let header = Moc3Header::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let offsets = Moc3SectionOffsets::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let counts = Moc3CountInfo::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let e = header.endianness();
    let param_count = counts.parameters() as usize;
    let def_off = offsets
        .section_offset(PARAMETER_DEFAULT_VALUES_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing parameter defaults slot"))? as usize;

    let mut updated = 0usize;
    for (&pidx, &val) in param_defaults {
        if pidx < param_count && def_off + (pidx + 1) * 4 <= moc.len() {
            write_f32(moc, def_off + pidx * 4, val, e);
            updated += 1;
        }
    }
    Ok(updated)
}

/// Rename a Part ID in `.moc3` (Slot 3).
pub fn rename_moc3_part(moc: &mut [u8], part_idx: usize, new_id: &str) -> Result<()> {
    let header = Moc3Header::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let offsets = Moc3SectionOffsets::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let counts = Moc3CountInfo::parse(moc).map_err(|e| anyhow!("{}", e))?;
    if part_idx >= counts.parts() as usize {
        bail!("Part index {} out of range", part_idx);
    }
    let _ = header;
    let base = offsets
        .section_offset(PART_IDS_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing PART_IDS slot"))? as usize;
    let enc = encode_str64(new_id);
    moc[base + part_idx * STR64_SIZE..base + (part_idx + 1) * STR64_SIZE].copy_from_slice(&enc);
    Ok(())
}

/// Change a Part's parent Part in `.moc3` (Slot 9), preventing cycles.
pub fn set_moc3_part_parent(
    moc: &mut [u8],
    part_idx: usize,
    new_parent: Option<usize>,
) -> Result<()> {
    let header = Moc3Header::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let offsets = Moc3SectionOffsets::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let counts = Moc3CountInfo::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let parts = Moc3Parts::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let part_count = counts.parts() as usize;
    if part_idx >= part_count {
        bail!("Part index {} out of range", part_idx);
    }
    if let Some(p) = new_parent {
        if p >= part_count || p == part_idx {
            bail!("Invalid parent part index {}", p);
        }
        // Prevent parent cycle
        let mut cur = Some(p as i32);
        let mut guard = 0usize;
        while let Some(ci) = cur {
            if ci < 0 {
                break;
            }
            if ci as usize == part_idx {
                bail!("不能将部件的父级设为其自身的子部件");
            }
            cur = parts.parent_part_index(ci as usize);
            guard += 1;
            if guard > part_count {
                break;
            }
        }
    }
    let base = offsets
        .section_offset(PART_PARENT_PART_INDICES_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing PART_PARENT_PART_INDICES slot"))? as usize;
    let val = new_parent.map(|p| p as i32).unwrap_or(-1);
    write_i32(moc, base + part_idx * 4, val, header.endianness());
    Ok(())
}

/// Append a brand-new Part to `.moc3` without shifting any existing indices.
pub fn add_moc3_part(
    moc: &mut Vec<u8>,
    new_id: &str,
    parent_idx: Option<usize>,
) -> Result<usize> {
    let header = Moc3Header::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let offsets = Moc3SectionOffsets::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let counts = Moc3CountInfo::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let e = header.endianness();
    let old_parts = counts.parts() as usize;
    let count_off = offsets.count_info_offset() as usize;

    let parent_i32 = parent_idx
        .filter(|&p| p < old_parts)
        .map(|p| p as i32)
        .unwrap_or(-1);

    let to_i32 = |v: i32| match e {
        Endianness::Little => v.to_le_bytes(),
        Endianness::Big => v.to_be_bytes(),
    };

    relocate_and_append_section(moc, PART_RUNTIME_SPACE_SLOT, old_parts * 8, &[0u8; 8], e)?;
    relocate_and_append_section(moc, PART_IDS_SLOT, old_parts * STR64_SIZE, &encode_str64(new_id), e)?;
    relocate_and_append_section(moc, PART_KEYFORM_BINDING_BAND_INDICES_SLOT, old_parts * 4, &to_i32(-1), e)?;
    relocate_and_append_section(moc, PART_KEYFORM_BEGIN_INDICES_SLOT, old_parts * 4, &to_i32(0), e)?;
    relocate_and_append_section(moc, PART_KEYFORM_COUNTS_SLOT, old_parts * 4, &to_i32(0), e)?;
    relocate_and_append_section(moc, PART_IS_VISIBLE_SLOT, old_parts * 4, &to_i32(1), e)?;
    relocate_and_append_section(moc, PART_IS_ENABLED_SLOT, old_parts * 4, &to_i32(1), e)?;
    relocate_and_append_section(moc, PART_PARENT_PART_INDICES_SLOT, old_parts * 4, &to_i32(parent_i32), e)?;
    relocate_and_append_section(moc, PART_OFFSCREEN_INDICES_SLOT, old_parts * 4, &to_i32(-1), e)?;

    set_count_word(moc, count_off, COUNT_PARTS, (old_parts + 1) as u32, e);

    // Verify integrity
    Moc3Parts::parse(moc).map_err(|err| anyhow!("新建部件后 moc3 校验失败: {}", err))?;
    Moc3Ids::parse(moc).map_err(|err| anyhow!("新建部件后 moc3 ID 校验失败: {}", err))?;
    Ok(old_parts)
}

/// Delete a Part by clearing all ArtMeshes owned by it (and descendants) and marking it invisible/disabled.
/// Preserves index stability for Unity `_unmanagedIndex` bindings while freeing UV atlas space.
pub fn delete_moc3_part(moc: &mut [u8], part_idx: usize) -> Result<Vec<usize>> {
    let header = Moc3Header::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let offsets = Moc3SectionOffsets::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let counts = Moc3CountInfo::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let parts = Moc3Parts::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let offscreen = Moc3OffscreenInfo::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let e = header.endianness();
    let part_count = counts.parts() as usize;
    let mesh_count = counts.art_meshes() as usize;
    if part_idx >= part_count {
        bail!("Part index {} out of range", part_idx);
    }

    let mut target_parts = vec![part_idx];
    let mut cursor = 0;
    while cursor < target_parts.len() {
        let cur = target_parts[cursor];
        cursor += 1;
        for child in 0..part_count {
            if parts.parent_part_index(child) == Some(cur as i32) && !target_parts.contains(&child) {
                target_parts.push(child);
            }
        }
    }

    for &p in &target_parts {
        if let Some(off) = offsets.section_offset(PART_IS_VISIBLE_SLOT).filter(|&o| o != 0) {
            write_i32(moc, off as usize + p * 4, 0, e);
        }
        if let Some(off) = offsets.section_offset(PART_IS_ENABLED_SLOT).filter(|&o| o != 0) {
            write_i32(moc, off as usize + p * 4, 0, e);
        }
    }

    let mut deleted_meshes = Vec::new();
    for didx in 0..mesh_count {
        if let Some(p) = offscreen
            .drawable_parent_part_index(didx)
            .and_then(|v| usize::try_from(v).ok())
        {
            if target_parts.contains(&p) {
                delete_moc3_art_mesh(moc, didx)?;
                deleted_meshes.push(didx);
            }
        }
    }
    Ok(deleted_meshes)
}

/// Delete an ArtMesh in-place by zeroing its triangle index count and keyform opacities.
/// Preserves existing index numbering while completely removing its geometry and UV footprint.
pub fn delete_moc3_art_mesh(moc: &mut [u8], mesh_idx: usize) -> Result<()> {
    let header = Moc3Header::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let offsets = Moc3SectionOffsets::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let counts = Moc3CountInfo::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let e = header.endianness();
    if mesh_idx >= counts.art_meshes() as usize {
        bail!("ArtMesh index {} out of range", mesh_idx);
    }

    if let Some(off) = offsets.section_offset(POSITION_INDEX_COUNTS_SLOT).filter(|&o| o != 0) {
        write_i32(moc, off as usize + mesh_idx * 4, 0, e);
    }
    if let Some(off) = offsets.section_offset(ART_MESH_IS_VISIBLE_SLOT).filter(|&o| o != 0) {
        write_i32(moc, off as usize + mesh_idx * 4, 0, e);
    }
    if let Some(off) = offsets.section_offset(ART_MESH_IS_ENABLED_SLOT).filter(|&o| o != 0) {
        write_i32(moc, off as usize + mesh_idx * 4, 0, e);
    }

    let kf_begin_off = offsets
        .section_offset(ART_MESH_KEYFORM_BEGIN_INDICES_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing keyform begin slot"))? as usize;
    let kf_count_off = offsets
        .section_offset(ART_MESH_KEYFORM_COUNTS_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing keyform count slot"))? as usize;
    let kf_op_off = offsets
        .section_offset(ART_MESH_KEYFORM_OPACITIES_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing keyform opacity slot"))? as usize;
    let total_kfs = counts.art_mesh_keyforms() as usize;

    let begin = read_i32(moc, kf_begin_off + mesh_idx * 4, e).max(0) as usize;
    let cnt = read_i32(moc, kf_count_off + mesh_idx * 4, e).max(0) as usize;
    for k in begin..(begin + cnt).min(total_kfs) {
        write_f32(moc, kf_op_off + k * 4, 0.0, e);
    }
    Ok(())
}

/// Edit an existing ArtMesh's metadata, parent Part, texture slot, blend mode, opacity, draw order, positions, or UVs.
pub fn edit_moc3_art_mesh(moc: &mut [u8], mesh_idx: usize, edit: &ArtMeshEdit) -> Result<()> {
    let header = Moc3Header::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let offsets = Moc3SectionOffsets::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let counts = Moc3CountInfo::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let e = header.endianness();
    if mesh_idx >= counts.art_meshes() as usize {
        bail!("ArtMesh index {} out of range", mesh_idx);
    }

    if let Some(ref new_id) = edit.new_id {
        if let Some(off) = offsets.section_offset(ART_MESH_IDS_SLOT).filter(|&o| o != 0) {
            let base = off as usize + mesh_idx * STR64_SIZE;
            moc[base..base + STR64_SIZE].copy_from_slice(&encode_str64(new_id));
        }
    }
    if let Some(parent_opt) = edit.parent_part_idx {
        if let Some(off) = offsets
            .section_offset(DRAWABLE_PARENT_PART_INDICES_SLOT)
            .filter(|&o| o != 0)
        {
            let val = parent_opt
                .filter(|&p| p < counts.parts() as usize)
                .map(|p| p as i32)
                .unwrap_or(-1);
            write_i32(moc, off as usize + mesh_idx * 4, val, e);
        }
    }
    if let Some(tidx) = edit.texture_index {
        if let Some(off) = offsets.section_offset(TEXTURE_INDICES_SLOT).filter(|&o| o != 0) {
            write_i32(moc, off as usize + mesh_idx * 4, tidx.max(0), e);
        }
    }
    if let Some(blend) = edit.blend_mode {
        if let Some(off) = offsets.section_offset(DRAWABLE_FLAGS_SLOT).filter(|&o| o != 0) {
            let cur = moc[off as usize + mesh_idx];
            // Low 2 bits encode blend mode: 0 = Normal, 1 = Additive, 2 = Multiply
            moc[off as usize + mesh_idx] = (cur & !0x03) | (blend & 0x03);
        }
    }

    let kf_begin_off = offsets
        .section_offset(ART_MESH_KEYFORM_BEGIN_INDICES_SLOT)
        .unwrap_or(0) as usize;
    let kf_count_off = offsets
        .section_offset(ART_MESH_KEYFORM_COUNTS_SLOT)
        .unwrap_or(0) as usize;
    let total_kfs = counts.art_mesh_keyforms() as usize;

    if kf_begin_off != 0 && kf_count_off != 0 {
        let begin = read_i32(moc, kf_begin_off + mesh_idx * 4, e).max(0) as usize;
        let cnt = read_i32(moc, kf_count_off + mesh_idx * 4, e).max(0) as usize;

        if let Some(op) = edit.opacity_set {
            if let Some(off) = offsets
                .section_offset(ART_MESH_KEYFORM_OPACITIES_SLOT)
                .filter(|&o| o != 0)
            {
                let v = op.clamp(0.0, 1.0);
                for k in begin..(begin + cnt).min(total_kfs) {
                    write_f32(moc, off as usize + k * 4, v, e);
                }
            }
        }
        if let Some(order) = edit.draw_order_set {
            if let Some(off) = offsets
                .section_offset(ART_MESH_KEYFORM_DRAW_ORDERS_SLOT)
                .filter(|&o| o != 0)
            {
                let v = order.clamp(0.0, 1000.0);
                for k in begin..(begin + cnt).min(total_kfs) {
                    write_f32(moc, off as usize + k * 4, v, e);
                }
            }
        }

        if edit.translate_xy.is_some() || edit.scale_xy.is_some() {
            let vcnt_off = offsets.section_offset(VERTEX_COUNTS_SLOT).unwrap_or(0) as usize;
            let pos_begin_off = offsets
                .section_offset(KEYFORM_POSITION_BEGIN_INDICES_SLOT)
                .unwrap_or(0) as usize;
            let pos_xy_off = offsets
                .section_offset(KEYFORM_POSITION_XYS_SLOT)
                .unwrap_or(0) as usize;
            let total_pos = counts.keyform_positions() as usize;
            if vcnt_off != 0 && pos_begin_off != 0 && pos_xy_off != 0 {
                let vcnt = read_i32(moc, vcnt_off + mesh_idx * 4, e).max(0) as usize;
                let [dx, dy] = edit.translate_xy.unwrap_or([0.0, 0.0]);
                let [sx, sy] = edit.scale_xy.unwrap_or([1.0, 1.0]);
                for k in begin..(begin + cnt).min(total_kfs) {
                    let pbegin = read_i32(moc, pos_begin_off + k * 4, e).max(0) as usize;
                    if vcnt == 0 || pbegin + vcnt * 2 > total_pos {
                        continue;
                    }
                    // Compute centroid for scaling
                    let mut cx = 0.0f32;
                    let mut cy = 0.0f32;
                    for vi in 0..vcnt {
                        let o = pos_xy_off + (pbegin + vi * 2) * 4;
                        cx += read_f32(moc, o, e);
                        cy += read_f32(moc, o + 4, e);
                    }
                    cx /= vcnt as f32;
                    cy /= vcnt as f32;
                    for vi in 0..vcnt {
                        let o = pos_xy_off + (pbegin + vi * 2) * 4;
                        let x = read_f32(moc, o, e);
                        let y = read_f32(moc, o + 4, e);
                        write_f32(moc, o, (x - cx) * sx + cx + dx, e);
                        // moc3 stores Y-down raw keyform positions (mocari outputs -y as Y-up world)
                        write_f32(moc, o + 4, (y - cy) * sy + cy - dy, e);
                    }
                }
            }
        }
    }

    // Rebind mesh UVs onto a target UV rect `[u0, v0, u1, v1]`
    if let Some([tu0, tv0, tu1, tv1]) = edit.uv_rect_set {
        let vcnt_off = offsets.section_offset(VERTEX_COUNTS_SLOT).unwrap_or(0) as usize;
        let uv_begin_off = offsets.section_offset(UV_BEGIN_INDICES_SLOT).unwrap_or(0) as usize;
        let uv_xy_off = offsets.section_offset(UV_XYS_SLOT).unwrap_or(0) as usize;
        let total_uvs = counts.uvs() as usize;
        if vcnt_off != 0 && uv_begin_off != 0 && uv_xy_off != 0 {
            let vcnt = read_i32(moc, vcnt_off + mesh_idx * 4, e).max(0) as usize;
            let ubegin = read_i32(moc, uv_begin_off + mesh_idx * 4, e).max(0) as usize;
            if vcnt > 0 && ubegin + vcnt * 2 <= total_uvs {
                let mut min_u = f32::INFINITY;
                let mut min_v = f32::INFINITY;
                let mut max_u = f32::NEG_INFINITY;
                let mut max_v = f32::NEG_INFINITY;
                for vi in 0..vcnt {
                    let o = uv_xy_off + (ubegin + vi * 2) * 4;
                    let u = read_f32(moc, o, e);
                    let v = read_f32(moc, o + 4, e);
                    min_u = min_u.min(u);
                    min_v = min_v.min(v);
                    max_u = max_u.max(u);
                    max_v = max_v.max(v);
                }
                let span_u = (max_u - min_u).max(1e-5);
                let span_v = (max_v - min_v).max(1e-5);
                for vi in 0..vcnt {
                    let o = uv_xy_off + (ubegin + vi * 2) * 4;
                    let nu = ((read_f32(moc, o, e) - min_u) / span_u).clamp(0.0, 1.0);
                    let nv = ((read_f32(moc, o + 4, e) - min_v) / span_v).clamp(0.0, 1.0);
                    write_f32(moc, o, tu0 + nu * (tu1 - tu0), e);
                    write_f32(moc, o + 4, tv0 + nv * (tv1 - tv0), e);
                }
            }
        }
    }

    Ok(())
}

/// Append a brand-new 4-vertex textured quad ArtMesh to `.moc3` without shifting any existing indices.
pub fn add_moc3_quad_art_mesh(moc: &mut Vec<u8>, spec: &NewArtMeshSpec) -> Result<usize> {
    let header = Moc3Header::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let offsets = Moc3SectionOffsets::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let counts = Moc3CountInfo::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let e = header.endianness();
    let count_off = offsets.count_info_offset() as usize;

    let old_meshes = counts.art_meshes() as usize;
    let old_kfs = counts.art_mesh_keyforms() as usize;
    let old_kf_pos = counts.keyform_positions() as usize;
    let old_uvs = counts.uvs() as usize;
    let old_pos_idx = counts.position_indices() as usize;
    let old_parts = counts.parts() as usize;

    let parent_part_i32 = spec
        .parent_part_idx
        .filter(|&p| p < old_parts)
        .map(|p| p as i32)
        .unwrap_or(-1);

    let to_i32 = |v: i32| match e {
        Endianness::Little => v.to_le_bytes(),
        Endianness::Big => v.to_be_bytes(),
    };
    let to_f32 = |v: f32| match e {
        Endianness::Little => v.to_le_bytes(),
        Endianness::Big => v.to_be_bytes(),
    };

    // 1. Per-ArtMesh sections
    for slot in ART_MESH_RUNTIME_SLOTS {
        relocate_and_append_section(moc, slot, old_meshes * 8, &[0u8; 8], e)?;
    }
    relocate_and_append_section(moc, ART_MESH_IDS_SLOT, old_meshes * STR64_SIZE, &encode_str64(&spec.id), e)?;
    relocate_and_append_section(moc, ART_MESH_KEYFORM_BINDING_BAND_INDICES_SLOT, old_meshes * 4, &to_i32(-1), e)?;
    relocate_and_append_section(moc, ART_MESH_KEYFORM_BEGIN_INDICES_SLOT, old_meshes * 4, &to_i32(old_kfs as i32), e)?;
    relocate_and_append_section(moc, ART_MESH_KEYFORM_COUNTS_SLOT, old_meshes * 4, &to_i32(1), e)?;
    relocate_and_append_section(moc, ART_MESH_IS_VISIBLE_SLOT, old_meshes * 4, &to_i32(1), e)?;
    relocate_and_append_section(moc, ART_MESH_IS_ENABLED_SLOT, old_meshes * 4, &to_i32(1), e)?;
    relocate_and_append_section(moc, DRAWABLE_PARENT_PART_INDICES_SLOT, old_meshes * 4, &to_i32(parent_part_i32), e)?;
    relocate_and_append_section(moc, ART_MESH_PARENT_DEFORMER_INDICES_SLOT, old_meshes * 4, &to_i32(-1), e)?;
    relocate_and_append_section(moc, TEXTURE_INDICES_SLOT, old_meshes * 4, &to_i32(spec.texture_index.max(0)), e)?;
    // Bit 2 (0x04) = double-sided so new quad is visible under any winding/culling
    relocate_and_append_section(moc, DRAWABLE_FLAGS_SLOT, old_meshes, &[(spec.blend_flags & 0x03) | 0x04], e)?;
    relocate_and_append_section(moc, VERTEX_COUNTS_SLOT, old_meshes * 4, &to_i32(4), e)?;
    relocate_and_append_section(moc, UV_BEGIN_INDICES_SLOT, old_meshes * 4, &to_i32(old_uvs as i32), e)?;
    relocate_and_append_section(moc, POSITION_INDEX_BEGIN_INDICES_SLOT, old_meshes * 4, &to_i32(old_pos_idx as i32), e)?;
    relocate_and_append_section(moc, POSITION_INDEX_COUNTS_SLOT, old_meshes * 4, &to_i32(6), e)?;
    relocate_and_append_section(moc, MASK_BEGIN_INDICES_SLOT, old_meshes * 4, &to_i32(0), e)?;
    relocate_and_append_section(moc, MASK_COUNTS_SLOT, old_meshes * 4, &to_i32(0), e)?;
    relocate_and_append_section(moc, ART_MESH_KEYFORM_COLOR_BEGIN_INDICES_SLOT, old_meshes * 4, &to_i32(-1), e)?;

    // 2. ArtMesh Keyform sections (+1 keyform)
    relocate_and_append_section(moc, ART_MESH_KEYFORM_OPACITIES_SLOT, old_kfs * 4, &to_f32(spec.opacity.clamp(0.0, 1.0)), e)?;
    relocate_and_append_section(moc, ART_MESH_KEYFORM_DRAW_ORDERS_SLOT, old_kfs * 4, &to_f32(spec.draw_order.clamp(0.0, 1000.0)), e)?;
    relocate_and_append_section(moc, KEYFORM_POSITION_BEGIN_INDICES_SLOT, old_kfs * 4, &to_i32(old_kf_pos as i32), e)?;

    // 3. Quad geometry: 4 vertices (world_rect is Y-up, raw moc3 keyform positions are Y-down so store -y)
    let [x0, y0, x1, y1] = spec.world_rect;
    let [u0, v0, u1, v1] = spec.uv_rect;
    let mut pos_bytes = Vec::with_capacity(8 * 4);
    for f in [x0, -y0, x1, -y0, x1, -y1, x0, -y1] {
        pos_bytes.extend_from_slice(&to_f32(f));
    }
    relocate_and_append_section(moc, KEYFORM_POSITION_XYS_SLOT, old_kf_pos * 4, &pos_bytes, e)?;

    let mut uv_bytes = Vec::with_capacity(8 * 4);
    // Note: y0 is bottom in world space -> v1 (bottom) in top-to-bottom UV; y1 is top -> v0 (top)
    for f in [u0, v1, u1, v1, u1, v0, u0, v0] {
        uv_bytes.extend_from_slice(&to_f32(f));
    }
    relocate_and_append_section(moc, UV_XYS_SLOT, old_uvs * 4, &uv_bytes, e)?;

    let mut idx_bytes = vec![0u8; 6 * 2];
    for (i, val) in [0i16, 1, 2, 0, 2, 3].into_iter().enumerate() {
        write_i16(&mut idx_bytes, i * 2, val, e);
    }
    relocate_and_append_section(moc, POSITION_INDICES_SLOT, old_pos_idx * 2, &idx_bytes, e)?;

    // 4. Update DrawOrderGroups if present (relocate root group 0's member slice to end & append new drawable)
    let group_cnt = counts.draw_order_groups() as usize;
    let old_grp_objs = counts.draw_order_group_objects() as usize;
    if group_cnt > 0 && old_grp_objs > 0 {
        let g_begin_off = read_u32(moc, OFFSET_TABLE_START + GROUP_OBJECT_BEGIN_INDICES_SLOT * 4, e) as usize;
        let g_count_off = read_u32(moc, OFFSET_TABLE_START + GROUP_OBJECT_COUNTS_SLOT * 4, e) as usize;
        let g_sub_off = read_u32(moc, OFFSET_TABLE_START + GROUP_SUBTREE_COUNTS_SLOT * 4, e) as usize;
        let g_max_off = read_u32(moc, OFFSET_TABLE_START + GROUP_MAX_DRAW_ORDERS_SLOT * 4, e) as usize;
        let g_base_off = read_u32(moc, OFFSET_TABLE_START + GROUP_BASE_DRAW_ORDERS_SLOT * 4, e) as usize;
        let o_type_off = read_u32(moc, OFFSET_TABLE_START + OBJECT_TYPES_SLOT * 4, e) as usize;
        let o_idx_off = read_u32(moc, OFFSET_TABLE_START + OBJECT_INDICES_SLOT * 4, e) as usize;
        let o_self_off = read_u32(moc, OFFSET_TABLE_START + OBJECT_SELF_GROUP_IDX_SLOT * 4, e) as usize;

        if g_begin_off != 0 && o_type_off != 0 {
            let g0_begin = read_i32(moc, g_begin_off, e).max(0) as usize;
            let g0_count = read_i32(moc, g_count_off, e).max(0) as usize;
            let g0_sub = read_i32(moc, g_sub_off, e).max(0);
            let g0_max = read_i32(moc, g_max_off, e);
            let g0_base = read_i32(moc, g_base_off, e);

            // Copy existing g0 members + append the new drawable at end of the object arrays
            let mut extra_types = Vec::with_capacity((g0_count + 1) * 4);
            let mut extra_indices = Vec::with_capacity((g0_count + 1) * 4);
            let mut extra_self = Vec::with_capacity((g0_count + 1) * 4);

            for k in g0_begin..(g0_begin + g0_count).min(old_grp_objs) {
                extra_types.extend_from_slice(&moc[o_type_off + k * 4..o_type_off + (k + 1) * 4]);
                extra_indices.extend_from_slice(&moc[o_idx_off + k * 4..o_idx_off + (k + 1) * 4]);
                extra_self.extend_from_slice(&moc[o_self_off + k * 4..o_self_off + (k + 1) * 4]);
            }
            // Append new drawable object (OBJECT_TYPE_DRAWABLE = 0)
            extra_types.extend_from_slice(&to_i32(0));
            extra_indices.extend_from_slice(&to_i32(old_meshes as i32));
            extra_self.extend_from_slice(&to_i32(0));

            let new_g0_begin = old_grp_objs as i32;
            let new_g0_count = (g0_count + 1) as i32;
            let new_total_objs = old_grp_objs + g0_count + 1;

            relocate_and_append_section(moc, OBJECT_TYPES_SLOT, old_grp_objs * 4, &extra_types, e)?;
            relocate_and_append_section(moc, OBJECT_INDICES_SLOT, old_grp_objs * 4, &extra_indices, e)?;
            relocate_and_append_section(moc, OBJECT_SELF_GROUP_IDX_SLOT, old_grp_objs * 4, &extra_self, e)?;

            // Update group 0 descriptor in-place
            write_i32(moc, g_begin_off, new_g0_begin, e);
            write_i32(moc, g_count_off, new_g0_count, e);
            write_i32(moc, g_sub_off, g0_sub + 1, e);
            let ord_i = spec.draw_order.round() as i32;
            if ord_i > g0_max {
                write_i32(moc, g_max_off, ord_i, e);
            }
            if ord_i < g0_base {
                write_i32(moc, g_base_off, ord_i, e);
            }
            set_count_word(moc, count_off, COUNT_DRAW_ORDER_GROUP_OBJECTS, new_total_objs as u32, e);
        }
    }

    // 5. Update CountInfo words
    set_count_word(moc, count_off, COUNT_ART_MESHES, (old_meshes + 1) as u32, e);
    set_count_word(moc, count_off, COUNT_ART_MESH_KEYFORMS, (old_kfs + 1) as u32, e);
    set_count_word(moc, count_off, COUNT_KEYFORM_POSITIONS, (old_kf_pos + 8) as u32, e);
    set_count_word(moc, count_off, COUNT_UVS, (old_uvs + 8) as u32, e);
    set_count_word(moc, count_off, COUNT_POSITION_INDICES, (old_pos_idx + 6) as u32, e);

    // Validate binary consistency via mocari parsers
    Moc3ArtMeshes::parse(moc).map_err(|err| anyhow!("新建网格后 moc3 ArtMeshes 校验失败: {}", err))?;
    Moc3ArtMeshKeyforms::parse(moc).map_err(|err| anyhow!("新建网格后 moc3 Keyforms 校验失败: {}", err))?;
    Moc3DrawOrderGroups::parse(moc).map_err(|err| anyhow!("新建网格后 moc3 DrawOrderGroups 校验失败: {}", err))?;

    Ok(old_meshes)
}

/// Remap UV coordinates in `.moc3` Slot 78 (`UV_XYS`) for specified ArtMeshes after atlas auto-repacking.
pub fn remap_moc3_art_mesh_uvs(
    moc: &mut [u8],
    remaps: &HashMap<usize, UvAffineTransform>,
) -> Result<usize> {
    if remaps.is_empty() {
        return Ok(0);
    }
    let header = Moc3Header::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let offsets = Moc3SectionOffsets::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let counts = Moc3CountInfo::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let e = header.endianness();
    let mesh_count = counts.art_meshes() as usize;
    let total_uvs = counts.uvs() as usize;

    let vcnt_off = offsets
        .section_offset(VERTEX_COUNTS_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing VERTEX_COUNTS slot"))? as usize;
    let uv_begin_off = offsets
        .section_offset(UV_BEGIN_INDICES_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing UV_BEGIN_INDICES slot"))? as usize;
    let uv_xy_off = offsets
        .section_offset(UV_XYS_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing UV_XYS slot"))? as usize;

    let mut count = 0usize;
    for (&midx, xform) in remaps {
        if midx >= mesh_count {
            continue;
        }
        let vcnt = read_i32(moc, vcnt_off + midx * 4, e).max(0) as usize;
        let ubegin = read_i32(moc, uv_begin_off + midx * 4, e).max(0) as usize;
        if vcnt == 0 || ubegin + vcnt * 2 > total_uvs {
            continue;
        }
        for vi in 0..vcnt {
            let o = uv_xy_off + (ubegin + vi * 2) * 4;
            let u = read_f32(moc, o, e);
            let v = read_f32(moc, o + 4, e);
            let (nu, nv) = xform.apply(u, v);
            write_f32(moc, o, nu.clamp(0.0, 1.0), e);
            write_f32(moc, o + 4, nv.clamp(0.0, 1.0), e);
        }
        count += 1;
    }
    Ok(count)
}

/// Snapshot raw UV float pairs (`[u0, v0, u1, v1, ...]`) from `.moc3` Slot 78 (`UV_XYS`) for given ArtMesh indices.
pub fn snapshot_moc3_mesh_uvs(
    moc: &[u8],
    mesh_indices: &[usize],
) -> Result<HashMap<usize, Vec<f32>>> {
    let header = Moc3Header::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let offsets = Moc3SectionOffsets::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let counts = Moc3CountInfo::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let e = header.endianness();
    let mesh_count = counts.art_meshes() as usize;
    let total_uvs = counts.uvs() as usize;

    let vcnt_off = offsets
        .section_offset(VERTEX_COUNTS_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing VERTEX_COUNTS slot"))? as usize;
    let uv_begin_off = offsets
        .section_offset(UV_BEGIN_INDICES_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing UV_BEGIN_INDICES slot"))? as usize;
    let uv_xy_off = offsets
        .section_offset(UV_XYS_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing UV_XYS slot"))? as usize;

    let mut out = HashMap::with_capacity(mesh_indices.len());
    for &midx in mesh_indices {
        if midx >= mesh_count {
            continue;
        }
        let vcnt = read_i32(moc, vcnt_off + midx * 4, e).max(0) as usize;
        let ubegin = read_i32(moc, uv_begin_off + midx * 4, e).max(0) as usize;
        if vcnt == 0 || ubegin + vcnt * 2 > total_uvs {
            continue;
        }
        let mut vals = Vec::with_capacity(vcnt * 2);
        for k in 0..(vcnt * 2) {
            vals.push(read_f32(moc, uv_xy_off + (ubegin + k) * 4, e));
        }
        out.insert(midx, vals);
    }
    Ok(out)
}

/// Restore previously snapshotted UV floats back into `.moc3` Slot 78 (`UV_XYS`).
pub fn restore_moc3_mesh_uvs(
    moc: &mut [u8],
    saved: &HashMap<usize, Vec<f32>>,
) -> Result<usize> {
    if saved.is_empty() {
        return Ok(0);
    }
    let header = Moc3Header::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let offsets = Moc3SectionOffsets::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let counts = Moc3CountInfo::parse(moc).map_err(|e| anyhow!("{}", e))?;
    let e = header.endianness();
    let mesh_count = counts.art_meshes() as usize;
    let total_uvs = counts.uvs() as usize;

    let vcnt_off = offsets
        .section_offset(VERTEX_COUNTS_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing VERTEX_COUNTS slot"))? as usize;
    let uv_begin_off = offsets
        .section_offset(UV_BEGIN_INDICES_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing UV_BEGIN_INDICES slot"))? as usize;
    let uv_xy_off = offsets
        .section_offset(UV_XYS_SLOT)
        .filter(|&o| o != 0)
        .ok_or_else(|| anyhow!("Missing UV_XYS slot"))? as usize;

    let mut restored = 0usize;
    for (&midx, vals) in saved {
        if midx >= mesh_count {
            continue;
        }
        let vcnt = read_i32(moc, vcnt_off + midx * 4, e).max(0) as usize;
        let ubegin = read_i32(moc, uv_begin_off + midx * 4, e).max(0) as usize;
        if vcnt == 0 || ubegin + vcnt * 2 > total_uvs || vals.len() != vcnt * 2 {
            continue;
        }
        for (k, &v) in vals.iter().enumerate() {
            write_f32(moc, uv_xy_off + (ubegin + k) * 4, v, e);
        }
        restored += 1;
    }
    Ok(restored)
}
