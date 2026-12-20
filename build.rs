fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // Common Controls v6 (themed ListView), per-monitor DPI awareness.
        embed_manifest::embed_manifest(embed_manifest::new_manifest("TaskSched"))
            .expect("unable to embed manifest");
        // App icon. Needs rc.exe (Windows SDK, comes with the MSVC build tools).
        // Where no resource compiler exists, such as the Linux clippy job,
        // the build goes on without the icon.
        embed_resource::compile("assets/tasksched.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("unable to compile assets/tasksched.rc");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/tasksched.rc");
    println!("cargo:rerun-if-changed=assets/tasksched.ico");
}
