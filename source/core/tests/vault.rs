use std::path::PathBuf;
use stitchup_core::error::ErrorCode;
use stitchup_core::vault;

const PW: &str = "pióro i kałamarz";

fn png(n: u8) -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    v.extend((0..3000u32).map(|i| (i * 7 % 251) as u8 ^ n));
    v
}

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Tmp {
    fn new(tag: &str) -> Self {
        let d = std::env::temp_dir().join(format!("stitchup-vault-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        Tmp(d)
    }
    fn file(&self) -> PathBuf {
        self.0.join("sub").join("Signatures.vault")
    }
}

fn names(p: &std::path::Path, k: &vault::VaultKey) -> Vec<String> {
    let mut v: Vec<String> = vault::list(p, k).unwrap().into_iter().map(|e| e.name).collect();
    v.sort();
    v
}

fn err<T>(r: Result<T, stitchup_core::error::EngineError>) -> ErrorCode {
    match r {
        Ok(_) => panic!("should have failed"),
        Err(e) => e.code,
    }
}

#[test]
fn stores_renames_deletes_and_hides_everything() {
    let t = Tmp::new("basic");
    let p = t.file();
    assert!(!vault::exists(&p));
    assert_eq!(err(vault::create(&p, "short")), ErrorCode::ValidationFailed);
    let k = vault::create(&p, PW).unwrap();
    let empty = std::fs::metadata(&p).unwrap().len();
    let a = vault::add(&p, &k, " Jan Kowalski ", &png(1), None).unwrap();
    vault::add(&p, &k, "Initials", &png(2), None).unwrap();
    assert_eq!(std::fs::metadata(&p).unwrap().len(), empty, "the size doesn't tell how many there are");
    assert_eq!(names(&p, &k), ["Initials", "Jan Kowalski"]);
    assert_eq!(vault::get(&p, &k, &a).unwrap(), png(1));
    let raw = std::fs::read(&p).unwrap();
    for needle in [&b"Kowalski"[..], b"iVBORw0KGgo", b"signatures", a.as_bytes()] {
        assert!(!raw.windows(needle.len()).any(|w| w == needle), "readable in the file");
    }
    vault::rename(&p, &k, &a, "J. Kowalski").unwrap();
    assert_eq!(names(&p, &k), ["Initials", "J. Kowalski"]);
    vault::delete(&p, &k, &a).unwrap();
    assert_eq!(names(&p, &k), ["Initials"]);
    assert_eq!(err(vault::get(&p, &k, &a)), ErrorCode::ValidationFailed);
    // Gone from the previous copy too.
    std::fs::copy(vault::backup_of(&p), t.0.join("b.vault")).unwrap();
    let (bk, _) = vault::unlock(&t.0.join("b.vault"), PW).unwrap();
    assert_eq!(names(&t.0.join("b.vault"), &bk), ["Initials"]);
    assert_eq!(err(vault::create(&p, PW)), ErrorCode::ValidationFailed);
    assert!(vault::add(&p, &k, "x", b"GIF89a", None).is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn wrong_password_and_password_change() {
    let t = Tmp::new("pw");
    let p = t.file();
    let k = vault::create(&p, PW).unwrap();
    vault::add(&p, &k, "One", &png(1), None).unwrap();
    assert_eq!(err(vault::unlock(&p, "not the password")), ErrorCode::PermissionDenied);
    let before = std::fs::read(&p).unwrap();
    assert_eq!(err(vault::change_password(&p, "not the password", "another one")), ErrorCode::PermissionDenied);
    assert_eq!(err(vault::change_password(&p, PW, "tiny")), ErrorCode::ValidationFailed);
    assert_eq!(std::fs::read(&p).unwrap(), before, "nothing changed");
    let k2 = vault::change_password(&p, PW, "another one").unwrap();
    assert_eq!(names(&p, &k2), ["One"]);
    // The old password and an already opened old key no longer work, nor does
    // the old password on the previous copy.
    assert_eq!(err(vault::unlock(&p, PW)), ErrorCode::PermissionDenied);
    assert!(vault::add(&p, &k, "Two", &png(2), None).is_err());
    assert_eq!(names(&p, &vault::unlock(&p, "another one").unwrap().0), ["One"]);
}

#[test]
fn a_damaged_vault_comes_back_from_the_previous_copy() {
    let t = Tmp::new("damage");
    let p = t.file();
    let k = vault::create(&p, PW).unwrap();
    vault::add(&p, &k, "One", &png(1), None).unwrap();
    vault::add(&p, &k, "Two", &png(2), None).unwrap();
    let good = std::fs::read(&p).unwrap();
    for at in [0, 17, 21, 30, 45, 60, good.len() - 1] {
        let mut bad = good.clone();
        bad[at] ^= 0x40;
        std::fs::write(&p, &bad).unwrap();
        assert!(vault::list(&p, &k).is_err(), "a changed byte at {at} is noticed");
    }
    let mut cut = good.clone();
    cut.truncate(1000);
    std::fs::write(&p, &cut).unwrap();
    assert!(vault::unlock(&p, "not the password").is_err());
    assert_eq!(std::fs::read(&p).unwrap(), cut, "a wrong password changes nothing");
    let (k, back) = vault::unlock(&p, PW).unwrap();
    assert!(back);
    assert_eq!(names(&p, &k), ["One"], "the copy from before the last change");
    let kept = std::fs::read_dir(p.parent().unwrap()).unwrap().flatten().any(|e| e.file_name().to_string_lossy().contains(".damaged-"));
    assert!(kept, "the damaged file is kept");
    // The main file is missing altogether.
    std::fs::remove_file(&p).unwrap();
    assert!(vault::exists(&p));
    assert!(vault::unlock(&p, PW).unwrap().1);
}

#[test]
fn backup_restore_merge_and_start_again() {
    let t = Tmp::new("backup");
    let p = t.file();
    let k = vault::create(&p, PW).unwrap();
    vault::add(&p, &k, "One", &png(1), None).unwrap();
    let copy = vault::export(&p, &k).unwrap();
    vault::add(&p, &k, "Two", &png(2), None).unwrap();
    assert!(vault::restore(&p, &copy, PW).is_err(), "never over an existing vault");
    let aside = vault::set_aside(&p).unwrap();
    assert!(!vault::exists(&p) && aside.exists());
    assert_eq!(names(&aside, &vault::unlock(&aside, PW).unwrap().0), ["One", "Two"], "still opens");

    let q = t.0.join("other").join("Signatures.vault");
    assert_eq!(err(vault::restore(&q, &copy, "not the password")), ErrorCode::PermissionDenied);
    assert!(vault::restore(&q, b"something else", PW).is_err() && !vault::exists(&q));
    let k = vault::restore(&q, &copy, PW).unwrap();
    assert_eq!(names(&q, &k), ["One"]);

    let k = vault::create(&p, "a different one").unwrap();
    vault::add(&p, &k, "Three", &png(3), None).unwrap();
    assert_eq!(vault::merge(&p, &k, &copy, PW).unwrap(), 1);
    assert_eq!(vault::merge(&p, &k, &copy, PW).unwrap(), 0, "not twice");
    assert_eq!(names(&p, &k), ["One", "Three"]);
}

#[test]
fn two_windows_adding_at_once_lose_nothing() {
    let t = Tmp::new("two");
    let p = t.file();
    vault::create(&p, PW).unwrap();
    let hs: Vec<_> = (0..4u8)
        .map(|w| {
            let p = p.clone();
            std::thread::spawn(move || {
                let k = vault::unlock(&p, PW).unwrap().0;
                for i in 0..5u8 {
                    vault::add(&p, &k, &format!("{w}-{i}"), &png(w * 10 + i), None).unwrap();
                }
            })
        })
        .collect();
    hs.into_iter().for_each(|h| h.join().unwrap());
    let k = vault::unlock(&p, PW).unwrap().0;
    assert_eq!(names(&p, &k).len(), 20);
}
