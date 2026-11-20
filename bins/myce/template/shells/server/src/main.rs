fn main() {
    if let Err(error) = mycelium_engine::serve("game") {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
