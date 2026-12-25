use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::editor::{
    export_region_png, extract_region_for_live2d_part, extract_texture_regions, hit_test_uv_regions,
    l2d_slot_to_mod_tex_idx, mod_tex_idx_to_l2d_slot, ModEditSession, RegionEditLayer,
    RegionGroupingMode, TextureAdjustments, TextureUvRegion,
};
use crate::host::{find_own_main_hwnd, HostCommand, HostController};
use crate::live2d::moc3_edit::{ArtMeshEdit, NewArtMeshSpec};
use crate::mod_loader::{load_mod_from_path, LoadedMod, ModKind};
use crate::renderer::{
    live2d_cpu::render_live2d_rgba,
    live2d_gl::{build_live2d_mvp, Live2dFrameSnapshot, Live2dGlRenderer},
    live2d_wgpu::{Live2dWgpuCallback, WgpuTargetFormat},
    mesh_gl::{Mesh3dFrame, Mesh3dGlRenderer},
    mesh_wgpu::Mesh3dWgpuCallback,
};
use crate::unity::{writer::BundleCompression, HierarchyNode};

// ── Studio Design Tokens ───────────────────────────────────────────────────
const BG_DEEP: egui::Color32 = egui::Color32::from_rgb(11, 14, 20);
const BG_PANEL: egui::Color32 = egui::Color32::from_rgb(17, 21, 30);
const BG_CARD: egui::Color32 = egui::Color32::from_rgb(23, 29, 42);
const BG_CARD_ALT: egui::Color32 = egui::Color32::from_rgb(19, 24, 35);
const BG_BTN: egui::Color32 = egui::Color32::from_rgb(29, 37, 52);
const BG_BTN_HOVER: egui::Color32 = egui::Color32::from_rgb(39, 50, 70);
const BG_GLASS: egui::Color32 = egui::Color32::from_rgba_premultiplied(16, 21, 31, 224);

const BORDER_SUBTLE: egui::Color32 = egui::Color32::from_rgb(34, 43, 60);
const BORDER_STRONG: egui::Color32 = egui::Color32::from_rgb(52, 66, 92);

const ACCENT: egui::Color32 = egui::Color32::from_rgb(56, 189, 248);
const ACCENT_HOVER: egui::Color32 = egui::Color32::from_rgb(92, 206, 255);
const ACCENT_FILL: egui::Color32 = egui::Color32::from_rgb(20, 52, 78);
const ACCENT_VIOLET: egui::Color32 = egui::Color32::from_rgb(167, 139, 250);
const ACCENT_EMERALD: egui::Color32 = egui::Color32::from_rgb(52, 211, 153);
const ACCENT_AMBER: egui::Color32 = egui::Color32::from_rgb(251, 191, 36);
const ACCENT_ROSE: egui::Color32 = egui::Color32::from_rgb(251, 113, 133);

const TEXT_PRIMARY: egui::Color32 = egui::Color32::from_rgb(234, 240, 248);
const TEXT_SECONDARY: egui::Color32 = egui::Color32::from_rgb(148, 163, 188);
const TEXT_MUTED: egui::Color32 = egui::Color32::from_rgb(90, 104, 130);

/// Generate a crisp 32x32 geometric diamond icon for the Windows titlebar & taskbar.
pub fn create_app_icon() -> egui::IconData {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    let c = (size as f32 - 1.0) * 0.5;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - c;
            let dy = y as f32 - c;
            let idx = (y * size + x) * 4;
            // Rounded dark square backdrop
            let rx = (dx.abs() - 10.5).max(0.0);
            let ry = (dy.abs() - 10.5).max(0.0);
            let box_dist = (rx * rx + ry * ry).sqrt() - 4.0;
            if box_dist <= 0.5 {
                let edge_a = (0.5 - box_dist).clamp(0.0, 1.0);
                // Inner glowing cyan-to-violet diamond
                let d = dx.abs() + dy.abs();
                let (r, g, b) = if d <= 8.5 {
                    let t = ((dx + dy + 17.0) / 34.0).clamp(0.0, 1.0);
                    let rr = 56.0 * (1.0 - t) + 148.0 * t;
                    let gg = 189.0 * (1.0 - t) + 125.0 * t;
                    let bb = 248.0 * (1.0 - t) + 252.0 * t;
                    if d <= 4.0 {
                        (
                            (rr * 0.65 + 255.0 * 0.35),
                            (gg * 0.65 + 255.0 * 0.35),
                            (bb * 0.65 + 255.0 * 0.35),
                        )
                    } else {
                        (rr, gg, bb)
                    }
                } else {
                    (17.0, 23.0, 36.0)
                };
                rgba[idx] = r as u8;
                rgba[idx + 1] = g as u8;
                rgba[idx + 2] = b as u8;
                rgba[idx + 3] = (edge_a * 255.0) as u8;
            }
        }
    }
    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MainTab {
    Live2d,
    Mesh3d,
    Textures,
    Assets,
    Hierarchy,
    TextAssets,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Live2dInspectorTab {
    Motions,
    Parameters,
    Parts,
    Meshes,
    PhysicsInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CanvasBg {
    DotStudio,
    Checkerboard,
    SolidDark,
    SolidLight,
    ChromaGreen,
    Custom,
}

impl CanvasBg {
    fn label(self) -> &'static str {
        match self {
            CanvasBg::DotStudio => "点阵暗景",
            CanvasBg::Checkerboard => "透明棋盘",
            CanvasBg::SolidDark => "纯黑",
            CanvasBg::SolidLight => "纯白",
            CanvasBg::ChromaGreen => "绿幕",
            CanvasBg::Custom => "自定义",
        }
    }

    fn swatch_color(self, custom: [u8; 3]) -> egui::Color32 {
        match self {
            CanvasBg::DotStudio => egui::Color32::from_rgb(26, 34, 50),
            CanvasBg::Checkerboard => egui::Color32::from_rgb(92, 102, 118),
            CanvasBg::SolidDark => egui::Color32::from_rgb(10, 12, 17),
            CanvasBg::SolidLight => egui::Color32::from_rgb(236, 240, 246),
            CanvasBg::ChromaGreen => egui::Color32::from_rgb(0, 177, 64),
            CanvasBg::Custom => egui::Color32::from_rgb(custom[0], custom[1], custom[2]),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChannelMode {
    Rgba,
    Rgb,
    Red,
    Green,
    Blue,
    Alpha,
}

impl ChannelMode {
    fn label(self) -> &'static str {
        match self {
            ChannelMode::Rgba => "RGBA",
            ChannelMode::Rgb => "RGB",
            ChannelMode::Red => "R",
            ChannelMode::Green => "G",
            ChannelMode::Blue => "B",
            ChannelMode::Alpha => "A",
        }
    }
}

pub struct ModPreviewApp {
    loaded: Option<LoadedMod>,
    recent_paths: Vec<PathBuf>,
    generation: u64,
    active_tab: MainTab,
    toast: Option<(String, bool, Instant)>,

    use_wgpu: bool,
    live2d_gl: Arc<Mutex<Option<Live2dGlRenderer>>>,
    mesh3d_gl: Arc<Mutex<Option<Mesh3dGlRenderer>>>,

    // Live2D view state
    l2d_zoom: f32,
    l2d_pan: [f32; 2],
    l2d_wireframe: bool,
    l2d_bg: CanvasBg,
    l2d_custom_bg: [u8; 3],
    l2d_inspector_tab: Live2dInspectorTab,
    param_search: String,
    part_search: String,
    mesh_search: String,
    motion_search: String,
    last_frame_time: Instant,
    fps_smooth: f32,

    // Inline Part / Mesh add & edit form state
    show_add_part_form: bool,
    new_part_id: String,
    new_part_display: String,
    new_part_parent: Option<usize>,
    editing_part_idx: Option<usize>,
    edit_part_id: String,
    edit_part_display: String,
    edit_part_parent: Option<usize>,

    show_add_mesh_form: bool,
    new_mesh_id: String,
    new_mesh_part: Option<usize>,
    new_mesh_tex_slot: usize,
    new_mesh_sprite_id: Option<String>,
    new_mesh_draw_order: f32,
    new_mesh_scale: f32,
    editing_mesh_idx: Option<usize>,
    edit_mesh_id: String,
    edit_mesh_part: Option<usize>,
    edit_mesh_tex_slot: usize,
    edit_mesh_blend: u8,
    edit_mesh_opacity: f32,
    edit_mesh_draw_order: f32,
    edit_mesh_dx: f32,
    edit_mesh_dy: f32,
    edit_mesh_scale: f32,
    edit_mesh_bind_sprite: Option<String>,

    // 3D Mesh view state
    selected_mesh: usize,
    selected_mesh_tex: Option<usize>,
    mesh_yaw: f32,
    mesh_pitch: f32,
    mesh_dist: f32,
    mesh_pan: [f32; 2],
    mesh_wireframe: bool,
    mesh_uploaded_key: u64,
    mesh_tex_uploaded_key: u64,

    // Texture viewer state
    selected_texture: usize,
    tex_zoom: f32,
    tex_pan: egui::Vec2,
    tex_channel: ChannelMode,
    tex_checker: bool,
    tex_cached_handle: Option<(u64, usize, ChannelMode, egui::TextureHandle)>,
    tex_region_mode: RegionGroupingMode,
    tex_show_uv_overlay: bool,
    tex_region_search: String,
    tex_regions_cache: Option<(u64, usize, RegionGroupingMode, Vec<TextureUvRegion>)>,
    selected_region: Option<TextureUvRegion>,
    selected_loose_sprite: Option<String>,
    last_region_click_uv: Option<([f32; 2], usize)>,
    pending_focus_region: bool,

    // Live2D direct part picking & reverse linkage
    l2d_pick_mode: bool,
    l2d_picked_part: Option<(usize, Option<usize>)>,
    l2d_highlighted_part: Option<usize>,

    // Asset Explorer state
    asset_search: String,
    asset_class_filter: String,
    selected_asset_idx: Option<usize>,
    cached_asset_json: Option<(u64, usize, String)>,

    // Hierarchy & TextAsset state
    hierarchy_search: String,
    selected_text_idx: usize,
    text_editor_buf: Option<(u64, usize, String)>,

    // Mod editing & repacking state
    editor: ModEditSession,
    tex_edit_rev: u64,
    show_save_modal: bool,
    save_compression: BundleCompression,

    // Unified Host / Runtime MCP state (stateless, no persistent config)
    host: Arc<HostController>,
    show_mcp_modal: bool,
    mcp_port_buf: String,
}

impl ModPreviewApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        initial_path: Option<PathBuf>,
        host: Arc<HostController>,
    ) -> Self {
        install_cjk_fonts(&cc.egui_ctx);
        configure_studio_style(&cc.egui_ctx);

        // Register only the target format at startup; wgpu pipelines compile lazily on first use
        // so the initial GUI window paints immediately without a ~1.3s DX12 PSO compile pause.
        let mut use_wgpu = false;
        if let Some(ref wgpu_state) = cc.wgpu_render_state {
            let mut renderer = wgpu_state.renderer.write();
            renderer
                .callback_resources
                .insert(WgpuTargetFormat(wgpu_state.target_format));
            use_wgpu = true;
        }

        host.mark_gui_started(cc.egui_ctx.clone());
        host.set_gui_visible(true);
        let port_buf = host.configured_mcp_port().to_string();

        let live2d_renderer = cc.gl.as_ref().and_then(|gl| Live2dGlRenderer::new(gl).ok());
        let mesh3d_renderer = cc.gl.as_ref().and_then(|gl| Mesh3dGlRenderer::new(gl).ok());

        let mut app = Self {
            loaded: None,
            recent_paths: Vec::new(),
            generation: 0,
            active_tab: MainTab::Live2d,
            toast: None,
            use_wgpu,
            live2d_gl: Arc::new(Mutex::new(live2d_renderer)),
            mesh3d_gl: Arc::new(Mutex::new(mesh3d_renderer)),
            l2d_zoom: 1.0,
            l2d_pan: [0.0, 0.0],
            l2d_wireframe: false,
            l2d_bg: CanvasBg::DotStudio,
            l2d_custom_bg: [26, 32, 46],
            l2d_inspector_tab: Live2dInspectorTab::Motions,
            param_search: String::new(),
            part_search: String::new(),
            mesh_search: String::new(),
            motion_search: String::new(),
            last_frame_time: Instant::now(),
            fps_smooth: 60.0,
            show_add_part_form: false,
            new_part_id: "PartCustom_1".to_string(),
            new_part_display: "新建部件".to_string(),
            new_part_parent: None,
            editing_part_idx: None,
            edit_part_id: String::new(),
            edit_part_display: String::new(),
            edit_part_parent: None,
            show_add_mesh_form: false,
            new_mesh_id: "ArtMeshCustom_1".to_string(),
            new_mesh_part: None,
            new_mesh_tex_slot: 0,
            new_mesh_sprite_id: None,
            new_mesh_draw_order: 550.0,
            new_mesh_scale: 0.5,
            editing_mesh_idx: None,
            edit_mesh_id: String::new(),
            edit_mesh_part: None,
            edit_mesh_tex_slot: 0,
            edit_mesh_blend: 0,
            edit_mesh_opacity: 1.0,
            edit_mesh_draw_order: 500.0,
            edit_mesh_dx: 0.0,
            edit_mesh_dy: 0.0,
            edit_mesh_scale: 1.0,
            edit_mesh_bind_sprite: None,
            selected_mesh: 0,
            selected_mesh_tex: None,
            mesh_yaw: 0.4,
            mesh_pitch: 0.2,
            mesh_dist: 2.8,
            mesh_pan: [0.0, 0.0],
            mesh_wireframe: false,
            mesh_uploaded_key: 0,
            mesh_tex_uploaded_key: 0,
            selected_texture: 0,
            tex_zoom: 1.0,
            tex_pan: egui::Vec2::ZERO,
            tex_channel: ChannelMode::Rgba,
            tex_checker: true,
            tex_cached_handle: None,
            tex_region_mode: RegionGroupingMode::ByPart,
            tex_show_uv_overlay: true,
            tex_region_search: String::new(),
            tex_regions_cache: None,
            selected_region: None,
            selected_loose_sprite: None,
            last_region_click_uv: None,
            pending_focus_region: false,
            l2d_pick_mode: false,
            l2d_picked_part: None,
            l2d_highlighted_part: None,
            asset_search: String::new(),
            asset_class_filter: "全部".to_string(),
            selected_asset_idx: None,
            cached_asset_json: None,
            hierarchy_search: String::new(),
            selected_text_idx: 0,
            text_editor_buf: None,
            editor: ModEditSession::default(),
            tex_edit_rev: 0,
            show_save_modal: false,
            save_compression: BundleCompression::Lz4,
            host,
            show_mcp_modal: false,
            mcp_port_buf: port_buf,
        };

        if let Some(p) = initial_path {
            app.open_path(&p);
        }

        app
    }

    fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        self.toast = Some((msg.into(), is_error, Instant::now()));
    }

    fn ensure_tex_regions(&mut self) -> Vec<TextureUvRegion> {
        let need = match &self.tex_regions_cache {
            Some((g, ti, mode, _)) => {
                *g != self.generation || *ti != self.selected_texture || *mode != self.tex_region_mode
            }
            None => true,
        };
        if need {
            let list = self
                .loaded
                .as_ref()
                .map(|m| extract_texture_regions(m, self.selected_texture, self.tex_region_mode))
                .unwrap_or_default();
            self.tex_regions_cache = Some((
                self.generation,
                self.selected_texture,
                self.tex_region_mode,
                list,
            ));
        }
        self.tex_regions_cache
            .as_ref()
            .map(|(_, _, _, v)| v.clone())
            .unwrap_or_default()
    }

    /// Jump from any Live2D Part directly into its exact used UV region on the corresponding texture atlas.
    fn jump_to_part_texture_region(&mut self, part_idx: usize) {
        let target_info = self.loaded.as_ref().and_then(|loaded| {
            let l2d = loaded.live2d.as_ref()?;
            let l2d_slot = l2d.part_primary_texture_slot(part_idx)?;
            let mod_tex_idx = l2d_slot_to_mod_tex_idx(loaded, l2d_slot);
            let region = extract_region_for_live2d_part(loaded, mod_tex_idx, part_idx)?;
            Some((mod_tex_idx, region))
        });

        if let Some((mod_tex_idx, region)) = target_info {
            let lbl = region.label.clone();
            self.selected_texture = mod_tex_idx;
            self.tex_region_mode = RegionGroupingMode::ByPart;
            self.tex_show_uv_overlay = true;
            self.selected_region = Some(region);
            self.pending_focus_region = true;
            self.active_tab = MainTab::Textures;
            self.set_status(format!("已定位贴图区域 · {}", lbl), false);
        } else {
            self.set_status("该部件未绑定任何可见贴图网格", true);
        }
    }

    /// Jump from a selected texture region directly into its linked Live2D Part (with optional solo highlight).
    fn jump_to_live2d_part(&mut self, part_idx: usize, enable_solo: bool) {
        let part_info = self.loaded.as_mut().and_then(|loaded| {
            let l2d = loaded.live2d.as_mut()?;
            if enable_solo {
                l2d.solo_part_index = Some(part_idx);
            }
            let pid = l2d.runtime.part_ids().get(part_idx)?.clone();
            let lbl = l2d.part_display_label(part_idx);
            Some((pid, lbl))
        });
        if let Some((pid, lbl)) = part_info {
            self.active_tab = MainTab::Live2d;
            self.l2d_inspector_tab = Live2dInspectorTab::Parts;
            self.l2d_highlighted_part = Some(part_idx);
            self.part_search = pid;
            let msg = if enable_solo {
                format!("独显关联部件 · {}", lbl)
            } else {
                format!("已定位关联部件 · {}", lbl)
            };
            self.set_status(msg, false);
        }
    }

    fn record_recent(&mut self, path: &Path) {
        let pb = path.to_path_buf();
        self.recent_paths.retain(|p| p != &pb);
        self.recent_paths.insert(0, pb);
        self.recent_paths.truncate(8);
    }

    fn open_path(&mut self, path: &Path) {
        self.generation += 1;
        let gen = self.generation;
        match load_mod_from_path(path, gen) {
            Ok(loaded) => {
                let default_tab = if loaded.live2d.is_some() {
                    MainTab::Live2d
                } else if !loaded.meshes().is_empty() {
                    MainTab::Mesh3d
                } else if !loaded.textures().is_empty() {
                    MainTab::Textures
                } else if loaded.unity.is_some() {
                    MainTab::Assets
                } else {
                    MainTab::Textures
                };

                let summary = format!("已加载 · {}", loaded.display_name);
                self.record_recent(path);
                self.loaded = Some(loaded);
                self.active_tab = default_tab;
                self.l2d_zoom = 1.0;
                self.l2d_pan = [0.0, 0.0];
                self.selected_mesh = 0;
                self.selected_mesh_tex = None;
                self.mesh_yaw = 0.4;
                self.mesh_pitch = 0.2;
                self.mesh_dist = 2.8;
                self.mesh_pan = [0.0, 0.0];
                self.selected_texture = 0;
                self.tex_zoom = 1.0;
                self.tex_pan = egui::Vec2::ZERO;
                self.tex_cached_handle = None;
                self.tex_regions_cache = None;
                self.selected_region = None;
                self.selected_loose_sprite = None;
                self.last_region_click_uv = None;
                self.pending_focus_region = false;
                self.l2d_picked_part = None;
                self.l2d_highlighted_part = None;
                self.show_add_part_form = false;
                self.editing_part_idx = None;
                self.show_add_mesh_form = false;
                self.editing_mesh_idx = None;
                self.selected_asset_idx = None;
                self.cached_asset_json = None;
                self.asset_class_filter = "全部".to_string();
                self.selected_text_idx = 0;
                self.text_editor_buf = None;
                self.editor.reset();
                self.tex_edit_rev = 0;
                self.show_save_modal = false;
                self.set_status(summary, false);
            }
            Err(e) => {
                self.set_status(format!("加载失败: {}", e), true);
            }
        }
    }

    fn handle_file_drops(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if let Some(first) = dropped.first() {
            self.open_path(first);
        }

        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering {
            let screen_rect = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("drop_overlay"),
            ));
            painter.rect_filled(
                screen_rect,
                0.0,
                egui::Color32::from_rgba_unmultiplied(9, 14, 24, 215),
            );
            painter.rect_stroke(
                screen_rect.shrink(28.0),
                18.0,
                egui::Stroke::new(2.0_f32, ACCENT),
                egui::StrokeKind::Inside,
            );
            draw_emblem_icon(&painter, screen_rect.center() - egui::vec2(0.0, 26.0), 22.0);
            painter.text(
                screen_rect.center() + egui::vec2(0.0, 22.0),
                egui::Align2::CENTER_CENTER,
                "释放以打开",
                egui::FontId::proportional(20.0),
                TEXT_PRIMARY,
            );
        }
    }

    fn draw_top_bar(&mut self, ctx: &egui::Context) {
        let mut open_candidate: Option<PathBuf> = None;

        egui::TopBottomPanel::top("top_bar")
            .exact_height(46.0)
            .frame(
                egui::Frame::NONE
                    .fill(BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(14, 7))
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;

                    // Minimalist brand emblem
                    let (icon_rect, _) =
                        ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
                    draw_emblem_icon(ui.painter(), icon_rect.center(), 9.0);
                    ui.label(
                        egui::RichText::new("Mod Studio")
                            .strong()
                            .size(14.0)
                            .color(TEXT_PRIMARY),
                    );

                    ui.add_space(6.0);
                    if studio_button(ui, "打开文件").clicked() {
                        if let Some(p) = rfd::FileDialog::new().set_title("打开文件").pick_file() {
                            open_candidate = Some(p);
                        }
                    }
                    if studio_button(ui, "打开目录").clicked() {
                        if let Some(p) = rfd::FileDialog::new().set_title("打开目录").pick_folder()
                        {
                            open_candidate = Some(p);
                        }
                    }
                    if !self.recent_paths.is_empty() {
                        ui.menu_button("最近", |ui| {
                            ui.set_min_width(220.0);
                            for p in &self.recent_paths {
                                let label = p
                                    .file_name()
                                    .map(|s| s.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| p.display().to_string());
                                if ui
                                    .button(label)
                                    .on_hover_text(p.display().to_string())
                                    .clicked()
                                {
                                    open_candidate = Some(p.clone());
                                    ui.close_menu();
                                }
                            }
                        });
                    }

                    if let Some(ref loaded) = self.loaded {
                        if icon_btn(ui, StudioIcon::Refresh, false, false, "重新加载（放弃未保存修改）")
                            .clicked()
                        {
                            open_candidate = Some(loaded.source_path.clone());
                        }

                        ui.add_space(8.0);
                        let has_l2d = loaded.live2d.is_some();
                        let has_mesh = !loaded.meshes().is_empty();
                        let has_tex = !loaded.textures().is_empty();
                        let has_unity = loaded.unity.is_some();
                        let has_hier = loaded
                            .unity
                            .as_ref()
                            .map(|u| !u.hierarchy.is_empty())
                            .unwrap_or(false);
                        let has_txt = loaded
                            .unity
                            .as_ref()
                            .map(|u| !u.text_assets.is_empty())
                            .unwrap_or(false);
                        let mesh_cnt = loaded.meshes().len();
                        let tex_cnt = loaded.textures().len();
                        let asset_cnt = loaded.unity.as_ref().map(|u| u.assets.len()).unwrap_or(0);
                        let txt_cnt = loaded
                            .unity
                            .as_ref()
                            .map(|u| u.text_assets.len())
                            .unwrap_or(0);

                        egui::Frame::NONE
                            .fill(BG_DEEP)
                            .corner_radius(8.0)
                            .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                            .inner_margin(egui::Margin::symmetric(4, 3))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.x = 3.0;
                                if has_l2d {
                                    nav_tab(ui, &mut self.active_tab, MainTab::Live2d, "Live2D");
                                }
                                if has_mesh {
                                    nav_tab(
                                        ui,
                                        &mut self.active_tab,
                                        MainTab::Mesh3d,
                                        &format!("3D ({})", mesh_cnt),
                                    );
                                }
                                if has_tex {
                                    nav_tab(
                                        ui,
                                        &mut self.active_tab,
                                        MainTab::Textures,
                                        &format!("贴图 ({})", tex_cnt),
                                    );
                                }
                                if has_unity {
                                    nav_tab(
                                        ui,
                                        &mut self.active_tab,
                                        MainTab::Assets,
                                        &format!("资源 ({})", asset_cnt),
                                    );
                                }
                                if has_hier {
                                    nav_tab(ui, &mut self.active_tab, MainTab::Hierarchy, "层级");
                                }
                                if has_txt {
                                    nav_tab(
                                        ui,
                                        &mut self.active_tab,
                                        MainTab::TextAssets,
                                        &format!("文本 ({})", txt_cnt),
                                    );
                                }
                            });

                        // Right side: active file identity + save new mod + export
                        let display_name = loaded.display_name.clone();
                        let kind = loaded.kind;
                        let live_l2d_cnt = loaded
                            .live2d
                            .as_ref()
                            .map(|l| l.manual_param_overrides.len() + l.manual_part_opacities.len())
                            .unwrap_or(0);
                        let edit_cnt = self.editor.edit_count() + live_l2d_cnt;
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let mcp_port = self.host.actual_port();
                            let mcp_on = self.host.is_mcp_enabled() && mcp_port != 0;
                            let mcp_lbl = if mcp_on {
                                format!("● MCP :{}", mcp_port)
                            } else {
                                "○ MCP 未开启".to_string()
                            };
                            let mcp_btn = egui::Button::new(
                                egui::RichText::new(mcp_lbl)
                                    .size(11.5)
                                    .color(if mcp_on { ACCENT_EMERALD } else { TEXT_SECONDARY }),
                            )
                            .wrap_mode(egui::TextWrapMode::Extend)
                            .fill(if self.show_mcp_modal { ACCENT_FILL } else { BG_BTN })
                            .stroke(egui::Stroke::new(
                                1.0_f32,
                                if mcp_on {
                                    ACCENT_EMERALD.linear_multiply(0.6)
                                } else {
                                    BORDER_STRONG
                                },
                            ))
                            .corner_radius(7.0);
                            if ui
                                .add(mcp_btn)
                                .on_hover_text("开启 / 停止并配置本地 MCP 服务")
                                .clicked()
                            {
                                self.mcp_port_buf = self.host.configured_mcp_port().to_string();
                                self.show_mcp_modal = !self.show_mcp_modal;
                            }

                            let save_label = if edit_cnt > 0 {
                                format!("保存新 Mod ({})", edit_cnt)
                            } else {
                                "保存新 Mod".to_string()
                            };
                            if accent_button(ui, &save_label).clicked() {
                                self.show_save_modal = true;
                            }
                            if has_l2d && studio_button(ui, "导出 Live2D").clicked() {
                                if let Some(dir) = rfd::FileDialog::new()
                                    .set_title("选择导出目录")
                                    .pick_folder()
                                {
                                    if let Some(ref l2d) =
                                        self.loaded.as_ref().and_then(|m| m.live2d.as_ref())
                                    {
                                        match l2d.export_standard_live2d_folder(&dir) {
                                            Ok((n, out_dir)) => self.set_status(
                                                format!("已导出 {} 个文件 → {}", n, out_dir.display()),
                                                false,
                                            ),
                                            Err(e) => {
                                                self.set_status(format!("导出失败: {}", e), true)
                                            }
                                        }
                                    }
                                }
                            }
                            pill_badge(ui, mod_kind_short(kind), mod_kind_color(kind));
                            ui.label(
                                egui::RichText::new(display_name)
                                    .strong()
                                    .size(13.0)
                                    .color(TEXT_PRIMARY),
                            );
                        });
                    } else {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let mcp_port = self.host.actual_port();
                            let mcp_on = self.host.is_mcp_enabled() && mcp_port != 0;
                            let mcp_lbl = if mcp_on {
                                format!("● MCP :{}", mcp_port)
                            } else {
                                "○ MCP 未开启".to_string()
                            };
                            let mcp_btn = egui::Button::new(
                                egui::RichText::new(mcp_lbl)
                                    .size(12.0)
                                    .color(if mcp_on { ACCENT_EMERALD } else { TEXT_PRIMARY }),
                            )
                            .wrap_mode(egui::TextWrapMode::Extend)
                            .fill(if self.show_mcp_modal { ACCENT_FILL } else { BG_BTN })
                            .stroke(egui::Stroke::new(
                                1.0_f32,
                                if mcp_on {
                                    ACCENT_EMERALD.linear_multiply(0.6)
                                } else {
                                    BORDER_STRONG
                                },
                            ))
                            .corner_radius(7.0);
                            if ui
                                .add(mcp_btn)
                                .on_hover_text("开启 / 停止并配置本地 MCP 服务")
                                .clicked()
                            {
                                self.mcp_port_buf = self.host.configured_mcp_port().to_string();
                                self.show_mcp_modal = !self.show_mcp_modal;
                            }
                        });
                    }
                });
            });

        if let Some(p) = open_candidate {
            self.open_path(&p);
        }
    }

    fn draw_status_bar(&mut self, ctx: &egui::Context) {
        if self.loaded.is_none() {
            return;
        }
        egui::TopBottomPanel::bottom("status_bar")
            .exact_height(24.0)
            .frame(
                egui::Frame::NONE
                    .fill(BG_DEEP)
                    .inner_margin(egui::Margin::symmetric(14, 3))
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(egui::RichText::new("●").size(9.0).color(ACCENT_EMERALD));
                    if let Some(ref loaded) = self.loaded {
                        ui.label(
                            egui::RichText::new(loaded.source_path.display().to_string())
                                .size(11.0)
                                .color(TEXT_MUTED),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.monospace(
                            egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                                .size(10.5)
                                .color(TEXT_MUTED),
                        );
                    });
                });
            });
    }

    fn draw_toast(&mut self, ctx: &egui::Context) {
        let mut dismiss = false;
        if let Some((ref msg, is_err, created)) = self.toast {
            let age = created.elapsed().as_secs_f32();
            if age > 5.0 {
                dismiss = true;
            } else {
                let alpha = if age > 4.2 {
                    ((5.0 - age).clamp(0.0, 1.0) * 255.0) as u8
                } else {
                    240
                };
                let accent = if is_err { ACCENT_ROSE } else { ACCENT_EMERALD };
                egui::Area::new(egui::Id::new("studio_toast"))
                    .order(egui::Order::Foreground)
                    .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -34.0))
                    .show(ctx, |ui| {
                        egui::Frame::NONE
                            .fill(egui::Color32::from_rgba_unmultiplied(19, 25, 36, alpha))
                            .corner_radius(10.0)
                            .stroke(egui::Stroke::new(
                                1.0_f32,
                                egui::Color32::from_rgba_unmultiplied(
                                    accent.r(),
                                    accent.g(),
                                    accent.b(),
                                    alpha,
                                ),
                            ))
                            .inner_margin(egui::Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(if is_err { "✕" } else { "✓" })
                                            .strong()
                                            .color(accent),
                                    );
                                    ui.label(
                                        egui::RichText::new(msg).size(12.0).color(TEXT_PRIMARY),
                                    );
                                    if ui.small_button("×").clicked() {
                                        dismiss = true;
                                    }
                                });
                            });
                    });
                if age > 4.1 {
                    ctx.request_repaint();
                }
            }
        }
        if dismiss {
            self.toast = None;
        }
    }

    /// Minimalist, mathematically centered Studio welcome stage — zero verbose prose.
    fn draw_welcome(&mut self, ui: &mut egui::Ui) {
        let rect = ui.available_rect_before_wrap();
        let painter = ui.painter().clone();

        // Rich studio backdrop: dot-matrix + soft ambient dual-tone radial glow
        draw_viewport_background(&painter, rect, CanvasBg::DotStudio, [0, 0, 0]);
        draw_ambient_glow(&painter, rect.center());

        let mut open_candidate: Option<PathBuf> = None;

        // Mathematically centered sleek floating card
        let card_w = 430.0;
        let card_h = 300.0;
        let card_rect = egui::Rect::from_center_size(rect.center(), egui::vec2(card_w, card_h));

        // Soft outer glow & elevated surface
        painter.rect_filled(
            card_rect.expand(1.5),
            18.5,
            egui::Color32::from_rgba_unmultiplied(56, 189, 248, 22),
        );
        painter.rect_filled(
            card_rect,
            18.0,
            egui::Color32::from_rgba_unmultiplied(18, 23, 33, 238),
        );
        painter.rect_stroke(
            card_rect,
            18.0,
            egui::Stroke::new(1.0_f32, BORDER_STRONG),
            egui::StrokeKind::Inside,
        );

        // Top accent hairline highlight inside card
        let hl_w = 140.0;
        painter.line_segment(
            [
                egui::pos2(card_rect.center().x - hl_w * 0.5, card_rect.min.y + 1.0),
                egui::pos2(card_rect.center().x + hl_w * 0.5, card_rect.min.y + 1.0),
            ],
            egui::Stroke::new(2.0_f32, ACCENT.linear_multiply(0.85)),
        );

        // Center hero emblem ring + custom diamond icon
        let emblem_center = egui::pos2(card_rect.center().x, card_rect.min.y + 72.0);
        painter.circle_filled(
            emblem_center,
            34.0,
            egui::Color32::from_rgba_unmultiplied(56, 189, 248, 18),
        );
        painter.circle_stroke(
            emblem_center,
            34.0,
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgba_unmultiplied(56, 189, 248, 65)),
        );
        draw_emblem_icon(&painter, emblem_center, 18.0);

        // Clean title directly painted at exact center
        painter.text(
            egui::pos2(card_rect.center().x, card_rect.min.y + 132.0),
            egui::Align2::CENTER_CENTER,
            "Mod Studio",
            egui::FontId::proportional(23.0),
            TEXT_PRIMARY,
        );

        // Minimal format tags row — mathematically centered at any DPI
        let tags = [
            ("UnityFS", ACCENT),
            ("Live2D", ACCENT_VIOLET),
            ("3D Mesh", ACCENT_AMBER),
            ("Texture", ACCENT_EMERALD),
        ];
        let tag_w = 68.0_f32;
        let tag_h = 22.0_f32;
        let tag_gap = 8.0_f32;
        let tags_total_w = tag_w * tags.len() as f32 + tag_gap * (tags.len() as f32 - 1.0);
        let tags_start_x = card_rect.center().x - tags_total_w * 0.5;
        let tags_cy = card_rect.min.y + 168.0;
        for (i, (label, col)) in tags.iter().enumerate() {
            let cx = tags_start_x + i as f32 * (tag_w + tag_gap) + tag_w * 0.5;
            let r = egui::Rect::from_center_size(egui::pos2(cx, tags_cy), egui::vec2(tag_w, tag_h));
            painter.rect_filled(
                r,
                5.5,
                egui::Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 20),
            );
            painter.rect_stroke(
                r,
                5.5,
                egui::Stroke::new(
                    1.0_f32,
                    egui::Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 72),
                ),
                egui::StrokeKind::Inside,
            );
            painter.text(
                r.center(),
                egui::Align2::CENTER_CENTER,
                *label,
                egui::FontId::proportional(11.0),
                *col,
            );
        }

        // Two perfectly centered action buttons
        let btn_w = 148.0;
        let btn_h = 36.0;
        let gap = 12.0;
        let total_w = btn_w * 2.0 + gap;
        let btn_y = card_rect.min.y + 218.0;
        let left_btn_rect = egui::Rect::from_center_size(
            egui::pos2(card_rect.center().x - (total_w - btn_w) * 0.5, btn_y),
            egui::vec2(btn_w, btn_h),
        );
        let right_btn_rect = egui::Rect::from_center_size(
            egui::pos2(card_rect.center().x + (total_w - btn_w) * 0.5, btn_y),
            egui::vec2(btn_w, btn_h),
        );

        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(left_btn_rect), |ui| {
            if accent_button_sized(ui, "打开文件", [btn_w, btn_h]).clicked() {
                if let Some(p) = rfd::FileDialog::new().set_title("打开文件").pick_file() {
                    open_candidate = Some(p);
                }
            }
        });
        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(right_btn_rect), |ui| {
            if studio_button_sized(ui, "打开目录", [btn_w, btn_h]).clicked() {
                if let Some(p) = rfd::FileDialog::new().set_title("打开目录").pick_folder() {
                    open_candidate = Some(p);
                }
            }
        });

        // Single ultra-minimal muted cue
        painter.text(
            egui::pos2(card_rect.center().x, card_rect.max.y - 26.0),
            egui::Align2::CENTER_CENTER,
            "拖放文件或文件夹至此",
            egui::FontId::proportional(11.5),
            TEXT_MUTED,
        );

        if let Some(p) = open_candidate {
            self.open_path(&p);
        }
    }

    fn draw_live2d_view(&mut self, ctx: &egui::Context, dt: f32) {
        let mut pending_toast: Option<(String, bool)> = None;
        let mut commit_l2d_overrides = false;
        let mut replace_moc3_path: Option<PathBuf> = None;
        let mut jump_to_tex_part: Option<usize> = None;
        let mut jump_to_tex_drawable: Option<usize> = None;
        let mut focus_part_in_list: Option<usize> = None;

        // Deferred Part / Mesh CRUD actions
        let mut add_part_req: Option<(String, String, Option<usize>)> = None;
        let mut edit_part_req: Option<(usize, String, String, Option<usize>)> = None;
        let mut delete_part_req: Option<usize> = None;
        let mut add_mesh_req: Option<NewArtMeshSpec> = None;
        let mut edit_mesh_req: Option<(usize, ArtMeshEdit)> = None;
        let mut delete_mesh_req: Option<usize> = None;
        let mut revert_moc3_req = false;
        let has_moc3_edits = self.editor.has_moc3_edits();

        // Snapshot all available unbound atlas sprites (so the Meshes tab can optionally bind to them)
        let loose_sprite_choices: Vec<(usize, usize, String, String, [f32; 4], u32, u32)> =
            if let Some(ref loaded) = self.loaded {
                let mut out = Vec::new();
                for (&tidx, list) in &self.editor.loose_sprites {
                    let l2d_slot = mod_tex_idx_to_l2d_slot(loaded, tidx).unwrap_or(0);
                    let (aw, ah) = loaded
                        .textures()
                        .get(tidx)
                        .map(|t| (t.width, t.height))
                        .unwrap_or((1, 1));
                    for sp in list {
                        out.push((
                            tidx,
                            l2d_slot,
                            sp.id.clone(),
                            sp.name.clone(),
                            sp.uv_rect(aw, ah),
                            sp.width,
                            sp.height,
                        ));
                    }
                }
                out
            } else {
                Vec::new()
            };

        egui::SidePanel::right("l2d_inspector")
            .resizable(true)
            .default_width(316.0)
            .min_width(260.0)
            .max_width(480.0)
            .frame(
                egui::Frame::NONE
                    .fill(BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(BG_DEEP)
                    .corner_radius(8.0)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(3.0)
                    .show(ui, |ui| {
                        ui.columns(5, |cols| {
                            seg_tab(
                                &mut cols[0],
                                &mut self.l2d_inspector_tab,
                                Live2dInspectorTab::Motions,
                                "动作",
                            );
                            seg_tab(
                                &mut cols[1],
                                &mut self.l2d_inspector_tab,
                                Live2dInspectorTab::Parameters,
                                "参数",
                            );
                            seg_tab(
                                &mut cols[2],
                                &mut self.l2d_inspector_tab,
                                Live2dInspectorTab::Parts,
                                "部件",
                            );
                            seg_tab(
                                &mut cols[3],
                                &mut self.l2d_inspector_tab,
                                Live2dInspectorTab::Meshes,
                                "网格",
                            );
                            seg_tab(
                                &mut cols[4],
                                &mut self.l2d_inspector_tab,
                                Live2dInspectorTab::PhysicsInfo,
                                "信息",
                            );
                        });
                    });
                ui.add_space(10.0);

                let Some(l2d) = self.loaded.as_mut().and_then(|m| m.live2d.as_mut()) else {
                    return;
                };

                match self.l2d_inspector_tab {
                    Live2dInspectorTab::Motions => {
                        card_frame().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                if studio_button_sized(ui, "⏮", [32.0, 28.0])
                                    .on_hover_text("重播")
                                    .clicked()
                                {
                                    l2d.motion_time = 0.0;
                                    if l2d.active_motion.is_some() {
                                        l2d.playing = true;
                                    }
                                }
                                let play_lbl = if l2d.playing { "⏸ 暂停" } else { "▶ 播放" };
                                if accent_button_sized(ui, play_lbl, [88.0, 28.0]).clicked() {
                                    if l2d.active_motion.is_none() && !l2d.motions.is_empty() {
                                        l2d.select_motion(Some(0));
                                    } else {
                                        l2d.playing = !l2d.playing;
                                    }
                                }
                                if studio_button_sized(ui, "⏹", [32.0, 28.0])
                                    .on_hover_text("默认姿态")
                                    .clicked()
                                {
                                    l2d.select_motion(None);
                                }
                                toggle_pill(ui, &mut l2d.loop_motion, "循环");
                            });

                            if let Some(idx) = l2d.active_motion {
                                if let Some(m) = l2d.motions.get(idx) {
                                    let dur = m.duration();
                                    ui.add_space(8.0);
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new(m.name())
                                                .strong()
                                                .size(12.5)
                                                .color(ACCENT),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.monospace(
                                                    egui::RichText::new(format!(
                                                        "{:.2} / {:.2}s",
                                                        l2d.motion_time, dur
                                                    ))
                                                    .size(11.0)
                                                    .color(TEXT_SECONDARY),
                                                );
                                            },
                                        );
                                    });
                                    ui.spacing_mut().slider_width = ui.available_width();
                                    ui.add(
                                        egui::Slider::new(&mut l2d.motion_time, 0.0..=dur)
                                            .show_value(false),
                                    );
                                }
                            }

                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                for spd in [0.5_f32, 1.0, 1.5, 2.0] {
                                    let active = (l2d.playback_speed - spd).abs() < 0.02;
                                    if small_chip(ui, &format!("{:.1}×", spd), active).clicked() {
                                        l2d.playback_speed = spd;
                                    }
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.add(
                                            egui::DragValue::new(&mut l2d.playback_speed)
                                                .range(0.1..=3.0)
                                                .speed(0.05)
                                                .suffix("×"),
                                        );
                                    },
                                );
                            });
                        });

                        ui.add_space(8.0);
                        search_input(ui, &mut self.motion_search, "搜索动作");
                        ui.add_space(6.0);

                        let filter = self.motion_search.to_ascii_lowercase();
                        let max_h = if l2d.expressions.is_empty() {
                            ui.available_height()
                        } else {
                            ui.available_height() * 0.68
                        };

                        egui::ScrollArea::vertical()
                            .id_salt("motion_list")
                            .max_height(max_h)
                            .show(ui, |ui| {
                                let mut pick: Option<usize> = None;
                                for (i, m) in l2d.motions.iter().enumerate() {
                                    if !filter.is_empty()
                                        && !m.name().to_ascii_lowercase().contains(&filter)
                                    {
                                        continue;
                                    }
                                    let selected = l2d.active_motion == Some(i);
                                    let resp = egui::Frame::NONE
                                        .fill(if selected { ACCENT_FILL } else { BG_CARD })
                                        .corner_radius(7.0)
                                        .stroke(egui::Stroke::new(
                                            1.0_f32,
                                            if selected { ACCENT } else { BORDER_SUBTLE },
                                        ))
                                        .inner_margin(egui::Margin::symmetric(10, 6))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    egui::RichText::new(if selected { "▶" } else { "•" })
                                                        .size(10.5)
                                                        .color(if selected { ACCENT } else { TEXT_MUTED }),
                                                );
                                                ui.label(
                                                    egui::RichText::new(m.name())
                                                        .strong()
                                                        .size(12.5)
                                                        .color(if selected {
                                                            TEXT_PRIMARY
                                                        } else {
                                                            TEXT_SECONDARY
                                                        }),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        ui.monospace(
                                                            egui::RichText::new(format!(
                                                                "{:.1}s",
                                                                m.duration()
                                                            ))
                                                            .size(11.0)
                                                            .color(TEXT_MUTED),
                                                        );
                                                    },
                                                );
                                            });
                                        })
                                        .response
                                        .interact(egui::Sense::click());
                                    if resp.clicked() {
                                        pick = Some(i);
                                    }
                                    ui.add_space(4.0);
                                }
                                if let Some(i) = pick {
                                    l2d.select_motion(Some(i));
                                }
                            });

                        if !l2d.expressions.is_empty() {
                            ui.add_space(8.0);
                            ui.label(
                                egui::RichText::new("表情")
                                    .strong()
                                    .size(12.0)
                                    .color(TEXT_SECONDARY),
                            );
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical().id_salt("expr_list").show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    if small_chip(ui, "默认", l2d.active_expression.is_none())
                                        .clicked()
                                    {
                                        l2d.active_expression = None;
                                    }
                                    for (i, (name, _)) in l2d.expressions.iter().enumerate() {
                                        if small_chip(ui, name, l2d.active_expression == Some(i))
                                            .clicked()
                                        {
                                            l2d.active_expression = Some(i);
                                        }
                                    }
                                });
                            });
                        }
                    }

                    Live2dInspectorTab::Parameters => {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let btn_reserve = if l2d.manual_param_overrides.is_empty() {
                                32.0
                            } else {
                                60.0
                            };
                            ui.add(
                                egui::TextEdit::singleline(&mut self.param_search)
                                    .hint_text("搜索参数")
                                    .desired_width((ui.available_width() - btn_reserve).max(60.0)),
                            );
                            if icon_btn(ui, StudioIcon::Undo, false, false, "重置全部参数调节")
                                .clicked()
                            {
                                l2d.manual_param_overrides.clear();
                            }
                            if !l2d.manual_param_overrides.is_empty()
                                && icon_btn_accent(
                                    ui,
                                    StudioIcon::Check,
                                    "写入当前参数覆盖到待保存补丁",
                                )
                                .clicked()
                            {
                                commit_l2d_overrides = true;
                            }
                        });
                        ui.add_space(6.0);

                        let total = l2d.runtime.parameter_ids().len();
                        let filter = self.param_search.to_ascii_lowercase();
                        let param_rows: Vec<(usize, String, Option<String>, f32, f32, f32, f32)> =
                            (0..total)
                                .filter_map(|i| {
                                    let info = l2d.runtime.parameter_info_by_index(i)?;
                                    let id = info.id().to_string();
                                    let disp = l2d.param_display_names.get(&id).cloned();
                                    if !filter.is_empty() {
                                        let id_m = id.to_ascii_lowercase().contains(&filter);
                                        let d_m = disp
                                            .as_deref()
                                            .map(|d| d.to_ascii_lowercase().contains(&filter))
                                            .unwrap_or(false);
                                        if !id_m && !d_m {
                                            return None;
                                        }
                                    }
                                    Some((
                                        i,
                                        id,
                                        disp,
                                        info.minimum(),
                                        info.maximum(),
                                        info.default(),
                                        info.value(),
                                    ))
                                })
                                .collect();

                        let panel_w = ui.available_width();
                        let card_inner_w = (panel_w - 26.0).max(160.0);
                        let slider_w = (card_inner_w - 80.0).max(80.0);

                        egui::ScrollArea::vertical().id_salt("param_scroll").show(ui, |ui| {
                            for (idx, id, disp, min, max, def, cur) in param_rows {
                                let is_ov = l2d.manual_param_overrides.contains_key(&idx);
                                let mut val = l2d
                                    .manual_param_overrides
                                    .get(&idx)
                                    .copied()
                                    .unwrap_or(cur);
                                let orig_val = val;
                                egui::Frame::NONE
                                    .fill(if is_ov {
                                        ACCENT_FILL.linear_multiply(0.8)
                                    } else {
                                        BG_CARD
                                    })
                                    .corner_radius(7.0)
                                    .stroke(egui::Stroke::new(
                                        1.0_f32,
                                        if is_ov { ACCENT } else { BORDER_SUBTLE },
                                    ))
                                    .inner_margin(egui::Margin::symmetric(9, 6))
                                    .show(ui, |ui| {
                                        ui.set_width(card_inner_w);
                                        ui.horizontal(|ui| {
                                            let primary = disp
                                                .as_deref()
                                                .filter(|d| !d.is_empty())
                                                .unwrap_or(&id);
                                            ui.label(
                                                egui::RichText::new(primary)
                                                    .strong()
                                                    .size(12.0)
                                                    .color(if is_ov { ACCENT } else { TEXT_PRIMARY }),
                                            );
                                            if disp.as_deref().is_some_and(|d| d != id) {
                                                ui.label(
                                                    egui::RichText::new(&id)
                                                        .monospace()
                                                        .size(10.0)
                                                        .color(TEXT_MUTED),
                                                );
                                            }
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if is_ov && studio_small_button(ui, "×").clicked() {
                                                        l2d.manual_param_overrides.remove(&idx);
                                                    }
                                                },
                                            );
                                        });
                                        ui.spacing_mut().slider_width = slider_w;
                                        let resp = ui.add(
                                            egui::Slider::new(&mut val, min..=max)
                                                .clamping(egui::SliderClamping::Edits)
                                                .fixed_decimals(2),
                                        );
                                        let user_interacted = resp.dragged()
                                            || resp.drag_stopped()
                                            || resp.clicked()
                                            || resp.has_focus()
                                            || resp.lost_focus();
                                        if resp.changed()
                                            && user_interacted
                                            && (val - orig_val).abs() > 1e-6
                                        {
                                            l2d.manual_param_overrides.insert(idx, val);
                                        }
                                        if resp.double_clicked() {
                                            if is_ov {
                                                l2d.manual_param_overrides.remove(&idx);
                                            } else {
                                                l2d.manual_param_overrides.insert(idx, def);
                                            }
                                        }
                                    });
                                ui.add_space(4.0);
                            }
                        });
                    }

                    Live2dInspectorTab::Parts => {
                        let all_parts: Vec<(usize, String, String)> = l2d
                            .runtime
                            .part_ids()
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| !l2d.part_is_deleted(*i))
                            .map(|(i, id)| (i, id.clone(), l2d.part_display_label(i)))
                            .collect();

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let mut btn_cnt = 2; // Plus + Undo
                            if !l2d.manual_part_opacities.is_empty() {
                                btn_cnt += 1;
                            }
                            let reserve = btn_cnt as f32 * 28.0 + 4.0;
                            ui.add(
                                egui::TextEdit::singleline(&mut self.part_search)
                                    .hint_text("搜索部件")
                                    .desired_width((ui.available_width() - reserve).max(60.0)),
                            );
                            if icon_btn(
                                ui,
                                StudioIcon::Plus,
                                self.show_add_part_form,
                                false,
                                "新建部件",
                            )
                            .clicked()
                            {
                                self.show_add_part_form = !self.show_add_part_form;
                                if self.show_add_part_form {
                                    let n = l2d.runtime.part_ids().len() + 1;
                                    self.new_part_id = format!("PartCustom_{}", n);
                                    self.new_part_display = format!("新建部件 {}", n);
                                    self.new_part_parent = None;
                                }
                            }
                            let reset_tip = if has_moc3_edits {
                                "还原全部部件/网格修改、透明度与关联图集"
                            } else {
                                "重置全部部件透明度与独显状态"
                            };
                            if icon_btn(ui, StudioIcon::Undo, has_moc3_edits, false, reset_tip)
                                .clicked()
                            {
                                l2d.manual_part_opacities.clear();
                                l2d.solo_part_index = None;
                                l2d.solo_drawable_index = None;
                                self.l2d_highlighted_part = None;
                                if has_moc3_edits {
                                    revert_moc3_req = true;
                                }
                            }
                            if !l2d.manual_part_opacities.is_empty()
                                && icon_btn_accent(
                                    ui,
                                    StudioIcon::Check,
                                    "将当前部件隐藏/透明度写入补丁",
                                )
                                .clicked()
                            {
                                commit_l2d_overrides = true;
                            }
                        });

                        // Inline Add Part form
                        if self.show_add_part_form {
                            ui.add_space(6.0);
                            card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    egui::RichText::new("新建部件")
                                        .strong()
                                        .size(12.0)
                                        .color(ACCENT),
                                );
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new("ID").size(11.0).color(TEXT_MUTED));
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.new_part_id)
                                            .desired_width(ui.available_width()),
                                    );
                                });
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new("名称").size(11.0).color(TEXT_MUTED));
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.new_part_display)
                                            .desired_width(ui.available_width()),
                                    );
                                });
                                let parent_label = self
                                    .new_part_parent
                                    .and_then(|pi| all_parts.iter().find(|(i, _, _)| *i == pi))
                                    .map(|(_, _, lbl)| lbl.clone())
                                    .unwrap_or_else(|| "无 (顶层)".to_string());
                                egui::ComboBox::from_id_salt("add_part_parent_cb")
                                    .selected_text(format!("父级: {}", parent_label))
                                    .width(ui.available_width())
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut self.new_part_parent, None, "无 (顶层)");
                                        for (pi, pid, plbl) in &all_parts {
                                            ui.selectable_value(
                                                &mut self.new_part_parent,
                                                Some(*pi),
                                                format!("{} ({})", plbl, pid),
                                            );
                                        }
                                    });
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    if accent_button(ui, "创建部件").clicked() {
                                        add_part_req = Some((
                                            self.new_part_id.clone(),
                                            self.new_part_display.clone(),
                                            self.new_part_parent,
                                        ));
                                        self.show_add_part_form = false;
                                    }
                                    if studio_small_button(ui, "取消").clicked() {
                                        self.show_add_part_form = false;
                                    }
                                });
                            });
                        }

                        if l2d.solo_part_index.is_some() || l2d.solo_drawable_index.is_some() {
                            ui.add_space(4.0);
                            let solo_lbl = if let Some(didx) = l2d.solo_drawable_index {
                                l2d.drawable_ids
                                    .get(didx)
                                    .cloned()
                                    .unwrap_or_else(|| format!("Mesh#{}", didx))
                            } else if let Some(pidx) = l2d.solo_part_index {
                                l2d.part_display_label(pidx)
                            } else {
                                String::new()
                            };
                            ui.horizontal(|ui| {
                                mini_tag(ui, &format!("独显: {}", solo_lbl), ACCENT_AMBER);
                                if studio_small_button(ui, "恢复全部").clicked() {
                                    l2d.solo_part_index = None;
                                    l2d.solo_drawable_index = None;
                                }
                            });
                        }
                        ui.add_space(6.0);

                        let filter = self.part_search.to_ascii_lowercase();
                        let part_rows: Vec<(usize, String, Option<String>, bool, bool)> = l2d
                            .runtime
                            .part_ids()
                            .iter()
                            .enumerate()
                            .filter_map(|(i, id)| {
                                if l2d.part_is_deleted(i) {
                                    return None;
                                }
                                let disp = l2d.part_display_names.get(id).cloned();
                                if !filter.is_empty() {
                                    let id_m = id.to_ascii_lowercase().contains(&filter);
                                    let d_m = disp
                                        .as_deref()
                                        .map(|d| d.to_ascii_lowercase().contains(&filter))
                                        .unwrap_or(false);
                                    if !id_m && !d_m {
                                        return None;
                                    }
                                }
                                let has_tex = l2d.part_primary_texture_slot(i).is_some();
                                let hidden_in_moc = l2d.part_is_hidden_in_moc(i);
                                Some((i, id.clone(), disp, has_tex, hidden_in_moc))
                            })
                            .collect();

                        let panel_w = ui.available_width();
                        let card_inner_w = (panel_w - 26.0).max(160.0);
                        let slider_w = (card_inner_w - 80.0).max(80.0);

                        egui::ScrollArea::vertical().id_salt("part_scroll").show(ui, |ui| {
                            for (idx, id, disp, has_tex, hidden_in_moc) in part_rows {
                                let default_op = if hidden_in_moc { 0.0 } else { 1.0 };
                                let mut op = l2d
                                    .manual_part_opacities
                                    .get(&idx)
                                    .copied()
                                    .unwrap_or(default_op);
                                let orig_op = op;
                                let mut visible = op > 0.01;
                                let modified = l2d.manual_part_opacities.contains_key(&idx);
                                let is_solo = l2d.solo_part_index == Some(idx)
                                    && l2d.solo_drawable_index.is_none();
                                let is_hi = self.l2d_highlighted_part == Some(idx);
                                let is_editing = self.editing_part_idx == Some(idx);

                                egui::Frame::NONE
                                    .fill(if is_hi || is_solo {
                                        ACCENT_FILL.linear_multiply(0.85)
                                    } else {
                                        BG_CARD
                                    })
                                    .corner_radius(7.0)
                                    .stroke(egui::Stroke::new(
                                        1.0_f32,
                                        if is_solo {
                                            ACCENT_AMBER
                                        } else if is_hi {
                                            ACCENT
                                        } else if modified {
                                            ACCENT_VIOLET
                                        } else {
                                            BORDER_SUBTLE
                                        },
                                    ))
                                    .inner_margin(egui::Margin::symmetric(9, 6))
                                    .show(ui, |ui| {
                                        ui.set_width(card_inner_w);
                                        ui.horizontal(|ui| {
                                            if ui.checkbox(&mut visible, "").changed() {
                                                let new_op = if visible { 1.0 } else { 0.0 };
                                                l2d.manual_part_opacities.insert(idx, new_op);
                                                op = new_op;
                                            }
                                            let primary = disp
                                                .as_deref()
                                                .filter(|d| !d.is_empty())
                                                .unwrap_or(&id);
                                            ui.label(
                                                egui::RichText::new(primary)
                                                    .strong()
                                                    .size(12.0)
                                                    .color(if visible {
                                                        TEXT_PRIMARY
                                                    } else {
                                                        TEXT_MUTED
                                                    }),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.spacing_mut().item_spacing.x = 3.0;
                                                    if icon_btn(
                                                        ui,
                                                        StudioIcon::Trash,
                                                        false,
                                                        true,
                                                        "删除此部件及其网格并自动重排贴图",
                                                    )
                                                    .clicked()
                                                    {
                                                        delete_part_req = Some(idx);
                                                    }
                                                    if icon_btn(
                                                        ui,
                                                        StudioIcon::Edit,
                                                        is_editing,
                                                        false,
                                                        "编辑部件名称 / ID / 父级",
                                                    )
                                                    .clicked()
                                                    {
                                                        if is_editing {
                                                            self.editing_part_idx = None;
                                                        } else {
                                                            self.editing_part_idx = Some(idx);
                                                            self.edit_part_id = id.clone();
                                                            self.edit_part_display =
                                                                disp.clone().unwrap_or_default();
                                                            self.edit_part_parent = l2d
                                                                .part_parent_indices
                                                                .get(idx)
                                                                .copied()
                                                                .flatten();
                                                        }
                                                    }
                                                    if has_tex
                                                        && icon_btn(
                                                            ui,
                                                            StudioIcon::Image,
                                                            false,
                                                            false,
                                                            "定位并单独编辑该部件的贴图区域",
                                                        )
                                                        .clicked()
                                                    {
                                                        jump_to_tex_part = Some(idx);
                                                    }
                                                    if icon_btn(
                                                        ui,
                                                        StudioIcon::Solo,
                                                        is_solo,
                                                        false,
                                                        "仅显示此部件，隐藏其他所有网格",
                                                    )
                                                    .clicked()
                                                    {
                                                        l2d.solo_drawable_index = None;
                                                        l2d.solo_part_index =
                                                            if is_solo { None } else { Some(idx) };
                                                    }
                                                },
                                            );
                                        });
                                        if disp.as_deref().is_some_and(|d| d != id) {
                                            ui.label(
                                                egui::RichText::new(&id)
                                                    .monospace()
                                                    .size(10.0)
                                                    .color(TEXT_MUTED),
                                            );
                                        }
                                        ui.spacing_mut().slider_width = slider_w;
                                        let resp = ui.add(
                                            egui::Slider::new(&mut op, 0.0..=1.0)
                                                .clamping(egui::SliderClamping::Edits)
                                                .fixed_decimals(2),
                                        );
                                        let user_interacted = resp.dragged()
                                            || resp.drag_stopped()
                                            || resp.clicked()
                                            || resp.has_focus()
                                            || resp.lost_focus();
                                        if resp.changed()
                                            && user_interacted
                                            && (op - orig_op).abs() > 1e-6
                                        {
                                            l2d.manual_part_opacities.insert(idx, op);
                                        }

                                        if is_editing {
                                            ui.add_space(6.0);
                                            ui.separator();
                                            ui.add_space(4.0);
                                            ui.horizontal(|ui| {
                                                ui.label(egui::RichText::new("ID").size(10.5).color(TEXT_MUTED));
                                                ui.add(
                                                    egui::TextEdit::singleline(&mut self.edit_part_id)
                                                        .desired_width(card_inner_w - 38.0),
                                                );
                                            });
                                            ui.horizontal(|ui| {
                                                ui.label(egui::RichText::new("名称").size(10.5).color(TEXT_MUTED));
                                                ui.add(
                                                    egui::TextEdit::singleline(&mut self.edit_part_display)
                                                        .desired_width(card_inner_w - 42.0),
                                                );
                                            });
                                            let p_lbl = self
                                                .edit_part_parent
                                                .and_then(|pi| all_parts.iter().find(|(i, _, _)| *i == pi))
                                                .map(|(_, _, l)| l.clone())
                                                .unwrap_or_else(|| "无 (顶层)".to_string());
                                            egui::ComboBox::from_id_salt(("edit_part_parent", idx))
                                                .selected_text(format!("父级: {}", p_lbl))
                                                .width(card_inner_w)
                                                .show_ui(ui, |ui| {
                                                    ui.selectable_value(&mut self.edit_part_parent, None, "无 (顶层)");
                                                    for (pi, pid, plbl) in &all_parts {
                                                        if *pi != idx {
                                                            ui.selectable_value(
                                                                &mut self.edit_part_parent,
                                                                Some(*pi),
                                                                format!("{} ({})", plbl, pid),
                                                            );
                                                        }
                                                    }
                                                });
                                            ui.add_space(4.0);
                                            ui.horizontal(|ui| {
                                                if accent_button(ui, "保存").clicked() {
                                                    edit_part_req = Some((
                                                        idx,
                                                        self.edit_part_id.clone(),
                                                        self.edit_part_display.clone(),
                                                        self.edit_part_parent,
                                                    ));
                                                    self.editing_part_idx = None;
                                                }
                                                if studio_small_button(ui, "取消").clicked() {
                                                    self.editing_part_idx = None;
                                                }
                                            });
                                        }
                                    });
                                ui.add_space(4.0);
                            }
                        });
                    }

                    Live2dInspectorTab::Meshes => {
                        let all_parts: Vec<(usize, String, String)> = l2d
                            .runtime
                            .part_ids()
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| !l2d.part_is_deleted(*i))
                            .map(|(i, id)| (i, id.clone(), l2d.part_display_label(i)))
                            .collect();
                        let tex_count = l2d.textures.len().max(1);

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let reserve = if has_moc3_edits { 60.0 } else { 32.0 };
                            ui.add(
                                egui::TextEdit::singleline(&mut self.mesh_search)
                                    .hint_text("搜索网格 / 部件")
                                    .desired_width((ui.available_width() - reserve).max(60.0)),
                            );
                            if icon_btn(
                                ui,
                                StudioIcon::Plus,
                                self.show_add_mesh_form,
                                false,
                                "新建网格 (Quad ArtMesh)",
                            )
                            .clicked()
                            {
                                self.show_add_mesh_form = !self.show_add_mesh_form;
                                if self.show_add_mesh_form {
                                    let n = l2d.runtime.meshes().len() + 1;
                                    self.new_mesh_id = format!("ArtMeshCustom_{}", n);
                                    self.new_mesh_tex_slot = 0;
                                    self.new_mesh_sprite_id =
                                        loose_sprite_choices.first().map(|s| s.2.clone());
                                    self.new_mesh_draw_order = 550.0;
                                    self.new_mesh_scale = 0.5;
                                }
                            }
                            if has_moc3_edits
                                && icon_btn(
                                    ui,
                                    StudioIcon::Undo,
                                    true,
                                    false,
                                    "彻底还原全部网格/部件修改与关联图集",
                                )
                                .clicked()
                            {
                                revert_moc3_req = true;
                            }
                        });

                        if l2d.solo_drawable_index.is_some() || l2d.solo_part_index.is_some() {
                            ui.add_space(4.0);
                            let solo_lbl = if let Some(didx) = l2d.solo_drawable_index {
                                l2d.drawable_ids
                                    .get(didx)
                                    .cloned()
                                    .unwrap_or_else(|| format!("Mesh#{}", didx))
                            } else if let Some(pidx) = l2d.solo_part_index {
                                l2d.part_display_label(pidx)
                            } else {
                                String::new()
                            };
                            ui.horizontal(|ui| {
                                mini_tag(ui, &format!("独显: {}", solo_lbl), ACCENT_AMBER);
                                if studio_small_button(ui, "恢复全部").clicked() {
                                    l2d.solo_part_index = None;
                                    l2d.solo_drawable_index = None;
                                }
                            });
                        }

                        // Inline Add ArtMesh form
                        if self.show_add_mesh_form {
                            ui.add_space(6.0);
                            card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    egui::RichText::new("新建网格 (Quad ArtMesh)")
                                        .strong()
                                        .size(12.0)
                                        .color(ACCENT),
                                );
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new("ID").size(11.0).color(TEXT_MUTED));
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.new_mesh_id)
                                            .desired_width(ui.available_width()),
                                    );
                                });
                                let p_lbl = self
                                    .new_mesh_part
                                    .and_then(|pi| all_parts.iter().find(|(i, _, _)| *i == pi))
                                    .map(|(_, _, l)| l.clone())
                                    .unwrap_or_else(|| "无 (独立网格)".to_string());
                                egui::ComboBox::from_id_salt("add_mesh_part_cb")
                                    .selected_text(format!("部件: {}", p_lbl))
                                    .width(ui.available_width())
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut self.new_mesh_part, None, "无 (独立网格)");
                                        for (pi, pid, plbl) in &all_parts {
                                            ui.selectable_value(
                                                &mut self.new_mesh_part,
                                                Some(*pi),
                                                format!("{} ({})", plbl, pid),
                                            );
                                        }
                                    });

                                let src_lbl = self
                                    .new_mesh_sprite_id
                                    .as_deref()
                                    .and_then(|sid| loose_sprite_choices.iter().find(|s| s.2 == sid))
                                    .map(|(_, slot, _, nm, _, sw, sh)| {
                                        format!("图块: {} (T{} · {}×{})", nm, slot, sw, sh)
                                    })
                                    .unwrap_or_else(|| format!("整张贴图 T{}", self.new_mesh_tex_slot));
                                egui::ComboBox::from_id_salt("add_mesh_src_cb")
                                    .selected_text(src_lbl)
                                    .width(ui.available_width())
                                    .show_ui(ui, |ui| {
                                        for (_, slot, sid, nm, _, sw, sh) in &loose_sprite_choices {
                                            if ui
                                                .selectable_label(
                                                    self.new_mesh_sprite_id.as_deref()
                                                        == Some(sid.as_str()),
                                                    format!("未绑定图块: {} (T{} · {}×{})", nm, slot, sw, sh),
                                                )
                                                .clicked()
                                            {
                                                self.new_mesh_sprite_id = Some(sid.clone());
                                                self.new_mesh_tex_slot = *slot;
                                            }
                                        }
                                        for t in 0..tex_count {
                                            if ui
                                                .selectable_label(
                                                    self.new_mesh_sprite_id.is_none()
                                                        && self.new_mesh_tex_slot == t,
                                                    format!("整张贴图 T{}", t),
                                                )
                                                .clicked()
                                            {
                                                self.new_mesh_sprite_id = None;
                                                self.new_mesh_tex_slot = t;
                                            }
                                        }
                                    });

                                ui.spacing_mut().slider_width =
                                    (ui.available_width() - 96.0).max(70.0);
                                ui.add(
                                    egui::Slider::new(&mut self.new_mesh_scale, 0.1..=2.0)
                                        .clamping(egui::SliderClamping::Edits)
                                        .fixed_decimals(2)
                                        .text("尺寸"),
                                );
                                ui.add(
                                    egui::Slider::new(&mut self.new_mesh_draw_order, 0.0..=1000.0)
                                        .clamping(egui::SliderClamping::Edits)
                                        .fixed_decimals(0)
                                        .text("层级"),
                                );
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    if accent_button(ui, "创建网格").clicked() {
                                        let b = l2d.model_bounds;
                                        let cx = (b[0] + b[2]) * 0.5;
                                        let cy = (b[1] + b[3]) * 0.5;
                                        let base_h = (b[3] - b[1]).max(0.5) * 0.35 * self.new_mesh_scale;
                                        let (tex_slot, uv_rect, aspect) = self
                                            .new_mesh_sprite_id
                                            .as_deref()
                                            .and_then(|sid| {
                                                loose_sprite_choices.iter().find(|s| s.2 == sid)
                                            })
                                            .map(|(_, slot, _, _, uvr, sw, sh)| {
                                                (*slot, *uvr, (*sw as f32 / (*sh).max(1) as f32))
                                            })
                                            .unwrap_or((self.new_mesh_tex_slot, [0.0, 0.0, 1.0, 1.0], 1.0));
                                        let hw = base_h * aspect * 0.5;
                                        let hh = base_h * 0.5;
                                        add_mesh_req = Some(NewArtMeshSpec {
                                            id: self.new_mesh_id.clone(),
                                            parent_part_idx: self.new_mesh_part,
                                            parent_deformer_idx: None,
                                            texture_index: tex_slot as i32,
                                            world_rect: [cx - hw, cy - hh, cx + hw, cy + hh],
                                            uv_rect,
                                            draw_order: self.new_mesh_draw_order,
                                            opacity: 1.0,
                                            blend_flags: 0,
                                        });
                                        self.show_add_mesh_form = false;
                                    }
                                    if studio_small_button(ui, "取消").clicked() {
                                        self.show_add_mesh_form = false;
                                    }
                                });
                            });
                        }

                        ui.add_space(6.0);
                        let filter = self.mesh_search.to_ascii_lowercase();
                        let mesh_rows: Vec<(usize, String, Option<usize>, String, i32, usize, f32, f32, u8)> =
                            l2d.runtime
                                .meshes()
                                .iter()
                                .enumerate()
                                .filter_map(|(i, m)| {
                                    if m.indices().is_empty() {
                                        return None;
                                    }
                                    let mid = l2d
                                        .drawable_ids
                                        .get(i)
                                        .cloned()
                                        .unwrap_or_else(|| format!("ArtMesh{}", i));
                                    let p_idx = l2d.drawable_parent_parts.get(i).copied().flatten();
                                    let p_lbl = p_idx
                                        .map(|pi| l2d.part_display_label(pi))
                                        .unwrap_or_else(|| "无部件".to_string());
                                    if !filter.is_empty() {
                                        let m1 = mid.to_ascii_lowercase().contains(&filter);
                                        let m2 = p_lbl.to_ascii_lowercase().contains(&filter);
                                        if !m1 && !m2 {
                                            return None;
                                        }
                                    }
                                    Some((
                                        i,
                                        mid,
                                        p_idx,
                                        p_lbl,
                                        m.texture_index(),
                                        m.indices().len() / 3,
                                        m.opacity(),
                                        m.draw_order(),
                                        m.drawable_flags() & 0x03,
                                    ))
                                })
                                .collect();

                        let panel_w = ui.available_width();
                        let card_inner_w = (panel_w - 26.0).max(160.0);

                        egui::ScrollArea::vertical().id_salt("mesh_scroll").show(ui, |ui| {
                            for (midx, mid, p_idx, p_lbl, tslot, tris, op, order, blend) in mesh_rows {
                                let is_solo = l2d.solo_drawable_index == Some(midx);
                                let is_editing = self.editing_mesh_idx == Some(midx);
                                egui::Frame::NONE
                                    .fill(if is_solo {
                                        ACCENT_FILL.linear_multiply(0.85)
                                    } else {
                                        BG_CARD
                                    })
                                    .corner_radius(7.0)
                                    .stroke(egui::Stroke::new(
                                        1.0_f32,
                                        if is_solo {
                                            ACCENT_AMBER
                                        } else if is_editing {
                                            ACCENT
                                        } else {
                                            BORDER_SUBTLE
                                        },
                                    ))
                                    .inner_margin(egui::Margin::symmetric(9, 6))
                                    .show(ui, |ui| {
                                        ui.set_width(card_inner_w);
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                egui::RichText::new(&mid)
                                                    .strong()
                                                    .size(11.5)
                                                    .color(TEXT_PRIMARY),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.spacing_mut().item_spacing.x = 3.0;
                                                    if icon_btn(
                                                        ui,
                                                        StudioIcon::Trash,
                                                        false,
                                                        true,
                                                        "删除该网格并自动重排贴图",
                                                    )
                                                    .clicked()
                                                    {
                                                        delete_mesh_req = Some(midx);
                                                    }
                                                    if icon_btn(
                                                        ui,
                                                        StudioIcon::Edit,
                                                        is_editing,
                                                        false,
                                                        "编辑网格属性 / UV / 位置与缩放",
                                                    )
                                                    .clicked()
                                                    {
                                                        if is_editing {
                                                            self.editing_mesh_idx = None;
                                                        } else {
                                                            self.editing_mesh_idx = Some(midx);
                                                            self.edit_mesh_id = mid.clone();
                                                            self.edit_mesh_part = p_idx;
                                                            self.edit_mesh_tex_slot = tslot.max(0) as usize;
                                                            self.edit_mesh_blend = blend;
                                                            self.edit_mesh_opacity = op;
                                                            self.edit_mesh_draw_order = order;
                                                            self.edit_mesh_dx = 0.0;
                                                            self.edit_mesh_dy = 0.0;
                                                            self.edit_mesh_scale = 1.0;
                                                            self.edit_mesh_bind_sprite = None;
                                                        }
                                                    }
                                                    if icon_btn(
                                                        ui,
                                                        StudioIcon::Image,
                                                        false,
                                                        false,
                                                        "定位到该网格的贴图区域",
                                                    )
                                                    .clicked()
                                                    {
                                                        jump_to_tex_drawable = Some(midx);
                                                    }
                                                    if icon_btn(
                                                        ui,
                                                        StudioIcon::Solo,
                                                        is_solo,
                                                        false,
                                                        "仅显示此网格",
                                                    )
                                                    .clicked()
                                                    {
                                                        l2d.solo_part_index = None;
                                                        l2d.solo_drawable_index =
                                                            if is_solo { None } else { Some(midx) };
                                                    }
                                                },
                                            );
                                        });
                                        ui.monospace(
                                            egui::RichText::new(format!(
                                                "{} · T{} · {} 面 · 序 {:.0}",
                                                p_lbl, tslot, tris, order
                                            ))
                                            .size(10.0)
                                            .color(TEXT_MUTED),
                                        );

                                        if is_editing {
                                            ui.add_space(6.0);
                                            ui.separator();
                                            ui.add_space(4.0);
                                            ui.horizontal(|ui| {
                                                ui.label(egui::RichText::new("ID").size(10.5).color(TEXT_MUTED));
                                                ui.add(
                                                    egui::TextEdit::singleline(&mut self.edit_mesh_id)
                                                        .desired_width(card_inner_w - 36.0),
                                                );
                                            });
                                            let ep_lbl = self
                                                .edit_mesh_part
                                                .and_then(|pi| all_parts.iter().find(|(i, _, _)| *i == pi))
                                                .map(|(_, _, l)| l.clone())
                                                .unwrap_or_else(|| "无 (独立)".to_string());
                                            egui::ComboBox::from_id_salt(("edit_mesh_part", midx))
                                                .selected_text(format!("部件: {}", ep_lbl))
                                                .width(card_inner_w)
                                                .show_ui(ui, |ui| {
                                                    ui.selectable_value(&mut self.edit_mesh_part, None, "无 (独立)");
                                                    for (pi, pid, plbl) in &all_parts {
                                                        ui.selectable_value(
                                                            &mut self.edit_mesh_part,
                                                            Some(*pi),
                                                            format!("{} ({})", plbl, pid),
                                                        );
                                                    }
                                                });
                                            ui.horizontal(|ui| {
                                                ui.label(egui::RichText::new("贴图页").size(10.5).color(TEXT_MUTED));
                                                for t in 0..tex_count {
                                                    if small_chip(ui, &format!("T{}", t), self.edit_mesh_tex_slot == t).clicked() {
                                                        self.edit_mesh_tex_slot = t;
                                                    }
                                                }
                                            });
                                            if !loose_sprite_choices.is_empty() {
                                                let bind_lbl = self
                                                    .edit_mesh_bind_sprite
                                                    .as_deref()
                                                    .and_then(|sid| loose_sprite_choices.iter().find(|s| s.2 == sid))
                                                    .map(|(_, _, _, nm, _, _, _)| format!("重绑 UV → {}", nm))
                                                    .unwrap_or_else(|| "保持当前 UV".to_string());
                                                egui::ComboBox::from_id_salt(("edit_mesh_uv_cb", midx))
                                                    .selected_text(bind_lbl)
                                                    .width(card_inner_w)
                                                    .show_ui(ui, |ui| {
                                                        ui.selectable_value(&mut self.edit_mesh_bind_sprite, None, "保持当前 UV");
                                                        for (_, slot, sid, nm, _, sw, sh) in &loose_sprite_choices {
                                                            if ui
                                                                .selectable_label(
                                                                    self.edit_mesh_bind_sprite.as_deref() == Some(sid.as_str()),
                                                                    format!("绑定图块: {} (T{} · {}×{})", nm, slot, sw, sh),
                                                                )
                                                                .clicked()
                                                            {
                                                                self.edit_mesh_bind_sprite = Some(sid.clone());
                                                                self.edit_mesh_tex_slot = *slot;
                                                            }
                                                        }
                                                    });
                                            }
                                            ui.horizontal(|ui| {
                                                ui.label(egui::RichText::new("混合").size(10.5).color(TEXT_MUTED));
                                                for (bval, blbl) in [(0u8, "常规"), (1, "叠加"), (2, "正片")] {
                                                    if small_chip(ui, blbl, self.edit_mesh_blend == bval).clicked() {
                                                        self.edit_mesh_blend = bval;
                                                    }
                                                }
                                            });
                                            ui.spacing_mut().slider_width =
                                                (card_inner_w - 96.0).max(70.0);
                                            ui.add(
                                                egui::Slider::new(&mut self.edit_mesh_opacity, 0.0..=1.0)
                                                    .clamping(egui::SliderClamping::Edits)
                                                    .fixed_decimals(2)
                                                    .text("透明"),
                                            );
                                            ui.add(
                                                egui::Slider::new(&mut self.edit_mesh_draw_order, 0.0..=1000.0)
                                                    .clamping(egui::SliderClamping::Edits)
                                                    .fixed_decimals(0)
                                                    .text("绘制序"),
                                            );
                                            ui.add(
                                                egui::Slider::new(&mut self.edit_mesh_dx, -2.0..=2.0)
                                                    .clamping(egui::SliderClamping::Edits)
                                                    .fixed_decimals(2)
                                                    .text("偏移 X"),
                                            );
                                            ui.add(
                                                egui::Slider::new(&mut self.edit_mesh_dy, -2.0..=2.0)
                                                    .clamping(egui::SliderClamping::Edits)
                                                    .fixed_decimals(2)
                                                    .text("偏移 Y"),
                                            );
                                            ui.add(
                                                egui::Slider::new(&mut self.edit_mesh_scale, 0.2..=3.0)
                                                    .clamping(egui::SliderClamping::Edits)
                                                    .fixed_decimals(2)
                                                    .text("缩放"),
                                            );
                                            ui.add_space(4.0);
                                            ui.horizontal(|ui| {
                                                if accent_button(ui, "应用").clicked() {
                                                    let uv_set = self
                                                        .edit_mesh_bind_sprite
                                                        .as_deref()
                                                        .and_then(|sid| loose_sprite_choices.iter().find(|s| s.2 == sid))
                                                        .map(|s| s.4);
                                                    let need_move = self.edit_mesh_dx.abs() > 1e-4
                                                        || self.edit_mesh_dy.abs() > 1e-4;
                                                    let need_scale = (self.edit_mesh_scale - 1.0).abs() > 1e-4;
                                                    edit_mesh_req = Some((
                                                        midx,
                                                        ArtMeshEdit {
                                                            new_id: (self.edit_mesh_id != mid)
                                                                .then(|| self.edit_mesh_id.clone()),
                                                            parent_part_idx: Some(self.edit_mesh_part),
                                                            texture_index: Some(self.edit_mesh_tex_slot as i32),
                                                            blend_mode: Some(self.edit_mesh_blend),
                                                            opacity_set: Some(self.edit_mesh_opacity),
                                                            draw_order_set: Some(self.edit_mesh_draw_order),
                                                            translate_xy: need_move
                                                                .then_some([self.edit_mesh_dx, self.edit_mesh_dy]),
                                                            scale_xy: need_scale
                                                                .then_some([self.edit_mesh_scale, self.edit_mesh_scale]),
                                                            uv_rect_set: uv_set,
                                                            ..Default::default()
                                                        },
                                                    ));
                                                    self.editing_mesh_idx = None;
                                                }
                                                if studio_small_button(ui, "取消").clicked() {
                                                    self.editing_mesh_idx = None;
                                                }
                                            });
                                        }
                                    });
                                ui.add_space(4.0);
                            }
                        });
                    }

                    Live2dInspectorTab::PhysicsInfo => {
                        egui::ScrollArea::vertical().id_salt("phys_info").show(ui, |ui| {
                            let c = l2d.runtime.canvas();
                            let meshes = l2d.runtime.meshes();
                            let total_verts: usize = meshes.iter().map(|m| m.vertices().len()).sum();
                            let total_tris: usize =
                                meshes.iter().map(|m| m.indices().len() / 3).sum();
                            let masked_cnt =
                                meshes.iter().filter(|m| !m.masks().is_empty()).count();

                            ui.columns(2, |cols| {
                                stat_tile(
                                    &mut cols[0],
                                    "ArtMesh",
                                    &format!("{}", meshes.len()),
                                    &format!("蒙版 {}", masked_cnt),
                                    ACCENT_VIOLET,
                                );
                                stat_tile(
                                    &mut cols[1],
                                    "顶点 / 面",
                                    &format!("{}", total_verts),
                                    &format!("{} 三角形", total_tris),
                                    ACCENT,
                                );
                            });
                            ui.add_space(6.0);
                            ui.columns(2, |cols| {
                                stat_tile(
                                    &mut cols[0],
                                    "参数 / 部件",
                                    &format!("{}", l2d.runtime.parameter_ids().len()),
                                    &format!("{} 部件", l2d.runtime.part_ids().len()),
                                    ACCENT_EMERALD,
                                );
                                stat_tile(
                                    &mut cols[1],
                                    "画布 / 贴图",
                                    &format!("{:.0}×{:.0}", c.width(), c.height()),
                                    &format!(
                                        "{} 张 · {:.1} MB",
                                        l2d.textures.len(),
                                        l2d.moc3_bytes.len() as f64 / (1024.0 * 1024.0)
                                    ),
                                    ACCENT_AMBER,
                                );
                            });

                            if l2d.physics.is_some() {
                                ui.add_space(10.0);
                                card_frame().show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new("Physics3")
                                                .strong()
                                                .color(TEXT_PRIMARY),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if let Some(ref mut phys) = l2d.physics {
                                                    if studio_button(ui, "重置").clicked() {
                                                        phys.reset();
                                                        l2d.gravity = phys.default_gravity;
                                                        l2d.wind = phys.default_wind;
                                                    }
                                                }
                                            },
                                        );
                                    });
                                    ui.add_space(4.0);
                                    ui.checkbox(&mut l2d.physics_enabled, "物理模拟");
                                    ui.add(
                                        egui::Slider::new(&mut l2d.wind[0], -2.0..=2.0)
                                            .text("风力 X"),
                                    );
                                    ui.add(
                                        egui::Slider::new(&mut l2d.wind[1], -2.0..=2.0)
                                            .text("风力 Y"),
                                    );
                                    ui.add(
                                        egui::Slider::new(&mut l2d.gravity[0], -1.5..=1.5)
                                            .text("重力 X"),
                                    );
                                    ui.add(
                                        egui::Slider::new(&mut l2d.gravity[1], -1.5..=1.5)
                                            .text("重力 Y"),
                                    );
                                    if let Some(ref phys) = l2d.physics {
                                        ui.add_space(6.0);
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                                            for rig in &phys.rig_infos {
                                                mini_tag(ui, &rig.name, ACCENT_EMERALD);
                                            }
                                        });
                                    }
                                });
                            }

                            if !l2d.hit_area_names.is_empty() {
                                ui.add_space(10.0);
                                card_frame().show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        egui::RichText::new("HitAreas")
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.add_space(6.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                                        for ha in &l2d.hit_area_names {
                                            mini_tag(ui, ha, ACCENT);
                                        }
                                    });
                                });
                            }

                            ui.add_space(10.0);
                            card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("模型编辑")
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if studio_small_button(ui, "替换 .moc3").clicked() {
                                                if let Some(p) = rfd::FileDialog::new()
                                                    .set_title("选择新的 .moc3 文件")
                                                    .add_filter("Live2D MOC3", &["moc3"])
                                                    .pick_file()
                                                {
                                                    replace_moc3_path = Some(p);
                                                }
                                            }
                                        },
                                    );
                                });
                            });
                        });
                    }
                }
            });

        // Full-bleed Central GPU Live2D Viewport
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let rect = ui.available_rect_before_wrap();
                let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());

                draw_viewport_background(ui.painter(), rect, self.l2d_bg, self.l2d_custom_bg);

                if resp.dragged_by(egui::PointerButton::Primary)
                    || resp.dragged_by(egui::PointerButton::Middle)
                {
                    let delta = resp.drag_delta();
                    self.l2d_pan[0] += (delta.x / rect.width().max(1.0)) * 2.0;
                    self.l2d_pan[1] -= (delta.y / rect.height().max(1.0)) * 2.0;
                }
                if resp.hovered() {
                    let scroll = ui.input(|i| i.raw_scroll_delta.y);
                    if scroll.abs() > 0.0 {
                        let factor = (scroll * 0.0015).exp();
                        self.l2d_zoom = (self.l2d_zoom * factor).clamp(0.15, 10.0);
                    }
                }
                if resp.double_clicked() {
                    self.l2d_zoom = 1.0;
                    self.l2d_pan = [0.0, 0.0];
                }

                // Direct pixel-accurate part picking on Live2D canvas (when 点选 mode active or Alt+Click)
                let alt_held = ui.input(|i| i.modifiers.alt);
                if resp.clicked() && (self.l2d_pick_mode || alt_held) {
                    if let Some(pos) = resp.interact_pointer_pos() {
                        if let Some(l2d) = self.loaded.as_ref().and_then(|m| m.live2d.as_ref()) {
                            let mvp = build_live2d_mvp(
                                l2d.model_bounds,
                                rect.width(),
                                rect.height(),
                                self.l2d_zoom,
                                self.l2d_pan,
                            );
                            let sx = mvp[0];
                            let sy = mvp[5];
                            let tx = mvp[12];
                            let ty = mvp[13];
                            if sx.abs() > 1e-6 && sy.abs() > 1e-6 {
                                let ndc_x = ((pos.x - rect.min.x) / rect.width().max(1.0)) * 2.0 - 1.0;
                                let ndc_y = 1.0 - ((pos.y - rect.min.y) / rect.height().max(1.0)) * 2.0;
                                let wx = (ndc_x - tx) / sx;
                                let wy = (ndc_y - ty) / sy;
                                self.l2d_picked_part = l2d.pick_drawable_at_world([wx, wy]);
                            }
                        }
                    }
                }

                let target_look = ui.input(|i| i.pointer.hover_pos()).and_then(|pos| {
                    if rect.contains(pos) {
                        let nx =
                            ((pos.x - rect.center().x) / (rect.width() * 0.5)).clamp(-1.0, 1.0);
                        let ny =
                            -((pos.y - rect.center().y) / (rect.height() * 0.5)).clamp(-1.0, 1.0);
                        Some([nx, ny])
                    } else {
                        None
                    }
                });

                let (snapshot, active_motion_label) =
                    if let Some(l2d) = self.loaded.as_mut().and_then(|m| m.live2d.as_mut()) {
                        l2d.step(dt, target_look);
                        let mvp = build_live2d_mvp(
                            l2d.model_bounds,
                            rect.width(),
                            rect.height(),
                            self.l2d_zoom,
                            self.l2d_pan,
                        );
                        let m_label = l2d.active_motion.and_then(|i| {
                            l2d.motions.get(i).map(|m| {
                                format!(
                                    "{} {}  {:.1}s/{:.1}s",
                                    if l2d.playing { "▶" } else { "⏸" },
                                    m.name(),
                                    l2d.motion_time,
                                    m.duration()
                                )
                            })
                        });
                        (
                            Some(Arc::new(Live2dFrameSnapshot {
                                texture_generation: l2d.texture_generation,
                                textures: Arc::clone(&l2d.textures),
                                meshes: l2d.runtime.meshes().to_vec(),
                                mvp,
                                wireframe: self.l2d_wireframe,
                                solo_drawables: l2d.effective_solo_drawables(),
                            })),
                            m_label,
                        )
                    } else {
                        (None, None)
                    };

                if let Some(snapshot) = snapshot {
                    if self.use_wgpu {
                        ui.painter()
                            .add(Live2dWgpuCallback::new_paint_callback(rect, snapshot));
                    } else {
                        let renderer = Arc::clone(&self.live2d_gl);
                        let cb = egui::PaintCallback {
                            rect,
                            callback: Arc::new(eframe::egui_glow::CallbackFn::new(
                                move |_info, painter| {
                                    if let Ok(mut guard) = renderer.lock() {
                                        if let Some(ref mut r) = *guard {
                                            r.paint(painter.gl(), &snapshot);
                                        }
                                    }
                                },
                            )),
                        };
                        ui.painter().add(cb);
                    }
                }

                // Floating Top-Left Glass HUD
                egui::Area::new(egui::Id::new("l2d_top_hud"))
                    .fixed_pos(rect.min + egui::vec2(14.0, 14.0))
                    .show(ctx, |ui| {
                        glass_pill_frame().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if let Some(l2d) =
                                    self.loaded.as_mut().and_then(|m| m.live2d.as_mut())
                                {
                                    toggle_pill(ui, &mut l2d.look_at_enabled, "视线");
                                    toggle_pill(ui, &mut l2d.physics_enabled, "物理");
                                    toggle_pill(ui, &mut l2d.breathing_enabled, "呼吸");
                                }
                                toggle_pill(ui, &mut self.l2d_wireframe, "线框");
                                toggle_pill(ui, &mut self.l2d_pick_mode, "点选");

                                ui.separator();

                                for bg in [
                                    CanvasBg::DotStudio,
                                    CanvasBg::Checkerboard,
                                    CanvasBg::SolidDark,
                                    CanvasBg::SolidLight,
                                    CanvasBg::ChromaGreen,
                                ] {
                                    let active = self.l2d_bg == bg;
                                    let col = bg.swatch_color(self.l2d_custom_bg);
                                    let (srect, sresp) = ui.allocate_exact_size(
                                        egui::vec2(15.0, 15.0),
                                        egui::Sense::click(),
                                    );
                                    ui.painter().circle_filled(srect.center(), 6.5, col);
                                    ui.painter().circle_stroke(
                                        srect.center(),
                                        7.2,
                                        egui::Stroke::new(
                                            if active { 1.8_f32 } else { 1.0_f32 },
                                            if active { ACCENT } else { BORDER_STRONG },
                                        ),
                                    );
                                    if sresp.on_hover_text(bg.label()).clicked() {
                                        self.l2d_bg = bg;
                                    }
                                }
                                if ui
                                    .color_edit_button_srgb(&mut self.l2d_custom_bg)
                                    .on_hover_text("自定义背景")
                                    .changed()
                                {
                                    self.l2d_bg = CanvasBg::Custom;
                                }

                                ui.separator();
                                if icon_btn(ui, StudioIcon::FitView, false, false, "重置镜头视图")
                                    .clicked()
                                {
                                    self.l2d_zoom = 1.0;
                                    self.l2d_pan = [0.0, 0.0];
                                }
                                if icon_btn(ui, StudioIcon::Camera, false, false, "保存透明背景 PNG 截图")
                                    .clicked()
                                {
                                    if let Some(l2d) =
                                        self.loaded.as_ref().and_then(|m| m.live2d.as_ref())
                                    {
                                        if let Some(p) = rfd::FileDialog::new()
                                            .set_file_name(format!("{}.png", l2d.model_name))
                                            .add_filter("PNG", &["png"])
                                            .save_file()
                                        {
                                            let img = render_live2d_rgba(l2d, 1024, 1024, None);
                                            match img.save(&p) {
                                                Ok(_) => {
                                                    pending_toast =
                                                        Some((format!("已保存 {}", p.display()), false));
                                                }
                                                Err(e) => {
                                                    pending_toast =
                                                        Some((format!("保存失败: {}", e), true));
                                                }
                                            }
                                        }
                                    }
                                }
                            });
                        });
                    });

                // Compact Bottom-Left Telemetry HUD
                egui::Area::new(egui::Id::new("l2d_bottom_hud"))
                    .fixed_pos(egui::pos2(rect.min.x + 14.0, rect.max.y - 40.0))
                    .show(ctx, |ui| {
                        glass_pill_frame().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let fps_col = if self.fps_smooth >= 45.0 {
                                    ACCENT_EMERALD
                                } else {
                                    ACCENT_AMBER
                                };
                                ui.label(egui::RichText::new("●").size(9.0).color(fps_col));
                                ui.monospace(
                                    egui::RichText::new(format!("{:.0} FPS", self.fps_smooth))
                                        .size(11.0)
                                        .color(TEXT_PRIMARY),
                                );
                                ui.label(egui::RichText::new("·").color(TEXT_MUTED));
                                ui.monospace(
                                    egui::RichText::new(format!("{:.0}%", self.l2d_zoom * 100.0))
                                        .size(11.0)
                                        .color(TEXT_SECONDARY),
                                );
                                if let Some(ref ml) = active_motion_label {
                                    ui.label(egui::RichText::new("·").color(TEXT_MUTED));
                                    ui.label(egui::RichText::new(ml).size(11.0).color(ACCENT));
                                }
                            });
                        });
                    });

                // Picked Part Floating Linkage Pill (bottom-right)
                if let Some((didx, part_opt)) = self.l2d_picked_part {
                    let picked_info: Option<(String, String, bool)> = self
                        .loaded
                        .as_ref()
                        .and_then(|m| m.live2d.as_ref())
                        .map(|l2d| {
                            let mesh_id = l2d
                                .drawable_ids
                                .get(didx)
                                .cloned()
                                .unwrap_or_else(|| format!("ArtMesh{}", didx));
                            if let Some(pidx) = part_opt {
                                let pname = l2d.part_display_label(pidx);
                                let pid = l2d
                                    .runtime
                                    .part_ids()
                                    .get(pidx)
                                    .cloned()
                                    .unwrap_or_default();
                                let is_solo = l2d.solo_part_index == Some(pidx);
                                (pname, format!("{} · {}", pid, mesh_id), is_solo)
                            } else {
                                (mesh_id, "独立网格".to_string(), false)
                            }
                        });
                    if let Some((title, sub, is_solo)) = picked_info {
                        egui::Area::new(egui::Id::new("l2d_picked_hud"))
                            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-14.0, -14.0))
                            .show(ctx, |ui| {
                                glass_pill_frame().show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        mini_tag(ui, "已点选", ACCENT);
                                        ui.label(
                                            egui::RichText::new(&title)
                                                .strong()
                                                .size(12.0)
                                                .color(TEXT_PRIMARY),
                                        );
                                        ui.label(
                                            egui::RichText::new(&sub)
                                                .monospace()
                                                .size(10.5)
                                                .color(TEXT_MUTED),
                                        );
                                        ui.separator();
                                        if accent_button(ui, "编辑贴图区域").clicked() {
                                            if let Some(pidx) = part_opt {
                                                jump_to_tex_part = Some(pidx);
                                            } else {
                                                jump_to_tex_drawable = Some(didx);
                                            }
                                        }
                                        if let Some(pidx) = part_opt {
                                            if studio_small_button(ui, "定位部件").clicked() {
                                                focus_part_in_list = Some(pidx);
                                            }
                                            if icon_btn(
                                                ui,
                                                StudioIcon::Solo,
                                                is_solo,
                                                false,
                                                "独显该部件",
                                            )
                                            .clicked()
                                            {
                                                if let Some(l2d) = self
                                                    .loaded
                                                    .as_mut()
                                                    .and_then(|m| m.live2d.as_mut())
                                                {
                                                    l2d.solo_drawable_index = None;
                                                    l2d.solo_part_index =
                                                        if is_solo { None } else { Some(pidx) };
                                                }
                                            }
                                        }
                                        if icon_btn(ui, StudioIcon::Close, false, false, "关闭提示")
                                            .clicked()
                                        {
                                            self.l2d_picked_part = None;
                                        }
                                    });
                                });
                            });
                    }
                }

                let needs_repaint = self
                    .loaded
                    .as_ref()
                    .and_then(|m| m.live2d.as_ref())
                    .is_some_and(|l2d| l2d.needs_continuous_repaint(target_look));
                if needs_repaint {
                    ctx.request_repaint();
                }
            });

        if let Some((pid, disp, parent)) = add_part_req {
            if let Some(ref mut loaded) = self.loaded {
                match self.editor.add_live2d_part(loaded, &pid, &disp, parent) {
                    Ok(idx) => {
                        self.tex_regions_cache = None;
                        self.l2d_highlighted_part = Some(idx);
                        pending_toast = Some((format!("已新建部件 {}", pid), false));
                    }
                    Err(e) => pending_toast = Some((format!("新建部件失败: {}", e), true)),
                }
            }
        }
        if let Some((pidx, nid, ndisp, nparent)) = edit_part_req {
            if let Some(ref mut loaded) = self.loaded {
                match self.editor.edit_live2d_part(
                    loaded,
                    pidx,
                    Some(&nid),
                    Some(&ndisp),
                    Some(nparent),
                ) {
                    Ok(_) => {
                        self.tex_regions_cache = None;
                        pending_toast = Some((format!("已更新部件 {}", nid), false));
                    }
                    Err(e) => pending_toast = Some((format!("编辑部件失败: {}", e), true)),
                }
            }
        }
        if let Some(pidx) = delete_part_req {
            if let Some(ref mut loaded) = self.loaded {
                match self.editor.delete_live2d_part(loaded, pidx, true) {
                    Ok(n) => {
                        self.tex_regions_cache = None;
                        self.selected_region = None;
                        self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                        pending_toast =
                            Some((format!("已删除部件（移除 {} 个网格并重排贴图）", n), false));
                    }
                    Err(e) => pending_toast = Some((format!("删除部件失败: {}", e), true)),
                }
            }
        }
        if let Some(spec) = add_mesh_req {
            if let Some(ref mut loaded) = self.loaded {
                let id_lbl = spec.id.clone();
                match self.editor.add_live2d_mesh(loaded, spec) {
                    Ok(_) => {
                        self.tex_regions_cache = None;
                        pending_toast = Some((format!("已新建网格 {}", id_lbl), false));
                    }
                    Err(e) => pending_toast = Some((format!("新建网格失败: {}", e), true)),
                }
            }
        }
        if let Some((midx, edit)) = edit_mesh_req {
            if let Some(ref mut loaded) = self.loaded {
                match self.editor.edit_live2d_mesh(loaded, midx, edit) {
                    Ok(_) => {
                        self.tex_regions_cache = None;
                        pending_toast = Some(("已更新网格属性".to_string(), false));
                    }
                    Err(e) => pending_toast = Some((format!("编辑网格失败: {}", e), true)),
                }
            }
        }
        if let Some(midx) = delete_mesh_req {
            if let Some(ref mut loaded) = self.loaded {
                match self.editor.delete_live2d_mesh(loaded, midx, true) {
                    Ok(name) => {
                        self.tex_regions_cache = None;
                        self.selected_region = None;
                        self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                        pending_toast = Some((format!("已删除网格 {} 并自动重排贴图", name), false));
                    }
                    Err(e) => pending_toast = Some((format!("删除网格失败: {}", e), true)),
                }
            }
        }
        if revert_moc3_req {
            if let Some(ref mut loaded) = self.loaded {
                match self.editor.revert_moc3_and_atlases(loaded) {
                    Ok(true) => {
                        self.tex_regions_cache = None;
                        self.selected_region = None;
                        self.selected_loose_sprite = None;
                        self.l2d_picked_part = None;
                        self.editing_part_idx = None;
                        self.editing_mesh_idx = None;
                        self.mesh_uploaded_key = 0;
                        self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                        pending_toast =
                            Some(("已彻底还原部件、网格、UV 与关联贴图".to_string(), false));
                    }
                    Ok(false) => {}
                    Err(e) => pending_toast = Some((format!("还原失败: {}", e), true)),
                }
            }
        }
        if commit_l2d_overrides {
            if let Some(ref loaded) = self.loaded {
                let n = self.editor.commit_live2d_overrides(loaded);
                if n > 0 {
                    pending_toast = Some((format!("已将 {} 项参数/部件修改写入待保存补丁", n), false));
                }
            }
        }
        if let Some(moc_p) = replace_moc3_path {
            if let Some(ref mut loaded) = self.loaded {
                match self.editor.replace_moc3_from_file(loaded, &moc_p) {
                    Ok(_) => {
                        self.tex_regions_cache = None;
                        self.selected_region = None;
                        self.l2d_picked_part = None;
                        pending_toast = Some(("已替换并热加载 .moc3 模型".to_string(), false));
                    }
                    Err(e) => pending_toast = Some((format!("替换失败: {}", e), true)),
                }
            }
        }
        if let Some(pidx) = focus_part_in_list {
            self.jump_to_live2d_part(pidx, false);
        }
        if let Some(pidx) = jump_to_tex_part {
            self.jump_to_part_texture_region(pidx);
        } else if let Some(didx) = jump_to_tex_drawable {
            let target = self.loaded.as_ref().and_then(|loaded| {
                let l2d = loaded.live2d.as_ref()?;
                let mesh = l2d.runtime.meshes().get(didx)?;
                let slot = usize::try_from(mesh.texture_index()).unwrap_or(0);
                let tex_idx = l2d_slot_to_mod_tex_idx(loaded, slot);
                let regs = extract_texture_regions(loaded, tex_idx, RegionGroupingMode::ByMesh);
                let reg = regs
                    .into_iter()
                    .find(|r| r.drawable_indices.contains(&didx))?;
                Some((tex_idx, reg))
            });
            if let Some((tex_idx, reg)) = target {
                let lbl = reg.label.clone();
                self.selected_texture = tex_idx;
                self.tex_region_mode = RegionGroupingMode::ByMesh;
                self.tex_show_uv_overlay = true;
                self.selected_region = Some(reg);
                self.pending_focus_region = true;
                self.active_tab = MainTab::Textures;
                pending_toast = Some((format!("已定位贴图网格 · {}", lbl), false));
            }
        }
        if let Some((msg, err)) = pending_toast {
            self.set_status(msg, err);
        }
    }

    fn draw_mesh3d_view(&mut self, ctx: &egui::Context) {
        let mut pending_toast: Option<(String, bool)> = None;

        egui::SidePanel::left("mesh_list_panel")
            .resizable(true)
            .default_width(265.0)
            .frame(
                egui::Frame::NONE
                    .fill(BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                let (mesh_summaries, tex_names): (Vec<(String, usize, usize)>, Vec<String>) =
                    if let Some(ref loaded) = self.loaded {
                        (
                            loaded
                                .meshes()
                                .iter()
                                .map(|m| (m.name.clone(), m.positions.len(), m.triangle_count()))
                                .collect(),
                            loaded.textures().iter().map(|t| t.name.clone()).collect(),
                        )
                    } else {
                        (Vec::new(), Vec::new())
                    };

                ui.label(
                    egui::RichText::new(format!("Mesh ({})", mesh_summaries.len()))
                        .strong()
                        .size(13.5),
                );
                ui.add_space(6.0);

                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        toggle_pill(ui, &mut self.mesh_wireframe, "线框");
                        if studio_button(ui, "重置").clicked() {
                            self.mesh_yaw = 0.4;
                            self.mesh_pitch = 0.2;
                            self.mesh_dist = 2.8;
                            self.mesh_pan = [0.0, 0.0];
                        }
                    });
                    if !tex_names.is_empty() {
                        ui.add_space(4.0);
                        let cur_label = self
                            .selected_mesh_tex
                            .and_then(|i| tex_names.get(i))
                            .map(|s| s.as_str())
                            .unwrap_or("无贴图");
                        egui::ComboBox::from_label("贴图")
                            .selected_text(cur_label)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.selected_mesh_tex, None, "无贴图");
                                for (i, nm) in tex_names.iter().enumerate() {
                                    ui.selectable_value(&mut self.selected_mesh_tex, Some(i), nm);
                                }
                            });
                    }
                    ui.add_space(6.0);
                    if accent_button_sized(ui, "导出 OBJ", [ui.available_width(), 28.0]).clicked() {
                        if let Some(mesh) = self
                            .loaded
                            .as_ref()
                            .and_then(|m| m.meshes().get(self.selected_mesh))
                        {
                            if let Some(path) = rfd::FileDialog::new()
                                .set_file_name(format!("{}.obj", mesh.name))
                                .add_filter("OBJ", &["obj"])
                                .save_file()
                            {
                                match std::fs::write(&path, mesh.to_obj_string()) {
                                    Ok(_) => {
                                        pending_toast =
                                            Some((format!("已导出 {}", path.display()), false))
                                    }
                                    Err(e) => {
                                        pending_toast = Some((format!("导出失败: {}", e), true))
                                    }
                                }
                            }
                        }
                    }
                });

                ui.add_space(8.0);
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (i, (name, vcnt, tcnt)) in mesh_summaries.iter().enumerate() {
                        let sel = self.selected_mesh == i;
                        let resp = egui::Frame::NONE
                            .fill(if sel { ACCENT_FILL } else { BG_CARD })
                            .corner_radius(7.0)
                            .stroke(egui::Stroke::new(
                                1.0_f32,
                                if sel { ACCENT } else { BORDER_SUBTLE },
                            ))
                            .inner_margin(egui::Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(egui::RichText::new(name).strong().size(12.5));
                                ui.monospace(
                                    egui::RichText::new(format!("{}v · {}t", vcnt, tcnt))
                                        .size(10.5)
                                        .color(TEXT_MUTED),
                                );
                            })
                            .response
                            .interact(egui::Sense::click());
                        if resp.clicked() {
                            self.selected_mesh = i;
                        }
                        ui.add_space(4.0);
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let rect = ui.available_rect_before_wrap();
                let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
                draw_viewport_background(ui.painter(), rect, CanvasBg::DotStudio, [0, 0, 0]);

                if resp.dragged_by(egui::PointerButton::Primary) {
                    let d = resp.drag_delta();
                    self.mesh_yaw += d.x * 0.01;
                    self.mesh_pitch = (self.mesh_pitch + d.y * 0.01).clamp(-1.5, 1.5);
                }
                if resp.dragged_by(egui::PointerButton::Secondary)
                    || resp.dragged_by(egui::PointerButton::Middle)
                {
                    let d = resp.drag_delta();
                    self.mesh_pan[0] += d.x * 0.004 * self.mesh_dist;
                    self.mesh_pan[1] -= d.y * 0.004 * self.mesh_dist;
                }
                if resp.hovered() {
                    let s = ui.input(|i| i.raw_scroll_delta.y);
                    if s.abs() > 0.0 {
                        self.mesh_dist = (self.mesh_dist * (-s * 0.0015).exp()).clamp(0.4, 25.0);
                    }
                }

                let frame = if let Some(ref loaded) = self.loaded {
                    if let Some(mesh) = loaded.meshes().get(self.selected_mesh) {
                        let mesh_key = (self.generation << 20) | (self.selected_mesh as u64 + 1);
                        let mesh_upload = if self.mesh_uploaded_key != mesh_key {
                            self.mesh_uploaded_key = mesh_key;
                            Some(mesh.clone())
                        } else {
                            None
                        };
                        let (tex_key, tex_upload, has_texture) =
                            if let Some(tidx) = self.selected_mesh_tex {
                                if let Some(t) = loaded.textures().get(tidx) {
                                    let tk = (self.generation << 20) | (tidx as u64 + 1);
                                    let tu = if self.mesh_tex_uploaded_key != tk {
                                        self.mesh_tex_uploaded_key = tk;
                                        Some((t.width, t.height, t.rgba.clone()))
                                    } else {
                                        None
                                    };
                                    (tk, tu, true)
                                } else {
                                    (0, None, false)
                                }
                            } else {
                                (0, None, false)
                            };
                        Some(Arc::new(Mesh3dFrame {
                            mesh_key,
                            mesh_upload,
                            tex_key,
                            tex_upload,
                            has_texture,
                            wireframe: self.mesh_wireframe,
                            yaw: self.mesh_yaw,
                            pitch: self.mesh_pitch,
                            distance: self.mesh_dist,
                            pan: self.mesh_pan,
                            aspect: rect.width() / rect.height().max(1.0),
                        }))
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some(frame) = frame {
                    if self.use_wgpu {
                        ui.painter().add(Mesh3dWgpuCallback::new_paint_callback(
                            rect,
                            ctx.pixels_per_point(),
                            frame,
                        ));
                    } else {
                        let renderer = Arc::clone(&self.mesh3d_gl);
                        let cb = egui::PaintCallback {
                            rect,
                            callback: Arc::new(eframe::egui_glow::CallbackFn::new(
                                move |_info, painter| {
                                    if let Ok(mut guard) = renderer.lock() {
                                        if let Some(ref mut r) = *guard {
                                            r.paint(painter.gl(), &frame);
                                        }
                                    }
                                },
                            )),
                        };
                        ui.painter().add(cb);
                    }
                }
            });

        if let Some((msg, err)) = pending_toast {
            self.set_status(msg, err);
        }
    }

    fn draw_textures_view(&mut self, ctx: &egui::Context) {
        let regions = self.ensure_tex_regions();
        let has_regions = !regions.is_empty();

        // Keep selected_region in sync if switching textures
        if let Some(ref sel) = self.selected_region {
            if sel.tex_idx != self.selected_texture {
                self.selected_region = None;
            }
        }

        let mut pending_toast: Option<(String, bool)> = None;
        let mut replace_img_path: Option<PathBuf> = None;
        let mut revert_tex = false;
        let mut updated_adj: Option<TextureAdjustments> = None;

        // Region-specific deferred actions
        let mut updated_region_layer: Option<RegionEditLayer> = None;
        let mut replace_region_path: Option<(TextureUvRegion, PathBuf)> = None;
        let mut export_region_req: Option<(TextureUvRegion, u32, PathBuf)> = None;
        let mut remove_region_id: Option<String> = None;
        let mut toggle_layer_enabled: Option<(String, bool)> = None;
        let mut jump_to_part_req: Option<(usize, bool)> = None;
        let mut expand_to_part_req: Option<usize> = None;
        let mut select_region_by_id: Option<String> = None;
        let mut clear_selected_region = false;

        // Texture & Atlas CRUD deferred actions
        let mut insert_sprite_path: Option<PathBuf> = None;
        let mut add_tex_page_path: Option<PathBuf> = None;
        let mut delete_tex_page_idx: Option<usize> = None;
        let mut repack_atlas_req = false;
        let mut remove_loose_sprite_id: Option<String> = None;
        let mut create_mesh_from_sprite: Option<String> = None;

        let loose_sprites_cur: Vec<crate::atlas::LooseAtlasSprite> = self
            .editor
            .loose_sprites
            .get(&self.selected_texture)
            .cloned()
            .unwrap_or_default();
        if let Some(ref sid) = self.selected_loose_sprite {
            if !loose_sprites_cur.iter().any(|s| &s.id == sid) {
                self.selected_loose_sprite = None;
            }
        }
        let cur_tex_dims = self
            .loaded
            .as_ref()
            .and_then(|m| m.textures().get(self.selected_texture))
            .map(|t| (t.width, t.height))
            .unwrap_or((1, 1));

        let edited_region_ids: std::collections::HashSet<String> = self
            .editor
            .region_edits
            .get(&self.selected_texture)
            .map(|v| {
                v.iter()
                    .filter(|l| l.is_effective())
                    .map(|l| l.region_id.clone())
                    .collect()
            })
            .unwrap_or_default();

        // ── Right Panel: Selected Region (with Auto Part Link) OR Whole-Texture Editor ──
        egui::SidePanel::right("tex_editor_panel")
            .resizable(true)
            .default_width(292.0)
            .min_width(250.0)
            .max_width(400.0)
            .frame(
                egui::Frame::NONE
                    .fill(BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                let panel_w = ui.available_width();
                let tex_slider_w = (panel_w - 134.0).max(75.0);
                egui::ScrollArea::vertical()
                    .id_salt("tex_editor_scroll")
                    .show(ui, |ui| {
                        if let Some(selected_sp) = self
                            .selected_loose_sprite
                            .as_deref()
                            .and_then(|sid| loose_sprites_cur.iter().find(|s| s.id == sid))
                            .cloned()
                        {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("未绑定贴图块")
                                        .strong()
                                        .size(13.5)
                                        .color(ACCENT_AMBER),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if studio_small_button(ui, "切回整图").clicked() {
                                            self.selected_loose_sprite = None;
                                        }
                                    },
                                );
                            });
                            ui.add_space(6.0);
                            egui::Frame::NONE
                                .fill(BG_CARD)
                                .corner_radius(9.0)
                                .stroke(egui::Stroke::new(
                                    1.0_f32,
                                    ACCENT_AMBER.linear_multiply(0.8),
                                ))
                                .inner_margin(10.0)
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal_wrapped(|ui| {
                                        mini_tag(ui, "未绑定", ACCENT_AMBER);
                                        ui.label(
                                            egui::RichText::new(&selected_sp.name)
                                                .strong()
                                                .size(13.0)
                                                .color(TEXT_PRIMARY),
                                        );
                                    });
                                    ui.add_space(4.0);
                                    let r = selected_sp.rect_in_atlas;
                                    ui.monospace(
                                        egui::RichText::new(format!(
                                            "{}×{} px · 位置 ({},{})–({},{})",
                                            selected_sp.width,
                                            selected_sp.height,
                                            r[0],
                                            r[1],
                                            r[2],
                                            r[3]
                                        ))
                                        .size(10.5)
                                        .color(TEXT_SECONDARY),
                                    );
                                    ui.add_space(6.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = egui::vec2(5.0, 5.0);
                                        if studio_small_button(ui, "删除并重排")
                                            .on_hover_text("从图集中移除此贴图块并自动重排其余区域")
                                            .clicked()
                                        {
                                            remove_loose_sprite_id = Some(selected_sp.id.clone());
                                        }
                                        if self
                                            .loaded
                                            .as_ref()
                                            .and_then(|m| m.live2d.as_ref())
                                            .is_some()
                                            && accent_button(ui, "由此块新建网格")
                                                .on_hover_text("可选：基于此贴图块创建 Live2D 网格")
                                                .clicked()
                                        {
                                            create_mesh_from_sprite = Some(selected_sp.id.clone());
                                        }
                                    });
                                });
                        } else if let Some(region) = self.selected_region.clone() {
                            // Header: Selected Region Mode + Close to Whole Texture
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("区域编辑")
                                        .strong()
                                        .size(13.5)
                                        .color(ACCENT),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if studio_small_button(ui, "切回整图").clicked() {
                                            clear_selected_region = true;
                                        }
                                    },
                                );
                            });
                            ui.add_space(6.0);

                            // 1. Auto-Linked Part Card
                            egui::Frame::NONE
                                .fill(BG_CARD)
                                .corner_radius(9.0)
                                .stroke(egui::Stroke::new(1.0_f32, ACCENT.linear_multiply(0.75)))
                                .inner_margin(10.0)
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                                        let (tag_txt, tag_col) = match region.target {
                                            crate::editor::RegionTarget::Live2dPart { .. } => {
                                                ("部件", ACCENT_VIOLET)
                                            }
                                            crate::editor::RegionTarget::Live2dDrawable { .. } => {
                                                ("网格", ACCENT)
                                            }
                                            crate::editor::RegionTarget::UnityMesh { .. } => {
                                                ("3D Mesh", ACCENT_AMBER)
                                            }
                                        };
                                        mini_tag(ui, tag_txt, tag_col);
                                        ui.label(
                                            egui::RichText::new(&region.label)
                                                .strong()
                                                .size(13.0)
                                                .color(TEXT_PRIMARY),
                                        );
                                    });

                                    let pw = region.pixel_bounds[2]
                                        .saturating_sub(region.pixel_bounds[0]);
                                    let ph = region.pixel_bounds[3]
                                        .saturating_sub(region.pixel_bounds[1]);
                                    ui.add_space(4.0);
                                    ui.monospace(
                                        egui::RichText::new(format!(
                                            "{} · {}×{} px ({} 三角形)",
                                            region.sub_label,
                                            pw,
                                            ph,
                                            region.uv_triangles.len()
                                        ))
                                        .size(10.5)
                                        .color(TEXT_SECONDARY),
                                    );

                                    if !region.part_breadcrumb.is_empty() {
                                        let crumb: String = region
                                            .part_breadcrumb
                                            .iter()
                                            .map(|(_, s)| s.as_str())
                                            .collect::<Vec<_>>()
                                            .join(" › ");
                                        ui.add_space(3.0);
                                        ui.label(
                                            egui::RichText::new(crumb)
                                                .size(10.5)
                                                .color(TEXT_MUTED),
                                        );
                                    }

                                    if let Some(pidx) = region.part_idx {
                                        ui.add_space(6.0);
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = egui::vec2(5.0, 5.0);
                                            if accent_button(ui, "定位部件").clicked() {
                                                jump_to_part_req = Some((pidx, false));
                                            }
                                            if studio_small_button(ui, "独显预览")
                                                .on_hover_text("在 Live2D 中高亮该部件并淡化其余部件")
                                                .clicked()
                                            {
                                                jump_to_part_req = Some((pidx, true));
                                            }
                                            if matches!(
                                                region.target,
                                                crate::editor::RegionTarget::Live2dDrawable { .. }
                                            ) && studio_small_button(ui, "选整个部件").clicked()
                                            {
                                                expand_to_part_req = Some(pidx);
                                            }
                                        });
                                    }
                                });

                            ui.add_space(8.0);

                            // Load or create draft RegionEditLayer for this region
                            let existing_layer = self
                                .editor
                                .get_region_layer(self.selected_texture, &region.id)
                                .cloned();
                            let has_existing = existing_layer.is_some();
                            let mut layer = existing_layer
                                .unwrap_or_else(|| RegionEditLayer::from_region(&region));
                            let orig_layer_cmp = (
                                layer.enabled,
                                layer.pad_px,
                                layer.feather_px,
                                layer.adjustments.clone(),
                                layer.tint_rgb,
                                layer.tint_strength,
                                layer.erase_transparent,
                            );

                            // 2. Local Region Replace / Export Card
                            card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = egui::vec2(5.0, 5.0);
                                    if accent_button(ui, "替换区域").clicked() {
                                        if let Some(p) = rfd::FileDialog::new()
                                            .set_title("选择用于替换该区域的图片")
                                            .add_filter(
                                                "图片",
                                                &["png", "jpg", "jpeg", "webp", "bmp"],
                                            )
                                            .pick_file()
                                        {
                                            replace_region_path = Some((region.clone(), p));
                                        }
                                    }
                                    if studio_small_button(ui, "导出区域 PNG")
                                        .on_hover_text("裁剪并导出该部件用到的贴图区域（外部透明）")
                                        .clicked()
                                    {
                                        let safe_name: String = region
                                            .label
                                            .chars()
                                            .map(|c| {
                                                if c.is_alphanumeric() || c == '_' || c == '-' {
                                                    c
                                                } else {
                                                    '_'
                                                }
                                            })
                                            .collect();
                                        if let Some(p) = rfd::FileDialog::new()
                                            .set_file_name(format!("{}_region.png", safe_name))
                                            .add_filter("PNG", &["png"])
                                            .save_file()
                                        {
                                            export_region_req =
                                                Some((region.clone(), layer.pad_px, p));
                                        }
                                    }
                                    if has_existing && studio_small_button(ui, "还原").clicked() {
                                        remove_region_id = Some(region.id.clone());
                                    }
                                });
                                if let Some(ref rname) = layer.replacement_name {
                                    ui.add_space(5.0);
                                    ui.horizontal(|ui| {
                                        mini_tag(ui, "已替换", ACCENT_EMERALD);
                                        ui.label(
                                            egui::RichText::new(rname)
                                                .size(11.0)
                                                .color(TEXT_SECONDARY),
                                        );
                                    });
                                }
                            });

                            ui.add_space(8.0);

                            // 3. Local Color Grading, Tint, Erase & Mask Precision Card
                            card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("局部调色")
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.checkbox(&mut layer.enabled, "启用");
                                        },
                                    );
                                });
                                ui.add_space(4.0);
                                toggle_pill(
                                    ui,
                                    &mut layer.erase_transparent,
                                    "透明擦除（隐藏该区域）",
                                );

                                if !layer.erase_transparent {
                                    ui.add_space(6.0);
                                    ui.spacing_mut().slider_width = tex_slider_w;
                                    ui.add(
                                        egui::Slider::new(&mut layer.adjustments.brightness, -0.8..=0.8)
                                            .clamping(egui::SliderClamping::Edits)
                                            .fixed_decimals(2)
                                            .text("亮度"),
                                    );
                                    ui.add(
                                        egui::Slider::new(&mut layer.adjustments.contrast, 0.2..=2.2)
                                            .clamping(egui::SliderClamping::Edits)
                                            .fixed_decimals(2)
                                            .text("对比"),
                                    );
                                    ui.add(
                                        egui::Slider::new(&mut layer.adjustments.saturation, 0.0..=2.2)
                                            .clamping(egui::SliderClamping::Edits)
                                            .fixed_decimals(2)
                                            .text("饱和"),
                                    );
                                    ui.add(
                                        egui::Slider::new(&mut layer.adjustments.hue_deg, -180.0..=180.0)
                                            .clamping(egui::SliderClamping::Edits)
                                            .fixed_decimals(0)
                                            .suffix("°")
                                            .text("色相"),
                                    );
                                    ui.add(
                                        egui::Slider::new(&mut layer.adjustments.alpha_scale, 0.0..=2.0)
                                            .clamping(egui::SliderClamping::Edits)
                                            .fixed_decimals(2)
                                            .text("透明"),
                                    );
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        ui.color_edit_button_rgb(&mut layer.tint_rgb);
                                        ui.spacing_mut().slider_width =
                                            (tex_slider_w - 36.0).max(60.0);
                                        ui.add(
                                            egui::Slider::new(&mut layer.tint_strength, 0.0..=1.0)
                                                .clamping(egui::SliderClamping::Edits)
                                                .fixed_decimals(2)
                                                .text("着色"),
                                        );
                                    });
                                    ui.add_space(5.0);
                                    ui.horizontal(|ui| {
                                        toggle_pill(ui, &mut layer.adjustments.flip_h, "水平翻转");
                                        toggle_pill(ui, &mut layer.adjustments.flip_v, "垂直翻转");
                                    });
                                }

                                ui.add_space(6.0);
                                ui.separator();
                                ui.add_space(4.0);
                                ui.spacing_mut().slider_width = tex_slider_w;
                                ui.add(
                                    egui::Slider::new(&mut layer.pad_px, 0..=12)
                                        .suffix(" px")
                                        .text("扩张"),
                                );
                                ui.add(
                                    egui::Slider::new(&mut layer.feather_px, 0..=8)
                                        .suffix(" px")
                                        .text("羽化"),
                                );

                                let new_cmp = (
                                    layer.enabled,
                                    layer.pad_px,
                                    layer.feather_px,
                                    layer.adjustments.clone(),
                                    layer.tint_rgb,
                                    layer.tint_strength,
                                    layer.erase_transparent,
                                );
                                if new_cmp != orig_layer_cmp {
                                    updated_region_layer = Some(layer);
                                }
                            });
                        } else {
                            // Whole-texture editor mode
                            ui.label(egui::RichText::new("整图编辑").strong().size(13.5));
                            ui.add_space(8.0);

                            card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    if accent_button_sized(ui, "替换贴图", [112.0, 28.0]).clicked()
                                    {
                                        if let Some(p) = rfd::FileDialog::new()
                                            .set_title("选择替换图片")
                                            .add_filter(
                                                "图片",
                                                &["png", "jpg", "jpeg", "webp", "bmp"],
                                            )
                                            .pick_file()
                                        {
                                            replace_img_path = Some(p);
                                        }
                                    }
                                    if studio_button_sized(ui, "还原原图", [96.0, 28.0])
                                        .on_hover_text("彻底还原原始贴图、区域修改、未绑定图块及关联网格 UV")
                                        .clicked()
                                    {
                                        revert_tex = true;
                                    }
                                });
                            });

                            ui.add_space(8.0);
                            card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                let mut adj = self
                                    .editor
                                    .tex_adjustments
                                    .get(&self.selected_texture)
                                    .cloned()
                                    .unwrap_or_default();
                                let orig = adj.clone();

                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("整图调色")
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if !adj.is_identity()
                                                && studio_small_button(ui, "重置").clicked()
                                            {
                                                adj = TextureAdjustments::default();
                                            }
                                        },
                                    );
                                });
                                ui.add_space(6.0);
                                ui.spacing_mut().slider_width = tex_slider_w;
                                ui.add(
                                    egui::Slider::new(&mut adj.brightness, -0.8..=0.8)
                                        .clamping(egui::SliderClamping::Edits)
                                        .fixed_decimals(2)
                                        .text("亮度"),
                                );
                                ui.add(
                                    egui::Slider::new(&mut adj.contrast, 0.2..=2.2)
                                        .clamping(egui::SliderClamping::Edits)
                                        .fixed_decimals(2)
                                        .text("对比"),
                                );
                                ui.add(
                                    egui::Slider::new(&mut adj.saturation, 0.0..=2.2)
                                        .clamping(egui::SliderClamping::Edits)
                                        .fixed_decimals(2)
                                        .text("饱和"),
                                );
                                ui.add(
                                    egui::Slider::new(&mut adj.hue_deg, -180.0..=180.0)
                                        .clamping(egui::SliderClamping::Edits)
                                        .fixed_decimals(0)
                                        .suffix("°")
                                        .text("色相"),
                                );
                                ui.add(
                                    egui::Slider::new(&mut adj.alpha_scale, 0.0..=2.0)
                                        .clamping(egui::SliderClamping::Edits)
                                        .fixed_decimals(2)
                                        .text("透明"),
                                );
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    toggle_pill(ui, &mut adj.flip_h, "水平翻转");
                                    toggle_pill(ui, &mut adj.flip_v, "垂直翻转");
                                });

                                if adj != orig {
                                    updated_adj = Some(adj);
                                }
                            });
                        }

                        // Active Region Edit Layer Stack (always visible when >=1 region edited)
                        if let Some(layers) = self.editor.region_edits.get(&self.selected_texture) {
                            if !layers.is_empty() {
                                ui.add_space(8.0);
                                card_frame().show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "区域编辑图层 ({})",
                                            layers.len()
                                        ))
                                        .strong()
                                        .size(12.0)
                                        .color(ACCENT_EMERALD),
                                    );
                                    ui.add_space(5.0);
                                    for l in layers {
                                        let is_cur = self
                                            .selected_region
                                            .as_ref()
                                            .is_some_and(|s| s.id == l.region_id);
                                        let mut en = l.enabled;
                                        ui.horizontal(|ui| {
                                            if ui.checkbox(&mut en, "").changed() {
                                                toggle_layer_enabled =
                                                    Some((l.region_id.clone(), en));
                                            }
                                            if ui
                                                .selectable_label(
                                                    is_cur,
                                                    egui::RichText::new(&l.label)
                                                        .size(11.5)
                                                        .color(if is_cur {
                                                            ACCENT
                                                        } else {
                                                            TEXT_PRIMARY
                                                        }),
                                                )
                                                .clicked()
                                            {
                                                select_region_by_id = Some(l.region_id.clone());
                                            }
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if studio_small_button(ui, "×").clicked() {
                                                        remove_region_id =
                                                            Some(l.region_id.clone());
                                                    }
                                                },
                                            );
                                        });
                                    }
                                });
                            }
                        }
                    });
            });

        // ── Left Panel: Texture Selector + Used UV Regions (Auto-Linked to Parts) ──
        egui::SidePanel::left("tex_list")
            .resizable(true)
            .default_width(262.0)
            .min_width(220.0)
            .max_width(380.0)
            .frame(
                egui::Frame::NONE
                    .fill(BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                let list: Vec<(String, u32, u32, &'static str)> = self
                    .loaded
                    .as_ref()
                    .map(|m| {
                        m.textures()
                            .iter()
                            .map(|t| (t.name.clone(), t.width, t.height, t.format_name))
                            .collect()
                    })
                    .unwrap_or_default();

                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("贴图 ({})", list.len()))
                            .strong()
                            .size(13.0),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        if list.len() > 1
                            && icon_btn(ui, StudioIcon::Trash, false, true, "删除当前贴图页")
                                .clicked()
                        {
                            delete_tex_page_idx = Some(self.selected_texture);
                        }
                        if icon_btn(ui, StudioIcon::PagePlus, false, false, "新增独立贴图页")
                            .clicked()
                        {
                            if let Some(p) = rfd::FileDialog::new()
                                .set_title("选择要添加的新贴图页")
                                .add_filter("图片", &["png", "jpg", "jpeg", "webp", "bmp"])
                                .pick_file()
                            {
                                add_tex_page_path = Some(p);
                            }
                        }
                        if icon_btn(
                            ui,
                            StudioIcon::ImagePlus,
                            false,
                            false,
                            "向当前图集插入图片（自动零重叠重排，无需立即绑定网格/部件）",
                        )
                        .clicked()
                        {
                            if let Some(p) = rfd::FileDialog::new()
                                .set_title("选择要插入到当前图集的图片")
                                .add_filter("图片", &["png", "jpg", "jpeg", "webp", "bmp"])
                                .pick_file()
                            {
                                insert_sprite_path = Some(p);
                            }
                        }
                    });
                });
                ui.add_space(6.0);

                let tex_list_max_h = if has_regions || !loose_sprites_cur.is_empty() {
                    118.0
                } else {
                    ui.available_height()
                };
                egui::ScrollArea::vertical()
                    .id_salt("tex_atlas_list")
                    .max_height(tex_list_max_h)
                    .show(ui, |ui| {
                        for (i, (name, w, h, fmt)) in list.iter().enumerate() {
                            let sel = self.selected_texture == i;
                            let resp = egui::Frame::NONE
                                .fill(if sel { ACCENT_FILL } else { BG_CARD })
                                .corner_radius(7.0)
                                .stroke(egui::Stroke::new(
                                    1.0_f32,
                                    if sel { ACCENT } else { BORDER_SUBTLE },
                                ))
                                .inner_margin(egui::Margin::symmetric(9, 6))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(egui::RichText::new(name).strong().size(12.0));
                                    ui.add_space(2.0);
                                    ui.horizontal(|ui| {
                                        ui.monospace(
                                            egui::RichText::new(format!("{}×{}", w, h))
                                                .size(10.0)
                                                .color(TEXT_SECONDARY),
                                        );
                                        mini_tag(ui, fmt, ACCENT_EMERALD);
                                    });
                                })
                                .response
                                .interact(egui::Sense::click());
                            if resp.clicked() {
                                self.selected_texture = i;
                                self.tex_zoom = 1.0;
                                self.tex_pan = egui::Vec2::ZERO;
                                self.selected_region = None;
                                self.selected_loose_sprite = None;
                                self.last_region_click_uv = None;
                            }
                            ui.add_space(4.0);
                        }
                    });

                // Unbound sprites inserted into the current atlas (zero overlap, no forced binding)
                if !loose_sprites_cur.is_empty() {
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "未绑定贴图块 ({})",
                                loose_sprites_cur.len()
                            ))
                            .strong()
                            .size(12.0)
                            .color(ACCENT_AMBER),
                        );
                    });
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical()
                        .id_salt("tex_loose_list")
                        .max_height(110.0)
                        .show(ui, |ui| {
                            for sp in &loose_sprites_cur {
                                let is_sel =
                                    self.selected_loose_sprite.as_deref() == Some(sp.id.as_str());
                                let resp = egui::Frame::NONE
                                    .fill(if is_sel {
                                        ACCENT_FILL
                                    } else {
                                        BG_CARD
                                    })
                                    .corner_radius(7.0)
                                    .stroke(egui::Stroke::new(
                                        1.0_f32,
                                        if is_sel {
                                            ACCENT_AMBER
                                        } else {
                                            BORDER_SUBTLE
                                        },
                                    ))
                                    .inner_margin(egui::Margin::symmetric(8, 5))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                egui::RichText::new("●")
                                                    .size(8.0)
                                                    .color(ACCENT_AMBER),
                                            );
                                            ui.label(
                                                egui::RichText::new(&sp.name)
                                                    .strong()
                                                    .size(11.5)
                                                    .color(TEXT_PRIMARY),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.monospace(
                                                        egui::RichText::new(format!(
                                                            "{}×{}",
                                                            sp.width, sp.height
                                                        ))
                                                        .size(9.5)
                                                        .color(TEXT_MUTED),
                                                    );
                                                },
                                            );
                                        });
                                    })
                                    .response
                                    .interact(egui::Sense::click());
                                if resp.clicked() {
                                    self.selected_loose_sprite = Some(sp.id.clone());
                                    self.selected_region = None;
                                }
                                ui.add_space(3.0);
                            }
                        });
                }

                if has_regions {
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("已用区域 ({})", regions.len()))
                                .strong()
                                .size(12.5),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if small_chip(
                                ui,
                                "按网格",
                                self.tex_region_mode == RegionGroupingMode::ByMesh,
                            )
                            .clicked()
                            {
                                self.tex_region_mode = RegionGroupingMode::ByMesh;
                            }
                            if small_chip(
                                ui,
                                "按部件",
                                self.tex_region_mode == RegionGroupingMode::ByPart,
                            )
                            .clicked()
                            {
                                self.tex_region_mode = RegionGroupingMode::ByPart;
                            }
                        });
                    });
                    ui.add_space(5.0);
                    search_input(ui, &mut self.tex_region_search, "搜索区域 / 部件");
                    ui.add_space(6.0);

                    let q = self.tex_region_search.to_ascii_lowercase();
                    egui::ScrollArea::vertical()
                        .id_salt("tex_region_list")
                        .show(ui, |ui| {
                            for reg in &regions {
                                if !q.is_empty() {
                                    let m1 = reg.label.to_ascii_lowercase().contains(&q);
                                    let m2 = reg.sub_label.to_ascii_lowercase().contains(&q);
                                    let m3 = reg
                                        .part_id
                                        .as_deref()
                                        .is_some_and(|s| s.to_ascii_lowercase().contains(&q));
                                    if !m1 && !m2 && !m3 {
                                        continue;
                                    }
                                }
                                let is_sel = self
                                    .selected_region
                                    .as_ref()
                                    .is_some_and(|s| s.id == reg.id);
                                let is_edited = edited_region_ids.contains(&reg.id);
                                let pw = reg.pixel_bounds[2].saturating_sub(reg.pixel_bounds[0]);
                                let ph = reg.pixel_bounds[3].saturating_sub(reg.pixel_bounds[1]);

                                let resp = egui::Frame::NONE
                                    .fill(if is_sel { ACCENT_FILL } else { BG_CARD })
                                    .corner_radius(7.0)
                                    .stroke(egui::Stroke::new(
                                        1.0_f32,
                                        if is_sel {
                                            ACCENT
                                        } else if is_edited {
                                            ACCENT_EMERALD
                                        } else {
                                            BORDER_SUBTLE
                                        },
                                    ))
                                    .inner_margin(egui::Margin::symmetric(8, 5))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            let dot_col = if is_edited {
                                                ACCENT_EMERALD
                                            } else if is_sel {
                                                ACCENT
                                            } else {
                                                TEXT_MUTED
                                            };
                                            ui.label(
                                                egui::RichText::new("●")
                                                    .size(8.0)
                                                    .color(dot_col),
                                            );
                                            ui.label(
                                                egui::RichText::new(&reg.label)
                                                    .strong()
                                                    .size(11.5)
                                                    .color(if is_sel {
                                                        TEXT_PRIMARY
                                                    } else {
                                                        TEXT_SECONDARY
                                                    }),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.monospace(
                                                        egui::RichText::new(format!(
                                                            "{}×{}",
                                                            pw, ph
                                                        ))
                                                        .size(9.5)
                                                        .color(TEXT_MUTED),
                                                    );
                                                },
                                            );
                                        });
                                        ui.label(
                                            egui::RichText::new(&reg.sub_label)
                                                .size(10.0)
                                                .color(TEXT_MUTED),
                                        );
                                    })
                                    .response
                                    .interact(egui::Sense::click());
                                if resp.double_clicked() {
                                    self.selected_region = Some(reg.clone());
                                    self.selected_loose_sprite = None;
                                    self.pending_focus_region = true;
                                } else if resp.clicked() {
                                    self.selected_region = Some(reg.clone());
                                    self.selected_loose_sprite = None;
                                }
                                ui.add_space(4.0);
                            }
                        });
                }
            });

        // ── Central Panel: Interactive Texture Canvas + UV Overlay + Click-to-Select ──
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let rect = ui.available_rect_before_wrap();
                let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
                draw_viewport_background(
                    ui.painter(),
                    rect,
                    if self.tex_checker {
                        CanvasBg::Checkerboard
                    } else {
                        CanvasBg::SolidDark
                    },
                    [0, 0, 0],
                );

                if resp.dragged() {
                    self.tex_pan += resp.drag_delta();
                }
                if resp.hovered() {
                    let s = ui.input(|i| i.raw_scroll_delta.y);
                    if s.abs() > 0.0 {
                        self.tex_zoom = (self.tex_zoom * (s * 0.0015).exp()).clamp(0.1, 20.0);
                    }
                }
                if resp.double_clicked() {
                    self.tex_zoom = 1.0;
                    self.tex_pan = egui::Vec2::ZERO;
                }

                let tex_cache_key = self.generation.wrapping_mul(1_000_003) ^ self.tex_edit_rev;
                let need_rebuild = match &self.tex_cached_handle {
                    Some((g, idx, ch, _)) => {
                        *g != tex_cache_key
                            || *idx != self.selected_texture
                            || *ch != self.tex_channel
                    }
                    None => true,
                };
                if need_rebuild {
                    if let Some(tex) = self
                        .loaded
                        .as_ref()
                        .and_then(|m| m.textures().get(self.selected_texture))
                    {
                        let filtered = apply_channel_filter(&tex.rgba, self.tex_channel);
                        let color_img = egui::ColorImage::from_rgba_unmultiplied(
                            [tex.width as usize, tex.height as usize],
                            &filtered,
                        );
                        let handle = ctx.load_texture(
                            format!("tex_preview_{}_{}", tex_cache_key, self.selected_texture),
                            color_img,
                            egui::TextureOptions::LINEAR,
                        );
                        self.tex_cached_handle =
                            Some((tex_cache_key, self.selected_texture, self.tex_channel, handle));
                    }
                }

                let mut hovered_region_label: Option<(egui::Pos2, String)> = None;

                if let Some((_, _, _, ref handle)) = self.tex_cached_handle {
                    let sz = handle.size_vec2();
                    let fit = ((rect.width() * 0.90) / sz.x.max(1.0))
                        .min((rect.height() * 0.90) / sz.y.max(1.0));

                    // Auto-focus zoom & pan onto selected region when jumping from a Part or clicking 聚焦
                    if self.pending_focus_region {
                        self.pending_focus_region = false;
                        if let Some(ref sel) = self.selected_region {
                            let uw = (sel.uv_bounds[2] - sel.uv_bounds[0]).max(0.03);
                            let vh = (sel.uv_bounds[3] - sel.uv_bounds[1]).max(0.03);
                            let base_w = sz.x * fit;
                            let base_h = sz.y * fit;
                            let target_zoom = ((rect.width() * 0.62) / (base_w * uw))
                                .min((rect.height() * 0.62) / (base_h * vh))
                                .clamp(1.0, 14.0);
                            let uc = (sel.uv_bounds[0] + sel.uv_bounds[2]) * 0.5;
                            let vc = (sel.uv_bounds[1] + sel.uv_bounds[3]) * 0.5;
                            self.tex_zoom = target_zoom;
                            self.tex_pan = egui::vec2(
                                (0.5 - uc) * base_w * target_zoom,
                                (0.5 - vc) * base_h * target_zoom,
                            );
                        }
                    }

                    let draw_sz = sz * fit * self.tex_zoom;
                    let img_rect =
                        egui::Rect::from_center_size(rect.center() + self.tex_pan, draw_sz);
                    let painter = ui.painter_at(rect);
                    painter.image(
                        handle.id(),
                        img_rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                    painter.rect_stroke(
                        img_rect,
                        0.0,
                        egui::Stroke::new(
                            1.0_f32,
                            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 40),
                        ),
                        egui::StrokeKind::Outside,
                    );

                    // Interactive UV Region + Unbound Sprite Overlay & Click-to-Select Hit Testing
                    if has_regions || !loose_sprites_cur.is_empty() {
                        let uv_to_screen = |uv: [f32; 2]| -> egui::Pos2 {
                            egui::pos2(
                                img_rect.min.x + uv[0] * img_rect.width(),
                                img_rect.min.y + uv[1] * img_rect.height(),
                            )
                        };

                        // Hover hit-test
                        let hovered_idx = if resp.hovered() {
                            ui.input(|i| i.pointer.hover_pos()).and_then(|pos| {
                                if img_rect.contains(pos) {
                                    let u = (pos.x - img_rect.min.x) / img_rect.width().max(1.0);
                                    let v = (pos.y - img_rect.min.y) / img_rect.height().max(1.0);
                                    let hits = hit_test_uv_regions(&regions, u, v);
                                    hits.first().copied().map(|hi| (hi, pos))
                                } else {
                                    None
                                }
                            })
                        } else {
                            None
                        };

                        // Short-click hit-test (check unbound sprites first, then UV regions)
                        if resp.clicked() {
                            if let Some(pos) = resp.interact_pointer_pos() {
                                if img_rect.contains(pos) {
                                    let u = (pos.x - img_rect.min.x) / img_rect.width().max(1.0);
                                    let v = (pos.y - img_rect.min.y) / img_rect.height().max(1.0);
                                    let px = u * cur_tex_dims.0 as f32;
                                    let py = v * cur_tex_dims.1 as f32;
                                    let hit_sp = loose_sprites_cur.iter().find(|sp| {
                                        let r = sp.rect_in_atlas;
                                        px >= r[0] as f32
                                            && px <= r[2] as f32
                                            && py >= r[1] as f32
                                            && py <= r[3] as f32
                                    });
                                    if let Some(sp) = hit_sp {
                                        self.selected_loose_sprite = Some(sp.id.clone());
                                        self.selected_region = None;
                                        self.last_region_click_uv = None;
                                    } else {
                                        let hits = hit_test_uv_regions(&regions, u, v);
                                        if !hits.is_empty() {
                                            let cycle = match self.last_region_click_uv {
                                                Some(([lu, lv], prev_c))
                                                    if (u - lu).abs() < 0.008
                                                        && (v - lv).abs() < 0.008 =>
                                                {
                                                    (prev_c + 1) % hits.len()
                                                }
                                                _ => 0,
                                            };
                                            self.last_region_click_uv = Some(([u, v], cycle));
                                            let chosen = &regions[hits[cycle]];
                                            self.selected_region = Some(chosen.clone());
                                            self.selected_loose_sprite = None;
                                        } else {
                                            self.last_region_click_uv = None;
                                            self.selected_region = None;
                                            self.selected_loose_sprite = None;
                                        }
                                    }
                                }
                            }
                        }

                        if self.tex_show_uv_overlay {
                            // Unbound atlas sprites (amber outlines + labels)
                            for sp in &loose_sprites_cur {
                                let uvr = sp.uv_rect(cur_tex_dims.0, cur_tex_dims.1);
                                let br = egui::Rect::from_min_max(
                                    uv_to_screen([uvr[0], uvr[1]]),
                                    uv_to_screen([uvr[2], uvr[3]]),
                                );
                                let is_sel =
                                    self.selected_loose_sprite.as_deref() == Some(sp.id.as_str());
                                painter.rect_filled(
                                    br,
                                    2.0,
                                    egui::Color32::from_rgba_unmultiplied(
                                        251,
                                        191,
                                        36,
                                        if is_sel { 36 } else { 14 },
                                    ),
                                );
                                painter.rect_stroke(
                                    br,
                                    2.5,
                                    egui::Stroke::new(
                                        if is_sel { 2.0_f32 } else { 1.2_f32 },
                                        ACCENT_AMBER,
                                    ),
                                    egui::StrokeKind::Outside,
                                );
                                let lbl_pos = egui::pos2(
                                    br.min.x,
                                    (br.min.y - 17.0).max(rect.min.y + 52.0),
                                );
                                let galley = painter.layout_no_wrap(
                                    format!("+ {}", sp.name),
                                    egui::FontId::proportional(10.5),
                                    egui::Color32::from_rgb(15, 18, 26),
                                );
                                let tag_r = egui::Rect::from_min_size(
                                    lbl_pos,
                                    galley.size() + egui::vec2(8.0, 3.0),
                                );
                                painter.rect_filled(tag_r, 3.5, ACCENT_AMBER);
                                painter.galley(
                                    tag_r.min + egui::vec2(4.0, 1.5),
                                    galley,
                                    egui::Color32::from_rgb(15, 18, 26),
                                );
                            }

                            // Tight per-piece outlines for all used regions (avoids giant cross-atlas union boxes)
                            for r in &regions {
                                let is_sel = self
                                    .selected_region
                                    .as_ref()
                                    .is_some_and(|s| s.id == r.id);
                                if is_sel {
                                    continue;
                                }
                                let is_ed = edited_region_ids.contains(&r.id);
                                let stroke = if is_ed {
                                    egui::Stroke::new(
                                        1.4_f32,
                                        egui::Color32::from_rgba_unmultiplied(52, 211, 153, 185),
                                    )
                                } else {
                                    egui::Stroke::new(
                                        0.7_f32,
                                        egui::Color32::from_rgba_unmultiplied(148, 163, 188, 38),
                                    )
                                };
                                for sb in &r.sub_uv_bounds {
                                    let br = egui::Rect::from_min_max(
                                        uv_to_screen([sb[0], sb[1]]),
                                        uv_to_screen([sb[2], sb[3]]),
                                    );
                                    painter.rect_stroke(br, 2.0, stroke, egui::StrokeKind::Inside);
                                }
                            }

                            // Hovered region translucent preview
                            if let Some((hidx, hpos)) = hovered_idx {
                                let hr = &regions[hidx];
                                let is_sel = self
                                    .selected_region
                                    .as_ref()
                                    .is_some_and(|s| s.id == hr.id);
                                if !is_sel {
                                    draw_uv_region_mesh(
                                        &painter,
                                        hr,
                                        &uv_to_screen,
                                        egui::Color32::from_rgba_unmultiplied(167, 139, 250, 32),
                                        egui::Color32::from_rgba_unmultiplied(167, 139, 250, 145),
                                    );
                                }
                                hovered_region_label = Some((hpos, hr.label.clone()));
                            }

                            // Selected region bright glowing silhouette + per-piece boxes + label
                            if let Some(ref sel) = self.selected_region {
                                draw_uv_region_mesh(
                                    &painter,
                                    sel,
                                    &uv_to_screen,
                                    egui::Color32::from_rgba_unmultiplied(56, 189, 248, 42),
                                    egui::Color32::from_rgba_unmultiplied(56, 189, 248, 185),
                                );
                                let mut label_anchor: Option<egui::Rect> = None;
                                for sb in &sel.sub_uv_bounds {
                                    let br = egui::Rect::from_min_max(
                                        uv_to_screen([sb[0], sb[1]]),
                                        uv_to_screen([sb[2], sb[3]]),
                                    );
                                    painter.rect_stroke(
                                        br,
                                        3.0,
                                        egui::Stroke::new(1.6_f32, ACCENT),
                                        egui::StrokeKind::Outside,
                                    );
                                    label_anchor = match label_anchor {
                                        None => Some(br),
                                        Some(prev) if br.area() > prev.area() => Some(br),
                                        Some(prev) => Some(prev),
                                    };
                                }
                                if let Some(anchor) = label_anchor {
                                    let lbl_pos = egui::pos2(
                                        anchor.min.x,
                                        (anchor.min.y - 18.0).max(rect.min.y + 52.0),
                                    );
                                    let galley = painter.layout_no_wrap(
                                        sel.label.clone(),
                                        egui::FontId::proportional(11.0),
                                        egui::Color32::from_rgb(9, 16, 26),
                                    );
                                    let tag_r = egui::Rect::from_min_size(
                                        lbl_pos,
                                        galley.size() + egui::vec2(10.0, 4.0),
                                    );
                                    painter.rect_filled(tag_r, 4.0, ACCENT);
                                    painter.galley(
                                        tag_r.min + egui::vec2(5.0, 2.0),
                                        galley,
                                        egui::Color32::from_rgb(9, 16, 26),
                                    );
                                }
                            }
                        }

                        if let Some((hpos, hlbl)) = hovered_region_label {
                            let galley = painter.layout_no_wrap(
                                hlbl,
                                egui::FontId::proportional(11.0),
                                TEXT_PRIMARY,
                            );
                            let tip_r = egui::Rect::from_min_size(
                                hpos + egui::vec2(14.0, 14.0),
                                galley.size() + egui::vec2(12.0, 6.0),
                            );
                            painter.rect_filled(tip_r, 5.0, BG_GLASS);
                            painter.rect_stroke(
                                tip_r,
                                5.0,
                                egui::Stroke::new(1.0_f32, BORDER_STRONG),
                                egui::StrokeKind::Inside,
                            );
                            painter.galley(
                                tip_r.min + egui::vec2(6.0, 3.0),
                                galley,
                                TEXT_PRIMARY,
                            );
                        }
                    }
                }

                // Top HUD
                egui::Area::new(egui::Id::new("tex_top_hud"))
                    .fixed_pos(rect.min + egui::vec2(14.0, 14.0))
                    .show(ctx, |ui| {
                        glass_pill_frame().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                for ch in [
                                    ChannelMode::Rgba,
                                    ChannelMode::Rgb,
                                    ChannelMode::Red,
                                    ChannelMode::Green,
                                    ChannelMode::Blue,
                                    ChannelMode::Alpha,
                                ] {
                                    if small_chip(ui, ch.label(), self.tex_channel == ch).clicked()
                                    {
                                        self.tex_channel = ch;
                                    }
                                }
                                ui.separator();
                                toggle_pill(ui, &mut self.tex_checker, "棋盘");
                                if has_regions || !loose_sprites_cur.is_empty() {
                                    toggle_pill(ui, &mut self.tex_show_uv_overlay, "UV");
                                    if self.selected_region.is_some()
                                        && icon_btn(
                                            ui,
                                            StudioIcon::Crosshair,
                                            false,
                                            false,
                                            "聚焦选中 UV 区域",
                                        )
                                        .clicked()
                                    {
                                        self.pending_focus_region = true;
                                    }
                                    if icon_btn(
                                        ui,
                                        StudioIcon::GridPack,
                                        false,
                                        false,
                                        "自动无重叠重排图集并同步更新全部 UV",
                                    )
                                    .clicked()
                                    {
                                        repack_atlas_req = true;
                                    }
                                }
                                if icon_btn(ui, StudioIcon::FitView, false, false, "适应画布视图")
                                    .clicked()
                                {
                                    self.tex_zoom = 1.0;
                                    self.tex_pan = egui::Vec2::ZERO;
                                }
                                if icon_btn_accent(ui, StudioIcon::Download, "导出当前贴图为 PNG")
                                    .clicked()
                                {
                                    if let Some(tex) = self
                                        .loaded
                                        .as_ref()
                                        .and_then(|m| m.textures().get(self.selected_texture))
                                    {
                                        if let Some(path) = rfd::FileDialog::new()
                                            .set_file_name(format!("{}.png", tex.name))
                                            .add_filter("PNG", &["png"])
                                            .save_file()
                                        {
                                            if let Some(img) = image::RgbaImage::from_raw(
                                                tex.width,
                                                tex.height,
                                                tex.rgba.clone(),
                                            ) {
                                                match img.save(&path) {
                                                    Ok(_) => {
                                                        pending_toast = Some((
                                                            format!("已导出 {}", path.display()),
                                                            false,
                                                        ))
                                                    }
                                                    Err(e) => {
                                                        pending_toast =
                                                            Some((format!("导出失败: {}", e), true))
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            });
                        });
                    });

                // Bottom Telemetry HUD
                if let Some(tex) = self
                    .loaded
                    .as_ref()
                    .and_then(|m| m.textures().get(self.selected_texture))
                {
                    egui::Area::new(egui::Id::new("tex_bottom_hud"))
                        .fixed_pos(egui::pos2(rect.min.x + 14.0, rect.max.y - 40.0))
                        .show(ctx, |ui| {
                            glass_pill_frame().show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.monospace(
                                        egui::RichText::new(format!("{}×{}", tex.width, tex.height))
                                            .size(11.0)
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.label(egui::RichText::new("·").color(TEXT_MUTED));
                                    ui.label(
                                        egui::RichText::new(tex.format_name)
                                            .size(11.0)
                                            .color(ACCENT_EMERALD),
                                    );
                                    ui.label(egui::RichText::new("·").color(TEXT_MUTED));
                                    ui.monospace(
                                        egui::RichText::new(format!("{:.0}%", self.tex_zoom * 100.0))
                                            .size(11.0)
                                            .color(TEXT_SECONDARY),
                                    );
                                    if let Some(ref sel) = self.selected_region {
                                        ui.label(egui::RichText::new("·").color(TEXT_MUTED));
                                        ui.label(
                                            egui::RichText::new(format!("区域: {}", sel.label))
                                                .size(11.0)
                                                .color(ACCENT),
                                        );
                                    }
                                });
                            });
                        });
                }
            });

        // ── Execute Deferred Edits & Linkage Actions ──
        if let Some(p) = insert_sprite_path {
            if let Some(ref mut loaded) = self.loaded {
                match self
                    .editor
                    .add_sprite_to_existing_atlas(loaded, self.selected_texture, &p)
                {
                    Ok((sp, nw, nh)) => {
                        self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                        self.tex_regions_cache = None;
                        self.selected_region = None;
                        self.selected_loose_sprite = Some(sp.id.clone());
                        pending_toast = Some((
                            format!(
                                "已插入 [{}] 并无重叠重排图集 ({}×{})",
                                sp.name, nw, nh
                            ),
                            false,
                        ));
                    }
                    Err(e) => pending_toast = Some((format!("插入图集失败: {}", e), true)),
                }
            }
        }
        if let Some(p) = add_tex_page_path {
            if let Some(ref mut loaded) = self.loaded {
                match self.editor.add_new_texture_page(loaded, &p) {
                    Ok((new_idx, w, h)) => {
                        self.selected_texture = new_idx;
                        self.selected_region = None;
                        self.selected_loose_sprite = None;
                        self.tex_regions_cache = None;
                        self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                        pending_toast =
                            Some((format!("已新增贴图页 #{} ({}×{})", new_idx, w, h), false));
                    }
                    Err(e) => pending_toast = Some((format!("新增贴图失败: {}", e), true)),
                }
            }
        }
        if let Some(del_idx) = delete_tex_page_idx {
            if let Some(ref mut loaded) = self.loaded {
                match self.editor.delete_texture_page(loaded, del_idx) {
                    Ok(nm) => {
                        let new_len = loaded.textures().len().max(1);
                        self.selected_texture = self.selected_texture.min(new_len - 1);
                        self.selected_region = None;
                        self.selected_loose_sprite = None;
                        self.tex_regions_cache = None;
                        self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                        pending_toast = Some((format!("已删除贴图页 {}", nm), false));
                    }
                    Err(e) => pending_toast = Some((format!("删除贴图失败: {}", e), true)),
                }
            }
        }
        if repack_atlas_req {
            if let Some(ref mut loaded) = self.loaded {
                match self
                    .editor
                    .repack_atlas_now(loaded, self.selected_texture, true)
                {
                    Ok((nw, nh, cnt)) => {
                        self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                        self.tex_regions_cache = None;
                        self.selected_region = None;
                        pending_toast = Some((
                            format!("已完成无重叠重排（{} 区块 → {}×{}）", cnt, nw, nh),
                            false,
                        ));
                    }
                    Err(e) => pending_toast = Some((format!("重排失败: {}", e), true)),
                }
            }
        }
        if let Some(sid) = remove_loose_sprite_id {
            if let Some(ref mut loaded) = self.loaded {
                match self.editor.remove_loose_sprite_from_atlas(
                    loaded,
                    self.selected_texture,
                    &sid,
                ) {
                    Ok((nw, nh)) => {
                        self.selected_loose_sprite = None;
                        self.tex_regions_cache = None;
                        self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                        pending_toast =
                            Some((format!("已删除贴图块并重排为 {}×{}", nw, nh), false));
                    }
                    Err(e) => pending_toast = Some((format!("删除贴图块失败: {}", e), true)),
                }
            }
        }
        if let Some(sid) = create_mesh_from_sprite {
            if let Some(sp) = loose_sprites_cur.iter().find(|s| s.id == sid).cloned() {
                let target_spec = self.loaded.as_ref().and_then(|loaded| {
                    let l2d = loaded.live2d.as_ref()?;
                    let slot = mod_tex_idx_to_l2d_slot(loaded, self.selected_texture).unwrap_or(0);
                    let uvr = sp.uv_rect(cur_tex_dims.0, cur_tex_dims.1);
                    let b = l2d.model_bounds;
                    let cx = (b[0] + b[2]) * 0.5;
                    let cy = (b[1] + b[3]) * 0.5;
                    let base_h = (b[3] - b[1]).max(0.5) * 0.25;
                    let aspect = sp.width as f32 / sp.height.max(1) as f32;
                    let hw = base_h * aspect * 0.5;
                    let hh = base_h * 0.5;
                    Some(NewArtMeshSpec {
                        id: format!("ArtMesh_{}", sp.name),
                        parent_part_idx: None,
                        parent_deformer_idx: None,
                        texture_index: slot as i32,
                        world_rect: [cx - hw, cy - hh, cx + hw, cy + hh],
                        uv_rect: uvr,
                        draw_order: 600.0,
                        opacity: 1.0,
                        blend_flags: 0,
                    })
                });
                if let (Some(ref mut loaded), Some(spec)) = (&mut self.loaded, target_spec) {
                    let mid = spec.id.clone();
                    match self.editor.add_live2d_mesh(loaded, spec) {
                        Ok(_) => {
                            self.tex_regions_cache = None;
                            self.active_tab = MainTab::Live2d;
                            self.l2d_inspector_tab = Live2dInspectorTab::Meshes;
                            pending_toast = Some((format!("已由贴图块创建网格 {}", mid), false));
                        }
                        Err(e) => pending_toast = Some((format!("创建网格失败: {}", e), true)),
                    }
                }
            }
        }
        if clear_selected_region {
            self.selected_region = None;
        }
        if let Some(rid) = select_region_by_id {
            if let Some(found) = regions.iter().find(|r| r.id == rid) {
                self.selected_region = Some(found.clone());
                self.pending_focus_region = true;
            } else if let Some(layer) = self
                .editor
                .get_region_layer(self.selected_texture, &rid)
                .cloned()
            {
                // Layer might have been created in the alternate grouping mode (Part vs Mesh)
                if let Some(pidx) = layer.linked_part_idx {
                    if let Some(ref loaded) = self.loaded {
                        if let Some(reg) =
                            extract_region_for_live2d_part(loaded, self.selected_texture, pidx)
                        {
                            self.selected_region = Some(reg);
                            self.pending_focus_region = true;
                        }
                    }
                }
            }
        }
        if let Some(pidx) = expand_to_part_req {
            if let Some(ref loaded) = self.loaded {
                if let Some(reg) =
                    extract_region_for_live2d_part(loaded, self.selected_texture, pidx)
                {
                    let lbl = reg.label.clone();
                    self.tex_region_mode = RegionGroupingMode::ByPart;
                    self.selected_region = Some(reg);
                    self.pending_focus_region = true;
                    pending_toast = Some((format!("已扩展至整个部件 · {}", lbl), false));
                }
            }
        }
        if let Some((pidx, solo)) = jump_to_part_req {
            self.jump_to_live2d_part(pidx, solo);
        }
        if let Some((reg, pad_px, out_p)) = export_region_req {
            if let Some(ref loaded) = self.loaded {
                if let Some((tw, th, rgba)) =
                    self.editor.base_texture_rgba(loaded, self.selected_texture)
                {
                    match export_region_png(tw, th, rgba, &reg, pad_px, true, &out_p) {
                        Ok((cw, ch)) => {
                            pending_toast = Some((
                                format!("已导出区域 PNG ({}×{}) → {}", cw, ch, out_p.display()),
                                false,
                            ));
                        }
                        Err(e) => pending_toast = Some((format!("导出区域失败: {}", e), true)),
                    }
                }
            }
        }
        if let Some((reg, img_p)) = replace_region_path {
            if let Some(ref mut loaded) = self.loaded {
                match self
                    .editor
                    .replace_region_from_file(loaded, self.selected_texture, &reg, &img_p)
                {
                    Ok((rw, rh, fit)) => {
                        self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                        let mode_str = if fit { "区域适配贴入" } else { "同尺寸图集局部替换" };
                        pending_toast = Some((
                            format!("已替换区域 [{}] ({}×{} · {})", reg.label, rw, rh, mode_str),
                            false,
                        ));
                    }
                    Err(e) => pending_toast = Some((format!("替换区域失败: {}", e), true)),
                }
            }
        }
        if let Some(layer) = updated_region_layer {
            if let Some(ref mut loaded) = self.loaded {
                if let Err(e) =
                    self.editor
                        .upsert_region_layer(loaded, self.selected_texture, layer)
                {
                    pending_toast = Some((format!("区域调色失败: {}", e), true));
                } else {
                    self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                }
            }
        }
        if let Some((rid, en)) = toggle_layer_enabled {
            if let Some(mut layer) = self
                .editor
                .get_region_layer(self.selected_texture, &rid)
                .cloned()
            {
                layer.enabled = en;
                if let Some(ref mut loaded) = self.loaded {
                    if self
                        .editor
                        .upsert_region_layer(loaded, self.selected_texture, layer)
                        .is_ok()
                    {
                        self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                    }
                }
            }
        }
        if let Some(rid) = remove_region_id {
            if let Some(ref mut loaded) = self.loaded {
                match self
                    .editor
                    .remove_region_layer(loaded, self.selected_texture, &rid)
                {
                    Ok(true) => {
                        self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                        pending_toast = Some(("已还原该区域编辑".to_string(), false));
                    }
                    Ok(false) => {}
                    Err(e) => pending_toast = Some((format!("还原失败: {}", e), true)),
                }
            }
        }
        if let Some(p) = replace_img_path {
            if let Some(ref mut loaded) = self.loaded {
                match self
                    .editor
                    .replace_texture_from_file(loaded, self.selected_texture, &p)
                {
                    Ok((w, h)) => {
                        self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                        pending_toast = Some((format!("已替换贴图 ({}×{})", w, h), false));
                    }
                    Err(e) => pending_toast = Some((format!("替换失败: {}", e), true)),
                }
            }
        }
        if revert_tex {
            if let Some(ref mut loaded) = self.loaded {
                match self.editor.revert_texture(loaded, self.selected_texture) {
                    Ok(true) => {
                        self.tex_regions_cache = None;
                        self.selected_region = None;
                        self.selected_loose_sprite = None;
                        self.l2d_picked_part = None;
                        self.editing_part_idx = None;
                        self.editing_mesh_idx = None;
                        self.mesh_uploaded_key = 0;
                        self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                        pending_toast =
                            Some(("已彻底还原原图、区域修改及关联网格 UV".to_string(), false));
                    }
                    Ok(false) => {
                        pending_toast = Some(("当前贴图未修改".to_string(), false));
                    }
                    Err(e) => pending_toast = Some((format!("还原失败: {}", e), true)),
                }
            }
        }
        if let Some(adj) = updated_adj {
            if let Some(ref mut loaded) = self.loaded {
                if let Err(e) = self
                    .editor
                    .set_texture_adjustments(loaded, self.selected_texture, adj)
                {
                    pending_toast = Some((format!("调色失败: {}", e), true));
                } else {
                    self.tex_edit_rev = self.tex_edit_rev.wrapping_add(1);
                }
            }
        }
        if let Some((msg, err)) = pending_toast {
            self.set_status(msg, err);
        }
    }

    fn draw_assets_view(&mut self, ctx: &egui::Context) {
        if self.loaded.as_ref().and_then(|m| m.unity.as_ref()).is_none() {
            return;
        }
        let mut pending_status: Option<(String, bool)> = None;
        let mut apply_asset_json: Option<(usize, String)> = None;
        let mut reset_asset_json = false;

        egui::SidePanel::right("asset_json_inspector")
            .resizable(true)
            .default_width(430.0)
            .min_width(290.0)
            .frame(
                egui::Frame::NONE
                    .fill(BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                let unity = self.loaded.as_ref().and_then(|m| m.unity.as_ref()).unwrap();

                if let Some(sel_idx) = self.selected_asset_idx {
                    if let Some(entry) = unity.assets.get(sel_idx).cloned() {
                        card_frame().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                mini_tag(
                                    ui,
                                    &entry.class_name,
                                    class_badge_color(&entry.class_name),
                                );
                                ui.label(
                                    egui::RichText::new(&entry.name)
                                        .strong()
                                        .size(13.0)
                                        .color(TEXT_PRIMARY),
                                );
                            });
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.monospace(
                                    egui::RichText::new(format!(
                                        "{} · {}",
                                        entry.path_id,
                                        format_bytes(entry.byte_size)
                                    ))
                                    .size(11.0)
                                    .color(TEXT_MUTED),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if accent_button(ui, "应用修改").clicked() {
                                            if let Some((_, idx, ref json)) = self.cached_asset_json
                                            {
                                                apply_asset_json = Some((idx, json.clone()));
                                            }
                                        }
                                        if studio_small_button(ui, "还原").clicked() {
                                            reset_asset_json = true;
                                        }
                                        if studio_small_button(ui, "导出原始").clicked() {
                                            if let Some(raw) = unity.read_asset_raw_bytes(&entry) {
                                                if let Some(p) = rfd::FileDialog::new()
                                                    .set_file_name(format!(
                                                        "{}_{}.bin",
                                                        entry.name, entry.path_id
                                                    ))
                                                    .save_file()
                                                {
                                                    match std::fs::write(&p, raw) {
                                                        Ok(_) => {
                                                            pending_status = Some((
                                                                format!("已导出 {}", p.display()),
                                                                false,
                                                            ))
                                                        }
                                                        Err(e) => {
                                                            pending_status = Some((
                                                                format!("导出失败: {}", e),
                                                                true,
                                                            ))
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        if studio_small_button(ui, "复制").clicked() {
                                            if let Some((_, _, ref json)) = self.cached_asset_json {
                                                ctx.copy_text(json.clone());
                                                pending_status =
                                                    Some(("已复制 JSON".to_string(), false));
                                            }
                                        }
                                    },
                                );
                            });
                        });

                        ui.add_space(8.0);
                        let need_parse = reset_asset_json
                            || match &self.cached_asset_json {
                                Some((g, i, _)) => *g != self.generation || *i != sel_idx,
                                None => true,
                            };
                        if need_parse {
                            let json = if !reset_asset_json {
                                self.editor
                                    .edited_asset_jsons
                                    .get(&(entry.sf_index, entry.path_id))
                                    .cloned()
                                    .unwrap_or_else(|| unity.read_asset_json(&entry))
                            } else {
                                unity.read_asset_json(&entry)
                            };
                            self.cached_asset_json = Some((self.generation, sel_idx, json));
                        }

                        if let Some((_, _, ref mut json)) = self.cached_asset_json {
                            egui::Frame::NONE
                                .fill(BG_DEEP)
                                .corner_radius(8.0)
                                .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                                .inner_margin(8.0)
                                .show(ui, |ui| {
                                    egui::ScrollArea::both().id_salt("json_scroll").show(ui, |ui| {
                                        ui.add(
                                            egui::TextEdit::multiline(json)
                                                .font(egui::TextStyle::Monospace)
                                                .frame(false)
                                                .desired_width(f32::INFINITY),
                                        );
                                    });
                                });
                        }
                    }
                } else {
                    if let Some(ref hdr) = unity.bundle_header {
                        card_frame().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(egui::RichText::new("UnityFS").strong().color(ACCENT));
                            ui.add_space(6.0);
                            egui::Grid::new("bundle_hdr_grid").num_columns(2).show(ui, |ui| {
                                ui.label(egui::RichText::new("格式").color(TEXT_MUTED));
                                ui.monospace(format!("{} v{}", hdr.signature, hdr.format_version));
                                ui.end_row();
                                ui.label(egui::RichText::new("Unity").color(TEXT_MUTED));
                                ui.monospace(format!(
                                    "{} / {}",
                                    hdr.unity_version, hdr.unity_revision
                                ));
                                ui.end_row();
                                ui.label(egui::RichText::new("大小").color(TEXT_MUTED));
                                ui.label(format_bytes(hdr.total_size as usize));
                                ui.end_row();
                                ui.label(egui::RichText::new("Flags").color(TEXT_MUTED));
                                ui.monospace(format!("0x{:X}", hdr.flags));
                                ui.end_row();
                                ui.label(egui::RichText::new("节点").color(TEXT_MUTED));
                                ui.label(format!(
                                    "{} SF · {} resS",
                                    unity.serialized_files.len(),
                                    unity.resources.len()
                                ));
                                ui.end_row();
                            });
                        });
                    }
                    if !unity.container_paths.is_empty() {
                        ui.add_space(8.0);
                        card_frame().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(egui::RichText::new("Container").strong());
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                                for (p, pid) in unity.container_paths.iter().take(50) {
                                    ui.monospace(
                                        egui::RichText::new(format!("{} → {}", p, pid))
                                            .size(11.0)
                                            .color(TEXT_SECONDARY),
                                    );
                                }
                            });
                        });
                    }
                }
            });

        if reset_asset_json {
            if let (Some(ref loaded), Some(sel_idx)) = (&self.loaded, self.selected_asset_idx) {
                if self.editor.revert_asset_json_edit(loaded, sel_idx) {
                    pending_status = Some(("已还原对象数据".to_string(), false));
                }
            }
        }
        if let Some((idx, edited)) = apply_asset_json {
            if let Some(ref loaded) = self.loaded {
                match self.editor.apply_asset_json_edit(loaded, idx, &edited) {
                    Ok(msg) => pending_status = Some((msg, false)),
                    Err(e) => pending_status = Some((format!("应用失败: {}", e), true)),
                }
            }
        }
        if let Some((msg, is_err)) = pending_status {
            self.set_status(msg, is_err);
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(BG_DEEP)
                    .inner_margin(egui::Margin::symmetric(14, 10)),
            )
            .show(ctx, |ui| {
                let unity = self.loaded.as_ref().and_then(|m| m.unity.as_ref()).unwrap();

                ui.horizontal_wrapped(|ui| {
                    egui::ComboBox::from_id_salt("class_filter_cb")
                        .selected_text(&self.asset_class_filter)
                        .width(155.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.asset_class_filter,
                                "全部".to_string(),
                                format!("全部 ({})", unity.assets.len()),
                            );
                            for (cname, cnt) in &unity.class_counts {
                                ui.selectable_value(
                                    &mut self.asset_class_filter,
                                    cname.clone(),
                                    format!("{} ({})", cname, cnt),
                                );
                            }
                        });
                    ui.add(
                        egui::TextEdit::singleline(&mut self.asset_search)
                            .hint_text("搜索名称 / PathID")
                            .desired_width(220.0),
                    );
                });
                ui.add_space(8.0);

                let q = self.asset_search.to_ascii_lowercase();
                let cf = self.asset_class_filter.as_str();
                let filtered: Vec<usize> = unity
                    .assets
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| {
                        if cf != "全部" && !a.class_name.starts_with(cf) {
                            return false;
                        }
                        if !q.is_empty() {
                            let nm = a.name.to_ascii_lowercase().contains(&q);
                            let cm = a.class_name.to_ascii_lowercase().contains(&q);
                            let pm = a.path_id.to_string().contains(&q);
                            return nm || cm || pm;
                        }
                        true
                    })
                    .map(|(i, _)| i)
                    .collect();

                let row_h = 26.0;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, row_h, filtered.len(), |ui, range| {
                        for row_idx in range {
                            let asset_idx = filtered[row_idx];
                            let a = &unity.assets[asset_idx];
                            let selected = self.selected_asset_idx == Some(asset_idx);
                            let bg = if selected {
                                ACCENT_FILL
                            } else if row_idx % 2 == 0 {
                                BG_CARD_ALT
                            } else {
                                BG_DEEP
                            };
                            let resp = egui::Frame::NONE
                                .fill(bg)
                                .corner_radius(5.0)
                                .inner_margin(egui::Margin::symmetric(8, 3))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let col = class_badge_color(&a.class_name);
                                        ui.label(
                                            egui::RichText::new(format!("[{}]", a.class_name))
                                                .size(11.0)
                                                .color(col),
                                        );
                                        ui.label(
                                            egui::RichText::new(&a.name).size(12.0).color(
                                                if selected {
                                                    TEXT_PRIMARY
                                                } else {
                                                    TEXT_SECONDARY
                                                },
                                            ),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.monospace(
                                                    egui::RichText::new(format_bytes(a.byte_size))
                                                        .size(10.5)
                                                        .color(TEXT_MUTED),
                                                );
                                            },
                                        );
                                    });
                                })
                                .response
                                .interact(egui::Sense::click());
                            if resp.clicked() {
                                self.selected_asset_idx = Some(asset_idx);
                            }
                        }
                    });
            });
    }

    fn draw_hierarchy_view(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(BG_DEEP)
                    .inner_margin(egui::Margin::symmetric(16, 12)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("层级").strong().size(14.5));
                    ui.add_space(8.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.hierarchy_search)
                            .hint_text("搜索节点")
                            .desired_width(220.0),
                    );
                });
                ui.add_space(8.0);

                let roots: Vec<HierarchyNode> = self
                    .loaded
                    .as_ref()
                    .and_then(|m| m.unity.as_ref())
                    .map(|u| u.hierarchy.clone())
                    .unwrap_or_default();
                let q = self.hierarchy_search.to_ascii_lowercase();

                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        for root in &roots {
                            render_hierarchy_node(ui, root, &q, 0);
                        }
                    });
                });
            });
    }

    fn draw_text_assets_view(&mut self, ctx: &egui::Context) {
        let mut pending_toast: Option<(String, bool)> = None;
        let mut apply_text_content: Option<(usize, String)> = None;
        let mut reload_text_buf = false;
        let texts: Vec<(String, usize, String)> = self
            .loaded
            .as_ref()
            .and_then(|m| m.unity.as_ref())
            .map(|u| {
                u.text_assets
                    .iter()
                    .map(|t| (t.name.clone(), t.raw_bytes.len(), t.text.clone()))
                    .collect()
            })
            .unwrap_or_default();

        egui::SidePanel::left("text_asset_list")
            .default_width(240.0)
            .frame(
                egui::Frame::NONE
                    .fill(BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(format!("文本 ({})", texts.len()))
                        .strong()
                        .size(13.5),
                );
                ui.add_space(8.0);
                for (i, (name, sz, _)) in texts.iter().enumerate() {
                    let sel = self.selected_text_idx == i;
                    let resp = egui::Frame::NONE
                        .fill(if sel { ACCENT_FILL } else { BG_CARD })
                        .corner_radius(7.0)
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            if sel { ACCENT } else { BORDER_SUBTLE },
                        ))
                        .inner_margin(egui::Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(egui::RichText::new(name).strong().size(12.5));
                            ui.monospace(
                                egui::RichText::new(format_bytes(*sz))
                                    .size(10.5)
                                    .color(TEXT_MUTED),
                            );
                        })
                        .response
                        .interact(egui::Sense::click());
                    if resp.clicked() {
                        self.selected_text_idx = i;
                    }
                    ui.add_space(4.0);
                }
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(BG_DEEP)
                    .inner_margin(egui::Margin::symmetric(16, 12)),
            )
            .show(ctx, |ui| {
                if let Some((name, sz, text)) = texts.get(self.selected_text_idx) {
                    let need_load = match &self.text_editor_buf {
                        Some((g, i, _)) => *g != self.generation || *i != self.selected_text_idx,
                        None => true,
                    };
                    if need_load {
                        self.text_editor_buf =
                            Some((self.generation, self.selected_text_idx, text.clone()));
                    }

                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(name).strong().size(14.5));
                        mini_tag(ui, &format_bytes(*sz), ACCENT);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if accent_button(ui, "应用修改").clicked() {
                                if let Some((_, idx, ref buf)) = self.text_editor_buf {
                                    apply_text_content = Some((idx, buf.clone()));
                                }
                            }
                            if studio_button(ui, "还原").clicked() {
                                reload_text_buf = true;
                            }
                            if studio_button(ui, "导出").clicked() {
                                if let Some(p) = rfd::FileDialog::new()
                                    .set_file_name(format!("{}.txt", name))
                                    .save_file()
                                {
                                    let content = self
                                        .text_editor_buf
                                        .as_ref()
                                        .map(|(_, _, b)| b.as_str())
                                        .unwrap_or(text.as_str());
                                    match std::fs::write(&p, content) {
                                        Ok(_) => {
                                            pending_toast =
                                                Some((format!("已导出 {}", p.display()), false))
                                        }
                                        Err(e) => {
                                            pending_toast =
                                                Some((format!("导出失败: {}", e), true))
                                        }
                                    }
                                }
                            }
                            if studio_button(ui, "复制").clicked() {
                                if let Some((_, _, ref buf)) = self.text_editor_buf {
                                    ctx.copy_text(buf.clone());
                                    pending_toast = Some(("已复制".to_string(), false));
                                }
                            }
                        });
                    });
                    ui.add_space(8.0);
                    if let Some((_, _, ref mut buf)) = self.text_editor_buf {
                        egui::Frame::NONE
                            .fill(BG_PANEL)
                            .corner_radius(8.0)
                            .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                            .inner_margin(10.0)
                            .show(ui, |ui| {
                                egui::ScrollArea::both().show(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::multiline(buf)
                                            .font(egui::TextStyle::Monospace)
                                            .frame(false)
                                            .desired_width(f32::INFINITY),
                                    );
                                });
                            });
                    }
                }
            });

        if reload_text_buf {
            if let Some(ref mut loaded) = self.loaded {
                if self.editor.revert_text_edit(loaded, self.selected_text_idx) {
                    pending_toast = Some(("已还原原始文本".to_string(), false));
                }
            }
            self.text_editor_buf = None;
        }
        if let Some((idx, new_txt)) = apply_text_content {
            if let Some(ref mut loaded) = self.loaded {
                match self.editor.apply_text_edit(loaded, idx, new_txt) {
                    Ok(_) => pending_toast = Some(("已应用文本修改（物理配置已热重载）".to_string(), false)),
                    Err(e) => pending_toast = Some((format!("应用失败: {}", e), true)),
                }
            }
        }
        if let Some((msg, err)) = pending_toast {
            self.set_status(msg, err);
        }
    }

    fn draw_save_modal(&mut self, ctx: &egui::Context) {
        if !self.show_save_modal {
            return;
        }
        let Some(kind) = self.loaded.as_ref().map(|m| m.kind) else {
            self.show_save_modal = false;
            return;
        };
        let default_name = self
            .loaded
            .as_ref()
            .map(|m| format!("{}_edited", m.display_name))
            .unwrap_or_else(|| "edited_mod".to_string());

        let mut open = self.show_save_modal;
        let mut do_save = false;
        let mut do_reset = false;

        egui::Window::new("保存为新 Mod")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .fixed_size([440.0, 320.0])
            .frame(
                egui::Frame::NONE
                    .fill(BG_PANEL)
                    .corner_radius(14.0)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_STRONG))
                    .inner_margin(18.0),
            )
            .show(ctx, |ui| {
                let is_unity = matches!(
                    kind,
                    ModKind::UnityLive2d
                        | ModKind::UnityMesh3d
                        | ModKind::UnityTexture2d
                        | ModKind::UnityAssetBundle
                );

                // Pending live Live2D manual overrides (automatically baked into .moc3 on save!)
                let pending_l2d = self
                    .loaded
                    .as_ref()
                    .and_then(|m| m.live2d.as_ref())
                    .map(|l| l.manual_param_overrides.len() + l.manual_part_opacities.len())
                    .unwrap_or(0);

                ui.horizontal(|ui| {
                    pill_badge(ui, mod_kind_short(kind), mod_kind_color(kind));
                    ui.label(
                        egui::RichText::new(format!(
                            "待保存改动: {} 项",
                            self.editor.edit_count() + pending_l2d
                        ))
                        .strong()
                        .color(TEXT_PRIMARY),
                    );
                });
                ui.add_space(8.0);

                if is_unity {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("压缩格式").color(TEXT_SECONDARY));
                        if small_chip(
                            ui,
                            BundleCompression::Lz4.label(),
                            self.save_compression == BundleCompression::Lz4,
                        )
                        .clicked()
                        {
                            self.save_compression = BundleCompression::Lz4;
                        }
                        if small_chip(
                            ui,
                            BundleCompression::None.label(),
                            self.save_compression == BundleCompression::None,
                        )
                        .clicked()
                        {
                            self.save_compression = BundleCompression::None;
                        }
                    });
                    ui.add_space(6.0);
                }

                if pending_l2d > 0 {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "含 {} 项 Live2D 部件隐藏/参数调节（保存时自动烘焙进新 Mod）",
                                pending_l2d
                            ))
                            .size(11.0)
                            .color(ACCENT_EMERALD),
                        );
                    });
                    ui.add_space(6.0);
                }

                // Change list card
                egui::Frame::NONE
                    .fill(BG_DEEP)
                    .corner_radius(8.0)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(10.0)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_min_height(135.0);
                        egui::ScrollArea::vertical().max_height(145.0).show(ui, |ui| {
                            if self.editor.change_log.is_empty() {
                                ui.label(
                                    egui::RichText::new("暂无改动（仍可直接重打包另存为新文件）")
                                        .size(12.0)
                                        .color(TEXT_MUTED),
                                );
                            } else {
                                for line in &self.editor.change_log {
                                    ui.label(
                                        egui::RichText::new(format!("• {}", line))
                                            .size(12.0)
                                            .color(TEXT_SECONDARY),
                                    );
                                }
                            }
                        });
                    });

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if (self.editor.has_edits() || pending_l2d > 0)
                        && studio_button(ui, "清空改动").clicked()
                    {
                        do_reset = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if accent_button_sized(ui, "选择路径并保存", [144.0, 32.0]).clicked() {
                            do_save = true;
                        }
                    });
                });
            });

        self.show_save_modal = open;

        if do_reset {
            if let Some(path) = self.loaded.as_ref().map(|m| m.source_path.clone()) {
                self.open_path(&path);
            }
        }
        if do_save {
            let target: Option<PathBuf> = match kind {
                ModKind::StandaloneLive2d => rfd::FileDialog::new()
                    .set_title("选择新 Live2D Mod 导出目录")
                    .pick_folder(),
                ModKind::StandaloneImage => rfd::FileDialog::new()
                    .set_title("另存为图片")
                    .set_file_name(format!("{}.png", default_name))
                    .add_filter("PNG", &["png"])
                    .save_file(),
                _ => rfd::FileDialog::new()
                    .set_title("保存为新 UnityFS Mod 文件")
                    .set_file_name(&default_name)
                    .save_file(),
            };
            if let Some(out_p) = target {
                if let Some(ref loaded) = self.loaded {
                    match self
                        .editor
                        .save_as_new_mod(loaded, &out_p, self.save_compression)
                    {
                        Ok(msg) => {
                            self.show_save_modal = false;
                            self.set_status(msg, false);
                        }
                        Err(e) => {
                            self.set_status(format!("保存失败: {}", e), true);
                        }
                    }
                }
            }
        }
    }
    fn draw_mcp_modal(&mut self, ctx: &egui::Context) {
        if !self.show_mcp_modal {
            return;
        }
        let mut open = self.show_mcp_modal;
        let mut pending_toast: Option<(String, bool)> = None;
        let mut do_hide = false;
        let mut do_quit = false;

        let exe_path = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "mod-previewer.exe".to_string());
        let mcp_on = self.host.is_mcp_enabled();
        let actual_port = self.host.actual_port();
        let preview_port = self
            .mcp_port_buf
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|&p| p >= 1024)
            .unwrap_or_else(|| self.host.configured_mcp_port());
        let mcp_url = self
            .host
            .mcp_url()
            .unwrap_or_else(|| format!("http://127.0.0.1:{}/mcp", preview_port));

        egui::Window::new("MCP 服务控制")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .fixed_size([460.0, 310.0])
            .frame(
                egui::Frame::NONE
                    .fill(BG_PANEL)
                    .corner_radius(14.0)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_STRONG))
                    .inner_margin(18.0),
            )
            .show(ctx, |ui| {
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(if mcp_on { "●" } else { "○" })
                                .color(if mcp_on { ACCENT_EMERALD } else { TEXT_MUTED }),
                        );
                        ui.label(
                            egui::RichText::new(if mcp_on {
                                format!("MCP 服务运行中 (127.0.0.1:{})", actual_port)
                            } else {
                                "MCP 服务未开启".to_string()
                            })
                            .strong()
                            .size(13.0)
                            .color(if mcp_on { ACCENT_EMERALD } else { TEXT_PRIMARY }),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if mcp_on {
                                let stop_btn = egui::Button::new(
                                    egui::RichText::new("停止 MCP")
                                        .size(12.0)
                                        .color(ACCENT_ROSE),
                                )
                                .fill(egui::Color32::from_rgb(48, 22, 30))
                                .stroke(egui::Stroke::new(
                                    1.0_f32,
                                    ACCENT_ROSE.linear_multiply(0.7),
                                ))
                                .corner_radius(6.0);
                                if ui.add(stop_btn).clicked() {
                                    match self.host.disable_mcp() {
                                        Ok(_) => {
                                            pending_toast =
                                                Some(("已停止本地 MCP 服务".to_string(), false))
                                        }
                                        Err(e) => {
                                            pending_toast =
                                                Some((format!("停止失败: {}", e), true))
                                        }
                                    }
                                }
                            } else if accent_button(ui, "开启 MCP 服务").clicked() {
                                match self.mcp_port_buf.trim().parse::<u16>() {
                                    Ok(p) if p >= 1024 => match self.host.enable_mcp(p) {
                                        Ok(bound) => {
                                            self.mcp_port_buf = bound.to_string();
                                            pending_toast = Some((
                                                format!("MCP 服务已启动: 127.0.0.1:{}", bound),
                                                false,
                                            ));
                                        }
                                        Err(e) => {
                                            pending_toast =
                                                Some((format!("启动失败: {}", e), true))
                                        }
                                    },
                                    _ => {
                                        pending_toast = Some((
                                            "请输入 1024–65535 之间的端口号".to_string(),
                                            true,
                                        ));
                                    }
                                }
                            }
                        });
                    });

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("监听端口").size(12.0).color(TEXT_SECONDARY));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.mcp_port_buf)
                                .desired_width(76.0),
                        );
                        if mcp_on && studio_small_button(ui, "应用新端口").clicked() {
                            match self.mcp_port_buf.trim().parse::<u16>() {
                                Ok(p) if p >= 1024 => match self.host.enable_mcp(p) {
                                    Ok(bound) => {
                                        self.mcp_port_buf = bound.to_string();
                                        pending_toast = Some((
                                            format!("MCP 已切换监听 127.0.0.1:{}", bound),
                                            false,
                                        ));
                                    }
                                    Err(e) => {
                                        pending_toast =
                                            Some((format!("切换端口失败: {}", e), true))
                                    }
                                },
                                _ => {
                                    pending_toast =
                                        Some(("请输入 1024–65535 之间的端口号".to_string(), true));
                                }
                            }
                        }
                        ui.monospace(egui::RichText::new(&mcp_url).size(11.0).color(ACCENT));
                    });

                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        if studio_small_button(ui, "复制 HTTP 地址").clicked() {
                            ctx.copy_text(mcp_url.clone());
                            pending_toast = Some((format!("已复制 {}", mcp_url), false));
                        }
                        if studio_small_button(ui, "复制 HTTP 配置").clicked() {
                            let snippet = serde_json::to_string_pretty(&serde_json::json!({
                                "mcpServers": {
                                    "mod-previewer": {
                                        "url": mcp_url
                                    }
                                }
                            }))
                            .unwrap_or_default();
                            ctx.copy_text(snippet);
                            pending_toast = Some(("已复制 HTTP MCP 配置 JSON".to_string(), false));
                        }
                        if studio_small_button(ui, "复制 Stdio 配置").clicked() {
                            let snippet = serde_json::to_string_pretty(&serde_json::json!({
                                "mcpServers": {
                                    "mod-previewer": {
                                        "command": exe_path,
                                        "args": ["--mcp"]
                                    }
                                }
                            }))
                            .unwrap_or_default();
                            ctx.copy_text(snippet);
                            pending_toast = Some(("已复制 Stdio MCP 配置 JSON".to_string(), false));
                        }
                    });

                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(
                            "开启 MCP 后，关闭窗口会自动最小化到系统托盘继续提供服务；未开启 MCP 时关闭窗口直接退出。",
                        )
                        .size(10.5)
                        .color(TEXT_MUTED),
                    );
                });

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if mcp_on && studio_button(ui, "隐藏到系统托盘").clicked() {
                        do_hide = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let quit_btn = egui::Button::new(
                            egui::RichText::new("完全退出程序")
                                .strong()
                                .size(12.0)
                                .color(ACCENT_ROSE),
                        )
                        .fill(egui::Color32::from_rgb(48, 22, 30))
                        .stroke(egui::Stroke::new(1.0_f32, ACCENT_ROSE.linear_multiply(0.75)))
                        .corner_radius(7.0);
                        if ui.add(quit_btn).clicked() {
                            do_quit = true;
                        }
                    });
                });
            });

        self.show_mcp_modal = open;
        if let Some((msg, err)) = pending_toast {
            self.set_status(msg, err);
        }
        if do_hide {
            self.show_mcp_modal = false;
            self.host.request_hide_gui();
        }
        if do_quit {
            self.show_mcp_modal = false;
            self.host.request_quit();
        }
    }

    fn process_host_events(&mut self, ctx: &egui::Context) -> bool {
        if self.host.native_hwnd() == 0 {
            let hwnd = find_own_main_hwnd();
            if hwnd != 0 {
                self.host.set_native_hwnd(hwnd);
            }
        }

        for cmd in self.host.drain_commands() {
            match cmd {
                HostCommand::ShowGui(path_opt) => {
                    self.host.set_gui_visible(true);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    if let Some(p) = path_opt {
                        self.open_path(&p);
                    }
                }
                HostCommand::HideGui => {
                    self.host.set_gui_visible(false);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }
                HostCommand::Quit => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return false;
                }
            }
        }

        // When MCP is active, closing the GUI window hides it to the system tray so MCP stays online.
        // When MCP is OFF, closing the GUI window exits the application normally.
        if ctx.input(|i| i.viewport().close_requested()) {
            if !self.host.is_force_quit() && self.host.is_mcp_enabled() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.host.request_hide_gui();
                return false;
            }
        }

        self.host.is_gui_visible()
    }
}

impl eframe::App for ModPreviewApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        BG_DEEP.to_normalized_gamma_f32()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.process_host_events(ctx) {
            return;
        }

        let now = Instant::now();
        let dt = now.duration_since(self.last_frame_time).as_secs_f32();
        self.last_frame_time = now;
        if dt > 0.0001 {
            let inst_fps = (1.0 / dt).clamp(1.0, 500.0);
            self.fps_smooth = self.fps_smooth * 0.92 + inst_fps * 0.08;
        }

        self.draw_top_bar(ctx);
        self.draw_status_bar(ctx);

        if self.loaded.is_none() {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    self.draw_welcome(ui);
                });
        } else {
            match self.active_tab {
                MainTab::Live2d => self.draw_live2d_view(ctx, dt),
                MainTab::Mesh3d => self.draw_mesh3d_view(ctx),
                MainTab::Textures => self.draw_textures_view(ctx),
                MainTab::Assets => self.draw_assets_view(ctx),
                MainTab::Hierarchy => self.draw_hierarchy_view(ctx),
                MainTab::TextAssets => self.draw_text_assets_view(ctx),
            }
        }

        self.draw_save_modal(ctx);
        self.draw_mcp_modal(ctx);
        self.draw_toast(ctx);
        self.handle_file_drops(ctx);
    }

    fn on_exit(&mut self, gl: Option<&glow::Context>) {
        self.host.shutdown_all();
        if let Some(gl) = gl {
            if let Ok(mut guard) = self.live2d_gl.lock() {
                if let Some(ref mut r) = *guard {
                    r.destroy(gl);
                }
            }
            if let Ok(mut guard) = self.mesh3d_gl.lock() {
                if let Some(ref mut r) = *guard {
                    r.destroy(gl);
                }
            }
        }
    }
}

// ── Custom Vector Graphics & Reusable Studio Controls ──────────────────────

/// Draw a layered cyan-violet diamond studio emblem.
fn draw_emblem_icon(painter: &egui::Painter, center: egui::Pos2, r: f32) {
    let top = egui::pos2(center.x, center.y - r);
    let right = egui::pos2(center.x + r, center.y);
    let bottom = egui::pos2(center.x, center.y + r);
    let left = egui::pos2(center.x - r, center.y);

    // Outer diamond (violet-tinted right facet + cyan left facet)
    painter.add(egui::Shape::convex_polygon(
        vec![top, center, bottom, left],
        ACCENT,
        egui::Stroke::NONE,
    ));
    painter.add(egui::Shape::convex_polygon(
        vec![top, right, bottom, center],
        egui::Color32::from_rgb(122, 134, 248),
        egui::Stroke::NONE,
    ));

    // Inner bright core facet
    let ir = r * 0.42;
    painter.add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(center.x, center.y - ir),
            egui::pos2(center.x + ir, center.y),
            egui::pos2(center.x, center.y + ir),
            egui::pos2(center.x - ir, center.y),
        ],
        egui::Color32::from_rgba_unmultiplied(235, 248, 255, 210),
        egui::Stroke::NONE,
    ));
}

/// Soft concentric radial glow aura for the dark welcome stage.
fn draw_ambient_glow(painter: &egui::Painter, center: egui::Pos2) {
    let layers = [
        (360.0_f32, egui::Color32::from_rgba_unmultiplied(56, 189, 248, 5)),
        (270.0, egui::Color32::from_rgba_unmultiplied(56, 189, 248, 8)),
        (190.0, egui::Color32::from_rgba_unmultiplied(129, 140, 248, 10)),
        (120.0, egui::Color32::from_rgba_unmultiplied(56, 189, 248, 12)),
    ];
    for (radius, color) in layers {
        painter.circle_filled(center, radius, color);
    }
}

fn card_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(BG_CARD)
        .corner_radius(9.0)
        .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
        .inner_margin(10.0)
}

fn glass_pill_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(BG_GLASS)
        .corner_radius(10.0)
        .stroke(egui::Stroke::new(1.0_f32, BORDER_STRONG))
        .inner_margin(egui::Margin::symmetric(10, 6))
}

/// Atomic single-line pill badge — never wraps vertically inside `horizontal_wrapped`.
fn pill_badge(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    let font_id = egui::FontId::proportional(10.5);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font_id, color);
    let pad = egui::vec2(7.0, 2.5);
    let size = galley.size() + pad * 2.0;
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let bg = egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 28);
    let border = egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 95);
    ui.painter().rect_filled(rect, 5.0, bg);
    ui.painter().rect_stroke(
        rect,
        5.0,
        egui::Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );
    ui.painter().galley(rect.min + pad, galley, color);
}

/// Atomic single-line tag chip — measures full single-line width so `horizontal_wrapped`
/// moves the whole chip to the next row cleanly instead of crushing characters vertically.
fn mini_tag(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    let font_id = egui::FontId::proportional(11.0);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font_id, color);
    let pad = egui::vec2(8.0, 3.0);
    let size = galley.size() + pad * 2.0;
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let bg = egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 22);
    let border = egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 80);
    ui.painter().rect_filled(rect, 5.5, bg);
    ui.painter().rect_stroke(
        rect,
        5.5,
        egui::Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );
    ui.painter().galley(rect.min + pad, galley, color);
}

fn studio_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(egui::RichText::new(label).size(12.5).color(TEXT_PRIMARY))
        .wrap_mode(egui::TextWrapMode::Extend)
        .fill(BG_BTN)
        .stroke(egui::Stroke::new(1.0_f32, BORDER_STRONG))
        .corner_radius(7.0);
    ui.add(btn)
}

fn studio_button_sized(ui: &mut egui::Ui, label: &str, size: [f32; 2]) -> egui::Response {
    let btn = egui::Button::new(egui::RichText::new(label).size(13.0).color(TEXT_PRIMARY))
        .wrap_mode(egui::TextWrapMode::Extend)
        .fill(BG_BTN)
        .stroke(egui::Stroke::new(1.0_f32, BORDER_STRONG))
        .corner_radius(8.0);
    ui.add_sized(size, btn)
}

fn studio_small_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(egui::RichText::new(label).size(11.5).color(TEXT_PRIMARY))
        .wrap_mode(egui::TextWrapMode::Extend)
        .fill(BG_BTN)
        .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(6.0);
    ui.add(btn)
}

fn accent_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(
        egui::RichText::new(label)
            .strong()
            .size(12.5)
            .color(egui::Color32::from_rgb(9, 16, 26)),
    )
    .wrap_mode(egui::TextWrapMode::Extend)
    .fill(ACCENT)
    .stroke(egui::Stroke::NONE)
    .corner_radius(7.0);
    ui.add(btn)
}

fn accent_button_sized(ui: &mut egui::Ui, label: &str, size: [f32; 2]) -> egui::Response {
    let btn = egui::Button::new(
        egui::RichText::new(label)
            .strong()
            .size(13.0)
            .color(egui::Color32::from_rgb(9, 16, 26)),
    )
    .wrap_mode(egui::TextWrapMode::Extend)
    .fill(ACCENT)
    .stroke(egui::Stroke::NONE)
    .corner_radius(8.0);
    ui.add_sized(size, btn)
}

fn nav_tab(ui: &mut egui::Ui, current: &mut MainTab, target: MainTab, label: &str) {
    let active = *current == target;
    let btn = egui::Button::new(
        egui::RichText::new(label)
            .size(12.0)
            .color(if active { TEXT_PRIMARY } else { TEXT_SECONDARY }),
    )
    .wrap_mode(egui::TextWrapMode::Extend)
    .fill(if active { ACCENT_FILL } else { egui::Color32::TRANSPARENT })
    .stroke(if active {
        egui::Stroke::new(1.0_f32, ACCENT.linear_multiply(0.8))
    } else {
        egui::Stroke::NONE
    })
    .corner_radius(6.0);
    if ui.add(btn).clicked() {
        *current = target;
    }
}

fn seg_tab(
    ui: &mut egui::Ui,
    current: &mut Live2dInspectorTab,
    target: Live2dInspectorTab,
    label: &str,
) {
    let active = *current == target;
    let btn = egui::Button::new(
        egui::RichText::new(label)
            .size(12.0)
            .strong()
            .color(if active { TEXT_PRIMARY } else { TEXT_SECONDARY }),
    )
    .fill(if active { ACCENT_FILL } else { egui::Color32::TRANSPARENT })
    .stroke(if active {
        egui::Stroke::new(1.0_f32, ACCENT.linear_multiply(0.75))
    } else {
        egui::Stroke::NONE
    })
    .corner_radius(6.0);
    if ui.add_sized([ui.available_width(), 26.0], btn).clicked() {
        *current = target;
    }
}

fn toggle_pill(ui: &mut egui::Ui, value: &mut bool, label: &str) {
    let active = *value;
    let btn = egui::Button::new(
        egui::RichText::new(label)
            .size(11.5)
            .color(if active { ACCENT } else { TEXT_SECONDARY }),
    )
    .wrap_mode(egui::TextWrapMode::Extend)
    .fill(if active { ACCENT_FILL } else { BG_BTN })
    .stroke(egui::Stroke::new(
        1.0_f32,
        if active {
            ACCENT.linear_multiply(0.8)
        } else {
            BORDER_SUBTLE
        },
    ))
    .corner_radius(6.0);
    if ui.add(btn).clicked() {
        *value = !*value;
    }
}

fn small_chip(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let btn = egui::Button::new(
        egui::RichText::new(label)
            .size(11.0)
            .color(if active { TEXT_PRIMARY } else { TEXT_SECONDARY }),
    )
    .wrap_mode(egui::TextWrapMode::Extend)
    .fill(if active { ACCENT_FILL } else { BG_BTN })
    .stroke(egui::Stroke::new(
        1.0_f32,
        if active { ACCENT } else { BORDER_SUBTLE },
    ))
    .corner_radius(5.0);
    ui.add(btn)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StudioIcon {
    Solo,
    Image,
    ImagePlus,
    PagePlus,
    Edit,
    Trash,
    Plus,
    Undo,
    Check,
    GridPack,
    Crosshair,
    FitView,
    Download,
    Camera,
    Refresh,
    Close,
}

fn draw_studio_icon(
    painter: &egui::Painter,
    icon: StudioIcon,
    center: egui::Pos2,
    r: f32,
    color: egui::Color32,
) {
    let st = egui::Stroke::new(1.4_f32, color);
    let thin = egui::Stroke::new(1.2_f32, color);
    let p = |dx: f32, dy: f32| egui::pos2(center.x + dx * r, center.y + dy * r);

    match icon {
        StudioIcon::Solo => {
            // Crisp eye icon (upper/lower almond curves + pupil)
            let top = vec![
                p(-0.95, 0.0),
                p(-0.45, -0.52),
                p(0.0, -0.62),
                p(0.45, -0.52),
                p(0.95, 0.0),
            ];
            let bot = vec![
                p(-0.95, 0.0),
                p(-0.45, 0.52),
                p(0.0, 0.62),
                p(0.45, 0.52),
                p(0.95, 0.0),
            ];
            painter.add(egui::Shape::line(top, st));
            painter.add(egui::Shape::line(bot, st));
            painter.circle_filled(center, r * 0.28, color);
        }
        StudioIcon::Image => {
            let box_r = egui::Rect::from_center_size(center, egui::vec2(r * 1.75, r * 1.45));
            painter.rect_stroke(box_r, 2.0, thin, egui::StrokeKind::Middle);
            painter.circle_filled(p(-0.38, -0.24), r * 0.16, color);
            painter.add(egui::Shape::line(
                vec![p(-0.72, 0.55), p(-0.18, 0.02), p(0.14, 0.34), p(0.44, 0.04), p(0.75, 0.55)],
                thin,
            ));
        }
        StudioIcon::ImagePlus => {
            // Photo frame shifted slightly left-down + crisp '+' badge top-right
            let box_r = egui::Rect::from_min_max(p(-0.90, -0.52), p(0.48, 0.78));
            painter.rect_stroke(box_r, 1.8, thin, egui::StrokeKind::Middle);
            painter.add(egui::Shape::line(
                vec![p(-0.76, 0.62), p(-0.34, 0.16), p(-0.04, 0.42), p(0.32, 0.14)],
                thin,
            ));
            let pc = p(0.58, -0.54);
            let pr = r * 0.36;
            painter.line_segment([egui::pos2(pc.x - pr, pc.y), egui::pos2(pc.x + pr, pc.y)], st);
            painter.line_segment([egui::pos2(pc.x, pc.y - pr), egui::pos2(pc.x, pc.y + pr)], st);
        }
        StudioIcon::PagePlus => {
            // Document/page outline with folded corner + centered '+'
            painter.add(egui::Shape::closed_line(
                vec![p(-0.68, -0.82), p(0.24, -0.82), p(0.68, -0.38), p(0.68, 0.82), p(-0.68, 0.82)],
                thin,
            ));
            painter.line_segment([p(-0.28, 0.14), p(0.28, 0.14)], st);
            painter.line_segment([p(0.0, -0.14), p(0.0, 0.42)], st);
        }
        StudioIcon::Edit => {
            // Angled pencil + nib + base line
            painter.add(egui::Shape::closed_line(
                vec![
                    p(-0.72, 0.72),
                    p(-0.58, 0.20),
                    p(0.36, -0.74),
                    p(0.74, -0.36),
                    p(-0.20, 0.58),
                ],
                thin,
            ));
            painter.line_segment([p(0.14, -0.52), p(0.52, -0.14)], thin);
        }
        StudioIcon::Trash => {
            // Lid handle + top bar + tapered bin + 2 vertical ribs
            painter.line_segment([p(-0.26, -0.78), p(0.26, -0.78)], thin);
            painter.line_segment([p(-0.78, -0.52), p(0.78, -0.52)], st);
            painter.add(egui::Shape::line(
                vec![p(-0.56, -0.46), p(-0.46, 0.76), p(0.46, 0.76), p(0.56, -0.46)],
                thin,
            ));
            painter.line_segment([p(-0.18, -0.22), p(-0.15, 0.48)], thin);
            painter.line_segment([p(0.18, -0.22), p(0.15, 0.48)], thin);
        }
        StudioIcon::Plus => {
            painter.line_segment([p(-0.68, 0.0), p(0.68, 0.0)], st);
            painter.line_segment([p(0.0, -0.68), p(0.0, 0.68)], st);
        }
        StudioIcon::Undo => {
            // Curved counter-clockwise return arrow
            painter.add(egui::Shape::line(
                vec![
                    p(-0.56, -0.34),
                    p(0.18, -0.34),
                    p(0.58, -0.12),
                    p(0.66, 0.24),
                    p(0.42, 0.60),
                    p(-0.34, 0.60),
                ],
                st,
            ));
            painter.add(egui::Shape::line(
                vec![p(-0.22, -0.68), p(-0.66, -0.34), p(-0.22, 0.0)],
                st,
            ));
        }
        StudioIcon::Check => {
            painter.add(egui::Shape::line(
                vec![p(-0.68, 0.04), p(-0.18, 0.56), p(0.72, -0.52)],
                egui::Stroke::new(1.7_f32, color),
            ));
        }
        StudioIcon::GridPack => {
            // Asymmetric 4-tile atlas packing layout
            let r1 = egui::Rect::from_min_max(p(-0.82, -0.82), p(0.04, 0.14));
            let r2 = egui::Rect::from_min_max(p(0.24, -0.82), p(0.82, -0.16));
            let r3 = egui::Rect::from_min_max(p(-0.82, 0.34), p(0.04, 0.82));
            let r4 = egui::Rect::from_min_max(p(0.24, 0.04), p(0.82, 0.82));
            for rr in [r1, r2, r3, r4] {
                painter.rect_stroke(rr, 1.2, thin, egui::StrokeKind::Middle);
            }
        }
        StudioIcon::Crosshair => {
            painter.circle_stroke(center, r * 0.46, thin);
            painter.line_segment([p(0.0, -0.88), p(0.0, -0.46)], thin);
            painter.line_segment([p(0.0, 0.46), p(0.0, 0.88)], thin);
            painter.line_segment([p(-0.88, 0.0), p(-0.46, 0.0)], thin);
            painter.line_segment([p(0.46, 0.0), p(0.88, 0.0)], thin);
        }
        StudioIcon::FitView => {
            // 4 corner framing brackets
            painter.add(egui::Shape::line(vec![p(-0.78, -0.32), p(-0.78, -0.78), p(-0.32, -0.78)], st));
            painter.add(egui::Shape::line(vec![p(0.32, -0.78), p(0.78, -0.78), p(0.78, -0.32)], st));
            painter.add(egui::Shape::line(vec![p(-0.78, 0.32), p(-0.78, 0.78), p(-0.32, 0.78)], st));
            painter.add(egui::Shape::line(vec![p(0.32, 0.78), p(0.78, 0.78), p(0.78, 0.32)], st));
        }
        StudioIcon::Download => {
            painter.line_segment([p(0.0, -0.76), p(0.0, 0.32)], st);
            painter.add(egui::Shape::line(vec![p(-0.38, -0.04), p(0.0, 0.36), p(0.38, -0.04)], st));
            painter.add(egui::Shape::line(
                vec![p(-0.72, 0.36), p(-0.72, 0.74), p(0.72, 0.74), p(0.72, 0.36)],
                st,
            ));
        }
        StudioIcon::Camera => {
            let body = egui::Rect::from_min_max(p(-0.84, -0.42), p(0.84, 0.68));
            painter.rect_stroke(body, 2.0, thin, egui::StrokeKind::Middle);
            painter.add(egui::Shape::line(
                vec![p(-0.34, -0.42), p(-0.20, -0.72), p(0.20, -0.72), p(0.34, -0.42)],
                thin,
            ));
            painter.circle_stroke(p(0.0, 0.14), r * 0.32, thin);
        }
        StudioIcon::Refresh => {
            // Circular arc (~290 deg) + arrowhead
            let mut pts = Vec::with_capacity(14);
            for i in 0..=12 {
                let a = -0.35 + (i as f32 / 12.0) * 5.05;
                pts.push(p(a.cos() * 0.66, a.sin() * 0.66));
            }
            painter.add(egui::Shape::line(pts, st));
            painter.add(egui::Shape::line(
                vec![p(0.26, -0.74), p(0.68, -0.26), p(0.18, -0.18)],
                st,
            ));
        }
        StudioIcon::Close => {
            painter.line_segment([p(-0.56, -0.56), p(0.56, 0.56)], st);
            painter.line_segment([p(0.56, -0.56), p(-0.56, 0.56)], st);
        }
    }
}

/// Compact 24×22 studio vector icon button with hover tooltip (replaces cramped or abbreviated text).
fn icon_btn(
    ui: &mut egui::Ui,
    icon: StudioIcon,
    active: bool,
    danger: bool,
    tooltip: &str,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(24.0, 22.0), egui::Sense::click());
    let hovered = resp.hovered();
    let (fill, border, fg) = if active {
        (ACCENT_FILL, ACCENT, ACCENT)
    } else if danger && hovered {
        (
            egui::Color32::from_rgb(64, 24, 34),
            ACCENT_ROSE,
            ACCENT_ROSE,
        )
    } else if hovered {
        (BG_BTN_HOVER, BORDER_STRONG, TEXT_PRIMARY)
    } else {
        (BG_BTN, BORDER_SUBTLE, TEXT_SECONDARY)
    };
    ui.painter().rect_filled(rect, 5.5, fill);
    ui.painter().rect_stroke(
        rect,
        5.5,
        egui::Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );
    draw_studio_icon(ui.painter(), icon, rect.center(), 6.8, fg);
    resp.on_hover_text(tooltip)
}

/// Primary accent-filled vector icon button (for compact confirm/download actions).
fn icon_btn_accent(ui: &mut egui::Ui, icon: StudioIcon, tooltip: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(26.0, 22.0), egui::Sense::click());
    let fill = if resp.hovered() { ACCENT_HOVER } else { ACCENT };
    ui.painter().rect_filled(rect, 5.5, fill);
    draw_studio_icon(
        ui.painter(),
        icon,
        rect.center(),
        6.8,
        egui::Color32::from_rgb(9, 16, 26),
    );
    resp.on_hover_text(tooltip)
}

fn search_input(ui: &mut egui::Ui, value: &mut String, hint: &str) {
    ui.horizontal(|ui| {
        let w = if value.is_empty() {
            ui.available_width()
        } else {
            (ui.available_width() - 28.0).max(80.0)
        };
        ui.add(egui::TextEdit::singleline(value).hint_text(hint).desired_width(w));
        if !value.is_empty() && icon_btn(ui, StudioIcon::Close, false, false, "清除搜索").clicked() {
            value.clear();
        }
    });
}

fn stat_tile(
    ui: &mut egui::Ui,
    title: &str,
    value: &str,
    subtitle: &str,
    accent: egui::Color32,
) {
    egui::Frame::NONE
        .fill(BG_CARD)
        .corner_radius(9.0)
        .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new(title).size(10.5).color(TEXT_MUTED));
            ui.label(egui::RichText::new(value).strong().size(16.5).color(accent));
            ui.label(egui::RichText::new(subtitle).size(10.5).color(TEXT_SECONDARY));
        });
}

fn mod_kind_short(kind: ModKind) -> &'static str {
    match kind {
        ModKind::UnityLive2d => "Live2D · UnityFS",
        ModKind::StandaloneLive2d => "Live2D",
        ModKind::UnityMesh3d => "3D Mesh",
        ModKind::UnityTexture2d => "Texture2D",
        ModKind::UnityAssetBundle => "UnityFS",
        ModKind::StandaloneImage => "Image",
    }
}

fn mod_kind_color(kind: ModKind) -> egui::Color32 {
    match kind {
        ModKind::UnityLive2d | ModKind::StandaloneLive2d => ACCENT_VIOLET,
        ModKind::UnityMesh3d => ACCENT_AMBER,
        ModKind::UnityTexture2d | ModKind::StandaloneImage => ACCENT_EMERALD,
        ModKind::UnityAssetBundle => ACCENT,
    }
}

fn class_badge_color(class_name: &str) -> egui::Color32 {
    if class_name.starts_with("Texture") || class_name.starts_with("Sprite") {
        ACCENT_EMERALD
    } else if class_name.starts_with("Animation") || class_name.starts_with("Animator") {
        ACCENT
    } else if class_name.starts_with("MonoBehaviour") || class_name.starts_with("MonoScript") {
        ACCENT_VIOLET
    } else if class_name.starts_with("Mesh") {
        ACCENT_AMBER
    } else if class_name.starts_with("Material") || class_name.starts_with("Shader") {
        ACCENT_ROSE
    } else {
        TEXT_SECONDARY
    }
}

fn node_matches_query(node: &HierarchyNode, q: &str) -> bool {
    if q.is_empty() || node.name.to_ascii_lowercase().contains(q) {
        return true;
    }
    node.children.iter().any(|c| node_matches_query(c, q))
}

fn render_hierarchy_node(ui: &mut egui::Ui, node: &HierarchyNode, q: &str, depth: usize) {
    if !node_matches_query(node, q) {
        return;
    }
    if node.children.is_empty() {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("  •").color(TEXT_MUTED));
            ui.label(egui::RichText::new(&node.name).size(12.0).color(TEXT_PRIMARY));
            if !node.relative_path.is_empty() {
                ui.label(
                    egui::RichText::new(&node.relative_path)
                        .monospace()
                        .size(10.0)
                        .color(TEXT_MUTED),
                );
            }
        });
    } else {
        egui::CollapsingHeader::new(
            egui::RichText::new(format!("{}  ({})", node.name, node.children.len()))
                .color(TEXT_PRIMARY),
        )
        .id_salt((node.game_object_path_id, depth))
        .default_open(depth < 2 || !q.is_empty())
        .show(ui, |ui| {
            for child in &node.children {
                render_hierarchy_node(ui, child, q, depth + 1);
            }
        });
    }
}

fn draw_uv_region_mesh(
    painter: &egui::Painter,
    region: &TextureUvRegion,
    uv_to_screen: &impl Fn([f32; 2]) -> egui::Pos2,
    fill: egui::Color32,
    stroke: egui::Color32,
) {
    let edge_stroke = egui::Stroke::new(0.8_f32, stroke);
    let draw_edges = region.uv_triangles.len() <= 3500;
    for &[a, b, c] in &region.uv_triangles {
        let p0 = uv_to_screen(a);
        let p1 = uv_to_screen(b);
        let p2 = uv_to_screen(c);
        painter.add(egui::Shape::convex_polygon(
            vec![p0, p1, p2],
            fill,
            if draw_edges {
                edge_stroke
            } else {
                egui::Stroke::NONE
            },
        ));
    }
}

fn draw_viewport_background(
    painter: &egui::Painter,
    rect: egui::Rect,
    mode: CanvasBg,
    custom_rgb: [u8; 3],
) {
    match mode {
        CanvasBg::SolidDark => {
            painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(10, 12, 17));
        }
        CanvasBg::SolidLight => {
            painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(242, 245, 250));
        }
        CanvasBg::ChromaGreen => {
            painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(0, 177, 64));
        }
        CanvasBg::Custom => {
            painter.rect_filled(
                rect,
                0.0,
                egui::Color32::from_rgb(custom_rgb[0], custom_rgb[1], custom_rgb[2]),
            );
        }
        CanvasBg::DotStudio => {
            painter.rect_filled(rect, 0.0, BG_DEEP);
            let step = 28.0;
            let dot_col = egui::Color32::from_rgb(33, 42, 58);
            let start_x = rect.min.x + ((rect.center().x - rect.min.x) % step);
            let start_y = rect.min.y + ((rect.center().y - rect.min.y) % step);
            let mut y = start_y;
            while y < rect.max.y {
                let mut x = start_x;
                while x < rect.max.x {
                    painter.circle_filled(egui::pos2(x, y), 1.0, dot_col);
                    x += step;
                }
                y += step;
            }
        }
        CanvasBg::Checkerboard => {
            let c1 = egui::Color32::from_rgb(34, 39, 49);
            let c2 = egui::Color32::from_rgb(47, 53, 66);
            painter.rect_filled(rect, 0.0, c1);
            let tile = 20.0;
            let cols = (rect.width() / tile).ceil() as usize;
            let rows = (rect.height() / tile).ceil() as usize;
            for r in 0..rows {
                for c in 0..cols {
                    if (r + c) % 2 == 1 {
                        let x0 = rect.min.x + c as f32 * tile;
                        let y0 = rect.min.y + r as f32 * tile;
                        let tile_rect = egui::Rect::from_min_max(
                            egui::pos2(x0, y0),
                            egui::pos2((x0 + tile).min(rect.max.x), (y0 + tile).min(rect.max.y)),
                        );
                        painter.rect_filled(tile_rect, 0.0, c2);
                    }
                }
            }
        }
    }
}

fn apply_channel_filter(rgba: &[u8], mode: ChannelMode) -> Vec<u8> {
    if mode == ChannelMode::Rgba {
        return rgba.to_vec();
    }
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        match mode {
            ChannelMode::Rgba => out.extend_from_slice(px),
            ChannelMode::Rgb => out.extend_from_slice(&[px[0], px[1], px[2], 255]),
            ChannelMode::Red => out.extend_from_slice(&[px[0], px[0], px[0], 255]),
            ChannelMode::Green => out.extend_from_slice(&[px[1], px[1], px[1], 255]),
            ChannelMode::Blue => out.extend_from_slice(&[px[2], px[2], px[2], 255]),
            ChannelMode::Alpha => out.extend_from_slice(&[px[3], px[3], px[3], 255]),
        }
    }
    out
}

fn format_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn install_cjk_fonts(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\YuGothM.ttc",
        r"C:\Windows\Fonts\meiryo.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/System/Library/Fonts/PingFang.ttc",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "cjk".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                fam.push("cjk".to_owned());
            }
            if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                fam.push("cjk".to_owned());
            }
            ctx.set_fonts(fonts);
            break;
        }
    }
}

fn configure_studio_style(ctx: &egui::Context) {
    ctx.options_mut(|o| o.theme_preference = egui::ThemePreference::Dark);
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(11.0, 5.0);
        style.spacing.scroll = egui::style::ScrollStyle::floating();
        style.spacing.scroll.bar_width = 5.0;

        let mut v = egui::Visuals::dark();
        v.panel_fill = BG_PANEL;
        v.window_fill = BG_CARD;
        v.extreme_bg_color = BG_DEEP;
        v.faint_bg_color = BG_CARD_ALT;
        v.override_text_color = Some(TEXT_PRIMARY);
        v.selection.bg_fill = ACCENT_FILL;
        v.selection.stroke = egui::Stroke::new(1.0_f32, ACCENT);
        v.window_corner_radius = egui::CornerRadius::same(10);
        v.menu_corner_radius = egui::CornerRadius::same(8);

        v.widgets.noninteractive.bg_fill = BG_CARD;
        v.widgets.noninteractive.weak_bg_fill = BG_CARD;
        v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, BORDER_SUBTLE);
        v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, TEXT_SECONDARY);
        v.widgets.noninteractive.corner_radius = egui::CornerRadius::same(7);

        v.widgets.inactive.bg_fill = BG_BTN;
        v.widgets.inactive.weak_bg_fill = BG_BTN;
        v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, BORDER_SUBTLE);
        v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0_f32, TEXT_PRIMARY);
        v.widgets.inactive.corner_radius = egui::CornerRadius::same(7);

        v.widgets.hovered.bg_fill = BG_BTN_HOVER;
        v.widgets.hovered.weak_bg_fill = BG_BTN_HOVER;
        v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT.linear_multiply(0.75));
        v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0_f32, TEXT_PRIMARY);
        v.widgets.hovered.corner_radius = egui::CornerRadius::same(7);

        v.widgets.active.bg_fill = ACCENT_FILL;
        v.widgets.active.weak_bg_fill = ACCENT_FILL;
        v.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT_HOVER);
        v.widgets.active.fg_stroke = egui::Stroke::new(1.0_f32, TEXT_PRIMARY);
        v.widgets.active.corner_radius = egui::CornerRadius::same(7);

        v.widgets.open.bg_fill = BG_BTN_HOVER;
        v.widgets.open.weak_bg_fill = BG_BTN_HOVER;
        v.widgets.open.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT);
        v.widgets.open.fg_stroke = egui::Stroke::new(1.0_f32, TEXT_PRIMARY);
        v.widgets.open.corner_radius = egui::CornerRadius::same(7);

        style.visuals = v;
    });
}
