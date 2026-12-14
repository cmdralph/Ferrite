//! Web Storage (HTML §12.2): quota, ordering, persistence, recovery,
//! concurrency and origin isolation.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use ferrite_store::{
    LocalStorage, QUOTA_CODE_UNITS, SessionStorage, StorageArea, StorageChange, StorageError,
};

const A: &str = "https://a.example";
const B: &str = "https://b.example";

/// A unique database path in the system temp dir, removed (with SQLite's
/// side files) on drop.
struct TempDb(PathBuf);

impl TempDb {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!(
            "ferrite-store-test-{tag}-{}-{nanos}-{n}.sqlite",
            std::process::id()
        );
        Self(std::env::temp_dir().join(name))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let mut p = self.0.clone().into_os_string();
            p.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(p));
        }
    }
}

fn change(key: Option<&str>, old: Option<&str>, new: Option<&str>) -> Option<StorageChange> {
    Some(StorageChange {
        key: key.map(str::to_owned),
        old: old.map(str::to_owned),
        new: new.map(str::to_owned),
    })
}

#[test]
fn quota_exact_boundary() {
    let mut area = StorageArea::new();
    assert_eq!(area.quota(), 5 * 1024 * 1024);
    let value = "v".repeat(QUOTA_CODE_UNITS - 3);
    assert!(area.set("key", &value).is_ok());
    assert_eq!(area.usage(), QUOTA_CODE_UNITS);
    // One more code unit does not fit, and nothing changes.
    assert_eq!(area.set("k", ""), Err(StorageError::QuotaExceeded));
    let longer = "w".repeat(QUOTA_CODE_UNITS - 2);
    assert_eq!(area.set("key", &longer), Err(StorageError::QuotaExceeded));
    assert_eq!(area.len(), 1);
    assert_eq!(area.get("key"), Some(value.as_str()));
    assert_eq!(area.usage(), QUOTA_CODE_UNITS);
    // Replacing a value only counts the difference.
    let same_size = "w".repeat(QUOTA_CODE_UNITS - 3);
    assert!(area.set("key", &same_size).is_ok());
    // Removing frees the space.
    assert!(area.remove("key").is_some());
    assert_eq!(area.usage(), 0);
    assert!(area.set("k", "").is_ok());
}

#[test]
fn quota_counts_utf16_code_units() {
    // Every emoji is one char, four UTF-8 bytes and two UTF-16 code units.
    let mut area = StorageArea::new();
    let value = "😀".repeat(QUOTA_CODE_UNITS / 2 - 1);
    assert!(area.set("😀", &value).is_ok());
    assert_eq!(area.usage(), QUOTA_CODE_UNITS);
    assert_eq!(area.set("x", ""), Err(StorageError::QuotaExceeded));

    // BMP characters beyond ASCII count once.
    let mut small = StorageArea::with_quota(4);
    assert!(small.set("é", "日本語").is_ok());
    assert_eq!(small.set("é", "日本語!"), Err(StorageError::QuotaExceeded));
    let mut small = StorageArea::with_quota(3);
    assert_eq!(small.set("a", "😀!"), Err(StorageError::QuotaExceeded));
    assert!(small.set("a", "😀").is_ok());
}

#[test]
fn local_storage_quota_is_per_origin() {
    let ls = LocalStorage::open_in_memory();
    let value = "v".repeat(QUOTA_CODE_UNITS - 1);
    assert!(ls.set(A, "k", &value).is_ok());
    assert_eq!(ls.set(A, "x", ""), Err(StorageError::QuotaExceeded));
    assert!(ls.set(B, "x", "").is_ok());
    assert_eq!(ls.usage(A), QUOTA_CODE_UNITS);
    assert_eq!(ls.len(A), 1);
}

#[test]
fn changes_report_old_and_new_values() {
    let ls = LocalStorage::open_in_memory();
    assert_eq!(ls.set(A, "k", "1"), Ok(change(Some("k"), None, Some("1"))));
    assert_eq!(
        ls.set(A, "k", "2"),
        Ok(change(Some("k"), Some("1"), Some("2")))
    );
    // Same value: no change, no storage event.
    assert_eq!(ls.set(A, "k", "2"), Ok(None));
    assert_eq!(ls.remove(A, "missing"), None);
    assert_eq!(ls.remove(A, "k"), change(Some("k"), Some("2"), None));
    assert_eq!(ls.clear(A), None);
    ls.set(A, "k", "3").unwrap();
    assert_eq!(ls.clear(A), change(None, None, None));
    assert_eq!(ls.get(A, "k"), None);
}

#[test]
fn keys_keep_insertion_order() {
    let mut area = StorageArea::new();
    for k in ["c", "a", "b"] {
        area.set(k, k).unwrap();
    }
    area.set("a", "changed").unwrap();
    assert_eq!(area.keys().collect::<Vec<_>>(), ["c", "a", "b"]);
    area.remove("a");
    area.set("a", "again").unwrap();
    assert_eq!(area.keys().collect::<Vec<_>>(), ["c", "b", "a"]);
    assert_eq!(area.key(0), Some("c"));
    assert_eq!(area.key(2), Some("a"));
    assert_eq!(area.key(3), None);
    assert_eq!(area.get("b"), Some("b"));
    assert_eq!(area.get("a"), Some("again"));
}

#[test]
fn persists_across_reopen() {
    let tmp = TempDb::new("persist");
    {
        let ls = LocalStorage::open(tmp.path());
        assert!(ls.is_persistent());
        for k in ["z", "y", "x", "w"] {
            ls.set(A, k, &format!("{k}-value")).unwrap();
        }
        ls.set(A, "y", "updated 😀").unwrap();
        ls.remove(A, "x");
        ls.set(A, "x", "readded").unwrap();
        ls.set(B, "only-b", "b").unwrap();
        ls.set(B, "gone", "b").unwrap();
        ls.clear(B);
        ls.set(B, "after-clear", "b").unwrap();
        // A rejected write leaves nothing behind.
        let huge = "h".repeat(QUOTA_CODE_UNITS);
        assert_eq!(ls.set(A, "huge", &huge), Err(StorageError::QuotaExceeded));
    }
    let ls = LocalStorage::open(tmp.path());
    assert!(ls.is_persistent());
    assert_eq!(ls.keys(A), ["z", "y", "w", "x"]);
    assert_eq!(ls.get(A, "y").as_deref(), Some("updated 😀"));
    assert_eq!(ls.get(A, "x").as_deref(), Some("readded"));
    assert_eq!(ls.get(A, "huge"), None);
    assert_eq!(ls.keys(B), ["after-clear"]);
    assert_eq!(ls.key(A, 1).as_deref(), Some("y"));
    assert_eq!(ls.len(A), 4);
    // Keys added after reopening go after the persisted ones.
    ls.set(A, "new", "n").unwrap();
    drop(ls);
    let ls = LocalStorage::open(tmp.path());
    assert_eq!(ls.keys(A), ["z", "y", "w", "x", "new"]);
}

#[test]
fn corrupt_file_falls_back_to_memory() {
    let tmp = TempDb::new("corrupt");
    let garbage = b"this is not an SQLite database\0\xff\xfe".repeat(200);
    std::fs::write(tmp.path(), &garbage).unwrap();
    let ls = LocalStorage::open(tmp.path());
    assert!(!ls.is_persistent());
    assert_eq!(ls.len(A), 0);
    ls.set(A, "k", "v").unwrap();
    assert_eq!(ls.get(A, "k").as_deref(), Some("v"));
    // The damaged file is left alone.
    assert_eq!(std::fs::read(tmp.path()).unwrap(), garbage);
}

#[test]
fn truncated_database_falls_back_or_recovers() {
    let tmp = TempDb::new("truncated");
    {
        let ls = LocalStorage::open(tmp.path());
        for i in 0..500 {
            ls.set(A, &format!("key{i}"), &"x".repeat(100)).unwrap();
        }
    }
    let bytes = std::fs::read(tmp.path()).unwrap();
    std::fs::write(tmp.path(), &bytes[..bytes.len() / 3]).unwrap();
    // Whatever SQLite makes of the damage, opening and using it must not
    // panic.
    let ls = LocalStorage::open(tmp.path());
    let _ = ls.len(A);
    let _ = ls.keys(A);
    ls.set(A, "fresh", "v").unwrap();
    assert_eq!(ls.get(A, "fresh").as_deref(), Some("v"));
}

#[test]
fn unopenable_path_falls_back_to_memory() {
    let tmp = TempDb::new("missing-dir");
    let path = tmp.path().join("no").join("such").join("dir.sqlite");
    let ls = LocalStorage::open(path);
    assert!(!ls.is_persistent());
    ls.set(A, "k", "v").unwrap();
    assert_eq!(ls.len(A), 1);
}

#[test]
fn newer_schema_is_not_touched() {
    let tmp = TempDb::new("newer");
    {
        let conn = rusqlite::Connection::open(tmp.path()).unwrap();
        conn.pragma_update(None, "user_version", 99).unwrap();
    }
    let ls = LocalStorage::open(tmp.path());
    assert!(!ls.is_persistent());
    ls.set(A, "k", "v").unwrap();
    drop(ls);
    let conn = rusqlite::Connection::open(tmp.path()).unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 99);
}

#[test]
fn undecodable_rows_are_skipped() {
    let tmp = TempDb::new("badrow");
    {
        let ls = LocalStorage::open(tmp.path());
        ls.set(A, "good1", "1").unwrap();
    }
    {
        let conn = rusqlite::Connection::open(tmp.path()).unwrap();
        conn.execute(
            "INSERT INTO local_storage (origin, key, value, seq) VALUES (?1, ?2, CAST(?3 AS TEXT), 2)",
            (A, "bad", &[0xffu8, 0xfe][..]),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO local_storage (origin, key, value, seq) VALUES (?1, 'good2', '2', 3)",
            (A,),
        )
        .unwrap();
    }
    let ls = LocalStorage::open(tmp.path());
    assert!(ls.is_persistent());
    assert_eq!(ls.keys(A), ["good1", "good2"]);
}

#[test]
fn concurrent_access_from_threads() {
    let tmp = TempDb::new("threads");
    let ls = LocalStorage::open(tmp.path());
    let threads: Vec<_> = (0..8)
        .map(|t| {
            let ls = ls.clone();
            thread::spawn(move || {
                let own = format!("https://t{t}.example");
                for i in 0..100 {
                    ls.set(A, &format!("t{t}-{i}"), &i.to_string()).unwrap();
                    ls.set(&own, &format!("k{i}"), "v").unwrap();
                    if i % 10 == 0 {
                        ls.remove(&own, &format!("k{i}"));
                    }
                    assert!(ls.len(A) > 0);
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(ls.len(A), 800);
    for t in 0..8 {
        assert_eq!(ls.len(&format!("https://t{t}.example")), 90);
    }
    drop(ls);
    let ls = LocalStorage::open(tmp.path());
    assert_eq!(ls.len(A), 800);
    assert_eq!(ls.get(A, "t3-42").as_deref(), Some("42"));
    // Per-thread insertion order is preserved.
    let keys = ls.keys(A);
    let t5: Vec<_> = keys.iter().filter(|k| k.starts_with("t5-")).collect();
    let expected: Vec<_> = (0..100).map(|i| format!("t5-{i}")).collect();
    assert_eq!(t5, expected.iter().collect::<Vec<_>>());
}

#[test]
fn origins_are_isolated() {
    let ls = LocalStorage::open_in_memory();
    ls.set(A, "k", "a").unwrap();
    ls.set(B, "k", "b").unwrap();
    assert_eq!(ls.get(A, "k").as_deref(), Some("a"));
    assert_eq!(ls.get(B, "k").as_deref(), Some("b"));
    ls.clear(A);
    assert_eq!(ls.len(A), 0);
    assert_eq!(ls.get(B, "k").as_deref(), Some("b"));
    // Clones share state.
    let other_tab = ls.clone();
    other_tab.set(B, "k2", "x").unwrap();
    assert_eq!(ls.len(B), 2);
}

#[test]
fn session_storage_is_per_tab() {
    let mut tab = SessionStorage::new();
    assert_eq!(tab.set(A, "k", "1"), Ok(change(Some("k"), None, Some("1"))));
    tab.set(B, "k", "b").unwrap();
    let mut duplicate = tab.clone();
    duplicate.set(A, "k", "2").unwrap();
    assert_eq!(tab.get(A, "k").as_deref(), Some("1"));
    assert_eq!(duplicate.get(A, "k").as_deref(), Some("2"));
    assert_eq!(tab.get(B, "k").as_deref(), Some("b"));

    let other = SessionStorage::new();
    assert_eq!(other.get(A, "k"), None);
    assert_eq!(other.len(A), 0);
    assert_eq!(other.key(A, 0), None);

    tab.set(A, "j", "x").unwrap();
    assert_eq!(tab.keys(A), ["k", "j"]);
    assert_eq!(tab.key(A, 1).as_deref(), Some("j"));
    assert_eq!(tab.remove(A, "k"), change(Some("k"), Some("1"), None));
    assert_eq!(tab.clear(A), change(None, None, None));
    assert_eq!(tab.clear(A), None);
    assert_eq!(tab.len(B), 1);

    let big = "s".repeat(QUOTA_CODE_UNITS);
    assert_eq!(tab.set(A, "k", &big), Err(StorageError::QuotaExceeded));
    assert_eq!(tab.len(A), 0);
}

/// Time to remove every key of an `n`-key area in insertion order.
fn time_remove_all(n: usize) -> std::time::Duration {
    let mut area = StorageArea::new();
    for i in 0..n {
        area.set(&format!("k{i}"), "").unwrap();
    }
    let start = std::time::Instant::now();
    for i in 0..n {
        assert!(area.remove(&format!("k{i}")).is_some());
    }
    let elapsed = start.elapsed();
    assert!(area.is_empty());
    assert_eq!(area.usage(), 0);
    elapsed
}

#[test]
fn removing_every_key_one_by_one_is_not_quadratic() {
    // 4x the keys: linear work takes about 4x as long, quadratic about 16x.
    let small = (0..3).map(|_| time_remove_all(20_000)).min().unwrap();
    let large = time_remove_all(80_000);
    let ratio = large.as_secs_f64() / small.as_secs_f64().max(1e-4);
    assert!(
        ratio < 10.0,
        "removal scales quadratically: {small:?} for 20k keys, {large:?} for 80k"
    );
}

#[test]
fn order_and_usage_survive_many_removals() {
    // A deterministic mix of inserts, replacements and removals against a
    // plain insertion-ordered model.
    let mut area = StorageArea::new();
    let mut model: Vec<(String, String)> = Vec::new();
    let mut state = 0x2545_f491_u32;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as usize
    };
    for step in 0..6000 {
        let key = format!("k{}", next() % 300);
        match next() % 3 {
            0 | 1 if step % 7 != 0 => {
                let value = format!("v{step}");
                area.set(&key, &value).unwrap();
                match model.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, v)) => *v = value,
                    None => model.push((key, value)),
                }
            }
            _ => {
                let removed = area.remove(&key).is_some();
                let at = model.iter().position(|(k, _)| *k == key);
                assert_eq!(removed, at.is_some());
                if let Some(at) = at {
                    model.remove(at);
                }
            }
        }
        if step % 97 == 0 {
            assert_eq!(area.len(), model.len());
            for (i, (k, v)) in model.iter().enumerate() {
                assert_eq!(area.key(i), Some(k.as_str()));
                assert_eq!(area.get(k), Some(v.as_str()));
            }
            assert_eq!(area.key(model.len()), None);
            let used: usize = model.iter().map(|(k, v)| k.len() + v.len()).sum();
            assert_eq!(area.usage(), used);
        }
    }
    assert!(
        area.iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .eq(model.iter().cloned())
    );
}
