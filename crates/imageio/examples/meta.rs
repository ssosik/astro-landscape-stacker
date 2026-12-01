//! Print the metadata of frame files: `cargo run -p imageio --example meta -- FILES...`

fn main() {
    for p in std::env::args().skip(1) {
        match imageio::meta::read_meta(std::path::Path::new(&p)) {
            Ok(m) => println!("{p}: {m:?}"),
            Err(e) => println!("{p}: error: {e:#}"),
        }
    }
}
