//! `habitat setup`: installs what VMs need on this machine (QEMU, the
//! hypervisor, KVM access) and downloads the VM image, asking before each
//! step. Whatever installed Habitat (the install scripts, pip, npm, by hand),
//! this one command finishes the job.

use habitat_bodies::Facts;
use std::io::{BufRead, IsTerminal, Write};

/// A command that fixes one thing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// What it does, for the person.
    pub what: String,
    /// The program and its arguments.
    pub command: Vec<String>,
    /// What to do after it, if anything.
    pub after: Option<&'static str>,
}

/// What this machine still needs: steps to run, and notes for what Habitat
/// cannot do for you.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub notes: Vec<String>,
}

fn step(what: &str, command: &[&str], after: Option<&'static str>) -> Step {
    Step {
        what: what.into(),
        command: command.iter().map(|s| s.to_string()).collect(),
        after,
    }
}

/// The plan for a machine with these facts, on this operating system and
/// architecture (`std::env::consts` values).
pub fn plan(facts: &Facts, os: &str, arch: &str) -> Plan {
    let mut plan = Plan::default();
    let has = |name: &str| facts.installers.contains(&name);
    let arm = arch == "aarch64";
    if !(arch == "x86_64" || arm) || (os == "windows" && arm) {
        plan.notes.push(format!(
            "VMs are not supported on {os} {arch}: agents run on this computer with --body host."
        ));
        return plan;
    }
    match os {
        "windows" => {
            if facts.qemu.is_none() {
                if has("winget") {
                    plan.steps.push(step(
                        "Install QEMU, which runs the VMs",
                        &[
                            "winget",
                            "install",
                            "-e",
                            "--id",
                            "SoftwareFreedomConservancy.QEMU",
                            "--accept-source-agreements",
                            "--accept-package-agreements",
                        ],
                        None,
                    ));
                } else {
                    plan.notes
                        .push("Install QEMU from https://www.qemu.org/download/#windows".into());
                }
            }
            if !facts.windows_hypervisor {
                plan.steps.push(step(
                    "Turn on Windows Hypervisor Platform (Windows asks for administrator approval)",
                    &[
                        "powershell",
                        "-NoProfile",
                        "-Command",
                        "Start-Process powershell -Verb RunAs -Wait -ArgumentList \
                         '-NoProfile -Command Enable-WindowsOptionalFeature -Online \
                         -FeatureName HypervisorPlatform -All -NoRestart'",
                    ],
                    Some("Restart Windows to finish turning it on."),
                ));
            }
        }
        "macos" => {
            if facts.qemu.is_none() {
                if has("brew") {
                    plan.steps.push(step(
                        "Install QEMU, which runs the VMs",
                        &["brew", "install", "qemu"],
                        None,
                    ));
                } else {
                    plan.notes
                        .push("Install Homebrew (https://brew.sh), then run this again.".into());
                }
            }
        }
        _ => {
            if facts.qemu.is_none() {
                // Debian and Ubuntu put ARM64 QEMU in qemu-system-arm.
                let (deb, rpm, arch_linux, suse) = if arm {
                    (
                        "qemu-system-arm",
                        "qemu-system-aarch64",
                        "qemu-system-aarch64",
                        "qemu-arm",
                    )
                } else {
                    (
                        "qemu-system-x86",
                        "qemu-system-x86",
                        "qemu-system-x86",
                        "qemu-x86",
                    )
                };
                let install: Option<Vec<&str>> = if has("apt-get") {
                    Some(vec!["sudo", "apt-get", "install", "-y", deb])
                } else if has("dnf") {
                    Some(vec!["sudo", "dnf", "install", "-y", rpm])
                } else if has("pacman") {
                    Some(vec![
                        "sudo",
                        "pacman",
                        "-S",
                        "--needed",
                        "--noconfirm",
                        arch_linux,
                    ])
                } else if has("zypper") {
                    Some(vec!["sudo", "zypper", "--non-interactive", "install", suse])
                } else {
                    None
                };
                match install {
                    Some(command) => {
                        plan.steps
                            .push(step("Install QEMU, which runs the VMs", &command, None))
                    }
                    None => plan.notes.push(format!(
                        "Install QEMU (qemu-system-{arch}) with your package manager."
                    )),
                }
            }
            match facts.kvm_problem {
                Some(true) => plan.steps.push(Step {
                    what: "Let you use KVM, for VMs at full speed".into(),
                    command: vec![
                        "sudo".into(),
                        "usermod".into(),
                        "-aG".into(),
                        "kvm".into(),
                        std::env::var("USER").unwrap_or_else(|_| "$USER".into()),
                    ],
                    after: Some("Sign out and back in for it to take effect."),
                }),
                Some(false) => plan.notes.push(
                    "No /dev/kvm: VMs run slowly in software. Turn on virtualization in the \
                     BIOS, or load the kvm module, for full speed."
                        .into(),
                ),
                None => {}
            }
        }
    }
    plan
}

/// Runs `habitat setup`: shows the plan, asks before each step (unless
/// `yes`), runs it, then downloads the VM image if a VM can run.
pub fn run(root: &std::path::Path, yes: bool) -> Result<(), Box<dyn std::error::Error>> {
    let plan = plan(
        &habitat_bodies::facts(),
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    let interactive = std::io::stdin().is_terminal();
    let mut pending = Vec::new();
    if plan.steps.is_empty() {
        println!("Nothing to install: this machine has what VMs need.");
    }
    for step in &plan.steps {
        println!("\n{}:\n  {}", step.what, step.command.join(" "));
        let go = yes || (interactive && ask("Run it?")?);
        if !go {
            if !interactive {
                println!("  (not run: pass --yes, or run setup in a terminal)");
            }
            continue;
        }
        let status = std::process::Command::new(&step.command[0])
            .args(&step.command[1..])
            .status();
        match status {
            Ok(s) if s.success() => {
                println!("  done");
                pending.extend(step.after);
            }
            Ok(s) => println!("  failed ({s}); you can run the command yourself"),
            Err(e) => println!("  could not start it: {e}"),
        }
    }
    for note in &plan.notes {
        println!("\n{note}");
    }

    // The image, so the first run starts right away.
    if habitat_bodies::vm::ARCH_SUPPORTED {
        let images = crate::images_dir(root);
        println!();
        match habitat_bodies::image::ensure(&images, |m| println!("{m}")) {
            Ok(_) => println!("VM image ready in {}", images.display()),
            Err(e) => println!(
                "Could not download the VM image now; it downloads on the first VM run. ({e})"
            ),
        }
    }

    for after in &pending {
        println!("\n{after}");
    }
    println!();
    crate::print_bodies(root);
    Ok(())
}

fn ask(question: &str) -> std::io::Result<bool> {
    print!("  {question} [Y/n] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_lowercase().as_str(),
        "" | "y" | "yes" | "s" | "si" | "sí"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn facts(qemu: bool, installers: &[&'static str]) -> Facts {
        Facts {
            qemu: qemu.then(|| PathBuf::from("/usr/bin/qemu-system-x86_64")),
            windows_hypervisor: false,
            kvm_problem: None,
            installers: installers.to_vec(),
        }
    }

    #[test]
    fn windows_gets_qemu_and_the_hypervisor() {
        let plan = plan(&facts(false, &["winget"]), "windows", "x86_64");
        assert_eq!(plan.steps.len(), 2);
        assert_eq!(plan.steps[0].command[0], "winget");
        assert!(plan.steps[1].command[3].contains("HypervisorPlatform"));
        assert!(plan.steps[1].after.unwrap().contains("Restart"));

        let mut ready = facts(true, &["winget"]);
        ready.windows_hypervisor = true;
        assert_eq!(super::plan(&ready, "windows", "x86_64"), Plan::default());
    }

    #[test]
    fn linux_uses_the_package_manager_it_finds() {
        let plan = plan(&facts(false, &["dnf"]), "linux", "x86_64");
        assert_eq!(plan.steps[0].command[..3], ["sudo", "dnf", "install"]);

        let mut no_access = facts(true, &["apt-get"]);
        no_access.kvm_problem = Some(true);
        let plan = super::plan(&no_access, "linux", "x86_64");
        assert_eq!(
            plan.steps[0].command[..4],
            ["sudo", "usermod", "-aG", "kvm"]
        );

        let nothing = super::plan(&facts(false, &[]), "linux", "x86_64");
        assert!(nothing.steps.is_empty());
        assert!(nothing.notes[0].contains("package manager"));
    }

    #[test]
    fn arm_computers_get_arm_qemu() {
        let pi = plan(&facts(false, &["apt-get"]), "linux", "aarch64");
        assert_eq!(pi.steps[0].command[4], "qemu-system-arm");
        let mac = super::plan(&facts(false, &["brew"]), "macos", "aarch64");
        assert_eq!(mac.steps[0].command, ["brew", "install", "qemu"]);
        let windows = super::plan(&facts(false, &["winget"]), "windows", "aarch64");
        assert!(windows.steps.is_empty());
        assert!(windows.notes[0].contains("--body host"));
        let intel = super::plan(&facts(false, &["brew"]), "macos", "x86_64");
        assert_eq!(intel.steps[0].command, ["brew", "install", "qemu"]);
    }
}
