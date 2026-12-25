#![allow(dead_code)]
use anyhow::{anyhow, bail, Context, Result};
use std::io::Cursor as IoCursor;

#[derive(Debug, Clone)]
pub struct BundleHeader {
    pub signature: String,
    pub format_version: u32,
    pub unity_version: String,
    pub unity_revision: String,
    pub total_size: u64,
    pub flags: u32,
}

#[derive(Debug, Clone)]
pub struct BundleNode {
    pub name: String,
    pub offset: u64,
    pub size: u64,
    pub flags: u32,
    pub data: Vec<u8>,
}

impl BundleNode {
    pub fn is_serialized(&self) -> bool {
        (self.flags & 4) != 0
    }
}

#[derive(Debug, Clone)]
pub struct UnityBundleFile {
    pub header: BundleHeader,
    pub nodes: Vec<BundleNode>,
}

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_cstr(&mut self) -> Result<String> {
        let start = self.pos;
        while self.pos < self.data.len() && self.data[self.pos] != 0 {
            self.pos += 1;
        }
        if self.pos >= self.data.len() {
            bail!("Unexpected EOF reading C-string at offset {}", start);
        }
        let s = String::from_utf8_lossy(&self.data[start..self.pos]).into_owned();
        self.pos += 1;
        Ok(s)
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.pos + n > self.data.len() {
            bail!(
                "Unexpected EOF reading {} bytes at offset {} (len={})",
                n,
                self.pos,
                self.data.len()
            );
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn read_u16_be(&mut self) -> Result<u16> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn read_u32_be(&mut self) -> Result<u32> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64_be(&mut self) -> Result<u64> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn align(&mut self, alignment: usize) {
        let rem = self.pos % alignment;
        if rem != 0 {
            self.pos += alignment - rem;
        }
    }
}

fn decompress_block(data: &[u8], uncompressed_size: usize, comp_type: u32) -> Result<Vec<u8>> {
    match comp_type {
        0 => Ok(data.to_vec()),
        1 => {
            // Unity LZMA: 5 bytes props followed by compressed stream (no 8-byte size field).
            if data.len() < 5 {
                bail!("LZMA block too short ({} bytes)", data.len());
            }
            let mut with_header = Vec::with_capacity(data.len() + 8);
            with_header.extend_from_slice(&data[..5]);
            with_header.extend_from_slice(&(uncompressed_size as u64).to_le_bytes());
            with_header.extend_from_slice(&data[5..]);
            let mut out = Vec::with_capacity(uncompressed_size);
            let mut reader = IoCursor::new(&with_header);
            lzma_rs::lzma_decompress(&mut reader, &mut out)
                .map_err(|e| anyhow!("LZMA decompression failed: {:?}", e))?;
            Ok(out)
        }
        2 | 3 => lz4_flex::block::decompress(data, uncompressed_size)
            .map_err(|e| anyhow!("LZ4 decompression failed: {}", e)),
        other => bail!("Unsupported UnityFS compression type: {}", other),
    }
}

pub fn is_unity_bundle(data: &[u8]) -> bool {
    data.starts_with(b"UnityFS\0")
        || data.starts_with(b"UnityWeb\0")
        || data.starts_with(b"UnityRaw\0")
}

pub fn parse_unity_bundle(data: &[u8]) -> Result<UnityBundleFile> {
    if data.starts_with(b"UnityFS\0") {
        parse_unity_fs(data)
    } else if data.starts_with(b"UnityRaw\0") || data.starts_with(b"UnityWeb\0") {
        parse_unity_legacy_web_raw(data)
    } else {
        bail!("Not a recognized Unity AssetBundle (missing UnityFS/UnityWeb/UnityRaw magic)")
    }
}

fn parse_unity_fs(data: &[u8]) -> Result<UnityBundleFile> {
    let mut r = BinReader::new(data);
    let signature = r.read_cstr()?;
    let format_version = r.read_u32_be()?;
    let unity_version = r.read_cstr()?;
    let unity_revision = r.read_cstr()?;
    let total_size = r.read_u64_be()?;
    let comp_blocks_info_size = r.read_u32_be()? as usize;
    let uncomp_blocks_info_size = r.read_u32_be()? as usize;
    let flags = r.read_u32_be()?;

    // UnityFS v7+ aligns header before BlocksInfo.
    // Unity 2019.4+ with v6 can also set flag 0x200 or require alignment.
    let needs_header_align = format_version >= 7
        || (!unity_revision.is_empty() && unity_revision_needs_align(&unity_revision));
    if needs_header_align {
        r.align(16);
    }

    let blocks_info_at_end = (flags & 0x80) != 0;
    let blocks_info_raw = if blocks_info_at_end {
        if comp_blocks_info_size > data.len() {
            bail!("BlocksInfo size exceeds file length");
        }
        &data[data.len() - comp_blocks_info_size..]
    } else {
        r.read_bytes(comp_blocks_info_size)?
    };

    let info_comp_type = flags & 0x3F;
    let blocks_info_bytes =
        decompress_block(blocks_info_raw, uncomp_blocks_info_size, info_comp_type)
            .context("Failed to decompress UnityFS BlocksInfo")?;

    let mut ir = BinReader::new(&blocks_info_bytes);
    let _uncompressed_data_hash = ir.read_bytes(16)?;
    let block_count = ir.read_u32_be()? as usize;
    let mut blocks = Vec::with_capacity(block_count);
    let mut total_uncomp: usize = 0;
    for _ in 0..block_count {
        let uncomp_size = ir.read_u32_be()? as usize;
        let comp_size = ir.read_u32_be()? as usize;
        let bflags = ir.read_u16_be()?;
        total_uncomp = total_uncomp
            .checked_add(uncomp_size)
            .ok_or_else(|| anyhow!("Overflow calculating uncompressed stream size"))?;
        blocks.push((uncomp_size, comp_size, bflags));
    }

    let node_count = ir.read_u32_be()? as usize;
    let mut raw_nodes = Vec::with_capacity(node_count);
    for _ in 0..node_count {
        let offset = ir.read_u64_be()?;
        let size = ir.read_u64_be()?;
        let nflags = ir.read_u32_be()?;
        let name = ir.read_cstr()?;
        raw_nodes.push((offset, size, nflags, name));
    }

    if (flags & 0x200) != 0 {
        r.align(16);
    }

    let mut stream = Vec::with_capacity(total_uncomp);
    for (idx, (uncomp_size, comp_size, bflags)) in blocks.into_iter().enumerate() {
        let comp_slice = r
            .read_bytes(comp_size)
            .with_context(|| format!("Reading compressed block #{}", idx))?;
        let ctype = (bflags & 0x3F) as u32;
        let decoded = decompress_block(comp_slice, uncomp_size, ctype)
            .with_context(|| format!("Decompressing block #{} (type={})", idx, ctype))?;
        stream.extend_from_slice(&decoded);
    }

    let mut nodes = Vec::with_capacity(raw_nodes.len());
    for (offset, size, nflags, name) in raw_nodes {
        let start = offset as usize;
        let end = start
            .checked_add(size as usize)
            .ok_or_else(|| anyhow!("Node offset overflow for {}", name))?;
        if end > stream.len() {
            bail!(
                "Node {:?} range {}..{} exceeds stream length {}",
                name,
                start,
                end,
                stream.len()
            );
        }
        nodes.push(BundleNode {
            name,
            offset,
            size,
            flags: nflags,
            data: stream[start..end].to_vec(),
        });
    }

    Ok(UnityBundleFile {
        header: BundleHeader {
            signature,
            format_version,
            unity_version,
            unity_revision,
            total_size,
            flags,
        },
        nodes,
    })
}

pub(crate) fn unity_revision_needs_align(rev: &str) -> bool {
    let parts: Vec<u32> = rev
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    if parts.len() >= 2 {
        (parts[0] > 2020) || (parts[0] == 2020 && parts[1] >= 3) || (parts[0] == 2019 && parts[1] >= 4 && parts.get(2).copied().unwrap_or(0) >= 15)
    } else {
        false
    }
}

fn parse_unity_legacy_web_raw(data: &[u8]) -> Result<UnityBundleFile> {
    let mut r = BinReader::new(data);
    let signature = r.read_cstr()?;
    let format_version = r.read_u32_be()?;
    let unity_version = r.read_cstr()?;
    let unity_revision = r.read_cstr()?;
    let _min_streamed_bytes = r.read_u32_be()?;
    let header_size = r.read_u32_be()? as usize;
    let _levels_to_download = r.read_u32_be()?;
    let level_count = r.read_u32_be()? as usize;
    let mut last_uncomp = 0usize;
    let mut last_comp = 0usize;
    for _ in 0..level_count {
        last_comp = r.read_u32_be()? as usize;
        last_uncomp = r.read_u32_be()? as usize;
    }
    if format_version >= 2 {
        let _complete_file_size = r.read_u32_be()?;
    }
    if format_version >= 3 {
        let _file_info_header_size = r.read_u32_be()?;
    }
    r.pos = header_size;

    let payload = if signature == "UnityWeb" {
        let comp_slice = r.read_bytes(last_comp.min(data.len().saturating_sub(r.pos)))?;
        decompress_block(comp_slice, last_uncomp, 1)?
    } else {
        data[r.pos..].to_vec()
    };

    let mut pr = BinReader::new(&payload);
    let count = pr.read_u32_be()? as usize;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let name = pr.read_cstr()?;
        let offset = pr.read_u32_be()? as u64;
        let size = pr.read_u32_be()? as u64;
        entries.push((name, offset, size));
    }
    let mut nodes = Vec::with_capacity(count);
    for (name, offset, size) in entries {
        let s = offset as usize;
        let e = (offset + size) as usize;
        if e <= payload.len() {
            let is_res = name.ends_with(".resS") || name.ends_with(".resource");
            nodes.push(BundleNode {
                name,
                offset,
                size,
                flags: if is_res { 0 } else { 4 },
                data: payload[s..e].to_vec(),
            });
        }
    }

    Ok(UnityBundleFile {
        header: BundleHeader {
            signature,
            format_version,
            unity_version,
            unity_revision,
            total_size: data.len() as u64,
            flags: 0,
        },
        nodes,
    })
}
