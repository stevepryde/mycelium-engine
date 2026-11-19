# Mycelium Engine

A game-focused Rust runtime intended to combine [SGL](https://github.com/stevepryde/sgl) for rendering, ideas and reusable components from [Mycelium Substrate](https://github.com/stevepryde/mycelium-substrate), and [Nybl](https://github.com/stevepryde/nybl-lang) for scripting. The runtime is intended to be optimised for games rather than apps. The existing Mycelium Substrate may also be useful for a multiplayer server; that integration is not decided.

This repository is a scaffold only. None of those projects are dependencies yet.

- `crates/`: reusable libraries, starting with `mycelium-core`.
- `bins/`: executables, starting with the `mycelium-engine` smoke binary.

```sh
cargo test --workspace
cargo run -p mycelium-engine
```
