//! Opt-in verification. Only the trusted base supplies commands. Each side
//! of a comparison runs in a fresh guest, with no host file mirror.
mod cache;
mod recovery;
pub(super) use cache::Options as CacheOptions;
use habitat_bodies::{Body, Exec, VmBody, VmConfig, vm};
use habitat_broker::{EgressPolicy, Proxy, ProxyConfig};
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
    /// Unit, with the project's services running in Docker.
    Full,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Verification {
    level: Level,
    retries: Option<u8>,
}

#[derive(Debug, Default, Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Preset {
    #[default]
    Offline,
    PackageRegistries,
    ContainerRegistries,
    /// Package and container registries.
    Registries,
}

impl Preset {
    fn policy(self) -> Option<EgressPolicy> {
        match self {
            Self::Offline => None,
            Self::PackageRegistries => Some(EgressPolicy::package_registries()),
            Self::ContainerRegistries => Some(EgressPolicy::container_registries()),
            Self::Registries => Some(EgressPolicy::registries()),
        }
    }

    fn pulls_images(self) -> bool {
        matches!(self, Self::ContainerRegistries | Self::Registries)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Network {
    preset: Preset,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Environment {
    #[serde(skip)]
    preset: Preset,
    #[serde(skip)]
    cache: CacheOptions,
    #[serde(skip)]
    cache_dir: std::path::PathBuf,
    #[serde(skip)]
    retries: u8,
    #[serde(skip)]
    resume_dir: Option<std::path::PathBuf>,
    cpu: u32,
    memory_mib: u32,
    timeout_seconds: u64,
    setup: Vec<String>,
    test: Vec<String>,
    /// Full verification: the Compose file of the services, in the repository.
    compose: Option<String>,
    /// Commands that pass once the services are ready, each retried.
    ready: Vec<String>,
    ready_timeout_seconds: u64,
    /// Commands that load data into the running services, before the tests.
    seed: Vec<String>,
    /// The scratch disk for Docker's images, in MiB.
    scratch_mib: u64,
}

impl Default for Environment {
    fn default() -> Self {
        Self {
            preset: Preset::Offline,
            cache: CacheOptions::default(),
            cache_dir: Default::default(),
            retries: 1,
            resume_dir: None,
            cpu: 2,
            memory_mib: 1024,
            timeout_seconds: 300,
            setup: vec![],
            test: vec![],
            compose: None,
            ready: vec![],
            ready_timeout_seconds: 120,
            seed: vec![],
            scratch_mib: 8192,
        }
    }
}

impl Verification {
    pub fn plan(&self, env: Option<Environment>, network: Network) -> Result<Option<Environment>> {
        if self.level == Level::Static {
            if self.retries.is_some() {
                return Err("verification.retries requires unit verification".into());
            }
            if env.is_some() || network.preset != Preset::Offline {
                return Err(
                    "[environment] requires [verification] level = \"unit\" or \"full\"".into(),
                );
            }
            return Ok(None);
        }
        let mut e = env.ok_or("unit verification requires [environment] with test commands")?;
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
        e.retries = self.retries.unwrap_or(1);
        if e.retries > 2 {
            return Err("verification.retries must be 0-2".into());
        }
        e.preset = network.preset;
        services(self.level == Level::Full, &e)?;
        Ok(Some(e))
    }
}

/// Checks the services settings: they come with full verification only.
fn services(full: bool, e: &Environment) -> Result<()> {
    let Some(compose) = &e.compose else {
        if full {
            return Err(
                "full verification needs [environment] compose, the Compose file of the services"
                    .into(),
            );
        }
        if !e.ready.is_empty() || !e.seed.is_empty() {
            return Err(
                "[environment] ready and seed need level = \"full\" and a compose file".into(),
            );
        }
        return Ok(());
    };
    if !full {
        return Err("[environment] compose needs [verification] level = \"full\"".into());
    }
    let safe = |c: char| c.is_ascii_alphanumeric() || "._-/".contains(c);
    if compose.is_empty()
        || compose.starts_with('/')
        || !compose.chars().all(safe)
        || compose
            .split('/')
            .any(|part| part.is_empty() || part == "..")
    {
        return Err("compose must be a relative path in the repository, with letters, digits, ., _, - and /".into());
    }
    if e.ready.is_empty() {
        return Err("full verification needs [environment] ready: commands that pass once the services answer".into());
    }
    if e.ready
        .iter()
        .chain(&e.seed)
        .any(|c| c.trim().is_empty() || c.contains('\0'))
    {
        return Err("[environment] ready and seed commands must not be empty".into());
    }
    if !e.preset.pulls_images() {
        return Err("full verification pulls images: set [network] preset = \"container-registries\", or \"registries\" to also reach package registries".into());
    }
    if !(1..=3600).contains(&e.ready_timeout_seconds) || !(1024..=262_144).contains(&e.scratch_mib)
    {
        return Err(
            "invalid services settings: ready_timeout_seconds 1-3600, scratch_mib 1024-262144"
                .into(),
        );
    }
    Ok(())
}

#[derive(Debug, Serialize, Deserialize)]
struct Step {
    stage: String,
    index: usize,
    exit: Option<i32>,
    timed_out: bool,
    truncated: bool,
    stdout: String,
    stderr: String,
}

impl Step {
    fn cache(status: &str) -> Self {
        Self {
            stage: "cache".into(),
            index: 0,
            exit: None,
            timed_out: false,
            truncated: false,
            stdout: status.into(),
            stderr: String::new(),
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct Evidence {
    pub outcome: &'static str,
    setup_network: Preset,
    #[serde(skip)]
    checkpoint: Option<recovery::Checkpoint>,
    attempts: Vec<recovery::Attempt>,
    before: Vec<Step>,
    after: Vec<Step>,
    error: Option<String>,
}

impl Evidence {
    pub fn clear_checkpoint(&self) {
        if let Some(cp) = &self.checkpoint {
            cp.clear();
        }
    }

    // Only publish fixed descriptions. Guest output, errors and generated source
    // can contain private data or markup, and stay in the local report.
    pub fn recovery_note(&self) -> &'static str {
        recovery::note(&self.attempts)
    }

    pub fn description(&self) -> String {
        let text = match self.outcome {
            "passed" => "Passed on the PR head. No combined patch was tested.",
            "failed" => "Failed on the PR head. No combined patch was tested.",
            "passed_both" => "Passed on both the PR head and the combined patch.",
            "failed_then_passed" => "Failed on the PR head and passed with the combined patch.",
            "regression" => "Passed on the PR head and failed with the combined patch.",
            "failed_both" => "Failed on both the PR head and the combined patch.",
            _ => "The suite could not complete.",
        };
        format!("{text}{}", self.recovery_note())
    }

    #[cfg(test)]
    pub(super) fn fixture(outcome: &'static str) -> Self {
        Self {
            outcome,
            setup_network: Preset::Offline,
            checkpoint: None,
            attempts: vec![],
            before: vec![],
            after: vec![],
            error: None,
        }
    }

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
    pub fn enable_resume(&mut self, folder: std::path::PathBuf) {
        self.resume_dir = Some(folder);
    }

    /// Whether this plan runs services with Docker.
    pub fn has_services(&self) -> bool {
        self.compose.is_some()
    }

    /// Refuses cache settings that can't work with this plan.
    pub fn check_cache(&self, cache: &CacheOptions) -> Result<()> {
        if self.has_services() && !cache.prepare.is_empty() {
            return Err("[cache] prepare can't be combined with full verification yet: the services' images are pulled after the change is in the VM".into());
        }
        Ok(())
    }

    pub fn enable_cache(&mut self, cache: CacheOptions, folder: std::path::PathBuf) {
        self.cache = cache;
        self.cache_dir = folder;
    }

    fn run(
        &self,
        images: &Path,
        logs: &Path,
        tar: &[u8],
        patch: Option<&str>,
        steps: &mut Vec<Step>,
        regression: Option<&str>,
    ) -> Result<bool> {
        std::fs::create_dir_all(logs)?;
        let mut config = VmConfig::find(images, logs)?;
        config.cpus = self.cpu;
        config.memory_mib = self.memory_mib;
        if self.compose.is_some() {
            config.scratch_mib = Some(self.scratch_mib);
        }
        let warmup = !self.cache.prepare.is_empty();
        let needs_network = !self.setup.is_empty() || warmup || self.compose.is_some();
        let proxy = match self.preset.policy() {
            Some(policy) if needs_network => {
                let mut policy = ProxyConfig::new(policy);
                policy.log = Some(logs.join("egress.jsonl"));
                Some(Proxy::start(policy)?)
            }
            _ => None,
        };
        config.network = proxy.as_ref().map(Proxy::port);
        let mut vm = VmBody::new(config, logs.join("empty"));
        vm.start()?;
        let start = Instant::now();
        let cache = if self.cache.enabled {
            Some(cache::Entry::new(self, images, tar, patch, start)?)
        } else {
            None
        };
        let hit = if let Some(entry) = &cache {
            let hit = entry.restore(&vm)?;
            steps.push(Step::cache(if hit { "hit" } else { "miss" }));
            hit
        } else {
            false
        };
        let execute = |vm: &VmBody,
                       steps: &mut Vec<Step>,
                       stage: &'static str,
                       index: usize,
                       line: &str,
                       input: Option<&[u8]>|
         -> Result<bool> {
            let remaining = Duration::from_secs(self.timeout_seconds)
                .checked_sub(start.elapsed())
                .ok_or("unit timeout")?;
            let mut exec = match stage {
                "regression" => Exec::new(
                    "python3",
                    &["-I", "-c", include_str!("regression_runner.py")],
                ),
                // The command comes on stdin, so it is never quoted into the loop.
                "ready" => Exec::sh(&format!(
                    "cmd=$(cat); end=$(($(date +%s) + {})); \
                     until sh -c \"$cmd\"; do \
                     [ \"$(date +%s)\" -lt \"$end\" ] || exit 1; sleep 2; done",
                    self.ready_timeout_seconds
                )),
                _ => Exec::sh(line),
            }
            .timeout(remaining);
            if self.cache.enabled {
                cache::configure(&mut exec);
            }
            exec.stdin = input.map(Vec::from);
            let out = vm.exec_private(&exec)?;
            let clip = |bytes: &[u8]| {
                String::from_utf8_lossy(&bytes[..bytes.len().min(8192)]).into_owned()
            };
            steps.push(Step {
                stage: stage.into(),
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
            if stage == "regression" {
                return match out.code {
                    Some(10) => Ok(true),
                    Some(11) => Ok(false),
                    _ => Err("regression did not complete exactly one unittest".into()),
                };
            }
            if !out.success() && stage == "ready" {
                return Err(format!(
                    "the services were not ready: ready command {index} did not pass within {}s",
                    self.ready_timeout_seconds
                )
                .into());
            }
            if !out.success() && (stage != "test" || matches!(out.code, Some(126 | 127))) {
                return Err(format!("{stage} command {index} could not complete").into());
            }
            Ok(out.success())
        };
        if warmup {
            if !hit {
                for (i, line) in self.cache.prepare.iter().enumerate() {
                    execute(&vm, steps, "cache.prepare", i + 1, line, None)?;
                }
            }
            vm.disconnect_network();
            if !hit && let Some(entry) = &cache {
                steps.push(Step::cache(entry.save(&vm).unwrap_or("write_failed")));
            }
        }
        execute(&vm, steps, "prepare", 1, "tar -xf -", Some(tar))?;
        if let Some(diff) = patch {
            execute(
                &vm,
                steps,
                "patch",
                1,
                "git apply --whitespace=nowarn -",
                Some(diff.as_bytes()),
            )?;
        }
        for (i, line) in self.setup.iter().enumerate() {
            execute(&vm, steps, "setup", i + 1, line, None)?;
        }
        let compose = self.compose.as_ref().map(|file| {
            format!("docker compose -f {file} -f /tmp/habitat-services.override.yaml --ansi never")
        });
        if let (Some(file), Some(compose)) = (&self.compose, &compose) {
            execute(&vm, steps, "services", 1, "habitat-docker start", None)?;
            let images = format!(
                "set -e\npython3 -I -c \"$(cat)\" {file} >/dev/null\n\
                 {compose} pull --ignore-buildable --quiet\n{compose} build --quiet"
            );
            execute(
                &vm,
                steps,
                "services",
                2,
                &images,
                Some(include_str!("services_override.py").as_bytes()),
            )?;
        }
        if !warmup {
            vm.disconnect_network();
        }
        drop(proxy);
        if !warmup
            && !hit
            && let Some(entry) = &cache
        {
            steps.push(Step::cache(entry.save(&vm).unwrap_or("write_failed")));
        }
        let result = (|| {
            if let Some(compose) = &compose {
                execute(&vm, steps, "services", 3, &format!("{compose} up -d"), None)?;
                for (i, line) in self.ready.iter().enumerate() {
                    execute(&vm, steps, "ready", i + 1, line, Some(line.as_bytes()))?;
                }
                for (i, line) in self.seed.iter().enumerate() {
                    execute(&vm, steps, "seed", i + 1, line, None)?;
                }
            }
            // Generated code enters a separate guest only after setup, cache
            // export and network teardown. It cannot alter the configured
            // suite's results.
            if let Some(source) = regression {
                return execute(&vm, steps, "regression", 1, "", Some(source.as_bytes()));
            }
            for (i, line) in self.test.iter().enumerate() {
                if !execute(&vm, steps, "test", i + 1, line, None)? {
                    return Ok(false);
                }
            }
            Ok(true)
        })();
        if let Some(compose) = &compose {
            // The services' own logs are evidence too, whatever happened.
            let logs = Exec::sh(&format!(
                "{compose} logs --no-color --timestamps --tail 200"
            ))
            .timeout(Duration::from_secs(30));
            if let Ok(out) = vm.exec_private(&logs) {
                let text = |bytes: &[u8]| {
                    let tail = &bytes[bytes.len().saturating_sub(8192)..];
                    String::from_utf8_lossy(tail).into_owned()
                };
                steps.push(Step {
                    stage: "logs".into(),
                    index: 1,
                    exit: out.code,
                    timed_out: out.timed_out,
                    truncated: out.stdout.len() > 8192 || out.stderr.len() > 8192,
                    stdout: text(&out.stdout),
                    stderr: text(&out.stderr),
                });
            }
        }
        result
    }

    pub fn verify(
        &self,
        images: &Path,
        logs: &Path,
        repo: &Path,
        head: &str,
        patch: Option<&str>,
    ) -> Evidence {
        self.compare(images, logs, repo, head, patch, None)
    }

    pub(super) fn compare(
        &self,
        images: &Path,
        logs: &Path,
        repo: &Path,
        head: &str,
        patch: Option<&str>,
        regression: Option<&str>,
    ) -> Evidence {
        let mut report = Evidence {
            outcome: "error",
            setup_network: self.preset,
            checkpoint: None,
            attempts: vec![],
            before: vec![],
            after: vec![],
            error: None,
        };
        let result = (|| -> Result<&'static str> {
            let tar = archive(repo, head)?;
            report.checkpoint =
                recovery::Checkpoint::new(self, images, logs, head, &tar, patch, regression);
            let mut check = |side: &'static str, diff: Option<&str>, steps: &mut Vec<Step>| {
                recovery::execute(
                    side,
                    self.retries,
                    report.checkpoint.as_ref(),
                    &mut report.attempts,
                    steps,
                    |number, steps| {
                        let mut dir = logs.join(side);
                        if number > 1 {
                            dir = dir.join(format!("attempt-{number}"));
                        }
                        self.run(images, &dir, &tar, diff, steps, regression)
                    },
                )
            };
            let before = check("before", None, &mut report.before)?;
            if patch.is_none() {
                return Ok(if before { "passed" } else { "failed" });
            }
            let after = check("after", patch, &mut report.after)?;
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
        assert!(
            config
                .verification
                .plan(None, config.network)
                .unwrap()
                .is_none()
        );
        let v = Verification {
            level: Level::Unit,
            ..Default::default()
        };
        assert!(v.plan(None, Network::default()).is_err());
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
            assert!(v.plan(Some(env), Network::default()).is_err(), "{bad}");
        }
    }

    #[test]
    fn retry_limits_require_unit_verification() {
        let config: Config = toml::from_str("[verification]\nlevel='static'\nretries=1").unwrap();
        assert!(config.verification.plan(None, config.network).is_err());
        for n in 0..=3 {
            let config: Config = toml::from_str(&format!(
                "[verification]\nlevel='unit'\nretries={n}\n[environment]\ntest=['true']"
            ))
            .unwrap();
            let plan = config.verification.plan(config.environment, config.network);
            assert_eq!(plan.is_ok(), n <= 2);
        }
    }

    #[test]
    fn network_is_off_by_default_and_rejects_arbitrary_hosts() {
        let config: Config = toml::from_str("").unwrap();
        assert_eq!(config.network.preset, Preset::Offline);
        assert!(toml::from_str::<Config>("[network]\npreset='any'").is_err());
        assert!(
            toml::from_str::<Config>("[network]\npreset='package-registries'\nhosts=['*']")
                .is_err()
        );
        let config: Config = toml::from_str("[network]\npreset='package-registries'").unwrap();
        assert!(config.verification.plan(None, config.network).is_err());
    }

    fn full(extra: &str) -> Result<Option<Environment>> {
        let config: Config = toml::from_str(&format!(
            "[verification]\nlevel='full'\n[network]\npreset='container-registries'\n\
             [environment]\ntest=['true']\n{extra}"
        ))?;
        config.verification.plan(config.environment, config.network)
    }

    #[test]
    fn full_verification_needs_compose_ready_and_registries() {
        let ok = full("compose='deploy/compose.yaml'\nready=['curl -sf http://api/']").unwrap();
        assert!(ok.unwrap().has_services());
        for (extra, why) in [
            ("ready=['true']", "compose"),
            ("compose='compose.yaml'", "ready"),
            ("compose='/etc/compose.yaml'\nready=['true']", "relative"),
            ("compose='../compose.yaml'\nready=['true']", "relative"),
            ("compose='a b.yaml'\nready=['true']", "relative"),
            ("compose='compose.yaml'\nready=[' ']", "empty"),
            (
                "compose='compose.yaml'\nready=['true']\nscratch_mib=10",
                "scratch_mib",
            ),
        ] {
            let err = full(extra).unwrap_err().to_string();
            assert!(err.contains(why), "{extra}: {err}");
        }
        let offline: Config = toml::from_str(
            "[verification]\nlevel='full'\n[environment]\ntest=['true']\ncompose='c.yaml'\nready=['true']",
        )
        .unwrap();
        let err = offline
            .verification
            .plan(offline.environment, offline.network);
        assert!(
            err.unwrap_err()
                .to_string()
                .contains("container-registries")
        );
        let unit: Config = toml::from_str(
            "[verification]\nlevel='unit'\n[environment]\ntest=['true']\ncompose='c.yaml'\nready=['true']",
        )
        .unwrap();
        let err = unit.verification.plan(unit.environment, unit.network);
        assert!(err.unwrap_err().to_string().contains("level = \"full\""));
        let both: Config = toml::from_str(
            "[verification]\nlevel='full'\n[network]\npreset='registries'\n\
             [environment]\ntest=['true']\ncompose='c.yaml'\nready=['true']\nseed=['true']",
        )
        .unwrap();
        assert!(
            both.verification
                .plan(both.environment, both.network)
                .is_ok()
        );
    }

    #[test]
    fn full_verification_does_not_take_a_cache_prepared_before_the_change() {
        let plan = full("compose='c.yaml'\nready=['true']").unwrap().unwrap();
        let config: Config = toml::from_str("[cache]\nenabled=true\nprepare=['true']").unwrap();
        assert!(plan.check_cache(&config.cache).is_err());
        let config: Config = toml::from_str("[cache]\nenabled=true").unwrap();
        assert!(plan.check_cache(&config.cache).is_ok());
    }

    #[test]
    #[ignore = "needs QEMU and HABITAT_TEST_VM_IMAGES"]
    fn full_verification_builds_and_runs_services_on_both_sides() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .current_dir(repo)
                .args(["-c", "user.name=test", "-c", "user.email=test@example.org"])
                .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok);
        };
        git(&["init", "-q"]);
        std::fs::create_dir(repo.join("web")).unwrap();
        // An image built from nothing but the VM's busybox: no registry needed.
        std::fs::write(
            repo.join("web/Dockerfile"),
            "FROM scratch\nCOPY busybox /bin/busybox\nCOPY index.html /www/index.html\n\
             CMD [\"/bin/busybox\", \"sh\", \"-c\", \"echo web-started; \
             exec /bin/busybox httpd -f -p 8080 -h /www\"]\n",
        )
        .unwrap();
        std::fs::write(repo.join("web/index.html"), "price=1\n").unwrap();
        std::fs::write(
            repo.join("compose.yaml"),
            "services:\n  web:\n    build: ./web\n    hostname: webhost\n    ports: ['8080:8080']\n",
        )
        .unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "fixture"]);
        let config: Config = toml::from_str(
            r#"
[verification]
level = "full"
[network]
preset = "container-registries"
[environment]
memory_mib = 1024
timeout_seconds = 900
scratch_mib = 2048
setup = ["cp /bin/busybox web/busybox"]
compose = "compose.yaml"
ready = ["busybox wget -qO- http://webhost:8080/ >/dev/null"]
seed = ["busybox wget -qO- http://web:8080/ > seeded"]
test = ["grep -qx 'price=1' seeded"]
"#,
        )
        .unwrap();
        let env = config
            .verification
            .plan(config.environment, config.network)
            .unwrap()
            .unwrap();
        let images = std::path::PathBuf::from(std::env::var_os("HABITAT_TEST_VM_IMAGES").unwrap());
        let patch = "--- a/web/index.html\n+++ b/web/index.html\n@@ -1 +1 @@\n-price=1\n+price=2\n";
        let evidence = env.verify(&images, &repo.join("logs"), repo, "HEAD", Some(patch));
        assert_eq!(evidence.outcome, "regression", "{evidence:?}");
        let logs = evidence.before.iter().find(|s| s.stage == "logs").unwrap();
        assert!(logs.stdout.contains("web-started"), "{logs:?}");
        assert!(
            evidence
                .before
                .iter()
                .any(|s| s.stage == "ready" && s.exit == Some(0))
        );
    }

    #[test]
    #[ignore = "needs QEMU and HABITAT_TEST_VM_IMAGES"]
    fn registry_tunnel_exists_only_during_setup() {
        let temp = tempfile::tempdir().unwrap();
        let images = std::path::PathBuf::from(std::env::var_os("HABITAT_TEST_VM_IMAGES").unwrap());
        let env=Environment{
            preset:Preset::PackageRegistries,
            setup:vec![r#"test -n "$HTTPS_PROXY" && test "$(curl --max-time 5 -s -o /dev/null -w '%{http_code}' http://example.org)" = 403"#.into()],
            test:vec![r#"test -z "$HTTPS_PROXY" && ! curl --max-time 3 -s -x http://127.0.0.1:3128 http://example.org/"#.into()],
            ..Environment::default()
        };
        let mut steps = vec![];
        let result = env.run(&images, temp.path(), &[0; 1024], None, &mut steps, None);
        assert!(matches!(result, Ok(true)), "{result:?} {steps:?}");
        let log = std::fs::read_to_string(temp.path().join("egress.jsonl")).unwrap();
        assert_eq!(log.lines().count(), 1);
        assert!(log.contains("\"allowed\":false"));
    }

    #[test]
    #[ignore = "requires QEMU and HABITAT_TEST_VM_IMAGES"]
    fn cache_round_trip_across_guests() {
        let temp = tempfile::tempdir().unwrap();
        let images = std::path::PathBuf::from(std::env::var_os("HABITAT_TEST_VM_IMAGES").unwrap());
        let mut env=Environment{
            preset:Preset::PackageRegistries,
            setup:vec![r#"test -z "$HTTPS_PROXY" && test -n "$PIP_CACHE_DIR" && test -n "$npm_config_cache" && test -n "$CARGO_HOME""#.into()],
            test:vec![r#"test "$(wc -c < "$HABITAT_CACHE_DIR/payload")" = 262144 && echo changed > "$HABITAT_CACHE_DIR/payload""#.into()],
            ..Environment::default()
        };
        let mut opts = CacheOptions::default();
        opts.enabled = true;
        opts.prepare=vec![r#"test -n "$HTTPS_PROXY" && dd if=/dev/urandom of="$HABITAT_CACHE_DIR/payload" bs=1024 count=256"#.into()];
        env.enable_cache(opts, temp.path().join("cache"));
        for (i, status) in ["miss", "hit"].iter().enumerate() {
            let mut steps = vec![];
            let result = env.run(
                &images,
                &temp.path().join(i.to_string()),
                &[0; 1024],
                None,
                &mut steps,
                None,
            );
            assert!(matches!(result, Ok(true)), "{result:?} {steps:?}");
            assert_eq!(steps[0].stdout, *status);
            assert_eq!(steps.iter().any(|s| s.stage == "cache.prepare"), i == 0);
        }
    }

    #[test]
    #[ignore = "requires QEMU and HABITAT_TEST_VM_IMAGES"]
    fn cache_after_setup_stays_private_to_the_input_tree() {
        let temp = tempfile::tempdir().unwrap();
        let images = std::path::PathBuf::from(std::env::var_os("HABITAT_TEST_VM_IMAGES").unwrap());
        let config: Config = toml::from_str(
            r#"
[verification]
level="unit"
[environment]
setup=['test -z "$HTTPS_PROXY" && mkdir -p "$PIP_CACHE_DIR" && touch "$PIP_CACHE_DIR/download"']
test=['test -f "$PIP_CACHE_DIR/download" && rm "$PIP_CACHE_DIR/download"']
[cache]
enabled=true
"#,
        )
        .unwrap();
        let mut plan = config
            .verification
            .plan(config.environment, config.network)
            .unwrap()
            .unwrap();
        plan.enable_cache(config.cache, temp.path().join("cache"));
        for (n, status) in ["miss", "hit", "miss"].into_iter().enumerate() {
            let tar = vec![0; if n == 2 { 2048 } else { 1024 }];
            let mut steps = vec![];
            let result = plan.run(
                &images,
                &temp.path().join(n.to_string()),
                &tar,
                None,
                &mut steps,
                None,
            );
            assert!(matches!(result, Ok(true)), "{result:?} {steps:?}");
            assert_eq!(steps[0].stdout, status);
            assert!(steps.iter().any(|s| s.stage == "setup"));
        }
    }

    #[test]
    #[ignore = "requires QEMU, HABITAT_TEST_VM_IMAGES and live PyPI access"]
    fn cache_real_wheel_with_pypi() {
        let temp = tempfile::tempdir().unwrap();
        let images = std::path::PathBuf::from(std::env::var_os("HABITAT_TEST_VM_IMAGES").unwrap());
        let mut env=Environment {
            preset:Preset::PackageRegistries,
            setup:vec![r#"test -z "$HTTPS_PROXY" && python3 -m zipfile -e "$HABITAT_CACHE_DIR/six.whl" deps"#.into()],
            test:vec![r#"PYTHONPATH=deps python3 -c 'import six; assert six.__version__=="1.17.0"'"#.into()],
            ..Environment::default()
        };
        let mut options = CacheOptions::default();
        options.enabled = true;
        options.prepare = vec![
            r#"python3 - <<'PY'
import os, json, hashlib, urllib.request
metadata=json.load(urllib.request.urlopen('https://pypi.org/pypi/six/1.17.0/json',timeout=15))
wheel=next(f for f in metadata['urls'] if f['filename'].endswith('.whl'))
data=urllib.request.urlopen(wheel['url'],timeout=15).read()
assert hashlib.sha256(data).hexdigest()==wheel['digests']['sha256']
open(os.environ['HABITAT_CACHE_DIR']+'/six.whl','wb').write(data)
PY"#
            .into(),
        ];
        env.enable_cache(options, temp.path().join("cache"));
        for (i, status) in ["miss", "hit"].iter().enumerate() {
            let mut steps = vec![];
            let logs = temp.path().join(i.to_string());
            let result = env.run(&images, &logs, &[0; 1024], None, &mut steps, None);
            assert!(matches!(result, Ok(true)), "{result:?} {steps:?}");
            assert_eq!(steps[0].stdout, *status);
            assert_eq!(logs.join("egress.jsonl").exists(), i == 0);
        }
    }

    #[test]
    fn generated_evidence_distinguishes_reproduction_from_a_failed_fix() {
        use super::super::regression::Case;
        for (outcome, expected, partial) in [
            ("failed_then_passed", "reproduced_fixed", false),
            ("failed", "reproduced", false),
            ("passed", "not_reproduced", false),
            ("passed_both", "not_reproduced", false),
            ("failed_both", "still_failing", true),
            ("regression", "regression", true),
            ("error", "error", true),
        ] {
            let case = Case {
                id: "F1".into(),
                source: "import unittest".into(),
                reason: "price".into(),
                evidence: Some(Evidence::fixture(outcome)),
            };
            assert_eq!(case.outcome(), expected);
            assert_eq!(case.incomplete(), partial);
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
            env.run(temp.path(), temp.path(), &[], None, &mut steps, None)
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
        let mut env = config
            .verification
            .plan(config.environment, config.network)
            .unwrap()
            .unwrap();
        let images = std::path::PathBuf::from(std::env::var_os("HABITAT_TEST_VM_IMAGES").unwrap());
        let patch = "--- a/price.py\n+++ b/price.py\n@@ -1 +1 @@\n-price = 0\n+price = 1\n";
        env.enable_resume(repo.join("progress"));
        let logs = repo.join("logs");
        // Interrupt the patched side before it can boot, then repair its log directory.
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("after"), "blocked").unwrap();
        let interrupted = env.verify(&images, &logs, repo, "HEAD", Some(patch));
        assert_eq!(interrupted.outcome, "error", "{interrupted:?}");
        assert!(interrupted.after.is_empty());
        assert!(
            repo.join("progress/logs/before.json").exists(),
            "{interrupted:?}"
        );
        std::fs::rename(logs.join("after"), logs.join("blocker")).unwrap();
        let evidence = env.verify(&images, &logs, repo, "HEAD", Some(patch));
        assert_eq!(
            serde_json::to_value(&evidence).unwrap()["attempts"][0]["outcome"],
            "resumed_failed"
        );
        evidence.clear_checkpoint();
        assert!(!repo.join("progress/logs/before.json").exists());
        assert!(!repo.join("progress/logs/after.json").exists());
        assert_eq!(evidence.outcome, "failed_then_passed", "{evidence:?}");
        assert_eq!(evidence.before.last().unwrap().index, 2);
        let source = "import unittest\nfrom price import price\nclass Price(unittest.TestCase):\n    def test_price(self): self.assertEqual(price, 1)";
        let result = env.compare(
            &images,
            &repo.join("case"),
            repo,
            "HEAD",
            Some(patch),
            Some(source),
        );
        assert_eq!(result.outcome, "failed_then_passed", "{result:?}");
        assert_eq!(result.before.last().unwrap().exit, Some(11));
        assert_eq!(result.after.last().unwrap().exit, Some(10));
        let bad = env.compare(
            &images,
            &repo.join("bad"),
            repo,
            "HEAD",
            None,
            Some("import missing_dependency"),
        );
        assert_eq!(bad.outcome, "error", "{bad:?}");
        assert_eq!(
            std::fs::read_to_string(repo.join("price.py")).unwrap(),
            "price = 99\n"
        );
        assert!(!repo.join("ran").exists());
    }
}
