use std::collections::BTreeMap;
use std::fs::{DirBuilder, File, TryLockError};
use std::num::NonZeroUsize;
use std::ops::RangeInclusive;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};

use foyer::{
    BlockEngineConfig, DeviceBuilder, FsDeviceBuilder, HybridCache, HybridCacheBuilder,
    HybridCachePolicy, PsyncIoEngineConfig,
};
use human_units::iec::{Byte, Prefix};
use opendal::layers::CacheLayer;
use opendal::Operator;
use opendal_service_foyer::{Foyer, FoyerKey, FoyerValue};

use crate::runtime::block_on;

use super::value::{
    iec, invalid, non_empty_path, positive_usize, unknown, ByteSize, HumanDuration,
};
use super::{split_option, Options, Section, ENABLED};

const MEMORY_SIZE: &str = "memory_size";
const DISK_PATH: &str = "disk_path";
const DISK_SIZE: &str = "disk_size";
const CHUNK_SIZE: &str = "chunk_size";
const TTL: &str = "ttl";
const SHARDS: &str = "shards";

pub(super) const SECTION: Section = Section {
    name: c"cache",
    parameter: c"cache_config",
    description: c"Global OpenDAL data-cache options.",
    keys: &[
        ENABLED,
        MEMORY_SIZE,
        DISK_PATH,
        DISK_SIZE,
        CHUNK_SIZE,
        TTL,
        SHARDS,
    ],
    selects_cache_folder: true,
};

/// The smallest chunk for which a cache fill still reads 4 MiB per request.
const DEFAULT_CHUNK: usize = iec(256, Prefix::Kibi);
const CHUNK_RANGE: RangeInclusive<usize> = iec(64, Prefix::Kibi)..=iec(4, Prefix::Mebi);
/// Foyer's default disk block, which fits any allowed chunk.
const DISK_BLOCK: usize = iec(16, Prefix::Mebi);
const MIN_DISK_SIZE: usize = 8 * DISK_BLOCK;

type Hybrid = HybridCache<FoyerKey, FoyerValue>;

// Existing disk caches have folder names from these values. A change starts new, empty caches.
const FOLDER_OFFSET: u64 = 1_469_598_103_934_665_603;
const FOLDER_PRIME: u64 = 1_099_511_628_211;
const FOLDER_SEPARATOR: u8 = 0xff;

/// Open caches by disk folder, if any, and folder name. Operators whose
/// configurations differ only in sections that do not select the folder share one.
static CACHES: Mutex<BTreeMap<CacheKey, Weak<Cache>>> = Mutex::new(BTreeMap::new());
static CLOSED: Condvar = Condvar::new();

type CacheKey = (Option<PathBuf>, String);

#[derive(Clone, Debug)]
pub(crate) struct CacheConfig {
    /// In-memory tier size.
    memory_size: ByteSize,
    /// Parent of the disk tier's folders, one per [`cache_folder`].
    disk_path: Option<PathBuf>,
    /// Disk tier size.
    disk_size: ByteSize,
    /// Size of the cached object ranges.
    chunk_size: ByteSize,
    /// How long object metadata is trusted before it is revalidated.
    ttl: HumanDuration,
    /// In-memory shard count.
    shards: NonZeroUsize,
}

/// Keeps an operator's cache, and the lock on its disk folder, alive.
pub(crate) struct CacheGuard {
    _cache: Arc<Cache>,
}

struct Cache {
    key: CacheKey,
    layer: CacheLayer,
    hybrid: Hybrid,
    lock: Option<File>,
}

impl Drop for Cache {
    fn drop(&mut self) {
        // Finish disk writes before the folder lock is released.
        let _ = block_on(self.hybrid.close());
        if let Some(lock) = &self.lock {
            let _ = lock.unlock();
        }
        caches().remove(&self.key);
        CLOSED.notify_all();
    }
}

fn caches() -> MutexGuard<'static, BTreeMap<CacheKey, Weak<Cache>>> {
    CACHES.lock().unwrap_or_else(PoisonError::into_inner)
}

impl CacheConfig {
    pub(crate) fn parse(values: BTreeMap<String, String>) -> Result<Self, String> {
        let section = SECTION.key();
        let mut config = Self {
            memory_size: ByteSize::from_bytes(iec(256, Prefix::Mebi)),
            disk_path: None,
            disk_size: ByteSize::from_bytes(iec(1, Prefix::Gibi)),
            chunk_size: ByteSize::from_bytes(DEFAULT_CHUNK),
            ttl: HumanDuration::parse(section, TTL, "1m")?,
            shards: NonZeroUsize::new(4).unwrap(),
        };
        for (key, value) in values {
            match key.as_str() {
                MEMORY_SIZE => config.memory_size = ByteSize::parse(section, &key, &value)?,
                DISK_PATH => config.disk_path = Some(disk_path(&value)?),
                DISK_SIZE => config.disk_size = ByteSize::parse(section, &key, &value)?,
                CHUNK_SIZE => config.chunk_size = ByteSize::parse(section, &key, &value)?,
                TTL => config.ttl = HumanDuration::parse(section, &key, &value)?,
                SHARDS => config.shards = positive_usize(section, &key, &value)?,
                "block_size" | "min_file_size" | "max_file_size" => {
                    return Err(format!(
                        "{section}.{key} is no longer supported: the cache stores object \
                         ranges of {section}.{CHUNK_SIZE}"
                    ))
                }
                _ => return Err(unknown(SECTION, &key)),
            }
        }
        let chunk = config.chunk_size.get();
        if !CHUNK_RANGE.contains(&chunk) {
            return Err(format!(
                "{section}.{CHUNK_SIZE} must be between {} and {}",
                Byte(*CHUNK_RANGE.start() as u64),
                Byte(*CHUNK_RANGE.end() as u64)
            ));
        }
        if config.memory_size.get() / config.shards < chunk {
            return Err(format!(
                "{section}.{MEMORY_SIZE} must hold one {section}.{CHUNK_SIZE} per shard"
            ));
        }
        if config.disk_size.get() < MIN_DISK_SIZE {
            return Err(format!(
                "{section}.{DISK_SIZE} must be at least {}",
                Byte(MIN_DISK_SIZE as u64)
            ));
        }
        Ok(config)
    }

    pub(crate) fn apply(
        &self,
        op: Operator,
        folder: &str,
        options: &mut Options,
    ) -> Result<(Operator, CacheGuard), String> {
        let dir = self.disk_path.as_ref().map(|path| path.join(folder));
        options.set(MEMORY_SIZE, self.memory_size);
        if let Some(dir) = &dir {
            options.set(DISK_PATH, dir.display());
            options.set(DISK_SIZE, self.disk_size);
        }
        options.set(CHUNK_SIZE, self.chunk_size);
        options.set(TTL, self.ttl);
        options.set(SHARDS, self.shards);
        let cache = self.cache((dir, folder.to_string()))?;
        Ok((op.layer(cache.layer.clone()), CacheGuard { _cache: cache }))
    }

    fn cache(&self, key: CacheKey) -> Result<Arc<Cache>, String> {
        let mut caches = caches();
        loop {
            match caches.get(&key).map(Weak::upgrade) {
                Some(Some(cache)) => return Ok(cache),
                // Wait until a closing cache unlocks its folder and leaves the map.
                Some(None) => caches = CLOSED.wait(caches).unwrap_or_else(PoisonError::into_inner),
                None => break,
            }
        }
        let lock = key.0.as_deref().map(lock_folder).transpose()?;
        let hybrid = self.build(key.0.as_deref())?;
        let cache = Arc::new(Cache {
            key: key.clone(),
            layer: self.layer(hybrid.clone())?,
            hybrid,
            lock,
        });
        caches.insert(key, Arc::downgrade(&cache));
        Ok(cache)
    }

    fn layer(&self, hybrid: Hybrid) -> Result<CacheLayer, String> {
        let cache =
            Operator::new(Foyer::new().cache(hybrid)).map_err(|e| format!("cache build: {e}"))?;
        Ok(CacheLayer::new(cache)
            .map_err(|e| format!("cache build: {e}"))?
            .with_chunk_size(self.chunk_size.get())
            .with_ttl(self.ttl.get()))
    }

    fn build(&self, dir: Option<&Path>) -> Result<Hybrid, String> {
        let memory_size = self.memory_size.get();
        let disk_size = self.disk_size.get();
        let shards = self.shards.get();
        let dir = dir.map(Path::to_path_buf);

        block_on(async move {
            // Write the disk tier on insert so evicted chunks need no extra write.
            let policy = match dir {
                Some(_) => HybridCachePolicy::WriteOnInsertion,
                None => HybridCachePolicy::default(),
            };
            let storage = HybridCacheBuilder::new()
                .with_policy(policy)
                .memory(memory_size)
                .with_shards(shards)
                .with_weighter(|key: &FoyerKey, value: &FoyerValue| key.path.len() + value.len())
                .storage();
            let storage = match dir {
                Some(dir) => {
                    let device = FsDeviceBuilder::new(&dir)
                        .with_capacity(disk_size)
                        .build()
                        .map_err(|e| format!("cache device ({}): {e}", dir.display()))?;
                    storage
                        .with_io_engine_config(PsyncIoEngineConfig::new())
                        .with_engine_config(
                            BlockEngineConfig::new(device)
                                .with_block_size(DISK_BLOCK)
                                // Keep removed entries removed across restarts.
                                .with_tombstone_log(true),
                        )
                }
                None => storage,
            };
            storage
                .build()
                .await
                .map_err(|e| format!("cache build: {e}"))
        })
    }
}

pub(crate) fn cache_folder<S: AsRef<str>>(
    uri: &str,
    config: &[(S, S)],
    options: &[(S, S)],
) -> String {
    let (scheme, authority) = uri.split_once("://").unwrap_or((uri, ""));
    let selects =
        |option: &str| split_option(option).is_none_or(|(section, _)| section.selects_cache_folder);
    let options = sorted(options).into_iter().filter(|(key, _)| selects(key));
    let pairs = sorted(config).into_iter().chain(options);
    let strings = [scheme, authority]
        .into_iter()
        .chain(pairs.flat_map(|(key, value)| [key, value]));
    let mut digest = FOLDER_OFFSET;
    for string in strings {
        for byte in string.bytes().chain([FOLDER_SEPARATOR]) {
            digest = (digest ^ u64::from(byte)).wrapping_mul(FOLDER_PRIME);
        }
    }
    digest.to_string()
}

fn sorted<S: AsRef<str>>(pairs: &[(S, S)]) -> BTreeMap<&str, &str> {
    pairs
        .iter()
        .map(|(key, value)| (key.as_ref(), value.as_ref()))
        .collect()
}

fn lock_folder(dir: &Path) -> Result<File, String> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(dir)
        .map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    // Foyer does not lock its files; one cache per folder keeps it intact.
    let lock =
        File::create(dir.join("LOCK")).map_err(|e| format!("lock {}: {e}", dir.display()))?;
    lock.try_lock().map_err(|e| match e {
        TryLockError::WouldBlock => format!("{} is in use by another process", dir.display()),
        TryLockError::Error(e) => format!("lock {}: {e}", dir.display()),
    })?;
    Ok(lock)
}

fn disk_path(value: &str) -> Result<PathBuf, String> {
    let section = SECTION.key();
    let path = non_empty_path(section, DISK_PATH, value)?;
    if path.is_absolute() && !path.components().any(|c| c == Component::ParentDir) {
        Ok(path)
    } else {
        Err(invalid(
            section,
            DISK_PATH,
            value,
            "expected an absolute path without '..'",
        ))
    }
}

#[cfg(test)]
mod tests {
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
}
