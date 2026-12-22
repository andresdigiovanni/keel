use common::TempDir;
use keel::keel_home::{ensure_extension, keel_home, pi_check};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

mod common;

// The env-var tests share KEEL_HOME, so they must not run concurrently.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn tempdir_with() -> TempDir {
    TempDir::new()
}

/// Writes a fake `pi` executable that prints `version` on `--version`.
fn fake_pi(dir: &Path, name: &str, version: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\necho {version}\n")).expect("write fake pi");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod fake pi");
    path
}

#[test]
fn home_respects_env_and_creates_dir() {
    let _guard = ENV_LOCK.lock().unwrap();
    let tmp = tempdir_with();
    unsafe { std::env::set_var("KEEL_HOME", tmp.as_ref().join("k")) };
    let home = keel_home().unwrap();
    assert!(home.is_dir());
    assert_eq!(home, tmp.as_ref().join("k"));
    unsafe { std::env::remove_var("KEEL_HOME") };
}

#[test]
fn extension_is_written_and_stable() {
    let _guard = ENV_LOCK.lock().unwrap();
    let tmp = tempdir_with();
    unsafe { std::env::set_var("KEEL_HOME", tmp.as_ref().join("k")) };
    let p1 = ensure_extension(&keel_home().unwrap()).unwrap();
    let p2 = ensure_extension(&keel_home().unwrap()).unwrap();
    assert_eq!(p1, p2);
    assert!(p1.to_string_lossy().contains("keel-"));
    let body = std::fs::read_to_string(&p1).unwrap();
    assert!(body.contains("keel_submit"));
    unsafe { std::env::remove_var("KEEL_HOME") };
}

#[test]
fn agents_starting_together_on_a_fresh_home_all_get_the_extension() {
    // Parallel agent steps (foreach items, independent branches) each
    // install the extension before launching pi.
    for _ in 0..20 {
        let tmp = tempdir_with();
        let home = tmp.as_ref().to_path_buf();
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|s| {
            let installs: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        ensure_extension(&home)
                    })
                })
                .collect();
            for install in installs {
                let path = install.join().unwrap().unwrap();
                assert!(
                    std::fs::read_to_string(path)
                        .unwrap()
                        .contains("keel_submit")
                );
            }
        });
    }
}

#[test]
fn pi_check_accepts_required_version_and_newer() {
    let tmp = tempdir_with();
    let pi = fake_pi(tmp.as_ref(), "pi-ok", "1.7.0");
    assert_eq!(pi_check(Some(&pi)).unwrap(), "1.7.0");
    let pi = fake_pi(tmp.as_ref(), "pi-new", "2.3.1");
    assert_eq!(pi_check(Some(&pi)).unwrap(), "2.3.1");
}

#[test]
fn pi_check_rejects_older_version_with_exact_message() {
    let tmp = tempdir_with();
    let pi = fake_pi(tmp.as_ref(), "pi-old", "1.6.9");
    let err = pi_check(Some(&pi)).unwrap_err().to_string();
    assert_eq!(err, "pi >= 1.7.0 required, found 1.6.9");
}

#[test]
fn pi_check_says_what_binary_did_not_run_and_why() {
    let tmp = tempdir_with();
    let err = pi_check(Some(&tmp.as_ref().join("no-such-pi"))).unwrap_err();
    let err = format!("{err:#}");
    assert!(err.contains("no-such-pi: "), "unexpected message: {err}");
    assert!(err.contains("os error"), "unexpected message: {err}");
}
