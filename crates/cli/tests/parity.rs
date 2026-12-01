//! Parity of `astro-stack stack` with the Python prototype (PLAN.md "Testing").
//!
//! - `ci_batch_matches_python`: the CI batch (`scripts/fetch_ci_data.sh` puts it in
//!   testdata/ci). Skipped when the data is missing, unless ASTRO_REQUIRE_CI_DATA is set (CI).
//! - Full-size batches against testdata/*/reference/, run locally:
//!   `cargo test --release -p cli -- --ignored`
//!
//! Bars: the matte is held to the Python-vs-Python bars (mean |diff| < 1e-3, < 0.01% of pixels
//! off by > 0.1); the composite's p99 |diff| per region with headroom over what was measured.

use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn astro_stack(args: &[&str]) -> std::process::Output {
    let out = Command::new(env!("CARGO_BIN_EXE_astro-stack")).args(args).output().expect("run astro-stack");
    eprintln!(
        "$ astro-stack {}\n{}{}",
        args.join(" "),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

/// Stack `inputs` into a temporary folder and run the parity check against `reference`.
fn stack_and_compare(inputs: &[String], reference: &Path, prefix: &str, p99_sky: f32, p99_ground: f32) {
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join(format!("{prefix}.tif"));
    let mut args: Vec<&str> = inputs.iter().map(String::as_str).collect();
    let out_s = out.to_string_lossy().into_owned();
    args.extend(["-o", &out_s, "--parts"]);
    let mut full = vec!["stack"];
    full.extend(args);
    assert!(astro_stack(&full).status.success(), "stack failed");
    let result = tmp.path().join(prefix).to_string_lossy().into_owned();
    let (sky, ground) = (p99_sky.to_string(), p99_ground.to_string());
    let r = astro_stack(&[
        "parity",
        &result,
        &reference.to_string_lossy(),
        "--max-p99-sky",
        &sky,
        "--max-p99-ground",
        &ground,
    ]);
    assert!(r.status.success(), "parity bars missed");
}

#[test]
fn ci_batch_matches_python() {
    let d = workspace().join("testdata/ci");
    if !d.join("frames").is_dir() {
        if std::env::var_os("ASTRO_REQUIRE_CI_DATA").is_some() {
            panic!("CI data missing: run scripts/fetch_ci_data.sh");
        }
        eprintln!("skipped: no testdata/ci (run scripts/fetch_ci_data.sh)");
        return;
    }
    let mut frames: Vec<String> = std::fs::read_dir(d.join("frames"))
        .unwrap()
        .map(|e| e.unwrap().path().to_string_lossy().into_owned())
        .filter(|p| p.ends_with(".tif"))
        .collect();
    frames.sort();
    // measured: p99 8.9e-5 (sky), 2.2e-3 (ground: weakly conditioned ground ECC on this crop)
    stack_and_compare(&frames, &d.join("reference/A7400627-mwstack"), "A7400627-mwstack", 5e-4, 5e-3);
}

fn full_size(batch: &str, reference: &str, p99_sky: f32, p99_ground: f32) {
    let dir = workspace().join("testdata").join(batch).join("dxo-dng");
    assert!(dir.is_dir(), "{} missing (see testdata/README.md)", dir.display());
    let prefix = Path::new(reference).file_name().unwrap().to_string_lossy().into_owned();
    stack_and_compare(
        &[dir.to_string_lossy().into_owned()],
        &workspace().join("testdata").join(batch).join(reference),
        &prefix,
        p99_sky,
        p99_ground,
    );
}

#[test]
#[ignore = "full size, needs testdata/batch03b"]
fn batch03b_matches_reference() {
    // measured: p99 4.1e-5 / 3.3e-5
    full_size("batch03b", "reference/A7400472_stacked", 2e-4, 2e-4);
}

#[test]
#[ignore = "full size, needs testdata/batch06a"]
fn batch06a_matches_reference() {
    // measured against the regenerated reference: p99 8.2e-5 / 1.1e-4
    full_size("batch06a", "reference/A7400513-mwstack", 4e-4, 5e-4);
}
