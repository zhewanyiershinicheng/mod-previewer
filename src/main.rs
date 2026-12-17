#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::path::PathBuf;

fn main() -> eframe::Result<()> {
    env_logger::init();

    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--mcp") {
        if let Err(e) = mod_previewer::mcp::run_mcp_stdio() {
            eprintln!("MCP server error: {:#}", e);
            std::process::exit(1);
        }
        std::process::exit(0);
    }

    let initial_path = args
        .get(1)
        .filter(|a| !a.starts_with('-'))
        .map(PathBuf::from);

    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Mod Studio")
            .with_inner_size([1360.0, 840.0])
            .with_min_inner_size([880.0, 560.0])
            .with_drag_and_drop(true)
            .with_icon(mod_previewer::app::create_app_icon()),
        renderer: eframe::Renderer::Glow,
        depth_buffer: 24,
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "Mod Studio",
        native_options,
        Box::new(move |cc| Ok(Box::new(mod_previewer::app::ModPreviewApp::new(cc, initial_path)))),
    )
}
