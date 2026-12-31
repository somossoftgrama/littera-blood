use littera_frontend::gpu::GpuRenderer;
use littera_frontend::render::{write_png, Theme};
use littera_frontend::window::{footer_cells, search_footer};
use littera_frontend::{Runtime, Terminal};

fn main() {
    let _rt = Runtime::enter();
    let mut term = Terminal::new(5, 40);
    term.feed(b"$ grep -r needle .\r\nthe needle is here\r\nand another needle\r\n$ ");

    let cols = term.cols();
    let rows = term.rows();
    let theme = Theme::default();
    let mut cells = term.snapshot();
    let footer = search_footer("needle", true, true);
    let fg = ((theme.fg[0] as u32) << 16) | ((theme.fg[1] as u32) << 8) | theme.fg[2] as u32;
    let sel = ((theme.selection[0] as u32) << 16)
        | ((theme.selection[1] as u32) << 8)
        | theme.selection[2] as u32;
    let cur =
        ((theme.cursor[0] as u32) << 16) | ((theme.cursor[1] as u32) << 8) | theme.cursor[2] as u32;
    let row = footer_cells(&footer, cols, fg, sel, cur);
    for (i, cell) in row.iter().enumerate() {
        cells[(rows - 1) * cols + i] = *cell;
    }

    let Some(mut gpu) = GpuRenderer::new("DejaVu Sans Mono", 14.0, 2.0) else {
        println!("no adapter");
        return;
    };
    let (w, h, rgba) = gpu.render_to_rgba(&cells, cols, rows, theme);
    write_png(std::path::Path::new("/tmp/littera-footer.png"), w, h, &rgba).unwrap();
    println!("wrote /tmp/littera-footer.png ({w}x{h})");
}
