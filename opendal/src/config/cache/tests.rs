use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use super::*;
use crate::config::{hedge, io, metrics, retry, timeout};

const S3: &str = "s3://bucket";
const CREDENTIALS: [(&str, &str); 3] = [
    ("access_key_id", "k"),
    ("region", "us-east-1"),
    ("secret_access_key", "s"),
];
const CACHE: [(&str, &str); 1] = [("cache.disk_path", "/var/cache/duckdb-opendal")];

#[test]
fn existing_folder_names_do_not_change() {
    assert_eq!(cache_folder(S3, &CREDENTIALS, &CACHE), "844580711376317560");
    let options = [
        ("cache.ttl", "5m"),
        ("cache.disk_path", "/var/cache/duckdb-opendal"),
        ("cache.chunk_size", "1 MiB"),
        ("cache.enabled", "true"),
    ];
    assert_eq!(
        cache_folder("fs://", &[("root", "/data")], &options),
        "6500697448617467420"
    );
}

#[test]
fn request_sections_do_not_select_the_folder() {
    let folder = cache_folder(S3, &CREDENTIALS, &CACHE);
    for section in [
        io::SECTION,
        retry::SECTION,
        timeout::SECTION,
        hedge::SECTION,
        metrics::SECTION,
    ] {
        for key in section.keys {
            let option = format!("{}.{key}", section.key());
            let options = [CACHE[0], (option.as_str(), "1")];
            assert_eq!(cache_folder(S3, &CREDENTIALS, &options), folder, "{option}");
        }
    }
}

#[test]
fn the_service_and_every_cache_key_select_the_folder() {
    let folder = cache_folder(S3, &CREDENTIALS, &[]);
    let endpoint = [&CREDENTIALS[..], &[("endpoint", "http://other")]].concat();
    let secret = [CREDENTIALS[0], CREDENTIALS[1], ("secret_access_key", "t")];
    for (case, uri, config) in [
        ("scheme", "gcs://bucket", &CREDENTIALS[..]),
        ("authority", "s3://other", &CREDENTIALS[..]),
        ("endpoint", S3, &endpoint[..]),
        ("secret", S3, &secret[..]),
    ] {
        assert_ne!(cache_folder(uri, config, &[]), folder, "{case}");
    }
    for key in SECTION.keys {
        let option = format!("{}.{key}", SECTION.key());
        let options = [(option.as_str(), "1")];
        assert_ne!(cache_folder(S3, &CREDENTIALS, &options), folder, "{option}");
    }
}

#[test]
fn a_memory_cache_is_shared_by_folder() {
    let config = CacheConfig::parse(BTreeMap::new()).unwrap();
    let key = || (None, "a_memory_cache_is_shared_by_folder".to_string());
    let cache = config.cache(key()).unwrap();
    assert!(Arc::ptr_eq(&cache, &config.cache(key()).unwrap()));
}

fn disk_config(dir: &Path) -> CacheConfig {
    CacheConfig::parse(BTreeMap::from([
        (DISK_PATH.to_string(), dir.display().to_string()),
        (DISK_SIZE.to_string(), "128 MiB".to_string()),
    ]))
    .unwrap()
}

#[test]
fn the_applied_disk_path_is_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    let op = Operator::new(opendal::services::Memory::default()).unwrap();
    let mut options = Options::default();
    disk_config(dir.path())
        .apply(op, "folder", &mut options)
        .unwrap();
    let folder = dir.path().join("folder").display().to_string();
    assert!(options.0.contains(&(DISK_PATH.to_string(), folder)));
}

#[test]
fn a_closing_disk_cache_is_opened_again() {
    let dir = tempfile::tempdir().unwrap();
    let config = disk_config(dir.path());
    let key = (config.disk_path.clone(), "folder".to_string());
    let cache = config.cache(key.clone()).unwrap();
    let closing = Arc::downgrade(&cache);
    let closer = thread::spawn(move || drop(cache));
    while closing.strong_count() > 0 {
        std::hint::spin_loop();
    }
    let (done, opened) = mpsc::channel();
    thread::spawn(move || {
        let _ = done.send(config.cache(key).is_ok());
    });
    let opened = opened
        .recv_timeout(Duration::from_secs(10))
        .expect("the open must not hang");
    assert!(opened);
    closer.join().unwrap();
}
