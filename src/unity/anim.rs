#![allow(dead_code)]
use std::collections::HashMap;

use crate::unity::serialized::UnityValue;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipTrackTarget {
    Parameter(String),
    PartOpacity(String),
    Other { path: String, attribute: String },
}

#[derive(Debug, Clone)]
pub enum CurveData {
    Streamed(Vec<StreamedKey>),
    Dense {
        frame_count: usize,
        sample_rate: f32,
        begin_time: f32,
        samples: Vec<f32>,
    },
    Constant(f32),
    FloatKeys(Vec<FloatKeyframe>),
}

#[derive(Debug, Clone, Copy)]
pub struct StreamedKey {
    pub time: f32,
    pub coeff: [f32; 4],
}

#[derive(Debug, Clone, Copy)]
pub struct FloatKeyframe {
    pub time: f32,
    pub value: f32,
    pub in_slope: f32,
    pub out_slope: f32,
}

impl CurveData {
    pub fn evaluate(&self, t: f32) -> f32 {
        match self {
            CurveData::Constant(v) => *v,
            CurveData::Dense {
                frame_count,
                sample_rate,
                begin_time,
                samples,
            } => {
                if samples.is_empty() || *frame_count == 0 {
                    return 0.0;
                }
                if samples.len() == 1 || *sample_rate <= 0.0 {
                    return samples[0];
                }
                let f = ((t - *begin_time) * *sample_rate)
                    .clamp(0.0, (samples.len() - 1) as f32);
                let i0 = (f.floor() as usize).min(samples.len() - 1);
                let i1 = (i0 + 1).min(samples.len() - 1);
                let frac = f - i0 as f32;
                samples[i0] + (samples[i1] - samples[i0]) * frac
            }
            CurveData::Streamed(keys) => {
                if keys.is_empty() {
                    return 0.0;
                }
                if t <= keys[0].time {
                    return keys[0].coeff[3];
                }
                // Find last key with key.time <= t
                let idx = keys.partition_point(|k| k.time <= t).saturating_sub(1);
                let k = &keys[idx];
                if idx + 1 >= keys.len() {
                    return k.coeff[3];
                }
                let dt = (t - k.time).max(0.0);
                let c = k.coeff;
                ((c[0] * dt + c[1]) * dt + c[2]) * dt + c[3]
            }
            CurveData::FloatKeys(keys) => {
                if keys.is_empty() {
                    return 0.0;
                }
                if t <= keys[0].time || keys.len() == 1 {
                    return keys[0].value;
                }
                let last = keys.last().unwrap();
                if t >= last.time {
                    return last.value;
                }
                let hi = keys.partition_point(|k| k.time < t).min(keys.len() - 1);
                let lo = hi.saturating_sub(1);
                let k0 = &keys[lo];
                let k1 = &keys[hi];
                let dt = k1.time - k0.time;
                if dt <= 1e-6 {
                    return k0.value;
                }
                let u = ((t - k0.time) / dt).clamp(0.0, 1.0);
                let u2 = u * u;
                let u3 = u2 * u;
                let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
                let h10 = u3 - 2.0 * u2 + u;
                let h01 = -2.0 * u3 + 3.0 * u2;
                let h11 = u3 - u2;
                h00 * k0.value + h10 * dt * k0.out_slope + h01 * k1.value + h11 * dt * k1.in_slope
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct DecodedClipTrack {
    pub target: ClipTrackTarget,
    pub curve: CurveData,
}

#[derive(Debug, Clone)]
pub struct DecodedAnimationClip {
    pub path_id: i64,
    pub name: String,
    pub duration: f32,
    pub sample_rate: f32,
    pub looped: bool,
    pub tracks: Vec<DecodedClipTrack>,
}

impl DecodedAnimationClip {
    pub fn live2d_track_count(&self) -> usize {
        self.tracks
            .iter()
            .filter(|t| matches!(t.target, ClipTrackTarget::Parameter(_) | ClipTrackTarget::PartOpacity(_)))
            .count()
    }

    /// Export this decoded Unity AnimationClip to standard Live2D Cubism `.motion3.json` text!
    pub fn to_motion3_json(&self) -> String {
        let fps = if self.sample_rate > 1.0 {
            self.sample_rate
        } else {
            30.0
        };
        let duration = self.duration.max(0.033);
        let step_count = ((duration * fps).ceil() as usize).max(2).min(1800);

        let mut curves = Vec::new();
        let mut total_segment_count = 0usize;
        let mut total_point_count = 0usize;

        for track in &self.tracks {
            let (target_kind, id) = match &track.target {
                ClipTrackTarget::Parameter(id) => ("Parameter", id.as_str()),
                ClipTrackTarget::PartOpacity(id) => ("PartOpacity", id.as_str()),
                ClipTrackTarget::Other { .. } => continue,
            };

            let mut segments: Vec<f64> = Vec::new();
            match &track.curve {
                CurveData::Constant(v) => {
                    segments.push(0.0);
                    segments.push(*v as f64);
                    segments.push(0.0); // Linear segment type
                    segments.push(duration as f64);
                    segments.push(*v as f64);
                    total_segment_count += 1;
                    total_point_count += 2;
                }
                _ => {
                    let v0 = track.curve.evaluate(0.0);
                    segments.push(0.0);
                    segments.push(v0 as f64);
                    total_point_count += 1;
                    for s in 1..=step_count {
                        let t = (s as f32 / step_count as f32) * duration;
                        let v = track.curve.evaluate(t);
                        segments.push(0.0); // Linear segment
                        segments.push(t as f64);
                        segments.push(v as f64);
                        total_segment_count += 1;
                        total_point_count += 1;
                    }
                }
            }

            curves.push(serde_json::json!({
                "Target": target_kind,
                "Id": id,
                "Segments": segments,
            }));
        }

        let doc = serde_json::json!({
            "Version": 3,
            "Meta": {
                "Duration": duration,
                "Fps": fps,
                "Loop": self.looped,
                "AreBeziersRestricted": true,
                "CurveCount": curves.len(),
                "TotalSegmentCount": total_segment_count,
                "TotalPointCount": total_point_count,
                "UserDataCount": 0,
                "TotalUserDataSize": 0
            },
            "Curves": curves
        });

        serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_string())
    }
}

/// Decode a Unity AnimationClip from its TypeTree-parsed `UnityValue`.
///
/// `path_hash_map` maps IEEE CRC32(relative_path) -> relative_path (e.g. `"Parameters/ParamAngleX"`).
/// `script_names` maps MonoScript PathID -> script class name (e.g. `"CubismParameter"`, `"CubismPart"`).
pub fn decode_unity_animation_clip(
    path_id: i64,
    val: &UnityValue,
    path_hash_map: &HashMap<u32, String>,
    script_names: &HashMap<i64, String>,
) -> DecodedAnimationClip {
    let name = val
        .get_str("m_Name")
        .unwrap_or("AnimationClip")
        .to_string();
    let sample_rate = val.get_f32("m_SampleRate").unwrap_or(30.0);

    let muscle = val.get("m_MuscleClip");
    let start_time = muscle.and_then(|m| m.get_f32("m_StartTime")).unwrap_or(0.0);
    let stop_time = muscle.and_then(|m| m.get_f32("m_StopTime")).unwrap_or(0.0);
    let looped = muscle.and_then(|m| m.get_bool("m_LoopTime")).unwrap_or(false);
    let mut duration = (stop_time - start_time).max(0.0);

    let mut tracks = Vec::new();

    // 1. Decode MuscleClip (modern Unity AnimationClip format)
    if let (Some(muscle), Some(binding_const)) = (muscle, val.get("m_ClipBindingConstant")) {
        if let Some(clip) = muscle.get("m_Clip").and_then(|o| o.get("data")) {
            let streamed = parse_streamed_clip(clip.get("m_StreamedClip"));
            let (dense_curves, dense_frame_count, dense_sr, dense_begin) =
                parse_dense_clip(clip.get("m_DenseClip"));
            let constant_vals: Vec<f32> = clip
                .get("m_ConstantClip")
                .and_then(|cc| cc.get("data"))
                .and_then(|d| d.as_f32_slice())
                .map(|s| s.to_vec())
                .unwrap_or_default();

            let streamed_count = streamed.len();
            let dense_count = dense_curves.len();
            let total_curves = streamed_count + dense_count + constant_vals.len();

            if let Some(bindings) = binding_const
                .get("genericBindings")
                .and_then(|b| b.as_array())
            {
                let value_hash = crc32fast::hash(b"Value");
                let opacity_hash = crc32fast::hash(b"Opacity");
                let mut curve_cursor = 0usize;

                for binding in bindings {
                    let is_pptr = binding.get_u64("isPPtrCurve").unwrap_or(0) != 0;
                    if is_pptr {
                        continue;
                    }
                    let path_hash = binding.get_u64("path").unwrap_or(0) as u32;
                    let attr_hash = binding.get_u64("attribute").unwrap_or(0) as u32;
                    let type_id = binding.get_i64("typeID").unwrap_or(0) as i32;
                    let script_pid = binding.get_pptr("script").map(|(_, p)| p).unwrap_or(0);

                    let channel_count = binding_channel_count(type_id, attr_hash);
                    if curve_cursor >= total_curves {
                        break;
                    }

                    if channel_count == 1 {
                        let resolved_path = path_hash_map.get(&path_hash).cloned();
                        let script_name = script_names.get(&script_pid).map(|s| s.as_str());

                        let target = classify_binding_target(
                            resolved_path.as_deref(),
                            script_name,
                            attr_hash,
                            value_hash,
                            opacity_hash,
                            path_hash,
                        );

                        if let Some(curve) = extract_curve_at(
                            curve_cursor,
                            &streamed,
                            &dense_curves,
                            dense_frame_count,
                            dense_sr,
                            dense_begin,
                            &constant_vals,
                        ) {
                            tracks.push(DecodedClipTrack { target, curve });
                        }
                    }
                    curve_cursor += channel_count;
                }
            }
        }
    }

    // 2. Fallback: Legacy m_FloatCurves (used by legacy AnimationClips or older exports)
    if tracks.is_empty() {
        if let Some(float_curves) = val.get("m_FloatCurves").and_then(|f| f.as_array()) {
            for fc in float_curves {
                let path = fc.get_str("path").unwrap_or("");
                let attr = fc.get_str("attribute").unwrap_or("");
                let script_pid = fc.get_pptr("script").map(|(_, p)| p).unwrap_or(0);
                let script_name = script_names.get(&script_pid).map(|s| s.as_str());
                let mut keys = Vec::new();
                if let Some(curve_keys) = fc
                    .get("curve")
                    .and_then(|c| c.get("m_Curve"))
                    .and_then(|a| a.as_array())
                {
                    for k in curve_keys {
                        let time = k.get_f32("time").unwrap_or(0.0);
                        let value = k.get_f32("value").unwrap_or(0.0);
                        let in_slope = k.get_f32("inSlope").unwrap_or(0.0);
                        let out_slope = k.get_f32("outSlope").unwrap_or(0.0);
                        if time > duration {
                            duration = time;
                        }
                        keys.push(FloatKeyframe {
                            time,
                            value,
                            in_slope,
                            out_slope,
                        });
                    }
                }
                if !keys.is_empty() {
                    let target = classify_legacy_target(path, attr, script_name);
                    tracks.push(DecodedClipTrack {
                        target,
                        curve: CurveData::FloatKeys(keys),
                    });
                }
            }
        }
    }

    DecodedAnimationClip {
        path_id,
        name,
        duration,
        sample_rate,
        looped,
        tracks,
    }
}

fn binding_channel_count(type_id: i32, attr: u32) -> usize {
    if type_id == 4 {
        // Transform
        match attr {
            1 | 3 | 4 => 3, // Position, Scale, EulerAngles
            2 => 4,         // Rotation quaternion
            _ => 1,
        }
    } else {
        1
    }
}

fn leaf_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn classify_binding_target(
    resolved_path: Option<&str>,
    script_name: Option<&str>,
    attr_hash: u32,
    value_hash: u32,
    opacity_hash: u32,
    path_hash: u32,
) -> ClipTrackTarget {
    if let Some(path) = resolved_path {
        let leaf = leaf_name(path);
        if script_name == Some("CubismParameter")
            || (attr_hash == value_hash && path.starts_with("Parameters/"))
        {
            return ClipTrackTarget::Parameter(leaf.to_string());
        }
        if script_name == Some("CubismPart")
            || (attr_hash == opacity_hash && path.starts_with("Parts/"))
        {
            return ClipTrackTarget::PartOpacity(leaf.to_string());
        }
        return ClipTrackTarget::Other {
            path: path.to_string(),
            attribute: format!("0x{:08X}", attr_hash),
        };
    }

    ClipTrackTarget::Other {
        path: format!("hash:0x{:08X}", path_hash),
        attribute: format!("0x{:08X}", attr_hash),
    }
}

fn classify_legacy_target(
    path: &str,
    attr: &str,
    script_name: Option<&str>,
) -> ClipTrackTarget {
    let leaf = leaf_name(path);
    if script_name == Some("CubismParameter") || (attr == "Value" && path.starts_with("Parameters/"))
    {
        ClipTrackTarget::Parameter(leaf.to_string())
    } else if script_name == Some("CubismPart") || (attr == "Opacity" && path.starts_with("Parts/"))
    {
        ClipTrackTarget::PartOpacity(leaf.to_string())
    } else {
        ClipTrackTarget::Other {
            path: path.to_string(),
            attribute: attr.to_string(),
        }
    }
}

fn extract_curve_at(
    idx: usize,
    streamed: &[Vec<StreamedKey>],
    dense: &[Vec<f32>],
    dense_frame_count: usize,
    dense_sr: f32,
    dense_begin: f32,
    constant: &[f32],
) -> Option<CurveData> {
    if idx < streamed.len() {
        return Some(CurveData::Streamed(streamed[idx].clone()));
    }
    let di = idx - streamed.len();
    if di < dense.len() {
        return Some(CurveData::Dense {
            frame_count: dense_frame_count,
            sample_rate: dense_sr,
            begin_time: dense_begin,
            samples: dense[di].clone(),
        });
    }
    let ci = di - dense.len();
    if ci < constant.len() {
        return Some(CurveData::Constant(constant[ci]));
    }
    None
}

fn parse_streamed_clip(val: Option<&UnityValue>) -> Vec<Vec<StreamedKey>> {
    let Some(val) = val else {
        return Vec::new();
    };
    let curve_count = val.get_u64("curveCount").unwrap_or(0) as usize;
    let Some(data) = val.get("data").and_then(|d| d.as_u32_slice()) else {
        return Vec::new();
    };
    if curve_count == 0 || data.is_empty() {
        return Vec::new();
    }

    let mut curves: Vec<Vec<StreamedKey>> = vec![Vec::new(); curve_count];
    let mut pos = 0usize;
    while pos + 2 <= data.len() {
        let time = f32::from_bits(data[pos]);
        let count = data[pos + 1] as usize;
        pos += 2;
        if pos + count * 5 > data.len() {
            break;
        }
        // Skip Unity's +/- infinity sentinel frames
        let is_sentinel = !time.is_finite() || time.abs() > 1.0e20;
        for _ in 0..count {
            let curve_idx = data[pos] as usize;
            let coeff = [
                f32::from_bits(data[pos + 1]),
                f32::from_bits(data[pos + 2]),
                f32::from_bits(data[pos + 3]),
                f32::from_bits(data[pos + 4]),
            ];
            pos += 5;
            if !is_sentinel && curve_idx < curve_count {
                curves[curve_idx].push(StreamedKey { time, coeff });
            }
        }
    }
    curves
}

fn parse_dense_clip(val: Option<&UnityValue>) -> (Vec<Vec<f32>>, usize, f32, f32) {
    let Some(val) = val else {
        return (Vec::new(), 0, 30.0, 0.0);
    };
    let frame_count = val.get_i64("m_FrameCount").unwrap_or(0).max(0) as usize;
    let curve_count = val.get_u64("m_CurveCount").unwrap_or(0) as usize;
    let sample_rate = val.get_f32("m_SampleRate").unwrap_or(30.0);
    let begin_time = val.get_f32("m_BeginTime").unwrap_or(0.0);
    let Some(samples) = val.get("m_SampleArray").and_then(|s| s.as_f32_slice()) else {
        return (Vec::new(), frame_count, sample_rate, begin_time);
    };
    if frame_count == 0 || curve_count == 0 {
        return (Vec::new(), frame_count, sample_rate, begin_time);
    }

    let mut curves = vec![Vec::with_capacity(frame_count); curve_count];
    for frame in 0..frame_count {
        let base = frame * curve_count;
        if base + curve_count > samples.len() {
            break;
        }
        for c in 0..curve_count {
            curves[c].push(samples[base + c]);
        }
    }
    (curves, frame_count, sample_rate, begin_time)
}
