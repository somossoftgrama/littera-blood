//! Demo entry point for the Rust frontend over the Blood terminal core.

use littera_frontend::{Runtime, Terminal};

fn main() {
    let _rt = Runtime::enter();

    let mut term = Terminal::new(24, 80);

    term.feed(b"littera on blood\r\n");
    term.feed(b"$ echo functional\r\n");
    term.feed(b"functional");

    for line in term.render() {
        if !line.is_empty() {
            println!("{}", line);
        }
    }
}
