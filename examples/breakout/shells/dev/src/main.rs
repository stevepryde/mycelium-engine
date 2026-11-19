fn main() -> std::process::ExitCode {
    // The project root, holding myce.ron. No arguments run the dev host;
    // `export <target>` exports the game and exits.
    mycelium_dev::main(".", std::env::args().skip(1))
}
