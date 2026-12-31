use littera_frontend::gpu::GpuRenderer;
use littera_frontend::render::{write_png, Theme};
use littera_frontend::{Runtime, Terminal};

fn main() {
    let _rt = Runtime::enter();
    let mut term = Terminal::new(6, 40);
    term.feed("wide: 中文テスト y acentos: café ñ\r\n".as_bytes());
    term.feed("emoji: 😀 🚀\r\n".as_bytes());
    term.feed("ascii: plain text".as_bytes());

    let cells = term.snapshot();
    let Some(mut gpu) = GpuRenderer::new("DejaVu Sans Mono", 14.0, 2.0) else {
        println!("no adapter");
        return;
    };
    let (w, h, rgba) = gpu.render_to_rgba(&cells, 40, 6, Theme::default());
    write_png(std::path::Path::new("/tmp/littera-wide.png"), w, h, &rgba).unwrap();
    println!("wrote /tmp/littera-wide.png ({w}x{h})");
}
