//! `cargo cosmo` — build a Rust crate as a Cosmopolitan APE binary.
//!
//! Consumer flow, no shell scripts:
//! ```text
//! cargo install --git https://github.com/jlucaso1/cosmo-rs cargo-cosmo
//! cargo cosmo init
//! cargo cosmo build [--fat] [--example NAME | --bin NAME]
//! cargo cosmo run [--example NAME | --bin NAME]
//! ```
//! cosmocc is downloaded once, checksum-verified and cached; `build-std`,
//! the target spec and `apelink` are handled internally. This binary also
//! acts as the rustc linker for the cosmo target (it forwards to cosmocc),
//! which is why the target spec can point at `cargo-cosmo` itself.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const COSMOCC_VERSION: &str = "4.0.2";
const COSMOCC_SHA256: &str = "85b8c37a406d862e656ad4ec14be9f6ce474c1b436b9615e91a55208aced3f44";
const NIGHTLY: &str = "nightly-2026-11-13";

fn target_spec(arch: &str) -> String {
    // Match the pinned nightly. On ARM, Darwin owns x18 and Cosmopolitan
    // keeps the thread pointer in x28. The profiling flags are x86-only.
    let (llvm, cpu, layout, features, link_args) = match arch {
        "aarch64" => (
            "aarch64-unknown-linux-musl",
            "generic",
            "e-m:e-p270:32:32-p271:32:32-p272:64:64-i8:8:32-i16:16:32-i64:64-i128:128-n32:64-S128-Fn32",
            "+v8a,+neon,+reserve-x18,+reserve-x28",
            r#""-static""#,
        ),
        _ => (
            "x86_64-unknown-linux-musl",
            "x86-64",
            "e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128",
            "",
            r#""-static", "-pg", "-mnop-mcount""#,
        ),
    };
    format!(
        r#"{{
  "llvm-target": "{llvm}",
  "target-pointer-width": 64,
  "arch": "{arch}",
  "data-layout": "{layout}",
  "cpu": "{cpu}",
  "features": "{features}",
  "os": "linux",
  "env": "musl",
  "panic-strategy": "abort",
  "requires-uwtable": false,
  "dynamic-linking": false,
  "executables": true,
  "exe-suffix": ".com.dbg",
  "emit-debug-gdb-scripts": false,
  "crt-static-default": true,
  "crt-static-respected": true,
  "linker-is-gnu": true,
  "has-rpath": false,
  "has-thread-local": false,
  "trap-unreachable": true,
  "position-independent-executables": false,
  "static-position-independent-executables": false,
  "relocation-model": "static",
  "disable-redzone": true,
  "frame-pointer": "always",
  "requires-lto": false,
  "eh-frame-header": false,
  "no-default-libraries": true,
  "max-atomic-width": 64,
  "linker-flavor": "gcc",
  "linker": "cargo-cosmo",
  "pre-link-args": {{ "gcc": [{link_args}] }},
  "stack-probes": {{ "kind": "none" }},
  "target-family": ["unix"]
}}"#
    )
}

fn cache_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("COSMO_CACHE_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".cache/cosmo-rs")
}

fn run(cmd: &mut Command) -> Result<(), String> {
    let status = cmd.status().map_err(|e| format!("spawn {cmd:?}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{cmd:?} exited with {status}"))
    }
}

/// Download (once), checksum-verify and unpack the pinned cosmocc.
fn ensure_cosmocc() -> Result<PathBuf, String> {
    let cache = cache_dir();
    let dest = cache.join(format!("cosmocc-{COSMOCC_VERSION}"));
    if dest.join("bin/apelink").exists() || dest.join("bin/apelink.exe").exists() {
        return Ok(dest);
    }
    std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
    let zip = cache.join(format!("cosmocc-{COSMOCC_VERSION}.zip"));
    if !zip.exists() {
        let url = format!(
            "https://github.com/jart/cosmopolitan/releases/download/{COSMOCC_VERSION}/cosmocc-{COSMOCC_VERSION}.zip"
        );
        println!(
            "downloading cosmocc {COSMOCC_VERSION} (one time, cached in {})",
            cache.display()
        );
        run(Command::new("curl").args(["-fL", &url, "-o"]).arg(&zip))?;
    }
    let digest = sha256_hex(&std::fs::read(&zip).map_err(|e| e.to_string())?);
    if digest != COSMOCC_SHA256 {
        return Err(format!(
            "cosmocc checksum mismatch: got {digest}, want {COSMOCC_SHA256}; delete {} and retry",
            zip.display()
        ));
    }
    std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    // unzip is present on Linux/macOS; bsdtar covers the rest.
    if run(Command::new("unzip")
        .args(["-q", "-o"])
        .arg(&zip)
        .arg("-d")
        .arg(&dest))
    .is_err()
    {
        run(Command::new("tar")
            .arg("-xf")
            .arg(&zip)
            .arg("-C")
            .arg(&dest))?;
    }
    Ok(dest)
}

fn init() -> Result<(), String> {
    let cargo_dir = Path::new(".cargo");
    std::fs::create_dir_all(cargo_dir).map_err(|e| e.to_string())?;
    let config = cargo_dir.join("config.toml");
    if !config.exists() {
        std::fs::write(
            &config,
            "# Written by `cargo cosmo init`. The APE build itself is driven\n\
             # by `cargo cosmo build`; nothing else to configure.\n",
        )
        .map_err(|e| e.to_string())?;
        println!("wrote {}", config.display());
    }
    let targets = Path::new("targets");
    std::fs::create_dir_all(targets).map_err(|e| e.to_string())?;
    for arch in ["x86_64", "aarch64"] {
        let spec = targets.join(format!("{arch}-unknown-linux-cosmo.json"));
        std::fs::write(&spec, target_spec(arch)).map_err(|e| e.to_string())?;
        println!("wrote {}", spec.display());
    }
    println!("next: cargo cosmo build");
    Ok(())
}

struct BuildOpts {
    fat: bool,
    example: Option<String>,
    bin: Option<String>,
    features: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Bin(String),
    Example(String),
}

impl Target {
    fn name(&self) -> &str {
        match self {
            Target::Bin(n) | Target::Example(n) => n,
        }
    }
    fn flag(&self) -> &'static str {
        match self {
            Target::Bin(_) => "--bin",
            Target::Example(_) => "--example",
        }
    }
}

/// Discover bin/example targets of the default workspace members via
/// `cargo metadata`, so a library crate never compiles std only to fail
/// in apelink on a binary that does not exist.
fn discover_targets() -> Result<Vec<Target>, String> {
    let out = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .output()
        .map_err(|e| format!("cargo metadata: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(parse_targets(&text))
}

/// Minimal extraction from cargo metadata JSON: default members first,
/// then each package's targets with their kinds. Dependency-free by design.
fn parse_targets(json: &str) -> Vec<Target> {
    let defaults = json_array_strings(json, "\"workspace_default_members\"");
    let mut targets = Vec::new();
    let mut search_from = 0;
    while let Some(rel) = json[search_from..].find("\"targets\":[") {
        let at = search_from + rel;
        let section_start = at + "\"targets\":[".len();
        let section = json[section_start..]
            .split("],\"features\"")
            .next()
            .unwrap_or("");
        // Package id is the last "id":"..." before its targets; only
        // default workspace members contribute targets.
        let id = json[..at]
            .rfind("\"id\":\"")
            .map(|i| json[i + 6..].split('"').next().unwrap_or(""));
        if defaults.is_empty() || id.is_some_and(|id| defaults.iter().any(|d| d == id)) {
            // Each target object is {"kind":["..."],...,"name":"..."}.
            for obj in section.split("{\"kind\":[\"").skip(1) {
                let kind = obj.split('"').next().unwrap_or("");
                let Some(name_at) = obj.find("\"name\":\"") else {
                    continue;
                };
                let name = obj[name_at + 8..].split('"').next().unwrap_or("");
                match kind {
                    "bin" => targets.push(Target::Bin(name.to_owned())),
                    "example" => targets.push(Target::Example(name.to_owned())),
                    _ => {}
                }
            }
        }
        search_from = section_start;
    }
    targets
}

fn json_array_strings(json: &str, key: &str) -> Vec<String> {
    let Some(at) = json.find(key) else {
        return Vec::new();
    };
    let rest = &json[at + key.len()..];
    let Some(open) = rest.find('[') else {
        return Vec::new();
    };
    let Some(close) = rest[open..].find(']') else {
        return Vec::new();
    };
    rest[open + 1..open + close]
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

fn select_target(opts: &BuildOpts, available: &[Target]) -> Result<Target, String> {
    let listing = if available.is_empty() {
        "none".to_owned()
    } else {
        available
            .iter()
            .map(|t| format!("{} {}", t.flag(), t.name()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if let Some(bin) = &opts.bin {
        return available
            .iter()
            .find(|t| matches!(t, Target::Bin(n) if n == bin))
            .cloned()
            .ok_or_else(|| format!("no bin target `{bin}`; available: {listing}"));
    }
    if let Some(example) = &opts.example {
        return available
            .iter()
            .find(|t| matches!(t, Target::Example(n) if n == example))
            .cloned()
            .ok_or_else(|| format!("no example target `{example}`; available: {listing}"));
    }
    let bins: Vec<&Target> = available
        .iter()
        .filter(|t| matches!(t, Target::Bin(_)))
        .collect();
    if bins.len() == 1 {
        return Ok(bins[0].clone());
    }
    if bins.is_empty() {
        let examples: Vec<&Target> = available
            .iter()
            .filter(|t| matches!(t, Target::Example(_)))
            .collect();
        if examples.len() == 1 {
            return Ok(examples[0].clone());
        }
    }
    Err(format!(
        "no default target: this crate has no sole bin (or sole example); pick one with --bin/--example. Available: {listing}"
    ))
}

fn build_one(
    arch: &str,
    opts: &BuildOpts,
    target: &Target,
    cosmocc: &Path,
) -> Result<PathBuf, String> {
    let spec = PathBuf::from(format!("targets/{arch}-unknown-linux-cosmo.json"));
    if !spec.exists() {
        std::fs::create_dir_all("targets").map_err(|e| e.to_string())?;
        std::fs::write(&spec, target_spec(arch)).map_err(|e| e.to_string())?;
    }
    let mut cmd = Command::new("cargo");
    cmd.arg(format!("+{NIGHTLY}"))
        .args([
            "build",
            "--release",
            "-Z",
            "build-std=std,panic_abort",
            "-Z",
            "json-target-spec",
        ])
        .arg("--target")
        .arg(&spec)
        .env("COSMO", cosmocc)
        .env("COSMO_ARCH", arch)
        // strip=none: cosmocc's linker needs the ELF symbol table.
        .env("RUSTFLAGS", "--cfg cosmo -C strip=none");
    cmd.args([target.flag(), target.name()]);
    if let Some(features) = &opts.features {
        cmd.args(["--features", features]);
    }
    run(&mut cmd)?;
    let name = target.name();
    let sub = if matches!(target, Target::Example(_)) {
        "examples/"
    } else {
        ""
    };
    Ok(PathBuf::from(format!(
        "target/{arch}-unknown-linux-cosmo/release/{sub}{name}.com.dbg"
    )))
}

fn build(opts: &BuildOpts) -> Result<PathBuf, String> {
    let target = select_target(opts, &discover_targets()?)?;
    let cosmocc = ensure_cosmocc()?;
    let dbg = build_one("x86_64", opts, &target, &cosmocc)?;
    if !dbg.exists() {
        return Err(format!(
            "cargo build did not produce {}; not running apelink",
            dbg.display()
        ));
    }
    let name = dbg
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("app.com.dbg")
        .trim_end_matches(".com.dbg")
        .to_owned();
    let out_dir = Path::new("target/cosmo");
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let out = out_dir.join(format!("{name}.com"));
    let mut apelink = Command::new(cosmocc.join("bin/apelink"));
    apelink
        .arg("-o")
        .arg(&out)
        .arg("-l")
        .arg(cosmocc.join("bin/ape-x86_64.elf"));
    if opts.fat {
        let dbg_arm = build_one("aarch64", opts, &target, &cosmocc)?;
        if !dbg_arm.exists() {
            return Err(format!(
                "cargo build did not produce {}; not running apelink",
                dbg_arm.display()
            ));
        }
        apelink
            .arg("-l")
            .arg(cosmocc.join("bin/ape-aarch64.elf"))
            .arg("-M")
            .arg(cosmocc.join("bin/ape-m1.c"))
            .arg(&dbg)
            .arg(&dbg_arm);
    } else {
        apelink.arg(&dbg);
    }
    // apelink is itself an APE: without binfmt_misc the kernel refuses a
    // direct exec, so go through sh on Unix (the APE polyglot header).
    if cfg!(windows) {
        run(&mut apelink)?;
    } else {
        let mut via_sh = Command::new("sh");
        via_sh
            .arg(cosmocc.join("bin/apelink"))
            .args(apelink.get_args());
        run(&mut via_sh)?;
    }
    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    println!("APE: {} ({size} bytes)", out.display());
    Ok(out)
}

/// Linker mode: rustc invoked us with object files; forward to cosmocc.
fn linker_mode(args: &[String]) -> Result<(), String> {
    let cosmocc =
        std::env::var("COSMO").map_err(|_| "COSMO not set (run via cargo cosmo build)")?;
    let arch = std::env::var("COSMO_ARCH").unwrap_or_else(|_| "x86_64".into());
    let cc = PathBuf::from(cosmocc).join(format!("bin/{arch}-unknown-cosmo-cc"));
    let mut linker = Command::new(cc);
    // Linux binfmt_misc may hand cosmocc's MZ helpers to Wine. Keep the
    // linker headless and leave explicit Wine diagnostics intact.
    if cfg!(target_os = "linux") {
        linker.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
        if std::env::var_os("WINEDEBUG").is_none() {
            linker.env("WINEDEBUG", "-all");
        }
    }
    run(linker.args(args))
}

fn parse_opts(args: &[String]) -> BuildOpts {
    let mut opts = BuildOpts {
        fat: false,
        example: None,
        bin: None,
        features: None,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--fat" => opts.fat = true,
            "--example" => opts.example = it.next().cloned(),
            "--bin" => opts.bin = it.next().cloned(),
            "--features" => opts.features = it.next().cloned(),
            _ => {}
        }
    }
    opts
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `cargo cosmo ...` passes "cosmo" as first arg; linker invocations
    // start with flags/object paths instead.
    let result = match args.first().map(String::as_str) {
        Some("cosmo") => match args.get(1).map(String::as_str) {
            Some("init") => init(),
            Some("build") => build(&parse_opts(&args[2..])).map(|_| ()),
            Some("run") => build(&parse_opts(&args[2..])).and_then(|out| {
                if cfg!(windows) {
                    run(&mut Command::new(out))
                } else {
                    run(Command::new("sh").arg(out))
                }
            }),
            _ => Err("usage: cargo cosmo <init|build|run> [--fat] [--example NAME|--bin NAME] [--features F]".into()),
        },
        _ => linker_mode(&args),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("cargo-cosmo: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Minimal SHA-256, so the tool stays dependency-free.
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (hi, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *hi = hi.wrapping_add(v);
        }
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn spec_names_linker() {
        assert!(target_spec("x86_64").contains("\"linker\": \"cargo-cosmo\""));
        assert!(target_spec("aarch64").contains("aarch64-unknown-linux-musl"));
    }

    #[test]
    fn arm_target_reserves_host_and_tls_registers_without_x86_flags() {
        let arm = target_spec("aarch64");
        assert!(arm.contains("+reserve-x18"));
        assert!(arm.contains("+reserve-x28"));
        assert!(!arm.contains("-mnop-mcount"));
        assert!(target_spec("x86_64").contains("-mnop-mcount"));
    }
}

#[cfg(test)]
mod target_tests {
    use super::*;

    fn opts() -> BuildOpts {
        BuildOpts {
            fat: false,
            example: None,
            bin: None,
            features: None,
        }
    }

    #[test]
    fn library_crate_defaults_to_sole_example() {
        let available = vec![Target::Example("hello".into())];
        assert_eq!(select_target(&opts(), &available).unwrap(), available[0]);
    }

    #[test]
    fn sole_bin_wins_over_examples() {
        let available = vec![Target::Bin("app".into()), Target::Example("demo".into())];
        assert_eq!(select_target(&opts(), &available).unwrap(), available[0]);
    }

    #[test]
    fn no_target_errors_with_listing() {
        let err = select_target(&opts(), &[]).unwrap_err();
        assert!(err.contains("Available: none"), "{err}");
    }

    #[test]
    fn unknown_explicit_target_errors_with_listing() {
        let mut o = opts();
        o.bin = Some("nope".into());
        let err = select_target(&o, &[Target::Example("hello".into())]).unwrap_err();
        assert!(err.contains("--example hello"), "{err}");
    }

    #[test]
    fn parse_targets_respects_default_members() {
        let json = r#"{"packages":[{"name":"lib","id":"path+file:///x#0.1.0","targets":[{"kind":["lib"],"name":"lib"},{"kind":["example"],"name":"hello"}],"features":{}},{"name":"tool","id":"path+file:///x/tool#0.1.0","targets":[{"kind":["bin"],"name":"tool"}],"features":{}}],"workspace_default_members":["path+file:///x#0.1.0"]}"#;
        assert_eq!(parse_targets(json), vec![Target::Example("hello".into())]);
    }
}
