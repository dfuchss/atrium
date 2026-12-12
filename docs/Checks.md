# Checks

```sh
scripts/check.sh                               # everything CI checks: fmt, UI build, clippy, tests
cargo test --workspace --exclude atrium-ui     # core, adapters, store
```

`scripts/check.sh` must pass before every commit; the GitHub workflow `.github/workflows/check.yml` runs it too, on macOS, Linux and Windows, with the shared [Tauri workflows](https://github.com/dfuchss/actions/wiki/Tauri-Workflows) of dfuchss/actions (the jobs `check / Check macOS arm64`, `check / Check Linux x86_64` and `check / Check Windows x86_64`). CI installs the Rust toolchain of `rust-toolchain.toml`, Trunk 0.22.2 and the Tauri CLI 2.13.0. Changes to the documentation only skip the checks and the debug builds. The lint rules are in the `[workspace.lints]` section of `Cargo.toml` (clippy pedantic plus a few denials, each allowed exception with its reason), the thresholds for function length, complexity and arguments in `clippy.toml`.

On Linux, `scripts/linux-check.sh` runs the checks in a container and can check the AppImage; see [Building](Building#containers-and-the-linux-checks).

## Debug builds from CI

Every push to `main` and every pull request also gets unsigned debug builds among the run's artifacts, kept for two weeks: macOS zips for arm64 and x86_64, Linux AppImages and plain binaries (stripped) for x86_64 and aarch64, and a Windows x86_64 executable. A debug build never updates itself, and the macOS one shares its data with an installed Atrium.
