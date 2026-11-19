fn main() {
    if let Err(error) = mycelium_engine::run("game") {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
