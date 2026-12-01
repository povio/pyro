// Tells the integration tests which JavaScriptCore they run against: `pyro_system_jsc` is set when the build is
// asked for the system framework (PYRO_JSC=system, as the macOS release archives and the Intel npm browser are
// built). That engine lacks the kept-window support (JavaScriptCore patch 0033) tests/frame_window_identity.rs
// exercises, so the tests that need it are marked ignored there and a set of its own runs instead. pyro-jsc-sys
// decides the same way (`PYRO_JSC=system` wins over every other setting).
fn main() {
    println!("cargo::rustc-check-cfg=cfg(pyro_system_jsc)");
    println!("cargo:rerun-if-env-changed=PYRO_JSC");
    if std::env::var("PYRO_JSC").as_deref() == Ok("system") {
        println!("cargo:rustc-cfg=pyro_system_jsc");
    }
}
