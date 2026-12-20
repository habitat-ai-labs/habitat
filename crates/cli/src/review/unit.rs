//! Opt-in verification. Only the trusted base supplies commands. Each side
//! of a comparison runs in a fresh offline guest, with no host file mirror.
use habitat_bodies::{Body, Exec, VmBody, VmConfig, vm};
use serde::{Deserialize, Serialize};
use std::{
    error::Error,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Default, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Level {
    #[default]
    Static,
    Unit,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Verification {
    level: Level,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Environment {
    cpu: u32,
    memory_mib: u32,
    timeout_seconds: u64,
    setup: Vec<String>,
    test: Vec<String>,
}

impl Default for Environment {
    fn default() -> Self {
        Self {
            cpu: 2,
            memory_mib: 1024,
            timeout_seconds: 300,
            setup: vec![],
            test: vec![],
        }
    }
}

impl Verification {
    pub fn plan<'a>(&self, env: Option<&'a Environment>) -> Result<Option<&'a Environment>> {
        if self.level == Level::Static {
            if env.is_some() {
                return Err("[environment] requires [verification] level = \"unit\"".into());
            }
            return Ok(None);
        }
        let e = env.ok_or("unit verification requires [environment] with test commands")?;
        if !(1..=habitat_core::definition::MAX_VM_CPUS).contains(&e.cpu)
            || !(vm::MIN_MEMORY_MIB..=vm::MAX_MEMORY_MIB).contains(&e.memory_mib)
            || !(1..=3600).contains(&e.timeout_seconds)
        {
            return Err(
                "invalid unit VM settings: cpu 1-64, memory_mib 256-65536, timeout_seconds 1-3600"
                    .into(),
            );
        }
        if e.test.is_empty()
            || e.test
                .iter()
                .chain(&e.setup)
                .any(|c| c.trim().is_empty() || c.contains('\0'))
        {
            return Err("unit verification needs non-empty commands and at least one test".into());
        }
        Ok(Some(e))
    }
}

#[derive(Debug, Serialize)]
struct Step {
    stage: &'static str,
    index: usize,
    exit: Option<i32>,
    timed_out: bool,
    truncated: bool,
    stdout: String,
    stderr: String,
}

#[derive(Debug, Serialize)]
pub(super) struct Evidence {
    pub outcome: &'static str,
    before: Vec<Step>,
    after: Vec<Step>,
    error: Option<String>,
}

impl Evidence {
    pub fn incomplete(&self) -> bool {
        !matches!(
            self.outcome,
            "passed" | "passed_both" | "failed_then_passed"
        )
    }
}

fn archive(repo: &Path, head: &str) -> Result<Vec<u8>> {
    // Bound the transfer before allocating the protocol's base64 payload.
    const LIMIT: u64 = 64 * 1024 * 1024;
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["archive", "--format=tar", head])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()
        .unwrap()
        .take(LIMIT + 1)
        .read_to_end(&mut bytes);
    if read.is_err() || bytes.len() as u64 > LIMIT {
        let _ = child.kill();
        let _ = child.wait();
        read?;
        return Err("repository archive exceeds the 64 MiB unit verification limit".into());
    }
    if !child.wait()?.success() {
        return Err("git archive failed".into());
    }
    Ok(bytes)
}

impl Environment {
    fn run(
        &self,
        images: &Path,
        logs: &Path,
        tar: &[u8],
        patch: Option<&str>,
        steps: &mut Vec<Step>,
    ) -> Result<bool> {
        std::fs::create_dir_all(logs)?;
        let mut config = VmConfig::find(images, logs)?;
        config.cpus = self.cpu;
        config.memory_mib = self.memory_mib;
        config.network = None;
        let mut vm = VmBody::new(config, logs.join("empty"));
        vm.start()?;
        let start = Instant::now();
        let mut execute =
            |stage: &'static str, index: usize, line: &str, input: Option<&[u8]>| -> Result<bool> {
                let remaining = Duration::from_secs(self.timeout_seconds)
                    .checked_sub(start.elapsed())
                    .ok_or("unit timeout")?;
                let mut exec = Exec::sh(line).timeout(remaining);
                exec.stdin = input.map(Vec::from);
                let out = vm.exec_private(&exec)?;
                let clip = |bytes: &[u8]| {
                    String::from_utf8_lossy(&bytes[..bytes.len().min(8192)]).into_owned()
                };
                steps.push(Step {
                    stage,
                    index,
                    exit: out.code,
                    timed_out: out.timed_out,
                    truncated: out.truncated || out.stdout.len() > 8192 || out.stderr.len() > 8192,
                    stdout: clip(&out.stdout),
                    stderr: clip(&out.stderr),
                });
                if out.timed_out || out.code.is_none() {
                    return Err(format!("{stage} timed out or was interrupted").into());
                }
                if !out.success() && (stage != "test" || matches!(out.code, Some(126 | 127))) {
                    return Err(format!("{stage} command {index} could not complete").into());
                }
                Ok(out.success())
            };
        execute("prepare", 1, "tar -xf -", Some(tar))?;
        if let Some(diff) = patch {
            execute(
                "patch",
                1,
                "git apply --whitespace=nowarn -",
                Some(diff.as_bytes()),
            )?;
        }
        for (i, line) in self.setup.iter().enumerate() {
            execute("setup", i + 1, line, None)?;
        }
        for (i, line) in self.test.iter().enumerate() {
            if !execute("test", i + 1, line, None)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn verify(
        &self,
        images: &Path,
        logs: &Path,
        repo: &Path,
        head: &str,
        patch: Option<&str>,
    ) -> Evidence {
        let mut report = Evidence {
            outcome: "error",
            before: vec![],
            after: vec![],
            error: None,
        };
        let result = (|| -> Result<&'static str> {
            let tar = archive(repo, head)?;
            let before = self.run(images, &logs.join("before"), &tar, None, &mut report.before)?;
            if patch.is_none() {
                return Ok(if before { "passed" } else { "failed" });
            }
            let after = self.run(images, &logs.join("after"), &tar, patch, &mut report.after)?;
            Ok(match (before, after) {
                (true, true) => "passed_both",
                (false, true) => "failed_then_passed",
                (true, false) => "regression",
                (false, false) => "failed_both",
            })
        })();
        match result {
            Ok(outcome) => report.outcome = outcome,
            Err(error) => report.error = Some(error.to_string()),
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::Config;
    #[test]
    fn opt_in_requires_a_valid_plan() {
        let config: Config = toml::from_str("").unwrap();
        assert!(config.verification.plan(None).unwrap().is_none());
        let v = Verification { level: Level::Unit };
        assert!(v.plan(None).is_err());
        for bad in [
            "cpu=0",
            "memory_mib=1",
            "timeout_seconds=0",
            "test=[]",
            "setup=[' ']",
        ] {
            let mut env: Environment = toml::from_str(bad).unwrap();
            if !bad.starts_with("test") {
                env.test.push("true".into());
            }
            assert!(v.plan(Some(&env)).is_err(), "{bad}");
        }
    }

    #[test]
    fn missing_vm_never_executes_a_host_command() {
        let temp = tempfile::tempdir().unwrap();
        let env = Environment {
            test: vec!["echo oops > unexpected".into()],
            ..Environment::default()
        };
        let mut steps = vec![];
        assert!(
            env.run(temp.path(), temp.path(), &[], None, &mut steps)
                .is_err()
        );
        assert!(steps.is_empty());
    }

    #[test]
    #[ignore = "needs QEMU and HABITAT_TEST_VM_IMAGES"]
    fn verifies_a_patch_in_two_clean_guests() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .current_dir(repo)
                    .args([
                        "-c",
                        "user.name=test",
                        "-c",
                        "user.email=test@example.org",
                        "-c",
                        "commit.gpgsign=false",
                        "-c",
                        "core.autocrlf=false"
                    ])
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        git(&["init", "-q"]);
        std::fs::write(repo.join("price.py"), "price = 0\n").unwrap();
        git(&["add", "price.py"]);
        git(&["commit", "-qm", "fixture"]);
        std::fs::write(repo.join("price.py"), "price = 99\n").unwrap();
        let config: Config=toml::from_str(r#"
[verification]
level = "unit"
[environment]
cpu = 1
memory_mib = 512
timeout_seconds = 30
setup = ["test ! -e .git && test ! -e ran && touch ran"]
test = ["test -f ran && test $(ls /sys/class/net) = lo && test $(nproc) = 1", "python3 -c 'from price import price; assert price == 1'"]
"#).unwrap();
        let env = config
            .verification
            .plan(config.environment.as_ref())
            .unwrap()
            .unwrap();
        let images = std::path::PathBuf::from(std::env::var_os("HABITAT_TEST_VM_IMAGES").unwrap());
        let patch = "--- a/price.py\n+++ b/price.py\n@@ -1 +1 @@\n-price = 0\n+price = 1\n";
        let evidence = env.verify(&images, &repo.join("logs"), repo, "HEAD", Some(patch));
        assert_eq!(evidence.outcome, "failed_then_passed", "{evidence:?}");
        assert_eq!(evidence.before.last().unwrap().index, 2);
        assert_eq!(
            std::fs::read_to_string(repo.join("price.py")).unwrap(),
            "price = 99\n"
        );
        assert!(!repo.join("ran").exists());
    }
}
