// tests/secrets.rs
use roolify::secrets::SecretKey;
use std::os::unix::fs::PermissionsExt;

#[test]
fn round_trips_awkward_values() {
    let dir = tempfile::tempdir().unwrap();
    let key = SecretKey::load_or_create(&dir.path().join("secret.key")).unwrap();
    for v in [
        "",
        "a=b=c",
        "line1\nline2",
        "\"quoted\" 'single'",
        "ünïcödé 🚀",
    ] {
        assert_eq!(key.open(&key.seal(v)).unwrap(), v);
    }
}

#[test]
fn same_plaintext_seals_differently() {
    let dir = tempfile::tempdir().unwrap();
    let key = SecretKey::load_or_create(&dir.path().join("secret.key")).unwrap();
    assert_ne!(key.seal("x"), key.seal("x"));
}

#[test]
fn tampering_and_wrong_key_fail() {
    let dir = tempfile::tempdir().unwrap();
    let a = SecretKey::load_or_create(&dir.path().join("a.key")).unwrap();
    let b = SecretKey::load_or_create(&dir.path().join("b.key")).unwrap();
    let mut sealed = a.seal("secret");
    assert!(b.open(&sealed).is_err());
    let last = sealed.len() - 1;
    sealed[last] ^= 1;
    assert!(a.open(&sealed).is_err());
}

#[test]
fn creates_key_with_mode_0600_and_rejects_loose_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("secret.key");
    SecretKey::load_or_create(&path).unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(meta.len(), 32);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(SecretKey::load_or_create(&path).is_err());
}

#[test]
fn reloading_the_same_file_opens_old_values() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("secret.key");
    let sealed = SecretKey::load_or_create(&path).unwrap().seal("v");
    assert_eq!(
        SecretKey::load_or_create(&path)
            .unwrap()
            .open(&sealed)
            .unwrap(),
        "v"
    );
}

#[test]
fn load_never_creates_a_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("secret.key");
    assert!(SecretKey::load(&path).is_err());
    assert!(!path.exists(), "a read path must not write a new key");
    let made = SecretKey::load_or_create(&path).unwrap();
    let loaded = SecretKey::load(&path).unwrap();
    assert_eq!(loaded.open(&made.seal("x")).unwrap(), "x");
}

#[test]
fn derived_keys_follow_the_key_the_salt_and_the_purpose() {
    let a = SecretKey::from_bytes(&[7u8; 32]).unwrap();
    let b = SecretKey::from_bytes(&[8u8; 32]).unwrap();
    let k = a.hkdf(b"salt", "backups");
    assert_eq!(k, a.hkdf(b"salt", "backups"));
    assert_ne!(k, a.hkdf(b"salt", "other"));
    assert_ne!(k, a.hkdf(b"pepper", "backups"));
    assert_ne!(k, b.hkdf(b"salt", "backups"));
    assert_ne!(k, [7u8; 32]);
    assert!(SecretKey::from_bytes(&[7u8; 31]).is_err());
}
