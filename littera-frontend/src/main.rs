//! Entry point for the Rust frontend over the Blood terminal core.
//!
//! With `--window [shell]` it opens a live window running the shell through a
//! PTY on top of the Blood terminal. Otherwise it feeds a short transcript,
//! renders the snapshot to a PNG and prints the text.

use littera_frontend::gpu::GpuRenderer;
use littera_frontend::render::{write_png, GridRenderer, Theme};
use littera_frontend::{window, Runtime, Terminal};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(|a| a.as_str()) == Some("--icon") {
        let size: usize = args
            .get(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(256)
            .clamp(16, 1024);
        let path = args
            .get(2)
            .cloned()
            .unwrap_or_else(|| "/tmp/littera-icon.png".to_string());
        let rgba = littera_frontend::icon::draw(size);
        littera_frontend::render::write_png(
            std::path::Path::new(&path),
            size as u32,
            size as u32,
            &rgba,
        )
        .expect("write icon png");
        println!("wrote {path} ({size}x{size})");
        return;
    }
    if args.first().map(|a| a.as_str()) == Some("--print-config") {
        let (cfg, warnings) = littera_frontend::config::load_default();
        let path = littera_frontend::config::default_path();
        println!(
            "config: {}",
            path.as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(none)".into())
        );
        for w in warnings {
            println!("warning: {w}");
        }
        println!("font.family = {:?}", cfg.font.family);
        println!("font.size = {}", cfg.font.size);
        println!("font.line_height = {}", cfg.font.line_height);
        println!("colors.foreground = {}", cfg.theme.foreground);
        println!("colors.background = {}", cfg.theme.background);
        println!("colors.cursor = {}", cfg.theme.cursor);
        println!("colors.selection = {}", cfg.theme.selection);
        println!("scrollback = {}", cfg.scrollback);
        println!("shell = {:?}", cfg.shell);
        println!("confirm_exit = {}", cfg.confirm_exit);
        println!("mouse.scroll_multiplier = {}", cfg.mouse.scroll_multiplier);
        return;
    }
    if args.first().map(|a| a.as_str()) == Some("--window") {
        // No shell argument: let the config file (or $SHELL) decide.
        let shell = args.get(1).cloned().unwrap_or_default();
        if let Err(e) = window::run(&shell) {
            eprintln!("window failed: {e}");
            std::process::exit(1);
        }
        return;
    }

    let _rt = Runtime::enter();

    let mut term = Terminal::new(24, 80);

    term.feed(b"littera on blood\r\n");
    term.feed(b"$ echo functional\r\n");
    term.feed(b"functional\r\n");
    term.feed(b"$ uname -a\r\n");
    term.feed(b"Linux vm 7.0.0-1013-oracle aarch64 GNU/Linux");

    let cells = term.snapshot();

    let theme = Theme::default();
    let (w, h, rgba) = match GpuRenderer::new("DejaVu Sans Mono", 14.0, 2.0) {
        Some(mut gpu) => gpu.render_to_rgba(&cells, term.cols(), term.rows(), theme),
        None => {
            eprintln!("no wgpu adapter, falling back to the CPU renderer");
            let mut grid = GridRenderer::new("DejaVu Sans Mono", 14.0, 2.0);
            grid.render(&cells, term.cols(), term.rows(), theme)
        }
    };

    let out = args
        .first()
        .cloned()
        .unwrap_or_else(|| "/tmp/littera-blood.png".to_string());
    let path = std::path::Path::new(&out);
    write_png(path, w, h, &rgba).expect("write png");
    println!("wrote {out} ({w}x{h})");

    for line in term.render() {
        if !line.is_empty() {
            println!("{}", line);
        }
    }
}
