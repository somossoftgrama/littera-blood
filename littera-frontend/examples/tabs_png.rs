use littera_frontend::gpu::GpuRenderer;
use littera_frontend::render::{write_png, Theme};
use littera_frontend::window::tab_bar_row;
use littera_frontend::{Runtime, Terminal};

fn main() {
    let _rt = Runtime::enter();
    let mut a = Terminal::new(5, 40);
    a.feed(b"$ ls\r\nREADME.md  Cargo.toml");

    let cols = a.cols();
    let rows = a.rows();
    let titles = vec!["zsh".to_string(), "vim".to_string()];
    let mut cells = tab_bar_row(&titles, 0, cols);
    cells.extend_from_slice(&a.snapshot());

    let Some(mut gpu) = GpuRenderer::new("DejaVu Sans Mono", 14.0, 2.0) else {
        println!("no adapter");
        return;
    };
    gpu.set_cursor(Some((2, 0)));
    let (w, h, rgba) = gpu.render_to_rgba(&cells, cols, rows + 1, Theme::default());
    write_png(
        std::path::Path::new("/tmp/littera-tabs.png"),
        w,
        h,
        &rgba,
    )
    .unwrap();
    println!("wrote /tmp/littera-tabs.png ({w}x{h})");
}
