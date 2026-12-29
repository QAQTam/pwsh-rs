fn main() {
    // Match official PowerShell / large recursion capacity on Windows without
    // increasing committed physical RAM (pages are committed on demand).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // Reserve 16 MB for the main thread stack (pages are committed lazily,
        // so empty-command peak working set stays ~2 MB) while guaranteeing
        // MAX_CALL_DEPTH triggers catchable ScriptCallDepthException before
        // any hardware STATUS_STACK_OVERFLOW.
        println!("cargo:rustc-link-arg=/STACK:16777216");
    }
}
