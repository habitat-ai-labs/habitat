//! Retry transport failures only. A completed test, including a failing
//! assertion, is final. Never interpret untrusted guest text as a retry hint.
use super::{Environment, Result, Step};
use crate::review::review_hash;
use habitat_bodies::BodyError;
use serde::Serialize;
use std::{
    error::Error,
    fs,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug, Serialize)]
pub(super) struct Attempt {
    side: &'static str,
    number: u8,
    outcome: &'static str,
    error: Option<String>,
}

pub(super) fn note(attempts: &[Attempt]) -> &'static str {
    let resumed = attempts.iter().any(|a| a.number == 0);
    let retried = attempts.iter().any(|a| a.number > 1);
    match (resumed, retried) {
        (true, true) => " Reused a completed check and retried an interrupted VM connection.",
        (true, false) => " Reused a completed check from this review.",
        (false, true) => " Retried an interrupted VM connection.",
        (false, false) => "",
    }
}

fn transient(err: &(dyn Error + 'static)) -> bool {
    match err.downcast_ref::<BodyError>() {
        Some(BodyError::Io(e)) => matches!(
            e.kind(),
            ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::UnexpectedEof
                | ErrorKind::Interrupted
                | ErrorKind::ConnectionRefused
        ),
        Some(BodyError::Unavailable(message)) => message == "the VM closed the connection",
        _ => false,
    }
}

pub(super) fn execute(
    side: &'static str,
    retries: u8,
    checkpoint: Option<&Checkpoint>,
    attempts: &mut Vec<Attempt>,
    steps: &mut Vec<Step>,
    mut run: impl FnMut(u8, &mut Vec<Step>) -> Result<bool>,
) -> Result<bool> {
    if let Some((passed, saved)) = checkpoint.and_then(|cp| cp.read(side)) {
        *steps = saved;
        attempts.push(Attempt {
            side,
            number: 0,
            outcome: if passed {
                "resumed_passed"
            } else {
                "resumed_failed"
            },
            error: None,
        });
        println!("Resumed completed VM check ({side}).");
        return Ok(passed);
    }
    let mut number = 1;
    loop {
        steps.clear();
        let result = run(number, steps);
        let retry = number <= retries && result.as_ref().is_err_and(|e| transient(e.as_ref()));
        attempts.push(Attempt {
            side,
            number,
            outcome: match &result {
                Ok(true) => "passed",
                Ok(false) => "failed",
                Err(_) if retry => "retrying",
                Err(_) => "error",
            },
            error: result.as_ref().err().map(ToString::to_string),
        });
        if let (Some(cp), Ok(passed)) = (checkpoint, &result)
            && let Err(err) = cp.save(side, *passed, steps)
        {
            eprintln!("Could not save VM checkpoint: {err}");
        }
        if !retry {
            return result;
        }
        println!(
            "VM connection interrupted ({side}). Retrying in a fresh VM ({number}/{retries})."
        );
        std::thread::sleep(Duration::from_millis(250 << (number - 1)));
        number += 1;
    }
}

// These files live in the private review history, outside the workspace and
// the dependency cache. Only a completed guest run can create a checkpoint.
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug)]
pub(super) struct Checkpoint {
    dir: PathBuf,
    key: String,
}

impl Checkpoint {
    pub(super) fn new(
        plan: &Environment,
        images: &Path,
        logs: &Path,
        head: &str,
        tar: &[u8],
        patch: Option<&str>,
        source: Option<&str>,
    ) -> Option<Self> {
        let root = plan.resume_dir.as_ref()?;
        let config = habitat_bodies::VmConfig::find(images, logs).ok()?;
        let mut files = vec![];
        for path in [
            config.kernel,
            config.initrd,
            config.rootfs,
            config.qemu,
            std::env::current_exe().ok()?,
        ]
        .into_iter()
        .chain(config.guest)
        {
            let meta = fs::metadata(&path).ok()?;
            files.push((path, meta.len(), meta.modified().ok()?));
        }
        let inputs = serde_json::to_vec(&(
            "vm-check-v2",
            head,
            review_hash(tar),
            patch,
            source,
            files,
            plan.cpu,
            plan.memory_mib,
            plan.timeout_seconds,
            &plan.setup,
            &plan.test,
            plan.preset,
            &plan.cache,
            (
                &plan.compose,
                &plan.ready,
                plan.ready_timeout_seconds,
                &plan.seed,
                plan.scratch_mib,
            ),
        ))
        .ok()?;
        Some(Self {
            dir: root.join(logs.file_name()?),
            key: review_hash(&inputs),
        })
    }

    fn path(&self, side: &str) -> PathBuf {
        self.dir.join(format!("{side}.json"))
    }

    fn read(&self, side: &str) -> Option<(bool, Vec<Step>)> {
        let file = fs::File::open(self.path(side)).ok()?;
        if file.metadata().ok()?.modified().ok()?.elapsed().ok()? > MAX_AGE {
            return None;
        }
        let mut bytes = vec![];
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > MAX_BYTES || bytes.len() <= 64 {
            return None;
        }
        let (digest, payload) = bytes.split_at(64);
        if digest != review_hash(payload).as_bytes() {
            return None;
        }
        let (key, which, passed, steps): (String, String, bool, Vec<Step>) =
            serde_json::from_slice(payload).ok()?;
        (key == self.key && which == side && !steps.is_empty()).then_some((passed, steps))
    }

    fn save(&self, side: &str, passed: bool, steps: &[Step]) -> Result<()> {
        let payload = serde_json::to_vec(&(&self.key, side, passed, steps))?;
        if payload.len() as u64 + 64 > MAX_BYTES {
            return Ok(());
        }
        fs::create_dir_all(&self.dir)?;
        let path = self.path(side);
        let tmp = path.with_extension(format!("{}.part", std::process::id()));
        let mut bytes = review_hash(&payload).into_bytes();
        bytes.extend(payload);
        fs::write(&tmp, bytes)?;
        fs::rename(tmp, path)?;
        Ok(())
    }

    pub(super) fn clear(&self) {
        for side in ["before", "after"] {
            let _ = fs::remove_file(self.path(side));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resume_distinguishes_test_failures_from_interrupted_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let cp = Checkpoint {
            dir: tmp.path().to_owned(),
            key: "review-a".into(),
        };
        let mut attempts = vec![];
        let mut steps = vec![];
        for passed in [true, false] {
            assert_eq!(
                execute(
                    "before",
                    1,
                    Some(&cp),
                    &mut attempts,
                    &mut steps,
                    |_, steps| {
                        steps.push(Step::cache("hit"));
                        Ok(passed)
                    }
                )
                .unwrap(),
                passed
            );
            assert!(
                execute(
                    "after",
                    1,
                    Some(&cp),
                    &mut attempts,
                    &mut steps,
                    |_, _| Err("setup failed".into())
                )
                .is_err()
            );
            assert!(cp.read("after").is_none());
            assert_eq!(
                execute(
                    "before",
                    1,
                    Some(&cp),
                    &mut attempts,
                    &mut steps,
                    |_, _| panic!("reran completed side")
                )
                .unwrap(),
                passed
            );
            assert_eq!(attempts.last().unwrap().number, 0);
            assert!(note(&attempts).contains("Reused"));
            assert_eq!(steps[0].stdout, "hit");
            cp.clear();
            assert!(cp.read("before").is_none());
        }
    }

    #[test]
    fn rejects_stale_moved_corrupt_and_oversized_checkpoints() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cp = Checkpoint {
            dir: tmp.path().to_owned(),
            key: "first".into(),
        };
        cp.save("before", true, &[Step::cache("hit")]).unwrap();
        let path = cp.path("before");
        fs::copy(&path, cp.path("after")).unwrap();
        assert!(cp.read("after").is_none());
        cp.key = "second".into();
        assert!(cp.read("before").is_none());
        cp.key = "first".into();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::SystemTime::now() - MAX_AGE - Duration::from_secs(10))
            .unwrap();
        assert!(cp.read("before").is_none());
        drop(file);
        let mut bytes = fs::read(&path).unwrap();
        bytes[0] ^= 1;
        fs::write(&path, bytes).unwrap();
        assert!(cp.read("before").is_none());
        fs::write(&path, vec![0; MAX_BYTES as usize + 1]).unwrap();
        assert!(cp.read("before").is_none());
    }

    #[test]
    fn retries_only_transport_errors_and_keeps_final_steps() {
        let mut attempts = vec![];
        let mut steps = vec![];
        let ran = execute("after", 2, None, &mut attempts, &mut steps, |n, steps| {
            assert!(steps.is_empty());
            if n == 1 {
                steps.push(Step::cache("miss"));
                return Err(BodyError::Io(ErrorKind::ConnectionReset.into()).into());
            }
            Ok(false)
        })
        .unwrap();
        assert!(!ran);
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].outcome, "retrying");
        assert_eq!(attempts[1].outcome, "failed");
        assert!(note(&attempts).contains("Retried"));
        assert!(steps.is_empty());
        for err in [
            BodyError::Guest("the VM closed the connection".into()),
            BodyError::Unavailable("missing image".into()),
            BodyError::Io(ErrorKind::TimedOut.into()),
        ] {
            assert!(!transient(&err));
        }
    }

    #[test]
    fn transport_retries_are_bounded() {
        for retries in [0, 1] {
            let mut attempts = vec![];
            let result = execute(
                "before",
                retries,
                None,
                &mut attempts,
                &mut vec![],
                |_, _| Err(BodyError::Unavailable("the VM closed the connection".into()).into()),
            );
            assert!(result.is_err());
            assert_eq!(attempts.len(), retries as usize + 1);
            assert_eq!(attempts.last().unwrap().outcome, "error");
        }
    }
}
