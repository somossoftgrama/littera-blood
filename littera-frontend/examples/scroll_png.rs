use littera_frontend::gpu::GpuRenderer;
use littera_frontend::render::{write_png, Theme};
use littera_frontend::{Runtime, Terminal};

fn main() {
    let _rt = Runtime::enter();
    let mut term = Terminal::new(6, 40);
    for i in 0..12 {
        term.feed(format!("line {i}\r\n").as_bytes());
    }
    // Scroll four lines back into the scrollback.
    let view = term.scroll(4);
    println!("view offset = {view}");

    let cells = term.snapshot();
    let Some(mut gpu) = GpuRenderer::new("DejaVu Sans Mono", 14.0, 2.0) else {
        println!("no adapter");
        return;
    };
    let (w, h, rgba) = gpu.render_to_rgba(&cells, 40, 6, Theme::default());
    write_png(std::path::Path::new("/tmp/littera-scroll.png"), w, h, &rgba).unwrap();
    println!("wrote /tmp/littera-scroll.png ({w}x{h})");
}
