//! Opaque, bounded dependency archives. The host never expands guest paths.
use super::{Environment, Result};
use crate::review::review_hash;
use habitat_bodies::{Exec, VmBody};
use serde::Deserialize;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MIB: usize = 1024 * 1024;
const CHUNK: usize = 192 * 1024;
const ROOT: &str = "/tmp/habitat-deps";

#[derive(Debug, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Options {
    pub(crate) enabled: bool,
    max_mib: usize,
    pub(super) prepare: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            enabled: false,
            max_mib: 32,
            prepare: vec![],
        }
    }
}

impl Options {
    pub(crate) fn validate(&self) -> Result<()> {
        if !(1..=128).contains(&self.max_mib) {
            return Err("cache.max_mib must be 1-128".into());
        }
        if (!self.enabled && !self.prepare.is_empty())
            || self
                .prepare
                .iter()
                .any(|v| v.trim().is_empty() || v.contains('\0'))
        {
            return Err("cache.prepare requires cache.enabled and non-empty commands".into());
        }
        Ok(())
    }
}

pub(super) fn configure(exec: &mut Exec) {
    for (name, sub) in [
        ("HABITAT_CACHE_DIR", ""),
        ("PIP_CACHE_DIR", "/pip"),
        ("npm_config_cache", "/npm"),
        ("CARGO_HOME", "/cargo"),
    ] {
        exec.env.push((name.into(), format!("{ROOT}{sub}")));
    }
}

pub(super) struct Entry {
    path: PathBuf,
    limit: usize,
    start: Instant,
    timeout: Duration,
}

struct CacheLock(fs::File);

impl CacheLock {
    fn acquire(folder: &Path) -> Result<Self> {
        let file = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(folder.join("cache.lock"))?;
        file.try_lock()?;
        Ok(Self(file))
    }
}

impl Drop for CacheLock {
    fn drop(&mut self) {
        // A concurrent fork can retain the open file description until exec.
        // Closing our descriptor alone would leave the next write blocked.
        let _ = self.0.unlock();
    }
}

impl Entry {
    pub(super) fn new(
        plan: &Environment,
        images: &Path,
        tar: &[u8],
        patch: Option<&str>,
        start: Instant,
    ) -> Result<Self> {
        // Shared warmups run before the VM receives any PR bytes. Otherwise
        // bind the cache to the exact input tree and patch, including scripts.
        let scope = plan
            .cache
            .prepare
            .is_empty()
            .then(|| (review_hash(tar), patch.map(|v| review_hash(v.as_bytes()))));
        let image = fs::metadata(images.join("rootfs.img"))?;
        let key = review_hash(&serde_json::to_vec(&(
            "unit-cache-v1",
            std::env::consts::ARCH,
            image.len(),
            image.modified()?,
            plan.preset,
            &plan.setup,
            &plan.cache.prepare,
            scope,
        ))?);
        Ok(Self {
            path: plan.cache_dir.join(format!("{key}.tgz")),
            limit: plan.cache.max_mib * MIB,
            start,
            timeout: Duration::from_secs(plan.timeout_seconds),
        })
    }

    fn command(&self, vm: &VmBody, cmd: &str, input: Option<Vec<u8>>) -> Result<Vec<u8>> {
        let left = self
            .timeout
            .checked_sub(self.start.elapsed())
            .ok_or("cache operation timed out")?;
        let mut exec = Exec::sh(cmd).timeout(left);
        exec.stdin = input;
        let out = vm.exec_private(&exec)?;
        if !out.success() || out.truncated || out.timed_out {
            return Err("guest cache operation failed".into());
        }
        Ok(out.stdout)
    }

    fn read(&self) -> Result<Option<Vec<u8>>> {
        let file = match fs::File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut bytes = Vec::new();
        file.take((self.limit + 65) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() <= 64
            || bytes.len() > self.limit + 64
            || review_hash(&bytes[64..]).as_bytes() != &bytes[..64]
        {
            return Ok(None);
        }
        Ok(Some(bytes.split_off(64)))
    }

    pub(super) fn restore(&self, vm: &VmBody) -> Result<bool> {
        self.command(vm, "mkdir -p /tmp/habitat-deps", None)?;
        let Some(data) = self.read()? else {
            return Ok(false);
        };
        self.command(vm, "tar -xzf - -C /tmp/habitat-deps", Some(data))?;
        Ok(true)
    }

    pub(super) fn save(&self, vm: &VmBody) -> Result<&'static str> {
        // Keep binary data off the text evidence channel. Never accept a
        // guest-provided path or an unbounded length.
        let pack = format!(
            "ulimit -f {} && tar -czf /tmp/habitat-cache.tgz -C {ROOT} . && wc -c < /tmp/habitat-cache.tgz",
            self.limit / 512
        );
        let size = self.command(vm, &pack, None)?;
        let size = std::str::from_utf8(&size)?.trim().parse::<usize>()?;
        if size == 0 || size > self.limit {
            return Ok("oversize");
        }
        let mut bytes = Vec::with_capacity(size);
        for i in 0..size.div_ceil(CHUNK) {
            let block = self.command(
                vm,
                &format!("dd if=/tmp/habitat-cache.tgz bs={CHUNK} skip={i} count=1 2>/dev/null"),
                None,
            )?;
            if block.len() != (size - bytes.len()).min(CHUNK) {
                return Err("short guest cache transfer".into());
            }
            bytes.extend(block);
        }
        self.persist(&bytes)?;
        Ok("saved")
    }

    fn persist(&self, bytes: &[u8]) -> Result<()> {
        let folder = self.path.parent().ok_or("missing cache folder")?;
        fs::create_dir_all(folder)?;
        let _lock = CacheLock::acquire(folder)?;
        let tmp = self.path.with_extension("part");
        let mut file = fs::File::create(&tmp)?;
        file.write_all(review_hash(bytes).as_bytes())?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(tmp, &self.path)?;
        // Cap each repository at eight entries, evicting oldest writes first.
        let mut entries = vec![];
        for item in fs::read_dir(folder)? {
            let item = item?;
            let path = item.path();
            if path != self.path
                && path.extension().is_some_and(|s| s == "tgz")
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                && item.file_type()?.is_file()
            {
                entries.push((item.metadata()?.modified()?, path));
            }
        }
        entries.sort_unstable();
        for (_, path) in entries.iter().rev().skip(7) {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_pre_checkout_cache_can_cross_source_or_patch_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("rootfs.img"), b"fixture").unwrap();
        let key = |env: &Environment, tree: &[u8], patch: Option<&str>| {
            Entry::new(env, dir.path(), tree, patch, Instant::now())
                .unwrap()
                .path
        };
        let mut env = Environment::default();
        let original = key(&env, b"first", None);
        assert_eq!(original, key(&env, b"first", None));
        assert_ne!(original, key(&env, b"next", None));
        assert_ne!(original, key(&env, b"first", Some("patch")));
        env.cache
            .prepare
            .push("download pinned dependencies".into());
        let shared = key(&env, b"first", None);
        assert_ne!(original, shared);
        assert_eq!(shared, key(&env, b"other", Some("patch")));
        env.setup.push("install".into());
        assert_ne!(shared, key(&env, b"first", None));
    }

    #[test]
    fn rejects_invalid_cache_settings() {
        for text in [
            "max_mib = 0",
            "max_mib = 129",
            "prepare = ['download']",
            "enabled = true\nprepare = [' ']",
        ] {
            let options: Options = toml::from_str(text).unwrap();
            assert!(options.validate().is_err());
        }
    }

    #[test]
    fn cache_unlocks_even_when_another_descriptor_survives() {
        let tmp = tempfile::tempdir().unwrap();
        let lock = CacheLock::acquire(tmp.path()).unwrap();
        // Model the descriptor inherited by a child between fork and exec.
        let inherited = lock.0.try_clone().unwrap();
        assert!(CacheLock::acquire(tmp.path()).is_err());
        drop(lock);
        let _next = CacheLock::acquire(tmp.path()).unwrap();
        drop(inherited);
    }

    #[test]
    fn bounded_cache_checks_integrity_and_ignores_unrelated_files() {
        let tmp = tempfile::tempdir().unwrap();
        let mut entry = Entry {
            path: tmp.path().join("empty"),
            limit: 16,
            start: Instant::now(),
            timeout: Duration::from_secs(1),
        };
        assert!(entry.read().unwrap().is_none());
        fs::write(tmp.path().join("mine.tgz"), b"untouched").unwrap();
        for i in 0..10 {
            entry.path = tmp.path().join(format!("{i:064x}.tgz"));
            entry.persist(b"valid").unwrap();
            assert_eq!(entry.read().unwrap().unwrap(), b"valid");
        }
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 10);
        assert!(tmp.path().join("mine.tgz").exists());
        fs::write(&entry.path, [0; 70]).unwrap();
        assert!(entry.read().unwrap().is_none());
        entry.persist(&[1; 20]).unwrap();
        assert!(entry.read().unwrap().is_none());
    }
}
