use std::path::PathBuf;

fn main() {
    // Log exclusively to stderr so stdout stays 100% pure JSON-RPC in MCP mode.
    env_logger::Builder::from_default_env()
        .target(env_logger::Target::Stderr)
        .init();

    let args: Vec<String> = std::env::args().collect();

    if args.len() >= 2 {
        match args[1].as_str() {
            "-h" | "--help" => {
                print_help();
                return;
            }
            "--inspect" if args.len() >= 3 => {
                run_inspect(&PathBuf::from(&args[2]));
                return;
            }
            "--export-live2d" if args.len() >= 4 => {
                run_export_live2d(&PathBuf::from(&args[2]), &PathBuf::from(&args[3]));
                return;
            }
            "--render" if args.len() >= 4 => {
                let motion = args.get(4).map(|s| s.as_str());
                let time = args.get(5).and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                run_render(&PathBuf::from(&args[2]), &PathBuf::from(&args[3]), motion, time);
                return;
            }
            "--mcp" => {}
            other => {
                eprintln!("Unknown argument: {}", other);
                print_help();
                std::process::exit(2);
            }
        }
    }

    // Default behavior: run MCP stdio server (JSON-RPC 2.0)
    if let Err(e) = mod_previewer::mcp::run_mcp_stdio() {
        eprintln!("MCP server error: {:#}", e);
        std::process::exit(1);
    }
}

fn print_help() {
    println!("mod-previewer-mcp {}", env!("CARGO_PKG_VERSION"));
    println!("Universal UnityFS / Live2D / 3D / Texture Mod MCP Server & CLI");
    println!();
    println!("USAGE:");
    println!("  mod-previewer-mcp                                     Start MCP stdio server (default)");
    println!("  mod-previewer-mcp --mcp                               Start MCP stdio server");
    println!("  mod-previewer-mcp --inspect <path>                    Inspect mod structure & summary");
    println!("  mod-previewer-mcp --export-live2d <in> <out_dir>      Export standard Live2D folder");
    println!("  mod-previewer-mcp --render <in> <out.png> [clip] [t]  Headless render Live2D preview PNG");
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
