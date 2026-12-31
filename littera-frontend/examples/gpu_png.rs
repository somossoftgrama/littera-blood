use littera_frontend::gpu::GpuRenderer;
use littera_frontend::render::{write_png, Theme};
use littera_frontend::{Runtime, Terminal};

fn main() {
    let _rt = Runtime::enter();
    let mut term = Terminal::new(8, 40);
    term.feed(b"littera on blood\r\n$ echo functional\r\nfunctional");
    let cells = term.snapshot();
    let Some(mut gpu) = GpuRenderer::new("DejaVu Sans Mono", 14.0, 2.0) else {
        println!("no adapter");
        return;
    };
    let (w, h, rgba) = gpu.render_to_rgba(&cells, 40, 8, Theme::default());
    write_png(std::path::Path::new("/tmp/littera-gpu.png"), w, h, &rgba).unwrap();
    println!("wrote /tmp/littera-gpu.png ({w}x{h})");
}
