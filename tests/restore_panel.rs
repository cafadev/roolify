//! Restoring the panel on a fresh server from its S3 backup and recovery key.
use base64::Engine as _;
use roolify::backup::{self, PanelRestore};

fn key_b64() -> String {
    base64::engine::general_purpose::STANDARD.encode([7u8; 32])
}

async fn bucket() -> opendal::Operator {
    let op = opendal::Operator::new(opendal::services::Memory::default()).unwrap();
    op.write("roolify/panel/3/roolify.db", b"old".to_vec())
        .await
        .unwrap();
    op.write("roolify/panel/12/roolify.db", b"newest".to_vec())
        .await
        .unwrap();
    op.write("roolify/blog/40/dump", b"app".to_vec())
        .await
        .unwrap();
    op
}

fn plan(dir: &std::path::Path) -> PanelRestore {
    PanelRestore {
        db_path: dir.join("roolify.db"),
        data_dir: dir.to_path_buf(),
        recovery_key: key_b64(),
        from: None,
        has_data: false,
        force: false,
        // The bucket above holds backups made before encryption.
        allow_unencrypted: true,
    }
}

#[tokio::test]
async fn restores_the_newest_panel_backup_and_the_key() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("roolify.db"), "fresh").unwrap();
    std::fs::write(dir.path().join("roolify.db-wal"), "stale").unwrap();
    let id = backup::restore_panel(&bucket().await, &plan(dir.path()))
        .await
        .unwrap();
    assert_eq!(id, "12");
    assert_eq!(
        std::fs::read(dir.path().join("roolify.db")).unwrap(),
        b"newest"
    );
    // What was there stays beside it, in case the recovery key was wrong.
    assert_eq!(
        std::fs::read(dir.path().join("roolify.db.old")).unwrap(),
        b"fresh"
    );
    assert!(!dir.path().join("roolify.db-wal").exists());
    let key = dir.path().join("secret.key");
    assert_eq!(std::fs::read(&key).unwrap(), [7u8; 32]);
    assert_eq!(
        std::fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[tokio::test]
async fn a_chosen_backup_and_the_refusals() {
    let dir = tempfile::tempdir().unwrap();
    let op = bucket().await;
    let mut p = plan(dir.path());
    p.from = Some("3".into());
    assert_eq!(backup::restore_panel(&op, &p).await.unwrap(), "3");
    assert_eq!(
        std::fs::read(dir.path().join("roolify.db")).unwrap(),
        b"old"
    );

    // A panel that already has apps is not overwritten unless forced.
    p.has_data = true;
    let err = backup::restore_panel(&op, &p)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("force:true"), "{err}");
    p.force = true;
    assert!(backup::restore_panel(&op, &p).await.is_ok());

    let mut bad = plan(dir.path());
    bad.recovery_key = "c2hvcnQ=".into();
    let err = backup::restore_panel(&op, &bad)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("32 bytes"), "{err}");

    let mut missing = plan(dir.path());
    missing.from = Some("99".into());
    assert!(backup::restore_panel(&op, &missing).await.is_err());

    let empty = opendal::Operator::new(opendal::services::Memory::default()).unwrap();
    let err = backup::restore_panel(&empty, &plan(dir.path()))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("no panel backup"), "{err}");
}

/// A bucket whose panel backup 20 was sealed under `key`.
async fn sealed_bucket(key: [u8; 32], dir: &std::path::Path) -> opendal::Operator {
    let op = opendal::Operator::new(opendal::services::Memory::default()).unwrap();
    let file = dir.join("upload");
    std::fs::write(&file, "SQLite sealed").unwrap();
    let seal = backup::BackupKey::new(&roolify::secrets::SecretKey::from_bytes(&key).unwrap());
    backup::put(&op, "roolify/panel/20/roolify.db", &file, &seal)
        .await
        .unwrap();
    op
}

#[tokio::test]
async fn an_encrypted_panel_backup_opens_with_the_recovery_key_only() {
    let dir = tempfile::tempdir().unwrap();
    let op = sealed_bucket([7u8; 32], dir.path()).await;
    let mut p = plan(dir.path());
    p.allow_unencrypted = false;
    assert_eq!(backup::restore_panel(&op, &p).await.unwrap(), "20");
    assert_eq!(
        std::fs::read(dir.path().join("roolify.db")).unwrap(),
        b"SQLite sealed"
    );
}

#[tokio::test]
async fn a_wrong_recovery_key_or_a_plaintext_backup_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("roolify.db"), "fresh").unwrap();
    let op = sealed_bucket([9u8; 32], dir.path()).await;
    let err = backup::restore_panel(&op, &plan(dir.path()))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("could not be decrypted"), "{err}");
    assert_eq!(
        std::fs::read(dir.path().join("roolify.db")).unwrap(),
        b"fresh"
    );
    assert!(!dir.path().join("roolify.db.old").exists());
    assert!(!dir.path().join("secret.key").exists());

    // A backup in the clear is loaded only when asked for by name.
    let mut p = plan(dir.path());
    p.allow_unencrypted = false;
    let err = backup::restore_panel(&bucket().await, &p)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("unencrypted:true"), "{err}");
    assert_eq!(
        std::fs::read(dir.path().join("roolify.db")).unwrap(),
        b"fresh"
    );
}

#[tokio::test]
async fn a_plaintext_backup_newer_than_an_encrypted_one_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    // Sealed 20; plaintext 3 from before encryption and 25 planted after.
    let op = sealed_bucket([7u8; 32], dir.path()).await;
    for (id, body) in [(3, "old"), (25, "planted")] {
        op.write(
            &format!("roolify/panel/{id}/roolify.db"),
            body.as_bytes().to_vec(),
        )
        .await
        .unwrap();
    }
    let mut p = plan(dir.path());
    p.from = Some("25".into());
    let err = backup::restore_panel(&op, &p)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("before it is"), "{err}");
    assert!(!dir.path().join("roolify.db").exists());

    // One from before encryption still restores when asked for.
    p.from = Some("3".into());
    assert_eq!(backup::restore_panel(&op, &p).await.unwrap(), "3");
    assert_eq!(
        std::fs::read(dir.path().join("roolify.db")).unwrap(),
        b"old"
    );
}

