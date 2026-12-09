//! Reads CUPS once, as the Plugin does: `cargo run --example read`.
use printers::cups::{Cups, System};
#[tokio::main]
async fn main() {
    println!("{:#?}", System.read().await);
}
