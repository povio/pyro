//! Builds libvpx's decoder as a static library from the pinned source in `vendor/libvpx` (see its README.pyro.md for the
//! tag, the commit and the reasons for each configure flag), for the cargo target. libvpx has its own configure + make
//! build, so this runs those out of tree in OUT_DIR, with the compiler `cc` would use for the target.
//!
//! x86 and x86_64: libvpx's SIMD is NASM or YASM assembly; plain C has no SIMD at all and decodes about 3.3 times slower
//! (measured, VP9 720p, one thread). So:
//!   * a **release** build (cargo's `PROFILE=release`, which includes the CI and test profiles that inherit it) FAILS with
//!     no assembler, or when the assembler cannot build libvpx, unless plain C is asked for: `PYRO_VPX_ASM=none` or
//!     `PYRO_VPX_ALLOW_PLAIN_C=1`. A shipped binary is never silently slow.
//!   * a debug build falls back to plain C with a `cargo:warning` (a developer machine without NASM can still build).
//!   * `PYRO_VPX_ASM=nasm` or `yasm` is strict: that tool is used and nothing falls back.
//! arm64 SIMD is C intrinsics and needs nothing extra.
//!
//! Nothing is rebuilt while the source, this script and the toolchain are unchanged: cargo does not rerun the script,
//! and if it does run, a stamp of the configuration keeps the configured tree and `make` finds nothing to compile.
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Both codecs (the decoders, and the encoders `enc.c` wraps for WebCodecs), with the checks an untrusted stream needs:
/// `--size-limit` makes libvpx itself refuse a frame wider or taller than this (our own area check comes first, in
/// pyro-media), and the options that add code nothing needs are off: post-processing (two heap overflows fixed in 1.17.0)
/// and the example/tool/test programs. Threads are compiled in for the encoder (`enc.c` picks a count by frame size: 2x
/// to 4.7x faster real-time encoding at 720p/1080p); the decoder stays single-threaded because pyro-media opens it with
/// `threads: 1` and never enables row-MT (libvpx's decoder row-multithreading was the site of a 2026 out-of-bounds
/// write), so its code paths are the same as before. `--enable-vp9-highbitdepth` and `--enable-runtime-cpu-detect` as
/// chosen.
const FLAGS: &[&str] = &[
    "--disable-examples",
    "--disable-tools",
    "--disable-unit-tests",
    "--disable-webm-io",
    "--disable-docs",
    "--enable-vp9-highbitdepth",
    "--enable-runtime-cpu-detect",
    "--enable-realtime-only",
    "--size-limit=8192x8192",
    "--disable-postproc",
    "--disable-vp9-postproc",
    "--disable-libyuv",
    "--disable-install-bins",
    "--disable-install-docs",
    "--disable-install-srcs",
    "--enable-static",
    "--disable-shared",
    "--enable-pic",
];

/// libvpx's name for the cargo target. The Darwin number only has to be one configure knows (20 to 25: it adds `-arch`).
fn libvpx_target(arch: &str, os: &str) -> &'static str {
    match (arch, os) {
        ("aarch64", "macos") => "arm64-darwin23-gcc",
        ("x86_64", "macos") => "x86_64-darwin23-gcc",
        ("x86_64", "linux") => "x86_64-linux-gcc",
        ("aarch64", "linux") => "arm64-linux-gcc",
        ("x86_64", "windows") => "x86_64-win64-vs17",
        ("aarch64", "windows") => "arm64-win64-vs17",
        // Portable C, no SIMD.
        _ => "generic-gnu",
    }
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let src = manifest.join("../../vendor/libvpx").canonicalize().expect("vendor/libvpx is missing (see its README.pyro.md)");
    // MSVC cl.exe rejects `\\?\` verbatim paths returned by canonicalize() on Windows.
    let src = PathBuf::from(src.to_string_lossy().strip_prefix(r"\\?\").unwrap_or(&src.to_string_lossy()).to_owned());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=layout.c");
    println!("cargo:rerun-if-changed=enc.c");
    println!("cargo:rerun-if-changed=dec.c");
    println!("cargo:rerun-if-changed=vt_vp9.c");
    // Every file of the vendored tree by name, not the directory: a patched file must rebuild the library (cargo's scan of a
    // directory did not notice a restored or touched file in a fuzz build, which then linked the old objects).
    watch(&src);
    println!("cargo:rerun-if-env-changed=PYRO_VPX_ASM");
    println!("cargo:rerun-if-env-changed=PYRO_VPX_ALLOW_PLAIN_C");
    println!("cargo:rerun-if-env-changed=PYRO_VPX_CFLAGS");
    println!("cargo:rerun-if-env-changed=MAKE");

    let compiler = cc::Build::new().get_compiler();
    let archiver = cc::Build::new().get_archiver();
    // What a cross build needs besides what configure adds itself (-arch, -isysroot): the clang target triple and the
    // macOS deployment target. Everything else `cc` passes (optimization, debug info) is libvpx's own business.
    let extra: Vec<String> = compiler
        .args()
        .iter()
        .filter_map(|a| a.to_str())
        .filter(|a| a.starts_with("--target=") || a.starts_with("-mmacosx-version-min="))
        .map(str::to_owned)
        .collect();
    let pin = fs::read_to_string(src.join("PIN")).unwrap_or_default();

    let x86 = matches!(arch.as_str(), "x86" | "x86_64");
    let release = env::var("PROFILE").is_ok_and(|p| p == "release");
    let requested = env::var("PYRO_VPX_ASM").ok();
    let strict = matches!(requested.as_deref(), Some("nasm" | "yasm"));
    let plain_c_ok = requested.as_deref() == Some("none") || env::var("PYRO_VPX_ALLOW_PLAIN_C").is_ok_and(|v| v == "1") || !release;
    let assembler = if x86 { find_assembler() } else { None };
    let mut attempts: Vec<Option<&str>> = Vec::new();
    if x86 && assembler.is_some() {
        attempts.push(assembler);
    }
    // Plain C is the last attempt where it is allowed (and the only one when it was asked for).
    if !x86 || plain_c_ok && !strict || assembler.is_none() && plain_c_ok {
        attempts.push(None);
    }
    if x86 && attempts.is_empty() {
        panic!(
            "pyro-vpx-sys: no NASM or YASM for {arch} and this is a release build. libvpx without its assembly decodes video \
             about 3.3 times slower: install nasm (or yasm), or set PYRO_VPX_ALLOW_PLAIN_C=1 (or PYRO_VPX_ASM=none) to build \
             it as plain C on purpose"
        );
    }

    let mut last_error = String::new();
    let mut built = None;
    let is_windows = os == "windows";
    for assembler in attempts {
        let dir = out.join("libvpx");
        let mut args: Vec<String> = FLAGS
            .iter()
            .filter(|f| !is_windows || **f != "--enable-pic")
            .map(|f| (*f).to_owned())
            .collect();
        args.push(format!("--target={}", libvpx_target(&arch, &os)));
        if x86 {
            match assembler {
                Some(asm) => args.push(format!("--as={asm}")),
                None => {
                    // `--as=nasm` only stops configure looking for an assembler: with MMX off, every x86 extension
                    // is off (configure disables the ones above a disabled one), no .asm file is listed and none runs.
                    args.extend(["--disable-x86-asm", "--disable-mmx", "--as=nasm"].map(str::to_owned));
                    println!(
                        "cargo:warning=pyro-vpx-sys: no NASM or YASM found for {arch}: building libvpx as plain C without SIMD \
                         (VP8/VP9 decode runs several times slower). Install nasm or yasm to use the assembly."
                    );
                }
            }
        }
        let mut cflags = extra.clone();
        // Extra C flags for libvpx alone (the fuzz targets build it with AddressSanitizer and coverage: fuzz/README.md).
        cflags.extend(env::var("PYRO_VPX_CFLAGS").unwrap_or_default().split_whitespace().map(str::to_owned));
        if !cflags.is_empty() {
            args.push(format!("--extra-cflags={}", cflags.join(" ")));
        }
        let stamp = format!("{pin}\n{args:?}\n{}\n{}", compiler.path().display(), archiver.get_program().to_string_lossy());
        let res = if is_windows {
            build_windows(&src, &dir, &args, &stamp, &arch)
        } else {
            build(&src, &dir, &args, &stamp, &compiler, &archiver)
        };
        match res {
            Ok(()) => {
                built = Some(dir);
                break;
            }
            Err(e) => {
                println!("cargo:warning=pyro-vpx-sys: libvpx build failed ({e})");
                last_error = e;
                if assembler.is_some() && x86 && !plain_c_ok {
                    panic!("pyro-vpx-sys: libvpx did not build with {assembler:?} ({last_error}); not falling back to plain C in a release build (PYRO_VPX_ALLOW_PLAIN_C=1 allows it)");
                }
            }
        }
    }
    let Some(dir) = built else { panic!("libvpx did not build: {last_error}") };

    // Encoder & decoder control shims compiled before linking libvpx so GNU ld resolves libvpx symbols from them.
    cc::Build::new().file("enc.c").file("dec.c").include(&src).warnings(false).compile("pyro_vpx_enc");

    if os == "macos" {
        cc::Build::new().file("vt_vp9.c").warnings(false).compile("pyro_vt_vp9");
        println!("cargo:rustc-link-lib=framework=VideoToolbox");
        println!("cargo:rustc-link-lib=framework=CoreMedia");
        println!("cargo:rustc-link-lib=framework=CoreVideo");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
    }

    println!("cargo:rustc-link-search=native={}", dir.display());
    if is_windows {
        println!("cargo:rustc-link-lib=static:-bundle=vpx");
    } else {
        println!("cargo:rustc-link-lib=static=vpx");
    }
    if os != "macos" && os != "windows" {
        println!("cargo:rustc-link-lib=m");
        // The encoder's worker threads (CONFIG_MULTITHREAD).
        println!("cargo:rustc-link-lib=pthread");
    }

    // The struct layouts the Rust declarations assume, as the C compiler sees them (checked by this crate's tests).
    cc::Build::new().file("layout.c").include(&src).warnings(false).compile("pyro_vpx_layout");
}

fn watch(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            watch(&path);
        } else {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

/// The assembler configure would pick (it prefers YASM), or `None`. Apple's NASM 0.98 is no use to libvpx.
fn find_assembler() -> Option<&'static str> {
    let usable = |tool: &str| {
        Command::new(tool)
            .arg("-v")
            .output()
            .ok()
            .filter(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).contains("Apple"))
            .is_some()
    };
    match env::var("PYRO_VPX_ASM").as_deref() {
        Ok("none") => None,
        Ok("nasm") => Some("nasm"),
        Ok("yasm") => Some("yasm"),
        _ => ["nasm", "yasm"].into_iter().find(|t| usable(t)),
    }
}

/// Configures (unless `dir` holds a build of the same `stamp`) and makes `libvpx.a` in `dir`.
fn build(
    src: &Path,
    dir: &Path,
    args: &[String],
    stamp: &str,
    compiler: &cc::Tool,
    archiver: &Command,
) -> Result<(), String> {
    let stamp_file = dir.join("pyro-vpx.stamp");
    if fs::read_to_string(&stamp_file).ok().as_deref() != Some(stamp) {
        let _ = fs::remove_dir_all(dir);
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let mut configure = Command::new(src.join("configure"));
        configure.current_dir(dir).args(args);
        // The compiler for the cargo target (cross builds: its -arch/--target flags come in --extra-cflags).
        configure.env("CC", compiler.path());
        configure.env("AR", archiver.get_program());
        // Coverage instrumentation (PYRO_VPX_CFLAGS, fuzz builds) calls into the fuzzer's runtime, which only the final
        // link has: let configure's test executables link without it.
        if env::var("PYRO_VPX_CFLAGS").is_ok_and(|f| f.contains("-fsanitize")) {
            configure.env("LDFLAGS", "-Wl,-undefined,dynamic_lookup");
        }
        run(&mut configure, dir, "configure")?;
    }
    let jobs = env::var("NUM_JOBS").unwrap_or_else(|_| "4".into());
    let mut make = Command::new(env::var("MAKE").unwrap_or_else(|_| "make".into()));
    // No target: the default goal runs libvpx's dependency-tracked sub-make, which rebuilds what changed. `make libvpx.a`
    // names a file that exists after the first build and is "up to date" for ever, so a patched source was never compiled
    // again in an existing build directory (found when a fuzz build kept linking the unpatched library). With the examples,
    // tools and tests configured out, the default goal builds the library and nothing else.
    make.current_dir(dir).arg(format!("-j{jobs}"));
    // A jobserver or flags of a make that is running this build would reach libvpx's make.
    make.env_remove("MAKEFLAGS").env_remove("MFLAGS").env_remove("MAKELEVEL");
    run(&mut make, dir, "make")?;
    if !dir.join("libvpx.a").is_file() {
        return Err("make produced no libvpx.a".into());
    }
    fs::write(&stamp_file, stamp).map_err(|e| e.to_string())
}

/// Configures via POSIX `sh` + `make` to generate `vpx.vcxproj`, then builds `vpx.lib` with `msbuild` on Windows MSVC.
fn build_windows(src: &Path, dir: &Path, args: &[String], stamp: &str, arch: &str) -> Result<(), String> {
    let stamp_file = dir.join("pyro-vpx.stamp");
    let platform = if arch == "aarch64" { "ARM64" } else { "x64" };
    if fs::read_to_string(&stamp_file).ok().as_deref() != Some(stamp) {
        let _ = fs::remove_dir_all(dir);
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let sh = env::var("SH").unwrap_or_else(|_| "sh".into());
        // Strip Windows verbatim prefix (\\?\) and convert backslashes for POSIX sh.
        let src_str = src.to_string_lossy().replace('\\', "/");
        let src_posix = src_str.strip_prefix("//?/").unwrap_or(&src_str);
        let mut configure = Command::new(&sh);
        configure.current_dir(dir).arg(format!("{src_posix}/configure")).args(args);
        run(&mut configure, dir, "configure")?;

        // Generate vpx.vcxproj and RTCD/config headers via `make -n` + `sh -e`:
        // Native Win32 GNU Make invokes recipes through cmd.exe (8,191-char limit), which silently
        // truncates the ~35 KB `gen_msvs_vcxproj.sh` file list after vp8/*.c. Running the dry-run
        // recipe script through MSYS2 `sh` avoids cmd.exe and Win32 CreateProcess length limits.
        let mut make = Command::new(env::var("MAKE").unwrap_or_else(|_| "make".into()));
        make.current_dir(dir).args(["-n", "target=libs", "vpx.vcxproj"]);
        make.env_remove("MAKEFLAGS").env_remove("MFLAGS").env_remove("MAKELEVEL");
        let output = make.output().map_err(|e| format!("make -n: {e}"))?;
        if !output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
            eprintln!("pyro-vpx-sys: make -n failed in {}:\n{text}", dir.display());
            return Err(format!("make -n exited with {}", output.status));
        }
        let gen_script = dir.join("gen_vcxproj.sh");
        fs::write(&gen_script, &output.stdout).map_err(|e| e.to_string())?;
        let mut gen = Command::new(&sh);
        gen.current_dir(dir).args(["-e", "gen_vcxproj.sh"]);
        run(&mut gen, dir, "gen_vcxproj.sh")?;
    }
    let vcxproj = dir.join("vpx.vcxproj");
    let vcxproj_text = fs::read_to_string(&vcxproj)
        .map_err(|_| format!("make produced no {}", vcxproj.display()))?;
    if !vcxproj_text.contains("vpx_decoder.c") || !vcxproj_text.contains("vp9_dx_iface.c") {
        return Err(format!("{} appears truncated (missing core/VP9 sources)", vcxproj.display()));
    }
    let mut msbuild = Command::new(env::var("MSBUILD").unwrap_or_else(|_| "msbuild".into()));
    msbuild
        .current_dir(dir)
        .arg(&vcxproj)
        .arg("/p:Configuration=Release")
        .arg(format!("/p:Platform={platform}"))
        .arg("/p:WholeProgramOptimization=false")
        .arg("/p:TrackFileAccess=false")
        .arg("/m")
        .arg("/nologo")
        .env_remove("CFLAGS")
        .env_remove("CXXFLAGS");
    run(&mut msbuild, dir, "msbuild")?;
    // libvpx names the /MD static library `vpxmd.lib` under `<Platform>/Release/`.
    let produced = [
        dir.join(platform).join("Release").join("vpxmd.lib"),
        dir.join(platform).join("Release").join("vpx.lib"),
    ]
    .into_iter()
    .find(|p| p.is_file())
    .ok_or_else(|| format!("msbuild produced no vpxmd.lib or vpx.lib under {platform}/Release"))?;
    fs::copy(&produced, dir.join("vpx.lib")).map_err(|e| e.to_string())?;
    fs::write(&stamp_file, stamp).map_err(|e| e.to_string())
}

fn run(cmd: &mut Command, dir: &Path, what: &str) -> Result<(), String> {
    let output = cmd.output().map_err(|e| format!("{what}: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    let tail: Vec<&str> = text.lines().rev().take(25).collect();
    eprintln!("pyro-vpx-sys: {what} failed in {}:\n{}", dir.display(), tail.into_iter().rev().collect::<Vec<_>>().join("\n"));
    Err(format!("{what} exited with {}", output.status))
}
