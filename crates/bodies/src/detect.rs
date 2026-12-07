//! Which VM backends this machine can use.
//!
//! Detection only looks: it never installs or enables anything. What is
//! missing comes with the one step that fixes it.

use crate::Isolation;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// A VMM that can start an agent's VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    /// libkrun on KVM (Linux) or Hypervisor.framework (macOS).
    Libkrun,
    /// QEMU with WHPX (Windows), KVM (Linux) or HVF (macOS).
    Qemu,
    /// A distro in WSL2. Shares one VM with every other distro.
    Wsl2,
}

impl Backend {
    /// How strongly agents started by it are isolated.
    pub fn isolation(self) -> Isolation {
        match self {
            Backend::Libkrun | Backend::Qemu => Isolation::MicroVm,
            Backend::Wsl2 => Isolation::SharedVm,
        }
    }

    /// Short name.
    pub fn name(self) -> &'static str {
        match self {
            Backend::Libkrun => "libkrun",
            Backend::Qemu => "qemu",
            Backend::Wsl2 => "wsl2",
        }
    }
}

/// Whether a backend can run here, and what is missing if not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackendStatus {
    /// The backend.
    pub backend: Backend,
    /// Whether it can start VMs now.
    pub ready: bool,
    /// The hypervisor it uses, or what it found.
    pub detail: String,
    /// The step that makes it ready, when it is not.
    pub fix: Option<String>,
}

/// The backends that apply to this operating system, best first.
pub fn detect() -> Vec<BackendStatus> {
    let probe = Probe::system();
    if cfg!(windows) {
        vec![qemu_windows(&probe), wsl2(&probe)]
    } else if cfg!(target_os = "macos") {
        vec![libkrun_macos(), qemu_unix(&probe, "HVF", true)]
    } else {
        let kvm = kvm(&probe);
        vec![libkrun_linux(&kvm), qemu_unix(&probe, "KVM", kvm.is_ok())]
    }
}

/// What `habitat setup` needs to know about this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// QEMU's x86-64 system emulator, if installed.
    pub qemu: Option<PathBuf>,
    /// Windows: whether Windows Hypervisor Platform is on.
    pub windows_hypervisor: bool,
    /// Linux: `/dev/kvm` is missing (`Some(false)`) or not usable by this
    /// user (`Some(true)`); `None` when usable or not Linux.
    pub kvm_problem: Option<bool>,
    /// Package managers found on `PATH`, by program name.
    pub installers: Vec<&'static str>,
}

/// The [`Facts`] of this machine.
pub fn facts() -> Facts {
    let probe = Probe::system();
    let program_files = PathBuf::from(r"C:\Program Files\qemu");
    let qemu_name = crate::vm::Arch::for_this_machine().qemu();
    let qemu_names = [qemu_name.as_str()];
    let installers = ["winget", "brew", "apt-get", "dnf", "pacman", "zypper"]
        .into_iter()
        .filter(|name| {
            let exe = format!("{name}{}", std::env::consts::EXE_SUFFIX);
            probe.find(&[exe.as_str()], &[]).is_some()
        })
        .collect();
    Facts {
        qemu: probe.find(&qemu_names, &[program_files]),
        windows_hypervisor: cfg!(windows)
            && (probe.exists)(&probe.system_root.join(r"System32\WinHvPlatform.dll")),
        kvm_problem: if cfg!(target_os = "linux") {
            kvm(&probe)
                .err()
                .map(|e| (probe.exists)(Path::new("/dev/kvm")) && !e.is_empty())
        } else {
            None
        },
        installers,
    }
}

/// What detection may look at, so tests can fake a machine.
struct Probe {
    exists: fn(&Path) -> bool,
    open_rw: fn(&Path) -> bool,
    path: Vec<PathBuf>,
    system_root: PathBuf,
}

impl Probe {
    fn system() -> Self {
        Self {
            exists: |p| p.exists(),
            open_rw: |p| {
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(p)
                    .is_ok()
            },
            path: std::env::var_os("PATH")
                .map(|p| std::env::split_paths(&p).collect())
                .unwrap_or_default(),
            system_root: std::env::var_os("SystemRoot")
                .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from),
        }
    }

    fn find(&self, names: &[&str], extra: &[PathBuf]) -> Option<PathBuf> {
        self.path
            .iter()
            .chain(extra)
            .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
            .find(|p| (self.exists)(p))
    }
}

fn kvm(probe: &Probe) -> Result<(), String> {
    let dev = Path::new("/dev/kvm");
    if !(probe.exists)(dev) {
        return Err(
            "/dev/kvm is missing: turn on virtualization in the BIOS, or load the kvm module"
                .into(),
        );
    }
    if !(probe.open_rw)(dev) {
        return Err(
            "no access to /dev/kvm: `sudo usermod -aG kvm $USER`, then sign out and back in".into(),
        );
    }
    Ok(())
}

fn libkrun_linux(kvm: &Result<(), String>) -> BackendStatus {
    BackendStatus {
        backend: Backend::Libkrun,
        ready: false,
        detail: match kvm {
            Ok(()) => "KVM available; libkrun support is not built yet".into(),
            Err(_) => "needs KVM".into(),
        },
        fix: kvm.clone().err(),
    }
}

fn libkrun_macos() -> BackendStatus {
    let apple_silicon = cfg!(target_arch = "aarch64");
    BackendStatus {
        backend: Backend::Libkrun,
        ready: false,
        detail: if apple_silicon {
            "Hypervisor.framework available; libkrun support is not built yet".into()
        } else {
            "needs Apple silicon".into()
        },
        fix: None,
    }
}

fn qemu_unix(probe: &Probe, accel: &str, accel_ok: bool) -> BackendStatus {
    if !crate::vm::ARCH_SUPPORTED {
        return BackendStatus {
            backend: Backend::Qemu,
            ready: false,
            detail: format!(
                "VMs on {} processors are not supported",
                std::env::consts::ARCH
            ),
            fix: Some("run agents on this computer with --body host".into()),
        };
    }
    let name = crate::vm::Arch::for_this_machine().qemu();
    let found = probe.find(&[name.as_str()], &[]);
    BackendStatus {
        backend: Backend::Qemu,
        // Without its accelerator QEMU still runs, in software: slowly.
        ready: found.is_some(),
        detail: match &found {
            Some(p) if accel_ok => format!("{} with {accel}", p.display()),
            Some(p) => format!(
                "{} in software emulation ({accel} unavailable: slow)",
                p.display()
            ),
            None => format!("QEMU not found (uses {accel})"),
        },
        fix: match (found, accel_ok) {
            (None, _) => Some("install QEMU from your package manager".into()),
            (Some(_), false) => Some(format!("make {accel} usable for full speed")),
            _ => None,
        },
    }
}

fn qemu_windows(probe: &Probe) -> BackendStatus {
    let whp = (probe.exists)(&probe.system_root.join(r"System32\WinHvPlatform.dll"));
    let program_files = PathBuf::from(r"C:\Program Files\qemu");
    let found = probe.find(&["qemu-system-x86_64.exe"], &[program_files]);
    let fix = match (whp, &found) {
        (false, _) => Some(
            "turn on Windows Hypervisor Platform once, in PowerShell as administrator: \
             Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All \
             (then restart)"
                .into(),
        ),
        (true, None) => Some("install QEMU: winget install SoftwareFreedomConservancy.QEMU".into()),
        _ => None,
    };
    BackendStatus {
        backend: Backend::Qemu,
        ready: whp && found.is_some(),
        detail: format!(
            "Windows Hypervisor Platform {}; QEMU {}",
            if whp { "on" } else { "off" },
            found.map_or("not found".into(), |p| p.display().to_string())
        ),
        fix,
    }
}

fn wsl2(probe: &Probe) -> BackendStatus {
    let wsl = (probe.exists)(&probe.system_root.join(r"System32\wsl.exe"));
    BackendStatus {
        backend: Backend::Wsl2,
        ready: false,
        detail: format!(
            "wsl.exe {}; fallback only: agents are isolated from Windows, not from each other",
            if wsl { "found" } else { "not found" }
        ),
        fix: (!wsl).then(|| "wsl --install --no-distribution (as administrator)".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(exists: fn(&Path) -> bool, open_rw: fn(&Path) -> bool) -> Probe {
        Probe {
            exists,
            open_rw,
            path: vec![PathBuf::from("/usr/bin")],
            system_root: PathBuf::from(r"C:\Windows"),
        }
    }

    #[test]
    fn kvm_problems_come_with_their_fix() {
        let missing = kvm(&probe(|_| false, |_| false)).unwrap_err();
        assert!(missing.contains("BIOS"));
        let denied = kvm(&probe(|_| true, |_| false)).unwrap_err();
        assert!(denied.contains("usermod -aG kvm"));
        assert!(kvm(&probe(|_| true, |_| true)).is_ok());
    }

    #[test]
    fn windows_asks_for_the_hypervisor_first() {
        let off = qemu_windows(&probe(|_| false, |_| false));
        assert!(off.fix.unwrap().contains("HypervisorPlatform"));
        let on = qemu_windows(&probe(
            |p| p.to_string_lossy().contains("WinHvPlatform"),
            |_| false,
        ));
        assert!(on.fix.unwrap().contains("winget install"));
        assert_eq!(Backend::Wsl2.isolation(), Isolation::SharedVm);
        assert_eq!(Backend::Qemu.isolation(), Isolation::MicroVm);
    }

    #[test]
    fn detection_runs_on_this_machine() {
        let found = detect();
        assert!(!found.is_empty());
        assert!(
            found
                .iter()
                .filter(|s| s.backend != Backend::Qemu)
                .all(|s| !s.ready),
            "only the QEMU backend is built"
        );
    }
}
