use littera_frontend::gpu::GpuRenderer;
use littera_frontend::render::{write_png, Theme};
use littera_frontend::{Runtime, Terminal};

fn main() {
    let _rt = Runtime::enter();
    let mut term = Terminal::new(8, 40);
    term.feed(b"littera on blood\r\n\x1b[32m$\x1b[0m echo \x1b[1;33mfunctional\x1b[0m\r\nfunctional\r\n\x1b[38;5;39m256 color\x1b[0m \x1b[38;2;255;90;60mtruecolor\x1b[0m \x1b[7minverse\x1b[0m\r\n");
    let cells = term.snapshot();
    let Some(mut gpu) = GpuRenderer::new("DejaVu Sans Mono", 14.0, 2.0) else {
        println!("no adapter");
        return;
    };
    let (crow, ccol, cvis) = term.cursor();
    gpu.set_cursor(if cvis { Some((crow, ccol)) } else { None });
    gpu.set_selection(Some((0, 0, 0, 6)));
    let (w, h, rgba) = gpu.render_to_rgba(&cells, 40, 8, Theme::default());
    write_png(std::path::Path::new("/tmp/littera-gpu.png"), w, h, &rgba).unwrap();
    println!("wrote /tmp/littera-gpu.png ({w}x{h})");
}
