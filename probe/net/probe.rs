fn main() {
    let name = std::env::args().nth(1).unwrap();
    println!("{name} is a folder: {}", std::path::Path::new(&name).is_dir());
}
