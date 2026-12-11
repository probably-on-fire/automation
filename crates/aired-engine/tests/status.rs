//! The status record a supervisor reads: `state/status-<role>.bin`, 64 bytes. Reading it never
//! creates it, and a missing, short, foreign or half-written file reads as None.

use std::fs;

use aired_engine::{read_status, status_path};

#[test]
fn missing_short_or_foreign_files_read_as_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = status_path(dir.path(), "a");
    assert_eq!(path, dir.path().join("status-a.bin"));
    assert_eq!(read_status(dir.path(), "a"), None);
    assert!(!path.exists(), "reading created the file");
    // Short, all zeros (created but never written), and someone else's 64 bytes.
    for junk in [vec![0u8; 10], vec![0u8; 64], vec![0xa5u8; 64], vec![0u8; 65]] {
        fs::write(&path, &junk).unwrap();
        assert_eq!(read_status(dir.path(), "a"), None, "{} bytes", junk.len());
        assert_eq!(fs::read(&path).unwrap(), junk, "reading changed the file");
    }
    // A folder where the file should be.
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert_eq!(read_status(dir.path(), "a"), None);
}

/// A record whose writer was stopped half-way through an update (its sequence number odd)
/// reads as None rather than as a mix of two updates.
#[test]
fn half_written_record_reads_as_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = status_path(dir.path(), "b");
    let mut bytes = vec![0u8; 64];
    bytes[0..4].copy_from_slice(b"AIST");
    bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
    bytes[8..16].copy_from_slice(&3u64.to_le_bytes());
    bytes[16..24].copy_from_slice(&77u64.to_le_bytes());
    fs::write(&path, &bytes).unwrap();
    assert_eq!(read_status(dir.path(), "b"), None);
    // The same record, finished (even sequence number), reads.
    bytes[8..16].copy_from_slice(&4u64.to_le_bytes());
    fs::write(&path, &bytes).unwrap();
    let st = read_status(dir.path(), "b").expect("a finished record reads");
    assert_eq!(st.run_id, 77);
}

/// A supervisor with read access only (the file read-only to it) reads the record.
#[cfg(unix)]
#[test]
fn read_only_access_is_enough() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = status_path(dir.path(), "c");
    let mut bytes = vec![0u8; 64];
    bytes[0..4].copy_from_slice(b"AIST");
    bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
    bytes[8..16].copy_from_slice(&2u64.to_le_bytes());
    bytes[16..24].copy_from_slice(&5u64.to_le_bytes());
    bytes[32..40].copy_from_slice(&9u64.to_le_bytes());
    fs::write(&path, &bytes).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    let st = read_status(dir.path(), "c").expect("a read-only record reads");
    assert_eq!((st.run_id, st.next_unrendered), (5, 9));
    assert_eq!(fs::read(&path).unwrap(), bytes);
}
