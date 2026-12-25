use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

use crate::live2d::Live2dScene;
use crate::unity::{
    bundle::is_unity_bundle,
    mesh::DecodedUnityMesh,
    serialized::looks_like_serialized_file,
    texture::DecodedUnityTexture,
    UnityModPackage,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModKind {
    UnityLive2d,
    StandaloneLive2d,
    UnityMesh3d,
    UnityTexture2d,
    UnityAssetBundle,
    StandaloneImage,
}

impl ModKind {
    pub fn label(self) -> &'static str {
        match self {
            ModKind::UnityLive2d => "UnityFS Live2D Mod",
            ModKind::StandaloneLive2d => "Live2D 模型目录",
            ModKind::UnityMesh3d => "UnityFS 3D Mesh Mod",
            ModKind::UnityTexture2d => "UnityFS 贴图/立绘 Mod",
            ModKind::UnityAssetBundle => "UnityFS 资源包",
            ModKind::StandaloneImage => "独立图片资源",
        }
    }
}

pub struct LoadedMod {
    pub display_name: String,
    pub source_path: PathBuf,
    pub kind: ModKind,
    pub unity: Option<UnityModPackage>,
    pub live2d: Option<Live2dScene>,
    pub standalone_textures: Vec<DecodedUnityTexture>,
    pub load_warnings: Vec<String>,
}

impl LoadedMod {
    pub fn textures(&self) -> &[DecodedUnityTexture] {
        if let Some(ref u) = self.unity {
            &u.textures
        } else {
            &self.standalone_textures
        }
    }

    pub fn meshes(&self) -> &[DecodedUnityMesh] {
        if let Some(ref u) = self.unity {
            &u.meshes
        } else {
            &[]
        }
    }
}

pub fn load_mod_from_path(path: &Path, generation: u64) -> Result<LoadedMod> {
    if path.is_dir() {
        return load_mod_from_directory(path, generation);
    }

    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "mod".to_string());
    let lower = file_name.to_ascii_lowercase();

    // 1. Standalone .model3.json
    if lower.ends_with(".model3.json") {
        let scene = Live2dScene::from_model3_json(path, generation)?;
        let standalone_textures = scene
            .textures
            .iter()
            .enumerate()
            .map(|(i, t)| DecodedUnityTexture {
                path_id: i as i64,
                name: t.name.clone(),
                width: t.width,
                height: t.height,
                format_id: 4,
                format_name: "RGBA8",
                mip_count: 1,
                rgba: t.rgba.clone(),
            })
            .collect();
        return Ok(LoadedMod {
            display_name: scene.model_name.clone(),
            source_path: path.to_path_buf(),
            kind: ModKind::StandaloneLive2d,
            unity: None,
            live2d: Some(scene),
            standalone_textures,
            load_warnings: Vec::new(),
        });
    }

    // 2. Standalone .moc3
    if lower.ends_with(".moc3") {
        let scene = Live2dScene::from_bare_moc3(path, generation)?;
        let standalone_textures = scene
            .textures
            .iter()
            .enumerate()
            .map(|(i, t)| DecodedUnityTexture {
                path_id: i as i64,
                name: t.name.clone(),
                width: t.width,
                height: t.height,
                format_id: 4,
                format_name: "RGBA8",
                mip_count: 1,
                rgba: t.rgba.clone(),
            })
            .collect();
        return Ok(LoadedMod {
            display_name: scene.model_name.clone(),
            source_path: path.to_path_buf(),
            kind: ModKind::StandaloneLive2d,
            unity: None,
            live2d: Some(scene),
            standalone_textures,
            load_warnings: Vec::new(),
        });
    }

    // 3. Standalone image file
    if matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("png" | "jpg" | "jpeg" | "webp" | "bmp")
    ) {
        let img = image::open(path)?.to_rgba8();
        let tex = DecodedUnityTexture {
            path_id: 0,
            name: file_name.clone(),
            width: img.width(),
            height: img.height(),
            format_id: 4,
            format_name: "Image",
            mip_count: 1,
            rgba: img.into_raw(),
        };
        return Ok(LoadedMod {
            display_name: file_name,
            source_path: path.to_path_buf(),
            kind: ModKind::StandaloneImage,
            unity: None,
            live2d: None,
            standalone_textures: vec![tex],
            load_warnings: Vec::new(),
        });
    }

    // 4. Inspect file magic bytes: UnityFS / UnityRaw / UnityWeb / raw SerializedFile / raw MOC3
    let head = read_file_head(path, 64)?;
    if is_unity_bundle(&head) || looks_like_serialized_file(&head) {
        let pkg = UnityModPackage::load_from_file(path)?;
        let mut warnings = pkg.warnings.clone();
        let live2d = if let Some(ref ext) = pkg.live2d {
            match Live2dScene::from_unity_extract(ext, &pkg, generation) {
                Ok(s) => Some(s),
                Err(e) => {
                    warnings.push(format!("Live2D 运行时初始化失败: {}", e));
                    None
                }
            }
        } else {
            None
        };

        let kind = if live2d.is_some() {
            ModKind::UnityLive2d
        } else if !pkg.meshes.is_empty() {
            ModKind::UnityMesh3d
        } else if !pkg.textures.is_empty() {
            ModKind::UnityTexture2d
        } else {
            ModKind::UnityAssetBundle
        };

        let display_name = live2d
            .as_ref()
            .map(|l| l.model_name.clone())
            .unwrap_or(file_name);

        return Ok(LoadedMod {
            display_name,
            source_path: path.to_path_buf(),
            kind,
            unity: Some(pkg),
            live2d,
            standalone_textures: Vec::new(),
            load_warnings: warnings,
        });
    }

    if head.starts_with(b"MOC3") {
        let scene = Live2dScene::from_bare_moc3(path, generation)?;
        return Ok(LoadedMod {
            display_name: scene.model_name.clone(),
            source_path: path.to_path_buf(),
            kind: ModKind::StandaloneLive2d,
            unity: None,
            live2d: Some(scene),
            standalone_textures: Vec::new(),
            load_warnings: Vec::new(),
        });
    }

    bail!(
        "无法识别的 Mod 文件格式: {}（支持 UnityFS/AssetBundle、.assets、Live2D .model3.json/.moc3、PNG/JPG/WebP）",
        file_name
    )
}

fn load_mod_from_directory(dir: &Path, generation: u64) -> Result<LoadedMod> {
    // Search for .model3.json first, then .moc3, then UnityFS bundles, then images
    let mut entries: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(dir)?.flatten() {
        let p = entry.path();
        if p.is_file() {
            entries.push(p);
        }
    }
    entries.sort();

    if let Some(p) = entries.iter().find(|p| {
        p.file_name()
            .map(|s| s.to_string_lossy().to_ascii_lowercase().ends_with(".model3.json"))
            .unwrap_or(false)
    }) {
        return load_mod_from_path(p, generation);
    }

    if let Some(p) = entries.iter().find(|p| {
        p.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.eq_ignore_ascii_case("moc3"))
            .unwrap_or(false)
    }) {
        return load_mod_from_path(p, generation);
    }

    // Check for any UnityFS file inside directory
    for p in &entries {
        if let Ok(head) = read_file_head(p, 16) {
            if is_unity_bundle(&head) {
                return load_mod_from_path(p, generation);
            }
        }
    }

    // Check 1-level child directories for an exported Live2D model folder (e.g. <out_dir>/<model_name>/*.model3.json)
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    for sd in &subdirs {
        if let Ok(rd) = std::fs::read_dir(sd) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.is_file()
                    && p.file_name()
                        .map(|s| s.to_string_lossy().to_ascii_lowercase().ends_with(".model3.json"))
                        .unwrap_or(false)
                {
                    return load_mod_from_path(&p, generation);
                }
            }
        }
    }

    // Load all images in directory as a texture gallery
    let mut textures = Vec::new();
    for p in &entries {
        if matches!(
            p.extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .as_deref(),
            Some("png" | "jpg" | "jpeg" | "webp" | "bmp")
        ) {
            if let Ok(img) = image::open(p) {
                let rgba = img.to_rgba8();
                textures.push(DecodedUnityTexture {
                    path_id: textures.len() as i64,
                    name: p
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    width: rgba.width(),
                    height: rgba.height(),
                    format_id: 4,
                    format_name: "Image",
                    mip_count: 1,
                    rgba: rgba.into_raw(),
                });
            }
        }
    }

    if !textures.is_empty() {
        let display_name = dir
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Folder".to_string());
        return Ok(LoadedMod {
            display_name,
            source_path: dir.to_path_buf(),
            kind: ModKind::StandaloneImage,
            unity: None,
            live2d: None,
            standalone_textures: textures,
            load_warnings: Vec::new(),
        });
    }

    bail!("目录中未找到可预览的 Mod 文件（UnityFS、.model3.json、.moc3 或图片）")
}

fn read_file_head(path: &Path, max_len: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; max_len];
    let n = f.read(&mut buf)?;
    buf.truncate(n);
    Ok(buf)
}
