pub mod moc3_edit;

use anyhow::{anyhow, bail, Context, Result};
use mocari::{
    core::{
        parent_gravity_for_physics_output, physics_output_angle_with_parent_gravity,
        physics_output_translation_x, physics_output_translation_y, stabilize_physics_particles,
        update_physics_particles, PhysicsInputAccumulator, PhysicsParticle, PhysicsRange, Vector2,
    },
    json::{
        apply_expression_parameter, Cdi3, Expression3, Model3, Motion3, Physics3, PhysicsValueKind,
        Pose3,
    },
    moc3::{
        Moc3ArtMeshKeyforms, Moc3ArtMeshes, Moc3CanvasInfo, Moc3Deformers, Moc3DrawOrderGroups,
        Moc3Glues, Moc3Ids, Moc3KeyformBindings, Moc3OffscreenInfo, Moc3Parts,
    },
    ModelRuntime, MotionPlayer,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::unity::{
    anim::{ClipTrackTarget, DecodedAnimationClip},
    LookParamConfig, UnityLive2dExtract, UnityModPackage,
};

#[derive(Debug, Clone)]
pub struct Live2dTexture {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
pub enum Live2dMotion {
    Unity(DecodedAnimationClip),
    Cubism {
        name: String,
        motion: Motion3,
        raw_json: String,
    },
}

impl Live2dMotion {
    pub fn name(&self) -> &str {
        match self {
            Live2dMotion::Unity(c) => &c.name,
            Live2dMotion::Cubism { name, .. } => name,
        }
    }

    pub fn duration(&self) -> f32 {
        match self {
            Live2dMotion::Unity(c) => c.duration.max(0.033),
            Live2dMotion::Cubism { motion, .. } => motion.meta().duration().max(0.033),
        }
    }

    pub fn is_looping_default(&self) -> bool {
        match self {
            Live2dMotion::Unity(c) => c.looped || c.name.eq_ignore_ascii_case("idle"),
            Live2dMotion::Cubism { motion, name, .. } => {
                motion.meta().is_looping() || name.to_ascii_lowercase().contains("idle")
            }
        }
    }

    pub fn track_count(&self) -> usize {
        match self {
            Live2dMotion::Unity(c) => c.live2d_track_count(),
            Live2dMotion::Cubism { motion, .. } => motion.curves().len(),
        }
    }

    pub fn to_motion3_json(&self) -> String {
        match self {
            Live2dMotion::Unity(c) => c.to_motion3_json(),
            Live2dMotion::Cubism { raw_json, .. } => raw_json.clone(),
        }
    }

    pub fn apply_at(&self, runtime: &mut ModelRuntime, time: f32) {
        match self {
            Live2dMotion::Unity(clip) => {
                for track in &clip.tracks {
                    match &track.target {
                        ClipTrackTarget::Parameter(id) => {
                            let v = track.curve.evaluate(time);
                            if v.is_finite() {
                                runtime.set_parameter(id, v);
                            }
                        }
                        ClipTrackTarget::PartOpacity(id) => {
                            let v = track.curve.evaluate(time);
                            if v.is_finite() {
                                runtime.set_part_opacity(id, v);
                            }
                        }
                        ClipTrackTarget::Other { .. } => {}
                    }
                }
            }
            Live2dMotion::Cubism { motion, .. } => {
                let mut player = MotionPlayer::new(motion.clone());
                if time > 0.0 {
                    player.tick(time);
                }
                player.apply(runtime);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct PhysicsRigInfo {
    pub id: String,
    pub name: String,
    pub input_count: usize,
    pub output_count: usize,
    pub vertex_count: usize,
}

#[derive(Debug, Clone)]
pub struct Live2dPhysicsEngine {
    physics: Physics3,
    strands: Vec<Vec<PhysicsParticle>>,
    pub rig_infos: Vec<PhysicsRigInfo>,
    pub default_gravity: [f32; 2],
    pub default_wind: [f32; 2],
}

impl Live2dPhysicsEngine {
    pub fn physics3(&self) -> &Physics3 {
        &self.physics
    }

    pub fn from_json_str(source: &str) -> Result<Self> {
        let physics =
            Physics3::from_json_str(source).map_err(|e| anyhow!("解析 physics3.json 失败: {}", e))?;
        let eff = physics.meta().effective_forces();
        let default_gravity = [eff.gravity().x(), eff.gravity().y()];
        let default_wind = [eff.wind().x(), eff.wind().y()];

        let dict: HashMap<&str, &str> = physics
            .meta()
            .physics_dictionary()
            .iter()
            .map(|d| (d.id(), d.name()))
            .collect();

        let mut strands = Vec::with_capacity(physics.settings().len());
        let mut rig_infos = Vec::with_capacity(physics.settings().len());
        let init_gravity = Vector2::new(default_gravity[0], default_gravity[1]);
        let init_wind = Vector2::new(default_wind[0], default_wind[1]);

        for setting in physics.settings() {
            let mut particles: Vec<PhysicsParticle> = setting
                .vertices()
                .iter()
                .map(|v| {
                    let pos = Vector2::new(v.position().x(), v.position().y());
                    PhysicsParticle::new(
                        pos,
                        pos,
                        Vector2::new(0.0, 0.0),
                        Vector2::new(0.0, 0.0),
                        init_gravity,
                        v.mobility(),
                        v.delay(),
                        v.acceleration(),
                        v.radius(),
                    )
                })
                .collect();
            stabilize_physics_particles(
                &mut particles,
                Vector2::new(0.0, 0.0),
                0.0,
                init_wind,
                0.001,
            );
            rig_infos.push(PhysicsRigInfo {
                id: setting.id().to_string(),
                name: dict
                    .get(setting.id())
                    .copied()
                    .unwrap_or(setting.id())
                    .to_string(),
                input_count: setting.inputs().len(),
                output_count: setting.outputs().len(),
                vertex_count: setting.vertices().len(),
            });
            strands.push(particles);
        }

        Ok(Self {
            physics,
            strands,
            rig_infos,
            default_gravity,
            default_wind,
        })
    }

    pub fn reset(&mut self) {
        let g = Vector2::new(self.default_gravity[0], self.default_gravity[1]);
        let w = Vector2::new(self.default_wind[0], self.default_wind[1]);
        for (setting, strand) in self.physics.settings().iter().zip(self.strands.iter_mut()) {
            for (v, p) in setting.vertices().iter().zip(strand.iter_mut()) {
                let pos = Vector2::new(v.position().x(), v.position().y());
                *p = PhysicsParticle::new(
                    pos,
                    pos,
                    Vector2::new(0.0, 0.0),
                    Vector2::new(0.0, 0.0),
                    g,
                    v.mobility(),
                    v.delay(),
                    v.acceleration(),
                    v.radius(),
                );
            }
            stabilize_physics_particles(strand, Vector2::new(0.0, 0.0), 0.0, w, 0.001);
        }
    }

    pub fn evaluate(
        &mut self,
        runtime: &mut ModelRuntime,
        dt: f32,
        gravity: [f32; 2],
        wind: [f32; 2],
    ) {
        let dt = dt.clamp(1.0 / 240.0, 1.0 / 20.0);
        let wind_vec = Vector2::new(wind[0], wind[1]);
        let grav_vec = Vector2::new(gravity[0], gravity[1]);

        for (setting, strand) in self.physics.settings().iter().zip(self.strands.iter_mut()) {
            if strand.len() < 2 {
                continue;
            }
            let norm_pos = setting.normalization().position();
            let norm_ang = setting.normalization().angle();
            let pos_range =
                PhysicsRange::new(norm_pos.minimum(), norm_pos.maximum(), norm_pos.default());
            let ang_range =
                PhysicsRange::new(norm_ang.minimum(), norm_ang.maximum(), norm_ang.default());

            let mut acc = PhysicsInputAccumulator::default();
            for input in setting.inputs() {
                if input.source().target() != "Parameter" {
                    continue;
                }
                let Some(info) = runtime.parameter_info(input.source().id()) else {
                    continue;
                };
                let prange = PhysicsRange::new(info.minimum(), info.maximum(), info.default());
                match input.kind() {
                    PhysicsValueKind::X => acc.add_translation_x(
                        info.value(),
                        prange,
                        pos_range,
                        input.reflect(),
                        input.weight(),
                    ),
                    PhysicsValueKind::Y => acc.add_translation_y(
                        info.value(),
                        prange,
                        pos_range,
                        input.reflect(),
                        input.weight(),
                    ),
                    PhysicsValueKind::Angle => acc.add_angle(
                        info.value(),
                        prange,
                        ang_range,
                        input.reflect(),
                        input.weight(),
                    ),
                }
            }

            let rad = (-acc.angle()).to_radians();
            let (s, c) = rad.sin_cos();
            let tx = acc.translation_x() * c - acc.translation_y() * s;
            let ty = acc.translation_x() * s + acc.translation_y() * c;

            // Convert custom gravity direction into base angle offset
            let base_grav_angle = gravity[0].atan2(-gravity[1]).to_degrees();

            update_physics_particles(
                strand,
                Vector2::new(tx, ty),
                acc.angle() + base_grav_angle,
                wind_vec,
                0.001,
                dt,
                1.0,
            );

            let positions: Vec<Vector2> = strand.iter().map(|p| p.position()).collect();
            for output in setting.outputs() {
                if output.destination().target() != "Parameter" {
                    continue;
                }
                let vi = output.vertex_index() as usize;
                if vi == 0 || vi >= positions.len() {
                    continue;
                }
                let cur = positions[vi];
                let prev = positions[vi - 1];
                let translation = Vector2::new(cur.x() - prev.x(), cur.y() - prev.y());

                let raw_out = match output.kind() {
                    PhysicsValueKind::X => {
                        physics_output_translation_x(translation, output.reflect())
                    }
                    PhysicsValueKind::Y => {
                        physics_output_translation_y(translation, output.reflect())
                    }
                    PhysicsValueKind::Angle => {
                        let parent_g =
                            parent_gravity_for_physics_output(&positions, vi, grav_vec)
                                .unwrap_or(grav_vec);
                        physics_output_angle_with_parent_gravity(
                            translation,
                            parent_g,
                            output.reflect(),
                        )
                    }
                };

                let scaled = raw_out * output.scale();
                let weight = (output.weight() / 100.0).clamp(0.0, 1.0);
                if let Some(info) = runtime.parameter_info(output.destination().id()) {
                    let blended = info.value() * (1.0 - weight) + scaled * weight;
                    if blended.is_finite() {
                        runtime.set_parameter(output.destination().id(), blended);
                    }
                }
            }
        }
    }
}

pub struct Live2dScene {
    pub model_name: String,
    pub moc3_bytes: Vec<u8>,
    pub runtime: ModelRuntime,
    pub textures: Arc<Vec<Live2dTexture>>,
    pub physics: Option<Live2dPhysicsEngine>,
    pub physics3_json: Option<String>,
    pub motions: Vec<Live2dMotion>,
    pub expressions: Vec<(String, Expression3)>,
    pub param_display_names: HashMap<String, String>,
    pub part_display_names: HashMap<String, String>,
    pub look_parameters: Vec<LookParamConfig>,
    pub hit_area_names: Vec<String>,
    pub model_bounds: [f32; 4], // [min_x, min_y, max_x, max_y]

    // Drawable <-> Part topology parsed from .moc3 (universal, zero hardcoding)
    pub drawable_ids: Vec<String>,
    pub drawable_parent_parts: Vec<Option<usize>>,
    pub part_parent_indices: Vec<Option<usize>>,

    // Interactive playback state
    pub active_motion: Option<usize>,
    pub motion_time: f32,
    pub playing: bool,
    pub loop_motion: bool,
    pub playback_speed: f32,
    pub active_expression: Option<usize>,
    pub physics_enabled: bool,
    pub look_at_enabled: bool,
    pub breathing_enabled: bool,
    pub gravity: [f32; 2],
    pub wind: [f32; 2],
    pub manual_param_overrides: HashMap<usize, f32>,
    pub manual_part_opacities: HashMap<usize, f32>,
    /// Temporary non-destructive part or single-mesh solo/isolate mode (hides all other drawables)
    pub solo_part_index: Option<usize>,
    pub solo_drawable_index: Option<usize>,
    smoothed_look: [f32; 2],
    elapsed_time: f32,
    pub texture_generation: u64,
}

impl Live2dScene {
    pub fn from_unity_extract(
        extract: &UnityLive2dExtract,
        pkg: &UnityModPackage,
        generation: u64,
    ) -> Result<Self> {
        let mut textures = Vec::new();
        for &tidx in &extract.texture_indices {
            if let Some(t) = pkg.textures.get(tidx) {
                textures.push(Live2dTexture {
                    name: t.name.clone(),
                    width: t.width,
                    height: t.height,
                    rgba: t.rgba.clone(),
                });
            }
        }

        let mut motions: Vec<Live2dMotion> = pkg
            .animations
            .iter()
            .filter(|a| a.live2d_track_count() > 0)
            .cloned()
            .map(Live2dMotion::Unity)
            .collect();

        for (name, json) in &extract.extra_motion3_jsons {
            if let Ok(m) = Motion3::from_json_str(json) {
                motions.push(Live2dMotion::Cubism {
                    name: name.clone(),
                    motion: m,
                    raw_json: json.clone(),
                });
            }
        }

        let mut expressions = Vec::new();
        for (name, json) in &extract.extra_exp3_jsons {
            if let Ok(e) = Expression3::from_json_str(json) {
                expressions.push((name.clone(), e));
            }
        }

        let pose = extract
            .pose3_json
            .as_deref()
            .and_then(|s| Pose3::from_json_str(s).ok());

        let runtime = build_runtime_from_moc3(&extract.model_name, &extract.moc3_bytes, textures.len(), pose)?;

        let physics = extract
            .physics3_json
            .as_deref()
            .and_then(|s| Live2dPhysicsEngine::from_json_str(s).ok());

        let mut look_parameters = extract.look_parameters.clone();
        if look_parameters.is_empty() {
            look_parameters = default_look_parameters(&runtime);
        }

        Ok(Self::finalize(
            extract.model_name.clone(),
            extract.moc3_bytes.clone(),
            runtime,
            textures,
            physics,
            extract.physics3_json.clone(),
            motions,
            expressions,
            extract.param_display_names.clone(),
            extract.part_display_names.clone(),
            look_parameters,
            extract.hit_area_names.clone(),
            generation,
        ))
    }

    pub fn from_model3_json(model3_path: &Path, generation: u64) -> Result<Self> {
        let model_dir = model3_path
            .parent()
            .ok_or_else(|| anyhow!("无效的 model3.json 路径"))?;
        let model_text = std::fs::read_to_string(model3_path)?;
        let model3 = Model3::from_json_str(&model_text)
            .map_err(|e| anyhow!("解析 model3.json 失败: {}", e))?;

        let moc_path = model_dir.join(model3.moc());
        let moc3_bytes = std::fs::read(&moc_path)
            .with_context(|| format!("读取 moc3 失败: {}", moc_path.display()))?;

        let mut textures = Vec::new();
        for rel in model3.textures() {
            let tp = model_dir.join(rel);
            let img = image::open(&tp)
                .with_context(|| format!("读取贴图失败: {}", tp.display()))?
                .to_rgba8();
            textures.push(Live2dTexture {
                name: rel.clone(),
                width: img.width(),
                height: img.height(),
                rgba: img.into_raw(),
            });
        }

        let pose = model3
            .pose()
            .and_then(|p| std::fs::read_to_string(model_dir.join(p)).ok())
            .and_then(|s| Pose3::from_json_str(&s).ok());

        let physics3_json = model3
            .physics()
            .and_then(|p| std::fs::read_to_string(model_dir.join(p)).ok());
        let physics = physics3_json
            .as_deref()
            .and_then(|s| Live2dPhysicsEngine::from_json_str(s).ok());

        let mut param_display_names = HashMap::new();
        let mut part_display_names = HashMap::new();
        if let Some(cdi_rel) = model3.display_info() {
            if let Ok(cdi_text) = std::fs::read_to_string(model_dir.join(cdi_rel)) {
                if let Ok(cdi) = Cdi3::from_json_str(&cdi_text) {
                    for p in cdi.parameters() {
                        if !p.name().is_empty() {
                            param_display_names.insert(p.id().to_string(), p.name().to_string());
                        }
                    }
                    for p in cdi.parts() {
                        if !p.name().is_empty() {
                            part_display_names.insert(p.id().to_string(), p.name().to_string());
                        }
                    }
                }
            }
        }

        let mut motions = Vec::new();
        for (group, refs) in model3.motions() {
            for (idx, mref) in refs.iter().enumerate() {
                let mp = model_dir.join(mref.file());
                if let Ok(raw_json) = std::fs::read_to_string(&mp) {
                    if let Ok(motion) = Motion3::from_json_str(&raw_json) {
                        let name = if refs.len() == 1 {
                            group.clone()
                        } else {
                            format!("{}_{}", group, idx)
                        };
                        motions.push(Live2dMotion::Cubism {
                            name,
                            motion,
                            raw_json,
                        });
                    }
                }
            }
        }

        // Also discover loose .motion3.json files if model3.json had none
        if motions.is_empty() {
            collect_loose_motions(model_dir, &mut motions);
        }

        let mut expressions = Vec::new();
        for eref in model3.expressions() {
            let ep = model_dir.join(eref.file());
            if let Ok(raw) = std::fs::read_to_string(&ep) {
                if let Ok(exp) = Expression3::from_json_str(&raw) {
                    expressions.push((eref.name().to_string(), exp));
                }
            }
        }

        let hit_area_names: Vec<String> = model3
            .hit_areas()
            .iter()
            .map(|h| h.name().to_string())
            .collect();

        let model_name = model3_path
            .file_name()
            .map(|s| {
                s.to_string_lossy()
                    .trim_end_matches(".model3.json")
                    .to_string()
            })
            .unwrap_or_else(|| "live2d_model".to_string());

        let runtime = build_runtime_from_moc3_with_model(model3, &moc3_bytes, pose)?;
        let look_parameters = default_look_parameters(&runtime);

        Ok(Self::finalize(
            model_name,
            moc3_bytes,
            runtime,
            textures,
            physics,
            physics3_json,
            motions,
            expressions,
            param_display_names,
            part_display_names,
            look_parameters,
            hit_area_names,
            generation,
        ))
    }

    pub fn from_bare_moc3(moc3_path: &Path, generation: u64) -> Result<Self> {
        let model_dir = moc3_path
            .parent()
            .ok_or_else(|| anyhow!("无效的 moc3 路径"))?;
        let moc3_bytes = std::fs::read(moc3_path)?;
        let model_name = moc3_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "live2d_model".to_string());

        // Scan sibling & texture subdirs for PNG/JPG/WebP textures
        let mut tex_paths = Vec::new();
        for dir in [
            model_dir.to_path_buf(),
            model_dir.join("textures"),
            model_dir.join(format!("{}.2048", model_name)),
            model_dir.join(format!("{}.4096", model_name)),
            model_dir.join(format!("{}.1024", model_name)),
        ] {
            if dir.is_dir() {
                if let Ok(rd) = std::fs::read_dir(&dir) {
                    for entry in rd.flatten() {
                        let p = entry.path();
                        if p.is_file() {
                            if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                                if matches!(
                                    ext.to_ascii_lowercase().as_str(),
                                    "png" | "jpg" | "jpeg" | "webp"
                                ) {
                                    tex_paths.push(p);
                                }
                            }
                        }
                    }
                }
            }
        }
        tex_paths.sort();
        tex_paths.dedup();

        let mut textures = Vec::new();
        for tp in tex_paths {
            if let Ok(img) = image::open(&tp) {
                let rgba = img.to_rgba8();
                textures.push(Live2dTexture {
                    name: tp
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    width: rgba.width(),
                    height: rgba.height(),
                    rgba: rgba.into_raw(),
                });
            }
        }

        let mut physics3_json = None;
        let mut pose = None;
        let mut param_display_names = HashMap::new();
        let mut part_display_names = HashMap::new();
        if let Ok(rd) = std::fs::read_dir(model_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                let fname = p
                    .file_name()
                    .map(|s| s.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                if fname.ends_with(".physics3.json") && physics3_json.is_none() {
                    physics3_json = std::fs::read_to_string(&p).ok();
                } else if fname.ends_with(".pose3.json") && pose.is_none() {
                    pose = std::fs::read_to_string(&p)
                        .ok()
                        .and_then(|s| Pose3::from_json_str(&s).ok());
                } else if fname.ends_with(".cdi3.json") {
                    if let Ok(s) = std::fs::read_to_string(&p) {
                        if let Ok(cdi) = Cdi3::from_json_str(&s) {
                            for item in cdi.parameters() {
                                if !item.name().is_empty() {
                                    param_display_names
                                        .insert(item.id().to_string(), item.name().to_string());
                                }
                            }
                            for item in cdi.parts() {
                                if !item.name().is_empty() {
                                    part_display_names
                                        .insert(item.id().to_string(), item.name().to_string());
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut motions = Vec::new();
        collect_loose_motions(model_dir, &mut motions);

        let runtime = build_runtime_from_moc3(&model_name, &moc3_bytes, textures.len(), pose)?;
        let physics = physics3_json
            .as_deref()
            .and_then(|s| Live2dPhysicsEngine::from_json_str(s).ok());
        let look_parameters = default_look_parameters(&runtime);

        Ok(Self::finalize(
            model_name,
            moc3_bytes,
            runtime,
            textures,
            physics,
            physics3_json,
            motions,
            Vec::new(),
            param_display_names,
            part_display_names,
            look_parameters,
            Vec::new(),
            generation,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize(
        model_name: String,
        moc3_bytes: Vec<u8>,
        runtime: ModelRuntime,
        textures: Vec<Live2dTexture>,
        physics: Option<Live2dPhysicsEngine>,
        physics3_json: Option<String>,
        motions: Vec<Live2dMotion>,
        expressions: Vec<(String, Expression3)>,
        param_display_names: HashMap<String, String>,
        part_display_names: HashMap<String, String>,
        look_parameters: Vec<LookParamConfig>,
        hit_area_names: Vec<String>,
        texture_generation: u64,
    ) -> Self {
        let model_bounds = compute_model_bounds(&runtime);
        let default_motion = motions
            .iter()
            .position(|m| m.name().eq_ignore_ascii_case("idle"))
            .or_else(|| if !motions.is_empty() { Some(0) } else { None });
        let loop_motion = default_motion
            .map(|i| motions[i].is_looping_default())
            .unwrap_or(true);
        let (gravity, wind) = physics
            .as_ref()
            .map(|p| (p.default_gravity, p.default_wind))
            .unwrap_or(([0.0, -1.0], [0.0, 0.0]));
        let (drawable_ids, drawable_parent_parts, part_parent_indices) =
            extract_moc3_topology(&moc3_bytes, runtime.meshes().len(), runtime.part_ids().len());

        Self {
            model_name,
            moc3_bytes,
            runtime,
            textures: Arc::new(textures),
            physics,
            physics3_json,
            motions,
            expressions,
            param_display_names,
            part_display_names,
            look_parameters,
            hit_area_names,
            model_bounds,
            drawable_ids,
            drawable_parent_parts,
            part_parent_indices,
            active_motion: default_motion,
            motion_time: 0.0,
            playing: default_motion.is_some(),
            loop_motion,
            playback_speed: 1.0,
            active_expression: None,
            physics_enabled: true,
            look_at_enabled: true,
            breathing_enabled: true,
            gravity,
            wind,
            manual_param_overrides: HashMap::new(),
            manual_part_opacities: HashMap::new(),
            solo_part_index: None,
            solo_drawable_index: None,
            smoothed_look: [0.0, 0.0],
            elapsed_time: 0.0,
            texture_generation,
        }
    }

    pub fn select_motion(&mut self, index: Option<usize>) {
        self.active_motion = index;
        self.motion_time = 0.0;
        if let Some(i) = index {
            if let Some(m) = self.motions.get(i) {
                self.loop_motion = m.is_looping_default();
                self.playing = true;
            }
        } else {
            self.playing = false;
        }
    }

    /// Hot-swap `.moc3` model bytes while preserving active motion, overrides, and display names.
    pub fn reload_moc3_preserving_state(&mut self, moc3_bytes: Vec<u8>) -> Result<()> {
        let runtime =
            build_runtime_from_moc3(&self.model_name, &moc3_bytes, self.textures.len(), None)?;
        let (drawable_ids, drawable_parent_parts, part_parent_indices) =
            extract_moc3_topology(&moc3_bytes, runtime.meshes().len(), runtime.part_ids().len());
        let p_cnt = runtime.parameter_ids().len();
        let part_cnt = runtime.part_ids().len();
        self.manual_param_overrides.retain(|&k, _| k < p_cnt);
        self.manual_part_opacities.retain(|&k, _| k < part_cnt);
        if let Some(sp) = self.solo_part_index {
            if sp >= part_cnt {
                self.solo_part_index = None;
            }
        }
        if let Some(sd) = self.solo_drawable_index {
            if sd >= runtime.meshes().len() {
                self.solo_drawable_index = None;
            }
        }
        self.moc3_bytes = moc3_bytes;
        self.runtime = runtime;
        self.drawable_ids = drawable_ids;
        self.drawable_parent_parts = drawable_parent_parts;
        self.part_parent_indices = part_parent_indices;
        Ok(())
    }

    /// Hot-swap `.moc3` model bytes and rebuild runtime + auto-framing bounds immediately.
    pub fn reload_moc3(&mut self, moc3_bytes: Vec<u8>) -> Result<()> {
        let runtime = build_runtime_from_moc3(&self.model_name, &moc3_bytes, self.textures.len(), None)?;
        let (drawable_ids, drawable_parent_parts, part_parent_indices) =
            extract_moc3_topology(&moc3_bytes, runtime.meshes().len(), runtime.part_ids().len());
        self.model_bounds = compute_model_bounds(&runtime);
        self.moc3_bytes = moc3_bytes;
        self.runtime = runtime;
        self.drawable_ids = drawable_ids;
        self.drawable_parent_parts = drawable_parent_parts;
        self.part_parent_indices = part_parent_indices;
        self.manual_param_overrides.clear();
        self.manual_part_opacities.clear();
        self.solo_part_index = None;
        self.solo_drawable_index = None;
        Ok(())
    }

    /// Returns true if every ArtMesh owned by `part_idx` (and descendants) has zero opacity or zero triangles in the current moc3.
    pub fn part_is_hidden_in_moc(&self, part_idx: usize) -> bool {
        let drawables = self.drawables_for_part(part_idx, true);
        if drawables.is_empty() {
            return false;
        }
        let meshes = self.runtime.meshes();
        drawables.iter().all(|&d| {
            meshes
                .get(d)
                .is_none_or(|m| m.indices().is_empty() || m.opacity() <= 0.001)
        })
    }

    /// Returns true if a Part has been deleted (marked invisible & disabled with no active drawables).
    pub fn part_is_deleted(&self, part_idx: usize) -> bool {
        let drawables = self.drawables_for_part(part_idx, true);
        let all_empty = !drawables.is_empty()
            && drawables.iter().all(|&d| {
                self.runtime
                    .meshes()
                    .get(d)
                    .is_none_or(|m| m.indices().is_empty())
            });
        all_empty
    }

    /// Return `.moc3` bytes with all live + committed part opacity & parameter default overrides permanently baked in.
    pub fn baked_moc3_bytes(
        &self,
        committed_part_ops: &HashMap<String, f32>,
        committed_param_defs: &HashMap<String, f32>,
    ) -> Result<(Vec<u8>, bool)> {
        let mut part_idx_ops: HashMap<usize, f32> = HashMap::new();
        for (pid, &op) in committed_part_ops {
            if let Some(idx) = self.runtime.part_index(pid) {
                part_idx_ops.insert(idx, op);
            }
        }
        for (&idx, &op) in &self.manual_part_opacities {
            part_idx_ops.insert(idx, op);
        }

        let mut param_idx_defs: HashMap<usize, f32> = HashMap::new();
        for (pid, &val) in committed_param_defs {
            if let Some(idx) = self.runtime.parameter_index(pid) {
                param_idx_defs.insert(idx, val);
            }
        }
        for (&idx, &val) in &self.manual_param_overrides {
            param_idx_defs.insert(idx, val);
        }

        if part_idx_ops.is_empty() && param_idx_defs.is_empty() {
            return Ok((self.moc3_bytes.clone(), false));
        }

        let mut out = self.moc3_bytes.clone();
        if !part_idx_ops.is_empty() {
            moc3_edit::patch_moc3_part_opacities(&mut out, &part_idx_ops)?;
        }
        if !param_idx_defs.is_empty() {
            moc3_edit::patch_moc3_parameter_defaults(&mut out, &param_idx_defs)?;
        }
        Ok((out, true))
    }

    /// Returns the exact set of drawable (ArtMesh) indices to display when Solo Mode is active.
    /// Never includes drawables owned directly by ancestor container parts.
    pub fn effective_solo_drawables(&self) -> Option<Vec<usize>> {
        if let Some(didx) = self.solo_drawable_index {
            return Some(vec![didx]);
        }
        self.solo_part_index
            .map(|pidx| self.drawables_for_part(pidx, true))
    }

    /// Human-readable label for a part (display name if available, otherwise raw Part ID).
    pub fn part_display_label(&self, part_idx: usize) -> String {
        let Some(id) = self.runtime.part_ids().get(part_idx) else {
            return format!("Part#{}", part_idx);
        };
        self.part_display_names
            .get(id)
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| id.clone())
    }

    /// Ancestor chain from root part down to `part_idx` (inclusive).
    pub fn part_breadcrumb(&self, part_idx: usize) -> Vec<(usize, String)> {
        let mut chain = Vec::new();
        let mut cur = Some(part_idx);
        let mut guard = 0usize;
        while let Some(idx) = cur {
            chain.push((idx, self.part_display_label(idx)));
            cur = self.part_parent_indices.get(idx).copied().flatten();
            guard += 1;
            if guard > self.part_parent_indices.len().max(1) {
                break;
            }
        }
        chain.reverse();
        chain
    }

    /// Returns `part_idx` plus all descendant part indices in the part tree.
    pub fn part_descendant_indices(&self, part_idx: usize) -> Vec<usize> {
        let mut result = vec![part_idx];
        let mut cursor = 0usize;
        while cursor < result.len() {
            let parent = result[cursor];
            cursor += 1;
            for (i, &p) in self.part_parent_indices.iter().enumerate() {
                if p == Some(parent) && !result.contains(&i) {
                    result.push(i);
                }
            }
        }
        result
    }

    /// All drawable (ArtMesh) indices owned by `part_idx` (optionally including child parts).
    pub fn drawables_for_part(&self, part_idx: usize, include_descendants: bool) -> Vec<usize> {
        let part_set: Vec<usize> = if include_descendants {
            self.part_descendant_indices(part_idx)
        } else {
            vec![part_idx]
        };
        self.drawable_parent_parts
            .iter()
            .enumerate()
            .filter_map(|(didx, p)| {
                let p = (*p)?;
                part_set.contains(&p).then_some(didx)
            })
            .collect()
    }

    /// Returns the first Live2D texture atlas slot index used by `part_idx` (including descendants).
    pub fn part_primary_texture_slot(&self, part_idx: usize) -> Option<usize> {
        let drawables = self.drawables_for_part(part_idx, true);
        let meshes = self.runtime.meshes();
        for didx in drawables {
            if let Some(m) = meshes.get(didx) {
                if !m.indices().is_empty() && !m.vertices().is_empty() {
                    if let Ok(slot) = usize::try_from(m.texture_index()) {
                        return Some(slot);
                    }
                }
            }
        }
        None
    }

    /// Pixel-exact hit-test returning ALL drawables covering `world_pos` front-to-back (including sampled alpha & UV).
    pub fn pick_all_drawables_at_world(
        &self,
        world_pos: [f32; 2],
        alpha_threshold: u8,
        include_hidden: bool,
    ) -> Vec<(usize, Option<usize>, [f32; 2], u8)> {
        let meshes = self.runtime.meshes();
        let infos: Vec<_> = meshes
            .iter()
            .map(mocari::render::common::DrawableInfo::from_mesh)
            .collect();
        let order = mocari::render::common::draw_order_indices(&infos);
        let solo = self.effective_solo_drawables();
        let mut hits = Vec::new();

        for &didx in order.iter().rev() {
            if let Some(ref allow) = solo {
                if !allow.contains(&didx) {
                    continue;
                }
            }
            let mesh = &meshes[didx];
            if (!include_hidden && mesh.opacity() <= 0.01)
                || mesh.indices().is_empty()
                || mesh.vertices().is_empty()
            {
                continue;
            }
            let verts = mesh.vertices();
            let tex = usize::try_from(mesh.texture_index())
                .ok()
                .and_then(|ti| self.textures.get(ti))
                .or_else(|| self.textures.first());

            for tri in mesh.indices().chunks_exact(3) {
                let (v0, v1, v2) = (
                    &verts[tri[0] as usize],
                    &verts[tri[1] as usize],
                    &verts[tri[2] as usize],
                );
                let p0 = v0.position();
                let p1 = v1.position();
                let p2 = v2.position();
                let area = (p2[0] - p0[0]) * (p1[1] - p0[1]) - (p2[1] - p0[1]) * (p1[0] - p0[0]);
                if area.abs() < 1e-6 {
                    continue;
                }
                let inv = 1.0 / area;
                let w0 = ((world_pos[0] - p1[0]) * (p2[1] - p1[1])
                    - (world_pos[1] - p1[1]) * (p2[0] - p1[0]))
                    * inv;
                let w1 = ((world_pos[0] - p2[0]) * (p0[1] - p2[1])
                    - (world_pos[1] - p2[1]) * (p0[0] - p2[0]))
                    * inv;
                let w2 = 1.0 - w0 - w1;
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    let uv0 = v0.uv();
                    let uv1 = v1.uv();
                    let uv2 = v2.uv();
                    let u = (uv0[0] * w0 + uv1[0] * w1 + uv2[0] * w2).clamp(0.0, 1.0);
                    let v = (uv0[1] * w0 + uv1[1] * w1 + uv2[1] * w2).clamp(0.0, 1.0);
                    let sampled_alpha = if let Some(t) = tex {
                        let px = ((u * (t.width.saturating_sub(1)) as f32).round() as usize)
                            .min(t.width.saturating_sub(1) as usize);
                        let py = ((v * (t.height.saturating_sub(1)) as f32).round() as usize)
                            .min(t.height.saturating_sub(1) as usize);
                        let a_idx = (py * t.width as usize + px) * 4 + 3;
                        t.rgba.get(a_idx).copied().unwrap_or(255)
                    } else {
                        255
                    };
                    if sampled_alpha >= alpha_threshold {
                        let p_idx = self.drawable_parent_parts.get(didx).copied().flatten();
                        hits.push((didx, p_idx, [u, v], sampled_alpha));
                        break;
                    }
                }
            }
        }
        hits
    }

    /// Pixel-exact hit-test at Live2D world coordinates (front-to-back by draw order, respecting alpha).
    /// Returns `(drawable_index, owning_part_index)`.
    pub fn pick_drawable_at_world(&self, world_pos: [f32; 2]) -> Option<(usize, Option<usize>)> {
        let meshes = self.runtime.meshes();
        let infos: Vec<_> = meshes
            .iter()
            .map(mocari::render::common::DrawableInfo::from_mesh)
            .collect();
        let order = mocari::render::common::draw_order_indices(&infos);

        for &didx in order.iter().rev() {
            let mesh = &meshes[didx];
            if mesh.opacity() <= 0.05 || mesh.indices().is_empty() || mesh.vertices().is_empty() {
                continue;
            }
            let verts = mesh.vertices();
            let tex = usize::try_from(mesh.texture_index())
                .ok()
                .and_then(|ti| self.textures.get(ti))
                .or_else(|| self.textures.first());

            for tri in mesh.indices().chunks_exact(3) {
                let (v0, v1, v2) = (
                    &verts[tri[0] as usize],
                    &verts[tri[1] as usize],
                    &verts[tri[2] as usize],
                );
                let p0 = v0.position();
                let p1 = v1.position();
                let p2 = v2.position();
                let area = (p2[0] - p0[0]) * (p1[1] - p0[1]) - (p2[1] - p0[1]) * (p1[0] - p0[0]);
                if area.abs() < 1e-6 {
                    continue;
                }
                let inv = 1.0 / area;
                let w0 = ((world_pos[0] - p1[0]) * (p2[1] - p1[1])
                    - (world_pos[1] - p1[1]) * (p2[0] - p1[0]))
                    * inv;
                let w1 = ((world_pos[0] - p2[0]) * (p0[1] - p2[1])
                    - (world_pos[1] - p2[1]) * (p0[0] - p2[0]))
                    * inv;
                let w2 = 1.0 - w0 - w1;
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    let alpha_ok = if let Some(t) = tex {
                        let uv0 = v0.uv();
                        let uv1 = v1.uv();
                        let uv2 = v2.uv();
                        let u = (uv0[0] * w0 + uv1[0] * w1 + uv2[0] * w2).clamp(0.0, 1.0);
                        let v = (uv0[1] * w0 + uv1[1] * w1 + uv2[1] * w2).clamp(0.0, 1.0);
                        let px = ((u * (t.width.saturating_sub(1)) as f32).round() as usize)
                            .min(t.width.saturating_sub(1) as usize);
                        let py = ((v * (t.height.saturating_sub(1)) as f32).round() as usize)
                            .min(t.height.saturating_sub(1) as usize);
                        let a_idx = (py * t.width as usize + px) * 4 + 3;
                        t.rgba.get(a_idx).copied().unwrap_or(255) >= 16
                    } else {
                        true
                    };
                    if alpha_ok {
                        let p_idx = self.drawable_parent_parts.get(didx).copied().flatten();
                        return Some((didx, p_idx));
                    }
                }
            }
        }
        None
    }

    /// Returns true if the Live2D scene is actively animating or converging and needs another frame.
    pub fn needs_continuous_repaint(&self, target_look: Option<[f32; 2]>) -> bool {
        if self.playing && self.active_motion.is_some() {
            return true;
        }
        if self.breathing_enabled && self.active_motion.is_none() {
            return true;
        }
        if self.physics_enabled && self.physics.is_some() {
            return true;
        }
        let target = if self.look_at_enabled {
            target_look.unwrap_or([0.0, 0.0])
        } else {
            [0.0, 0.0]
        };
        (target[0] - self.smoothed_look[0]).abs() > 1e-3
            || (target[1] - self.smoothed_look[1]).abs() > 1e-3
    }

    pub fn step(&mut self, dt: f32, target_look: Option<[f32; 2]>) {
        let dt = dt.clamp(0.0, 0.1);
        self.elapsed_time += dt;

        // 1. Reset to default pose
        self.runtime.reset_parameters();
        self.runtime.reset_part_opacities();

        // 2. Motion playback
        if let Some(idx) = self.active_motion {
            if let Some(motion) = self.motions.get(idx) {
                let dur = motion.duration();
                if self.playing {
                    self.motion_time += dt * self.playback_speed;
                    if self.motion_time >= dur {
                        if self.loop_motion {
                            self.motion_time %= dur;
                        } else {
                            self.motion_time = dur;
                            self.playing = false;
                        }
                    }
                }
                motion.apply_at(&mut self.runtime, self.motion_time);
            }
        }

        // 3. Expression override
        if let Some(eidx) = self.active_expression {
            if let Some((_, exp)) = self.expressions.get(eidx) {
                for ep in exp.parameters() {
                    if let Some(cur) = self.runtime.parameter_value(ep.id()) {
                        let next = apply_expression_parameter(cur, ep, 1.0);
                        self.runtime.set_parameter(ep.id(), next);
                    }
                }
            }
        }

        // 4. Subtle breathing when no motion is active (or idle breathing)
        if self.breathing_enabled && self.active_motion.is_none() {
            let breath = 0.5 + 0.5 * (self.elapsed_time * 1.9).sin();
            self.runtime.set_parameter("ParamBreath", breath);
        }

        // 5. Smooth mouse look-at tracking
        let target = if self.look_at_enabled {
            target_look.unwrap_or([0.0, 0.0])
        } else {
            [0.0, 0.0]
        };
        let lerp = (dt * 8.0).clamp(0.0, 1.0);
        self.smoothed_look[0] += (target[0] - self.smoothed_look[0]) * lerp;
        self.smoothed_look[1] += (target[1] - self.smoothed_look[1]) * lerp;

        if self.look_at_enabled
            && (self.smoothed_look[0].abs() > 1e-4 || self.smoothed_look[1].abs() > 1e-4)
        {
            for lp in &self.look_parameters {
                let axis_val = match lp.axis {
                    0 => self.smoothed_look[0],
                    1 => self.smoothed_look[1],
                    2 => self.smoothed_look[0] * self.smoothed_look[1] * -0.5,
                    _ => 0.0,
                };
                if let Some(cur) = self.runtime.parameter_value(&lp.parameter_id) {
                    self.runtime
                        .set_parameter(&lp.parameter_id, cur + axis_val * lp.factor);
                }
            }
        }

        // 6. Manual parameter slider overrides
        for (&idx, &val) in &self.manual_param_overrides {
            self.runtime.set_parameter_by_index(idx, val);
        }

        // 7. Physics simulation
        if self.physics_enabled {
            if let Some(ref mut phys) = self.physics {
                phys.evaluate(&mut self.runtime, dt, self.gravity, self.wind);
            }
        }

        // 8. Manual part opacity overrides
        for (&idx, &op) in &self.manual_part_opacities {
            self.runtime.set_part_opacity_by_index(idx, op);
        }

        // 8.5 When Solo Mode is active, make sure the soloed target's part chain isn't zeroed out
        // (actual isolation is performed per-drawable in the renderers so ancestor drawables never leak!)
        if let Some(target_part) = self.solo_part_index.or_else(|| {
            self.solo_drawable_index
                .and_then(|d| self.drawable_parent_parts.get(d).copied().flatten())
        }) {
            let mut chain = self.part_descendant_indices(target_part);
            for (anc, _) in self.part_breadcrumb(target_part) {
                if !chain.contains(&anc) {
                    chain.push(anc);
                }
            }
            for p_idx in chain {
                self.runtime.set_part_opacity_by_index(p_idx, 1.0);
            }
        }

        // 9. Pose & Mesh deformation update
        self.runtime.apply_pose(dt);
        self.runtime.update_meshes();
    }

    pub fn export_standard_live2d_folder(&self, base_dir: &Path) -> Result<(usize, PathBuf)> {
        self.export_standard_live2d_folder_with_overrides(base_dir, &HashMap::new(), &HashMap::new())
    }

    pub fn export_standard_live2d_folder_with_overrides(
        &self,
        base_dir: &Path,
        committed_part_ops: &HashMap<String, f32>,
        committed_param_defs: &HashMap<String, f32>,
    ) -> Result<(usize, PathBuf)> {
        let safe_name: String = self
            .model_name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let safe_name = if safe_name.is_empty() {
            "model".to_string()
        } else {
            safe_name
        };

        // Always place exported files inside a same-name folder `<safe_name>` (unless base_dir already has that name)
        let out_dir: PathBuf = if base_dir
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(&safe_name))
        {
            base_dir.to_path_buf()
        } else {
            base_dir.join(&safe_name)
        };
        std::fs::create_dir_all(&out_dir)?;

        let mut files_written = 0usize;

        // 1. Write .moc3 (permanently baking any live + committed part hides / parameter overrides!)
        let moc_file = format!("{}.moc3", safe_name);
        let (final_moc, _) = self
            .baked_moc3_bytes(committed_part_ops, committed_param_defs)
            .unwrap_or_else(|_| (self.moc3_bytes.clone(), false));
        std::fs::write(out_dir.join(&moc_file), &final_moc)?;
        files_written += 1;

        // 2. Write textures/*.png
        let tex_dir = out_dir.join("textures");
        std::fs::create_dir_all(&tex_dir)?;
        let mut tex_refs = Vec::new();
        for (i, tex) in self.textures.iter().enumerate() {
            let fname = format!("texture_{:02}.png", i);
            let rel = format!("textures/{}", fname);
            if let Some(img) =
                image::RgbaImage::from_raw(tex.width, tex.height, tex.rgba.clone())
            {
                img.save(tex_dir.join(&fname))?;
                tex_refs.push(rel);
                files_written += 1;
            }
        }

        // 3. Write .physics3.json if present
        let physics_ref = if let Some(ref pjson) = self.physics3_json {
            let pfile = format!("{}.physics3.json", safe_name);
            std::fs::write(out_dir.join(&pfile), pjson)?;
            files_written += 1;
            Some(pfile)
        } else {
            None
        };

        // 4. Write motions/*.motion3.json
        let mut motions_map = serde_json::Map::new();
        if !self.motions.is_empty() {
            let mot_dir = out_dir.join("motions");
            std::fs::create_dir_all(&mot_dir)?;
            for motion in &self.motions {
                let mname: String = motion
                    .name()
                    .chars()
                    .map(|c| {
                        if c.is_alphanumeric() || c == '_' || c == '-' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                let fname = format!("{}.motion3.json", mname);
                let rel = format!("motions/{}", fname);
                std::fs::write(mot_dir.join(&fname), motion.to_motion3_json())?;
                files_written += 1;
                let group = if mname.eq_ignore_ascii_case("idle") {
                    "Idle".to_string()
                } else {
                    mname
                };
                motions_map.insert(group, serde_json::json!([{ "File": rel }]));
            }
        }

        // 5. Write .cdi3.json if display names exist
        let cdi_ref = if !self.param_display_names.is_empty() || !self.part_display_names.is_empty()
        {
            let cdi_file = format!("{}.cdi3.json", safe_name);
            let params: Vec<_> = self
                .runtime
                .parameter_ids()
                .iter()
                .map(|id| {
                    serde_json::json!({
                        "Id": id,
                        "GroupId": "",
                        "Name": self.param_display_names.get(id).cloned().unwrap_or_else(|| id.clone())
                    })
                })
                .collect();
            let parts: Vec<_> = self
                .runtime
                .part_ids()
                .iter()
                .map(|id| {
                    serde_json::json!({
                        "Id": id,
                        "Name": self.part_display_names.get(id).cloned().unwrap_or_else(|| id.clone())
                    })
                })
                .collect();
            let cdi = serde_json::json!({
                "Version": 3,
                "Parameters": params,
                "ParameterGroups": [],
                "Parts": parts
            });
            std::fs::write(
                out_dir.join(&cdi_file),
                serde_json::to_string_pretty(&cdi)?,
            )?;
            files_written += 1;
            Some(cdi_file)
        } else {
            None
        };

        // 6. Write .model3.json
        let mut file_refs = serde_json::Map::new();
        file_refs.insert("Moc".into(), serde_json::Value::String(moc_file));
        file_refs.insert("Textures".into(), serde_json::json!(tex_refs));
        if let Some(p) = physics_ref {
            file_refs.insert("Physics".into(), serde_json::Value::String(p));
        }
        if let Some(c) = cdi_ref {
            file_refs.insert("DisplayInfo".into(), serde_json::Value::String(c));
        }
        if !motions_map.is_empty() {
            file_refs.insert("Motions".into(), serde_json::Value::Object(motions_map));
        }
        let model3 = serde_json::json!({
            "Version": 3,
            "FileReferences": file_refs,
            "Groups": [],
            "HitAreas": self.hit_area_names.iter().map(|n| serde_json::json!({ "Id": n, "Name": n })).collect::<Vec<_>>()
        });
        let model3_file = format!("{}.model3.json", safe_name);
        std::fs::write(
            out_dir.join(&model3_file),
            serde_json::to_string_pretty(&model3)?,
        )?;
        files_written += 1;

        Ok((files_written, out_dir))
    }
}

fn extract_moc3_topology(
    moc3_bytes: &[u8],
    mesh_count: usize,
    part_count: usize,
) -> (Vec<String>, Vec<Option<usize>>, Vec<Option<usize>>) {
    let drawable_ids = Moc3Ids::parse(moc3_bytes)
        .map(|ids| ids.art_meshes().to_vec())
        .unwrap_or_else(|_| (0..mesh_count).map(|i| format!("ArtMesh{}", i)).collect());

    let drawable_parent_parts = Moc3OffscreenInfo::parse(moc3_bytes)
        .map(|off| {
            (0..mesh_count)
                .map(|i| {
                    off.drawable_parent_part_index(i)
                        .and_then(|p| usize::try_from(p).ok())
                        .filter(|&p| p < part_count)
                })
                .collect()
        })
        .unwrap_or_else(|_| vec![None; mesh_count]);

    let part_parent_indices = Moc3Parts::parse(moc3_bytes)
        .map(|parts| {
            (0..part_count)
                .map(|i| {
                    parts
                        .parent_part_index(i)
                        .and_then(|p| usize::try_from(p).ok())
                        .filter(|&p| p < part_count)
                })
                .collect()
        })
        .unwrap_or_else(|_| vec![None; part_count]);

    (drawable_ids, drawable_parent_parts, part_parent_indices)
}

fn build_runtime_from_moc3(
    model_name: &str,
    moc: &[u8],
    texture_count: usize,
    pose: Option<Pose3>,
) -> Result<ModelRuntime> {
    let tex_list: Vec<String> = (0..texture_count.max(1))
        .map(|i| format!("texture_{:02}.png", i))
        .collect();
    let synthetic_model_json = serde_json::json!({
        "Version": 3,
        "FileReferences": {
            "Moc": format!("{}.moc3", model_name),
            "Textures": tex_list
        }
    })
    .to_string();
    let model3 = Model3::from_json_str(&synthetic_model_json)
        .map_err(|e| anyhow!("构建合成 Model3 失败: {}", e))?;
    build_runtime_from_moc3_with_model(model3, moc, pose)
}

fn build_runtime_from_moc3_with_model(
    model3: Model3,
    moc: &[u8],
    pose: Option<Pose3>,
) -> Result<ModelRuntime> {
    if !moc.starts_with(b"MOC3") {
        bail!("无效的 MOC3 文件头");
    }
    let art_meshes = Moc3ArtMeshes::parse(moc).map_err(|e| anyhow!("解析 Moc3ArtMeshes 失败: {}", e))?;
    let art_mesh_keyforms =
        Moc3ArtMeshKeyforms::parse(moc).map_err(|e| anyhow!("解析 Moc3ArtMeshKeyforms 失败: {}", e))?;
    let deformers = Moc3Deformers::parse(moc).map_err(|e| anyhow!("解析 Moc3Deformers 失败: {}", e))?;
    let bindings =
        Moc3KeyformBindings::parse(moc).map_err(|e| anyhow!("解析 Moc3KeyformBindings 失败: {}", e))?;
    let ids = Moc3Ids::parse(moc).map_err(|e| anyhow!("解析 Moc3Ids 失败: {}", e))?;
    let offscreen =
        Moc3OffscreenInfo::parse(moc).map_err(|e| anyhow!("解析 Moc3OffscreenInfo 失败: {}", e))?;
    let glues = Moc3Glues::parse(moc).map_err(|e| anyhow!("解析 Moc3Glues 失败: {}", e))?;
    let parts = Moc3Parts::parse(moc).map_err(|e| anyhow!("解析 Moc3Parts 失败: {}", e))?;
    let canvas = Moc3CanvasInfo::parse(moc).map_err(|e| anyhow!("解析 Moc3CanvasInfo 失败: {}", e))?;
    let draw_order_groups =
        Moc3DrawOrderGroups::parse(moc).map_err(|e| anyhow!("解析 Moc3DrawOrderGroups 失败: {}", e))?;

    ModelRuntime::new(
        model3,
        canvas,
        art_meshes,
        art_mesh_keyforms,
        deformers,
        bindings,
        ids,
        offscreen,
        glues,
        parts,
        draw_order_groups,
        pose,
    )
    .ok_or_else(|| anyhow!("无法初始化 Live2D ModelRuntime"))
}

fn default_look_parameters(runtime: &ModelRuntime) -> Vec<LookParamConfig> {
    let candidates = [
        ("ParamAngleX", 0, 30.0),
        ("ParamAngleY", 1, 30.0),
        ("ParamAngleZ", 2, 15.0),
        ("ParamBodyAngleX", 0, 10.0),
        ("ParamEyeBallX", 0, 1.0),
        ("ParamEyeBallY", 1, 1.0),
    ];
    let mut out = Vec::new();
    for (id, axis, factor) in candidates {
        if runtime.parameter_index(id).is_some() {
            out.push(LookParamConfig {
                parameter_id: id.to_string(),
                axis,
                factor,
            });
        }
    }
    out
}

fn compute_model_bounds(runtime: &ModelRuntime) -> [f32; 4] {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for mesh in runtime.meshes() {
        if mesh.opacity() <= 0.01 {
            continue;
        }
        for v in mesh.vertices() {
            let [x, y] = v.position();
            if x.is_finite() && y.is_finite() {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if !min_x.is_finite() || (max_x - min_x) < 1e-4 {
        let c = runtime.canvas();
        let w = c.width().max(1.0);
        let h = c.height().max(1.0);
        return [-w * 0.5, -h * 0.5, w * 0.5, h * 0.5];
    }
    [min_x, min_y, max_x, max_y]
}

fn collect_loose_motions(dir: &Path, out: &mut Vec<Live2dMotion>) {
    let dirs = [dir.to_path_buf(), dir.join("motions"), dir.join("motion")];
    for d in dirs {
        if !d.is_dir() {
            continue;
        }
        if let Ok(rd) = std::fs::read_dir(&d) {
            let mut paths: Vec<_> = rd.flatten().map(|e| e.path()).collect();
            paths.sort();
            for p in paths {
                let fname = p
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                if fname.to_ascii_lowercase().ends_with(".motion3.json") {
                    if let Ok(raw_json) = std::fs::read_to_string(&p) {
                        if let Ok(motion) = Motion3::from_json_str(&raw_json) {
                            let name = fname
                                .trim_end_matches(".motion3.json")
                                .to_string();
                            out.push(Live2dMotion::Cubism {
                                name,
                                motion,
                                raw_json,
                            });
                        }
                    }
                }
            }
        }
    }
}
