//! The Linux image VM bodies boot, downloaded on first use.
//!
//! Images are published as GitHub release assets by the `VM image` workflow,
//! under a tag such as `image-v0.4.0`: for each architecture, `<arch>-vmlinuz`,
//! `<arch>-boot.cpio.gz` and `<arch>-rootfs.img` (`x86_64-vmlinuz`,
//! `aarch64-vmlinuz`...), with one `SHA256SUMS`. They are saved without the
//! prefix, and each file is checked against `SHA256SUMS` before it is used. A `VERSION` file next to them records which release they came
//! from; an image without one was built by hand (`images/build.sh`) and is
//! never replaced.

use crate::BodyError;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

/// The image release this build of Habitat uses.
pub const IMAGE_VERSION: &str = "image-v0.5.0";

/// Where releases are downloaded from.
pub const RELEASES: &str = "https://github.com/habitat-ai-labs/habitat/releases/download";

const FILES: [&str; 3] = ["vmlinuz", "boot.cpio.gz", "rootfs.img"];
/// The whole system as one initramfs, in images before 0.3.0.
const OLD_INITRD: &str = "initramfs.cpio.gz";
const MAX_BYTES: u64 = 256 * 1024 * 1024;

/// What [`ensure`] found or did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageState {
    /// The expected release was already there.
    Current,
    /// A hand-built image (no `VERSION` file), used as is.
    Custom,
    /// It was downloaded now.
    Downloaded,
}

/// Makes sure `dir` holds an image: keeps a hand-built one, keeps the
/// current release, and otherwise downloads [`IMAGE_VERSION`].
pub fn ensure(dir: &Path, progress: impl Fn(&str)) -> Result<ImageState, BodyError> {
    // An image from before 0.3.0 (the whole system in `initramfs.cpio.gz`)
    // cannot boot with this Habitat, so it counts as missing.
    let present = FILES.iter().all(|f| dir.join(f).exists());
    let version = fs::read_to_string(dir.join("VERSION")).ok();
    match (present, version.as_deref().map(str::trim)) {
        (true, None) => return Ok(ImageState::Custom),
        (true, Some(v)) if v == IMAGE_VERSION => return Ok(ImageState::Current),
        _ => {}
    }
    download(
        dir,
        &format!("{RELEASES}/{IMAGE_VERSION}"),
        crate::vm::Arch::for_this_machine().name(),
        progress,
    )?;
    Ok(ImageState::Downloaded)
}

/// Downloads the files for `arch` from `base`, checks them and moves them
/// into `dir`. Nothing in `dir` changes unless every file arrived and matched.
pub fn download(
    dir: &Path,
    base: &str,
    arch: &str,
    progress: impl Fn(&str),
) -> Result<(), BodyError> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(600)))
        .build()
        .into();
    let fetch = |name: &str| -> Result<Vec<u8>, BodyError> {
        let url = format!("{base}/{name}");
        let failed = |e: String| BodyError::Unavailable(format!("cannot download {url}: {e}"));
        let mut response = agent.get(&url).call().map_err(|e| failed(e.to_string()))?;
        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(MAX_BYTES)
            .read_to_end(&mut bytes)
            .map_err(|e| failed(e.to_string()))?;
        Ok(bytes)
    };

    let sums = String::from_utf8(fetch("SHA256SUMS")?)
        .map_err(|_| BodyError::Unavailable("SHA256SUMS is not text".into()))?;
    fs::create_dir_all(dir)?;
    let staging = dir.join(".download");
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;
    for name in FILES {
        progress(&format!("Downloading the VM image: {name}..."));
        let remote = format!("{arch}-{name}");
        let bytes = fetch(&remote)?;
        let expected = expected_sum(&sums, &remote).ok_or_else(|| {
            BodyError::Unavailable(format!("SHA256SUMS has no entry for {remote}"))
        })?;
        let actual = hex(&Sha256::digest(&bytes));
        if actual != expected {
            let _ = fs::remove_dir_all(&staging);
            return Err(BodyError::Unavailable(format!(
                "{name} does not match its checksum; not using it"
            )));
        }
        fs::write(staging.join(name), bytes)?;
    }
    for name in FILES {
        fs::rename(staging.join(name), dir.join(name))?;
    }
    fs::write(dir.join("VERSION"), format!("{IMAGE_VERSION}\n"))?;
    let _ = fs::remove_dir_all(&staging);
    let _ = fs::remove_file(dir.join(OLD_INITRD));
    Ok(())
}

/// The checksum for `name` in `sha256sum` output (`<hex>  <name>`).
fn expected_sum(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (sum, file) = line.split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name).then(|| sum.to_ascii_lowercase())
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    /// Serves fixed files over HTTP on localhost.
    fn serve(files: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let body = files
                    .iter()
                    .find(|(name, _)| path == format!("/{name}"))
                    .map(|(_, b)| b.clone());
                let (status, body) = match body {
                    Some(b) => ("200 OK", b),
                    None => ("404 Not Found", b"missing".to_vec()),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        base
    }

    fn sums(files: &[(&str, &[u8])]) -> Vec<u8> {
        files
            .iter()
            .map(|(n, b)| format!("{}  {n}\n", hex(&Sha256::digest(b))))
            .collect::<String>()
            .into_bytes()
    }

    #[test]
    fn downloads_and_checks_every_file() {
        let kernel = b"kernel".to_vec();
        let boot = b"boot".to_vec();
        let rootfs = b"rootfs".to_vec();
        let base = serve(vec![
            (
                "SHA256SUMS",
                sums(&[
                    ("aarch64-vmlinuz", &kernel),
                    ("aarch64-boot.cpio.gz", &boot),
                    ("aarch64-rootfs.img", &rootfs),
                    ("x86_64-vmlinuz", b"another kernel"),
                ]),
            ),
            ("aarch64-vmlinuz", kernel.clone()),
            ("aarch64-boot.cpio.gz", boot.clone()),
            ("aarch64-rootfs.img", rootfs.clone()),
        ]);
        let dir = tempfile::tempdir().unwrap();
        // An older release, replaced by this one.
        fs::write(dir.path().join(OLD_INITRD), "old").unwrap();
        fs::write(dir.path().join("VERSION"), "image-v0.2.0\n").unwrap();
        download(dir.path(), &base, "aarch64", |_| {}).unwrap();
        assert_eq!(fs::read(dir.path().join("vmlinuz")).unwrap(), kernel);
        assert_eq!(fs::read(dir.path().join("rootfs.img")).unwrap(), rootfs);
        assert!(!dir.path().join(OLD_INITRD).exists());
        assert_eq!(
            fs::read_to_string(dir.path().join("VERSION"))
                .unwrap()
                .trim(),
            IMAGE_VERSION
        );
        assert_eq!(ensure(dir.path(), |_| {}).unwrap(), ImageState::Current);
    }

    #[test]
    fn a_file_that_does_not_match_is_never_used() {
        let base = serve(vec![
            (
                "SHA256SUMS",
                sums(&[
                    ("x86_64-vmlinuz", b"good"),
                    ("x86_64-boot.cpio.gz", b"x"),
                    ("x86_64-rootfs.img", b"y"),
                ]),
            ),
            ("x86_64-vmlinuz", b"tampered".to_vec()),
            ("x86_64-boot.cpio.gz", b"x".to_vec()),
            ("x86_64-rootfs.img", b"y".to_vec()),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let err = download(dir.path(), &base, "x86_64", |_| {}).unwrap_err();
        assert!(err.to_string().contains("checksum"), "{err}");
        assert!(!dir.path().join("vmlinuz").exists());
        assert!(!dir.path().join("VERSION").exists());
    }

    #[test]
    fn a_hand_built_image_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        for f in FILES {
            fs::write(dir.path().join(f), "mine").unwrap();
        }
        assert_eq!(ensure(dir.path(), |_| {}).unwrap(), ImageState::Custom);
        assert_eq!(
            fs::read_to_string(dir.path().join("vmlinuz")).unwrap(),
            "mine"
        );
    }
}
