#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Arc;

use mod_previewer::host::{
    acquire_single_instance, detach_console, detect_and_attach_cli_console,
    notify_existing_instance_quit, notify_existing_instance_wake_ex,
    query_existing_instance_status, start_system_tray, HostController, DEFAULT_MCP_PORT,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum RendererChoice {
    Auto,
    Dx12,
    Vulkan,
    WgpuPrimary,
    Glow,
}

impl RendererChoice {
    fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "dx12" | "d3d12" => Some(Self::Dx12),
            "vulkan" | "vk" => Some(Self::Vulkan),
            "wgpu" => Some(Self::WgpuPrimary),
            "glow" | "gl" | "opengl" => Some(Self::Glow),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }
}

fn write_crash_log(kind: &str, msg: &str) {
    let log_path = std::env::temp_dir().join("mod-previewer-crash.log");
    let _ = std::fs::write(&log_path, format!("[{}] {}\n", kind, msg));
    eprintln!("[{}] {} (saved to {})", kind, msg, log_path.display());
}

fn print_help() {
    println!("Mod Studio (mod-previewer {})", env!("CARGO_PKG_VERSION"));
    println!("Unified UnityFS / Live2D / 3D / Texture Mod Previewer, Editor & MCP Server");
    println!();
    println!("LAUNCH RULES (no persistent config):");
    println!("  Double-click / non-CLI  Open GUI directly; MCP is OFF by default (enable/configure in GUI)");
    println!("  CLI launch (default)    Start background MCP server only (no GUI); single-instance protected");
    println!("  CLI with --gui          Start both MCP server and GUI window");
    println!();
    println!("USAGE:");
    println!("  mod-previewer [--port <port>]                    CLI: background MCP (default port {})", DEFAULT_MCP_PORT);
    println!("  mod-previewer --gui [--port <port>] [path]       Open GUI + MCP server (wakes existing instance)");
    println!("  mod-previewer --mcp                              MCP stdio server (auto-bridges to running host)");
    println!("  mod-previewer -p, --port <port>                  Set HTTP MCP listening port (default {})", DEFAULT_MCP_PORT);
    println!("  mod-previewer --renderer <dx12|vulkan|wgpu|glow> Select GPU backend");
    println!("  mod-previewer --status                           Show running instance & MCP status");
    println!("  mod-previewer --quit                             Gracefully stop the running instance");
    println!("  mod-previewer --inspect <path>                   Inspect mod structure & summary");
    println!("  mod-previewer --export-live2d <in> <out_dir>     Export standard Live2D folder");
    println!("  mod-previewer --render <in> <out.png> [clip] [t] Headless render Live2D preview PNG");
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    // 1. MCP stdio mode (log exclusively to stderr so stdout stays pure JSON-RPC 2.0; do not attach console)
    if args.iter().any(|a| a == "--mcp") {
        env_logger::Builder::from_default_env()
            .target(env_logger::Target::Stderr)
            .init();
        if let Err(e) = mod_previewer::mcp::run_mcp_stdio() {
            eprintln!("MCP server error: {:#}", e);
            std::process::exit(1);
        }
        std::process::exit(0);
    }

    // Detect whether launched from a command line / terminal vs non-CLI (e.g. double-click in Explorer).
    let launched_from_cli = detect_and_attach_cli_console();

    // 2. One-shot CLI utility commands
    if let Some(first) = args.get(1).map(|s| s.as_str()) {
        match first {
            "-h" | "--help" => {
                print_help();
                return Ok(());
            }
            "--inspect" if args.len() >= 3 => {
                run_inspect(&PathBuf::from(&args[2]));
                return Ok(());
            }
            "--export-live2d" if args.len() >= 4 => {
                run_export_live2d(&PathBuf::from(&args[2]), &PathBuf::from(&args[3]));
                return Ok(());
            }
            "--render" if args.len() >= 4 => {
                let motion = args.get(4).map(|s| s.as_str());
                let time = args.get(5).and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                run_render(&PathBuf::from(&args[2]), &PathBuf::from(&args[3]), motion, time);
                return Ok(());
            }
            "--status" => {
                match query_existing_instance_status() {
                    Some(st) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&st).unwrap_or_else(|_| st.to_string())
                        );
                    }
                    None => {
                        println!("Mod Studio is not running.");
                    }
                }
                return Ok(());
            }
            "--quit" | "--stop" => {
                if notify_existing_instance_quit() {
                    println!("Sent quit signal to running Mod Studio instance.");
                } else {
                    println!("No running Mod Studio instance found.");
                }
                return Ok(());
            }
            _ => {}
        }
    }

    env_logger::init();

    // Capture panics into %TEMP%\mod-previewer-crash.log so Windows GUI subsystem never dies silently.
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        write_crash_log("PANIC", &info.to_string());
        prev_hook(info);
    }));

    // 3. Parse launch flags
    let mut choice = std::env::var("MOD_PREVIEWER_RENDERER")
        .ok()
        .and_then(|v| RendererChoice::parse(&v))
        .unwrap_or(RendererChoice::Auto);
    let mut explicit_gui = false;
    let mut explicit_background = false;
    let mut port_arg: Option<u16> = None;
    let mut initial_path: Option<PathBuf> = None;

    let mut i = 1usize;
    while i < args.len() {
        let a = &args[i];
        if a == "--gl" || a == "--glow" {
            choice = RendererChoice::Glow;
            i += 1;
        } else if a == "--dx12" {
            choice = RendererChoice::Dx12;
            i += 1;
        } else if a == "--vulkan" {
            choice = RendererChoice::Vulkan;
            i += 1;
        } else if a == "--wgpu" {
            choice = RendererChoice::WgpuPrimary;
            i += 1;
        } else if a == "--gui" {
            explicit_gui = true;
            i += 1;
        } else if a == "--background" || a == "--tray" {
            explicit_background = true;
            i += 1;
        } else if a == "--port" || a == "-p" {
            if let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u16>().ok()) {
                port_arg = Some(v);
                i += 2;
            } else {
                i += 1;
            }
        } else if let Some(val) = a.strip_prefix("--port=") {
            if let Ok(v) = val.parse::<u16>() {
                port_arg = Some(v);
            }
            i += 1;
        } else if a == "--renderer" {
            if let Some(val) = args.get(i + 1) {
                if let Some(parsed) = RendererChoice::parse(val) {
                    choice = parsed;
                }
                i += 2;
            } else {
                i += 1;
            }
        } else if let Some(val) = a.strip_prefix("--renderer=") {
            if let Some(parsed) = RendererChoice::parse(val) {
                choice = parsed;
            }
            i += 1;
        } else if !a.starts_with('-') && initial_path.is_none() {
            initial_path = Some(PathBuf::from(a));
            i += 1;
        } else {
            i += 1;
        }
    }

    // Exact launch policy (stateless, no persistent config):
    // - Non-CLI (e.g. double-click): open GUI, MCP OFF by default (unless --port was explicitly passed).
    // - CLI launch: GUI OFF by default (unless --gui was passed), MCP ON with --port or default port.
    let open_gui = if explicit_gui {
        true
    } else if explicit_background {
        false
    } else {
        !launched_from_cli
    };
    let start_mcp = launched_from_cli || port_arg.is_some() || explicit_background;
    let mcp_port = port_arg.unwrap_or(DEFAULT_MCP_PORT);

    // 4. Single-instance enforcement BEFORE creating any GPU context or window!
    let _single_guard = match acquire_single_instance() {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            // Primary instance is already running: forward wake/open/enable-MCP via IPC and exit cleanly.
            let should_show = open_gui || initial_path.is_some();
            let _ = notify_existing_instance_wake_ex(
                should_show,
                initial_path.as_ref(),
                start_mcp,
                port_arg,
            );
            if launched_from_cli {
                if let Some(st) = query_existing_instance_status() {
                    let url = st
                        .get("mcp_url")
                        .and_then(|v| v.as_str())
                        .unwrap_or("未开启");
                    println!(
                        "[Mod Studio] 已存在运行中实例 (PID {})，不可重复启动。MCP: {}",
                        st.get("pid").and_then(|v| v.as_u64()).unwrap_or(0),
                        url
                    );
                } else {
                    println!("[Mod Studio] 已存在运行中实例，不可重复启动。");
                }
            }
            return Ok(());
        }
        Err(e) => {
            write_crash_log("SINGLE_INSTANCE_WARN", &format!("{:#}", e));
            return Ok(());
        }
    };

    // 5. Initialize unified Host (loopback HTTP MCP/IPC listener + Windows System Tray)
    let host = HostController::new(start_mcp, mcp_port);
    if let Err(e) = host.start_http_server() {
        write_crash_log(
            "MCP_HTTP_WARN",
            &format!("Failed to bind local IPC/MCP server: {:#}", e),
        );
    }
    let _tray_guard = start_system_tray(Arc::clone(&host));

    // Print concise startup notice to CLI and immediately detach console so closing the
    // terminal will never kill the background MCP host.
    if launched_from_cli {
        if let Some(url) = host.mcp_url() {
            if open_gui {
                println!("[Mod Studio] GUI + MCP 已启动: {}", url);
            } else {
                println!(
                    "[Mod Studio] 后台 MCP 服务已启动: {}（托盘图标可打开界面或退出，--quit 可停止）",
                    url
                );
            }
        }
        detach_console();
    }

    // 6. If launched without GUI (default CLI launch), stay purely headless (0 windows, 0% GPU)
    // until user opens GUI via Tray, relaunches with --gui / double-click, or calls `launch_gui_preview`.
    if !open_gui {
        match host.wait_in_background_until_gui_or_quit() {
            None => {
                host.shutdown_all();
                return Ok(());
            }
            Some(requested_path) => {
                if requested_path.is_some() {
                    initial_path = requested_path;
                }
            }
        }
    }

    // 7. Launch GUI (eframe) once for the lifetime of the process.
    let use_glow = choice == RendererChoice::Glow;
    let wgpu_options = build_wgpu_options(choice);

    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Mod Studio")
            .with_inner_size([1360.0, 840.0])
            .with_min_inner_size([880.0, 560.0])
            .with_drag_and_drop(true)
            .with_icon(mod_previewer::app::create_app_icon()),
        renderer: if use_glow {
            eframe::Renderer::Glow
        } else {
            eframe::Renderer::Wgpu
        },
        wgpu_options,
        vsync: true,
        depth_buffer: if use_glow { 24 } else { 0 },
        centered: true,
        ..Default::default()
    };

    let host_for_app = Arc::clone(&host);
    let res = eframe::run_native(
        "Mod Studio",
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(mod_previewer::app::ModPreviewApp::new(
                cc,
                initial_path,
                host_for_app,
            )))
        }),
    );

    host.shutdown_all();
    if let Err(ref e) = res {
        write_crash_log("EFRAME_ERROR", &format!("{:?}", e));
    }
    res
}

fn build_wgpu_options(choice: RendererChoice) -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{wgpu, WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};

    // On Windows in Auto mode, probe DX12 directly first so we don't even load Vulkan ICDs
    // (avoids Vulkan/WSI probe flashes on AMD/hybrid GPUs), falling back to PRIMARY if DX12 is absent.
    let backends = match choice {
        RendererChoice::Dx12 => wgpu::Backends::DX12,
        RendererChoice::Vulkan => wgpu::Backends::VULKAN,
        RendererChoice::WgpuPrimary => wgpu::Backends::PRIMARY,
        RendererChoice::Auto | RendererChoice::Glow => wgpu::Backends::from_env().unwrap_or_else(|| {
            if cfg!(target_os = "windows") {
                let probe = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                    backends: wgpu::Backends::DX12,
                    ..Default::default()
                });
                if !probe.enumerate_adapters(wgpu::Backends::DX12).is_empty() {
                    wgpu::Backends::DX12
                } else {
                    wgpu::Backends::PRIMARY
                }
            } else {
                wgpu::Backends::PRIMARY
            }
        }),
    };

    let power_preference =
        wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::None);

    WgpuConfiguration {
        wgpu_setup: WgpuSetup::CreateNew(WgpuSetupCreateNew {
            instance_descriptor: wgpu::InstanceDescriptor {
                backends,
                ..Default::default()
            },
            power_preference,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn run_inspect(target: &PathBuf) {
    match mod_previewer::mod_loader::load_mod_from_path(target, 1) {
        Ok(mut loaded) => {
            println!("=== Mod Inspection ===");
            println!("Name: {}", loaded.display_name);
            println!("Kind: {}", loaded.kind.label());
            println!("Textures: {}", loaded.textures().len());
            for t in loaded.textures() {
                println!("  - {} ({}x{}, {})", t.name, t.width, t.height, t.format_name);
            }
            println!("Meshes: {}", loaded.meshes().len());
            if let Some(ref u) = loaded.unity {
                println!(
                    "Unity Assets: {} ({} classes)",
                    u.assets.len(),
                    u.class_counts.len()
                );
                println!("AnimationClips: {}", u.animations.len());
                for a in &u.animations {
                    println!(
                        "  - {} ({:.2}s, {} live2d tracks / {} total, loop={})",
                        a.name,
                        a.duration,
                        a.live2d_track_count(),
                        a.tracks.len(),
                        a.looped
                    );
                }
                println!("TextAssets: {}", u.text_assets.len());
            }
            if let Some(ref mut l2d) = loaded.live2d {
                println!("Live2D Model: {}", l2d.model_name);
                println!(
                    "  Canvas: {:.0}x{:.0} px (PPU={:.1})",
                    l2d.runtime.canvas().width(),
                    l2d.runtime.canvas().height(),
                    l2d.runtime.canvas().pixels_per_unit()
                );
                println!(
                    "  Drawables: {}, Params: {}, Parts: {}, Motions: {}, Physics: {}",
                    l2d.runtime.meshes().len(),
                    l2d.runtime.parameter_ids().len(),
                    l2d.runtime.part_ids().len(),
                    l2d.motions.len(),
                    l2d.physics.is_some()
                );
                let infos: Vec<_> = l2d
                    .runtime
                    .meshes()
                    .iter()
                    .map(mocari::render::common::DrawableInfo::from_mesh)
                    .collect();
                let plan = mocari::render::common::ClippingPlan::from_drawables(&infos);
                println!("  Clipping contexts: {}", plan.contexts().len());
                println!("  Model bounds: {:?}", l2d.model_bounds);
                println!(
                    "  Display names: {} params, {} parts",
                    l2d.param_display_names.len(),
                    l2d.part_display_names.len()
                );
                println!("  Look params: {}", l2d.look_parameters.len());
                println!("  Hit areas: {:?}", l2d.hit_area_names);
                for _ in 0..3 {
                    l2d.step(1.0 / 60.0, Some([0.3, -0.2]));
                }
                println!(
                    "  Simulation step OK! Active meshes: {}",
                    l2d.runtime.meshes().len()
                );
            }
            if !loaded.load_warnings.is_empty() {
                println!("Warnings:");
                for w in &loaded.load_warnings {
                    println!("  ! {}", w);
                }
            }
        }
        Err(e) => {
            eprintln!("Error loading {:?}: {:#}", target, e);
            std::process::exit(1);
        }
    }
}

fn run_export_live2d(target: &PathBuf, out_dir: &PathBuf) {
    match mod_previewer::mod_loader::load_mod_from_path(target, 1) {
        Ok(loaded) => {
            if let Some(ref l2d) = loaded.live2d {
                match l2d.export_standard_live2d_folder(out_dir) {
                    Ok((n, final_dir)) => {
                        println!("Exported {} Live2D files to {}", n, final_dir.display())
                    }
                    Err(e) => {
                        eprintln!("Export failed: {:#}", e);
                        std::process::exit(1);
                    }
                }
            } else {
                eprintln!("No Live2D model found in {:?}", target);
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("Error loading {:?}: {:#}", target, e);
            std::process::exit(1);
        }
    }
}

fn run_render(target: &PathBuf, out_png: &PathBuf, motion: Option<&str>, time: f32) {
    match mod_previewer::mod_loader::load_mod_from_path(target, 1) {
        Ok(mut loaded) => {
            if let Some(ref mut l2d) = loaded.live2d {
                if let Some(mname) = motion {
                    if let Some(idx) = l2d
                        .motions
                        .iter()
                        .position(|m| m.name().eq_ignore_ascii_case(mname))
                    {
                        l2d.select_motion(Some(idx));
                        l2d.motion_time = time;
                        l2d.playing = false;
                    }
                } else {
                    l2d.select_motion(None);
                }
                l2d.step(0.0, None);
                let img = mod_previewer::renderer::live2d_cpu::render_live2d_rgba(
                    l2d,
                    1024,
                    1024,
                    Some([20, 24, 32, 255]),
                );
                if let Err(e) = img.save(out_png) {
                    eprintln!("Failed to save PNG: {}", e);
                    std::process::exit(1);
                }
                println!("Rendered Live2D preview to {}", out_png.display());
            } else {
                eprintln!("No Live2D model found in {:?}", target);
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("Error loading {:?}: {:#}", target, e);
            std::process::exit(1);
        }
    }
}
