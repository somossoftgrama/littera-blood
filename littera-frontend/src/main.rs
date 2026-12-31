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
    if args.first().map(|a| a.as_str()) == Some("--window") {
        let shell = args
            .get(1)
            .cloned()
            .or_else(|| std::env::var("SHELL").ok())
            .unwrap_or_else(|| "/bin/sh".to_string());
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
