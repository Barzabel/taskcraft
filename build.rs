fn main() {
    // The full unoptimised clap command tree exceeds the default 1 MiB MSVC main
    // stack during Cli::parse(), including for --help. Reserve virtual space only.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && std::env::var("PROFILE").as_deref() == Ok("debug")
    {
        println!("cargo:rustc-link-arg-bin=taskcraft-cli=/STACK:4194304");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
