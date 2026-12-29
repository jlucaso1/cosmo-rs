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
    let (llvm, cpu, layout) = match arch {
        "aarch64" => (
            "aarch64-unknown-linux-musl",
            "generic",
            "e-m:e-i8:8:32-i16:16:32-i64:64-i128:128-n32:64-S128",
        ),
        _ => (
            "x86_64-unknown-linux-musl",
            "x86-64",
            "e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128",
        ),
    };
    format!(
        r#"{{
  "llvm-target": "{llvm}",
  "target-pointer-width": 64,
  "arch": "{arch}",
  "data-layout": "{layout}",
  "cpu": "{cpu}",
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
  "pre-link-args": {{ "gcc": ["-static", "-pg", "-mnop-mcount"] }},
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

fn build_one(arch: &str, opts: &BuildOpts, cosmocc: &Path) -> Result<PathBuf, String> {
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
    if let Some(example) = &opts.example {
        cmd.args(["--example", example]);
    }
    if let Some(bin) = &opts.bin {
        cmd.args(["--bin", bin]);
    }
    if let Some(features) = &opts.features {
        cmd.args(["--features", features]);
    }
    run(&mut cmd)?;
    let name = opts
        .example
        .clone()
        .or_else(|| opts.bin.clone())
        .unwrap_or_else(|| {
            // Default: package name from Cargo.toml, dashes kept.
            std::fs::read_to_string("Cargo.toml")
                .ok()
                .and_then(|s| {
                    s.lines()
                        .find(|l| l.trim_start().starts_with("name"))
                        .and_then(|l| l.split('"').nth(1).map(str::to_owned))
                })
                .unwrap_or_else(|| "app".into())
        });
    let sub = if opts.example.is_some() {
        "examples/"
    } else {
        ""
    };
    Ok(PathBuf::from(format!(
        "target/{arch}-unknown-linux-cosmo/release/{sub}{name}.com.dbg"
    )))
}

fn build(opts: &BuildOpts) -> Result<PathBuf, String> {
    let cosmocc = ensure_cosmocc()?;
    let dbg = build_one("x86_64", opts, &cosmocc)?;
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
        let dbg_arm = build_one("aarch64", opts, &cosmocc)?;
        apelink
            .arg("-l")
            .arg(cosmocc.join("bin/ape-aarch64.elf"))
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
    run(Command::new(cc).args(args))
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
    for block in msg.chunks_exact(64) {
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
}
