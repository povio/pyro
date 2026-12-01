//! Integration tests, linked into one binary: each test executable links the
//! whole engine (and is re-signed on macOS), so one per file made `cargo test`
//! mostly link time. Add new test files as modules here.

mod agent_value;
mod atom_names_review;
mod binding_shortcuts;
mod bytecode_cache;
mod callback_hook;
mod callback_lock;
mod class_lengths;
mod deferred_realm;
mod entry_log;
mod global_proxy_shield;
mod host_strings;
mod interned_strings;
mod lazy_interfaces;
mod legacy_platform_object;
mod redefined_accessor;
mod named_hooks;
mod nested_realm;
mod object_inspection;
mod owned_wrappers;
mod precompiled_modules;
mod recycle;
mod runtime;
mod webidl_bindings;

/// `autotests = false` means a file in tests/ that is neither a module here nor
/// its own `[[test]]` target would silently never run.
#[test]
fn every_test_file_is_built() {
    let root = include_str!("integration.rs");
    let manifest = include_str!("../Cargo.toml");
    for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        let Some(module) = name.strip_suffix(".rs") else { continue };
        assert!(
            name == "integration.rs"
                || root.contains(&format!("mod {module};"))
                || manifest.contains(&format!("path = \"tests/{name}\"")),
            "tests/{name} is not built: add `mod {module};` to tests/integration.rs"
        );
    }
}

mod foundation_fork;
