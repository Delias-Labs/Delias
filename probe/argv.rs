// Says how it was started: its arguments, its input as bytes, a few variables.
use std::io::Read;
fn main() {
    let mut said = Vec::new();
    std::io::stdin().read_to_end(&mut said).ok();
    let args: Vec<String> = std::env::args().skip(1).collect();
    println!("args={args:?} stdin={:?}", String::from_utf8_lossy(&said));
}
