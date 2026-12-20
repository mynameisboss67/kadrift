//! Compiles D3D12 Memory Allocator and the layer's two C functions over it (`d3d12ma/`), for
//! `src/texheap.rs`. Only a Windows target has D3D12.
//!
//! And `LARP_SHADER_CACHE_SOURCE`: the digest of `src/shader_cache.rs`'s code without
//! comments, doc comments and tests (`../larp-shader/src_hash.rs`), part of the shader cache's
//! key (the entries' encoding).
//!
//! Compiles the frame-interpolation passes `src/fgcar/swap.rs` swaps in, from the patched
//! FidelityFX sources in `ffx/` (its `README.md`), into `OUT_DIR`. The compiler is dxc: the
//! one `DXC` names, else on a Windows host the newest of the Windows Kits, else `dxc` on the
//! path; `dxil.dll` must be beside it so the output is signed, as drivers refuse unsigned DXIL.

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../larp-shader/src_hash.rs"]
mod src_hash;

fn main() {
    println!("cargo:rerun-if-changed=d3d12ma");
    passes();
    println!("cargo:rerun-if-changed=src/shader_cache.rs");
    println!("cargo:rerun-if-changed=../larp-shader/src_hash.rs");
    let root = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let digest = src_hash::digest(&root, &[std::path::PathBuf::from("src/shader_cache.rs")])
        .expect("src/shader_cache.rs read");
    println!("cargo:rustc-env=LARP_SHADER_CACHE_SOURCE={digest}");
    // The translation manifest verifies another shader_cache.rs: the shader
    // cache keys on the sources then (`shader_cache::keyed_by`).
    println!("cargo:rerun-if-changed=../larp-shader/translation-manifest.txt");
    let manifest = std::fs::read_to_string(root.join("../larp-shader/translation-manifest.txt")).unwrap_or_default();
    if manifest.lines().find_map(|l| l.strip_prefix("cache_source ")).map(str::trim) != Some(digest.as_str()) {
        println!(
            "cargo:warning=larp-gpu: the translation manifest is not for this shader_cache.rs; the shader cache keys on \
             the sources (run the check tool, shader_manifest, before a release)"
        );
    }
    // The build the F9 panel names (`overlay/perf.rs`), so a bug report can say
    // which build it saw: the tag the checkout is at, with -dirty for local
    // changes (`git describe`); LARP_RELEASE_VERSION for a build whose sources
    // have no git (a release zip); and nothing, read as "source", otherwise.
    // A rebuild picks up a new tag: cargo watches .git/HEAD, not the tags.
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-env-changed=LARP_RELEASE_VERSION");
    let version = std::env::var("LARP_RELEASE_VERSION")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .or_else(|| {
            let out = std::process::Command::new("git")
                .args(["describe", "--tags", "--always", "--dirty"])
                .current_dir(&root)
                .output()
                .ok()?;
            (out.status.success())
                .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
                .filter(|v| !v.is_empty())
        });
    if let Some(version) = version {
        println!("cargo:rustc-env=LARP_VERSION={version}");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut build = cc::Build::new();
    build
        .cpp(true)
        // The allocator shim catches std::bad_alloc inside the C boundary.
        // On MSVC unwind lock guards and owning locals on those paths.
        .flag_if_supported("/EHsc")
        .std("c++17")
        // Avoid MSVC 17.10+ constexpr std::mutex ABI break (0xc0000005 in MSVCP140.dll!_Mtx_lock
        // on machines with Visual C++ Redistributable < 14.40).
        .define("_DISABLE_CONSTEXPR_MUTEX_CONSTRUCTOR", None)
        .include("d3d12ma")
        .file("d3d12ma/D3D12MemAlloc.cpp")
        .file("d3d12ma/shim.cpp")
        .warnings(false)
        .compile("larp_d3d12ma");
    cc::Build::new()
        .file("d3d12ma/seh_guard.c")
        .warnings(false)
        .compile("larp_seh_guard");
}

/// The same search as `apps/larp/build.rs`.
fn dxc() -> PathBuf {
    if let Some(named) = std::env::var_os("DXC").filter(|d| !d.is_empty()) {
        return named.into();
    }
    #[cfg(windows)]
    {
        let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
            .into_iter()
            .flatten()
            .flatten()
            .map(|version| version.path().join("x64").join("dxc.exe"))
            .filter(|exe| exe.is_file())
            .collect();
        found.sort();
        if let Some(newest) = found.pop() {
            return newest;
        }
    }
    "dxc".into()
}

/// Output, shader (`ffx_frameinterpolation_<shader>.hlsl`), extra define.
const PASSES: [(&str, &str, Option<&str>); 4] = [
    ("disocclusion.dxil", "disocclusion_mask_pass", None),
    ("disocclusion-inverted.dxil", "disocclusion_mask_pass", Some("FFX_FRAMEINTERPOLATION_OPTION_INVERTED_DEPTH=1")),
    ("interpolation.dxil", "pass", None),
    ("interpolation-no-edge.dxil", "pass", Some("LARP_NO_EDGE_FADE=1")),
];

fn passes() {
    let fsr3 = Path::new(env!("CARGO_MANIFEST_DIR")).join("ffx/Kits/FidelityFX/framegeneration/fsr3");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    println!("cargo:rerun-if-changed=ffx");
    println!("cargo:rerun-if-env-changed=DXC");
    let compiler = dxc();
    let failed: Vec<String> = std::thread::scope(|scope| {
        let jobs: Vec<_> = PASSES
            .iter()
            .map(|&(name, shader, define)| {
                let (fsr3, to, compiler) = (&fsr3, out.join(name), &compiler);
                scope.spawn(move || compile(compiler, fsr3, shader, define, &to).map_err(|e| format!("{name}: {e}")))
            })
            .collect();
        jobs.into_iter().filter_map(|job| job.join().unwrap().err()).collect()
    });
    assert!(failed.is_empty(), "frame-interpolation passes:\n{}", failed.join("\n"));
}

fn compile(dxc: &Path, fsr3: &Path, shader: &str, define: Option<&str>, to: &Path) -> Result<(), String> {
    let mut command = Command::new(dxc);
    command.args(["-nologo", "-T", "cs_6_2", "-E", "CS", "-O3", "-HV", "2018", "-Qstrip_rootsignature"]);
    command.args(["-DFFX_GPU=1", "-DFFX_HLSL=1", "-DFFX_HALF=0"]);
    if let Some(define) = define {
        command.arg(format!("-D{define}"));
    }
    let run = command
        .arg("-I")
        .arg(fsr3.join("include/gpu"))
        .arg("-Fo")
        .arg(to)
        .arg(fsr3.join(format!("internal/shaders/ffx_frameinterpolation_{shader}.hlsl")))
        .output()
        .map_err(|e| format!("dxc ({}) did not start: {e}; name the compiler in DXC", dxc.display()))?;
    if !run.status.success() {
        return Err(String::from_utf8_lossy(&run.stderr).into_owned());
    }
    let bytes = std::fs::read(to).map_err(|e| format!("{}: {e}", to.display()))?;
    if bytes.get(..4) != Some(b"DXBC") {
        return Err("not a DXBC container".into());
    }
    if bytes[4..20].iter().all(|&b| b == 0) {
        return Err(format!("unsigned (zero checksum): no dxil.dll beside {}", dxc.display()));
    }
    Ok(())
}
